//! `SafetySupervisor`: sole owner of the main and halt channels, exact 7-step `run_halt()`,
//! 50ms link-loss/heartbeat monitor, and sealed [`CardHandle`].
//! Mirrors `rebuild/rslaser/controller/supervisor.py` (`docs/SAFETY.md` §3-§4, §7, §11).

use crate::client::{
    CardScaling, ControllerError, FRAME_RING, FrameEntry, GuardFn, LinkStats, McStatus,
    MotionController, ResendCheckFn, ResendGuardFn, TransportConfig, TransportKind,
    UNANSWERED_RING, UnansweredEntry, link_lost_detail, read_retry_ms,
};
use crate::clock::{Clock, ManualClock, SystemClock};
use crate::link::LinkFactory;
use crate::startup::CardParameters;
use parking_lot::Mutex;
use rslaser_machine::{
    AuditLevel, AuditLogger, Cmd, SafetyFsm, classify_request, guarded_mask_fail_closed,
};
use rslaser_protocol::frames::{self as F, Request, Response};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use thiserror::Error;

pub const REFUSED_CODE: i32 = 9101;
pub const LINK_QUALITY_EVERY_S: f64 = 60.0;
pub const HOST_STALL_S: f64 = 0.3;
pub const MONITOR_SLICE_S: f64 = 0.002;
pub const LATE_HALF_LIFE_S: f64 = 10.0;
pub const LATE_MAX_S: f64 = 1.0;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[error("refused by the safety supervisor: {reason}")]
pub struct CommandRefused {
    pub reason: String,
    pub cls: Cmd,
    pub code: i32,
}

impl CommandRefused {
    pub fn new(reason: impl Into<String>, cls: Cmd) -> Self {
        Self {
            reason: reason.into(),
            cls,
            code: REFUSED_CODE,
        }
    }

