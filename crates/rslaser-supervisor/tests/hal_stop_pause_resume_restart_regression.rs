//! Red-phase regression test verifying `MachineHost::stop()` clears halt latch /
//! preemption and stale breakpoint cursors so an immediate follow-up `dry_run` starts
//! and completes without being cancelled or refused as paused.

use rslaser_hal::{
    AlarmEntry, ArtifactMetadata, AxisTelemetry, BufferBoundModel, CanonicalJobIr, Cmd,
    CompiledArtifact, DriverCommandClassifier, DriverSession, DriverTelemetry, DuplexKind,
    EmissionAudit, EndpointUri, ExecutionParadigm, GuardedLink, HalError, HaltReport,
    HeartbeatCapability, JobBackendCompiler, JobCursor, JobRunMode, KinematicModel,
    MachineCapabilities, MachineDriver, MachineMode, MachineProfile, PreviewPoint, SafetyDeadlines,
    SealedTransport, SimBackend, SimDatagramTransport, StartGateToken, StreamOptions,
    StreamOutcome, StreamUpdate,
};
use rslaser_machine::{MachineApi, SafetyState};
use rslaser_supervisor::{Clock, MachineHost, ManualClock};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

struct StubClassifier;

impl DriverCommandClassifier for StubClassifier {
    fn driver_kind(&self) -> &str {
        "stub"
    }

    fn classify_raw(&self, raw_cmd: &[u8], _guarded_outputs: &[u32]) -> Cmd {
        if raw_cmd == b"HALT" {
            Cmd::HALT
        } else if raw_cmd == b"MOTION" {
            Cmd::MOTION
        } else {
            Cmd::fail_closed()
        }
    }
}

struct StubCompiler;

impl JobBackendCompiler for StubCompiler {
    fn driver_kind(&self) -> &str {
        "stub"
    }

    fn compile(
        &self,
        ir: &CanonicalJobIr,
        _profile: &MachineProfile,
    ) -> Result<CompiledArtifact, HalError> {
        let mut meta = ArtifactMetadata::minimal("stub", ir.run_mode);
        meta.estimated_duration_s = 1.0;
        meta.item_count = 2;
        Ok(CompiledArtifact::new(meta, ir.job_id.clone()))
    }

    fn audit_emission(
        &self,
        artifact: &CompiledArtifact,
        _guarded_outputs: &[u32],
    ) -> Result<EmissionAudit, HalError> {
        if artifact.metadata().run_mode.emits_by_intent() {
            Ok(EmissionAudit::emitting("stub cut"))
        } else {
            Ok(EmissionAudit::non_emitting())
        }
    }

    fn compiled_extent_mm(
        &self,
        _artifact: &CompiledArtifact,
    ) -> Result<([f64; 3], [f64; 3]), HalError> {
        Ok(([0.0, 0.0, 0.0], [50.0, 50.0, 0.0]))
    }

    fn timeline_samples(
        &self,
        _artifact: &CompiledArtifact,
        _max_samples: usize,
    ) -> Vec<PreviewPoint> {
        Vec::new()
    }
}

struct StubHooks {
    block_first_stream: AtomicBool,
    mid_stream_tx: mpsc::Sender<()>,
}

struct StubSession {
    caps: MachineCapabilities,
    hooks: Arc<StubHooks>,
}

impl StubSession {
    fn idle_telemetry(&self) -> DriverTelemetry {
        DriverTelemetry {
            timestamp_s: 0.0,
            connected: true,
            link_ok: true,
            mode: MachineMode::Idle,
            homed: true,
            emitting: false,
            speed_mm_s: 0.0,
            power_pct: 0.0,
            axes: vec![
                AxisTelemetry {
                    name: "X".into(),
                    pos_mm: 0.0,
                    vel_mm_s: 0.0,
                    homed: true,
                    ..AxisTelemetry::default()
                },
                AxisTelemetry {
                    name: "Y".into(),
                    pos_mm: 0.0,
                    vel_mm_s: 0.0,
                    homed: true,
                    ..AxisTelemetry::default()
                },
            ],
            outputs: BTreeMap::new(),
            inputs: BTreeMap::new(),
            follower: None,
            buffer: Default::default(),
            alarms: Vec::<AlarmEntry>::new(),
            cursor: None,
            progress: 0.0,
            driver_status: BTreeMap::new(),
        }
    }
}

impl DriverSession for StubSession {
    fn driver_kind(&self) -> &str {
        "stub"
    }

    fn capabilities(&self) -> MachineCapabilities {
        self.caps.clone()
    }

    fn poll_telemetry(&mut self, _link: &mut dyn GuardedLink) -> Result<DriverTelemetry, HalError> {
        Ok(self.idle_telemetry())
    }

    fn execute_halt(
        &mut self,
        link: &mut dyn GuardedLink,
        reason: &str,
        pause_only: bool,
    ) -> Result<HaltReport, HalError> {
        let _ = link.check_and_audit(b"HALT")?;
        Ok(HaltReport {
            reason: reason.to_string(),
            pause_only,
            steps: vec!["halt_ok".to_string()],
            duration_ms: 0.1,
            confirmed: true,
            attempts: 1,
        })
    }

