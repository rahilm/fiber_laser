//! Protocol-free demo controller (`rebuild/rslaser/machine/demo.py`).

use crate::api::{AlarmEntry, JobSpec, MachineApi, MachineState, PLUGIN_PRIVILEGED, PluginPolicy};
use crate::events::{EventBus, MachineEvent};
use crate::fault_text::headline;
use crate::jobphase::JobPhase;
use crate::lifecycle::HaltTarget;
use crate::preflight::{
    Action as PreflightAction, PreflightInput, PreflightReport, TravelLimits, check as pf_check,
};
use crate::safety::{SafetyFsm, SafetyState, SafetyStatus};
use arc_swap::ArcSwap;
use parking_lot::Mutex;
use rslaser_model::{Document, dist2d};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub const DEMO_TABLE: (f64, f64, f64, f64) = (0.0, 0.0, 3000.0, 1500.0);
pub const DEMO_JOG_SLOW: f64 = 20.0;
pub const DEMO_JOG_FAST: f64 = 200.0;
pub const DEMO_RAPID: f64 = 400.0;

pub type DemoClockFn = Arc<dyn Fn() -> f64 + Send + Sync>;

struct DemoInner {
    s: MachineState,
    t: f64,
    jog: BTreeMap<String, (i32, f64)>,
    path: Vec<(f64, f64)>,
    path_len: f64,
    path_pos: f64,
    path_speed: f64,
    resume_mode: String,
    job_t0: f64,
    emits: bool,
    keep_armed: bool,
    laser_until: f64,
    active_alarms: Vec<AlarmEntry>,
    last_preflight: Option<PreflightReport>,
    halts: Vec<String>,
    plugin_policy: Option<PluginPolicy>,
}

impl DemoInner {
    fn point_at(&self, d: f64) -> (f64, f64) {
        let mut acc = 0.0;
        for pair in self.path.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let len = dist2d(a.0, a.1, b.0, b.1);
            if acc + len >= d && len > 0.0 {
                let t = (d - acc) / len;
                return (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
            }
            acc += len;
        }
        self.path.last().copied().unwrap_or((self.s.x, self.s.y))
    }

    fn doc_points(doc: &Document, selected_only: bool) -> Vec<(f64, f64)> {
        let mut pts = Vec::new();
        for p in &doc.parts {
            if selected_only && !p.selected {
                continue;
            }
            for c in &p.contours {
                for q in c.points(0.5) {
                    pts.push((q.x, q.y));
                }
            }
        }
        pts
    }
}

pub struct DemoController {
    events: EventBus,
    pub fsm: SafetyFsm,
    clock: DemoClockFn,
    laser_enabled: bool,
    generation: AtomicU64,
    keep_armed_next: AtomicBool,
    snapshot: ArcSwap<MachineState>,
    inner: Mutex<DemoInner>,
}

impl DemoController {
    pub fn new(clock: Option<DemoClockFn>, laser_enabled: bool) -> Self {
        let clock = clock.unwrap_or_else(|| {
            let start = std::time::Instant::now();
            Arc::new(move || start.elapsed().as_secs_f64())
        });
        let now = clock();
        let fsm = SafetyFsm::new(None);
        fsm.set_simulator(true);
        if !laser_enabled {
            let _ = fsm.try_set_dry_run(true);
        }
        let s = MachineState::default();
        Self {
            events: EventBus::new(),
            fsm,
            clock,
            laser_enabled,
            generation: AtomicU64::new(0),
            keep_armed_next: AtomicBool::new(false),
            snapshot: ArcSwap::from_pointee(s.clone()),
            inner: Mutex::new(DemoInner {
                s,
                t: now,
                jog: BTreeMap::new(),
                path: Vec::new(),
                path_len: 0.0,
                path_pos: 0.0,
                path_speed: 0.0,
                resume_mode: "process".to_string(),
                job_t0: 0.0,
                emits: false,
                keep_armed: false,
                laser_until: 0.0,
                active_alarms: Vec::new(),
                last_preflight: None,
                halts: Vec::new(),
                plugin_policy: None,
            }),
        }
    }

    pub fn travel_limits(&self) -> TravelLimits {
        TravelLimits::new(
            (DEMO_TABLE.0, DEMO_TABLE.2),
            (DEMO_TABLE.1, DEMO_TABLE.3),
            "demo table",
        )
    }

