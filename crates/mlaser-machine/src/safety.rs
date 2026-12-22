//! Safety state machine and direction-aware outgoing-command policy.
//! Mirrors `rebuild/mlaser/machine/safety.py` (`docs/SAFETY.md` §2-§3), using a
//! data-carrying [`SafetyState`] enum so illegal `Fault + armed` and `Offline + armed`
//! states are unrepresentable at compile time.

use bitflags::bitflags;
use mlaser_protocol::frames::{self as F, Request};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

pub const SYS_RESET: u32 = 5;
pub const OP_HOME: u32 = 2;
pub const CMD_FOLLOWER_CANCEL: u32 = 101;
pub const FOLLOW_STOP: u32 = 5;

/// Timestamped fault details latched until explicit operator `reset` or `offline`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FaultRecord {
    pub reason: String,
    pub timestamp_s: f64,
}

impl FaultRecord {
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            timestamp_s: unix_now_s(),
        }
    }

    pub fn at(reason: impl Into<String>, timestamp_s: f64) -> Self {
        Self {
            reason: reason.into(),
            timestamp_s,
        }
    }
}

/// Data-carrying safety state enum.
/// Illegal states such as `Fault + armed` or `Offline + armed` cannot be constructed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum SafetyState {
    Offline { latched_fault: Option<FaultRecord> },
    Disarmed,
    Armed { keep_after_next_job: bool },
    Running { armed: bool },
    Paused { armed: bool, has_breakpoint: bool },
    Fault(FaultRecord),
}

impl Default for SafetyState {
    fn default() -> Self {
        Self::Offline {
            latched_fault: None,
        }
    }
}

impl SafetyState {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Offline { .. } => "offline",
            Self::Disarmed => "disarmed",
            Self::Armed { .. } => "armed",
            Self::Running { .. } => "running",
            Self::Paused { .. } => "paused",
            Self::Fault(_) => "fault",
        }
    }

    pub const fn is_armed(&self) -> bool {
        match self {
            Self::Armed { .. } => true,
            Self::Running { armed } | Self::Paused { armed, .. } => *armed,
            Self::Offline { .. } | Self::Disarmed | Self::Fault(_) => false,
        }
    }

    pub const fn is_faulted(&self) -> bool {
        matches!(self, Self::Fault(_))
    }

    pub const fn is_offline(&self) -> bool {
        matches!(self, Self::Offline { .. })
    }

    pub const fn is_job_state(&self) -> bool {
        matches!(self, Self::Running { .. } | Self::Paused { .. })
    }

    pub const fn is_connected(&self) -> bool {
        !matches!(self, Self::Offline { .. })
    }

    pub fn fault_record(&self) -> Option<&FaultRecord> {
        match self {
            Self::Fault(rec) => Some(rec),
            Self::Offline { latched_fault } => latched_fault.as_ref(),
            _ => None,
        }
    }

    pub fn fault_reason(&self) -> Option<&str> {
        self.fault_record().map(|r| r.reason.as_str())
    }
}

bitflags! {
    /// Outgoing command classes enforced by the safety supervisor guard.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
    pub struct Cmd: u32 {
        const NONE     = 0;
        const READ     = 1;
        const HALT     = 2;
        const IO       = 4;
        const MOTION   = 8;
        const EMISSION = 16;
        const CONFIG   = 32;
    }
}

impl Cmd {
    pub fn label(self) -> String {
        let mut parts = Vec::new();
        if self.contains(Self::READ) {
            parts.push("READ");
        }
        if self.contains(Self::HALT) {
            parts.push("HALT");
        }
        if self.contains(Self::IO) {
            parts.push("IO");
        }
        if self.contains(Self::MOTION) {
            parts.push("MOTION");
        }
        if self.contains(Self::EMISSION) {
            parts.push("EMISSION");
        }
        if self.contains(Self::CONFIG) {
            parts.push("CONFIG");
        }
        if parts.is_empty() {
            "NONE".to_string()
        } else {
            parts.join("|")
        }
    }
}

#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[error("{reason}")]
pub struct SafetyRefused {
    pub reason: String,
    pub cls: Cmd,
}

impl SafetyRefused {
    pub fn new(reason: impl Into<String>, cls: Cmd) -> Self {
        Self {
            reason: reason.into(),
            cls,
        }
    }
}

