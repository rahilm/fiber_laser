//! Protocol-agnostic [`MachineHost`] implementing `MachineApi` and `HaltTarget`
//! generically for any `Arc<dyn MachineDriver>` + `MachineProfile`.

use crate::clock::Clock;
use crate::hal_supervisor::{
    HalInterlockMonitor, HalStartGate, HalStartGateRequest, HalSupervisor, HalSupervisorConfig,
};
use arc_swap::ArcSwap;
use parking_lot::Mutex;
use rslaser_hal::{
    AlarmEntry, AuxHealth, AuxiliaryDeviceBus, CanonicalJobIr, CompiledArtifact, DiagSection,
    DriverSession, DriverTelemetry, EndpointLockGuard, EndpointUri, HalError, HaltReport,
    JobCursor, JobRunMode, MachineCapabilities, MachineDriver, MachineMode, MachineProfile,
    SealedTransport, SimBackend, StreamOptions, StreamOutcome,
};
use rslaser_machine::{
    Document, EventBus, FaultRecord, HaltTarget, JobLifecycle, JobPhase, JobSpec, MachineApi,
    MachineEvent, MachineState, OUTPUTS, PluginPolicy, PreflightAction, PreflightInput,
    PreflightReport, START_POSITION_TOL_MM, SafetyFsm, SafetyState, SafetyStatus, TravelLimits,
    preflight_check, runtime_dir,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

struct ActiveSession {
    session: Box<dyn DriverSession>,
    transport: SealedTransport,
}

struct JobEndedGuard<'a> {
    fsm: &'a SafetyFsm,
    lifecycle: &'a JobLifecycle,
    keep_armed: bool,
    reason: String,
    active: bool,
}

impl<'a> Drop for JobEndedGuard<'a> {
    fn drop(&mut self) {
        if self.active {
            self.lifecycle.worker_ended(&self.reason);
            self.fsm.job_ended(&self.reason, !self.keep_armed);
        }
    }
}

/// Generic host binding any [`MachineDriver`] + [`MachineProfile`] beneath [`HalSupervisor`],
/// [`HalStartGate`], [`HalInterlockMonitor`], `SafetyFsm`, and `EndpointLockGuard`.
pub struct MachineHost {
    driver: Arc<dyn MachineDriver>,
    profile: Mutex<MachineProfile>,
    live_capabilities: ArcSwap<MachineCapabilities>,
    clock: Arc<dyn Clock>,
    sim_override: Mutex<Option<Arc<dyn SimBackend>>>,
    events: EventBus,
    supervisor: Arc<HalSupervisor>,
    interlocks: HalInterlockMonitor,
    aux_bus: Mutex<AuxiliaryDeviceBus>,
    aux_health: Mutex<Vec<AuxHealth>>,
    session: Mutex<Option<ActiveSession>>,
    latest_telemetry: Mutex<Option<DriverTelemetry>>,
    state_cache: ArcSwap<MachineState>,
    last_preflight: Mutex<Option<PreflightReport>>,
    lifecycle: JobLifecycle,
    generation: AtomicU64,
    plugin_policy: Mutex<Option<PluginPolicy>>,
    active_cursor: Mutex<Option<JobCursor>>,
    active_run_mode: Mutex<JobRunMode>,
    last_progress: Mutex<f64>,
    is_sim: AtomicBool,
    jog_active: AtomicBool,
    homing: AtomicBool,
    follower_configured: AtomicBool,
    laser_power_pct: Mutex<f64>,
    gas_type: Mutex<i32>,
    pending_halt: Mutex<Option<(String, bool)>>,
}