    pub fn keep_armed_after_next_job(&self, on: bool) {
        self.keep_armed_next.store(on, Ordering::SeqCst);
    }

    fn take_keep_armed(&self) -> bool {
        self.keep_armed_next.swap(false, Ordering::SeqCst)
    }

    fn invalidate_starts(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.keep_armed_next.store(false, Ordering::SeqCst);
    }

    pub fn halts(&self) -> Vec<String> {
        self.inner.lock().halts.clone()
    }

    pub fn raise_fault(&self, reason: &str) {
        let _ = self.fsm.raise_fault(reason);
        self.invalidate_starts();
        self.events.publish(MachineEvent::Log {
            message: headline(reason).to_string(),
            level: 40,
            detail: reason.to_string(),
        });
        MachineApi::safe_halt(self, reason);
    }

    fn advance(&self) -> Vec<MachineEvent> {
        let now = (self.clock)();
        let mut events_out = Vec::new();
        let mut finished: Option<(String, bool, String, f64, bool)> = None;
        {
            let mut inner = self.inner.lock();
            let dt = (now - inner.t).max(0.0);
            inner.t = now;
            let jog_copy: Vec<_> = inner.jog.iter().map(|(k, &v)| (k.clone(), v)).collect();
            for (axis, (dir, v)) in jog_copy {
                match axis.as_str() {
                    "X" => inner.s.x += dir as f64 * v * dt,
                    "Y" => inner.s.y += dir as f64 * v * dt,
                    "Z" => inner.s.z += dir as f64 * v * dt,
                    "W" => inner.s.w += dir as f64 * v * dt,
                    _ => {}
                }
            }
            if !inner.path.is_empty()
                && matches!(
                    inner.s.mode.as_str(),
                    "process" | "frame" | "dry_run" | "origin"
                )
            {
                inner.path_pos = (inner.path_pos + inner.path_speed * dt).min(inner.path_len);
                let (nx, ny) = inner.point_at(inner.path_pos);
                inner.s.x = nx;
                inner.s.y = ny;
                inner.s.progress = if inner.path_len > 0.0 {
                    inner.path_pos / inner.path_len
                } else {
                    1.0
                };
                inner.s.speed = inner.path_speed;
                if inner.path_pos >= inner.path_len {
                    let mode = inner.s.mode.clone();
                    if mode == "origin" {
                        inner.s.homed = true;
                        events_out.push(MachineEvent::HomingDone { ok: true });
                    }
                    inner.path.clear();
                    inner.s.mode = "ready".to_string();
                    inner.s.speed = 0.0;
                    inner.s.outputs.insert("laser".to_string(), false);
                    if mode != "origin" {
                        let keep = inner.keep_armed;
                        inner.keep_armed = false;
                        finished = Some((
                            mode,
                            true,
                            "done".to_string(),
                            now - inner.job_t0,
                            inner.emits && !keep,
                        ));
                    }
                }
            } else if inner.jog.is_empty() && inner.s.mode != "pause" {
                inner.s.speed = 0.0;
            }
            inner.s.x = inner.s.x.clamp(DEMO_TABLE.0, DEMO_TABLE.2);
            inner.s.y = inner.s.y.clamp(DEMO_TABLE.1, DEMO_TABLE.3);
            if inner.laser_until > 0.0 && now >= inner.laser_until {
                inner.laser_until = 0.0;
                inner.s.outputs.insert("laser".to_string(), false);
            }
            let st = self.fsm.status();
            inner.s.safety = st.state.as_str().to_string();
            inner.s.armed = st.armed;
            inner.s.fault = st.fault;
            self.snapshot.store(Arc::new(inner.s.clone()));
        }
        if let Some((mode, ok, reason, dur, disarm)) = finished {
            self.fsm.job_ended(&reason, disarm);
            events_out.push(MachineEvent::JobFinished {
                mode,
                ok,
                reason,
                resume: false,
                tracked: true,
                duration_s: dur,
            });
        }
        events_out
    }

