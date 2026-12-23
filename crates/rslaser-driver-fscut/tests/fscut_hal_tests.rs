//! Comprehensive integration tests for `rslaser-driver-fscut` running beneath
//! `HalSupervisor`, `HalStartGate`, `MachineHost`, and `MachineRegistry`.

use rslaser_cam_nc::cam::CamParams;
use rslaser_cam_nc::nc::{Machine, ProcessConfig, compile_job};
use rslaser_driver_fscut::{
    FscutCardSim, FscutClassifier, FscutCompiler, FscutDriver, FscutWirePayload, fscut_capabilities,
};
use rslaser_hal::{
    BufferBoundModel, CanonicalJobIr, Cmd, CompiledArtifact, DriverCommandClassifier, EndpointUri,
    ExecutionParadigm, HeartbeatCapability, JobBackendCompiler, JobRunMode, MachineDriver,
    MachineProfile, ManualClock, StreamOutcome,
};
use rslaser_machine::{FaultRecord, MachineApi, SafetyState};
use rslaser_model::{Contour, Craft, Document, LayerParams, Line, Part, Point, Segment};
use rslaser_supervisor::{MachineHost, MachineRegistry};
use rslaser_toolpath::{CutMove, MotionItem, Rapid, ToolpathPlan};
use std::sync::Arc;

fn sim_profile(id: &str) -> MachineProfile {
    let mut p = MachineProfile::fscut_default(id, "Sim Fiber Laser", "127.0.0.1", 502);
    p.endpoint = EndpointUri::Sim {
        instance_id: id.to_string(),
    };
    p.driver_params
        .insert("pulses_per_mm".to_string(), toml::Value::Float(100.0));
    p.driver_params
        .insert("period_ms".to_string(), toml::Value::Float(1.0));
    p.safety_deadlines.link_timeout_ms = 500;
    p
}

fn rect_doc(x0: f64, y0: f64, x1: f64, y1: f64) -> Document {
    let mut lp = LayerParams::new(1);
    lp.power_pct = 80.0;
    lp.duty_pct = 100.0;
    lp.frequency_hz = 5000.0;
    lp.speed = 50.0;

    let contour = Contour::new(
        vec![
            Segment::Line(Line::new(Point::new(x0, y0), Point::new(x1, y0))),
            Segment::Line(Line::new(Point::new(x1, y0), Point::new(x1, y1))),
            Segment::Line(Line::new(Point::new(x1, y1), Point::new(x0, y1))),
            Segment::Line(Line::new(Point::new(x0, y1), Point::new(x0, y0))),
        ],
        true,
    );
    let mut doc = Document::default();
    doc.layers.insert(1, lp);
    doc.parts
        .push(Part::new("rect", vec![contour], Craft::default()));
    doc
}

#[test]
fn capabilities_match_fscut_mcc100_spec() {
    let caps = fscut_capabilities();
    assert_eq!(caps.driver_kind, "fscut");
    assert_eq!(caps.paradigm, ExecutionParadigm::HostPlannedStepFifo);
    assert_eq!(
        caps.buffer_bound,
        BufferBoundModel::BoundedFifoMs {
            default_ms: 1200,
            min_ms: 50,
            max_ms: 5000,
        }
    );
    assert!(caps.supports_height_follower);
    assert!(caps.supports_autofocus);
    assert!(caps.supports_edge_seek);
    assert!(caps.supports_resume);
    assert!(caps.supports_firmware_upgrade);
    assert_eq!(caps.axes.len(), 4);
    assert_eq!(caps.io_points.len(), 26);
    assert!(matches!(
        caps.heartbeat,
        HeartbeatCapability::HardwareWatchdogOutput {
            output_id: 8,
            period_ms: 200,
            timeout_ms: 500,
        }
    ));
}