    pub fn into_controller_error(self) -> ControllerError {
        ControllerError::new(
            format!("refused by the safety supervisor: {}", self.reason),
            self.code,
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HaltParams {
    pub decel: i32,
    pub pwm_freq: u16,
    pub outputs_mask: u32,
    pub follower: bool,
}

impl Default for HaltParams {
    fn default() -> Self {
        Self {
            decel: 4000,
            pwm_freq: 5000,
            outputs_mask: 0,
            follower: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HaltStepResult {
    pub name: String,
    pub ok: bool,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HaltResult {
    pub reason: String,
    pub steps: Vec<HaltStepResult>,
    pub t0: f64,
    pub t1: f64,
    pub channel: String,
}

impl HaltResult {
    pub fn ok(&self) -> bool {
        !self.steps.is_empty() && self.steps.iter().all(|s| s.ok)
    }

    pub fn duration_s(&self) -> f64 {
        self.t1 - self.t0
    }
}

pub fn halt_step_names(params: &HaltParams, pause: bool) -> Vec<&'static str> {
    let mut names = vec!["stop motion", "pwm off", "pwm off (bus)"];
    for (sub, _m16) in F::sub_masks_of_ports(params.outputs_mask) {
        if sub == rslaser_protocol::SysCmd::Outputs as u32 {
            names.push("process outputs off");
        } else {
            names.push("process outputs off (ext)");
        }
    }
    if params.follower {
        names.push("follower stop");
    }
    if !pause {
        names.push("fifo stop");
        names.push("fifo clear");
    }
    names
}

fn run_halt_on(
    mc: &MotionController,
    p: &HaltParams,
    reason: &str,
    pause: bool,
    channel: &str,
) -> HaltResult {
    let t0 = SystemClock::now_s();
    let f = p.pwm_freq as u32;
    let mut steps: Vec<HaltStepResult> = Vec::new();
    let mut record = |name: &'static str, r: Result<(), ControllerError>| match r {
        Ok(()) => steps.push(HaltStepResult {
            name: name.to_string(),
            ok: true,
            error: String::new(),
        }),
        Err(e) => steps.push(HaltStepResult {
            name: name.to_string(),
            ok: false,
            error: e.to_string(),
        }),
    };
    // Exact 7-step halt order (docs/SAFETY.md §4):
    // 1. decel stop
    record("stop motion", mc.stop_motion(p.decel, 0x1F, 200_000));
    // 2. PWM off
    record(
        "pwm off",
        mc.command(&F::mailbox_sys(
            rslaser_protocol::SysCmd::Pwm as u32,
            &[f, 0, 0],
        )),
    );
    // 3. bus PWM off
    record(
        "pwm off (bus)",
        mc.command(&F::mailbox_sys(
            rslaser_protocol::SysCmd::PwmBus as u32,
            &[f, 0, 0],
        )),
    );
    // 4. base outputs off (1..=10) & 5. ext outputs off (11..=26)
    for (sub, m16) in F::sub_masks_of_ports(p.outputs_mask) {
        let name = if sub == rslaser_protocol::SysCmd::Outputs as u32 {
            "process outputs off"
        } else {
            "process outputs off (ext)"
        };
        record(name, mc.command(&F::mailbox_sys(sub, &[m16 as u32, 0])));
    }
    // 6. follower stop
    if p.follower {
        record(
            "follower stop",
            mc.command(&[rslaser_protocol::Op::Follow as u32, 5, 0]),
        );
    }
    // 7. FIFO stop / clear (skipped for pause)
    if !pause {
        record("fifo stop", mc.fifo_stop());
        record("fifo clear", mc.fifo_clear());
    }
    HaltResult {
        reason: reason.to_string(),
        steps,
        t0,
        t1: SystemClock::now_s(),
        channel: channel.to_string(),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct HeartbeatStatus {
    pub output: u8,
    pub hz: f64,
    pub toggles: u64,
    pub errors: u64,
    pub held: bool,
    pub active: bool,
}

#[derive(Debug, Clone)]
pub struct ChildPolicy {
    pub armed: bool,
    pub guarded: u32,
    pub halt: HaltParams,
    pub halt_timeout_ms: u32,
    pub link_deadline_ms: f64,
    pub child_deadline_ms: f64,
    pub read_retry_ms: f64,
    pub cancel_flag: Option<bool>,
}

/// Sealed capability handle: the ONLY handle downstream crates can hold.
#[derive(Clone)]
pub struct CardHandle {
    inner: Arc<SupervisorInner>,
}

impl std::fmt::Debug for CardHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CardHandle")
            .field("connected", &self.is_connected())
            .finish()
    }
}

impl CardHandle {
    fn channel(&self) -> Result<Arc<MotionController>, ControllerError> {
        self.inner
            .channels
            .lock()
            .main
            .clone()
            .ok_or_else(|| ControllerError::new("hardware is not connected", F::ERR_TIMEOUT))
    }

    pub fn is_connected(&self) -> bool {
        self.inner.channels.lock().main.is_some()
    }
    pub fn cfg(&self) -> TransportConfig {
        self.channel().map(|mc| mc.cfg.clone()).unwrap_or_default()
    }
    pub fn pulses_per_mm(&self) -> f64 {
        self.channel().map(|mc| mc.pulses_per_mm).unwrap_or(1000.0)
    }
    pub fn fast_len(&self) -> usize {
        self.channel().map(|mc| mc.fast_len()).unwrap_or(0)
    }
    pub fn fifo_capacity(&self) -> Option<u32> {
        self.channel().ok().and_then(|mc| mc.fifo_capacity())
    }
    pub fn set_timeout(&self, timeout_ms: u32) -> Result<(), ControllerError> {
        self.channel()?.set_timeout(timeout_ms);
        Ok(())
    }
    pub fn transact(&self, req: Request) -> Result<Response, ControllerError> {
        self.channel()?.transact(req)
    }
    pub fn read_regs(&self, addr: u32, count: u16) -> Result<Vec<u32>, ControllerError> {
        self.channel()?.read_regs(addr, count)
    }
    pub fn read_reg(&self, addr: u32) -> Result<u32, ControllerError> {
        self.channel()?.read_reg(addr)
    }
    pub fn write_regs(&self, addr: u32, values: &[u32]) -> Result<(), ControllerError> {
        self.channel()?.write_regs(addr, values)
    }
    pub fn write_reg(&self, addr: u32, value: u32) -> Result<(), ControllerError> {
        self.channel()?.write_reg(addr, value)
    }
    pub fn write_bytes_at(&self, addr: u32, data: &[u8]) -> Result<(), ControllerError> {
        self.channel()?.write_bytes_at(addr, data)
    }
    pub fn connect_handshake(&self) -> Result<(u32, u32), ControllerError> {
        self.channel()?.connect_handshake()
    }
    pub fn startup(&self, params: &CardParameters) -> Result<(u32, u32), ControllerError> {
        self.channel()?.startup(params)
    }
    pub fn command(&self, words: &[u32]) -> Result<(), ControllerError> {
        self.channel()?.command(words)
    }
    pub fn set_output(&self, port: u8, on: bool) -> Result<(), ControllerError> {
        self.channel()?.set_output(port, on)
    }
    pub fn set_outputs(&self, mask: u32, value: u32) -> Result<(), ControllerError> {
        self.channel()?.set_outputs(mask, value)
    }
    pub fn set_da(&self, channel: u32, value: i32) -> Result<(), ControllerError> {
        self.channel()?.set_da(channel, value)
    }
    pub fn set_pwm(&self, freq: u32, duty: u32, bus: bool) -> Result<(), ControllerError> {
        self.channel()?.set_pwm(freq, duty, bus)
    }
    pub fn jog(
        &self,
        axis: u32,
        speed: i32,
        accel: i32,
        distance: i32,
        flag: bool,
    ) -> Result<(), ControllerError> {
        self.channel()?.jog(axis, speed, accel, distance, flag)
    }
    pub fn jog_mm(
        &self,
        axis: u32,
        speed_mm_s: f64,
        accel: i32,
        distance_mm: f64,
    ) -> Result<(), ControllerError> {
        self.channel()?.jog_mm(axis, speed_mm_s, accel, distance_mm)
    }
    pub fn move_rel(
        &self,
        axis_mask: u32,
        speed: i32,
        accel: i32,
        targets: &[i32],
        flag: bool,
    ) -> Result<(), ControllerError> {
        self.channel()?
            .move_rel(axis_mask, speed, accel, targets, flag)
    }
    pub fn stop_motion(&self, decel: i32, mask: u32, jerk: i32) -> Result<(), ControllerError> {
        self.channel()?.stop_motion(decel, mask, jerk)
    }
    pub fn stop_axes(&self, mask: u32) -> Result<(), ControllerError> {
        self.channel()?.stop_axes(mask)
    }
    pub fn stop_manu(
        &self,
        decel: i32,
        pwm_freq: u32,
        outputs_off: u32,
        fifo_stop: bool,
        follower: bool,
        ext_outputs_off: u16,
    ) -> Result<(), ControllerError> {
        self.channel()?.stop_manu(
            decel,
            pwm_freq,
            outputs_off,
            fifo_stop,
            follower,
            ext_outputs_off,
        )
    }
    pub fn zero_position(&self, arg: u32) -> Result<(), ControllerError> {
        self.channel()?.zero_position(arg)
    }
    pub fn home(&self, mask: u32) -> Result<(), ControllerError> {
        self.channel()?.home(mask)
    }
    pub fn home_mode(
        &self,
        mode: i32,
        x_axis: usize,
        y_axis: usize,
        w_axis: usize,
    ) -> Result<u32, ControllerError> {
        self.channel()?.home_mode(mode, x_axis, y_axis, w_axis)
    }
    pub fn reset_alarms(&self) -> Result<(), ControllerError> {
        self.channel()?.reset_alarms()
    }
    pub fn fifo_job_reset(&self) -> Result<(), ControllerError> {
        self.channel()?.fifo_job_reset()
    }
    pub fn fifo_step_format(&self, axis_mask: u32) -> Result<(), ControllerError> {
        self.channel()?.fifo_step_format(axis_mask)
    }
    pub fn fifo_clear(&self) -> Result<(), ControllerError> {
        self.channel()?.fifo_clear()
    }
    pub fn fifo_start(&self) -> Result<(), ControllerError> {
        self.channel()?.fifo_start()
    }
    pub fn fifo_stop(&self) -> Result<(), ControllerError> {
        self.channel()?.fifo_stop()
    }
    pub fn fifo_write_frame(&self, frame: &[u32]) -> Result<(), ControllerError> {
        self.channel()?.fifo_write_frame(frame)
    }
    pub fn read_status(&self) -> Result<McStatus, ControllerError> {
        self.channel()?.read_status()
    }
    pub fn poll(&self) -> Result<McStatus, ControllerError> {
        self.channel()?.poll()
    }
    pub fn read_system_params(&self) -> Result<Vec<u32>, ControllerError> {
        self.channel()?.read_system_params()
    }
    pub fn read_axis_params(&self) -> Result<Vec<Vec<u32>>, ControllerError> {
        self.channel()?.read_axis_params()
    }
    pub fn read_scaling(
        &self,
        x_axis: usize,
        y_axis: usize,
    ) -> Result<CardScaling, ControllerError> {
        self.channel()?.read_scaling(x_axis, y_axis)
    }
    pub fn write_sys_param(&self, word: usize, value: u32) -> Result<(), ControllerError> {
        self.channel()?
            .write_reg(crate::client::sys_param_addr(word), value)
    }
    pub fn write_axis_param(
        &self,
        axis: usize,
        word: usize,
        values: &[u32],
    ) -> Result<(), ControllerError> {
        self.channel()?
            .write_regs(crate::client::axis_param_addr(axis, word), values)
    }
    pub fn position_mm(&self) -> Result<Vec<f64>, ControllerError> {
        let st = self.read_status()?;
        Ok((0..F::N_AXES).map(|i| st.position_mm(i)).collect())
    }
    pub fn hello(&self) -> Result<(), ControllerError> {
        self.channel()?.write_reg(F::REG_CONTROL, F::CONTROL_HELLO)
    }
    pub fn apply_parameters(&self) -> Result<(), ControllerError> {
        self.channel()?.write_reg(F::REG_CONTROL, F::CONTROL_APPLY)
    }
    pub fn download_parameters(&self, params: &CardParameters) -> Result<u32, ControllerError> {
        self.channel()?.download_parameters(params)
    }
    pub fn write_fast_map(&self, regs: Option<&[u16]>) -> Result<(), ControllerError> {
        self.channel()?.write_fast_map(regs)
    }
    pub fn read_status_fast(&self) -> Result<Vec<u32>, ControllerError> {
        self.channel()?.read_status_fast()
    }
    pub fn read_servo_info(&self) -> Result<Vec<u32>, ControllerError> {
        self.channel()?.read_servo_info()
    }
}

pub type GuardedMaskFn = Arc<dyn Fn() -> Result<u32, String> + Send + Sync>;
pub type HaltParamsFn = Arc<dyn Fn() -> HaltParams + Send + Sync>;
pub type LinkCallback = Arc<dyn Fn(&str) + Send + Sync>;
pub type RestoredCallback = Arc<dyn Fn() + Send + Sync>;
pub type VetoFn = Arc<dyn Fn() -> Option<String> + Send + Sync>;

struct Channels {
    main: Option<Arc<MotionController>>,
    halt: Option<Arc<MotionController>>,
}

struct SupState {
    guarded: u32,
    guarded_fn: Option<GuardedMaskFn>,
    halt_params_fn: HaltParamsFn,
    on_link_lost: Option<LinkCallback>,
    on_link_restored: Option<RestoredCallback>,
    request_veto: Option<VetoFn>,
    link_factory: Option<LinkFactory>,
    audit: Option<Arc<AuditLogger>>,
    latch: bool,
    latch_reason: String,
    streaming: Option<String>,
    child_seen: f64,
    link_ok: bool,
    lost: bool,
    link_deadline_ms: f64,
    idle_link_deadline_ms: f64,
    child_deadline_ms: f64,
    heartbeat_output: u8,
    heartbeat_hz: f64,
    hb_state: bool,
    hb_next: f64,
    heartbeat_held: bool,
    link_epoch: f64,
    retry: Option<(String, bool)>,
    halts: Vec<HaltResult>,
    refused: Vec<(f64, String, String)>,
    quality: (u64, f64),
    v_next_tick: f64,
    v_next_retry: f64,
}

struct SupervisorInner {
    fsm: Arc<SafetyFsm>,
    clock: Arc<dyn Clock>,
    manual_clock: Option<Arc<ManualClock>>,
    halt_timeout_ms: u32,
    halt_sends: u32,
    monitor_s: f64,
    halt_retry_s: f64,
    channels: Mutex<Channels>,
    state: Mutex<SupState>,
    halt_lock: Mutex<()>,
    main_ring: Arc<Mutex<VecDeque<FrameEntry>>>,
    halt_ring: Arc<Mutex<VecDeque<FrameEntry>>>,
    unanswered: Arc<Mutex<VecDeque<UnansweredEntry>>>,
    halt_count: AtomicU64,
    fifo_frames: AtomicU64,
    fifo_emitting: AtomicU64,
    heartbeat_toggles: AtomicU64,
    heartbeat_errors: AtomicU64,
    mon_stop: Arc<AtomicBool>,
    mon_thread: Mutex<Option<JoinHandle<()>>>,
    virtual_listener_id: Mutex<Option<u64>>,
    soon_halts: Mutex<Vec<Arc<AtomicBool>>>,
}

impl SupervisorInner {
    fn guarded_outputs(&self) -> u32 {
        let (fn_opt, fallback, hb) = {
            let st = self.state.lock();
            (st.guarded_fn.clone(), st.guarded, st.heartbeat_output)
        };
        if let Some(f) = fn_opt {
            f().unwrap_or_else(|_| guarded_mask_fail_closed(hb))
        } else {
            fallback
        }
    }

    fn is_heartbeat_req(&self, req: &Request) -> bool {
        let n = self.state.lock().heartbeat_output;
        if n == 0 || req.addr != F::REG_MAILBOX || req.values.len() < 4 {
            return false;
        }
        let Ok((sub, bit)) = F::output_bit(n) else {
            return false;
        };
        req.values[1] == sub && req.values[2] == (1u32 << bit)
    }

    fn audit_event(&self, event: &str, level: AuditLevel, fields: BTreeMap<String, String>) {
        let logger = self.state.lock().audit.clone();
        if let Some(l) = logger {
            l.log_kv_event(event, level, fields);
        }
    }

    fn check_state_and_latch(&self, cls: Cmd) -> Option<String> {
        let mut why = self.fsm.verdict(cls);
        if why.is_none() && cls.intersects(Cmd::MOTION | Cmd::EMISSION) {
            let st = self.state.lock();
            if st.latch {
                why = Some(format!(
                    "halted ({}): start a new action first",
                    st.latch_reason
                ));
            }
        }
        why
    }

    fn main_guard(&self, req: &Request) -> Result<(), ControllerError> {
        let cls = classify_request(req, self.guarded_outputs());
        if cls == Cmd::READ {
            return Ok(());
        }
        let mut why = self.check_state_and_latch(cls);
        let (lost, veto) = {
            let st = self.state.lock();
            (st.lost, st.request_veto.clone())
        };
        if why.is_none() && lost && cls != Cmd::HALT {
            why = Some(
                "the card does not answer (link lost): only halt commands are sent".to_string(),
            );
        }
        if why.is_none()
            && cls.intersects(Cmd::MOTION | Cmd::EMISSION)
            && let Some(v) = veto
        {
            why = v();
        }
        if req.func == rslaser_protocol::Func::Write as u8 && req.addr == F::REG_FIFO_DATA {
            self.fifo_frames.fetch_add(1, Ordering::Relaxed);
            if cls.contains(Cmd::EMISSION) {
                self.fifo_emitting.fetch_add(1, Ordering::Relaxed);
            }
            if let Some(ref w) = why {
                let mut f = BTreeMap::new();
                f.insert("cls".into(), cls.label());
                f.insert("addr".into(), req.addr.to_string());
                f.insert(
                    "words".into(),
                    format!("{:?}", &req.values[..req.values.len().min(8)]),
                );
                f.insert("refused".into(), w.clone());
                self.audit_event("command", AuditLevel::Warning, f);
            }
        } else {
            let mut f = BTreeMap::new();
            f.insert("cls".into(), cls.label());
            f.insert("func".into(), req.func.to_string());
            f.insert("addr".into(), req.addr.to_string());
            f.insert(
                "words".into(),
                format!("{:?}", &req.values[..req.values.len().min(16)]),
            );
            if let Some(ref w) = why {
                f.insert("refused".into(), w.clone());
            }
            let lvl = if why.is_some() {
                AuditLevel::Warning
            } else {
                AuditLevel::Info
            };
            self.audit_event("command", lvl, f);
        }
        if let Some(w) = why {
            {
                let mut st = self.state.lock();
                st.refused.push((unix_now_s(), cls.label(), w.clone()));
                if st.refused.len() > 100 {
                    let extra = st.refused.len() - 100;
                    st.refused.drain(0..extra);
                }
            }
            return Err(CommandRefused::new(w, cls).into_controller_error());
        }
        Ok(())
    }

    fn halt_guard(&self, req: &Request) -> Result<(), ControllerError> {
        let cls = classify_request(req, self.guarded_outputs());
        let is_hb = cls == Cmd::IO && self.is_heartbeat_req(req);
        if cls != Cmd::READ && cls != Cmd::HALT && !is_hb {
            return Err(CommandRefused::new(
                format!("the halt channel carries halts only ({})", cls.label()),
                cls,
            )
            .into_controller_error());
        }
        if cls != Cmd::READ && !is_hb {
            let mut f = BTreeMap::new();
            f.insert("cls".into(), cls.label());
            f.insert("func".into(), req.func.to_string());
            f.insert("addr".into(), req.addr.to_string());
            f.insert(
                "words".into(),
                format!("{:?}", &req.values[..req.values.len().min(16)]),
            );
            f.insert("channel".into(), "halt".into());
            self.audit_event("command", AuditLevel::Info, f);
        }
        Ok(())
    }

    fn halt_channel(&self) -> Option<Arc<MotionController>> {
        let ch = self.channels.lock();
        if let Some(h) = ch.halt.clone() {
            if h.cfg.transport == TransportKind::Tcp && !h.is_open() {
                let _ = h.open();
            }
            Some(h)
        } else {
            ch.main.clone()
        }
    }

    fn mark_halt(&self, reason: &str, latch: bool) {
        self.halt_count.fetch_add(1, Ordering::SeqCst);
        if latch {
            let mut st = self.state.lock();
            st.latch = true;
            st.latch_reason = reason.to_string();
        }
    }

    fn send_halt(&self, reason: &str, pause: bool) -> HaltResult {
        let mc = self.halt_channel();
        let res = match &mc {
            None => HaltResult {
                reason: reason.to_string(),
                steps: vec![HaltStepResult {
                    name: "connection".to_string(),
                    ok: false,
                    error: "not connected".to_string(),
                }],
                t0: SystemClock::now_s(),
                t1: SystemClock::now_s(),
                channel: "none".to_string(),
            },
            Some(ch) => {
                let hp = (self.state.lock().halt_params_fn.clone())();
                let is_halt_ch = self
                    .channels
                    .lock()
                    .halt
                    .as_ref()
                    .is_some_and(|h| Arc::ptr_eq(h, ch));
                let _g = self.halt_lock.lock();
                run_halt_on(
                    ch,
                    &hp,
                    reason,
                    pause,
                    if is_halt_ch { "halt" } else { "main" },
                )
            }
        };
        let failed: Vec<String> = res
            .steps
            .iter()
            .filter(|s| !s.ok)
            .map(|s| s.name.clone())
            .collect();
        let mut f = BTreeMap::new();
        f.insert("reason".into(), reason.to_string());
        f.insert("ok".into(), res.ok().to_string());
        f.insert("pause".into(), pause.to_string());
        f.insert("channel".into(), res.channel.clone());
        f.insert(
            "ms".into(),
            format!("{:.1}", (res.duration_s() * 10000.0).round() / 10.0),
        );
        if !failed.is_empty() {
            f.insert("failed".into(), format!("{failed:?}"));
        }
        self.audit_event("halt", AuditLevel::Warning, f);
        {
            let mut st = self.state.lock();
            st.halts.push(res.clone());
            if st.halts.len() > 50 {
                let extra = st.halts.len() - 50;
                st.halts.drain(0..extra);
            }
            if !res.ok() && mc.is_some() && !pause {
                let base = reason.strip_suffix(" (repeat)").unwrap_or(reason);
                st.retry = Some((base.to_string(), pause));
            } else if res.ok() {
                st.retry = None;
            }
        }
        res
    }

    fn polling_streamer(&self) -> bool {
        let st = self.state.lock();
        st.streaming.as_deref() == Some("thread")
            || (st.streaming.as_deref() == Some("process") && st.child_seen > 0.0)
    }

    fn link_age_s(&self, now: Option<f64>) -> f64 {
        let now = now.unwrap_or_else(|| self.clock.monotonic());
        let (streaming, child_seen, epoch) = {
            let st = self.state.lock();
            (st.streaming.clone(), st.child_seen, st.link_epoch)
        };
        if streaming.as_deref() == Some("process") && child_seen > 0.0 {
            return (now - child_seen).max(0.0);
        }
        let Some(mc) = self.channels.lock().main.clone() else {
            return 0.0;
        };
        let (last_ok, last_sent) = {
            let t = mc.telemetry.lock();
            (t.last_ok, t.last_sent)
        };
        if last_ok <= 0.0 {
            return 0.0;
        }
        if !self.polling_streamer() {
            if last_sent <= last_ok {
                return 0.0;
            }
            return (now - last_ok.max(epoch)).max(0.0);
        }
        (now - last_ok).max(0.0)
    }

    fn deadline_s(&self) -> f64 {
        let st = self.state.lock();
        if st.streaming.as_deref() == Some("process") && st.child_seen > 0.0 {
            st.child_deadline_ms / 1000.0
        } else if st.streaming.as_deref() == Some("thread")
            || (st.streaming.as_deref() == Some("process") && st.child_seen > 0.0)
        {
            st.link_deadline_ms / 1000.0
        } else {
            st.idle_link_deadline_ms / 1000.0
        }
    }

    fn tick_link(&self, now: f64) {
        let Some(mc) = self.channels.lock().main.clone() else {
            return;
        };
        let (last_ok, last_sent, pending, requests, timeouts, resends, stale, worst_s, read_tmo) = {
            let t = mc.telemetry.lock();
            (
                t.last_ok,
                t.last_sent,
                t.pending,
                t.requests,
                t.timeouts,
                t.resends,
                t.stale,
                t.worst_reply_s,
                t.read_timeout_ms,
            )
        };
        if last_ok <= 0.0 {
            return;
        }
        let age = self.link_age_s(Some(now));
        let deadline = self.deadline_s();
        if age > deadline {
            let cb_opt = {
                let mut st = self.state.lock();
                if !st.lost {
                    st.lost = true;
                    st.link_ok = false;
                    mc.telemetry.lock().link_lost = true;
                    let mode = if st.streaming.is_some() {
                        "streaming"
                    } else {
                        "idle"
                    };
                    let mut why = format!(
                        "no reply from the card for {:.0} ms ({mode}, deadline {:.0} ms)",
                        age * 1000.0,
                        deadline * 1000.0
                    );
                    if !(st.streaming.as_deref() == Some("process") && st.child_seen > 0.0) {
                        let detail = link_lost_detail(pending, now, last_sent, 0.0);
                        why.push_str(&format!(": {detail}"));
                    }
                    let cb = st.on_link_lost.clone();
                    Some((why, cb))
                } else {
                    None
                }
            };
            if let Some((why, cb)) = cb_opt {
                let mut f = BTreeMap::new();
                f.insert("status".into(), "lost".into());
                f.insert("age_ms".into(), format!("{:.0}", (age * 1000.0).round()));
                f.insert("requests".into(), requests.to_string());
                f.insert("timeouts".into(), timeouts.to_string());
                f.insert("resends".into(), resends.to_string());
                self.audit_event("link", AuditLevel::Error, f);
                if let Some(on_lost) = cb {
                    on_lost(&why);
                }
            }
        } else {
            let restored = {
                let mut st = self.state.lock();
                st.link_ok = true;
                if st.lost {
                    st.lost = false;
                    mc.telemetry.lock().link_lost = false;
                    st.on_link_restored.clone()
                } else {
                    None
                }
            };
            if let Some(on_restored) = restored {
                let mut f = BTreeMap::new();
                f.insert("status".into(), "restored".into());
                self.audit_event("link", AuditLevel::Info, f);
                on_restored();
            }
        }
        // Periodic link_quality audit
        let emit_q = {
            let mut st = self.state.lock();
            let (prev_n, prev_t) = st.quality;
            if timeouts != prev_n && (prev_t == 0.0 || now - prev_t >= LINK_QUALITY_EVERY_S) {
                st.quality = (timeouts, now);
                true
            } else {
                false
            }
        };
        if emit_q {
            let mut f = BTreeMap::new();
            f.insert("requests".into(), requests.to_string());
            f.insert("timeouts".into(), timeouts.to_string());
            f.insert("resends".into(), resends.to_string());
            f.insert("stale".into(), stale.to_string());
            f.insert(
                "worst_reply_ms".into(),
                format!("{:.1}", (worst_s * 10000.0).round() / 10.0),
            );
            f.insert("read_retry_ms".into(), format!("{read_tmo:?}"));
            self.audit_event("link_quality", AuditLevel::Warning, f);
        }
    }

    fn heartbeat_write(&self, on: bool) {
        let port = self.state.lock().heartbeat_output;
        if port == 0 {
            return;
        }
        let Some(mc) = self.halt_channel() else {
            return;
        };
        match mc.set_output(port, on) {
            Ok(()) => {
                self.state.lock().hb_state = on;
                self.heartbeat_toggles.fetch_add(1, Ordering::Relaxed);
            }
            Err(_) => {
                self.heartbeat_errors.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn tick_heartbeat(&self, now: f64) {
        let (hb_out, hb_hz, hb_state, hb_next, lost, held) = {
            let st = self.state.lock();
            (
                st.heartbeat_output,
                st.heartbeat_hz,
                st.hb_state,
                st.hb_next,
                st.lost,
                st.heartbeat_held,
            )
        };
        if hb_out == 0 || hb_hz <= 0.0 {
            return;
        }
        let connected = self.channels.lock().main.is_some();
        let fstate = self.fsm.state();
        let alive = connected && !fstate.is_faulted() && !fstate.is_offline() && !lost && !held;
        if !alive {
            if hb_state {
                self.heartbeat_write(false);
            }
            self.state.lock().hb_next = 0.0;
            return;
        }
        if now >= hb_next {
            let half = 1.0 / (2.0 * hb_hz);
            let next = if now - hb_next < half && hb_next > 0.0 {
                hb_next + half
            } else {
                now + half
            };
            self.state.lock().hb_next = next;
            self.heartbeat_write(!hb_state);
        }
    }

    fn set_read_retry(&self) {
        let (l, idle) = {
            let st = self.state.lock();
            (st.link_deadline_ms, st.idle_link_deadline_ms)
        };
        if let Some(mc) = self.channels.lock().main.clone() {
            mc.set_read_timeout_ms(Some(read_retry_ms(l, Some(idle))));
        }
    }
}

fn unix_now_s() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[derive(Debug, Clone)]
pub struct SupervisorConfig {
    pub halt_timeout_ms: u32,
    pub halt_sends: u32,
    pub link_deadline_ms: f64,
    pub idle_link_deadline_ms: f64,
    pub monitor_s: f64,
    pub halt_retry_s: f64,
    pub heartbeat_output: u8,
    pub heartbeat_hz: f64,
}

impl Default for SupervisorConfig {
    fn default() -> Self {
        Self {
            halt_timeout_ms: 40,
            halt_sends: 2,
            link_deadline_ms: 150.0,
            idle_link_deadline_ms: 1500.0,
            monitor_s: 0.05,
            halt_retry_s: 0.5,
            heartbeat_output: 0,
            heartbeat_hz: 5.0,
        }
    }
}

#[derive(Clone)]
pub struct SafetySupervisor {
    inner: Arc<SupervisorInner>,
}

impl SafetySupervisor {
    pub fn new(
        fsm: Arc<SafetyFsm>,
        cfg: SupervisorConfig,
        clock: Option<Arc<dyn Clock>>,
        manual_clock: Option<Arc<ManualClock>>,
    ) -> Self {
        let clock: Arc<dyn Clock> = clock.unwrap_or_else(|| Arc::new(SystemClock::new()));
        Self {
            inner: Arc::new(SupervisorInner {
                fsm,
                clock,
                manual_clock,
                halt_timeout_ms: cfg.halt_timeout_ms,
                halt_sends: cfg.halt_sends.max(1),
                monitor_s: cfg.monitor_s,
                halt_retry_s: cfg.halt_retry_s,
                channels: Mutex::new(Channels {
                    main: None,
                    halt: None,
                }),
                state: Mutex::new(SupState {
                    guarded: 0,
                    guarded_fn: None,
                    halt_params_fn: Arc::new(HaltParams::default),
                    on_link_lost: None,
                    on_link_restored: None,
                    request_veto: None,
                    link_factory: None,
                    audit: None,
                    latch: false,
                    latch_reason: String::new(),
                    streaming: None,
                    child_seen: 0.0,
                    link_ok: false,
                    lost: false,
                    link_deadline_ms: cfg.link_deadline_ms,
                    idle_link_deadline_ms: cfg.idle_link_deadline_ms,
                    child_deadline_ms: 500.0,
                    heartbeat_output: cfg.heartbeat_output,
                    heartbeat_hz: cfg.heartbeat_hz,
                    hb_state: false,
                    hb_next: 0.0,
                    heartbeat_held: false,
                    link_epoch: 0.0,
                    retry: None,
                    halts: Vec::new(),
                    refused: Vec::new(),
                    quality: (0, 0.0),
                    v_next_tick: 0.0,
                    v_next_retry: 0.0,
                }),
                halt_lock: Mutex::new(()),
                main_ring: Arc::new(Mutex::new(VecDeque::with_capacity(FRAME_RING))),
                halt_ring: Arc::new(Mutex::new(VecDeque::with_capacity(FRAME_RING))),
                unanswered: Arc::new(Mutex::new(VecDeque::with_capacity(UNANSWERED_RING))),
                halt_count: AtomicU64::new(0),
                fifo_frames: AtomicU64::new(0),
                fifo_emitting: AtomicU64::new(0),
                heartbeat_toggles: AtomicU64::new(0),
                heartbeat_errors: AtomicU64::new(0),
                mon_stop: Arc::new(AtomicBool::new(false)),
                mon_thread: Mutex::new(None),
                virtual_listener_id: Mutex::new(None),
                soon_halts: Mutex::new(Vec::new()),
            }),
        }
    }

    pub fn card(&self) -> CardHandle {
        CardHandle {
            inner: Arc::clone(&self.inner),
        }
    }

    pub fn fsm(&self) -> &Arc<SafetyFsm> {
        &self.inner.fsm
    }

    pub fn set_audit_logger(&self, logger: Option<Arc<AuditLogger>>) {
        self.inner.state.lock().audit = logger;
    }

    pub fn set_link_factory(&self, factory: Option<LinkFactory>) {
        self.inner.state.lock().link_factory = factory;
    }

    pub fn set_guarded_outputs(&self, mask: u32) {
        self.inner.state.lock().guarded = mask;
    }

    pub fn set_guarded_fn(&self, fn_mask: Option<GuardedMaskFn>) {
        self.inner.state.lock().guarded_fn = fn_mask;
    }

    pub fn set_halt_params_fn(&self, fn_params: HaltParamsFn) {
        self.inner.state.lock().halt_params_fn = fn_params;
    }

    pub fn set_link_callbacks(
        &self,
        on_lost: Option<LinkCallback>,
        on_restored: Option<RestoredCallback>,
    ) {
        let mut st = self.inner.state.lock();
        st.on_link_lost = on_lost;
        st.on_link_restored = on_restored;
    }

    pub fn set_request_veto(&self, veto: Option<VetoFn>) {
        self.inner.state.lock().request_veto = veto;
    }

    pub fn guarded_outputs(&self) -> u32 {
        self.inner.guarded_outputs()
    }

    pub fn is_heartbeat_request(&self, req: &Request) -> bool {
        self.inner.is_heartbeat_req(req)
    }

    pub fn connected(&self) -> bool {
        self.inner.channels.lock().main.is_some()
    }

    pub fn open(&self, cfg: TransportConfig, pulses_per_mm: f64) -> CardHandle {
        self.close();
        let lf = self.inner.state.lock().link_factory.clone();
        let main_link = lf.as_ref().map(|f| f());
        let halt_link = lf.as_ref().map(|f| f());

        let inner_g = Arc::clone(&self.inner);
        let main_guard: GuardFn = Arc::new(move |req| inner_g.main_guard(req));
        let inner_rg = Arc::clone(&self.inner);
        let resend_guard: ResendGuardFn = Arc::new(move |req| {
            let n = inner_rg.halt_count.load(Ordering::SeqCst);
            let req_c = req.clone();
            let inner_c = Arc::clone(&inner_rg);
            let chk: ResendCheckFn = Box::new(move || {
                let cls = classify_request(&req_c, inner_c.guarded_outputs());
                if !cls.intersects(Cmd::MOTION | Cmd::EMISSION) {
                    return Ok(());
                }
                let why = if inner_c.halt_count.load(Ordering::SeqCst) != n {
                    let lr = inner_c.state.lock().latch_reason.clone();
                    Some(format!(
                        "halted since it was sent ({}): not sent again",
                        if lr.is_empty() { "halt" } else { &lr }
                    ))
                } else {
                    inner_c.check_state_and_latch(cls)
                };
                if let Some(w) = why {
                    let mut f = BTreeMap::new();
                    f.insert("cls".into(), cls.label());
                    f.insert("func".into(), req_c.func.to_string());
                    f.insert("addr".into(), req_c.addr.to_string());
                    f.insert("refused".into(), w.clone());
                    f.insert("resend".into(), "true".into());
                    inner_c.audit_event("command", AuditLevel::Warning, f);
                    return Err(CommandRefused::new(w, cls).into_controller_error());
                }
                Ok(())
            });
            Some(chk)
        });

        let mc = Arc::new(MotionController::new(
            cfg.clone(),
            pulses_per_mm,
            Arc::clone(&self.inner.clock),
            "main",
            Arc::clone(&self.inner.main_ring),
            Arc::clone(&self.inner.unanswered),
            main_link,
            Some(main_guard),
        ));
        mc.set_resend_guard(Some(resend_guard));

        let mut hcfg = cfg;
        hcfg.timeout_ms = self.inner.halt_timeout_ms;
        hcfg.fifo_time_ms = self.inner.halt_timeout_ms * self.inner.halt_sends;
        hcfg.max_recv = 1;
        let inner_hg = Arc::clone(&self.inner);
        let halt_guard: GuardFn = Arc::new(move |req| inner_hg.halt_guard(req));
        let hmc = Arc::new(MotionController::new(
            hcfg,
            pulses_per_mm,
            Arc::clone(&self.inner.clock),
            "halt",
            Arc::clone(&self.inner.halt_ring),
            Arc::new(Mutex::new(VecDeque::new())),
            halt_link,
            Some(halt_guard),
        ));

        {
            let mut ch = self.inner.channels.lock();
            ch.main = Some(mc);
            ch.halt = Some(hmc);
        }
        self.inner.set_read_retry();
        {
            let mut st = self.inner.state.lock();
            st.quality = (0, 0.0);
            st.latch = false;
            st.link_ok = false;
            st.lost = false;
            st.hb_next = 0.0;
        }
        self.card()
    }

    pub fn open_child(
        cfg: TransportConfig,
        pulses_per_mm: f64,
        policy: ChildPolicy,
        cancel_flag: Arc<AtomicBool>,
        halted_flag: Arc<AtomicBool>,
    ) -> (SafetySupervisor, CardHandle) {
        let fsm = Arc::new(SafetyFsm::new(None));
        fsm.connected();
        if policy.armed {
            let _ = fsm.arm();
            let _ = fsm.job_started(true);
        } else {
            let _ = fsm.job_started(false);
        }
        let sup_cfg = SupervisorConfig {
            halt_timeout_ms: policy.halt_timeout_ms,
            halt_sends: 2,
            link_deadline_ms: policy.link_deadline_ms,
            idle_link_deadline_ms: policy.child_deadline_ms,
            monitor_s: 0.05,
            halt_retry_s: 0.5,
            heartbeat_output: 0,
            heartbeat_hz: 0.0,
        };
        let sup = SafetySupervisor::new(fsm, sup_cfg, None, None);
        sup.set_guarded_outputs(policy.guarded);
        let hp = policy.halt.clone();
        sup.set_halt_params_fn(Arc::new(move || hp.clone()));
        let cancel_c = Arc::clone(&cancel_flag);
        let halted_c = Arc::clone(&halted_flag);
        sup.set_request_veto(Some(Arc::new(move || {
            if cancel_c.load(Ordering::SeqCst) || halted_c.load(Ordering::SeqCst) {
                Some("the job was cancelled or halted".to_string())
            } else {
                None
            }
        })));
        let handle = sup.open(cfg, pulses_per_mm);
        if let Some(mc) = sup.inner.channels.lock().main.clone() {
            mc.set_read_timeout_ms(Some(policy.read_retry_ms));
            mc.touch_last_ok();
        }
        (sup, handle)
    }

    pub fn close(&self) {
        let _ = self.wait_halts(Duration::from_secs(10));
        self.stop_monitor();
        let (main, halt) = {
            let mut ch = self.inner.channels.lock();
            (ch.main.take(), ch.halt.take())
        };
        if let Some(m) = main {
            m.close();
        }
        if let Some(h) = halt {
            h.close();
        }
        self.inner.state.lock().streaming = None;
    }

    pub fn set_link_deadline_ms(&self, ms: f64) {
        self.inner.state.lock().link_deadline_ms = ms;
        self.inner.set_read_retry();
    }

    pub fn link_deadline_ms(&self) -> f64 {
        self.inner.state.lock().link_deadline_ms
    }

    pub fn set_idle_link_deadline_ms(&self, ms: f64) {
        self.inner.state.lock().idle_link_deadline_ms = ms;
        self.inner.set_read_retry();
    }

    pub fn idle_link_deadline_ms(&self) -> f64 {
        self.inner.state.lock().idle_link_deadline_ms
    }

    pub fn set_child_deadline_ms(&self, ms: f64) {
        self.inner.state.lock().child_deadline_ms = ms;
    }

    pub fn child_deadline_ms(&self) -> f64 {
        self.inner.state.lock().child_deadline_ms
    }

    pub fn set_streaming(&self, mode: Option<&str>) {
        self.inner.state.lock().streaming = mode.map(str::to_string);
    }

    pub fn touch_child_seen(&self) {
        let now = self.inner.clock.monotonic();
        self.inner.state.lock().child_seen = now;
    }

    pub fn reset_child_seen(&self) {
        self.inner.state.lock().child_seen = 0.0;
    }

    pub fn child_seen(&self) -> f64 {
        self.inner.state.lock().child_seen
    }

    pub fn last_ok(&self) -> f64 {
        self.inner
            .channels
            .lock()
            .main
            .as_ref()
            .map(|mc| mc.telemetry.lock().last_ok)
            .unwrap_or(0.0)
    }

    pub fn set_link_ok(&self, ok: bool) {
        self.inner.state.lock().link_ok = ok;
    }

    pub fn link_ok(&self) -> bool {
        self.inner.state.lock().link_ok
    }

    pub fn link_lost(&self) -> bool {
        self.inner.state.lock().lost
    }

    pub fn link_age_s(&self, now: Option<f64>) -> f64 {
        self.inner.link_age_s(now)
    }

    pub fn deadline_s(&self) -> f64 {
        self.inner.deadline_s()
    }

    pub fn polling_streamer(&self) -> bool {
        self.inner.polling_streamer()
    }

    pub fn clear_latch(&self, why: &str) {
        let cleared = {
            let mut st = self.inner.state.lock();
            if st.latch {
                st.latch = false;
                true
            } else {
                false
            }
        };
        if cleared {
            let mut f = BTreeMap::new();
            f.insert("cleared_by".into(), why.to_string());
            self.inner.audit_event("halt_latch", AuditLevel::Info, f);
        }
    }

    pub fn is_halted(&self) -> bool {
        self.inner.state.lock().latch
    }

    pub fn halt_count(&self) -> u64 {
        self.inner.halt_count.load(Ordering::SeqCst)
    }

    pub fn fifo_frames(&self) -> u64 {
        self.inner.fifo_frames.load(Ordering::Relaxed)
    }

    pub fn fifo_emitting(&self) -> u64 {
        self.inner.fifo_emitting.load(Ordering::Relaxed)
    }

    pub fn refused(&self) -> Vec<(f64, String, String)> {
        self.inner.state.lock().refused.clone()
    }

    pub fn halts(&self) -> Vec<HaltResult> {
        self.inner.state.lock().halts.clone()
    }

    pub fn recent_frames(&self) -> Vec<FrameEntry> {
        let mut out: Vec<FrameEntry> = self
            .inner
            .main_ring
            .lock()
            .iter()
            .chain(self.inner.halt_ring.lock().iter())
            .cloned()
            .collect();
        out.sort_by(|a, b| a.timestamp_s.total_cmp(&b.timestamp_s));
        out
    }

    pub fn link_stats(&self) -> LinkStats {
        let idle = self.inner.state.lock().idle_link_deadline_ms;
        let unanswered = self.inner.unanswered.lock().iter().cloned().collect();
        if let Some(mc) = self.inner.channels.lock().main.clone() {
            let t = mc.telemetry.lock();
            LinkStats {
                requests: t.requests,
                timeouts: t.timeouts,
                resends: t.resends,
                stale: t.stale,
                worst_reply_ms: (t.worst_reply_s * 10000.0).round() / 10.0,
                read_retry_ms: t.read_timeout_ms,
                timeout_ms: mc.cfg.timeout_ms,
                idle_link_deadline_ms: idle,
                unanswered,
            }
        } else {
            LinkStats {
                idle_link_deadline_ms: idle,
                unanswered,
                ..LinkStats::default()
            }
        }
    }

    pub fn heartbeat_status(&self) -> HeartbeatStatus {
        let st = self.inner.state.lock();
        HeartbeatStatus {
            output: st.heartbeat_output,
            hz: st.heartbeat_hz,
            toggles: self.inner.heartbeat_toggles.load(Ordering::Relaxed),
            errors: self.inner.heartbeat_errors.load(Ordering::Relaxed),
            held: st.heartbeat_held,
            active: st.heartbeat_output > 0
                && !self.inner.fsm.state().is_faulted()
                && !self.inner.fsm.state().is_offline()
                && !st.lost
                && !st.heartbeat_held,
        }
    }

    pub fn set_heartbeat_output(&self, output: u8) {
        let (prev, was_on) = {
            let st = self.inner.state.lock();
            (st.heartbeat_output, st.hb_state)
        };
        if prev == output {
            return;
        }
        if prev > 0 && was_on {
            self.inner.heartbeat_write(false);
        }
        let mut st = self.inner.state.lock();
        st.heartbeat_output = output;
        st.hb_state = false;
        st.hb_next = 0.0;
    }

    pub fn set_heartbeat_hz(&self, hz: f64) {
        let mut st = self.inner.state.lock();
        st.heartbeat_hz = hz;
        st.hb_next = 0.0;
    }

    pub fn set_heartbeat_held(&self, held: bool) {
        self.inner.state.lock().heartbeat_held = held;
    }

    pub fn safe_halt(&self, reason: &str, pause: bool, latch: bool) -> HaltResult {
        self.inner.mark_halt(reason, latch);
        self.inner.send_halt(reason, pause)
    }

    pub fn safe_halt_soon(&self, reason: &str, pause: bool, latch: bool) -> Arc<AtomicBool> {
        self.inner.mark_halt(reason, latch);
        let done = Arc::new(AtomicBool::new(false));
        self.inner.soon_halts.lock().push(Arc::clone(&done));
        let inner = Arc::clone(&self.inner);
        let reason_s = reason.to_string();
        let done_c = Arc::clone(&done);
        let _ = thread::Builder::new()
            .name("rslaser-halt".to_string())
            .spawn(move || {
                let _ = inner.send_halt(&reason_s, pause);
                done_c.store(true, Ordering::SeqCst);
                inner
                    .soon_halts
                    .lock()
                    .retain(|d| !d.load(Ordering::SeqCst));
            });
        done
    }

    pub fn wait_halts(&self, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        loop {
            let pending: Vec<Arc<AtomicBool>> = self.inner.soon_halts.lock().clone();
            if pending.is_empty() || pending.iter().all(|d| d.load(Ordering::SeqCst)) {
                return true;
            }
            if Instant::now() >= end {
                return false;
            }
            thread::sleep(Duration::from_millis(2));
        }
    }

    pub fn start_monitor(&self) {
        if let Some(mclk) = self.inner.manual_clock.clone() {
            let mut lid = self.inner.virtual_listener_id.lock();
            if lid.is_some() {
                return;
            }
            {
                let mut st = self.inner.state.lock();
                let now = mclk.monotonic();
                st.v_next_tick = now + self.inner.monitor_s;
                st.v_next_retry = 0.0;
                st.hb_next = 0.0;
            }
            let inner = Arc::clone(&self.inner);
            let id = mclk.add_listener(Arc::new(move |now| {
                if inner.channels.lock().main.is_none() {
                    return;
                }
                let do_tick = {
                    let mut st = inner.state.lock();
                    if now >= st.v_next_tick {
                        st.v_next_tick = now + inner.monitor_s;
                        true
                    } else {
                        false
                    }
                };
                if do_tick {
                    inner.tick_link(now);
                    let retry = {
                        let mut st = inner.state.lock();
                        if let Some((r, p)) = st.retry.clone()
                            && now >= st.v_next_retry
                        {
                            st.v_next_retry = now + inner.halt_retry_s;
                            Some((r, p))
                        } else {
                            None
                        }
                    };
                    if let Some((r, p)) = retry {
                        inner.mark_halt(&format!("{r} (repeat)"), false);
                        let _ = inner.send_halt(&format!("{r} (repeat)"), p);
                    }
                }
                inner.tick_heartbeat(now);
            }));
            *lid = Some(id);
            return;
        }

        let mut mt = self.inner.mon_thread.lock();
        if mt.is_some() {
            return;
        }
        self.inner.mon_stop.store(false, Ordering::SeqCst);
        let inner = Arc::clone(&self.inner);
        let stop = Arc::clone(&self.inner.mon_stop);
        let handle = thread::Builder::new()
            .name("rslaser-safety".to_string())
            .spawn(move || {
                let mut next_tick = inner.clock.monotonic() + inner.monitor_s;
                let mut next_retry = 0.0;
                let mut late = 0.0;
                let mut t_late = inner.clock.monotonic();
                while !stop.load(Ordering::SeqCst) {
                    let (hb_out, hb_hz, hb_next) = {
                        let st = inner.state.lock();
                        (st.heartbeat_output, st.heartbeat_hz, st.hb_next)
                    };
                    let mut due = next_tick;
                    if hb_out > 0 && hb_hz > 0.0 && hb_next > 0.0 {
                        due = due.min(hb_next);
                    }
                    let t0 = inner.clock.monotonic();
                    late *= 0.5_f64.powf((t0 - t_late) / LATE_HALF_LIFE_S);
                    t_late = t0;
                    let req = due - t0 - late - MONITOR_SLICE_S;
                    let slept = if req >= 0.001 {
                        thread::sleep(Duration::from_secs_f64(req));
                        let now = inner.clock.monotonic();
                        late = late.max(now - t0 - req).min(LATE_MAX_S);
                        req
                    } else {
                        let s = (due - t0).clamp(0.0, MONITOR_SLICE_S);
                        if s > 0.0 {
                            thread::sleep(Duration::from_secs_f64(s));
                        }
                        s
                    };
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let now = inner.clock.monotonic();
                    if now - t0 - slept > HOST_STALL_S && !inner.polling_streamer() {
                        inner.state.lock().link_epoch = now;
                    }
                    if now < due {
                        continue;
                    }
                    if now >= next_tick {
                        next_tick = now + inner.monitor_s;
                        inner.tick_link(now);
                        let now2 = inner.clock.monotonic();
                        let retry = {
                            let st = inner.state.lock();
                            if now2 >= next_retry {
                                st.retry.clone()
                            } else {
                                None
                            }
                        };
                        if let Some((r, p)) = retry {
                            next_retry = now2 + inner.halt_retry_s;
                            inner.mark_halt(&format!("{r} (repeat)"), false);
                            let _ = inner.send_halt(&format!("{r} (repeat)"), p);
                        }
                    }
                    inner.tick_heartbeat(inner.clock.monotonic());
                }
            })
            .ok();
        *mt = handle;
    }

    pub fn stop_monitor(&self) {
        if let Some(mclk) = &self.inner.manual_clock
            && let Some(id) = self.inner.virtual_listener_id.lock().take()
        {
            mclk.remove_listener(id);
        }
        self.inner.mon_stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.inner.mon_thread.lock().take() {
            let _ = h.join();
        }
        let (hb_out, hb_on) = {
            let st = self.inner.state.lock();
            (st.heartbeat_output, st.hb_state)
        };
        if hb_out > 0 && hb_on {
            self.inner.heartbeat_write(false);
        }
    }
}

impl rslaser_hal::AuxRegisterBridge for CardHandle {
    fn read_regs(&mut self, addr: u32, count: u16) -> Result<Vec<u32>, rslaser_hal::HalError> {
        CardHandle::read_regs(self, addr, count)
            .map_err(|e| rslaser_hal::HalError::Device(e.to_string()))
    }

    fn write_regs(&mut self, addr: u32, values: &[u32]) -> Result<(), rslaser_hal::HalError> {
        CardHandle::write_regs(self, addr, values)
            .map_err(|e| rslaser_hal::HalError::Device(e.to_string()))
    }

    fn send_aux_op(&mut self, op: u32, params: &[u32]) -> Result<Vec<u32>, rslaser_hal::HalError> {
        if op == 0x26 {
            let Some(&addr) = params.first() else {
                return Err(rslaser_hal::HalError::Protocol(
                    "aux op 0x26 missing target address".into(),
                ));
            };
            let data: Vec<u8> = params[1..].iter().map(|&v| (v & 0xFF) as u8).collect();
            CardHandle::write_bytes_at(self, addr, &data)
                .map_err(|e| rslaser_hal::HalError::Device(e.to_string()))?;
            return Ok(Vec::new());
        }
        let mut words = Vec::with_capacity(1 + params.len());
        words.push(op);
        words.extend_from_slice(params);
        CardHandle::command(self, &words)
            .map_err(|e| rslaser_hal::HalError::Device(e.to_string()))?;
        Ok(Vec::new())
    }
}
