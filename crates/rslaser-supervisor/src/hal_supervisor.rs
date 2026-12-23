//! Protocol-agnostic HAL safety supervisor, guarded link, start gate, and interlock monitor.
//!
//! Operates strictly over `rslaser-hal` traits (`DriverCommandClassifier`, `DriverTelemetry`,
//! `MachineCapabilities`, `AuxiliaryDeviceBus`, `SealedTransport`, `PreemptSignal`, `Clock`).

use crate::clock::Clock;
use parking_lot::Mutex;
use rslaser_hal::{
    AuxHealth, AuxiliaryDeviceBus, Cmd, DriverCommandClassifier, DriverTelemetry, GuardedLink,
    HalError, HaltReport, MachineCapabilities, MachineMode, PreemptSignal, SealedTransport,
    StartGateToken,
};
use rslaser_machine::{
    AuditLevel, AuditLogger, IssueCode, PreflightAction, PreflightReport, START_POSITION_TOL_MM,
    SafetyFsm, SafetyState, Severity, verdict,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use thiserror::Error;

/// Timing and guard policy for [`HalSupervisor`].
#[derive(Debug, Clone, PartialEq)]
pub struct HalSupervisorConfig {
    pub stream_link_deadline_ms: u32,
    pub idle_link_deadline_ms: u32,
    pub halt_step_timeout_ms: u32,
    pub halt_retry_interval_ms: u32,
    pub heartbeat_interval_ms: u32,
    pub heartbeat_output: u8,
    pub guarded_outputs: Vec<u32>,
}

impl Default for HalSupervisorConfig {
    fn default() -> Self {
        Self {
            stream_link_deadline_ms: 500,
            idle_link_deadline_ms: 2000,
            halt_step_timeout_ms: 40,
            halt_retry_interval_ms: 500,
            heartbeat_interval_ms: 200, // 5 Hz
            heartbeat_output: 8,
            guarded_outputs: (1..=26).filter(|&p| p != 8).collect(),
        }
    }
}

/// Mutable state guarded inside [`HalSupervisor`].
struct SupInner {
    cfg: HalSupervisorConfig,
    last_rx_s: f64,
    last_tx_s: f64,
    link_alive: bool,
    halt_latched: bool,
    last_halt_reason: String,
    last_halt_pause_only: bool,
    last_halt_attempt_s: f64,
    retry_pending: bool,
    last_halt_report: Option<HaltReport>,
    hb_last_s: f64,
    hb_state: bool,
    hb_held: bool,
    hb_toggles: u64,
    hb_errors: u64,
    link_errors: u64,
}

/// Protocol-agnostic safety supervisor owning `SafetyFsm`, `PreemptSignal`,
/// `DriverCommandClassifier`, `Clock`, `AuditLogger`, link-age watchdog, heartbeat tracking,
/// and halt latch/retry state.
pub struct HalSupervisor {
    fsm: Arc<SafetyFsm>,
    preempt: Arc<PreemptSignal>,
    classifier: Arc<dyn DriverCommandClassifier>,
    clock: Arc<dyn Clock>,
    audit: Mutex<Option<AuditLogger>>,
    halt_count: AtomicU64,
    halting: AtomicBool,
    inner: Mutex<SupInner>,
}

impl HalSupervisor {
    pub fn new(
        fsm: Arc<SafetyFsm>,
        classifier: Arc<dyn DriverCommandClassifier>,
        clock: Arc<dyn Clock>,
        cfg: HalSupervisorConfig,
        audit: Option<AuditLogger>,
    ) -> Self {
        let now = clock.monotonic();
        Self {
            fsm,
            preempt: Arc::new(PreemptSignal::new()),
            classifier,
            clock,
            audit: Mutex::new(audit),
            halt_count: AtomicU64::new(0),
            halting: AtomicBool::new(false),
            inner: Mutex::new(SupInner {
                cfg,
                last_rx_s: now,
                last_tx_s: now,
                link_alive: false,
                halt_latched: false,
                last_halt_reason: String::new(),
                last_halt_pause_only: false,
                last_halt_attempt_s: 0.0,
                retry_pending: false,
                last_halt_report: None,
                hb_last_s: 0.0,
                hb_state: false,
                hb_held: false,
                hb_toggles: 0,
                hb_errors: 0,
                link_errors: 0,
            }),
        }
    }

    pub fn fsm(&self) -> &Arc<SafetyFsm> {
        &self.fsm
    }

    pub fn preempt_signal(&self) -> Arc<PreemptSignal> {
        Arc::clone(&self.preempt)
    }

    pub fn classifier(&self) -> &Arc<dyn DriverCommandClassifier> {
        &self.classifier
    }

    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    pub fn set_audit(&self, logger: Option<AuditLogger>) {
        *self.audit.lock() = logger;
    }

    pub fn config(&self) -> HalSupervisorConfig {
        self.inner.lock().cfg.clone()
    }

    pub fn configure(&self, cfg: HalSupervisorConfig) {
        self.inner.lock().cfg = cfg;
    }

    pub fn halt_count(&self) -> u64 {
        self.halt_count.load(Ordering::Acquire)
    }

    pub fn is_halt_latched(&self) -> bool {
        self.inner.lock().halt_latched
    }

    pub fn is_halting(&self) -> bool {
        self.halting.load(Ordering::Acquire)
    }

    pub fn last_halt_report(&self) -> Option<HaltReport> {
        self.inner.lock().last_halt_report.clone()
    }

    pub fn clear_halt_latch(&self) {
        let mut inner = self.inner.lock();
        inner.halt_latched = false;
        inner.retry_pending = false;
        inner.last_halt_reason.clear();
        self.preempt.clear_for_operator();
    }

    pub fn mark_link_connected(&self) {
        let now = self.clock.monotonic();
        let mut inner = self.inner.lock();
        inner.last_rx_s = now;
        inner.last_tx_s = now;
        inner.link_alive = true;
    }

    pub fn mark_link_disconnected(&self) {
        self.inner.lock().link_alive = false;
    }

    pub fn record_tx(&self) {
        self.inner.lock().last_tx_s = self.clock.monotonic();
    }

    pub fn record_rx(&self) {
        let mut inner = self.inner.lock();
        inner.last_rx_s = self.clock.monotonic();
        inner.link_alive = true;
    }

    pub fn record_link_error(&self) {
        self.inner.lock().link_errors += 1;
    }

    pub fn link_age_ms(&self) -> f64 {
        let inner = self.inner.lock();
        let now = self.clock.monotonic();
        ((now - inner.last_rx_s).max(0.0)) * 1000.0
    }

    pub fn link_errors(&self) -> u64 {
        self.inner.lock().link_errors
    }

    /// Monotonic link-loss watchdog check. Returns `Some(fault_reason)` and raises a latched
    /// fault on `SafetyFsm` if link age exceeds the active deadline (`stream_link_deadline_ms`
    /// while streaming, else `idle_link_deadline_ms`).
    pub fn check_link_watchdog(&self, job_streaming: bool) -> Option<String> {
        let now = self.clock.monotonic();
        let expired = {
            let inner = self.inner.lock();
            if !inner.link_alive {
                return None;
            }
            let deadline_ms = if job_streaming {
                inner.cfg.stream_link_deadline_ms
            } else {
                inner.cfg.idle_link_deadline_ms
            };
            if deadline_ms == 0 {
                return None;
            }
            let age_ms = (now - inner.last_rx_s).max(0.0) * 1000.0;
            if age_ms > deadline_ms as f64 {
                Some((age_ms, deadline_ms))
            } else {
                None
            }
        };

        if let Some((age_ms, deadline_ms)) = expired {
            let reason = format!(
                "link lost: no reply for {age_ms:.0} ms (deadline {deadline_ms} ms, streaming={job_streaming})"
            );
            self.trigger_halt(&reason, false);
            self.fsm.raise_fault(&reason);
            self.log_audit(AuditLevel::Critical, "link_lost", &reason);
            return Some(reason);
        }
        None
    }

    /// Trigger preemptive halt: bumps `halt_count`, triggers `PreemptSignal`, and latches halt.
    pub fn trigger_halt(&self, reason: &str, pause_only: bool) -> u64 {
        let n = self.halt_count.fetch_add(1, Ordering::AcqRel) + 1;
        self.preempt.trigger();
        let now = self.clock.monotonic();
        {
            let mut inner = self.inner.lock();
            inner.halt_latched = true;
            inner.last_halt_reason = reason.to_string();
            inner.last_halt_pause_only = pause_only;
            inner.last_halt_attempt_s = now;
        }
        self.log_audit(
            AuditLevel::Warning,
            if pause_only { "halt_pause" } else { "halt" },
            reason,
        );
        n
    }

    /// Record the outcome of `DriverSession::execute_halt`. If unconfirmed, schedules retry
    /// after `halt_retry_interval_ms` (default 500 ms).
    pub fn mark_halt_result(&self, report: HaltReport) {
        let now = self.clock.monotonic();
        let mut inner = self.inner.lock();
        inner.last_halt_attempt_s = now;
        inner.retry_pending = !report.confirmed;
        inner.last_halt_report = Some(report);
    }

    /// Returns `Some((reason, pause_only))` if an unconfirmed halt is due for its 500 ms retry.
    pub fn should_retry_halt(&self) -> Option<(String, bool)> {
        let now = self.clock.monotonic();
        let inner = self.inner.lock();
        if !inner.retry_pending {
            return None;
        }
        let interval_s = inner.cfg.halt_retry_interval_ms as f64 / 1000.0;
        if now - inner.last_halt_attempt_s >= interval_s {
            Some((inner.last_halt_reason.clone(), inner.last_halt_pause_only))
        } else {
            None
        }
    }

    /// Returns `Some(next_output_state)` when the 5 Hz hardware watchdog heartbeat is due.
    pub fn take_heartbeat_toggle(&self) -> Option<bool> {
        let now = self.clock.monotonic();
        let mut inner = self.inner.lock();
        if !inner.link_alive || inner.hb_held || inner.cfg.heartbeat_output == 0 {
            return None;
        }
        if inner.halt_latched {
            // Drop hardware heartbeat output while fault/halt is latched.
            if inner.hb_state {
                inner.hb_state = false;
                inner.hb_last_s = now;
                inner.hb_toggles += 1;
                return Some(false);
            }
            return None;
        }
        let period_s = inner.cfg.heartbeat_interval_ms.max(1) as f64 / 1000.0;
        if inner.hb_last_s == 0.0 || now - inner.hb_last_s >= period_s {
            inner.hb_state = !inner.hb_state;
            inner.hb_last_s = now;
            inner.hb_toggles += 1;
            return Some(inner.hb_state);
        }
        None
    }

    pub fn record_heartbeat_error(&self) {
        self.inner.lock().hb_errors += 1;
    }

    pub fn set_heartbeat_held(&self, held: bool) {
        self.inner.lock().hb_held = held;
    }

    pub fn heartbeat_held(&self) -> bool {
        self.inner.lock().hb_held
    }

    pub fn heartbeat_stats(&self) -> (u8, f64, u64, u64, bool) {
        let inner = self.inner.lock();
        let hz = if inner.cfg.heartbeat_interval_ms > 0 {
            1000.0 / inner.cfg.heartbeat_interval_ms as f64
        } else {
            0.0
        };
        (
            inner.cfg.heartbeat_output,
            hz,
            inner.hb_toggles,
            inner.hb_errors,
            inner.hb_held,
        )
    }

    /// Classify outgoing bytes via `DriverCommandClassifier` and verify against `SafetyFsm`.
    /// Unknown or malformed bytes fail closed (`Cmd::EMISSION | Cmd::MOTION`).
    /// Pure `Cmd::HALT` commands are NEVER refused.
    pub fn check_and_audit(&self, raw_cmd: &[u8]) -> Result<Cmd, HalError> {
        let guarded = self.inner.lock().cfg.guarded_outputs.clone();
        let cls = self.classifier.classify_raw(raw_cmd, &guarded);
        // Never refuse pure HALT frames in any SafetyFsm state.
        if cls == Cmd::HALT {
            return Ok(cls);
        }
        let state = self.fsm.state();
        if let Some(reason) = verdict(cls, &state) {
            let desc = self.classifier.describe_raw(raw_cmd);
            self.log_audit(
                AuditLevel::Warning,
                "cmd_refused",
                &format!("{} [{desc}] ({})", reason, cls.label()),
            );
            return Err(HalError::SafetyRefused(reason));
        }
        if cls.contains(Cmd::EMISSION) {
            let desc = self.classifier.describe_raw(raw_cmd);
            self.log_audit(
                AuditLevel::Info,
                "cmd_emission",
                &format!("{desc} ({})", cls.label()),
            );
        }
        Ok(cls)
    }

    /// Returns `true` only if no halt has fired since `start_halt_count`.
    pub fn can_resend(&self, start_halt_count: u64) -> bool {
        self.halt_count() == start_halt_count
    }

    pub fn guarded_link<'a>(
        self: &'a Arc<Self>,
        transport: &'a mut SealedTransport,
    ) -> HalGuardedLink<'a> {
        HalGuardedLink {
            supervisor: self,
            transport,
            start_preempt_epoch: self.preempt.epoch(),
        }
    }

    pub fn guarded_link_ref<'a>(
        &'a self,
        transport: &'a mut SealedTransport,
    ) -> HalGuardedLink<'a> {
        HalGuardedLink {
            supervisor: self,
            transport,
            start_preempt_epoch: self.preempt.epoch(),
        }
    }

    fn log_audit(&self, level: AuditLevel, event: &str, message: &str) {
        if let Some(logger) = self.audit.lock().as_ref() {
            let mut fields = std::collections::BTreeMap::new();
            fields.insert("message".to_string(), message.to_string());
            fields.insert(
                "driver".to_string(),
                self.classifier.driver_kind().to_string(),
            );
            logger.log_kv_event(event, level, fields);
        }
    }
}