    fn run_path(&self, pts: Vec<(f64, f64)>, speed: f64, mode: &str, emits: bool) -> bool {
        if mode != "origin" && self.fsm.job_started(emits).is_err() {
            return false;
        }
        let now = (self.clock)();
        let len = {
            let mut inner = self.inner.lock();
            if mode != "origin" {
                inner.emits = emits;
                inner.keep_armed = if mode != "frame" {
                    self.take_keep_armed()
                } else {
                    false
                };
            }
            let mut path = Vec::with_capacity(pts.len() + 1);
            path.push((inner.s.x, inner.s.y));
            path.extend(pts);
            let total: f64 = path
                .windows(2)
                .map(|w| dist2d(w[0].0, w[0].1, w[1].0, w[1].1))
                .sum();
            inner.path = path;
            inner.path_len = total;
            inner.path_pos = 0.0;
            inner.path_speed = speed;
            inner.s.mode = mode.to_string();
            inner.s.progress = 0.0;
            inner.job_t0 = now;
            if emits {
                inner.s.outputs.insert("laser".to_string(), true);
            }
            total
        };
        if mode != "origin" {
            self.events.publish(MachineEvent::JobStarted {
                mode: mode.to_string(),
                info: format!("{len:.1} mm"),
                resume: false,
                tracked: mode != "frame",
            });
        }
        true
    }

    fn refuse_if_bad(&self, rep: PreflightReport) -> bool {
        let ok = rep.ok();
        self.inner.lock().last_preflight = Some(rep);
        if !ok {
            self.keep_armed_next.store(false, Ordering::SeqCst);
            return true;
        }
        false
    }

    fn motion_ok(&self) -> bool {
        self.inner.lock().s.connected && !self.fsm.faulted()
    }
}

impl HaltTarget for DemoController {
    fn safe_halt(&self, reason: &str) {
        MachineApi::safe_halt(self, reason);
    }

    fn raise_fault(&self, reason: &str) {
        DemoController::raise_fault(self, reason);
    }
}

impl MachineApi for DemoController {
    fn events(&self) -> &EventBus {
        &self.events
    }

    fn active_alarms(&self) -> Vec<AlarmEntry> {
        self.inner.lock().active_alarms.clone()
    }

    fn laser_enabled(&self) -> bool {
        self.laser_enabled
    }

    fn require_homed(&self) -> bool {
        false
    }

    fn last_preflight(&self) -> Option<PreflightReport> {
        self.inner.lock().last_preflight.clone()
    }

    fn connect(&self, _host: Option<&str>, _port: Option<u16>) -> bool {
        self.invalidate_starts();
        {
            let mut inner = self.inner.lock();
            inner.s.connected = true;
            inner.s.mode = "ready".to_string();
            inner.s.ftc = "ready".to_string();
            inner.s.laser = "ready".to_string();
            inner.s.link_ok = true;
        }
        self.fsm.set_simulator(true);
        if !self.laser_enabled {
            let _ = self.fsm.try_set_dry_run(true);
        }
        self.fsm.connected();
        let _ = self.advance();
        true
    }

    fn disconnect(&self) {
        self.invalidate_starts();
        if self.job_active() {
            MachineApi::safe_halt(self, "disconnect");
        }
        {
            let mut inner = self.inner.lock();
            let (x, y) = (inner.s.x, inner.s.y);
            inner.s = MachineState {
                x,
                y,
                ..MachineState::default()
            };
        }
        self.fsm.offline("disconnected");
        self.snapshot.store(Arc::new(self.inner.lock().s.clone()));
    }

    fn state(&self) -> MachineState {
        for ev in self.advance() {
            self.events.publish(ev);
        }
        self.inner.lock().s.clone()
    }

    fn snapshot(&self) -> Arc<MachineState> {
        for ev in self.advance() {
            self.events.publish(ev);
        }
        self.snapshot.load_full()
    }

    fn is_simulator(&self) -> bool {
        true
    }

    fn is_demo(&self) -> bool {
        true
    }

    fn endpoint(&self) -> Option<(String, u16)> {
        None
    }

    fn safety(&self) -> SafetyStatus {
        self.fsm.status()
    }

    fn arm(&self, reason: &str, source: &str) -> bool {
        if self.plugin_policy_check(source, "arm", reason).is_some() {
            return false;
        }
        if self.fsm.arm().is_ok() {
            self.events.publish(MachineEvent::Armed);
            true
        } else {
            false
        }
    }

    fn set_plugin_policy(&self, policy: Option<PluginPolicy>) {
        self.inner.lock().plugin_policy = policy;
    }