#[test]
fn classifier_fails_closed_and_detects_heartbeat_packets() {
    use rslaser_protocol::enums::{Func, SysCmd};
    use rslaser_protocol::frames as F;

    let cls = FscutClassifier::new();
    let guarded: Vec<u32> = (1..=26).filter(|&p| p != 8).collect();

    // Malformed / truncated bytes MUST fail closed as EMISSION | MOTION.
    assert_eq!(
        cls.classify_raw(&[0x01, 0x02], &guarded),
        Cmd::fail_closed()
    );

    // Heartbeat write strictly toggling DO8 is IO (not EMISSION) and recognized as heartbeat.
    let hb_bit = 1u32 << 7;
    let (sub, m16) = F::sub_masks_of_ports(hb_bit)[0];
    let hb_req = F::Request {
        func: Func::Write as u8,
        addr: F::REG_MAILBOX,
        count: 4,
        values: F::mailbox_sys(sub, &[m16 as u32, m16 as u32]),
        tid: 1,
    };
    let hb_bytes = F::encode_request_tx(&hb_req).unwrap();
    assert_eq!(cls.classify_raw(&hb_bytes, &guarded), Cmd::IO);
    assert!(cls.is_heartbeat_packet(&hb_bytes, 8));
    assert!(!cls.is_heartbeat_packet(&hb_bytes, 5));

    // Laser output (DO5) is EMISSION and NOT heartbeat.
    let laser_bit = 1u32 << 4;
    let (lsub, lm16) = F::sub_masks_of_ports(laser_bit)[0];
    let l_req = F::Request {
        func: Func::Write as u8,
        addr: F::REG_MAILBOX,
        count: 4,
        values: F::mailbox_sys(lsub, &[lm16 as u32, lm16 as u32]),
        tid: 2,
    };
    let l_bytes = F::encode_request_tx(&l_req).unwrap();
    assert_eq!(cls.classify_raw(&l_bytes, &guarded), Cmd::EMISSION);
    assert!(!cls.is_heartbeat_packet(&l_bytes, 8));

    // Pure PWM off is HALT (never refused).
    let off_req = F::Request {
        func: Func::Write as u8,
        addr: F::REG_MAILBOX,
        count: 5,
        values: F::mailbox_sys(SysCmd::Pwm as u32, &[5000, 0, 0]),
        tid: 3,
    };
    let off_bytes = F::encode_request_tx(&off_req).unwrap();
    assert_eq!(cls.classify_raw(&off_bytes, &guarded), Cmd::HALT);
}

#[test]
fn compiler_preserves_bit_exact_parity_with_rslaser_cam_nc() {
    let profile = sim_profile("parity-1");
    let doc = rect_doc(0.0, 0.0, 20.0, 10.0);
    let compiler = FscutCompiler::new();

    // Direct reference compile
    let ref_compiled = compile_job(
        &doc,
        &CamParams::default(),
        &Machine::default(),
        &ProcessConfig::default(),
        false,
    )
    .unwrap();

    let ir = CanonicalJobIr {
        job_id: "parity".to_string(),
        run_mode: JobRunMode::Cut,
        document: Some(doc),
        ..CanonicalJobIr::default()
    };
    let artifact = compiler.compile(&ir, &profile).unwrap();
    let payload = artifact.downcast_ref::<FscutWirePayload>().unwrap();

    // Exact 0-ULP frame-for-frame wire equality
    assert_eq!(payload.frames, ref_compiled.wire);
    assert_eq!(payload.starts, ref_compiled.starts);
    assert_eq!(
        artifact.metadata().estimated_duration_s.to_bits(),
        ref_compiled.estimate_total_s.to_bits()
    );
    assert_eq!(
        artifact.metadata().total_cut_mm.to_bits(),
        ref_compiled.laser_on_length_mm.to_bits()
    );

    // Emission audit, extent, and preview samples
    let audit = compiler
        .audit_emission(&artifact, &profile.guarded_outputs)
        .unwrap();
    assert!(audit.emits);
    let (lo, hi) = compiler.compiled_extent_mm(&artifact).unwrap();
    assert!(hi[0] >= 19.9 && hi[1] >= 9.9, "extent={lo:?}..{hi:?}");
    let samples = compiler.timeline_samples(&artifact, 50);
    assert!(!samples.is_empty());
    assert!(samples.len() <= 50);

    // Wrong artifact type fails closed with ArtifactTypeMismatch
    let bogus = CompiledArtifact::new(artifact.metadata().clone(), 42u32);
    assert!(
        compiler
            .audit_emission(&bogus, &profile.guarded_outputs)
            .is_err()
    );
}