/// Borrowed [`GuardedLink`] bridging a [`HalSupervisor`] and a [`SealedTransport`].
pub struct HalGuardedLink<'a> {
    supervisor: &'a HalSupervisor,
    transport: &'a mut SealedTransport,
    start_preempt_epoch: u64,
}

impl<'a> GuardedLink for HalGuardedLink<'a> {
    fn check_and_audit(&mut self, raw_cmd: &[u8]) -> Result<Cmd, HalError> {
        self.supervisor.check_and_audit(raw_cmd)
    }

    fn can_resend(&self, start_halt_count: u64) -> bool {
        self.supervisor.can_resend(start_halt_count)
            && !self
                .supervisor
                .preempt_signal()
                .is_preempted(self.start_preempt_epoch)
    }

    fn halt_count(&self) -> u64 {
        self.supervisor.halt_count()
    }

    fn preempt_signal(&self) -> Arc<PreemptSignal> {
        self.supervisor.preempt_signal()
    }

    fn write_datagram(&mut self, data: &[u8]) -> Result<(), HalError> {
        let dg = self
            .transport
            .as_datagram_mut()
            .ok_or_else(|| HalError::Unsupported("active transport is not datagram".into()))?;
        let res = dg.send(data);
        match &res {
            Ok(()) => self.supervisor.record_tx(),
            Err(_) => self.supervisor.record_link_error(),
        }
        res
    }

