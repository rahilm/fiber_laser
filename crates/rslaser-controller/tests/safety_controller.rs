//! Comprehensive safety, simulator, seam (`ManualClock` + `MemoryLink`), start-gate,
//! streamer, pipe-EOF child self-halt, interlock, command-executor, edge-seek, coords,
//! firmware upgrade, and plugin-view test suite for `rslaser-controller`.

use parking_lot::Mutex;
use rslaser_controller::{
    CardSimulator, CardSimulatorConfig, CommandExecutor, CoordSystems, DupFifoModel,
    EdgeSeekParams, InterlockConfig, InterlockMonitor, JobStreamer, ManualClock, MemoryLink,
    PluginControllerView, ProcessStreamer, SafetyConfigUpdate, SimSheet, StartGate,
    StartGateRequest, StreamChildPolicy, TransportConfig, UiController, UiControllerOptions,
    WireJob, card_key, check_file, circle_centre, corner_point, dock_anchor, edge_angle,
    format_points, line_intersection, needs_upgrade, parse_points, plan_points, project_on_line,
    run_stream_worker_stdio, upload_mc, wire_timing,
};
use rslaser_machine::{JobPhase, MachineApi, PreflightAction, SafetyFsm, SafetyState};
use rslaser_model::{Contour, Craft, Document, LayerParams, Line, Part, Point, Segment};
use rslaser_protocol::frames as F;
use rslaser_supervisor::{Clock, HaltParams, SafetySupervisor, SupervisorConfig};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

fn rect_doc(x0: f64, y0: f64, w: f64, h: f64, define: bool) -> Document {
    let segs = vec![
        Segment::Line(Line::new(Point::new(x0, y0), Point::new(x0 + w, y0))),
        Segment::Line(Line::new(
            Point::new(x0 + w, y0),
            Point::new(x0 + w, y0 + h),
        )),
        Segment::Line(Line::new(
            Point::new(x0 + w, y0 + h),
            Point::new(x0, y0 + h),
        )),
        Segment::Line(Line::new(Point::new(x0, y0 + h), Point::new(x0, y0))),
    ];
    let mut craft = Craft::default();
    craft.layer = 1;
    let mut doc = Document::new(
        vec![Part::new("r", vec![Contour::new(segs, true)], craft)],
        Default::default(),
    );
    if define {
        let mut lp = LayerParams::new(1);
        lp.speed = 50.0;
        lp.power_pct = 50.0;
        lp.frequency_hz = 5000.0;
        doc.layers.insert(1, lp);
    }
    doc
}