/// Fail-closed guarded output mask: every output `1..=26` except `heartbeat_output`.
pub fn guarded_mask_fail_closed(heartbeat_output: u8) -> u32 {
    let hb_bit = if (1..=F::N_OUTPUTS).contains(&heartbeat_output) {
        1u32 << (heartbeat_output - 1)
    } else {
        0
    };
    F::ALL_OUTPUTS_MASK & !hb_bit
}

fn outputs_class(sub: u32, mask: u32, value: u32, guarded: u32) -> Cmd {
    let on = F::ports_of_sub_mask(sub, (mask & value) as u16);
    if (on & guarded) != 0 {
        Cmd::EMISSION
    } else if on != 0 {
        Cmd::IO
    } else {
        Cmd::HALT
    }
}

/// Classify a system command `[9999, sub, params...]` (mailbox or FIFO sys item).
pub fn classify_sys(sub: u32, params: &[u32], guarded_outputs: u32) -> Cmd {
    let p0 = params.first().copied().unwrap_or(0);
    let p1 = params.get(1).copied().unwrap_or(0);
    if sub == mlaser_protocol::SysCmd::Outputs as u32
        || sub == mlaser_protocol::SysCmd::OutputsExt as u32
    {
        return outputs_class(sub, p0, p1, guarded_outputs);
    }
    if sub == mlaser_protocol::SysCmd::Pwm as u32 || sub == mlaser_protocol::SysCmd::PwmBus as u32 {
        return if p1 != 0 { Cmd::EMISSION } else { Cmd::HALT };
    }
    if sub == mlaser_protocol::SysCmd::Da as u32 {
        return if p1 != 0 { Cmd::EMISSION } else { Cmd::HALT };
    }
    if sub == mlaser_protocol::SysCmd::LaserSync as u32 {
        return if p0 != 0 { Cmd::EMISSION } else { Cmd::HALT };
    }
    if sub == SYS_RESET {
        return Cmd::HALT;
    }
    if sub == mlaser_protocol::SysCmd::Zero as u32 || sub == mlaser_protocol::SysCmd::AxisCfg as u32
    {
        return Cmd::MOTION;
    }
    if sub == mlaser_protocol::SysCmd::JobReset as u32 {
        return Cmd::MOTION;
    }
    Cmd::CONFIG
}

/// Classify an immediate mailbox command written to register 101.
pub fn classify_mailbox(words: &[u32], guarded_outputs: u32) -> Cmd {
    let Some(&op) = words.first() else {
        return Cmd::CONFIG;
    };
    let p = &words[1..];
    if op == mlaser_protocol::Op::Sys as u32 {
        let sub = p.first().copied().unwrap_or(0);
        let rest = if p.len() > 1 { &p[1..] } else { &[] };
        return classify_sys(sub, rest, guarded_outputs);
    }
    if op == mlaser_protocol::MailboxOp::StopAxes as u32 {
        return Cmd::HALT;
    }
    if op == CMD_FOLLOWER_CANCEL && p.is_empty() {
        return Cmd::HALT;
    }
    if op == mlaser_protocol::Op::Follow as u32 {
        let sub = p.first().copied().unwrap_or(0);
        let arg1 = p.get(1).copied().unwrap_or(0);
        if sub == FOLLOW_STOP || (sub == 4 && arg1 == 0) {
            return Cmd::HALT;
        }
        return Cmd::MOTION;
    }
    Cmd::MOTION
}

/// Classify decoded FIFO `(op, params)` items.
pub fn classify_fifo_items(items: &[(u16, Vec<u32>)], guarded_outputs: u32) -> Cmd {
    let mut cls = Cmd::NONE;
    for (op, params) in items {
        if *op == mlaser_protocol::Op::Step as u16 {
            if let Some(&w1) = params.first()
                && ((w1 >> 16) & 0xFF) != 0
            {
                return Cmd::EMISSION | cls | Cmd::MOTION;
            }
            cls |= Cmd::MOTION;
        } else if *op == mlaser_protocol::Op::Sys as u16 && !params.is_empty() {
            let c = classify_sys(params[0], &params[1..], guarded_outputs);
            if c.contains(Cmd::EMISSION) {
                return Cmd::EMISSION | cls | Cmd::MOTION;
            }
            cls |= if c.contains(Cmd::CONFIG) {
                Cmd::MOTION
            } else {
                c
            };
        } else {
            cls |= Cmd::MOTION;
        }
    }
    if cls.is_empty() { Cmd::MOTION } else { cls }
}

