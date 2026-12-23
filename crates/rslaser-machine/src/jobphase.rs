//! Job lifecycle phase machine (`rebuild/rslaser/machine/jobphase.py`).

use crate::safety::unix_now_s;
use parking_lot::{Condvar, Mutex};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum JobPhase {
    Idle,
    Starting,
    Running,
    Holding,
    Pausing,
    Stopping,
    AtBreakpoint,
}

impl JobPhase {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Holding => "holding",
            Self::Pausing => "pausing",
            Self::Stopping => "stopping",
            Self::AtBreakpoint => "at_breakpoint",
        }
    }

    pub const fn is_live(self) -> bool {
        matches!(
            self,
            Self::Running | Self::Holding | Self::Pausing | Self::Stopping
        )
    }

    pub const fn is_hold(self) -> bool {
        matches!(self, Self::Holding | Self::Pausing | Self::Stopping)
    }
}

pub const fn allowed_transition(from: JobPhase, to: JobPhase) -> bool {
    matches!(
        (from, to),
        (JobPhase::Idle, JobPhase::Starting)
            | (
                JobPhase::Starting,
                JobPhase::Running | JobPhase::Stopping | JobPhase::Idle
            )
            | (
                JobPhase::Running,
                JobPhase::Holding | JobPhase::Pausing | JobPhase::Stopping | JobPhase::Idle
            )
            | (
                JobPhase::Holding,
                JobPhase::Pausing | JobPhase::Stopping | JobPhase::Idle
            )
            | (JobPhase::Pausing, JobPhase::Idle)
            | (JobPhase::Stopping, JobPhase::Idle)
    )
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhaseState {
    pub phase: JobPhase,
    pub mode: String,
    pub starting: bool,
    pub worker: bool,
}

impl Default for PhaseState {
    fn default() -> Self {
        Self {
            phase: JobPhase::Idle,
            mode: String::new(),
            starting: false,
            worker: false,
        }
    }
}

impl PhaseState {
    pub const fn is_live(&self) -> bool {
        self.phase.is_live()
    }

    pub const fn is_hold(&self) -> bool {
        self.phase.is_hold()
    }
}

struct LcInner {
    state: PhaseState,
    history: Vec<(f64, &'static str, &'static str, String)>,
}

pub struct JobLifecycle {
    inner: Mutex<LcInner>,
    cv: Condvar,
}

impl Default for JobLifecycle {
    fn default() -> Self {
        Self::new()
    }
}

impl JobLifecycle {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(LcInner {
                state: PhaseState::default(),
                history: Vec::new(),
            }),
            cv: Condvar::new(),
        }
    }

    pub fn state(&self) -> PhaseState {
        self.inner.lock().state.clone()
    }

    pub fn phase(&self) -> JobPhase {
        self.inner.lock().state.phase
    }

    pub fn history(&self) -> Vec<(f64, &'static str, &'static str, String)> {
        self.inner.lock().history.clone()
    }

    fn set_locked(&self, inner: &mut LcInner, st: PhaseState, why: &str) {
        let old = inner.state.phase;
        let new = st.phase;
        inner.state = st;
        if old != new {
            let short: String = why.chars().take(80).collect();
            inner
                .history
                .push((unix_now_s(), old.as_str(), new.as_str(), short));
            if inner.history.len() > 50 {
                let extra = inner.history.len() - 50;
                inner.history.drain(0..extra);
            }
        }
        self.cv.notify_all();
    }

    pub fn go(
        &self,
        new: JobPhase,
        why: &str,
        frm: Option<&[JobPhase]>,
        mode: Option<&str>,
    ) -> bool {
        let mut inner = self.inner.lock();
        let st = inner.state.clone();
        if let Some(allowed_from) = frm
            && !allowed_from.contains(&st.phase)
        {
            return false;
        }
        if new != st.phase && !allowed_transition(st.phase, new) {
            return false;
        }
        let next = PhaseState {
            phase: new,
            mode: mode.map(str::to_string).unwrap_or(st.mode),
            starting: st.starting,
            worker: st.worker,
        };
        self.set_locked(&mut inner, next, why);
        true
    }

    pub fn begin_start(&self, mode: &str, why: &str) -> bool {
        let mut inner = self.inner.lock();
        if inner.state.phase != JobPhase::Idle || inner.state.starting {
            return false;
        }
        let label = if why.is_empty() {
            format!("{mode} start")
        } else {
            why.to_string()
        };
        self.set_locked(
            &mut inner,
            PhaseState {
                phase: JobPhase::Starting,
                mode: mode.to_string(),
                starting: true,
                worker: true,
            },
            &label,
        );
        true
    }

    pub fn end_start(&self, started: bool) {
        let mut inner = self.inner.lock();
        let st = inner.state.clone();
        let phase = if st.phase == JobPhase::Starting {
            if started {
                JobPhase::Running
            } else {
                JobPhase::Idle
            }
        } else {
            st.phase
        };
        let next = PhaseState {
            phase,
            mode: if phase == JobPhase::Idle {
                String::new()
            } else {
                st.mode
            },
            starting: false,
            worker: st.worker && started,
        };
        self.set_locked(
            &mut inner,
            next,
            if started {
                "worker started"
            } else {
                "start failed"
            },
        );
    }

    pub fn worker_ended(&self, why: &str) -> JobPhase {
        let mut inner = self.inner.lock();
        let st = inner.state.clone();
        let next = if matches!(st.phase, JobPhase::Running | JobPhase::Holding) {
            PhaseState {
                phase: JobPhase::Idle,
                mode: String::new(),
                starting: st.starting,
                worker: false,
            }
        } else {
            PhaseState {
                phase: st.phase,
                mode: String::new(),
                starting: st.starting,
                worker: false,
            }
        };
        self.set_locked(&mut inner, next, why);
        inner.state.phase
    }

    pub fn end_job(&self, why: &str, frm: &[JobPhase]) -> bool {
        let mut inner = self.inner.lock();
        if !frm.contains(&inner.state.phase) {
            return false;
        }
        let starting = inner.state.starting;
        self.set_locked(
            &mut inner,
            PhaseState {
                phase: JobPhase::Idle,
                mode: String::new(),
                starting,
                worker: false,
            },
            why,
        );
        true
    }

    pub fn reset(&self, why: &str) {
        let mut inner = self.inner.lock();
        self.set_locked(&mut inner, PhaseState::default(), why);
    }

    pub fn wait_started(&self, timeout: Duration) -> bool {
        self.wait_for(|st| !st.starting, timeout)
    }

    pub fn wait_for<F>(&self, pred: F, timeout: Duration) -> bool
    where
        F: Fn(&PhaseState) -> bool,
    {
        let end = Instant::now() + timeout;
        let mut inner = self.inner.lock();
        while !pred(&inner.state) {
            let now = Instant::now();
            if now >= end {
                return false;
            }
            self.cv.wait_for(&mut inner, end - now);
        }
        true
    }
}

pub fn derive_mode(
    st: &PhaseState,
    connected: bool,
    worker_alive: bool,
    breakpoint: bool,
    card_state: Option<i32>,
    poll_failing: bool,
) -> &'static str {
    if !connected {
        return "offline";
    }
    if st.starting || (st.worker && worker_alive) {
        if st.is_hold() {
            return "pause";
        }
        return match st.mode.as_str() {
            "dry_run" => "dry_run",
            "frame" => "frame",
            "pause" => "pause",
            "origin" => "origin",
            _ => "process",
        };
    }
    if breakpoint || st.phase == JobPhase::Pausing {
        return "pause";
    }
    if poll_failing {
        return "offline";
    }
    match card_state {
        Some(1) => "origin",
        Some(2) => "jog",
        Some(4) => "process",
        _ => "ready",
    }
}