    fn home(&mut self, _link: &mut dyn GuardedLink, _axes: &str) -> Result<(), HalError> {
        Ok(())
    }

    fn jog_start(
        &mut self,
        _link: &mut dyn GuardedLink,
        _axis: &str,
        _dir: i32,
        _fast: bool,
    ) -> Result<(), HalError> {
        Ok(())
    }

    fn jog_stop(
        &mut self,
        _link: &mut dyn GuardedLink,
        _axis: Option<&str>,
    ) -> Result<(), HalError> {
        Ok(())
    }

    fn jog_step(
        &mut self,
        _link: &mut dyn GuardedLink,
        _axis: &str,
        _dir: i32,
        _step_mm: f64,
        _fast: bool,
    ) -> Result<(), HalError> {
        Ok(())
    }

    fn move_to(
        &mut self,
        _link: &mut dyn GuardedLink,
        _x: f64,
        _y: f64,
        _z: Option<f64>,
    ) -> Result<(), HalError> {
        Ok(())
    }

    fn set_origin(&mut self, _link: &mut dyn GuardedLink) -> Result<(), HalError> {
        Ok(())
    }

    fn set_output(
        &mut self,
        _link: &mut dyn GuardedLink,
        _logical_name: &str,
        _on: bool,
    ) -> Result<(), HalError> {
        Ok(())
    }

    fn set_laser_power(&mut self, _link: &mut dyn GuardedLink, _pct: f64) -> Result<(), HalError> {
        Ok(())
    }

    fn laser_test(
        &mut self,
        _link: &mut dyn GuardedLink,
        _duration_s: f64,
        _power_pct: f64,
        _token: StartGateToken,
    ) -> Result<(), HalError> {
        Ok(())
    }

    fn stream_job(
        &mut self,
        link: &mut dyn GuardedLink,
        _artifact: &CompiledArtifact,
        _options: StreamOptions,
        _token: StartGateToken,
        on_update: &mut dyn FnMut(StreamUpdate),
    ) -> Result<StreamOutcome, HalError> {
        let preempt = link.preempt_signal();
        let start_epoch = preempt.epoch();
        if preempt.is_preempted(start_epoch) {
            return Ok(StreamOutcome::Cancelled { cursor: None });
        }
        let _ = link.check_and_audit(b"MOTION")?;

        let mid_cursor = JobCursor {
            block_index: 1,
            contour_index: 0,
            part_index: 0,
            arc_length_mm: 25.0,
            driver_native_index: Some(1),
        };
        on_update(StreamUpdate {
            progress: 0.5,
            cursor: Some(mid_cursor.clone()),
            elapsed_s: 0.5,
            buffer: Default::default(),
            emitting: false,
            message: None,
        });

        if self.hooks.block_first_stream.swap(false, Ordering::AcqRel) {
            let _ = self.hooks.mid_stream_tx.send(());
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                if preempt.is_preempted(start_epoch) {
                    return Ok(StreamOutcome::Cancelled {
                        cursor: Some(mid_cursor),
                    });
                }
                std::thread::yield_now();
            }
            return Ok(StreamOutcome::Completed);
        }

        if preempt.is_preempted(start_epoch) {
            return Ok(StreamOutcome::Cancelled {
                cursor: Some(mid_cursor),
            });
        }
        on_update(StreamUpdate {
            progress: 1.0,
            cursor: Some(JobCursor {
                block_index: 2,
                contour_index: 0,
                part_index: 0,
                arc_length_mm: 50.0,
                driver_native_index: Some(2),
            }),
            elapsed_s: 1.0,
            buffer: Default::default(),
            emitting: false,
            message: None,
        });
        Ok(StreamOutcome::Completed)
    }

    fn clear_alarms(&mut self, _link: &mut dyn GuardedLink) -> Result<(), HalError> {
        Ok(())
    }
}

struct StubDriver {
    caps: MachineCapabilities,
    clock: Arc<dyn Clock>,
    hooks: Arc<StubHooks>,
}

impl MachineDriver for StubDriver {
    fn kind(&self) -> &'static str {
        "stub"
    }

    fn display_name(&self) -> &'static str {
        "Stub HAL"
    }

    fn static_capabilities(&self) -> MachineCapabilities {
        self.caps.clone()
    }

    fn compiler(&self) -> Arc<dyn JobBackendCompiler> {
        Arc::new(StubCompiler)
    }

    fn classifier(&self) -> Arc<dyn DriverCommandClassifier> {
        Arc::new(StubClassifier)
    }

    fn open(
        &self,
        profile: &MachineProfile,
        _clock: Arc<dyn Clock>,
        _sim: Option<Arc<dyn SimBackend>>,
    ) -> Result<(Box<dyn DriverSession>, SealedTransport), HalError> {
        let (host_tx, _peer_rx) = SimDatagramTransport::new_pair(Arc::clone(&self.clock));
        let transport = SealedTransport::from_datagram(
            profile.endpoint.clone(),
            DuplexKind::FullDuplexDualChannel,
            Box::new(host_tx),
        );
        let session = StubSession {
            caps: self.caps.clone(),
            hooks: Arc::clone(&self.hooks),
        };
        Ok((Box::new(session), transport))
    }

    fn create_simulator(&self, _profile: &MachineProfile) -> Option<Arc<dyn SimBackend>> {
        None
    }
}