/// Classify a single outgoing MCC100 card request.
pub fn classify_request(req: &Request, guarded_outputs: u32) -> Cmd {
    if req.func == mlaser_protocol::Func::Read as u8 {
        return Cmd::READ;
    }
    if req.func != mlaser_protocol::Func::Write as u8 {
        return Cmd::CONFIG;
    }
    match req.addr {
        F::REG_MAILBOX => classify_mailbox(&req.values, guarded_outputs),
        F::REG_FIFO_CTRL => {
            let v = req.values.first().copied().unwrap_or(0);
            if v == F::FIFO_CLEAR || v == F::FIFO_STOP {
                Cmd::HALT
            } else if v == F::FIFO_START {
                Cmd::MOTION
            } else {
                Cmd::MOTION | Cmd::CONFIG
            }
        }
        F::REG_FIFO_DATA => {
            if req.values.is_empty() {
                return Cmd::EMISSION | Cmd::MOTION;
            }
            match F::parse_fifo_items(&req.values[1..]) {
                Ok(items) => classify_fifo_items(&items, guarded_outputs),
                Err(_) => Cmd::EMISSION | Cmd::MOTION,
            }
        }
        _ => Cmd::CONFIG,
    }
}

/// True if a compiled job wire (slice of FIFO items) contains any `Cmd::EMISSION` item.
pub fn wire_emits(wire: &[Vec<u32>], guarded_outputs: u32) -> bool {
    let mut items = Vec::with_capacity(256);
    for w in wire {
        let Some(&hdr) = w.first() else { continue };
        items.push(((hdr & 0xFFFF) as u16, w[1..].to_vec()));
        if items.len() >= 256 {
            if classify_fifo_items(&items, guarded_outputs).contains(Cmd::EMISSION) {
                return true;
            }
            items.clear();
        }
    }
    !items.is_empty() && classify_fifo_items(&items, guarded_outputs).contains(Cmd::EMISSION)
}

/// Returns `None` when a command of class `cls` may be sent in `state`, else the refusal reason.
pub fn verdict(cls: Cmd, state: &SafetyState) -> Option<String> {
    if cls.contains(Cmd::EMISSION) {
        if state.is_faulted() {
            return Some("emission refused: a fault is latched".to_string());
        }
        match state {
            SafetyState::Armed { .. } | SafetyState::Running { armed: true } => {}
            _ => {
                return Some(format!(
                    "emission refused: not armed (state {})",
                    state.as_str()
                ));
            }
        }
    }
    if cls.contains(Cmd::MOTION) {
        if state.is_faulted() {
            return Some("motion refused: a fault is latched (reset it first)".to_string());
        }
        if state.is_offline() {
            return Some("motion refused: not connected".to_string());
        }
    }
    if cls.contains(Cmd::CONFIG) && state.is_job_state() {
        return Some("configuration write refused while a job is active".to_string());
    }
    if cls.contains(Cmd::IO) && state.is_offline() {
        return Some("output refused: not connected".to_string());
    }
    None
}

/// Immutable snapshot of [`SafetyFsm`] for banners, diagnostics, and the event bus.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SafetyStatus {
    pub state: SafetyState,
    pub armed: bool,
    pub fault: String,
    pub fault_t: f64,
    pub simulator: bool,
    pub dry_run: bool,
}

impl Default for SafetyStatus {
    fn default() -> Self {
        Self {
            state: SafetyState::default(),
            armed: false,
            fault: String::new(),
            fault_t: 0.0,
            simulator: false,
            dry_run: false,
        }
    }
}

