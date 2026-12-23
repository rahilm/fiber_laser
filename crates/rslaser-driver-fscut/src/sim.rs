//! Pure-Rust deterministic in-memory MCC100 card simulator implementing `SimBackend`,
//! `SimStepper`, and `DatagramTransport`.

use parking_lot::Mutex;
use rslaser_hal::{Clock, DatagramTransport, HalError, LinkStats, SimBackend, SimStepper};
use rslaser_protocol::enums::{Func, MailboxOp, Op, SysCmd};
use rslaser_protocol::frames::{self as F, Request, Response};
use std::any::Any;
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

const AX_HOMED_BIT: u32 = 0x8000;
const SYS_RESET: u32 = 5;
const OP_HOME: u32 = 2;
const FOLLOW_STOP: u32 = 5;

#[derive(Debug, Clone, Default)]
struct SimAxis {
    pos_pulses: f64,
    vel_pulses_s: f64,
    target_pulses: Option<f64>,
    speed_pulses_s: f64,
    homed: bool,
    mode: u32,
    alarm: u32,
}

struct SimInner {
    link_down: bool,
    ppm: f64,
    period_ms: f64,
    axes: [SimAxis; F::N_AXES],
    outputs: u32,
    inputs: u32,
    pwm: (u32, u32),
    pwm_bus: (u32, u32),
    da: [u32; 2],
    alarm_w1: u32,
    alarm_w2: u32,
    fifo_running: bool,
    fifo_seq: u32,
    fifo_capacity: u32,
    fifo: VecDeque<(u16, Vec<u32>)>,
    wait_left_s: f64,
    follower_present: bool,
    follower_regs: [u32; F::N_ONBZF],
    sys_params: Vec<u32>,
    axis_params: [[u32; 20]; F::N_AXES],
    halt_ops: Vec<String>,
    last_op: u16,
    laser_on: bool,
    control: u32,
}

impl SimInner {
    fn new(ppm: f64, period_ms: f64) -> Self {
        let mut sys_params = vec![0u32; F::N_SYS_RW];
        sys_params[5] = (period_ms * 1000.0).round_ties_even().max(100.0) as u32;
        sys_params[17] = ppm.round_ties_even().max(1.0) as u32;
        let mut axis_params = [[0u32; 20]; F::N_AXES];
        for ax in &mut axis_params {
            ax[9] = 10_000;
            ax[10] = (ppm * 10.0).round_ties_even().max(1.0) as u32;
        }
        Self {
            link_down: false,
            ppm,
            period_ms,
            axes: std::array::from_fn(|_| SimAxis::default()),
            outputs: 0,
            inputs: 0,
            pwm: (0, 0),
            pwm_bus: (0, 0),
            da: [0, 0],
            alarm_w1: 0,
            alarm_w2: 0,
            fifo_running: false,
            fifo_seq: 0,
            fifo_capacity: 64_000,
            fifo: VecDeque::new(),
            wait_left_s: 0.0,
            follower_present: false,
            follower_regs: [0; F::N_ONBZF],
            sys_params,
            axis_params,
            halt_ops: Vec::new(),
            last_op: 0,
            laser_on: false,
            control: 0,
        }
    }

    fn status_ro(&self) -> Vec<u32> {
        let mut ro = vec![0u32; F::N_STATUS_RO];
        ro[F::RO_CONFIG] = 0x0001_0000;
        ro[F::RO_VERSION] = 0x0001_0002;
        ro[F::RO_INPUTS] = self.inputs & 0x0FFF;
        ro[F::RO_OUTPUTS] = self.outputs & ((1u32 << F::N_BASE_OUTPUTS) - 1);
        ro[F::RO_ALARM1] = self.alarm_w1;
        ro[F::RO_ALARM2] = self.alarm_w2;
        ro[F::RO_FIFO_SEQ] = self.fifo_seq;
        let used = (self.fifo.len() as u32) * 12;
        ro[F::RO_FIFO_FREE] = self.fifo_capacity.saturating_sub(used);
        let mut run_bits = 0u32;
        if self.fifo_running {
            run_bits |= 1 | F::PROC_EXECUTING;
        }
        if !self.fifo.is_empty() {
            run_bits |= F::PROC_FIFO_DATA;
        }
        ro[F::RO_RUNNING] = run_bits;
        ro[F::RO_INPUTS_EXT] = self.inputs >> 12;
        ro[F::RO_OUTPUTS_EXT] = self.outputs >> F::N_BASE_OUTPUTS;
        ro
    }