fn stub_capabilities() -> MachineCapabilities {
    MachineCapabilities {
        driver_kind: "stub".to_string(),
        display_name: "Stub HAL".to_string(),
        paradigm: ExecutionParadigm::HostPlannedStepFifo,
        buffer_bound: BufferBoundModel::BoundedFifoMs {
            default_ms: 500,
            min_ms: 100,
            max_ms: 2000,
        },
        duplex: DuplexKind::FullDuplexDualChannel,
        kinematics: KinematicModel::CartesianXy,
        axes: Vec::new(),
        io_points: Vec::new(),
        heartbeat: HeartbeatCapability::None,
        supports_homing: true,
        supports_height_follower: false,
        supports_autofocus: false,
        supports_edge_seek: false,
        supports_framing: true,
        supports_dry_run: true,
        supports_resume: true,
        supports_pause: true,
        supports_jog: true,
        supports_laser_test: false,
        supports_realtime_feed_override: false,
        supports_realtime_power_override: false,
        supports_firmware_upgrade: false,
        requires_external_interlock_for_spool: false,
        work_envelope_mm: ([0.0, 0.0, 0.0], [1000.0, 1000.0, 0.0]),
        default_max_buffer_ms: Some(500),
    }
}

fn stub_profile() -> MachineProfile {
    MachineProfile {
        id: "stub-hal".to_string(),
        name: "Stub HAL".to_string(),
        driver_kind: "stub".to_string(),
        work_area_mm: [1000.0, 1000.0, 0.0],
        guarded_outputs: vec![1],
        endpoint: EndpointUri::Sim {
            instance_id: "stub-hal-0".to_string(),
        },
        kinematics: KinematicModel::CartesianXy,
        safety_deadlines: SafetyDeadlines {
            require_homed: false,
            ..SafetyDeadlines::default()
        },
        io_map: BTreeMap::new(),
        driver_params: Default::default(),
        interlock_bindings: Vec::new(),
        aux_devices: Vec::new(),
    }
}

#[test]
fn machine_host_stop_during_dry_run_clears_halt_latch_and_allows_immediate_restart() {
    let clock: Arc<dyn Clock> = ManualClock::default_clock();
    let (mid_tx, mid_rx) = mpsc::channel();
    let hooks = Arc::new(StubHooks {
        block_first_stream: AtomicBool::new(true),
        mid_stream_tx: mid_tx,
    });
    let driver: Arc<dyn MachineDriver> = Arc::new(StubDriver {
        caps: stub_capabilities(),
        clock: Arc::clone(&clock),
        hooks,
    });
    let host = Arc::new(MachineHost::new(driver, stub_profile(), clock, None));
    assert!(host.connect(None, None));
    assert_eq!(host.safety().state, SafetyState::Disarmed);

    let dry_ir = CanonicalJobIr {
        job_id: "dry-run-restart".to_string(),
        run_mode: JobRunMode::DryRun,
        start_mm: [0.0, 0.0, 0.0],
        ..CanonicalJobIr::default()
    };

    // Run dry-run #1 on a worker thread and stop it deterministically once mid-job cursor is recorded.
    let host_worker = Arc::clone(&host);
    let ir_worker = dry_ir.clone();
    let worker = std::thread::spawn(move || host_worker.run_ir(&ir_worker, None));

    mid_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("dry-run #1 must reach mid-stream update");
    host.stop(true);

    let out1 = worker
        .join()
        .expect("worker thread panicked")
        .expect("dry-run #1 returned error");
    assert!(
        matches!(out1, StreamOutcome::Cancelled { .. }),
        "expected Cancelled outcome from stop(true), got {out1:?}"
    );
    assert_eq!(host.safety().state, SafetyState::Disarmed);
    assert!(!host.job_active());

    // Immediately run dry-run #2: must NOT be blocked by a leftover breakpoint cursor or
    // cancelled by a stale halt_latched / PreemptSignal.
    let out2 = host.run_ir(&dry_ir, None).expect(
        "second dry_run after stop(true) must not be refused as paused at a breakpoint or error",
    );
    assert_eq!(
        out2,
        StreamOutcome::Completed,
        "second dry_run after stop(true) must complete instead of cancelling on stale halt_latched"
    );
    assert!(
        !host.supervisor().is_halt_latched(),
        "approved restart must clear HalSupervisor halt_latched"
    );
    assert_eq!(host.safety().state, SafetyState::Disarmed);
    assert!(!host.job_active());

    // Calling pause() and then stop(true) must also settle cleanly to Disarmed and allow restart.
    host.pause();
    host.stop(true);
    assert_eq!(host.safety().state, SafetyState::Disarmed);
    assert!(!host.job_active());
    let out3 = host
        .run_ir(&dry_ir, None)
        .expect("dry_run after pause()+stop(true) must start cleanly");
    assert_eq!(out3, StreamOutcome::Completed);
}