impl MachineHost {
    pub fn new(
        driver: Arc<dyn MachineDriver>,
        profile: MachineProfile,
        clock: Arc<dyn Clock>,
        sim_override: Option<Arc<dyn SimBackend>>,
    ) -> Self {
        let mut capabilities = driver.static_capabilities();
        profile.apply_capability_overrides(&mut capabilities);
        let is_sim = matches!(profile.endpoint, EndpointUri::Sim { .. }) || sim_override.is_some();
        let follower_configured = capabilities.supports_height_follower
            && profile
                .driver_params
                .get("follower_enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);

        let sup_cfg = HalSupervisorConfig {
            stream_link_deadline_ms: profile.safety_deadlines.link_timeout_ms,
            idle_link_deadline_ms: profile.safety_deadlines.link_timeout_ms.saturating_mul(4),
            halt_step_timeout_ms: profile.safety_deadlines.halt_step_timeout_ms,
            halt_retry_interval_ms: profile.safety_deadlines.halt_retry_interval_ms,
            heartbeat_interval_ms: profile.safety_deadlines.heartbeat_interval_ms,
            heartbeat_output: profile
                .driver_params
                .get("heartbeat_output")
                .and_then(|v| v.as_integer())
                .unwrap_or(0)
                .clamp(0, 26) as u8,
            guarded_outputs: profile.guarded_outputs.clone(),
        };

        let events = EventBus::new();
        let fsm = Arc::new(SafetyFsm::new(None));
        fsm.set_simulator(is_sim);

        let supervisor = Arc::new(HalSupervisor::new(
            fsm,
            driver.classifier(),
            Arc::clone(&clock),
            sup_cfg,
            None,
        ));

        let mut init_state = MachineState::default();
        init_state.safety = SafetyState::default().as_str().to_string();
        for desc in &capabilities.io_points {
            if desc.is_output {
                init_state
                    .outputs
                    .insert(desc.logical_name.clone(), desc.default_on);
            }
        }

        Self {
            driver,
            profile: Mutex::new(profile),
            live_capabilities: ArcSwap::from_pointee(capabilities),
            clock,
            sim_override: Mutex::new(sim_override),
            events,
            supervisor,
            interlocks: HalInterlockMonitor::new(),
            aux_bus: Mutex::new(AuxiliaryDeviceBus::new()),
            aux_health: Mutex::new(Vec::new()),
            session: Mutex::new(None),
            latest_telemetry: Mutex::new(None),
            state_cache: ArcSwap::from_pointee(init_state),
            last_preflight: Mutex::new(None),
            lifecycle: JobLifecycle::new(),
            generation: AtomicU64::new(0),
            plugin_policy: Mutex::new(None),
            active_cursor: Mutex::new(None),
            active_run_mode: Mutex::new(JobRunMode::DryRun),
            last_progress: Mutex::new(0.0),
            is_sim: AtomicBool::new(is_sim),
            jog_active: AtomicBool::new(false),
            homing: AtomicBool::new(false),
            follower_configured: AtomicBool::new(follower_configured),
            laser_power_pct: Mutex::new(10.0),
            gas_type: Mutex::new(0),
            pending_halt: Mutex::new(None),
        }
    }

    pub fn driver(&self) -> &Arc<dyn MachineDriver> {
        &self.driver
    }

    pub fn profile(&self) -> MachineProfile {
        self.profile.lock().clone()
    }

    pub fn supervisor(&self) -> &Arc<HalSupervisor> {
        &self.supervisor
    }

    pub fn set_follower_configured(&self, configured: bool) {
        self.follower_configured
            .store(configured, Ordering::Release);
    }

    pub fn set_aux_bus(&self, bus: AuxiliaryDeviceBus) {
        *self.aux_bus.lock() = bus;
    }

    pub fn latest_telemetry(&self) -> Option<DriverTelemetry> {
        self.latest_telemetry.lock().clone()
    }

    pub fn latched_fault(&self) -> Option<FaultRecord> {
        self.supervisor.fsm().state().fault_record().cloned()
    }

    /// Re-apply a previously latched fault (e.g. restored from `MachineRegistry` when switching
    /// back to a faulted profile).
    pub fn restore_latched_fault(&self, fault: FaultRecord) {
        self.supervisor.fsm().raise_fault(&fault.reason);
        self.refresh_state_cache();
    }

    pub fn diag_sections(&self) -> Vec<DiagSection> {
        let mut guard = self.session.lock();
        let Some(active) = guard.as_mut() else {
            return Vec::new();
        };
        let mut link = self.supervisor.guarded_link_ref(&mut active.transport);
        active.session.diagnostic_sections(&mut link)
    }

    /// Poll fresh telemetry from the active session and update state snapshot & interlocks.
    pub fn poll_once(&self) -> Result<DriverTelemetry, HalError> {
        let (tel, sess_caps, aux_health) = {
            let mut guard = self.session.lock();
            let Some(active) = guard.as_mut() else {
                return Err(HalError::Closed);
            };
            let mut link = self.supervisor.guarded_link_ref(&mut active.transport);
            let tel = active.session.poll_telemetry(&mut link)?;
            let sess_caps = active.session.capabilities();
            let health = self.aux_bus.lock().poll_all(self.clock.as_ref());
            (tel, sess_caps, health)
        };
        self.live_capabilities.store(Arc::new(sess_caps.clone()));

        let job_active = self.job_active();
        let armed = self.supervisor.fsm().armed();
        let trips = {
            let bus = self.aux_bus.lock();
            let bus_opt = if bus.is_empty() { None } else { Some(&*bus) };
            self.interlocks.evaluate(
                &tel,
                &sess_caps,
                self.follower_configured.load(Ordering::Acquire),
                bus_opt,
                &aux_health,
                job_active,
                tel.emitting,
                armed,
            )
        };
        *self.aux_health.lock() = aux_health;
        *self.latest_telemetry.lock() = Some(tel.clone());
        self.homing
            .store(tel.mode == MachineMode::Homing, Ordering::Release);
        if let Some(cur) = &tel.cursor {
            *self.active_cursor.lock() = Some(cur.clone());
        }
        self.refresh_state_cache();

        if !trips.is_empty() {
            let msg = trips
                .iter()
                .map(|t| format!("{}: {}", t.source, t.message))
                .collect::<Vec<_>>()
                .join("; ");
            MachineApi::safe_halt(self, &format!("interlock trip: {msg}"));
        }
        Ok(tel)
    }

    /// Advance supervisor link-loss watchdog and 500 ms halt retry timer.
    pub fn tick_watchdog(&self) -> Option<String> {
        let streaming = matches!(
            self.lifecycle.phase(),
            JobPhase::Running | JobPhase::Starting
        );
        if let Some(reason) = self.supervisor.check_link_watchdog(streaming) {
            self.events.publish(MachineEvent::LinkLost {
                reason: reason.clone(),
                during_job: streaming,
            });
            self.refresh_state_cache();
            return Some(reason);
        }
        if let Some((reason, pause_only)) = self.supervisor.should_retry_halt()
            && let Some(mut active) = self.session.try_lock().and_then(|mut g| g.take())
        {
            let mut link = self.supervisor.guarded_link_ref(&mut active.transport);
            if let Ok(rep) = active.session.execute_halt(&mut link, &reason, pause_only) {
                self.supervisor.mark_halt_result(rep);
            }
            *self.session.lock() = Some(active);
        }
        None
    }

    /// Compile, emission-audit (fail-closed), preflight, start-gate verify, and stream a
    /// [`CanonicalJobIr`] through the active driver session.
    pub fn run_ir(
        &self,
        ir: &CanonicalJobIr,
        expected_generation: Option<u64>,
    ) -> Result<StreamOutcome, String> {
        self.run_ir_internal(ir, expected_generation, ir.resume_from.is_some())
    }

    fn run_ir_internal(
        &self,
        ir: &CanonicalJobIr,
        expected_generation: Option<u64>,
        is_resume: bool,
    ) -> Result<StreamOutcome, String> {
        let profile = self.profile();
        let compiler = self.driver.compiler();
        let artifact = compiler
            .compile(ir, &profile)
            .map_err(|e| format!("compile failed: {e}"))?;

        self.run_compiled_artifact_internal(&artifact, ir, expected_generation, is_resume)
    }

    /// Execute an already-compiled artifact with full fail-closed audit, preflight, and StartGate.
    pub fn run_compiled_artifact(
        &self,
        artifact: &CompiledArtifact,
        ir: &CanonicalJobIr,
        expected_generation: Option<u64>,
    ) -> Result<StreamOutcome, String> {
        self.run_compiled_artifact_internal(
            artifact,
            ir,
            expected_generation,
            ir.resume_from.is_some(),
        )
    }

    fn run_compiled_artifact_internal(
        &self,
        artifact: &CompiledArtifact,
        ir: &CanonicalJobIr,
        expected_generation: Option<u64>,
        is_resume: bool,
    ) -> Result<StreamOutcome, String> {
        let profile = self.profile();
        let compiler = self.driver.compiler();

        // Fail-closed emission audit: Err(_) MUST be treated as emits = true!
        let emits = match compiler.audit_emission(artifact, &profile.guarded_outputs) {
            Ok(audit) => audit.emits || ir.run_mode.emits_by_intent(),
            Err(_) => true,
        };

        let travel = Some(TravelLimits::new(
            (0.0, profile.work_area_mm[0]),
            (0.0, profile.work_area_mm[1]),
            format!("profile:{}", profile.id),
        ));
        let extent_opt = compiler
            .compiled_extent_mm(artifact)
            .ok()
            .map(|(lo, hi)| (lo[0], lo[1], hi[0], hi[1]));

        let action = match ir.run_mode {
            JobRunMode::Cut => PreflightAction::Start,
            JobRunMode::DryRun => PreflightAction::DryRun,
            JobRunMode::Frame => PreflightAction::Frame,
            JobRunMode::LaserTest => PreflightAction::LaserTest,
        };

        let tel = self
            .poll_once()
            .map_err(|e| format!("failed to poll telemetry before start: {e}"))?;

        let alarm_texts: Vec<String> = tel.alarms.iter().map(|a| a.text.clone()).collect();
        let fault_reason = self.supervisor.fsm().fault_reason();
        let head = (
            tel.axes.first().map(|a| a.pos_mm).unwrap_or(0.0),
            tel.axes.get(1).map(|a| a.pos_mm).unwrap_or(0.0),
        );
        let pre = preflight_check(PreflightInput {
            action: Some(action),
            document: ir.document.as_ref(),
            wire_extent: extent_opt,
            job_start_mm: Some((ir.start_mm[0], ir.start_mm[1])),
            extent: extent_opt,
            target: None,
            travel,
            homed: Some(tel.homed),
            require_homed: profile.safety_deadlines.require_homed,
            armed: self.supervisor.fsm().armed(),
            emits,
            layer_table: Some(&ir.layers),
            alarms: &alarm_texts,
            fault: &fault_reason,
            selected_only: ir.selected_only,
            head: Some(head),
            ..PreflightInput::default()
        });
        *self.last_preflight.lock() = Some(pre.clone());
        if !pre.ok() {
            return Err(pre.summary());
        }

        let aux_health = self.aux_health.lock().clone();
        let safety_state = self.supervisor.fsm().state();
        let is_paused = matches!(safety_state, SafetyState::Paused { .. });
        let allow_paused_resume = is_resume && is_paused;
        let current_gen = self.generation.load(Ordering::Acquire);
        let live_caps = self.live_capabilities.load();
        let token = {
            let bus = self.aux_bus.lock();
            let bus_opt = if bus.is_empty() { None } else { Some(&*bus) };
            HalStartGate::verify(HalStartGateRequest {
                action,
                expected_generation,
                current_generation: current_gen,
                safety_state: &safety_state,
                connected: self.session.lock().is_some(),
                job_busy: self.lifecycle.phase().is_live()
                    || (!allow_paused_resume && safety_state.is_job_state()),
                jog_active: self.jog_active.load(Ordering::Acquire),
                homing: self.homing.load(Ordering::Acquire),
                has_breakpoint: self.active_cursor.lock().is_some(),
                resume: is_resume,
                job_like: matches!(ir.run_mode, JobRunMode::Cut | JobRunMode::DryRun),
                emits,
                armed: self.supervisor.fsm().armed(),
                dry_run_only: self.supervisor.fsm().dry_run(),
                require_homed: profile.safety_deadlines.require_homed,
                follower_configured: self.follower_configured.load(Ordering::Acquire),
                job_start_mm: Some((ir.start_mm[0], ir.start_mm[1])),
                start_position_tol_mm: START_POSITION_TOL_MM,
                capabilities: &live_caps,
                telemetry: &tel,
                aux_bus: bus_opt,
                aux_health: &aux_health,
            })
            .map_err(|e| e.reason)?
        };

        // Operator-approved start/resume clears any latched halt/preempt from prior stop/pause.
        self.supervisor.clear_halt_latch();
        if self.generation.load(Ordering::Acquire) == current_gen {
            *self.pending_halt.lock() = None;
        }

        if !self
            .lifecycle
            .begin_start(ir.run_mode.as_str(), "hal start")
        {
            return Err("another job is already starting or running".to_string());
        }
        if allow_paused_resume {
            if emits && !self.supervisor.fsm().armed() {
                self.lifecycle.end_start(false);
                return Err(
                    "start refused: the job fires the laser and the machine is not armed"
                        .to_string(),
                );
            }
            self.supervisor.fsm().job_resumed();
        } else if let Err(err) = self.supervisor.fsm().job_started(emits) {
            self.lifecycle.end_start(false);
            return Err(err);
        }
        self.lifecycle.end_start(true);
        *self.active_run_mode.lock() = ir.run_mode;
        *self.last_progress.lock() = 0.0;
        let keep_armed = self.supervisor.fsm().take_keep_armed_next();
        self.events.publish(MachineEvent::JobStarted {
            mode: ir.run_mode.as_str().to_string(),
            info: ir.job_id.clone(),
            resume: is_resume,
            tracked: true,
        });

        let mut guard = JobEndedGuard {
            fsm: self.supervisor.fsm(),
            lifecycle: &self.lifecycle,
            keep_armed,
            reason: "completed".to_string(),
            active: true,
        };

        let opts = StreamOptions {
            max_buffer_ms: profile.safety_deadlines.max_buffer_ms,
            underrun_timeout_ms: 40,
            chunk_size_bytes: 16,
            dry_run: matches!(ir.run_mode, JobRunMode::DryRun),
            frame_only: matches!(ir.run_mode, JobRunMode::Frame),
            resume_from: ir.resume_from.clone(),
            speed_override_pct: ir.speed_override_pct,
            power_override_pct: ir.power_override_pct,
            poll_interval_ms: profile.safety_deadlines.poll_interval_ms as u64,
        };

        let mut pending_pause_only: Option<bool> = None;
        let outcome = {
            let mut sguard = self.session.lock();
            let Some(active) = sguard.as_mut() else {
                guard.reason = "disconnected".to_string();
                return Err("session closed before stream started".to_string());
            };
            let mut link = self.supervisor.guarded_link_ref(&mut active.transport);
            let res = active
                .session
                .stream_job(&mut link, artifact, opts, token, &mut |upd| {
                    if let Some(cur) = upd.cursor {
                        *self.active_cursor.lock() = Some(cur);
                    }
                    *self.last_progress.lock() = upd.progress;
                    let mut st = (**self.state_cache.load()).clone();
                    st.progress = upd.progress;
                    self.state_cache.store(Arc::new(st));
                    self.events.publish(MachineEvent::JobProgress {
                        mode: ir.run_mode.as_str().to_string(),
                        fraction: upd.progress,
                        index: -1,
                    });
                });
            // If a halt was requested while streaming, execute it immediately now.
            if let Some((pending_reason, pause_only)) = self.pending_halt.lock().take() {
                pending_pause_only = Some(pause_only);
                if let Ok(rep) = active
                    .session
                    .execute_halt(&mut link, &pending_reason, pause_only)
                {
                    self.supervisor.mark_halt_result(rep);
                }
            }
            res
        };

        match outcome {
            Ok(out) => {
                let mut finish_reason = match &out {
                    StreamOutcome::Completed => "completed".to_string(),
                    StreamOutcome::Paused { .. } => "paused".to_string(),
                    StreamOutcome::Cancelled { .. } => "cancelled".to_string(),
                    StreamOutcome::Faulted(f) => f.reason.clone(),
                };
                match &out {
                    StreamOutcome::Completed => {
                        guard.reason = "completed".to_string();
                        *self.active_cursor.lock() = None;
                        *self.last_progress.lock() = 1.0;
                    }
                    StreamOutcome::Paused { cursor } => {
                        *self.active_cursor.lock() = Some(cursor.clone());
                        guard.active = false;
                        self.lifecycle.worker_ended("paused");
                        self.supervisor.fsm().job_paused(true);
                    }
                    StreamOutcome::Cancelled { cursor } => {
                        if pending_pause_only == Some(true) {
                            *self.active_cursor.lock() = cursor.clone();
                            guard.active = false;
                            self.lifecycle.worker_ended("paused");
                            self.supervisor.fsm().job_paused(cursor.is_some());
                            finish_reason = "paused".to_string();
                        } else {
                            guard.reason = "cancelled".to_string();
                            *self.active_cursor.lock() = None;
                            *self.last_progress.lock() = 0.0;
                        }
                    }
                    StreamOutcome::Faulted(f) => {
                        guard.reason = format!("faulted: {}", f.reason);
                        self.supervisor.fsm().raise_fault(&f.reason);
                    }
                }
                drop(guard);
                let _ = self.poll_once();
                self.events.publish(MachineEvent::JobFinished {
                    mode: ir.run_mode.as_str().to_string(),
                    ok: matches!(out, StreamOutcome::Completed),
                    reason: finish_reason,
                    resume: is_resume,
                    tracked: true,
                    duration_s: artifact.metadata().estimated_duration_s,
                });
                self.refresh_state_cache();
                Ok(out)
            }
            Err(e) => {
                guard.reason = format!("stream error: {e}");
                self.supervisor.fsm().raise_fault(&guard.reason);
                drop(guard);
                self.refresh_state_cache();
                Err(e.to_string())
            }
        }
    }

    pub fn execute_halt_report(&self, reason: &str, pause_only: bool) -> Option<HaltReport> {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.supervisor.trigger_halt(reason, pause_only);
        self.jog_active.store(false, Ordering::Release);

        let report = if let Some(mut guard) = self.session.try_lock() {
            if let Some(active) = guard.as_mut() {
                let mut link = self.supervisor.guarded_link_ref(&mut active.transport);
                match active.session.execute_halt(&mut link, reason, pause_only) {
                    Ok(rep) => {
                        self.supervisor.mark_halt_result(rep.clone());
                        Some(rep)
                    }
                    Err(err) => {
                        let rep = HaltReport {
                            reason: reason.to_string(),
                            pause_only,
                            steps: vec![format!("halt error: {err}")],
                            duration_ms: 0.0,
                            confirmed: false,
                            attempts: 1,
                        };
                        self.supervisor.mark_halt_result(rep.clone());
                        Some(rep)
                    }
                }
            } else {
                None
            }
        } else {
            // Worker currently holds session lock; PreemptSignal is already triggered.
            // Hard stop (pause_only == false) always wins over a pending pause (true).
            let mut ph = self.pending_halt.lock();
            let overwrite = match &*ph {
                None => true,
                Some((_, existing_pause)) => !pause_only || *existing_pause,
            };
            if overwrite {
                *ph = Some((reason.to_string(), pause_only));
            }
            None
        };

        if !pause_only {
            *self.active_cursor.lock() = None;
            *self.last_progress.lock() = 0.0;
            self.supervisor.fsm().job_ended(reason, true);
            self.supervisor.fsm().disarm(reason);
        }
        self.refresh_state_cache();
        report
    }

    fn refresh_state_cache(&self) {
        let safety_status = self.supervisor.fsm().status();
        let tel_opt = self.latest_telemetry.lock().clone();
        let mut st = MachineState::default();
        st.safety = safety_status.state.as_str().to_string();
        st.armed = safety_status.armed;
        st.fault = safety_status.fault.clone();
        st.laser_power_pct = *self.laser_power_pct.lock();
        st.gas_type = *self.gas_type.lock();

        if let Some(tel) = tel_opt {
            st.connected = tel.connected;
            st.homed = tel.homed;
            st.mode = tel.mode.as_str().to_string();
            st.x = tel.axes.first().map(|a| a.pos_mm).unwrap_or(0.0);
            st.y = tel.axes.get(1).map(|a| a.pos_mm).unwrap_or(0.0);
            st.z = tel.axes.get(2).map(|a| a.pos_mm).unwrap_or(0.0);
            st.w = tel.axes.get(3).map(|a| a.pos_mm).unwrap_or(0.0);
            st.speed = tel.speed_mm_s;
            st.ftc = tel
                .follower
                .as_ref()
                .map(|f| f.state.clone())
                .unwrap_or_else(|| "offline".to_string());
            st.laser = if tel.emitting { "on" } else { "off" }.to_string();
            for name in OUTPUTS {
                let v = tel.outputs.get(name).copied().unwrap_or(false);
                st.outputs.insert(name.to_string(), v);
            }
            for (k, v) in tel.outputs {
                st.outputs.insert(k, v);
            }
            st.alarms = tel.alarms;
            st.progress = if tel.progress > 0.0 {
                tel.progress
            } else {
                *self.last_progress.lock()
            };
            st.link_ok = tel.link_ok;
        }
        self.state_cache.store(Arc::new(st));
    }

    fn connect_inner(&self, profile: MachineProfile) -> bool {
        self.disconnect();
        let is_sim = matches!(profile.endpoint, EndpointUri::Sim { .. })
            || self.sim_override.lock().is_some();

        let lock_guard = if is_sim {
            None
        } else {
            match EndpointLockGuard::acquire(&profile.endpoint, &runtime_dir()) {
                Ok(g) => Some(g),
                Err(e) => {
                    self.events.publish(MachineEvent::Log {
                        message: format!("endpoint locked: {e}"),
                        level: 2,
                        detail: profile.endpoint.display_uri(),
                    });
                    return false;
                }
            }
        };

        let sim = self.sim_override.lock().clone().or_else(|| {
            if matches!(profile.endpoint, EndpointUri::Sim { .. }) {
                self.driver.create_simulator(&profile)
            } else {
                None
            }
        });

        let (mut session, mut transport) =
            match self.driver.open(&profile, Arc::clone(&self.clock), sim) {
                Ok(pair) => pair,
                Err(e) => {
                    self.events.publish(MachineEvent::Log {
                        message: format!("open failed: {e}"),
                        level: 2,
                        detail: profile.endpoint.display_uri(),
                    });
                    return false;
                }
            };

        if let Some(guard) = lock_guard {
            transport.attach_lock(guard);
        }

        // Initial telemetry / handshake probe via GuardedLink.
        let initial_tel = {
            let mut link = self.supervisor.guarded_link_ref(&mut transport);
            session.poll_telemetry(&mut link)
        };
        let tel = match initial_tel {
            Ok(t) => t,
            Err(e) => {
                session.close();
                transport.close();
                self.events.publish(MachineEvent::Log {
                    message: format!("handshake/telemetry failed: {e}"),
                    level: 2,
                    detail: profile.endpoint.display_uri(),
                });
                return false;
            }
        };

        let live_caps = session.capabilities();
        let follower_configured = live_caps.supports_height_follower
            && profile
                .driver_params
                .get("follower_enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
        self.follower_configured
            .store(follower_configured, Ordering::Release);
        self.live_capabilities.store(Arc::new(live_caps));
        *self.profile.lock() = profile;
        self.is_sim.store(is_sim, Ordering::Release);
        self.supervisor.fsm().set_simulator(is_sim);
        *self.latest_telemetry.lock() = Some(tel);
        *self.session.lock() = Some(ActiveSession { session, transport });
        self.supervisor.mark_link_connected();
        self.supervisor.fsm().connected();
        self.refresh_state_cache();
        self.events.publish(MachineEvent::LinkRestored);
        true
    }
}

impl HaltTarget for MachineHost {
    fn safe_halt(&self, reason: &str) {
        let _ = self.execute_halt_report(reason, false);
    }

    fn raise_fault(&self, reason: &str) {
        self.supervisor.fsm().raise_fault(reason);
        self.refresh_state_cache();
    }
}

impl MachineApi for MachineHost {
    fn events(&self) -> &EventBus {
        &self.events
    }

    fn active_alarms(&self) -> Vec<AlarmEntry> {
        self.latest_telemetry
            .lock()
            .as_ref()
            .map(|t| t.alarms.clone())
            .unwrap_or_default()
    }

    fn laser_enabled(&self) -> bool {
        !self.supervisor.fsm().dry_run()
    }

    fn require_homed(&self) -> bool {
        self.profile.lock().safety_deadlines.require_homed
    }

    fn last_preflight(&self) -> Option<PreflightReport> {
        self.last_preflight.lock().clone()
    }

    fn connect(&self, host: Option<&str>, port: Option<u16>) -> bool {
        let mut profile = self.profile();
        if let (Some(h), Some(p)) = (host, port)
            && !h.trim().is_empty()
            && p > 0
        {
            profile.endpoint = match profile.endpoint {
                EndpointUri::Tcp { .. } => EndpointUri::Tcp {
                    host: h.to_string(),
                    port: p,
                },
                EndpointUri::Udp { local_port, .. } => EndpointUri::Udp {
                    host: h.to_string(),
                    port: p,
                    local_port,
                },
                other => other,
            };
        }
        self.connect_inner(profile)
    }

    fn connect_profile(&self, profile: &MachineProfile) -> bool {
        let mut offline_caps = self.driver.static_capabilities();
        profile.apply_capability_overrides(&mut offline_caps);
        self.live_capabilities.store(Arc::new(offline_caps));
        self.connect_inner(profile.clone())
    }

    fn disconnect(&self) {
        self.supervisor.mark_link_disconnected();
        if let Some(mut active) = self.session.lock().take() {
            active.session.close();
            active.transport.close();
        }
        let mut offline_caps = self.driver.static_capabilities();
        self.profile().apply_capability_overrides(&mut offline_caps);
        self.live_capabilities.store(Arc::new(offline_caps));
        self.aux_bus.lock().disconnect_all();
        self.supervisor.fsm().offline("disconnected");
        self.refresh_state_cache();
    }

    fn state(&self) -> MachineState {
        (*self.state_cache.load_full()).clone()
    }

    fn snapshot(&self) -> Arc<MachineState> {
        self.state_cache.load_full()
    }

    fn is_simulator(&self) -> bool {
        self.is_sim.load(Ordering::Acquire)
    }

    fn is_demo(&self) -> bool {
        false
    }

    fn endpoint(&self) -> Option<(String, u16)> {
        match &self.profile.lock().endpoint {
            EndpointUri::Udp { host, port, .. } | EndpointUri::Tcp { host, port } => {
                Some((host.clone(), *port))
            }
            _ => None,
        }
    }

    fn endpoint_uri(&self) -> Option<EndpointUri> {
        Some(self.profile.lock().endpoint.clone())
    }

    fn active_profile(&self) -> Option<MachineProfile> {
        Some(self.profile())
    }

    fn capabilities(&self) -> Option<MachineCapabilities> {
        if let Some(guard) = self.session.try_lock()
            && let Some(active) = guard.as_ref()
        {
            return Some(active.session.capabilities());
        }
        Some((**self.live_capabilities.load()).clone())
    }

    fn safety(&self) -> SafetyStatus {
        self.supervisor.fsm().status()
    }

    fn arm(&self, reason: &str, source: &str) -> bool {
        if let Some(deny) = self.plugin_policy_check(source, "arm", reason) {
            self.events.publish(MachineEvent::Log {
                message: deny,
                level: 2,
                detail: source.to_string(),
            });
            return false;
        }
        if self.supervisor.fsm().arm().is_ok() {
            self.refresh_state_cache();
            self.events.publish(MachineEvent::Armed);
            true
        } else {
            false
        }
    }

    fn set_plugin_policy(&self, policy: Option<PluginPolicy>) {
        *self.plugin_policy.lock() = policy;
    }

    fn plugin_policy_check(&self, source: &str, action: &str, reason: &str) -> Option<String> {
        let guard = self.plugin_policy.lock();
        guard.as_ref().and_then(|f| f(source, action, reason))
    }

    fn start_generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    fn start_job(&self, job: &JobSpec, generation: Option<u64>) -> bool {
        let run_mode = if job.dry_run || job.mode == "dry_run" {
            JobRunMode::DryRun
        } else if job.mode == "frame" {
            JobRunMode::Frame
        } else {
            JobRunMode::Cut
        };
        let ir = CanonicalJobIr {
            job_id: job.mode.clone(),
            run_mode,
            selected_only: job.selected_only,
            document: job.document.clone(),
            start_mm: [job.start_mm.0, job.start_mm.1, 0.0],
            ..CanonicalJobIr::default()
        };
        self.run_ir(&ir, generation).is_ok()
    }

    fn disarm(&self, reason: &str) {
        if self.supervisor.fsm().disarm(reason) {
            self.events.publish(MachineEvent::Disarmed {
                reason: reason.to_string(),
            });
            self.refresh_state_cache();
        }
    }

    fn reset_fault(&self) -> bool {
        let has_bp = self.active_cursor.lock().is_some();
        if self.supervisor.fsm().reset(has_bp).is_ok() {
            self.supervisor.clear_halt_latch();
            self.refresh_state_cache();
            true
        } else {
            false
        }
    }

    fn safe_halt(&self, reason: &str) {
        let _ = self.execute_halt_report(reason, false);
    }

    fn operator_action(&self, _what: &str) {}

    fn heartbeat_held(&self) -> bool {
        self.supervisor.heartbeat_held()
    }

    fn heartbeat_hold(&self, hold: bool) {
        self.supervisor.set_heartbeat_held(hold);
    }

    fn preflight(
        &self,
        action: PreflightAction,
        document: Option<&Document>,
        selected_only: bool,
        target: Option<(f64, f64)>,
    ) -> PreflightReport {
        let profile = self.profile();
        let st = self.state();
        let alarm_texts: Vec<String> = st.alarms.iter().map(|a| a.text.clone()).collect();
        let fault = self.supervisor.fsm().fault_reason();
        let travel = Some(TravelLimits::new(
            (0.0, profile.work_area_mm[0]),
            (0.0, profile.work_area_mm[1]),
            format!("profile:{}", profile.id),
        ));
        let rep = preflight_check(PreflightInput {
            action: Some(action),
            document,
            target,
            travel,
            homed: Some(st.homed),
            require_homed: profile.safety_deadlines.require_homed,
            armed: st.armed,
            emits: !action.is_laser_off(),
            alarms: &alarm_texts,
            fault: &fault,
            selected_only,
            head: Some((st.x, st.y)),
            ..PreflightInput::default()
        });
        *self.last_preflight.lock() = Some(rep.clone());
        rep
    }

    fn home(&self, axes: &str) {
        if self.job_active() {
            return;
        }
        let mut guard = self.session.lock();
        if let Some(active) = guard.as_mut() {
            self.homing.store(true, Ordering::Release);
            let mut link = self.supervisor.guarded_link_ref(&mut active.transport);
            let ok = active.session.home(&mut link, axes).is_ok();
            self.homing.store(false, Ordering::Release);
            self.events.publish(MachineEvent::HomingDone { ok });
        }
    }

    fn jog_start(&self, axis: &str, direction: i32, fast: bool) {
        let mut guard = self.session.lock();
        if let Some(active) = guard.as_mut() {
            let mut link = self.supervisor.guarded_link_ref(&mut active.transport);
            if active
                .session
                .jog_start(&mut link, axis, direction, fast)
                .is_ok()
            {
                self.jog_active.store(true, Ordering::Release);
            }
        }
    }

    fn jog_stop(&self, axis: Option<&str>) {
        let mut guard = self.session.lock();
        if let Some(active) = guard.as_mut() {
            let mut link = self.supervisor.guarded_link_ref(&mut active.transport);
            let _ = active.session.jog_stop(&mut link, axis);
        }
        self.jog_active.store(false, Ordering::Release);
    }

    fn jog_keepalive(&self) {}

    fn jog_step(&self, axis: &str, direction: i32, step_mm: f64, fast: bool) {
        let mut guard = self.session.lock();
        if let Some(active) = guard.as_mut() {
            let mut link = self.supervisor.guarded_link_ref(&mut active.transport);
            let _ = active
                .session
                .jog_step(&mut link, axis, direction, step_mm, fast);
        }
    }

    fn move_to(&self, x: f64, y: f64) {
        let mut guard = self.session.lock();
        if let Some(active) = guard.as_mut() {
            let mut link = self.supervisor.guarded_link_ref(&mut active.transport);
            let _ = active.session.move_to(&mut link, x, y, None);
        }
    }

    fn move_by(&self, dx: f64, dy: f64, _speed: Option<f64>, _acc: Option<f64>) {
        let (x, y) = self.head_position(false);
        self.move_to(x + dx, y + dy);
    }

    fn set_origin(&self) {
        let mut guard = self.session.lock();
        if let Some(active) = guard.as_mut() {
            let mut link = self.supervisor.guarded_link_ref(&mut active.transport);
            let _ = active.session.set_origin(&mut link);
        }
    }

    fn go_origin_point(&self) {
        self.move_to(0.0, 0.0);
    }

    fn set_output(&self, name: &str, on: bool) -> Result<(), String> {
        let mut guard = self.session.lock();
        let Some(active) = guard.as_mut() else {
            return Err("not connected".to_string());
        };
        let mut link = self.supervisor.guarded_link_ref(&mut active.transport);
        active
            .session
            .set_output(&mut link, name, on)
            .map_err(|e| e.to_string())
    }

    fn set_gas_type(&self, gas_type: i32) {
        *self.gas_type.lock() = gas_type;
        self.refresh_state_cache();
    }

    fn set_laser_power(&self, pct: f64) {
        *self.laser_power_pct.lock() = pct;
        let mut guard = self.session.lock();
        if let Some(active) = guard.as_mut() {
            let mut link = self.supervisor.guarded_link_ref(&mut active.transport);
            let _ = active.session.set_laser_power(&mut link, pct);
        }
        self.refresh_state_cache();
    }

    fn laser_press(&self) {
        let pct = *self.laser_power_pct.lock();
        self.laser_test(0.5, Some(pct));
    }

    fn laser_release(&self) {
        self.laser_off();
    }

    fn laser_off(&self) {
        let _ = self.set_output("laser", false);
        let mut guard = self.session.lock();
        if let Some(active) = guard.as_mut() {
            let mut link = self.supervisor.guarded_link_ref(&mut active.transport);
            let _ = active.session.set_laser_power(&mut link, 0.0);
        }
    }

    fn laser_test(&self, duration_s: f64, power_pct: Option<f64>) {
        let pct = power_pct.unwrap_or_else(|| *self.laser_power_pct.lock());
        let tel = match self.poll_once() {
            Ok(t) => t,
            Err(_) => return,
        };
        let aux_health = self.aux_health.lock().clone();
        let safety_state = self.supervisor.fsm().state();
        let live_caps = self.live_capabilities.load();
        let token = {
            let bus = self.aux_bus.lock();
            let bus_opt = if bus.is_empty() { None } else { Some(&*bus) };
            match HalStartGate::verify(HalStartGateRequest {
                action: PreflightAction::LaserTest,
                expected_generation: None,
                current_generation: self.generation.load(Ordering::Acquire),
                safety_state: &safety_state,
                connected: self.session.lock().is_some(),
                job_busy: self.job_active(),
                jog_active: self.jog_active.load(Ordering::Acquire),
                homing: self.homing.load(Ordering::Acquire),
                has_breakpoint: false,
                resume: false,
                job_like: false,
                emits: true,
                armed: self.supervisor.fsm().armed(),
                dry_run_only: self.supervisor.fsm().dry_run(),
                require_homed: false,
                follower_configured: false,
                job_start_mm: None,
                start_position_tol_mm: START_POSITION_TOL_MM,
                capabilities: &live_caps,
                telemetry: &tel,
                aux_bus: bus_opt,
                aux_health: &aux_health,
            }) {
                Ok(tok) => tok,
                Err(_) => return,
            }
        };
        let mut guard = self.session.lock();
        if let Some(active) = guard.as_mut() {
            let mut link = self.supervisor.guarded_link_ref(&mut active.transport);
            let _ = active.session.laser_test(&mut link, duration_s, pct, token);
        }
    }

    fn start(&self, document: &Document, selected_only: bool) {
        let ir = CanonicalJobIr {
            job_id: "start".to_string(),
            run_mode: JobRunMode::Cut,
            selected_only,
            document: Some(document.clone()),
            start_mm: {
                let (x, y) = self.head_position(false);
                [x, y, 0.0]
            },
            ..CanonicalJobIr::default()
        };
        let _ = self.run_ir(&ir, None);
    }

    fn dry_run(&self, document: &Document) {
        let ir = CanonicalJobIr {
            job_id: "dry_run".to_string(),
            run_mode: JobRunMode::DryRun,
            document: Some(document.clone()),
            start_mm: {
                let (x, y) = self.head_position(false);
                [x, y, 0.0]
            },
            ..CanonicalJobIr::default()
        };
        let _ = self.run_ir(&ir, None);
    }

    fn frame(&self, document: &Document) {
        let ir = CanonicalJobIr {
            job_id: "frame".to_string(),
            run_mode: JobRunMode::Frame,
            document: Some(document.clone()),
            start_mm: {
                let (x, y) = self.head_position(false);
                [x, y, 0.0]
            },
            ..CanonicalJobIr::default()
        };
        let _ = self.run_ir(&ir, None);
    }

    fn pause(&self) {
        let _ = self.execute_halt_report("pause", true);
        self.supervisor
            .fsm()
            .job_paused(self.active_cursor.lock().is_some());
        self.refresh_state_cache();
    }

    fn resume(&self, mode: &str, document: Option<&Document>) {
        let cursor = self.active_cursor.lock().take();
        let prev_mode = *self.active_run_mode.lock();
        let run_mode = if mode == "dry_run" || prev_mode == JobRunMode::DryRun {
            JobRunMode::DryRun
        } else if mode == "frame" || prev_mode == JobRunMode::Frame {
            JobRunMode::Frame
        } else {
            JobRunMode::Cut
        };
        let ir = CanonicalJobIr {
            job_id: mode.to_string(),
            run_mode,
            document: document.cloned(),
            resume_from: cursor.clone(),
            start_mm: {
                let (x, y) = self.head_position(false);
                [x, y, 0.0]
            },
            ..CanonicalJobIr::default()
        };
        if self.run_ir_internal(&ir, None, true).is_err()
            && let Some(c) = cursor
            && self.active_cursor.lock().is_none()
            && !self.job_active()
        {
            *self.active_cursor.lock() = Some(c);
        }
    }

    fn stop(&self, _wait: bool) {
        MachineApi::safe_halt(self, "stop");
    }

    fn step_backward(&self, _length_mm: f64) {}

    fn step_forward(&self, _length_mm: f64) {}

    fn job_active(&self) -> bool {
        self.lifecycle.phase().is_live() || self.supervisor.fsm().state().is_job_state()
    }

    fn job_phase(&self) -> JobPhase {
        self.lifecycle.phase()
    }

    fn head_position(&self, fresh: bool) -> (f64, f64) {
        if fresh {
            let _ = self.poll_once();
        }
        let st = self.state_cache.load();
        (st.x, st.y)
    }

    fn clear_alarms(&self) {
        let mut guard = self.session.lock();
        if let Some(active) = guard.as_mut() {
            let mut link = self.supervisor.guarded_link_ref(&mut active.transport);
            let _ = active.session.clear_alarms(&mut link);
        }
        drop(guard);
        let _ = self.poll_once();
    }
}