    fn axis_ro(&self, idx: usize) -> Vec<u32> {
        let mut out = vec![0u32; F::AXIS_RO_STRIDE as usize];
        let Some(ax) = self.axes.get(idx) else {
            return out;
        };
        let mut status = ax.alarm & 0x3F;
        if ax.homed {
            status |= AX_HOMED_BIT;
        }
        if ax.target_pulses.is_some() {
            status |= 1 << 16;
        }
        status |= (ax.mode & 0xFF) << 24;
        out[F::AX_STATUS] = status;
        out[F::AX_VELOCITY] = (ax.vel_pulses_s.round_ties_even() as i32) as u32;
        out[F::AX_POSITION] = (ax.pos_pulses.round_ties_even() as i32) as u32;
        out[F::AX_FEEDBACK] = out[F::AX_POSITION];
        out
    }

    fn step(&mut self, dt_s: f64) {
        if dt_s <= 0.0 {
            return;
        }
        // Advance single-axis moves / homing.
        for ax in &mut self.axes {
            if let Some(target) = ax.target_pulses {
                let diff = target - ax.pos_pulses;
                let max_move = ax.speed_pulses_s.max(self.ppm * 50.0) * dt_s;
                if diff.abs() <= max_move {
                    ax.pos_pulses = target;
                    ax.vel_pulses_s = 0.0;
                    ax.target_pulses = None;
                    if ax.mode == 2 {
                        ax.homed = true;
                    }
                    ax.mode = 0;
                } else {
                    let dir = diff.signum();
                    ax.pos_pulses += dir * max_move;
                    ax.vel_pulses_s = dir * ax.speed_pulses_s.max(self.ppm * 50.0);
                }
            } else {
                ax.vel_pulses_s = 0.0;
            }
        }

        // Advance FIFO items deterministically.
        if !self.fifo_running {
            return;
        }
        let mut budget_s = dt_s;
        let step_dt_s = (self.period_ms * 0.001).max(1e-4);
        while budget_s > 1e-9 && self.fifo_running {
            if self.wait_left_s > 0.0 {
                let consume = self.wait_left_s.min(budget_s);
                self.wait_left_s -= consume;
                budget_s -= consume;
                continue;
            }
            let Some((op, params)) = self.fifo.pop_front() else {
                self.fifo_running = false;
                self.laser_on = false;
                self.axes[0].vel_pulses_s = 0.0;
                self.axes[1].vel_pulses_s = 0.0;
                break;
            };
            self.last_op = op;
            if op == Op::Step as u16 {
                if let Ok((dx, dy, _freq, duty, power)) = F::decode_step(&params) {
                    self.axes[0].pos_pulses += dx as f64;
                    self.axes[1].pos_pulses += dy as f64;
                    self.axes[0].vel_pulses_s = dx as f64 / step_dt_s;
                    self.axes[1].vel_pulses_s = dy as f64 / step_dt_s;
                    self.laser_on = duty > 0 && power > 0;
                }
                budget_s -= step_dt_s;
            } else if op == Op::Wait as u16 {
                if let Ok(F::DecodedWait::Time { ms, .. }) = F::decode_wait(&params) {
                    self.wait_left_s = ms as f64 * 0.001;
                }
            } else if op == Op::Sys as u16 && !params.is_empty() {
                self.apply_sys(params[0], &params[1..], false);
            } else if op == Op::Mark as u16 {
                self.fifo_running = false;
                self.laser_on = false;
                self.axes[0].vel_pulses_s = 0.0;
                self.axes[1].vel_pulses_s = 0.0;
                break;
            }
        }
    }

