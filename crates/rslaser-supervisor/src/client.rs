//! MCC100 `CMCHalAPI` client (`MotionController` is strictly `pub(crate)` for compile-time
//! socket sealing; downstream crates interact solely through `CardHandle`).
//! Mirrors `rebuild/rslaser/controller/client.py`.

use crate::clock::Clock;
use crate::link::{DatagramLink, LinkError, SocketLink};
use parking_lot::Mutex;
use rslaser_protocol::frames::{self as F, Request, Response};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use thiserror::Error;

pub const AX_HOMED_BIT: u32 = 0x8000;
pub const STEP_MAX: i32 = 127;

pub const SYS_W_PERIOD_US: usize = 5;
pub const SYS_W_ZF_TYPE: usize = 6;
pub const SYS_W_DUAL: usize = 14;
pub const SYS_W_DUAL_TOL: usize = 15;
pub const SYS_W_DUAL_TIME: usize = 16;
pub const SYS_W_PPM: usize = 17;
pub const SYS_W_BRAKE: usize = 18;

pub const AX_W_LIMITS: usize = 0;
pub const AX_W_SOFT_A: usize = 1;
pub const AX_W_SOFT_B: usize = 2;
pub const AX_W_ACC: usize = 3;
pub const AX_W_ACC_TIME: usize = 4;
pub const AX_W_HOME_FAST: usize = 5;
pub const AX_W_HOME_SLOW: usize = 6;
pub const AX_W_HOME_RETURN: usize = 7;
pub const AX_W_LEAD: usize = 9;
pub const AX_W_PPR: usize = 10;
pub const AX_W_INPUTS: usize = 12;
pub const AX_W_BRAKE_OUT: usize = 13;

pub const HOME_X: i32 = 1;
pub const HOME_Y: i32 = 2;
pub const HOME_XY: i32 = 3;
pub const HOME_XY_ZF: i32 = 4;
pub const HOME_XY_W: i32 = 5;
pub const HOME_ZF: i32 = 8;
pub const HOME_ZF_BIT: u32 = 0x1_0000;
pub const OP_HOME: u32 = 2;
pub const SYS_RESET: u32 = 5;

pub const UNANSWERED_RING: usize = 64;
pub const DRAIN_MAX: usize = 32;
pub const FRAME_RING: usize = 256;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[error("{message} (code {code})")]
pub struct ControllerError {
    pub message: String,
    pub code: i32,
}