    fn plugin_policy_check(&self, source: &str, action: &str, reason: &str) -> Option<String> {
        if !source.starts_with("plugin:") || !PLUGIN_PRIVILEGED.contains(&action) {
            return None;
        }
        let policy = self.inner.lock().plugin_policy.clone();
        match policy {
            None => Some(format!(
                "{action} refused for {source}: no plugin policy allows it"
            )),
            Some(fn_pol) => fn_pol(source, action, reason),
        }
    }

    fn start_generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    fn start_job(&self, job: &JobSpec, generation: Option<u64>) -> bool {
        if let Some(g) = generation
            && g != self.start_generation()
        {
            return false;
        }
        if !self.motion_ok() || self.job_active() || job.points.is_empty() {
            return false;
        }
        let _ = self.advance();
        let emits = job.mode == "process" && self.laser_enabled && !job.dry_run;
        let action = if job.mode == "frame" {
            PreflightAction::Frame
        } else if emits {
            PreflightAction::Start
        } else {
            PreflightAction::DryRun
        };
        let alarms: Vec<String> = self
            .inner
            .lock()
            .active_alarms
            .iter()
            .map(|a| a.text.clone())
            .collect();
        let st = self.fsm.status();
        let rep = pf_check(PreflightInput {
            action: Some(action),
            document: if job.mode != "frame" {
                job.document.as_ref()
            } else {
                None
            },
            extent: if job.mode != "frame" {
                job.cut_bounds
            } else {
                job.bounds
            },
            travel: Some(self.travel_limits()),
            homed: Some(true),
            require_homed: false,
            armed: st.armed,
            emits,
            alarms: &alarms,
            fault: &st.fault,
            selected_only: job.selected_only,
            ..PreflightInput::default()
        });
        if self.refuse_if_bad(rep) {
            return false;
        }
        let speed = if job.speed_mm_s > 0.0 {
            job.speed_mm_s
        } else {
            DEMO_RAPID / 2.0
        };
        self.run_path(job.points.clone(), speed, &job.mode, emits)
    }

    fn disarm(&self, reason: &str) {
        self.invalidate_starts();
        if self.job_active() && self.fsm.armed() {
            self.stop(true);
        }
        if self.fsm.disarm(reason) {
            self.events.publish(MachineEvent::Disarmed {
                reason: reason.to_string(),
            });
        }
    }

    fn reset_fault(&self) -> bool {
        self.fsm.reset(false).is_ok()
    }

    fn safe_halt(&self, reason: &str) {
        self.inner.lock().halts.push(reason.to_string());
        self.stop(true);
    }

    fn operator_action(&self, _what: &str) {}

    fn preflight(
        &self,
        action: PreflightAction,
        document: Option<&Document>,
        selected_only: bool,
        target: Option<(f64, f64)>,
    ) -> PreflightReport {
        let st = self.fsm.status();
        let emits = matches!(
            action,
            PreflightAction::Start | PreflightAction::Resume | PreflightAction::LaserTest
        ) && self.laser_enabled;
        let alarms: Vec<String> = self
            .inner
            .lock()
            .active_alarms
            .iter()
            .map(|a| a.text.clone())
            .collect();
        pf_check(PreflightInput {
            action: Some(action),
            document,
            target,
            travel: Some(self.travel_limits()),
            homed: Some(true),
            require_homed: false,
            armed: st.armed,
            emits,
            alarms: &alarms,
            fault: &st.fault,
            selected_only,
            ..PreflightInput::default()
        })
    }

    fn home(&self, axes: &str) {
        if !self.motion_ok() {
            return;
        }
        let _ = self.advance();
        let (x, y) = {
            let mut inner = self.inner.lock();
            if axes.contains('Z') {
                inner.s.z = 0.0;
            }
            (
                if axes.contains('X') { 0.0 } else { inner.s.x },
                if axes.contains('Y') { 0.0 } else { inner.s.y },
            )
        };
        let _ = self.run_path(vec![(x, y)], DEMO_RAPID, "origin", false);
    }

    fn jog_start(&self, axis: &str, direction: i32, fast: bool) {
        if !self.motion_ok() || self.job_active() {
            return;
        }
        let _ = self.advance();
        let mut inner = self.inner.lock();
        inner.jog.insert(
            axis.to_ascii_uppercase(),
            (
                if direction > 0 { 1 } else { -1 },
                if fast { DEMO_JOG_FAST } else { DEMO_JOG_SLOW },
            ),
        );
        inner.s.mode = "jog".to_string();
    }