impl SafetyStatus {
    pub fn banner(&self) -> &'static str {
        if self.state.is_faulted() {
            "FAULT"
        } else if self.armed {
            "ARMED"
        } else if self.dry_run {
            "DRY-RUN"
        } else if self.simulator {
            "SIMULATOR"
        } else if self.state.is_offline() {
            "OFFLINE"
        } else {
            "DISARMED"
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransitionRecord {
    pub timestamp_s: f64,
    pub from: String,
    pub to: String,
    pub reason: String,
}

pub type SafetyChangeCallback =
    Arc<dyn Fn(&SafetyState, &SafetyState, &SafetyStatus, &str) + Send + Sync>;

type Note = Option<(
    SafetyState,
    SafetyState,
    SafetyStatus,
    String,
    Option<SafetyChangeCallback>,
)>;

struct FsmInner {
    state: SafetyState,
    simulator: bool,
    dry_run: bool,
    on_change: Option<SafetyChangeCallback>,
    transitions: Vec<TransitionRecord>,
}

/// Thread-safe safety FSM. Every transition holds the lock from state read to state write,
/// and `on_change` is always called strictly outside the lock.
pub struct SafetyFsm {
    inner: Mutex<FsmInner>,
}

impl Default for SafetyFsm {
    fn default() -> Self {
        Self::new(None)
    }
}

impl SafetyFsm {
    pub fn new(on_change: Option<SafetyChangeCallback>) -> Self {
        Self {
            inner: Mutex::new(FsmInner {
                state: SafetyState::Offline {
                    latched_fault: None,
                },
                simulator: false,
                dry_run: false,
                on_change,
                transitions: Vec::new(),
            }),
        }
    }

    pub fn set_on_change(&self, cb: Option<SafetyChangeCallback>) {
        self.inner.lock().on_change = cb;
    }

    pub fn set_simulator(&self, simulator: bool) {
        self.inner.lock().simulator = simulator;
    }

    pub fn is_simulator(&self) -> bool {
        self.inner.lock().simulator
    }

    pub fn dry_run(&self) -> bool {
        self.inner.lock().dry_run
    }

    pub fn try_set_dry_run(&self, on: bool) -> Result<(), SafetyRefused> {
        let mut inner = self.inner.lock();
        if !on && inner.dry_run {
            return Err(SafetyRefused::new(
                "dry-run mode cannot be lifted on a running controller",
                Cmd::CONFIG,
            ));
        }
        inner.dry_run = on;
        Ok(())
    }

    pub fn state(&self) -> SafetyState {
        self.inner.lock().state.clone()
    }

    pub fn armed(&self) -> bool {
        self.inner.lock().state.is_armed()
    }

    pub fn faulted(&self) -> bool {
        self.inner.lock().state.is_faulted()
    }

    pub fn fault_reason(&self) -> String {
        self.inner
            .lock()
            .state
            .fault_reason()
            .unwrap_or("")
            .to_string()
    }

    pub fn status(&self) -> SafetyStatus {
        let inner = self.inner.lock();
        snapshot_status(&inner)
    }

    pub fn transitions(&self) -> Vec<TransitionRecord> {
        self.inner.lock().transitions.clone()
    }

    pub fn verdict(&self, cls: Cmd) -> Option<String> {
        let inner = self.inner.lock();
        verdict(cls, &inner.state)
    }

    fn transition_locked(
        inner: &mut FsmInner,
        new: SafetyState,
        reason: &str,
        leave_fault: bool,
    ) -> Note {
        let old = inner.state.clone();
        if old == new {
            return None;
        }
        if old.is_faulted() && !leave_fault {
            return None;
        }
        inner.state = new.clone();
        inner.transitions.push(TransitionRecord {
            timestamp_s: unix_now_s(),
            from: old.as_str().to_string(),
            to: new.as_str().to_string(),
            reason: reason.to_string(),
        });
        if inner.transitions.len() > 100 {
            let extra = inner.transitions.len() - 100;
            inner.transitions.drain(0..extra);
        }
        let st = snapshot_status(inner);
        let cb = inner.on_change.clone();
        Some((old, new, st, reason.to_string(), cb))
    }

    fn notify(note: Note) {
        if let Some((old, new, st, reason, Some(cb))) = note {
            cb(&old, &new, &st, &reason);
        }
    }

    pub fn connected(&self) {
        let note = {
            let mut inner = self.inner.lock();
            match inner.state.clone() {
                SafetyState::Offline {
                    latched_fault: Some(rec),
                } => {
                    Self::transition_locked(&mut inner, SafetyState::Fault(rec), "connected", false)
                }
                SafetyState::Fault(_) => None,
                _ => Self::transition_locked(&mut inner, SafetyState::Disarmed, "connected", false),
            }
        };
        Self::notify(note);
    }

    pub fn offline(&self, reason: &str) {
        let note = {
            let mut inner = self.inner.lock();
            let latched_fault = inner.state.fault_record().cloned();
            Self::transition_locked(
                &mut inner,
                SafetyState::Offline { latched_fault },
                reason,
                true,
            )
        };
        Self::notify(note);
    }

    pub fn arm(&self) -> Result<(), String> {
        let (res, note) = {
            let mut inner = self.inner.lock();
            if inner.dry_run {
                return Err("arming refused: laser output is disabled (dry-run mode)".to_string());
            }
            match inner.state.clone() {
                SafetyState::Fault(rec) => {
                    return Err(format!("arming refused: fault latched ({})", rec.reason));
                }
                SafetyState::Offline { .. } => {
                    return Err("arming refused: not connected".to_string());
                }
                SafetyState::Running { .. } => {
                    return Err("arming refused: a job is running".to_string());
                }
                SafetyState::Armed { .. } => (Ok(()), None),
                SafetyState::Paused {
                    armed: true,
                    has_breakpoint: _,
                } => (Ok(()), None),
                SafetyState::Paused {
                    armed: false,
                    has_breakpoint,
                } => {
                    let old = inner.state.clone();
                    let new = SafetyState::Paused {
                        armed: true,
                        has_breakpoint,
                    };
                    inner.state = new.clone();
                    let st = snapshot_status(&inner);
                    let cb = inner.on_change.clone();
                    (
                        Ok(()),
                        Some((old, new, st, "armed by operator".to_string(), cb)),
                    )
                }
                SafetyState::Disarmed => {
                    let n = Self::transition_locked(
                        &mut inner,
                        SafetyState::Armed {
                            keep_after_next_job: false,
                        },
                        "armed by operator",
                        false,
                    );
                    (Ok(()), n)
                }
            }
        };
        Self::notify(note);
        res
    }

    pub fn disarm(&self, reason: &str) -> bool {
        let (was, note) = {
            let mut inner = self.inner.lock();
            match inner.state.clone() {
                SafetyState::Armed { .. } => {
                    let n =
                        Self::transition_locked(&mut inner, SafetyState::Disarmed, reason, false);
                    (true, n)
                }
                SafetyState::Running { armed: true } => {
                    let old = inner.state.clone();
                    let new = SafetyState::Running { armed: false };
                    inner.state = new.clone();
                    let st = snapshot_status(&inner);
                    let cb = inner.on_change.clone();
                    (true, Some((old, new, st, reason.to_string(), cb)))
                }
                SafetyState::Paused {
                    armed: true,
                    has_breakpoint,
                } => {
                    let old = inner.state.clone();
                    let new = SafetyState::Paused {
                        armed: false,
                        has_breakpoint,
                    };
                    inner.state = new.clone();
                    let st = snapshot_status(&inner);
                    let cb = inner.on_change.clone();
                    (true, Some((old, new, st, reason.to_string(), cb)))
                }
                _ => (false, None),
            }
        };
        Self::notify(note);
        was
    }

    pub fn set_keep_armed_next(&self, keep: bool) -> bool {
        let mut inner = self.inner.lock();
        if let SafetyState::Armed {
            keep_after_next_job,
        } = &mut inner.state
        {
            *keep_after_next_job = keep;
            return true;
        }
        false
    }

    pub fn take_keep_armed_next(&self) -> bool {
        let mut inner = self.inner.lock();
        if let SafetyState::Armed {
            keep_after_next_job,
        } = &mut inner.state
        {
            let prev = *keep_after_next_job;
            *keep_after_next_job = false;
            return prev;
        }
        false
    }

    pub fn job_started(&self, emits: bool) -> Result<(), String> {
        let note = {
            let mut inner = self.inner.lock();
            match inner.state.clone() {
                SafetyState::Fault(rec) => {
                    return Err(format!("start refused: fault latched ({})", rec.reason));
                }
                SafetyState::Offline { .. } => {
                    return Err("start refused: not connected".to_string());
                }
                SafetyState::Running { .. } => {
                    return Err("start refused: a job is already running".to_string());
                }
                st => {
                    let armed = st.is_armed();
                    if emits && !armed {
                        return Err(
                            "start refused: the job fires the laser and the machine is not armed"
                                .to_string(),
                        );
                    }
                    Self::transition_locked(
                        &mut inner,
                        SafetyState::Running { armed },
                        "job started",
                        false,
                    )
                }
            }
        };
        Self::notify(note);
        Ok(())
    }

    pub fn job_paused(&self, has_breakpoint: bool) {
        let note = {
            let mut inner = self.inner.lock();
            if let SafetyState::Running { armed } = inner.state {
                Self::transition_locked(
                    &mut inner,
                    SafetyState::Paused {
                        armed,
                        has_breakpoint,
                    },
                    "paused",
                    false,
                )
            } else {
                None
            }
        };
        Self::notify(note);
    }

    pub fn job_resumed(&self) {
        let note = {
            let mut inner = self.inner.lock();
            if let SafetyState::Paused { armed, .. } = inner.state {
                Self::transition_locked(
                    &mut inner,
                    SafetyState::Running { armed },
                    "resumed",
                    false,
                )
            } else {
                None
            }
        };
        Self::notify(note);
    }

    pub fn job_ended(&self, reason: &str, disarm: bool) {
        let note = {
            let mut inner = self.inner.lock();
            let (armed, is_job) = match inner.state {
                SafetyState::Running { armed } | SafetyState::Paused { armed, .. } => (armed, true),
                _ => (false, false),
            };
            if !is_job {
                None
            } else {
                let (new_state, final_reason) = if disarm && armed {
                    (SafetyState::Disarmed, format!("disarmed: {reason}"))
                } else if armed {
                    (
                        SafetyState::Armed {
                            keep_after_next_job: false,
                        },
                        reason.to_string(),
                    )
                } else {
                    (SafetyState::Disarmed, reason.to_string())
                };
                Self::transition_locked(&mut inner, new_state, &final_reason, false)
            }
        };
        Self::notify(note);
    }

    pub fn raise_fault(&self, reason: &str) -> bool {
        let (first, note) = {
            let mut inner = self.inner.lock();
            let existing = inner.state.fault_record().cloned();
            let first = existing.is_none();
            let rec = existing.unwrap_or_else(|| FaultRecord::new(reason));
            if let SafetyState::Offline { .. } = inner.state {
                inner.state = SafetyState::Offline {
                    latched_fault: Some(rec),
                };
                return first;
            }
            let n = Self::transition_locked(&mut inner, SafetyState::Fault(rec), reason, false);
            let note = if n.is_none() && first {
                let st = snapshot_status(&inner);
                let cb = inner.on_change.clone();
                Some((
                    inner.state.clone(),
                    inner.state.clone(),
                    st,
                    reason.to_string(),
                    cb,
                ))
            } else {
                n
            };
            (first, note)
        };
        Self::notify(note);
        first
    }

    pub fn reset(&self, paused: bool) -> Result<(), String> {
        let note = {
            let mut inner = self.inner.lock();
            if inner.state.fault_record().is_none() && !inner.state.is_faulted() {
                return Ok(());
            }
            let new = if inner.state.is_offline() {
                SafetyState::Offline {
                    latched_fault: None,
                }
            } else if paused {
                SafetyState::Paused {
                    armed: false,
                    has_breakpoint: true,
                }
            } else {
                SafetyState::Disarmed
            };
            Self::transition_locked(&mut inner, new, "fault reset by operator", true)
        };
        Self::notify(note);
        Ok(())
    }
}

fn snapshot_status(inner: &FsmInner) -> SafetyStatus {
    let rec = inner.state.fault_record();
    SafetyStatus {
        state: inner.state.clone(),
        armed: inner.state.is_armed(),
        fault: rec.map(|r| r.reason.clone()).unwrap_or_default(),
        fault_t: rec.map(|r| r.timestamp_s).unwrap_or(0.0),
        simulator: inner.simulator,
        dry_run: inner.dry_run,
    }
}

pub(crate) fn unix_now_s() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}