    fn recv_datagram(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, HalError> {
        let dg = self
            .transport
            .as_datagram_mut()
            .ok_or_else(|| HalError::Unsupported("active transport is not datagram".into()))?;
        let res = dg.recv(timeout);
        match &res {
            Ok(Some(_)) => self.supervisor.record_rx(),
            Ok(None) => {}
            Err(_) => self.supervisor.record_link_error(),
        }
        res
    }

    fn write_stream_preemptible(
        &mut self,
        data: &[u8],
        max_chunk: usize,
    ) -> Result<usize, HalError> {
        let preempt = self.supervisor.preempt_signal();
        let st = self
            .transport
            .as_stream_mut()
            .ok_or_else(|| HalError::Unsupported("active transport is not stream".into()))?;
        let res = st.write_preemptible(data, max_chunk, &preempt);
        match &res {
            Ok(_) => self.supervisor.record_tx(),
            Err(HalError::Preempted) => {}
            Err(_) => self.supervisor.record_link_error(),
        }
        res
    }

    fn read_stream_line(
        &mut self,
        max_bytes: usize,
        timeout: Duration,
    ) -> Result<Option<Vec<u8>>, HalError> {
        let st = self
            .transport
            .as_stream_mut()
            .ok_or_else(|| HalError::Unsupported("active transport is not stream".into()))?;
        let res = st.read_line_bounded(max_bytes, timeout);
        match &res {
            Ok(Some(_)) => self.supervisor.record_rx(),
            Ok(None) => {}
            Err(_) => self.supervisor.record_link_error(),
        }
        res
    }

    fn write_priority_halt(&mut self, data: &[u8]) -> Result<(), HalError> {
        if let Some(st) = self.transport.as_stream_mut() {
            let res = st.write_priority_halt(data);
            if res.is_ok() {
                self.supervisor.record_tx();
            } else {
                self.supervisor.record_link_error();
            }
            return res;
        }
        if let Some(dg) = self.transport.as_datagram_mut() {
            let res = dg.send(data);
            if res.is_ok() {
                self.supervisor.record_tx();
            } else {
                self.supervisor.record_link_error();
            }
            return res;
        }
        Err(HalError::Unsupported(
            "active transport does not support priority halt".into(),
        ))
    }
}

/// Refusal error produced by [`HalStartGate::verify`].
#[derive(Debug, Error, Clone)]
#[error("{action:?} refused: {reason}")]
pub struct HalStartGateRefusal {
    pub action: PreflightAction,
    pub reason: String,
    pub report: PreflightReport,
}

impl HalStartGateRefusal {
    pub fn new(action: PreflightAction, reason: impl Into<String>) -> Self {
        let reason = reason.into();
        let mut report = PreflightReport::new(action, None);
        report.add(IssueCode::StartGate, Severity::Error, reason.clone(), None);
        Self {
            action,
            reason,
            report,
        }
    }
}

/// Protocol-agnostic inputs validated by [`HalStartGate::verify`].
pub struct HalStartGateRequest<'a> {
    pub action: PreflightAction,
    pub expected_generation: Option<u64>,
    pub current_generation: u64,
    pub safety_state: &'a SafetyState,
    pub connected: bool,
    pub job_busy: bool,
    pub jog_active: bool,
    pub homing: bool,
    pub has_breakpoint: bool,
    pub resume: bool,
    pub job_like: bool,
    pub emits: bool,
    pub armed: bool,
    pub dry_run_only: bool,
    pub require_homed: bool,
    pub follower_configured: bool,
    pub job_start_mm: Option<(f64, f64)>,
    pub start_position_tol_mm: f64,
    pub capabilities: &'a MachineCapabilities,
    pub telemetry: &'a DriverTelemetry,
    pub aux_bus: Option<&'a AuxiliaryDeviceBus>,
    pub aux_health: &'a [AuxHealth],
}