    fn apply_sys(&mut self, sub: u32, params: &[u32], from_mailbox: bool) {
        let p0 = params.first().copied().unwrap_or(0);
        let p1 = params.get(1).copied().unwrap_or(0);
        if sub == SysCmd::Outputs as u32 || sub == SysCmd::OutputsExt as u32 {
            let mask = F::ports_of_sub_mask(sub, (p0 & 0xFFFF) as u16);
            let vals = F::ports_of_sub_mask(sub, (p1 & 0xFFFF) as u16);
            self.outputs = (self.outputs & !mask) | (vals & mask);
            if from_mailbox && vals == 0 {
                let tag = if sub == SysCmd::Outputs as u32 {
                    "outputs_off"
                } else {
                    "outputs_ext_off"
                };
                self.halt_ops.push(tag.to_string());
            }
        } else if sub == SysCmd::Pwm as u32 {
            self.pwm = (p0, p1);
            self.laser_on = p1 > 0;
            if from_mailbox && p1 == 0 {
                self.halt_ops.push("pwm_off".to_string());
            }
        } else if sub == SysCmd::PwmBus as u32 {
            self.pwm_bus = (p0, p1);
            if from_mailbox && p1 == 0 {
                self.halt_ops.push("pwm_bus_off".to_string());
            }
        } else if sub == SysCmd::Da as u32 {
            let ch = (p0 as usize).min(1);
            self.da[ch] = p1;
        } else if sub == SysCmd::Zero as u32 {
            for ax in &mut self.axes {
                ax.pos_pulses = 0.0;
                ax.target_pulses = None;
                ax.vel_pulses_s = 0.0;
            }
        } else if sub == SYS_RESET {
            self.alarm_w1 = 0;
            self.alarm_w2 = 0;
            for ax in &mut self.axes {
                ax.alarm = 0;
            }
        }
    }

    fn handle_mailbox(&mut self, words: &[u32]) {
        let Some(&op) = words.first() else { return };
        let p = &words[1..];
        if op == Op::Sys as u32 {
            if let Some(&sub) = p.first() {
                self.apply_sys(sub, &p[1..], true);
            }
        } else if op == MailboxOp::StopAxes as u32 {
            self.halt_ops.push("stop_motion".to_string());
            for ax in &mut self.axes {
                ax.target_pulses = None;
                ax.vel_pulses_s = 0.0;
                ax.mode = 0;
            }
        } else if op == Op::Follow as u32 {
            let sub = p.first().copied().unwrap_or(0);
            if sub == FOLLOW_STOP {
                self.halt_ops.push("follower_stop".to_string());
                self.follower_regs[2] = 0;
            }
        } else if op == OP_HOME {
            let mask = p.first().copied().unwrap_or(0x3);
            for (i, ax) in self.axes.iter_mut().enumerate() {
                if (mask & (1u32 << i)) != 0 {
                    ax.mode = 2;
                    ax.target_pulses = Some(0.0);
                    ax.speed_pulses_s = self.ppm * 100.0;
                    ax.homed = true;
                }
            }
        } else if op == MailboxOp::Jog as u32 && p.len() >= 4 {
            let ax_idx = p[0] as usize;
            let speed = F::s32(p[1]).unsigned_abs() as f64;
            let dist = F::s32(p[3]) as f64;
            if let Some(ax) = self.axes.get_mut(ax_idx) {
                ax.mode = 3;
                ax.speed_pulses_s = speed.max(self.ppm * 10.0);
                ax.target_pulses = Some(ax.pos_pulses + dist);
            }
        } else if op == MailboxOp::Move as u32 && p.len() >= 5 {
            let mask = p[0];
            let speed = F::s32(p[1]).unsigned_abs() as f64;
            let mut k = 0;
            for (i, ax) in self.axes.iter_mut().enumerate() {
                if (mask & (1u32 << i)) != 0 && 4 + k < p.len() {
                    let delta = F::s32(p[4 + k]) as f64;
                    ax.mode = 4;
                    ax.speed_pulses_s = speed.max(self.ppm * 20.0);
                    ax.target_pulses = Some(ax.pos_pulses + delta);
                    k += 1;
                }
            }
        }
    }