    fn jog_stop(&self, axis: Option<&str>) {
        let _ = self.advance();
        let mut inner = self.inner.lock();
        if let Some(a) = axis {
            inner.jog.remove(&a.to_ascii_uppercase());
        } else {
            inner.jog.clear();
        }
        if inner.jog.is_empty() && inner.s.mode == "jog" {
            inner.s.mode = "ready".to_string();
        }
    }

    fn jog_keepalive(&self) {}

    fn jog_step(&self, axis: &str, direction: i32, step_mm: f64, _fast: bool) {
        if !self.motion_ok() || self.job_active() {
            return;
        }
        let _ = self.advance();
        let delta = if direction > 0 { step_mm } else { -step_mm };
        let mut inner = self.inner.lock();
        match axis.to_ascii_uppercase().as_str() {
            "X" => inner.s.x += delta,
            "Y" => inner.s.y += delta,
            "Z" => inner.s.z += delta,
            "W" => inner.s.w += delta,
            _ => {}
        }
    }

    fn move_to(&self, x: f64, y: f64) {
        if !self.motion_ok() || self.job_active() {
            return;
        }
        let rep = self.preflight(PreflightAction::Move, None, false, Some((x, y)));
        if self.refuse_if_bad(rep) {
            return;
        }
        let _ = self.advance();
        let _ = self.run_path(vec![(x, y)], DEMO_RAPID, "dry_run", false);
    }

    fn move_by(&self, dx: f64, dy: f64, _speed: Option<f64>, _acc: Option<f64>) {
        let (x, y) = self.head_position(false);
        self.move_to(x + dx, y + dy);
    }

    fn set_origin(&self) {}

    fn go_origin_point(&self) {
        self.move_to(0.0, 0.0);
    }

    fn set_output(&self, name: &str, on: bool) -> Result<(), String> {
        let mut inner = self.inner.lock();
        if !inner.s.outputs.contains_key(name) {
            return Err(format!("unknown output '{name}'"));
        }
        if on && matches!(name, "laser" | "shutter") && !self.fsm.armed() {
            return Err(format!("output {name} refused: not armed"));
        }
        inner.s.outputs.insert(name.to_string(), on);
        Ok(())
    }

    fn set_gas_type(&self, gas_type: i32) {
        self.inner.lock().s.gas_type = gas_type;
    }

    fn set_laser_power(&self, pct: f64) {
        self.inner.lock().s.laser_power_pct = pct;
    }

    fn laser_press(&self) {
        let _ = self.set_output("laser", true);
    }

    fn laser_release(&self) {
        let _ = self.set_output("laser", false);
    }

    fn laser_off(&self) {
        self.inner
            .lock()
            .s
            .outputs
            .insert("laser".to_string(), false);
    }

    fn laser_test(&self, duration_s: f64, power_pct: Option<f64>) {
        if !self.motion_ok() || self.job_active() || !self.fsm.armed() {
            return;
        }
        let now = (self.clock)();
        let mut inner = self.inner.lock();
        if let Some(p) = power_pct {
            inner.s.laser_power_pct = p;
        }
        inner.s.outputs.insert("laser".to_string(), true);
        inner.laser_until = now + duration_s.max(0.0);
    }

    fn start(&self, document: &Document, selected_only: bool) {
        if !self.motion_ok() {
            return;
        }
        if self.inner.lock().s.mode == "pause" && !self.inner.lock().path.is_empty() {
            self.resume("exact", Some(document));
            return;
        }
        let pts = DemoInner::doc_points(document, selected_only);
        if pts.is_empty() {
            return;
        }
        let _ = self.advance();
        let emits = self.laser_enabled;
        let rep = self.preflight(
            if emits {
                PreflightAction::Start
            } else {
                PreflightAction::DryRun
            },
            Some(document),
            selected_only,
            None,
        );
        if self.refuse_if_bad(rep) {
            return;
        }
        let speed = document
            .layers
            .values()
            .map(|l| l.speed)
            .fold(f64::INFINITY, f64::min);
        let speed = if speed.is_finite() {
            speed.max(1.0)
        } else {
            100.0
        };
        let _ = self.run_path(pts, speed, "process", emits);
    }

    fn dry_run(&self, document: &Document) {
        if !self.motion_ok() || self.job_active() {
            return;
        }
        let pts = DemoInner::doc_points(document, false);
        if pts.is_empty() {
            return;
        }
        let rep = self.preflight(PreflightAction::DryRun, Some(document), false, None);
        if self.refuse_if_bad(rep) {
            return;
        }
        let _ = self.run_path(pts, DEMO_RAPID / 2.0, "dry_run", false);
    }