/// Protocol-agnostic start verification over `DriverTelemetry`, `MachineCapabilities`,
/// and `AuxiliaryDeviceBus`. Mints the move-only [`rslaser_hal::StartGateToken`].
pub struct HalStartGate;

impl HalStartGate {
    pub fn verify(req: HalStartGateRequest<'_>) -> Result<StartGateToken, HalStartGateRefusal> {
        let act = req.action;
        if let Some(exp) = req.expected_generation
            && exp != req.current_generation
        {
            return Err(HalStartGateRefusal::new(
                act,
                "Stop or a halt occurred since the request (press Start again)",
            ));
        }
        if !req.connected || !req.telemetry.connected || !req.telemetry.link_ok {
            return Err(HalStartGateRefusal::new(
                act,
                "hardware is not connected or link is unhealthy",
            ));
        }
        if req.safety_state.is_faulted() {
            return Err(HalStartGateRefusal::new(
                act,
                format!(
                    "a fault is latched ({}); reset it first",
                    req.safety_state.fault_reason().unwrap_or("unknown")
                ),
            ));
        }
        if req.job_busy {
            return Err(HalStartGateRefusal::new(act, "a job is already running"));
        }
        if req.jog_active {
            return Err(HalStartGateRefusal::new(
                act,
                "a jog is in progress (release it first)",
            ));
        }
        if req.homing {
            return Err(HalStartGateRefusal::new(act, "homing is in progress"));
        }
        if req.has_breakpoint && !req.resume && req.job_like {
            return Err(HalStartGateRefusal::new(
                act,
                "a job is paused at a breakpoint: Resume or Stop it first",
            ));
        }
        if req.emits && (!req.armed || req.dry_run_only) {
            return Err(HalStartGateRefusal::new(
                act,
                if req.dry_run_only {
                    "emission refused: machine is in dry-run-only mode"
                } else {
                    "the job fires the laser and the machine is not armed"
                },
            ));
        }
        if !matches!(req.telemetry.mode, MachineMode::Idle | MachineMode::Sim) {
            return Err(HalStartGateRefusal::new(
                act,
                format!(
                    "machine is {} (wait until idle)",
                    req.telemetry.mode.as_str()
                ),
            ));
        }
        if let Some(moving) = req
            .telemetry
            .axes
            .iter()
            .find(|a| a.vel_mm_s.abs() >= 1e-3 || a.alarm)
        {
            return Err(HalStartGateRefusal::new(
                act,
                if moving.alarm {
                    format!("axis {} reports alarm", moving.name)
                } else {
                    format!(
                        "axis {} is still moving ({:.3} mm/s)",
                        moving.name, moving.vel_mm_s
                    )
                },
            ));
        }
        if !req.telemetry.alarms.is_empty() {
            let names: Vec<&str> = req
                .telemetry
                .alarms
                .iter()
                .take(4)
                .map(|a| a.text.as_str())
                .collect();
            return Err(HalStartGateRefusal::new(
                act,
                format!("active alarm(s): {} (reset alarms first)", names.join(", ")),
            ));
        }
        if req.require_homed && act != PreflightAction::LaserTest {
            if !req.telemetry.homed {
                return Err(HalStartGateRefusal::new(act, "machine is not homed"));
            }
            for desc in &req.capabilities.axes {
                if !desc.can_home {
                    continue;
                }
                match req
                    .telemetry
                    .axes
                    .iter()
                    .find(|a| a.name.eq_ignore_ascii_case(&desc.name))
                {
                    Some(a) if a.homed => {}
                    Some(_) => {
                        return Err(HalStartGateRefusal::new(
                            act,
                            format!("axis {} is not homed", desc.name),
                        ));
                    }
                    None => {
                        return Err(HalStartGateRefusal::new(
                            act,
                            format!("axis {} homing state is unknown", desc.name),
                        ));
                    }
                }
            }
        }
        // Capacitive follower interlock: unknown is NOT clear!
        if req.capabilities.supports_height_follower && req.follower_configured {
            match &req.telemetry.follower {
                None => {
                    return Err(HalStartGateRefusal::new(
                        act,
                        "capacitive follower telemetry missing (unknown is not clear)",
                    ));
                }
                Some(ft) if ft.error_code != 0 => {
                    return Err(HalStartGateRefusal::new(
                        act,
                        format!(
                            "follower alarm 0x{:08x} (collision / overrange / signal)",
                            ft.error_code
                        ),
                    ));
                }
                Some(_) => {}
            }
        }
        if let Some(bus) = req.aux_bus
            && let Err(failures) = bus.check_interlocks(req.aux_health)
        {
            return Err(HalStartGateRefusal::new(
                act,
                format!("auxiliary interlock failed: {}", failures.join("; ")),
            ));
        }
        if let Some((sx, sy)) = req.job_start_mm {
            let tol = if req.start_position_tol_mm > 0.0 {
                req.start_position_tol_mm
            } else {
                START_POSITION_TOL_MM
            };
            let hx = req.telemetry.axes.first().map(|a| a.pos_mm).unwrap_or(0.0);
            let hy = req.telemetry.axes.get(1).map(|a| a.pos_mm).unwrap_or(0.0);
            let d = ((sx - hx).powi(2) + (sy - hy).powi(2)).sqrt();
            if d > tol {
                return Err(HalStartGateRefusal::new(
                    act,
                    format!(
                        "head is at ({hx:.2}, {hy:.2}) mm but job starts at ({sx:.2}, {sy:.2}) mm (tolerance {tol:.3} mm)"
                    ),
                ));
            }
        }
        Ok(StartGateToken::mint_for_gate(
            req.current_generation,
            req.emits,
        ))
    }
}