#[test]
fn disarmed_emission_refused_and_armed_cut_job_updates_sim_xy() {
    let clock = ManualClock::default_clock();
    let sim = FscutCardSim::new(100.0, 1.0);
    sim.set_all_homed(true);
    let driver: Arc<dyn MachineDriver> = Arc::new(FscutDriver::new());
    let profile = sim_profile("cut-sim");
    let host = MachineHost::new(driver, profile, clock, Some(Arc::clone(&sim) as Arc<_>));

    assert!(host.connect(None, None));
    assert_eq!(host.safety().state, SafetyState::Disarmed);

    // Disarmed guarded DO write MUST be refused by HalSupervisor!
    assert!(host.set_output("laser", true).is_err());

    // Build a simple toolpath job (rapid -> cut to (15, 10))
    let mut plan = ToolpathPlan::default();
    plan.items
        .push(MotionItem::LaserOn(rslaser_toolpath::LaserOn { layer: 1 }));
    plan.items.push(MotionItem::CutMove(CutMove::new(
        Point::new(0.0, 0.0),
        Point::new(15.0, 10.0),
        50.0,
        1,
        true,
    )));
    let mut layers = std::collections::BTreeMap::new();
    let mut lp = LayerParams::new(1);
    lp.power_pct = 80.0;
    lp.duty_pct = 100.0;
    lp.frequency_hz = 5000.0;
    layers.insert(1, lp);
    let ir = CanonicalJobIr {
        job_id: "cut-move".to_string(),
        run_mode: JobRunMode::Cut,
        plan,
        layers,
        start_mm: [0.0, 0.0, 0.0],
        ..CanonicalJobIr::default()
    };

    // Disarmed cut job MUST be refused!
    assert!(host.run_ir(&ir, None).is_err());
    assert!((sim.position_mm(0) - 0.0).abs() < 1e-6);

    // Arm and run cut job -> simulated card XY moves to (15.0, 10.0)!
    assert!(host.arm("test cut", "operator"));
    let out = host.run_ir(&ir, None).expect("armed cut job succeeds");
    assert_eq!(out, StreamOutcome::Completed);
    assert!(
        (sim.position_mm(0) - 15.0).abs() < 0.05 && (sim.position_mm(1) - 10.0).abs() < 0.05,
        "sim pos=({:.3}, {:.3})",
        sim.position_mm(0),
        sim.position_mm(1)
    );
    // Job end auto-disarms!
    assert_eq!(host.safety().state, SafetyState::Disarmed);
}

#[test]
fn seven_step_preemptive_safe_halt_executes_all_steps_in_order() {
    let clock = ManualClock::default_clock();
    let sim = FscutCardSim::new(100.0, 1.0);
    sim.set_all_homed(true);
    let driver: Arc<dyn MachineDriver> = Arc::new(FscutDriver::new());
    let profile = sim_profile("halt-sim");
    let host = MachineHost::new(driver, profile, clock, Some(Arc::clone(&sim) as Arc<_>));

    assert!(host.connect(None, None));
    assert!(host.arm("enable laser for halt test", "operator"));
    assert!(host.set_output("laser", true).is_ok());
    assert!(host.set_output("out_12", true).is_ok());
    assert_ne!(sim.outputs(), 0);
    sim.take_halt_ops();

    let rep = host
        .execute_halt_report("estop", false)
        .expect("halt report returned");
    assert!(rep.confirmed);
    assert_eq!(
        rep.steps,
        vec![
            "stop motion",
            "pwm off",
            "pwm off (bus)",
            "process outputs off",
            "process outputs off (ext)",
            "follower stop",
            "fifo stop",
            "fifo clear",
        ]
    );
    assert_eq!(sim.outputs(), 0);
    assert_eq!(sim.pwm().1, 0);
    assert_eq!(sim.fifo_len(), 0);
    assert_eq!(host.safety().state, SafetyState::Disarmed);
    assert!(host.supervisor().halt_count() >= 1);
    assert!(!host.supervisor().can_resend(0));
}

#[test]
fn manual_clock_link_loss_watchdog_latches_fault() {
    let clock = ManualClock::default_clock();
    let sim = FscutCardSim::new(100.0, 1.0);
    let driver: Arc<dyn MachineDriver> = Arc::new(FscutDriver::new());
    let mut profile = sim_profile("watchdog-sim");
    profile.safety_deadlines.link_timeout_ms = 200;
    let host = MachineHost::new(
        driver,
        profile,
        Arc::clone(&clock) as Arc<_>,
        Some(Arc::clone(&sim) as Arc<_>),
    );

    assert!(host.connect(None, None));
    assert!(host.tick_watchdog().is_none());

    // Advance virtual clock beyond idle_link_deadline_ms (4 * 200 = 800 ms) with no RX.
    clock.advance(0.9);
    let reason = host.tick_watchdog();
    assert!(reason.is_some(), "expected link-loss watchdog trip");
    assert!(host.safety().state.is_faulted());
    assert!(host.safety().fault.contains("link lost"));
}