    fn frame(&self, document: &Document) {
        if !self.motion_ok() || self.job_active() {
            return;
        }
        let bb = document.bbox();
        if bb.is_empty() {
            return;
        }
        let rep = self.preflight(PreflightAction::Frame, None, false, None);
        if self.refuse_if_bad(rep) {
            return;
        }
        let (x0, y0, x1, y1) = bb.to_tuple();
        let _ = self.run_path(
            vec![(x0, y0), (x1, y0), (x1, y1), (x0, y1), (x0, y0)],
            DEMO_RAPID / 2.0,
            "frame",
            false,
        );
    }

    fn pause(&self) {
        let _ = self.advance();
        let mut inner = self.inner.lock();
        if matches!(inner.s.mode.as_str(), "process" | "dry_run" | "frame") {
            inner.resume_mode = inner.s.mode.clone();
            inner.s.mode = "pause".to_string();
            inner.s.outputs.insert("laser".to_string(), false);
            drop(inner);
            self.fsm.job_paused(true);
        }
    }

    fn resume(&self, _mode: &str, _document: Option<&Document>) {
        let _ = self.advance();
        if self.fsm.faulted() {
            return;
        }
        let mut inner = self.inner.lock();
        if inner.s.mode == "pause" {
            inner.s.mode = inner.resume_mode.clone();
            drop(inner);
            self.fsm.job_resumed();
        }
    }

    fn stop(&self, _wait: bool) {
        self.invalidate_starts();
        let _ = self.advance();
        let (was, mode, dur, disarm) = {
            let mut inner = self.inner.lock();
            let was = self.job_active()
                && matches!(
                    inner.s.mode.as_str(),
                    "process" | "dry_run" | "frame" | "pause"
                );
            let mode = if inner.s.mode == "pause" {
                inner.resume_mode.clone()
            } else {
                inner.s.mode.clone()
            };
            inner.path.clear();
            inner.jog.clear();
            inner.s.mode = if inner.s.connected {
                "ready".to_string()
            } else {
                "offline".to_string()
            };
            inner.s.speed = 0.0;
            inner.s.outputs.insert("laser".to_string(), false);
            let dur = (self.clock)() - inner.job_t0;
            let disarm = inner.emits;
            inner.keep_armed = false;
            (was, mode, dur, disarm)
        };
        if was {
            self.fsm.job_ended("stopped", disarm);
            self.events.publish(MachineEvent::JobFinished {
                mode,
                ok: false,
                reason: "stopped".to_string(),
                resume: false,
                tracked: true,
                duration_s: dur,
            });
        }
    }

    fn step_backward(&self, length_mm: f64) {
        let _ = self.advance();
        let mut inner = self.inner.lock();
        if !inner.path.is_empty() && inner.s.mode == "pause" {
            inner.path_pos = (inner.path_pos - length_mm).max(0.0);
            let (x, y) = inner.point_at(inner.path_pos);
            inner.s.x = x;
            inner.s.y = y;
        }
    }

    fn step_forward(&self, length_mm: f64) {
        let _ = self.advance();
        let mut inner = self.inner.lock();
        if !inner.path.is_empty() && inner.s.mode == "pause" {
            inner.path_pos = (inner.path_pos + length_mm).min(inner.path_len);
            let (x, y) = inner.point_at(inner.path_pos);
            inner.s.x = x;
            inner.s.y = y;
        }
    }

    fn job_active(&self) -> bool {
        self.fsm.state().is_job_state()
    }

    fn job_phase(&self) -> JobPhase {
        match self.fsm.state() {
            SafetyState::Running { .. } => JobPhase::Running,
            SafetyState::Paused {
                has_breakpoint: true,
                ..
            } => JobPhase::AtBreakpoint,
            SafetyState::Paused {
                has_breakpoint: false,
                ..
            } => JobPhase::Holding,
            _ => JobPhase::Idle,
        }
    }

    fn head_position(&self, _fresh: bool) -> (f64, f64) {
        let s = self.state();
        (s.x, s.y)
    }

    fn clear_alarms(&self) {
        let mut inner = self.inner.lock();
        inner.s.alarms.clear();
        inner.active_alarms.clear();
    }
}
