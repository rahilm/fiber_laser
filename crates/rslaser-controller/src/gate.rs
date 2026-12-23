//! Move-only [`StartGateToken`] minted solely by [`StartGate::verify`].
//! Mirrors `rebuild/rslaser/controller/parts/gate.py` (`docs/SAFETY.md` §5a).

use crate::alarms;
use crate::interlocks::InterlockMonitor;
use rslaser_machine::{IssueCode, PreflightAction, PreflightReport, Severity};
use rslaser_supervisor::{CardHandle, McStatus};
use thiserror::Error;

/// Move-only capability token proving all start-gate checks passed right before motion.
/// Cannot be `Clone`d, `Copy`d, or forged outside [`StartGate::verify`].
#[derive(Debug)]
pub struct StartGateToken {
    action: PreflightAction,
    generation: u64,
    emits: bool,
    resume: bool,
    head_mm: (f64, f64),
    job_start_mm: (f64, f64),
}

impl StartGateToken {
    pub const fn action(&self) -> PreflightAction {
        self.action
    }
    pub const fn generation(&self) -> u64 {
        self.generation
    }
    pub const fn emits(&self) -> bool {
        self.emits
    }
    pub const fn resume(&self) -> bool {
        self.resume
    }
    pub const fn head_mm(&self) -> (f64, f64) {
        self.head_mm
    }
    pub const fn job_start_mm(&self) -> (f64, f64) {
        self.job_start_mm
    }
}

#[derive(Debug, Error, Clone)]
#[error("{action:?} refused: {reason}")]
pub struct StartGateRefusal {
    pub action: PreflightAction,
    pub reason: String,
    pub report: PreflightReport,
}

impl StartGateRefusal {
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

pub struct StartGateRequest<'a> {
    pub action: PreflightAction,
    pub expected_generation: Option<u64>,
    pub current_generation: u64,
    pub connected: bool,
    pub faulted: bool,
    pub fault_reason: &'a str,
    pub job_busy: bool,
    pub jog_active: bool,
    pub homing: bool,
    pub has_breakpoint: bool,
    pub resume: bool,
    pub job_like: bool,
    pub emits: bool,
    pub armed: bool,
    pub laser_enabled: bool,
    pub job_start_mm: Option<(f64, f64)>,
    pub start_position_tol_mm: f64,
    pub follower_present: bool,
    pub zf_words: Option<&'a [u32]>,
    pub card: &'a CardHandle,
    pub interlocks: &'a InterlockMonitor,
}

/// Validates every condition of `docs/SAFETY.md` §5a and mints a move-only [`StartGateToken`].
pub struct StartGate;

impl StartGate {
    pub fn verify(
        req: StartGateRequest<'_>,
    ) -> Result<(StartGateToken, McStatus), StartGateRefusal> {
        let act = req.action;
        if let Some(exp) = req.expected_generation
            && exp != req.current_generation
        {
            return Err(StartGateRefusal::new(
                act,
                "Stop or a halt since the request (press Start again)",
            ));
        }
        if !req.connected || !req.card.is_connected() {
            return Err(StartGateRefusal::new(act, "hardware is not connected"));
        }
        if req.faulted {
            return Err(StartGateRefusal::new(
                act,
                format!("a fault is latched ({}); reset it first", req.fault_reason),
            ));
        }
        if req.job_busy {
            return Err(StartGateRefusal::new(act, "a job is already running"));
        }
        if req.jog_active {
            return Err(StartGateRefusal::new(
                act,
                "a jog is in progress (release it first)",
            ));
        }
        if req.homing {
            return Err(StartGateRefusal::new(act, "Homing is in progress"));
        }
        if req.has_breakpoint && !req.resume && req.job_like {
            return Err(StartGateRefusal::new(
                act,
                "a job is paused at a breakpoint: Resume or Stop it first",
            ));
        }
        let st = req
            .card
            .read_status()
            .map_err(|e| StartGateRefusal::new(act, format!("the card does not answer ({e})")))?;
        let ms = st.machine_state();
        if ms != 0 {
            let what = match ms {
                1 => "homing",
                2 => "jogging / moving",
                4 => "running a program",
                _ => "busy",
            };
            return Err(StartGateRefusal::new(
                act,
                format!("the card is {what}: wait until it is idle"),
            ));
        }
        let ppm = if st.pulses_per_mm > 0.0 {
            st.pulses_per_mm
        } else {
            1000.0
        };
        if st.axes.len() < 2 {
            return Err(StartGateRefusal::new(
                act,
                "incomplete axis telemetry: fewer than 2 axes reported",
            ));
        }
        if st.axes[..2]
            .iter()
            .any(|a| (a.velocity() as f64 / ppm).abs() > 1e-3)
        {
            return Err(StartGateRefusal::new(
                act,
                "the axes are still moving: wait until they stop",
            ));
        }
        let active_alarms = alarms::from_status(&st);
        if !active_alarms.is_empty() {
            let text: Vec<String> = active_alarms
                .iter()
                .take(4)
                .map(|a| a.text_en.clone())
                .collect();
            return Err(StartGateRefusal::new(
                act,
                format!("card alarm active: {} (Reset alarm first)", text.join(", ")),
            ));
        }
        let head = (st.position_mm(0), st.position_mm(1));
        let job_start = req.job_start_mm.unwrap_or(head);
        if let Some((sx, sy)) = req.job_start_mm {
            let d = ((sx - head.0).powi(2) + (sy - head.1).powi(2)).sqrt();
            if d > req.start_position_tol_mm {
                return Err(StartGateRefusal::new(
                    act,
                    format!(
                        "the head is at ({:.2}, {:.2}) mm but the job starts at ({sx:.2}, {sy:.2}) mm (it moved since the job was planned): start again",
                        head.0, head.1
                    ),
                ));
            }
        }
        let mut cond = req.interlocks.active();
        let fresh = req
            .interlocks
            .conditions(&st, req.zf_words, req.follower_present);
        for (k, v) in fresh {
            cond.insert(k, v);
        }
        let hold: Vec<String> = cond
            .into_iter()
            .filter(|(src, _)| InterlockMonitor::gated(src, req.job_like, req.emits, req.armed))
            .map(|(_, msg)| msg)
            .collect();
        if !hold.is_empty() {
            return Err(StartGateRefusal::new(
                act,
                format!("interlock active: {}", hold.join("; ")),
            ));
        }
        if req.emits && !(req.armed && req.laser_enabled) {
            return Err(StartGateRefusal::new(
                act,
                "the job fires the laser and the machine is not armed",
            ));
        }
        let token = StartGateToken {
            action: act,
            generation: req.current_generation,
            emits: req.emits,
            resume: req.resume,
            head_mm: head,
            job_start_mm: job_start,
        };
        Ok((token, st))
    }
}