/// Active interlock trip raised by [`HalInterlockMonitor`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HalInterlockTrip {
    pub source: String,
    pub message: String,
}

/// Protocol-agnostic interlock monitor over [`DriverTelemetry`], [`MachineCapabilities`],
/// and [`AuxiliaryDeviceBus`]. Preserves fail-closed "unknown is not clear" semantics for
/// height followers.
#[derive(Default)]
pub struct HalInterlockMonitor {
    inner: Mutex<HalMonInner>,
}

#[derive(Default)]
struct HalMonInner {
    active: BTreeMap<String, String>,
    tripped: BTreeSet<String>,
    trips: Vec<(f64, HalInterlockTrip)>,
}

impl HalInterlockMonitor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn active(&self) -> BTreeMap<String, String> {
        self.inner.lock().active.clone()
    }

    pub fn trips(&self) -> Vec<(f64, HalInterlockTrip)> {
        self.inner.lock().trips.clone()
    }

    pub fn evaluate(
        &self,
        telemetry: &DriverTelemetry,
        caps: &MachineCapabilities,
        follower_configured: bool,
        aux_bus: Option<&AuxiliaryDeviceBus>,
        aux_health: &[AuxHealth],
        job_active: bool,
        emitting: bool,
        armed: bool,
    ) -> Vec<HalInterlockTrip> {
        let mut cond = BTreeMap::new();
        if caps.supports_height_follower && follower_configured {
            match &telemetry.follower {
                None => {
                    cond.insert(
                        "follower".to_string(),
                        "follower telemetry missing (unknown is not clear)".to_string(),
                    );
                }
                Some(ft) if ft.error_code != 0 => {
                    cond.insert(
                        "follower".to_string(),
                        format!(
                            "follower alarm 0x{:08x} (collision / overrange / signal)",
                            ft.error_code
                        ),
                    );
                }
                Some(_) => {}
            }
        }
        if let Some(bus) = aux_bus
            && let Err(failures) = bus.check_interlocks(aux_health)
        {
            for (i, msg) in failures.into_iter().enumerate() {
                cond.insert(format!("aux_{i}"), msg);
            }
        }
        for alarm in &telemetry.alarms {
            cond.insert(format!("alarm_{}", alarm.code), alarm.text.clone());
        }

        let mut inner = self.inner.lock();
        let mut new_trips = Vec::new();
        for (src, msg) in &cond {
            let gated = match src.as_str() {
                "follower" => job_active || armed,
                "gas" | "door" => job_active && emitting,
                _ => job_active || armed,
            };
            if gated && !inner.tripped.contains(src) {
                let trip = HalInterlockTrip {
                    source: src.clone(),
                    message: msg.clone(),
                };
                new_trips.push(trip.clone());
                inner.tripped.insert(src.clone());
                inner.trips.push((telemetry.timestamp_s, trip));
                if inner.trips.len() > 100 {
                    let extra = inner.trips.len() - 100;
                    inner.trips.drain(0..extra);
                }
            }
        }
        inner.tripped.retain(|s| cond.contains_key(s));
        inner.active = cond;
        new_trips
    }
}