    fn handle_request(&mut self, req: &Request) -> Response {
        if req.func == Func::Read as u8 {
            let values = if req.addr >= F::REG_STATUS_RO
                && req.addr < F::REG_STATUS_RO + F::N_STATUS_RO as u32
            {
                let ro = self.status_ro();
                let off = (req.addr - F::REG_STATUS_RO) as usize;
                let end = (off + req.count as usize).min(ro.len());
                let mut out = ro[off..end].to_vec();
                out.resize(req.count as usize, 0);
                out
            } else if req.addr >= F::REG_AXIS_RO
                && req.addr < F::REG_AXIS_RO + (F::N_AXES as u32) * F::AXIS_RO_STRIDE
            {
                let mut all = Vec::with_capacity(F::N_AXES * F::AXIS_RO_STRIDE as usize);
                for i in 0..F::N_AXES {
                    all.extend_from_slice(&self.axis_ro(i));
                }
                let off = (req.addr - F::REG_AXIS_RO) as usize;
                let end = (off + req.count as usize).min(all.len());
                let mut out = all[off..end].to_vec();
                out.resize(req.count as usize, 0);
                out
            } else if req.addr >= F::REG_ONBZF && req.addr < F::REG_ONBZF + F::N_ONBZF as u32 {
                if !self.follower_present {
                    return Response {
                        func: req.func,
                        tid: req.tid,
                        addr: req.addr,
                        count: 0,
                        values: Vec::new(),
                        exception: Some(2),
                        data: None,
                    };
                }
                let off = (req.addr - F::REG_ONBZF) as usize;
                let end = (off + req.count as usize).min(self.follower_regs.len());
                let mut out = self.follower_regs[off..end].to_vec();
                out.resize(req.count as usize, 0);
                out
            } else if req.addr >= F::REG_SYS_RW && req.addr < F::REG_SYS_RW + F::N_SYS_RW as u32 {
                let off = (req.addr - F::REG_SYS_RW) as usize;
                let end = (off + req.count as usize).min(self.sys_params.len());
                let mut out = self.sys_params[off..end].to_vec();
                out.resize(req.count as usize, 0);
                out
            } else if req.addr >= F::REG_AXIS_RW
                && req.addr < F::REG_AXIS_RW + (F::N_AXES as u32) * F::AXIS_RW_STRIDE
            {
                let mut all = Vec::with_capacity(F::N_AXES * 20);
                for ax in &self.axis_params {
                    all.extend_from_slice(ax);
                }
                let off = (req.addr - F::REG_AXIS_RW) as usize;
                let end = (off + req.count as usize).min(all.len());
                let mut out = all[off..end].to_vec();
                out.resize(req.count as usize, 0);
                out
            } else {
                vec![0u32; req.count as usize]
            };
            return Response {
                func: req.func,
                tid: req.tid,
                addr: req.addr,
                count: req.count,
                values,
                exception: None,
                data: None,
            };
        }

        if req.func == Func::Write as u8 {
            match req.addr {
                F::REG_CONTROL => {
                    self.control = req.values.first().copied().unwrap_or(0);
                }
                F::REG_MAILBOX => self.handle_mailbox(&req.values),
                F::REG_FIFO_DATA => {
                    if !req.values.is_empty() {
                        self.fifo_seq = req.values[0];
                        if let Ok(items) = F::parse_fifo_items(&req.values[1..]) {
                            for item in items {
                                self.fifo.push_back(item);
                            }
                        }
                    }
                }
                F::REG_FIFO_CTRL => {
                    let v = req.values.first().copied().unwrap_or(0);
                    if v == F::FIFO_CLEAR {
                        self.fifo.clear();
                        self.wait_left_s = 0.0;
                        self.halt_ops.push("fifo_clear".to_string());
                    } else if v == F::FIFO_STOP {
                        self.fifo_running = false;
                        self.laser_on = false;
                        self.halt_ops.push("fifo_stop".to_string());
                    } else if v == F::FIFO_START {
                        self.fifo_running = true;
                    }
                }
                addr if addr >= F::REG_SYS_RW && addr < F::REG_SYS_RW + F::N_SYS_RW as u32 => {
                    let off = (addr - F::REG_SYS_RW) as usize;
                    for (i, &val) in req.values.iter().enumerate() {
                        if off + i < self.sys_params.len() {
                            self.sys_params[off + i] = val;
                        }
                    }
                }
                _ => {}
            }
            return Response {
                func: req.func,
                tid: req.tid,
                addr: req.addr,
                count: req.count,
                values: Vec::new(),
                exception: None,
                data: None,
            };
        }

        Response {
            func: req.func,
            tid: req.tid,
            addr: req.addr,
            count: req.count,
            values: Vec::new(),
            exception: None,
            data: None,
        }
    }
}