impl ControllerError {
    pub fn new(message: impl Into<String>, code: i32) -> Self {
        Self {
            message: message.into(),
            code,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportKind {
    Udp,
    Tcp,
    Memory,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportConfig {
    pub host: String,
    pub port: u16,
    pub transport: TransportKind,
    pub timeout_ms: u32,
    pub fifo_time_ms: u32,
    pub max_recv: u32,
    pub send_interval_ms: u32,
    pub fifo_timeout_ms: u32,
    pub connect_wait_ms: u32,
}

impl Default for TransportConfig {
    fn default() -> Self {
        Self {
            host: "10.1.1.168".to_string(),
            port: 502,
            transport: TransportKind::Udp,
            timeout_ms: 500,
            fifo_time_ms: 1600,
            max_recv: 3,
            send_interval_ms: 1,
            fifo_timeout_ms: 600,
            connect_wait_ms: 500,
        }
    }
}

impl TransportConfig {
    pub fn new(host: impl Into<String>, port: u16) -> Self {
        Self {
            host: host.into(),
            port,
            ..Self::default()
        }
    }

    pub fn max_send(&self) -> u32 {
        (self.fifo_time_ms / self.timeout_ms.max(1)).max(1)
    }

    pub fn from_ini(path: impl AsRef<std::path::Path>) -> std::io::Result<Self> {
        let raw = std::fs::read_to_string(path)?;
        let mut c = Self::default();
        for line in raw.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with(';') || line.starts_with('[') {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                let (k, v) = (k.trim(), v.trim());
                match k {
                    "CardIP" => c.host = v.to_string(),
                    "CardPort" => c.port = v.parse().unwrap_or(c.port),
                    "MCTimeout" => {
                        let t = v.parse().unwrap_or(c.timeout_ms);
                        c.timeout_ms = if t == 0 { 500 } else { t };
                    }
                    "MCFifoTime" => c.fifo_time_ms = v.parse().unwrap_or(c.fifo_time_ms),
                    "MCMaxRecvTime" => c.max_recv = v.parse().unwrap_or(c.max_recv),
                    "MCSendInterval" => {
                        c.send_interval_ms = v.parse().unwrap_or(c.send_interval_ms)
                    }
                    "FifoTimeout" => c.fifo_timeout_ms = v.parse().unwrap_or(c.fifo_timeout_ms),
                    "ConnectWait" => c.connect_wait_ms = v.parse().unwrap_or(c.connect_wait_ms),
                    "AccessType" if v == "0" => c.transport = TransportKind::Tcp,
                    _ => {}
                }
            }
        }
        Ok(c)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AxisStatus {
    pub raw: Vec<u32>,
}

impl AxisStatus {
    pub fn status(&self) -> u32 {
        self.raw.get(F::AX_STATUS).copied().unwrap_or(0)
    }
    pub fn alarm(&self) -> u32 {
        self.status() & 0x3F
    }
    pub fn homed(&self) -> bool {
        (self.status() & AX_HOMED_BIT) != 0
    }
    pub fn busy(&self) -> bool {
        ((self.status() >> 16) & 0xFF) != 0
    }
    pub fn mode(&self) -> u32 {
        (self.status() >> 24) & 0xFF
    }
    pub fn velocity(&self) -> i32 {
        F::s32(self.raw.get(F::AX_VELOCITY).copied().unwrap_or(0))
    }
    pub fn position(&self) -> i32 {
        F::s32(self.raw.get(F::AX_POSITION).copied().unwrap_or(0))
    }
    pub fn feedback(&self) -> i32 {
        F::s32(self.raw.get(F::AX_FEEDBACK).copied().unwrap_or(0))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct McStatus {
    pub ro: Vec<u32>,
    pub axes: Vec<AxisStatus>,
    pub pulses_per_mm: f64,
}

impl McStatus {
    pub fn inputs(&self) -> u32 {
        self.ro.get(F::RO_INPUTS).copied().unwrap_or(0)
    }
    pub fn outputs(&self) -> u32 {
        self.ro.get(F::RO_OUTPUTS).copied().unwrap_or(0)
    }
    pub fn fifo_seq(&self) -> u32 {
        self.ro.get(F::RO_FIFO_SEQ).copied().unwrap_or(0)
    }
    pub fn fifo_free(&self) -> u32 {
        self.ro.get(F::RO_FIFO_FREE).copied().unwrap_or(0)
    }
    pub fn running(&self) -> bool {
        (self.ro.get(F::RO_RUNNING).copied().unwrap_or(0) & F::PROC_EXECUTING) != 0
    }
    pub fn program_active(&self) -> bool {
        (self.ro.get(F::RO_RUNNING).copied().unwrap_or(0) & F::PROC_ACTIVE_MASK) == 1
    }
    pub fn alarm_word1(&self) -> u32 {
        self.ro.get(F::RO_ALARM1).copied().unwrap_or(0)
    }
    pub fn alarm_word2(&self) -> u32 {
        self.ro.get(F::RO_ALARM2).copied().unwrap_or(0)
    }
    pub fn break_indices(&self) -> (u32, u32) {
        (
            self.ro.get(23).copied().unwrap_or(0),
            self.ro.get(24).copied().unwrap_or(0),
        )
    }
    pub fn homed_mask(&self) -> u32 {
        self.axes.iter().enumerate().fold(
            0u32,
            |acc, (i, a)| if a.homed() { acc | (1 << i) } else { acc },
        )
    }
    pub fn homing(&self) -> bool {
        self.axes.iter().any(|a| a.mode() == 2 && a.busy())
    }
    pub fn machine_state(&self) -> i32 {
        if self.program_active() {
            return 4;
        }
        for a in &self.axes {
            if a.mode() == 2 && a.busy() {
                return 1;
            }
            if matches!(a.mode(), 3..=5) && a.busy() {
                return 2;
            }
        }
        0
    }
    pub fn position_mm(&self, axis: usize) -> f64 {
        self.axes
            .get(axis)
            .map(|a| a.position() as f64 / self.pulses_per_mm)
            .unwrap_or(0.0)
    }
    pub fn input(&self, n: usize) -> Result<bool, ControllerError> {
        if (1..=12).contains(&n) {
            Ok((self.ro.get(F::RO_INPUTS).copied().unwrap_or(0) >> (n - 1)) & 1 != 0)
        } else if (13..=28).contains(&n) {
            Ok((self.ro.get(F::RO_INPUTS_EXT).copied().unwrap_or(0) >> (n - 13)) & 1 != 0)
        } else {
            Err(ControllerError::new(
                format!("input {n} out of range 1..=28"),
                1,
            ))
        }
    }
    pub fn output(&self, n: usize) -> Result<bool, ControllerError> {
        if (1..=10).contains(&n) {
            Ok((self.ro.get(F::RO_OUTPUTS).copied().unwrap_or(0) >> (n - 1)) & 1 != 0)
        } else if (11..=26).contains(&n) {
            Ok((self.ro.get(F::RO_OUTPUTS_EXT).copied().unwrap_or(0) >> (n - 11)) & 1 != 0)
        } else {
            Err(ControllerError::new(
                format!("output {n} out of range 1..=26"),
                1,
            ))
        }
    }
}

pub const fn sys_param_addr(word: usize) -> u32 {
    F::REG_SYS_RW + 2 * word as u32
}

pub const fn axis_param_addr(axis: usize, word: usize) -> u32 {
    F::REG_AXIS_RW + 40 * axis as u32 + 2 * word as u32
}

#[derive(Debug, Clone, PartialEq)]
pub struct AxisScaling {
    pub ppr: i32,
    pub lead_mm: f64,
    pub home_fast: f64,
    pub home_slow: f64,
    pub home_return: f64,
    pub acc: f64,
}

impl Default for AxisScaling {
    fn default() -> Self {
        Self {
            ppr: 10000,
            lead_mm: 100.0,
            home_fast: 30.0,
            home_slow: 20.0,
            home_return: 10.0,
            acc: 20000.0,
        }
    }
}

impl AxisScaling {
    pub fn step_ppm(&self) -> f64 {
        if self.lead_mm != 0.0 {
            self.ppr as f64 / self.lead_mm
        } else {
            0.0
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CardScaling {
    pub period_us: i32,
    pub ppm: i32,
    pub axes: Vec<AxisScaling>,
    pub x_axis: usize,
    pub y_axis: usize,
    pub soft_limits: BTreeMap<usize, (f64, f64)>,
}

impl Default for CardScaling {
    fn default() -> Self {
        Self {
            period_us: 1000,
            ppm: 0,
            axes: vec![AxisScaling::default(); F::N_AXES],
            x_axis: 0,
            y_axis: 1,
            soft_limits: BTreeMap::new(),
        }
    }
}

impl CardScaling {
    pub fn period_ms(&self) -> f64 {
        self.period_us as f64 / 1000.0
    }
    pub fn step_ppm(&self, axis: usize) -> f64 {
        self.axes[axis].step_ppm()
    }
    pub fn position_ppm(&self) -> f64 {
        if self.ppm > 0 {
            self.ppm as f64
        } else {
            self.step_ppm(self.x_axis)
        }
    }
    pub fn max_speed(&self, axis: usize) -> f64 {
        let p = self.step_ppm(axis);
        if p != 0.0 && self.period_us != 0 {
            STEP_MAX as f64 / p / (self.period_us as f64 * 1e-6)
        } else {
            0.0
        }
    }
    pub fn from_words(sys_words: &[u32], axis_words: &[u32], x_axis: usize, y_axis: usize) -> Self {
        let ppm = sys_words.get(SYS_W_PPM).map(|&v| F::s32(v)).unwrap_or(0);
        let per = sys_words
            .get(SYS_W_PERIOD_US)
            .map(|&v| F::s32(v))
            .unwrap_or(0);
        let mut axes = Vec::with_capacity(F::N_AXES);
        let mut soft_limits = BTreeMap::new();
        for a in 0..F::N_AXES {
            let base = a * F::AXIS_RW_STRIDE as usize;
            let get = |k: usize| axis_words.get(base + k).copied().unwrap_or(0);
            let mut d = AxisScaling::default();
            if ppm > 0 {
                let pf = ppm as f64;
                if get(AX_W_LEAD) != 0 {
                    d.lead_mm = F::s32(get(AX_W_LEAD)) as f64 / pf;
                }
                let hf = F::s32(get(AX_W_HOME_FAST)) as f64 / pf;
                if hf != 0.0 {
                    d.home_fast = hf;
                }
                let hs = F::s32(get(AX_W_HOME_SLOW)) as f64 / pf;
                if hs != 0.0 {
                    d.home_slow = hs;
                }
                let hr = F::s32(get(AX_W_HOME_RETURN)) as f64 / pf;
                if hr != 0.0 {
                    d.home_return = hr;
                }
            }
            if get(AX_W_PPR) != 0 {
                d.ppr = F::s32(get(AX_W_PPR));
            }
            if get(AX_W_ACC) != 0 {
                d.acc = F::s32(get(AX_W_ACC)) as f64;
            }
            axes.push(d);
            let lo = F::s32(get(AX_W_SOFT_A));
            let hi = F::s32(get(AX_W_SOFT_B));
            if ppm > 0 && (lo != 0 || hi != 0) {
                let a_mm = lo as f64 / ppm as f64;
                let b_mm = hi as f64 / ppm as f64;
                let (lo_mm, hi_mm) = if a_mm <= b_mm {
                    (a_mm, b_mm)
                } else {
                    (b_mm, a_mm)
                };
                if hi_mm > lo_mm {
                    soft_limits.insert(a, (lo_mm, hi_mm));
                }
            }
        }
        Self {
            period_us: if per > 0 { per } else { 1000 },
            ppm: ppm.max(0),
            axes,
            x_axis,
            y_axis,
            soft_limits,
        }
    }
}

pub fn home_mask(mode: i32, x_axis: usize, y_axis: usize, w_axis: usize) -> u32 {
    let (bx, by, bw) = (1u32 << x_axis, 1u32 << y_axis, 1u32 << w_axis);
    match mode {
        HOME_X => bx,
        HOME_Y => by,
        HOME_XY => bx | by,
        HOME_XY_ZF => bx | by | HOME_ZF_BIT,
        HOME_XY_W => bx | by | bw,
        HOME_ZF => HOME_ZF_BIT,
        _ => 0,
    }
}

pub fn stop_decel(acc_mm_s2: f64, factor: i32, max_acc: f64) -> f64 {
    (factor as f64 * acc_mm_s2).max(2000.0).min(max_acc)
}

pub fn read_retry_ms(link_deadline_ms: f64, idle_link_deadline_ms: Option<f64>) -> f64 {
    let mut ms = link_deadline_ms / 3.0;
    if let Some(idle) = idle_link_deadline_ms {
        ms = ms.min(idle / 5.0);
    }
    ms.max(10.0)
}

pub fn link_lost_detail(
    pending: Option<(u8, u32, f64, u32)>,
    now: f64,
    last_sent: f64,
    late_s: f64,
) -> String {
    let mut why = match pending {
        None => {
            if last_sent > 0.0 {
                format!(
                    "no request was waiting for a reply, the last one went out {:.0} ms ago",
                    (now - last_sent) * 1000.0
                )
            } else {
                "no request was waiting for a reply".to_string()
            }
        }
        Some((func, addr, t0, sends)) => {
            let what = if func == rslaser_protocol::Func::Read as u8 {
                format!("read of register {addr}")
            } else if func == rslaser_protocol::Func::Write as u8 {
                if addr == F::REG_FIFO_DATA {
                    "FIFO data write".to_string()
                } else {
                    format!("write to register {addr}")
                }
            } else {
                format!("request 0x{func:02x}")
            };
            let mut s = format!(
                "{what} sent {:.0} ms ago is unanswered",
                (now - t0) * 1000.0
            );
            if sends > 1 {
                s.push_str(&format!(" after {sends} sends"));
            }
            s
        }
    };
    if late_s >= 0.05 {
        why.push_str(&format!(
            "; the link watch ran {:.0} ms late",
            late_s * 1000.0
        ));
    }
    why
}

fn unix_now_s() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[derive(Debug, Clone, PartialEq)]
pub struct FrameEntry {
    pub channel: String,
    pub timestamp_s: f64,
    pub func: u8,
    pub addr: u32,
    pub request: Vec<u8>,
    pub reply: Option<Vec<u8>>,
    pub outcome: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UnansweredEntry {
    pub timestamp_s: f64,
    pub func: u8,
    pub addr: u32,
    pub send_attempt: u32,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct LinkStats {
    pub requests: u64,
    pub timeouts: u64,
    pub resends: u64,
    pub stale: u64,
    pub worst_reply_ms: f64,
    pub read_retry_ms: Option<f64>,
    pub timeout_ms: u32,
    pub idle_link_deadline_ms: f64,
    pub unanswered: Vec<UnansweredEntry>,
}

pub(crate) type GuardFn = Arc<dyn Fn(&Request) -> Result<(), ControllerError> + Send + Sync>;
pub(crate) type ResendCheckFn = Box<dyn Fn() -> Result<(), ControllerError> + Send>;
pub(crate) type ResendGuardFn = Arc<dyn Fn(&Request) -> Option<ResendCheckFn> + Send + Sync>;

pub(crate) struct McTelemetry {
    pub last_ok: f64,
    pub last_sent: f64,
    pub requests: u64,
    pub timeouts: u64,
    pub resends: u64,
    pub stale: u64,
    pub worst_reply_s: f64,
    pub pending: Option<(u8, u32, f64, u32)>,
    pub link_lost: bool,
    pub read_timeout_ms: Option<f64>,
}

pub(crate) struct MotionController {
    pub(crate) cfg: TransportConfig,
    pub(crate) pulses_per_mm: f64,
    pub(crate) apply_hal_filter: bool,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) channel_name: String,
    pub(crate) recent: Arc<Mutex<VecDeque<FrameEntry>>>,
    pub(crate) unanswered: Arc<Mutex<VecDeque<UnansweredEntry>>>,
    pub(crate) telemetry: Arc<Mutex<McTelemetry>>,
    guard: Mutex<Option<GuardFn>>,
    resend_guard: Mutex<Option<ResendGuardFn>>,
    io: Mutex<McIo>,
}

struct McIo {
    link: Option<Box<dyn DatagramLink>>,
    injected_link: Option<Box<dyn DatagramLink>>,
    tid: u16,
    timeout_ms: u32,
    fast_len: usize,
    fast_map: Vec<u16>,
    sys_rw: Vec<u32>,
    axis_rw: Vec<Vec<u32>>,
    fifo_capacity: Option<u32>,
}

impl MotionController {
    pub(crate) fn new(
        cfg: TransportConfig,
        pulses_per_mm: f64,
        clock: Arc<dyn Clock>,
        channel_name: impl Into<String>,
        recent: Arc<Mutex<VecDeque<FrameEntry>>>,
        unanswered: Arc<Mutex<VecDeque<UnansweredEntry>>>,
        link: Option<Box<dyn DatagramLink>>,
        guard: Option<GuardFn>,
    ) -> Self {
        let timeout_ms = cfg.timeout_ms;
        Self {
            cfg,
            pulses_per_mm,
            apply_hal_filter: true,
            clock,
            channel_name: channel_name.into(),
            recent,
            unanswered,
            telemetry: Arc::new(Mutex::new(McTelemetry {
                last_ok: 0.0,
                last_sent: 0.0,
                requests: 0,
                timeouts: 0,
                resends: 0,
                stale: 0,
                worst_reply_s: 0.0,
                pending: None,
                link_lost: false,
                read_timeout_ms: None,
            })),
            guard: Mutex::new(guard),
            resend_guard: Mutex::new(None),
            io: Mutex::new(McIo {
                link: None,
                injected_link: link,
                tid: 0,
                timeout_ms,
                fast_len: 0,
                fast_map: Vec::new(),
                sys_rw: Vec::new(),
                axis_rw: Vec::new(),
                fifo_capacity: None,
            }),
        }
    }

    #[allow(dead_code)]
    pub(crate) fn set_guard_once(&self, fn_guard: GuardFn) -> Result<(), ControllerError> {
        let mut g = self.guard.lock();
        if g.is_some() {
            return Err(ControllerError::new(
                "the safety guard of a channel is sealed: it cannot be replaced or removed",
                9101,
            ));
        }
        *g = Some(fn_guard);
        Ok(())
    }

    pub(crate) fn set_resend_guard(&self, fn_rg: Option<ResendGuardFn>) {
        *self.resend_guard.lock() = fn_rg;
    }

    pub(crate) fn set_read_timeout_ms(&self, ms: Option<f64>) {
        self.telemetry.lock().read_timeout_ms = ms;
    }

    pub(crate) fn set_timeout(&self, timeout_ms: u32) {
        self.io.lock().timeout_ms = timeout_ms.max(1);
    }

    fn push_recent(
        &self,
        func: u8,
        addr: u32,
        request: Vec<u8>,
        reply: Option<Vec<u8>>,
        outcome: String,
    ) {
        let mut r = self.recent.lock();
        r.push_back(FrameEntry {
            channel: self.channel_name.clone(),
            timestamp_s: unix_now_s(),
            func,
            addr,
            request,
            reply,
            outcome,
        });
        while r.len() > FRAME_RING {
            r.pop_front();
        }
    }

    fn push_unanswered(&self, func: u8, addr: u32, send_attempt: u32) {
        let mut u = self.unanswered.lock();
        u.push_back(UnansweredEntry {
            timestamp_s: unix_now_s(),
            func,
            addr,
            send_attempt,
        });
        while u.len() > UNANSWERED_RING {
            u.pop_front();
        }
    }

    pub(crate) fn open(&self) -> Result<(), ControllerError> {
        let mut io = self.io.lock();
        if let Some(mut old) = io.link.take() {
            old.close();
        }
        if let Some(inj) = io.injected_link.take() {
            io.link = Some(inj);
            return Ok(());
        }
        let link = match self.cfg.transport {
            TransportKind::Tcp => SocketLink::open_tcp(
                &self.cfg.host,
                self.cfg.port,
                Duration::from_millis(self.cfg.connect_wait_ms as u64),
            ),
            TransportKind::Udp => SocketLink::open_udp(&self.cfg.host, self.cfg.port),
            TransportKind::Memory => {
                return Err(ControllerError::new(
                    "memory link not attached",
                    F::ERR_HOST_UNREACHABLE,
                ));
            }
        }
        .map_err(|e| ControllerError::new(e.to_string(), F::ERR_HOST_UNREACHABLE))?;
        io.link = Some(Box::new(link));
        Ok(())
    }

    pub(crate) fn close(&self) {
        let mut io = self.io.lock();
        if let Some(mut l) = io.link.take() {
            l.close();
        }
    }

    pub(crate) fn is_open(&self) -> bool {
        self.io.lock().link.is_some()
    }

    pub(crate) fn fast_len(&self) -> usize {
        self.io.lock().fast_len
    }

    pub(crate) fn fifo_capacity(&self) -> Option<u32> {
        self.io.lock().fifo_capacity
    }

    pub(crate) fn transact(&self, mut req: Request) -> Result<Response, ControllerError> {
        if let Some(g) = self.guard.lock().clone() {
            g(&req)?;
        }
        let mut io = self.io.lock();
        if io.link.is_none() {
            drop(io);
            self.open()?;
            io = self.io.lock();
        }
        req.tid = io.tid;
        io.tid = io.tid.wrapping_add(1);
        let frame = F::encode_request_tx(&req)
            .map_err(|e| ControllerError::new(e.message, F::ERR_ENCODE_BASE + e.code))?;
        let (lost, rt) = {
            let mut t = self.telemetry.lock();
            t.requests += 1;
            (t.link_lost, t.read_timeout_ms)
        };
        let mut sends = self.cfg.max_send() as usize;
        let mut recvs = self.cfg.max_recv.max(1) as usize;
        if lost {
            sends = 1;
            recvs = 1;
        }
        let mut send_errors = sends;
        let mut tmo = io.timeout_ms as f64 / 1000.0;
        let quick = rt.is_some()
            && req.func == rslaser_protocol::Func::Read as u8
            && rt.unwrap_or(f64::MAX) / 1000.0 < tmo;
        if quick {
            let total = tmo * (1 + (sends.saturating_sub(1)) * recvs) as f64;
            tmo = rt.unwrap_or(50.0).max(1.0) / 1000.0;
            sends = sends.max((total / tmo - 1e-9).ceil() as usize);
            recvs = 1;
        }
        let mut last = F::ERR_TIMEOUT;
        let again = self.resend_guard.lock().clone().and_then(|rg| rg(&req));
        let mut t_first = 0.0;

        if let Some(link) = io.link.as_mut() {
            link.drain();
        }
        let result = (|| -> Result<Response, ControllerError> {
            for s_try in 0..sends {
                if quick && s_try > 0 && self.telemetry.lock().link_lost && !lost {
                    break;
                }
                if s_try > 0
                    && let Some(check) = &again
                    && let Err(e) = check()
                {
                    self.push_recent(
                        req.func,
                        req.addr,
                        frame.clone(),
                        None,
                        format!("not re-sent: {}", e.message),
                    );
                    return Err(e);
                }
                let now_send = self.clock.monotonic();
                {
                    let mut t = self.telemetry.lock();
                    t.last_sent = now_send;
                    if s_try > 0 {
                        t.resends += 1;
                    } else {
                        t_first = now_send;
                    }
                    t.pending = Some((req.func, req.addr, t_first, (s_try + 1) as u32));
                }
                let send_res = io
                    .link
                    .as_mut()
                    .ok_or(LinkError::Closed)
                    .and_then(|l| l.send(&frame));
                if send_res.is_err() {
                    last = F::ERR_HOST_UNREACHABLE;
                    self.clock
                        .sleep(self.cfg.send_interval_ms.max(10) as f64 / 1000.0);
                    send_errors = send_errors.saturating_sub(1);
                    if send_errors == 0 {
                        break;
                    }
                    continue;
                }
                for r_try in 0..recvs {
                    let mut resp: Option<(Response, Vec<u8>)> = None;
                    let mut left = tmo;
                    let t_end = self.clock.monotonic() + tmo;
                    let mut recv_err = false;
                    loop {
                        let rx_res = io
                            .link
                            .as_mut()
                            .ok_or(LinkError::Closed)
                            .and_then(|l| l.recv(Duration::from_secs_f64(left.max(0.0))));
                        match rx_res {
                            Ok(None) => break,
                            Ok(Some(data)) => match F::decode_response(&data, Some(req.tid)) {
                                Ok(parsed) => {
                                    resp = Some((parsed, data));
                                    break;
                                }
                                Err(e) if e.code == 4 => {
                                    self.telemetry.lock().stale += 1;
                                    left = t_end - self.clock.monotonic();
                                    if left < 0.001 {
                                        break;
                                    }
                                }
                                Err(e) => {
                                    let code = F::ERR_DECODE_BASE + e.code;
                                    self.push_recent(
                                        req.func,
                                        req.addr,
                                        frame.clone(),
                                        Some(data),
                                        format!("error {code}"),
                                    );
                                    return Err(ControllerError::new("DecodeRecvData", code));
                                }
                            },
                            Err(_) => {
                                last = F::ERR_HOST_UNREACHABLE;
                                recv_err = true;
                                break;
                            }
                        }
                    }
                    if recv_err {
                        break;
                    }
                    let Some((parsed, data)) = resp else {
                        last = F::ERR_TIMEOUT;
                        self.telemetry.lock().timeouts += 1;
                        self.push_unanswered(req.func, req.addr, (s_try + 1) as u32);
                        if s_try == 0 && r_try == 0 {
                            break;
                        }
                        continue;
                    };
                    let rc = F::check_reply(&req, &parsed);
                    if rc == F::ERR_OK {
                        let now_ok = self.clock.monotonic();
                        {
                            let mut t = self.telemetry.lock();
                            t.last_ok = now_ok;
                            let elapsed = now_ok - t_first;
                            if elapsed > t.worst_reply_s {
                                t.worst_reply_s = elapsed;
                            }
                        }
                        self.push_recent(
                            req.func,
                            req.addr,
                            frame.clone(),
                            Some(data),
                            "ok".to_string(),
                        );
                        return Ok(parsed);
                    }
                    self.push_recent(
                        req.func,
                        req.addr,
                        frame.clone(),
                        Some(data),
                        format!("error {rc}"),
                    );
                    return Err(ControllerError::new("RecvDataErr", rc));
                }
                self.clock.sleep(self.cfg.send_interval_ms as f64 / 1000.0);
            }
            self.push_recent(
                req.func,
                req.addr,
                frame.clone(),
                None,
                format!("no reply {last}"),
            );
            Err(ControllerError::new("no reply", last))
        })();
        self.telemetry.lock().pending = None;
        result
    }

    pub(crate) fn read_regs(&self, addr: u32, count: u16) -> Result<Vec<u32>, ControllerError> {
        if self.apply_hal_filter
            && let Some(fake) = F::read_filter(addr)
        {
            if fake == 1 {
                return Ok(vec![0u32; count as usize]);
            }
            return Err(ControllerError::new(
                format!("read of {addr} suppressed by HAL filter"),
                0,
            ));
        }
        let resp = self.transact(Request {
            func: rslaser_protocol::Func::Read as u8,
            addr,
            count,
            values: Vec::new(),
            tid: 0,
        })?;
        Ok(resp.values)
    }

    pub(crate) fn read_reg(&self, addr: u32) -> Result<u32, ControllerError> {
        Ok(self.read_regs(addr, 1)?[0])
    }

    pub(crate) fn write_regs(&self, addr: u32, values: &[u32]) -> Result<(), ControllerError> {
        if self.apply_hal_filter && F::is_write_filtered(addr) {
            return Ok(());
        }
        self.transact(Request {
            func: rslaser_protocol::Func::Write as u8,
            addr,
            count: values.len() as u16,
            values: values.to_vec(),
            tid: 0,
        })?;
        Ok(())
    }

    pub(crate) fn write_reg(&self, addr: u32, value: u32) -> Result<(), ControllerError> {
        match self.write_regs(addr, &[value]) {
            Err(e) if e.code == 503 && addr == 101 && value == 101 => Ok(()),
            other => other,
        }
    }

    pub(crate) fn write_bytes_at(&self, addr: u32, data: &[u8]) -> Result<(), ControllerError> {
        let vals = data.iter().map(|&b| b as u32).collect();
        self.transact(Request {
            func: rslaser_protocol::Func::WriteBytesAt as u8,
            addr,
            count: data.len() as u16,
            values: vals,
            tid: 0,
        })?;
        Ok(())
    }

    pub(crate) fn connect_handshake(&self) -> Result<(u32, u32), ControllerError> {
        self.open()?;
        self.io.lock().fast_len = 0;
        let pair = self.read_regs(F::REG_STATUS_RO, 2)?;
        self.reset_alarms()?;
        Ok((pair[0], pair[1]))
    }

    pub(crate) fn command(&self, words: &[u32]) -> Result<(), ControllerError> {
        self.write_regs(F::REG_MAILBOX, words)
    }

    pub(crate) fn set_output(&self, port: u8, on: bool) -> Result<(), ControllerError> {
        let (sub, bit) =
            F::output_bit(port).map_err(|e| ControllerError::new(e.message, e.code))?;
        let m = 1u32 << bit;
        let v = if on { m } else { 0 };
        self.command(&F::mailbox_sys(sub, &[m, v]))
    }

    pub(crate) fn set_outputs(&self, mask: u32, value: u32) -> Result<(), ControllerError> {
        for (sub, m16) in F::sub_masks_of_ports(mask) {
            let shift = if sub == rslaser_protocol::SysCmd::Outputs as u32 {
                0
            } else {
                F::N_BASE_OUTPUTS
            };
            let v16 = (value >> shift) & m16 as u32;
            self.command(&F::mailbox_sys(sub, &[m16 as u32, v16]))?;
        }
        Ok(())
    }

    pub(crate) fn set_da(&self, channel: u32, value: i32) -> Result<(), ControllerError> {
        if channel != 1 && channel != 2 {
            return Err(ControllerError::new(
                format!("invalid DA channel {channel}"),
                1,
            ));
        }
        let mut v = value;
        if v > 0 && v < 50 {
            v = 50;
        }
        v = v.clamp(0, 10000);
        self.command(&F::mailbox_sys(
            rslaser_protocol::SysCmd::Da as u32,
            &[channel - 1, v as u32],
        ))
    }

    pub(crate) fn set_pwm(&self, freq: u32, duty: u32, bus: bool) -> Result<(), ControllerError> {
        let sub = if bus {
            rslaser_protocol::SysCmd::PwmBus
        } else {
            rslaser_protocol::SysCmd::Pwm
        } as u32;
        self.command(&F::mailbox_sys(sub, &[freq, duty]))
    }

    pub(crate) fn stop_motion(
        &self,
        decel: i32,
        mask: u32,
        jerk: i32,
    ) -> Result<(), ControllerError> {
        self.command(&[
            rslaser_protocol::MailboxOp::StopAxes as u32,
            mask,
            2,
            decel as u32,
            jerk as u32,
        ])
    }

    pub(crate) fn stop_axes(&self, mask: u32) -> Result<(), ControllerError> {
        self.command(&[rslaser_protocol::MailboxOp::StopAxes as u32, mask])
    }

    pub(crate) fn reset_alarms(&self) -> Result<(), ControllerError> {
        self.command(&F::mailbox_sys(SYS_RESET, &[0, 0]))
    }

    pub(crate) fn zero_position(&self, arg: u32) -> Result<(), ControllerError> {
        self.command(&F::mailbox_sys(
            rslaser_protocol::SysCmd::Zero as u32,
            &[arg],
        ))
    }

    pub(crate) fn home(&self, mask: u32) -> Result<(), ControllerError> {
        self.command(&[OP_HOME, mask, 0])
    }

    pub(crate) fn home_mode(
        &self,
        mode: i32,
        x_axis: usize,
        y_axis: usize,
        w_axis: usize,
    ) -> Result<u32, ControllerError> {
        let m = home_mask(mode, x_axis, y_axis, w_axis);
        if m != 0 {
            self.home(m)?;
        }
        Ok(m)
    }

    pub(crate) fn jog(
        &self,
        axis: u32,
        speed: i32,
        accel: i32,
        distance: i32,
        flag: bool,
    ) -> Result<(), ControllerError> {
        if axis as usize >= F::N_AXES {
            return Err(ControllerError::new(
                format!("jog axis {axis} out of range"),
                1,
            ));
        }
        let word = axis | if flag { 0x8000_0000 } else { 0 };
        self.command(&[
            rslaser_protocol::MailboxOp::Jog as u32,
            word,
            speed as u32,
            accel as u32,
            accel.wrapping_mul(10) as u32,
            distance as u32,
        ])
    }

    pub(crate) fn jog_mm(
        &self,
        axis: u32,
        speed_mm_s: f64,
        accel: i32,
        distance_mm: f64,
    ) -> Result<(), ControllerError> {
        let p = self.pulses_per_mm;
        self.jog(
            axis,
            (speed_mm_s * p) as i32,
            accel,
            (distance_mm * p) as i32,
            false,
        )
    }

    pub(crate) fn move_rel(
        &self,
        axis_mask: u32,
        speed: i32,
        accel: i32,
        targets: &[i32],
        flag: bool,
    ) -> Result<(), ControllerError> {
        let mut t = [0i32; 4];
        for (i, &v) in targets.iter().take(4).enumerate() {
            t[i] = v;
        }
        let mask = axis_mask | if flag { 0x8000_0000 } else { 0 };
        self.command(&[
            rslaser_protocol::MailboxOp::Move as u32,
            mask,
            speed as u32,
            accel as u32,
            accel.wrapping_mul(10) as u32,
            t[0] as u32,
            t[1] as u32,
            t[2] as u32,
            t[3] as u32,
        ])
    }

    pub(crate) fn stop_manu(
        &self,
        decel: i32,
        pwm_freq: u32,
        outputs_off: u32,
        fifo_stop: bool,
        follower: bool,
        ext_outputs_off: u16,
    ) -> Result<(), ControllerError> {
        if fifo_stop {
            self.fifo_stop()?;
        } else {
            self.stop_motion(decel, 0x1F, 200_000)?;
        }
        self.command(&F::mailbox_sys(
            rslaser_protocol::SysCmd::Pwm as u32,
            &[pwm_freq, 0, 0],
        ))?;
        self.command(&F::mailbox_sys(
            rslaser_protocol::SysCmd::PwmBus as u32,
            &[pwm_freq, 0, 0],
        ))?;
        let mut base = 0u16;
        let mut ext = ext_outputs_off;
        for (sub, m16) in F::sub_masks_of_ports(outputs_off) {
            if sub == rslaser_protocol::SysCmd::Outputs as u32 {
                base |= m16;
            } else if sub == rslaser_protocol::SysCmd::OutputsExt as u32 {
                ext |= m16;
            }
        }
        if base != 0 {
            self.command(&F::mailbox_sys(
                rslaser_protocol::SysCmd::Outputs as u32,
                &[base as u32, 0],
            ))?;
        }
        if ext != 0 {
            self.command(&F::mailbox_sys(
                rslaser_protocol::SysCmd::OutputsExt as u32,
                &[ext as u32, 0],
            ))?;
        }
        if follower {
            self.command(&[rslaser_protocol::Op::Follow as u32, 5, 0])?;
        }
        Ok(())
    }

    pub(crate) fn fifo_job_reset(&self) -> Result<(), ControllerError> {
        self.write_regs(
            F::REG_MAILBOX,
            &[
                rslaser_protocol::Op::Sys as u32,
                rslaser_protocol::SysCmd::JobReset as u32,
            ],
        )
    }

    pub(crate) fn fifo_step_format(&self, axis_mask: u32) -> Result<(), ControllerError> {
        self.write_regs(
            F::REG_MAILBOX,
            &[
                rslaser_protocol::Op::Sys as u32,
                rslaser_protocol::SysCmd::AxisCfg as u32,
                (axis_mask & 0xFFFF) | F::STEP_FORMAT_STEP_CARD,
                0,
            ],
        )
    }

    pub(crate) fn fifo_clear(&self) -> Result<(), ControllerError> {
        self.write_reg(F::REG_FIFO_CTRL, F::FIFO_CLEAR)
    }

    pub(crate) fn fifo_start(&self) -> Result<(), ControllerError> {
        self.write_reg(F::REG_FIFO_CTRL, F::FIFO_START)
    }

    pub(crate) fn fifo_stop(&self) -> Result<(), ControllerError> {
        self.write_reg(F::REG_FIFO_CTRL, F::FIFO_STOP)
    }

    pub(crate) fn fifo_write_frame(&self, frame: &[u32]) -> Result<(), ControllerError> {
        let old = self.io.lock().timeout_ms;
        self.set_timeout(self.cfg.fifo_timeout_ms);
        let res = self.write_regs(F::REG_FIFO_DATA, frame);
        self.set_timeout(old);
        res
    }

    pub(crate) fn read_status(&self) -> Result<McStatus, ControllerError> {
        let ro = self.read_regs(F::REG_STATUS_RO, F::N_STATUS_RO as u16)?;
        let ax = self.read_regs(
            F::REG_AXIS_RO,
            (F::N_AXES * F::AXIS_RO_STRIDE as usize) as u16,
        )?;
        let axes = (0..F::N_AXES)
            .map(|i| AxisStatus {
                raw: ax[i * 10..(i + 1) * 10].to_vec(),
            })
            .collect();
        Ok(McStatus {
            ro,
            axes,
            pulses_per_mm: self.pulses_per_mm,
        })
    }

    pub(crate) fn poll(&self) -> Result<McStatus, ControllerError> {
        let ro = self.read_regs(F::REG_STATUS_RO, F::N_STATUS_RO as u16)?;
        let flen = self.io.lock().fast_len;
        let ax_words = if flen < 1 {
            let ax = self.read_regs(
                F::REG_AXIS_RO,
                (F::N_AXES * F::AXIS_RO_STRIDE as usize) as u16,
            )?;
            let rw = self.read_regs(
                F::REG_AXIS_RW,
                (F::N_AXES * F::AXIS_RW_STRIDE as usize) as u16,
            )?;
            let sys = self.read_regs(F::REG_SYS_RW, F::N_SYS_RW as u16)?;
            let mut io = self.io.lock();
            io.axis_rw = (0..F::N_AXES)
                .map(|i| rw[i * 20..i * 20 + 14].to_vec())
                .collect();
            io.sys_rw = sys;
            ax
        } else {
            let sys = self.read_regs(F::REG_SYS_RW, F::N_SYS_RW as u16)?;
            let mut fast = self.read_status_fast()?;
            fast.resize(fast.len().max(120), 0);
            let ax = fast[..50].to_vec();
            let mut io = self.io.lock();
            io.sys_rw = sys;
            io.axis_rw = (0..F::N_AXES)
                .map(|i| fast[50 + 14 * i..64 + 14 * i].to_vec())
                .collect();
            ax
        };
        let axes = (0..F::N_AXES)
            .map(|i| AxisStatus {
                raw: ax_words[i * 10..(i + 1) * 10].to_vec(),
            })
            .collect();
        Ok(McStatus {
            ro,
            axes,
            pulses_per_mm: self.pulses_per_mm,
        })
    }

    pub(crate) fn read_system_params(&self) -> Result<Vec<u32>, ControllerError> {
        self.read_regs(F::REG_SYS_RW, F::N_SYS_RW as u16)
    }

    pub(crate) fn read_axis_params(&self) -> Result<Vec<Vec<u32>>, ControllerError> {
        let w = self.read_regs(
            F::REG_AXIS_RW,
            (F::N_AXES * F::AXIS_RW_STRIDE as usize) as u16,
        )?;
        Ok((0..F::N_AXES)
            .map(|i| w[i * 20..i * 20 + 14].to_vec())
            .collect())
    }

    pub(crate) fn read_scaling(
        &self,
        x_axis: usize,
        y_axis: usize,
    ) -> Result<CardScaling, ControllerError> {
        let sysw = self.read_system_params()?;
        let axw = self.read_regs(
            F::REG_AXIS_RW,
            (F::N_AXES * F::AXIS_RW_STRIDE as usize) as u16,
        )?;
        Ok(CardScaling::from_words(&sysw, &axw, x_axis, y_axis))
    }

    pub(crate) fn download_parameters(
        &self,
        params: &crate::startup::CardParameters,
    ) -> Result<u32, ControllerError> {
        for (reg, words) in crate::startup::download_requests(params) {
            self.write_regs(reg, &words)?;
        }
        self.fifo_clear()?;
        let cap = self
            .read_reg(crate::startup::FIFO_CAPACITY_REG)
            .unwrap_or(crate::startup::FIFO_CAPACITY_DEFAULT);
        self.io.lock().fifo_capacity = Some(cap);
        Ok(cap)
    }

    pub(crate) fn write_fast_map(&self, regs: Option<&[u16]>) -> Result<(), ControllerError> {
        let map = regs
            .map(|r| r.to_vec())
            .unwrap_or_else(crate::startup::default_fast_map);
        let words = crate::startup::pack_fast_map(&map);
        {
            let mut io = self.io.lock();
            io.fast_len = words.len() * 2;
            io.fast_map = map;
        }
        self.write_regs(crate::startup::FAST_MAP_REG, &words)
    }

    pub(crate) fn read_status_fast(&self) -> Result<Vec<u32>, ControllerError> {
        let n = self.io.lock().fast_len as u16;
        self.read_regs(F::REG_FAST, n)
    }

    pub(crate) fn read_servo_info(&self) -> Result<Vec<u32>, ControllerError> {
        self.read_regs(F::REG_SERVO_INFO, crate::startup::SERVO_INFO_COUNT)
    }

    pub(crate) fn startup(
        &self,
        params: &crate::startup::CardParameters,
    ) -> Result<(u32, u32), ControllerError> {
        let pair = self.connect_handshake()?;
        let _ = self.poll()?;
        let _ = self.download_parameters(params)?;
        self.write_fast_map(None)?;
        self.fifo_clear()?;
        let _ = self.read_servo_info()?;
        Ok(pair)
    }

    pub(crate) fn touch_last_ok(&self) {
        let now = self.clock.monotonic();
        self.telemetry.lock().last_ok = now;
    }
}