fn wait_until(cond: impl Fn() -> bool, timeout: Duration) -> Option<Duration> {
    let t0 = Instant::now();
    while t0.elapsed() < timeout {
        if cond() {
            return Some(t0.elapsed());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    None
}

fn make_mem_sup(
    sim: Arc<CardSimulator>,
    clock: Arc<ManualClock>,
) -> (
    SafetySupervisor,
    Arc<SafetyFsm>,
    rslaser_supervisor::CardHandle,
) {
    clock.attach_stepper(sim.clone());
    let fsm = Arc::new(SafetyFsm::new(None));
    let sup = SafetySupervisor::new(
        Arc::clone(&fsm),
        SupervisorConfig {
            link_deadline_ms: 150.0,
            idle_link_deadline_ms: 1500.0,
            ..SupervisorConfig::default()
        },
        Some(clock.clone() as Arc<dyn Clock>),
        Some(clock.clone()),
    );
    let sim_c = sim.clone();
    let clk_c: Arc<dyn Clock> = clock.clone();
    sup.set_link_factory(Some(Arc::new(move || {
        Box::new(MemoryLink::new(sim_c.clone(), clk_c.clone()))
    })));
    let card = sup.open(TransportConfig::new("127.0.0.1", 0), 1000.0);
    fsm.connected();
    (sup, fsm, card)
}

#[test]
fn simulator_io_split_pessimistic_lag_beam_latch_and_starvation() {
    let sim = CardSimulator::new(CardSimulatorConfig {
        pessimistic: true,
        halt_lag_ms: 30.0,
        starvation_alarm: true,
        ..CardSimulatorConfig::default()
    });
    let clock = ManualClock::default_clock();
    let (sup, fsm, card) = make_mem_sup(sim.clone(), clock.clone());
    fsm.arm().unwrap();

    // Base sub-2 reaches only outputs 1..10; ext sub-13 reaches outputs 11..26
    card.command(&F::mailbox_sys(
        rslaser_protocol::SysCmd::Outputs as u32,
        &[0xFFFF, 0xFFFF],
    ))
    .unwrap();
    assert_eq!(sim.state_snapshot().outputs, 0x3FF);
    card.command(&F::mailbox_sys(
        rslaser_protocol::SysCmd::OutputsExt as u32,
        &[1 << 1, 1 << 1],
    ))
    .unwrap();
    assert_eq!((sim.state_snapshot().outputs >> 11) & 1, 1);
    card.command(&F::mailbox_sys(
        rslaser_protocol::SysCmd::Outputs as u32,
        &[1 << 11, 0],
    ))
    .unwrap();
    assert_eq!((sim.state_snapshot().outputs >> 11) & 1, 1);
    card.command(&F::mailbox_sys(
        rslaser_protocol::SysCmd::OutputsExt as u32,
        &[1 << 1, 0],
    ))
    .unwrap();
    assert_eq!((sim.state_snapshot().outputs >> 11) & 1, 0);

    // Pessimistic starvation without op 3001 end marker raises RO[7] bit 5 (9005)
    let mut steps = Vec::new();
    for _ in 0..50 {
        steps.push(F::encode_step(20, 0, 5000, 100, 5000).unwrap());
    }
    let job_no_mark = WireJob::new(steps.clone(), 1.0);
    let il = InterlockMonitor::default();
    let (tok, _) = StartGate::verify(StartGateRequest {
        action: PreflightAction::Start,
        expected_generation: None,
        current_generation: 0,
        connected: true,
        faulted: false,
        fault_reason: "",
        job_busy: false,
        jog_active: false,
        homing: false,
        has_breakpoint: false,
        resume: false,
        job_like: true,
        emits: true,
        armed: true,
        laser_enabled: true,
        job_start_mm: Some((0.0, 0.0)),
        start_position_tol_mm: 0.05,
        follower_present: false,
        zf_words: None,
        card: &card,
        interlocks: &il,
    })
    .unwrap();
    let mut streamer = JobStreamer::new(card.clone(), Some(clock.clone()));
    let cancel = AtomicBool::new(false);
    let hold = AtomicBool::new(false);
    let _ = streamer.start(tok, &job_no_mark, None, &cancel, &hold, 0.01, Some(10.0));
    assert_ne!(sim.state_snapshot().alarm_w2 & (1 << 5), 0);

    // Reset alarm and stream WITH op 3001 end marker -> alarm_w2 == 0!
    sim.reset_alarms();
    sup.clear_latch("test");
    let mut job_with_mark = WireJob::new(steps, 1.0);
    job_with_mark.ensure_end_marker();
    let (tok2, _) = StartGate::verify(StartGateRequest {
        action: PreflightAction::Start,
        expected_generation: None,
        current_generation: 0,
        connected: true,
        faulted: false,
        fault_reason: "",
        job_busy: false,
        jog_active: false,
        homing: false,
        has_breakpoint: false,
        resume: false,
        job_like: true,
        emits: true,
        armed: true,
        laser_enabled: true,
        job_start_mm: None,
        start_position_tol_mm: 0.05,
        follower_present: false,
        zf_words: None,
        card: &card,
        interlocks: &il,
    })
    .unwrap();
    let mut streamer2 = JobStreamer::new(card.clone(), Some(clock.clone()));
    streamer2
        .start(tok2, &job_with_mark, None, &cancel, &hold, 0.01, Some(10.0))
        .unwrap();
    assert_eq!(sim.state_snapshot().alarm_w2, 0);
    assert_eq!(
        sim.state_snapshot().last_op,
        rslaser_protocol::Op::Mark as u16
    );

    // Pessimistic jog decel coasting after stop_motion(200)
    card.jog(0, 200_000, 20_000, 500_000, false).unwrap();
    clock.advance(0.1);
    card.stop_motion(200, 0x1F, 200_000).unwrap();
    clock.advance(0.01);
    assert!(sim.state_snapshot().axes[0].busy());
    clock.advance(2.0);
    assert!(!sim.state_snapshot().axes[0].busy());
}

#[test]
fn duplicate_fifo_models_and_lost_reply_behavior() {
    for model in [
        DupFifoModel::AcceptTwice,
        DupFifoModel::Dedupe,
        DupFifoModel::Reject,
    ] {
        let sim = CardSimulator::new(CardSimulatorConfig {
            duplicate_fifo: model,
            ..CardSimulatorConfig::default()
        });
        let clock = ManualClock::default_clock();
        let (_sup, fsm, card) = make_mem_sup(sim.clone(), clock.clone());
        fsm.arm().unwrap();
        card.fifo_job_reset().unwrap();
        card.fifo_clear().unwrap();
        let items: Vec<Vec<u32>> = (0..5)
            .map(|_| F::encode_step(10, 0, 5000, 0, 0).unwrap())
            .collect();
        let fr = F::build_fifo_frames(&items, 1, F::MAX_FRAME - 14)[0].clone();
        sim.mutate_faults(|f| f.fifo_reply_loss = 1);
        let r0 = sim.requests();
        let res = card.fifo_write_frame(&fr);
        match model {
            DupFifoModel::Reject => assert_eq!(res.unwrap_err().code, F::ERR_EXCEPTION_BASE + 3),
            _ => assert!(res.is_ok()),
        }
        let st = sim.state_snapshot();
        assert_eq!(sim.requests() - r0, 2);
        assert_eq!(st.fifo_duplicates, 1);
        let expected_len = if model == DupFifoModel::AcceptTwice {
            10
        } else {
            5
        };
        assert_eq!(st.fifo.len(), expected_len);
    }
}

#[test]
fn sim_sheet_capacitive_edge_seek_and_geometry_helpers() {
    let sheet = SimSheet::rect(10.0, 10.0, 100.0, 80.0, 0.0);
    assert!(sheet.contains(50.0, 50.0));
    assert!(!sheet.contains(5.0, 50.0));

    let disc = SimSheet::disc(50.0, 50.0, 20.0, 180);
    assert!(disc.contains(50.0, 69.0));
    assert!(!disc.contains(50.0, 72.0));

    let p = EdgeSeekParams::default();
    assert_eq!(plan_points((20.0, 20.0), 4, &p).unwrap().len(), 4);
    assert_eq!(plan_points((20.0, 20.0), 7, &p).unwrap().len(), 7);
    let ix = line_intersection((0.0, 0.0), (10.0, 0.0), (3.0, -5.0), (3.0, 5.0)).unwrap();
    assert!((ix.0 - 3.0).abs() < 1e-6 && ix.1.abs() < 1e-6);
    let proj = project_on_line((0.0, 0.0), (10.0, 0.0), (4.0, 7.0)).unwrap();
    assert!((proj.0 - 4.0).abs() < 1e-6 && proj.1.abs() < 1e-6);
    assert!(edge_angle(&[(0.0, 0.0), (10.0, 0.0)], 0).abs() < 1e-9);
    let c = corner_point(&[(0.0, 0.0), (10.0, 0.0), (0.0, 5.0)], 3).unwrap();
    assert!(c.0.abs() < 1e-6 && c.1.abs() < 1e-6);
    let cc = circle_centre((0.0, 1.0), (1.0, 0.0), (-1.0, 0.0)).unwrap();
    assert!(cc.0.abs() < 1e-6 && cc.1.abs() < 1e-6);

    // Coords
    let pts = parse_points("1,2,3,4,5,6,7,8,9,10,11,12", 6);
    assert_eq!(pts[0], (1.0, 2.0));
    assert_eq!(pts[5], (11.0, 12.0));
    assert!(format_points(&pts).contains("12"));
    assert_eq!(dock_anchor((0.0, 0.0, 100.0, 50.0), 7), Some((0.0, 0.0)));
    assert_eq!(dock_anchor((0.0, 0.0, 100.0, 50.0), 3), Some((100.0, 50.0)));
    let mut cs = CoordSystems::default();
    cs.select(2).unwrap();
    cs.set_tool_origin((20.0, 30.0)).unwrap();
    assert_eq!(cs.job_origin((0.0, 0.0)), (20.0, 30.0));
}

#[test]
fn interlocks_follower_unknown_words_keep_alarm_holding() {
    let clock = ManualClock::default_clock();
    let sim = CardSimulator::new(CardSimulatorConfig {
        onboard_zf: true,
        homed: true,
        ..CardSimulatorConfig::default()
    });
    let (_sup, _fsm, card) = make_mem_sup(sim.clone(), clock);
    let mon = InterlockMonitor::new(InterlockConfig {
        follower: true,
        gas_low_input: 5,
        laser_alarm_input: 7,
        door_input: 6,
        period_s: 0.0,
        ..InterlockConfig::default()
    });

    let st = card.read_status().unwrap();
    let mut zf_alarm = vec![0u32; 18];
    zf_alarm[1] = 0x4;
    let trips = mon.evaluate(&st, Some(&zf_alarm), true, true, true, true, true);
    assert_eq!(trips.len(), 1);
    assert_eq!(trips[0].source, "follower");

    // Evaluating with None follower words MUST keep follower alarm holding!
    let _ = mon.evaluate(&st, None, true, true, true, true, true);
    assert!(mon.blocking_arm().is_some());

    // Clear once read back as 0
    let zf_ok = vec![0u32; 18];
    let _ = mon.evaluate(&st, Some(&zf_ok), true, true, true, true, true);
    assert!(mon.blocking_arm().is_none());

    // Gas / door only gate cutting jobs; laser alarm gates armed or job_active
    assert!(!InterlockMonitor::gated("door", true, false, true));
    assert!(InterlockMonitor::gated("door", true, true, true));
    assert!(InterlockMonitor::gated("laser", false, false, true));
}

#[test]
fn start_gate_refuses_stale_generation_offset_head_and_alarm() {
    let clock = ManualClock::default_clock();
    let sim = CardSimulator::new(CardSimulatorConfig {
        homed: true,
        ..CardSimulatorConfig::default()
    });
    let (_sup, _fsm, card) = make_mem_sup(sim.clone(), clock);
    let il = InterlockMonitor::default();

    // Stale generation
    let r = StartGate::verify(StartGateRequest {
        action: PreflightAction::Start,
        expected_generation: Some(1),
        current_generation: 2,
        connected: true,
        faulted: false,
        fault_reason: "",
        job_busy: false,
        jog_active: false,
        homing: false,
        has_breakpoint: false,
        resume: false,
        job_like: true,
        emits: false,
        armed: false,
        laser_enabled: true,
        job_start_mm: Some((0.0, 0.0)),
        start_position_tol_mm: 0.05,
        follower_present: false,
        zf_words: None,
        card: &card,
        interlocks: &il,
    });
    assert!(r.is_err());

    // Head offset > 0.05 mm
    let r2 = StartGate::verify(StartGateRequest {
        action: PreflightAction::DryRun,
        expected_generation: Some(2),
        current_generation: 2,
        connected: true,
        faulted: false,
        fault_reason: "",
        job_busy: false,
        jog_active: false,
        homing: false,
        has_breakpoint: false,
        resume: false,
        job_like: true,
        emits: false,
        armed: false,
        laser_enabled: true,
        job_start_mm: Some((1.0, 0.0)),
        start_position_tol_mm: 0.05,
        follower_present: false,
        zf_words: None,
        card: &card,
        interlocks: &il,
    });
    assert!(r2.is_err());

    // Active alarm
    sim.set_estop(true);
    let r3 = StartGate::verify(StartGateRequest {
        action: PreflightAction::DryRun,
        expected_generation: None,
        current_generation: 2,
        connected: true,
        faulted: false,
        fault_reason: "",
        job_busy: false,
        jog_active: false,
        homing: false,
        has_breakpoint: false,
        resume: false,
        job_like: true,
        emits: false,
        armed: false,
        laser_enabled: true,
        job_start_mm: Some((0.0, 0.0)),
        start_position_tol_mm: 0.05,
        follower_present: false,
        zf_words: None,
        card: &card,
        interlocks: &il,
    });
    assert!(r3.is_err());
}

#[test]
fn streamer_caps_buffer_at_1200ms_and_never_restarts_on_unexpected_idle() {
    let clock = ManualClock::default_clock();
    let sim = CardSimulator::new(CardSimulatorConfig {
        homed: true,
        ..CardSimulatorConfig::default()
    });
    let (_sup, fsm, card) = make_mem_sup(sim.clone(), clock.clone());
    fsm.arm().unwrap();
    let il = InterlockMonitor::default();
    let (tok, _) = StartGate::verify(StartGateRequest {
        action: PreflightAction::Start,
        expected_generation: None,
        current_generation: 0,
        connected: true,
        faulted: false,
        fault_reason: "",
        job_busy: false,
        jog_active: false,
        homing: false,
        has_breakpoint: false,
        resume: false,
        job_like: true,
        emits: true,
        armed: true,
        laser_enabled: true,
        job_start_mm: Some((0.0, 0.0)),
        start_position_tol_mm: 0.05,
        follower_present: false,
        zf_words: None,
        card: &card,
        interlocks: &il,
    })
    .unwrap();

    let mut wire: Vec<Vec<u32>> = (0..2500)
        .map(|_| F::encode_step(5, 0, 5000, 100, 5000).unwrap())
        .collect();
    wire.push(F::encode_mark());
    let (cb, ct) = wire_timing(&wire, 1.0);
    assert_eq!(cb.len(), wire.len());
    assert!((ct[99] - 100.0).abs() < 1e-6);

    let job = WireJob::new(wire, 1.0);
    let mut streamer = JobStreamer::new(card.clone(), Some(clock.clone()));
    let cancel = AtomicBool::new(false);
    let hold = AtomicBool::new(false);
    // Stop card externally midway via callback -> unexpected_idle, restarts == 0
    let sim_c = sim.clone();
    streamer.on_status = Some(Arc::new(move |st| {
        if st.running() {
            sim_c.mutate_state(|s| s.fifo_running = false);
        }
    }));
    let err = streamer
        .start(tok, &job, None, &cancel, &hold, 0.01, Some(10.0))
        .unwrap_err();
    assert_eq!(err.kind, "unexpected_idle");
    assert!(streamer.buf.prefill_ms <= 1200.0 + 150.0);
    assert_eq!(streamer.buf.restarts, 0);
}

#[test]
fn command_executor_drops_stale_motion_but_never_off_commands() {
    let generation = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let gen_c = Arc::clone(&generation);
    let exec = CommandExecutor::new(
        "test-cmd",
        Some(Arc::new(move |g| {
            if g != gen_c.load(Ordering::SeqCst) {
                Some("stop since queued".into())
            } else {
                None
            }
        })),
        None,
        None,
    );
    let log = Arc::new(Mutex::new(Vec::<String>::new()));
    let (l1, l2) = (Arc::clone(&log), Arc::clone(&log));
    let g = generation.clone();
    let t1 = exec.submit(
        "barrier",
        Some(0),
        false,
        Box::new(move || {
            g.store(1, Ordering::SeqCst);
            Ok(())
        }),
    );
    let t2 = exec.submit(
        "motion",
        Some(0),
        true,
        Box::new(move || {
            l1.lock().push("motion".into());
            Ok(())
        }),
    );
    let t3 = exec.submit(
        "off",
        Some(0),
        false,
        Box::new(move || {
            l2.lock().push("off".into());
            Ok(())
        }),
    );
    assert!(t1.wait(Duration::from_secs(2)));
    assert!(t2.wait(Duration::from_secs(2)));
    assert!(t3.wait(Duration::from_secs(2)));
    assert!(!t2.dropped_reason().is_empty());
    assert!(t3.dropped_reason().is_empty());
    assert_eq!(*log.lock(), vec!["off"]);
}

#[test]
fn firmware_upgrade_chunks_0x26_and_reboots_100_8888() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("MCC100_V201.77.mcf");
    let mut data = vec![0u8; 3000];
    let len_le = (data.len() as u32).to_le_bytes();
    data[0..4].copy_from_slice(&len_le);
    std::fs::write(&path, &data).unwrap();
    let fw = check_file(&path, "mc").unwrap();
    assert!(needs_upgrade(20100, 20177));
    assert!(!needs_upgrade(20177, 20177));

    let sim = CardSimulator::new(CardSimulatorConfig::default());
    let clock = ManualClock::default_clock();
    let (_sup, _fsm, card) = make_mem_sup(sim.clone(), clock);
    let sent = upload_mc(&card, &fw, None, None, true).unwrap();
    assert_eq!(sent, 3000);
    assert_eq!(sim.firmware_image(), data);
    assert_eq!(sim.state_snapshot().reboots, 1);
    assert_eq!(sim.state_snapshot().control_writes, vec![8888]);
}

#[test]
fn ui_controller_safety_extended_io_plugin_view_and_card_key() {
    assert_eq!(card_key("localhost", 502), "127.0.0.1-502");
    assert_eq!(card_key("10.1.1.168", 502), "10.1.1.168-502");

    let opts = UiControllerOptions {
        require_homed: false,
        jog_deadman_s: None,
        ..UiControllerOptions::default()
    };
    let ctl = UiController::new(opts, None, None);
    assert!(ctl.connect_simulator(CardSimulatorConfig {
        pessimistic: true,
        homed: true,
        ..CardSimulatorConfig::default()
    }));
    let sim = ctl.simulator().unwrap();
    let card = ctl.card();

    // Every guarded port 1..=26 refused disarmed and turned off by halt
    for port in [2u8, 10, 11, 14, 21, 26] {
        ctl.set_output_port("shutter", port);
        assert!(card.set_output(port, true).is_err());
        assert!(ctl.arm("test", "operator"));
        ctl.operator_action("test");
        card.set_output(port, true).unwrap();
        assert_eq!((sim.state_snapshot().outputs >> (port - 1)) & 1, 1);
        ctl.halt_supervisor("test", false);
        assert_eq!((sim.state_snapshot().outputs >> (port - 1)) & 1, 0);
        ctl.disarm("test");
    }

    // PluginControllerView enforces plugin policy
    let pv = PluginControllerView::new(ctl.clone(), "evil");
    assert!(!pv.arm("sneaky", "operator"));
    assert!(!pv.reset_fault());
    assert!(
        pv.configure_safety(SafetyConfigUpdate {
            max_buffer_ms: Some(999999.0),
            ..SafetyConfigUpdate::default()
        })
        .is_err()
    );

    // Undefined layer preflight refused
    let bad = rect_doc(0.0, 0.0, 50.0, 50.0, false);
    assert!(ctl.arm("test", "operator"));
    ctl.start(&bad, false);
    assert!(
        ctl.last_preflight()
            .unwrap()
            .codes()
            .contains("layer_undefined")
    );

    // Job phase idle when stopped
    assert_eq!(ctl.job_phase(), JobPhase::Idle);
    assert_eq!(
        ctl.safety().state,
        SafetyState::Armed {
            keep_after_next_job: false
        }
    );
    ctl.disconnect();
}

#[test]
fn pipe_eof_worker_helper() {
    if std::env::var("RSLASER_RUN_STREAM_WORKER").ok().as_deref() == Some("1") {
        let code = run_stream_worker_stdio();
        std::process::exit(code);
    }
}

#[test]
fn process_streamer_pipe_eof_self_halts_on_parent_crash() {
    let sim = CardSimulator::new(CardSimulatorConfig {
        pessimistic: true,
        homed: true,
        ..CardSimulatorConfig::default()
    });
    sim.start(true).unwrap();

    // Spawn self test binary in --stream-worker mode using real OS stdin/stdout pipes
    let exe = std::env::current_exe().unwrap();
    let wire: Vec<Vec<u32>> = (0..20000)
        .map(|_| F::encode_step(10, 0, 5000, 100, 5000).unwrap())
        .collect();
    let job = WireJob::new(wire, 1.0);
    let policy = StreamChildPolicy {
        proto: rslaser_controller::STREAM_PROTO,
        cfg: TransportConfig::new("127.0.0.1", sim.port()),
        position_ppm: 1000.0,
        armed: true,
        guarded: 0,
        halt: HaltParams {
            decel: 4000,
            pwm_freq: 5000,
            outputs_mask: 0,
            follower: true,
        },
        halt_timeout_ms: 40,
        link_deadline_ms: 500.0,
        child_deadline_ms: 500.0,
        read_retry_ms: 50.0,
        max_buffer_ms: Some(1200.0),
        prefill_ms: Some(1200.0),
        watchdog_ms: Some(40.0),
        orphan_halt_s: 3.0,
        status_every_s: 0.04,
        job: job.clone(),
    };

    let mut child = std::process::Command::new(exe)
        .env("RSLASER_RUN_STREAM_WORKER", "1")
        .args(["--exact", "pipe_eof_worker_helper", "--nocapture"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();

    let mut stdin = child.stdin.take().unwrap();
    use std::io::Write;
    let line = serde_json::to_string(&policy).unwrap() + "\n";
    stdin.write_all(line.as_bytes()).unwrap();
    stdin.flush().unwrap();

    // Wait until FIFO is actually running with beam on
    assert!(
        wait_until(
            || sim.state_snapshot().fifo_running && sim.beam_on(),
            Duration::from_secs(5)
        )
        .is_some(),
        "child streamer never started FIFO"
    );

    // Simulate abrupt parent crash: close stdin pipe (triggers immediate OS EOF in child!)
    drop(stdin);

    assert!(
        wait_until(
            || !sim.state_snapshot().fifo_running && !sim.beam_on(),
            Duration::from_secs(3)
        )
        .is_some(),
        "child failed to self-halt on pipe EOF"
    );
    let _ = child.wait();
    assert!(
        sim.state_snapshot()
            .commands
            .contains(&vec![9999, 3, 5000, 0, 0])
    );
    // Reference ProcessStreamer type so it is verified compiled
    let _ = std::marker::PhantomData::<ProcessStreamer>;
    sim.stop();
}