/// Thread-safe deterministic in-memory MCC100 simulator implementing [`SimBackend`] and [`SimStepper`].
#[derive(Clone)]
pub struct FscutCardSim {
    inner: Arc<Mutex<SimInner>>,
}

impl FscutCardSim {
    pub fn new(ppm: f64, period_ms: f64) -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(Mutex::new(SimInner::new(ppm.max(1.0), period_ms.max(0.1)))),
        })
    }

    pub fn set_link_down(&self, down: bool) {
        self.inner.lock().link_down = down;
    }

    pub fn set_homed(&self, axis: usize, homed: bool) {
        if let Some(ax) = self.inner.lock().axes.get_mut(axis) {
            ax.homed = homed;
        }
    }

    pub fn set_all_homed(&self, homed: bool) {
        for ax in &mut self.inner.lock().axes {
            ax.homed = homed;
        }
    }

    pub fn set_position_mm(&self, axis: usize, mm: f64) {
        let mut s = self.inner.lock();
        let ppm = s.ppm;
        if let Some(ax) = s.axes.get_mut(axis) {
            ax.pos_pulses = mm * ppm;
            ax.target_pulses = None;
            ax.vel_pulses_s = 0.0;
        }
    }

    pub fn position_mm(&self, axis: usize) -> f64 {
        let s = self.inner.lock();
        s.axes
            .get(axis)
            .map(|a| a.pos_pulses / s.ppm)
            .unwrap_or(0.0)
    }

    pub fn outputs(&self) -> u32 {
        self.inner.lock().outputs
    }

    pub fn pwm(&self) -> (u32, u32) {
        self.inner.lock().pwm
    }

    pub fn inputs(&self) -> u32 {
        self.inner.lock().inputs
    }

    pub fn set_inputs(&self, mask: u32) {
        self.inner.lock().inputs = mask;
    }

    pub fn set_alarm_w1(&self, mask: u32) {
        self.inner.lock().alarm_w1 = mask;
    }

    pub fn set_follower_present(&self, present: bool) {
        self.inner.lock().follower_present = present;
    }

    pub fn set_follower_alarm(&self, code: u32) {
        self.inner.lock().follower_regs[1] = code;
    }

    pub fn follower_present(&self) -> bool {
        self.inner.lock().follower_present
    }

    pub fn fifo_len(&self) -> usize {
        self.inner.lock().fifo.len()
    }

    pub fn laser_on(&self) -> bool {
        self.inner.lock().laser_on
    }

    pub fn take_halt_ops(&self) -> Vec<String> {
        std::mem::take(&mut self.inner.lock().halt_ops)
    }

    pub fn halt_ops(&self) -> Vec<String> {
        self.inner.lock().halt_ops.clone()
    }

    pub fn snapshot_registers(&self) -> BTreeMap<&'static str, u32> {
        let s = self.inner.lock();
        let mut m = BTreeMap::new();
        m.insert("outputs", s.outputs);
        m.insert("inputs", s.inputs);
        m.insert("alarm_w1", s.alarm_w1);
        m.insert("alarm_w2", s.alarm_w2);
        m.insert("fifo_seq", s.fifo_seq);
        m.insert("fifo_len", s.fifo.len() as u32);
        m.insert("follower_alarm", s.follower_regs[1]);
        m
    }
}