#[test]
fn follower_unknown_and_alarm_both_refuse_start() {
    let clock = ManualClock::default_clock();
    let sim = FscutCardSim::new(100.0, 1.0);
    sim.set_all_homed(true);
    let driver: Arc<dyn MachineDriver> = Arc::new(FscutDriver::new());
    let mut profile = sim_profile("follower-sim");
    profile
        .driver_params
        .insert("follower_enabled".to_string(), toml::Value::Boolean(true));
    let host = MachineHost::new(driver, profile, clock, Some(Arc::clone(&sim) as Arc<_>));

    assert!(host.connect(None, None));
    assert!(host.arm("test follower", "operator"));

    let mut plan = ToolpathPlan::default();
    plan.items.push(MotionItem::Rapid(Rapid::new(
        Point::new(0.0, 0.0),
        Point::new(5.0, 0.0),
        false,
    )));
    let ir = CanonicalJobIr {
        job_id: "follower-test".to_string(),
        run_mode: JobRunMode::DryRun,
        plan,
        start_mm: [0.0, 0.0, 0.0],
        ..CanonicalJobIr::default()
    };

    // Case 1: follower enabled/configured, but telemetry missing (`None`) -> REFUSED!
    let err_missing = host.run_ir(&ir, None).unwrap_err();
    assert!(
        err_missing.contains("follower"),
        "expected follower refusal, got: {err_missing}"
    );

    // Case 2: follower present, but alarm word != 0 -> REFUSED!
    sim.set_follower_present(true);
    sim.set_follower_alarm(0x0042);
    let err_alarm = host.run_ir(&ir, None).unwrap_err();
    assert!(
        err_alarm.contains("0x00000042"),
        "expected follower alarm refusal, got: {err_alarm}"
    );

    // Case 3: clear alarm AND operator resets halt latch -> SUCCEEDS!
    sim.set_follower_alarm(0);
    assert!(host.reset_fault());
    let ok = host.run_ir(&ir, None).expect("clear follower allows start");
    assert_eq!(ok, StreamOutcome::Completed);
}

#[test]
fn registry_refuses_armed_switch_and_persists_latched_faults() {
    let clock = ManualClock::default_clock();
    let mut reg = MachineRegistry::new(clock);
    reg.register_driver(Arc::new(FscutDriver::new()));
    reg.add_profile(sim_profile("laser-a"));
    reg.add_profile(sim_profile("laser-b"));

    let host_a = reg.switch_active("laser-a").unwrap();
    assert!(host_a.connect(None, None));
    assert!(host_a.arm("arm a", "operator"));

    // Armed machine MUST refuse switching!
    let err = match reg.switch_active("laser-b") {
        Ok(_) => panic!("expected switch refusal while armed"),
        Err(e) => e,
    };
    assert!(err.contains("armed") || err.contains("running"));

    // Disarm, latch fault on A, switch to B, switch back to A -> fault MUST persist!
    host_a.disarm("test done");
    host_a.restore_latched_fault(FaultRecord::new("servo overcurrent"));
    assert!(host_a.safety().state.is_faulted());

    let host_b = reg.switch_active("laser-b").unwrap();
    assert!(!host_b.safety().state.is_faulted());
    let fleet = reg.fleet_status_snapshots();
    assert_eq!(fleet.len(), 2);
    assert_eq!(fleet[0]["faulted"], true);
    assert_eq!(fleet[1]["active"], true);

    let host_a2 = reg.switch_active("laser-a").unwrap();
    // Before reconnecting, latched_fault persists inside Offline { latched_fault: Some(_) }.
    assert!(host_a2.latched_fault().is_some());
    assert!(host_a2.safety().fault.contains("servo overcurrent"));
    // Upon reconnecting, SafetyFsm transitions directly to Fault (NEVER silently Disarmed!).
    assert!(host_a2.connect(None, None));
    assert!(host_a2.safety().state.is_faulted());
    assert!(host_a2.safety().fault.contains("servo overcurrent"));
}