impl SimStepper for FscutCardSim {
    fn step(&self, dt: f64) {
        self.inner.lock().step(dt);
    }
}

impl SimBackend for FscutCardSim {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn step(&self, dt_s: f64) {
        self.inner.lock().step(dt_s);
    }

    fn stop(&self) {
        let mut s = self.inner.lock();
        s.fifo_running = false;
        s.laser_on = false;
        s.pwm = (s.pwm.0, 0);
        s.pwm_bus = (s.pwm_bus.0, 0);
        s.outputs = 0;
        for ax in &mut s.axes {
            ax.target_pulses = None;
            ax.vel_pulses_s = 0.0;
        }
    }
}

/// [`DatagramTransport`] directly backed by [`FscutCardSim`] (synchronous in-process replies).
pub struct FscutSimLink {
    sim: Arc<FscutCardSim>,
    clock: Arc<dyn Clock>,
    replies: VecDeque<Vec<u8>>,
    closed: bool,
    stats: LinkStats,
}

impl FscutSimLink {
    pub fn new(sim: Arc<FscutCardSim>, clock: Arc<dyn Clock>) -> Self {
        Self {
            sim,
            clock,
            replies: VecDeque::new(),
            closed: false,
            stats: LinkStats::default(),
        }
    }
}

impl DatagramTransport for FscutSimLink {
    fn send(&mut self, data: &[u8]) -> Result<(), HalError> {
        if self.closed {
            return Err(HalError::Closed);
        }
        let now = self.clock.monotonic();
        let req = F::decode_request(data)
            .map_err(|e| HalError::Protocol(format!("bad simulator request: {e}")))?;
        let resp = {
            let mut inner = self.inner_lock()?;
            inner.handle_request(&req)
        };
        self.stats.tx_bytes += data.len() as u64;
        self.stats.tx_frames += 1;
        self.stats.last_tx_s = now;
        let raw = F::encode_response_rx(&resp)
            .map_err(|e| HalError::Protocol(format!("bad simulator response: {e}")))?;
        self.replies.push_back(raw);
        Ok(())
    }

    fn recv(&mut self, _timeout: Duration) -> Result<Option<Vec<u8>>, HalError> {
        if self.closed {
            return Err(HalError::Closed);
        }
        if self.sim.inner.lock().link_down {
            self.stats.errors += 1;
            return Err(HalError::LinkDown("simulated MCC100 link down".into()));
        }
        if let Some(pkt) = self.replies.pop_front() {
            self.stats.rx_bytes += pkt.len() as u64;
            self.stats.rx_frames += 1;
            self.stats.last_rx_s = self.clock.monotonic();
            Ok(Some(pkt))
        } else {
            Ok(None)
        }
    }

    fn drain(&mut self) {
        self.replies.clear();
    }

    fn close(&mut self) {
        self.closed = true;
        self.replies.clear();
    }

    fn stats(&self) -> LinkStats {
        self.stats
    }

    fn is_open(&self) -> bool {
        !self.closed
    }
}

impl FscutSimLink {
    fn inner_lock(&self) -> Result<parking_lot::MutexGuard<'_, SimInner>, HalError> {
        let g = self.sim.inner.lock();
        if g.link_down {
            return Err(HalError::LinkDown("simulated MCC100 link down".into()));
        }
        Ok(g)
    }
}
