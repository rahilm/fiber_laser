//! Comprehensive test suite for `rslaser-machine` safety FSM, command classification,
//! job lifecycle, pre-flight, event bus, non-blocking audit logger, OS file lock,
//! lifecycle registry, and demo controller.

use rslaser_machine::{
    AuditLevel, AuditLogger, Cmd, DemoController, EventBus, FaultRecord, HaltTarget, Issue,
    IssueCode, JobLifecycle, JobPhase, JobSpec, LifecycleRegistry, LockError, MachineApi,
    MachineEvent, OsFileLock, PhaseState, PreflightAction, PreflightInput, SafetyFsm, SafetyState,
    Severity, SleepInhibitor, TravelLimits, allowed_transition, classify_request,
    demote_cutting_only, derive_mode, guarded_mask_fail_closed, headline, headline_id,
    job_extent_mm, preflight_check, read_owner, verdict, wire_emits,
};
use rslaser_model::{Contour, Craft, Document, LayerParams, Line, Part, Point, Segment};
use rslaser_protocol::frames::{self as F, Request};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::time::{Duration, Instant};

fn rect_doc(x0: f64, y0: f64, w: f64, h: f64, layer: i32, define: bool) -> Document {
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
    let contour = Contour::new(segs, true);
    let mut craft = Craft::default();
    craft.layer = layer;
    let part = Part::new("rect", vec![contour], craft);
    let mut doc = Document::new(vec![part], Default::default());
    if define {
        let mut lp = LayerParams::new(layer);
        lp.speed = 50.0;
        lp.power_pct = 50.0;
        lp.frequency_hz = 5000.0;
        doc.layers.insert(layer, lp);
    }
    doc
}

fn mb_req(words: Vec<u32>) -> Request {
    Request {
        func: rslaser_protocol::Func::Write as u8,
        addr: F::REG_MAILBOX,
        count: words.len() as u16,
        values: words,
        tid: 0,
    }
}

fn output_req(port: u8, on: bool) -> Request {
    let (sub, bit) = F::output_bit(port).unwrap();
    let m = 1u32 << bit;
    mb_req(F::mailbox_sys(sub, &[m, if on { m } else { 0 }]))
}

fn io_item(port: u8, on: bool) -> Vec<u32> {
    let (sub, bit) = F::output_bit(port).unwrap();
    let m = 1u32 << bit;
    F::sys_item(sub, &[m, if on { m } else { 0 }])
}

#[test]
fn safety_state_enum_prevents_illegal_armed_fault_or_offline() {
    let off = SafetyState::Offline {
        latched_fault: Some(FaultRecord::at("link lost", 1.0)),
    };
    assert!(off.is_offline() && !off.is_armed() && !off.is_connected());
    assert_eq!(off.fault_reason(), Some("link lost"));

    let flt = SafetyState::Fault(FaultRecord::at("estop", 2.0));
    assert!(flt.is_faulted() && !flt.is_armed() && flt.is_connected());
    assert_eq!(flt.as_str(), "fault");

    let arm = SafetyState::Armed {
        keep_after_next_job: false,
    };
    assert!(arm.is_armed() && arm.is_connected());

    let run = SafetyState::Running { armed: false };
    assert!(!run.is_armed() && run.is_job_state());
    let paused = SafetyState::Paused {
        armed: true,
        has_breakpoint: true,
    };
    assert!(paused.is_armed() && paused.is_job_state());
}

#[test]
fn off_commands_always_classify_as_halt_and_pass_every_state() {
    let off_cmds = vec![
        mb_req(vec![9999, 3, 5000, 0, 0]),
        mb_req(vec![9999, 17, 5000, 0, 0]),
        mb_req(vec![9999, 4, 0, 0]),
        mb_req(vec![9999, 4, 1, 0]),
        mb_req(vec![9999, 2, 0xFFFF, 0]),
        mb_req(vec![9999, 13, 0xFFFF, 0]),
        mb_req(vec![9999, 18, 0]),
        mb_req(vec![1, 0x1F, 2, 4000, 200000]),
        mb_req(vec![1, 0x1F]),
        mb_req(vec![118, 5, 0]),
        mb_req(vec![118, 4, 0, 0]),
        mb_req(vec![101]),
        mb_req(vec![9999, 5, 0, 0]),
        Request {
            func: rslaser_protocol::Func::Write as u8,
            addr: F::REG_FIFO_CTRL,
            count: 1,
            values: vec![F::FIFO_CLEAR],
            tid: 0,
        },
        Request {
            func: rslaser_protocol::Func::Write as u8,
            addr: F::REG_FIFO_CTRL,
            count: 1,
            values: vec![F::FIFO_STOP],
            tid: 0,
        },
    ];
    let states = vec![
        SafetyState::Offline {
            latched_fault: None,
        },
        SafetyState::Disarmed,
        SafetyState::Fault(FaultRecord::at("latched", 10.0)),
        SafetyState::Running { armed: false },
    ];
    for req in &off_cmds {
        let cls = classify_request(req, F::ALL_OUTPUTS_MASK);
        assert_eq!(cls, Cmd::HALT, "expected HALT for {:?}", req);
        for st in &states {
            assert!(verdict(cls, st).is_none(), "HALT refused in {:?}", st);
        }
    }
}

#[test]
fn guarded_output_on_all_26_ports_is_emission_and_fails_closed() {
    for port in 1..=F::N_OUTPUTS {
        let guarded = 1u32 << (port - 1);
        assert!(classify_request(&output_req(port, true), guarded).contains(Cmd::EMISSION));
        assert_eq!(
            classify_request(&output_req(port, false), guarded),
            Cmd::HALT
        );
        let other = if port == 10 || port == 26 {
            port - 1
        } else {
            port + 1
        };
        assert_eq!(classify_request(&output_req(other, true), guarded), Cmd::IO);
        assert!(wire_emits(&[io_item(port, true)], guarded));
        assert!(!wire_emits(&[io_item(port, false)], guarded));
    }
    // Sub-2 high bits 10..=15 fail closed as outputs 11..=16
    let sub2_high = mb_req(F::mailbox_sys(
        rslaser_protocol::SysCmd::Outputs as u32,
        &[1 << 11, 1 << 11],
    ));
    assert!(classify_request(&sub2_high, 1 << 11).contains(Cmd::EMISSION));

    // Unknown FIFO_CTRL value fails closed (MOTION | CONFIG, never HALT)
    let unk = Request {
        func: rslaser_protocol::Func::Write as u8,
        addr: F::REG_FIFO_CTRL,
        count: 1,
        values: vec![7],
        tid: 0,
    };
    let cls = classify_request(&unk, 0);
    assert!(cls.contains(Cmd::MOTION) && !cls.contains(Cmd::HALT));

    // Unparsable FIFO data fails closed as EMISSION | MOTION
    let bad_fifo = Request {
        func: rslaser_protocol::Func::Write as u8,
        addr: F::REG_FIFO_DATA,
        count: 2,
        values: vec![1, 0x0003_0BB8], // claims 3 bytes (not multiple of 4)
        tid: 0,
    };
    let bad_cls = classify_request(&bad_fifo, 0);
    assert!(bad_cls.contains(Cmd::EMISSION) && bad_cls.contains(Cmd::MOTION));

    // SYS_JOB_RESET is MOTION, never HALT
    assert_eq!(classify_request(&mb_req(vec![9999, 16]), 0), Cmd::MOTION);

    // Fail-closed mask excludes only heartbeat output
    assert_eq!(
        guarded_mask_fail_closed(9),
        F::ALL_OUTPUTS_MASK & !(1u32 << 8)
    );
    assert_eq!(guarded_mask_fail_closed(0), F::ALL_OUTPUTS_MASK);
}

#[test]
fn fsm_fault_latch_survives_races_and_leaves_only_via_reset_or_offline() {
    let fsm = Arc::new(SafetyFsm::new(None));
    fsm.connected();
    assert!(fsm.arm().is_ok());
    assert!(fsm.job_started(true).is_ok());
    assert!(fsm.raise_fault("estop"));

    // All non-reset/non-offline calls must leave FAULT untouched
    fsm.job_paused(true);
    fsm.job_resumed();
    fsm.job_ended("done", false);
    fsm.job_ended("done", true);
    assert!(fsm.job_started(false).is_err());
    fsm.disarm("test");
    fsm.connected();
    assert!(fsm.arm().is_err());
    assert!(fsm.faulted());
    assert!(!fsm.armed());
    assert_eq!(fsm.fault_reason(), "estop");

    // Offline keeps fault text latched; reconnect re-enters FAULT
    fsm.offline("disconnect");
    assert!(fsm.state().is_offline());
    assert_eq!(fsm.fault_reason(), "estop");
    fsm.connected();
    assert!(fsm.faulted());

    // Reset with breakpoint -> Paused disarmed
    assert!(fsm.reset(true).is_ok());
    assert_eq!(
        fsm.state(),
        SafetyState::Paused {
            armed: false,
            has_breakpoint: true
        }
    );
    assert!(!fsm.armed());

    // Barrier race: fault latched concurrently with job_ended / job_paused must never be lost
    for _ in 0..200 {
        let f = Arc::new(SafetyFsm::new(None));
        f.connected();
        f.arm().unwrap();
        f.job_started(true).unwrap();
        let bar = Arc::new(Barrier::new(2));
        let (f1, b1) = (Arc::clone(&f), Arc::clone(&bar));
        let (f2, b2) = (Arc::clone(&f), Arc::clone(&bar));
        let t1 = std::thread::spawn(move || {
            b1.wait();
            f1.job_ended("done", true);
        });
        let t2 = std::thread::spawn(move || {
            b2.wait();
            f2.raise_fault("interlock door");
        });
        t1.join().unwrap();
        t2.join().unwrap();
        assert!(f.faulted() && !f.armed());
    }
}

#[test]
fn fsm_on_change_outside_lock_and_dry_run_one_way() {
    let fsm = Arc::new(SafetyFsm::new(None));
    let seen = Arc::new(AtomicUsize::new(0));
    let fsm_c = Arc::clone(&fsm);
    let seen_c = Arc::clone(&seen);
    fsm.set_on_change(Some(Arc::new(move |old, new, st, reason| {
        // Calling status() from another thread must never deadlock
        let f2 = Arc::clone(&fsm_c);
        let h = std::thread::spawn(move || f2.status());
        let s = h.join().unwrap();
        assert_eq!(s.state, *new);
        if matches!(old, SafetyState::Running { .. }) && matches!(new, SafetyState::Disarmed) {
            assert!(!st.armed && reason.starts_with("disarmed:"));
        }
        seen_c.fetch_add(1, Ordering::SeqCst);
    })));
    fsm.connected();
    fsm.arm().unwrap();
    fsm.job_started(true).unwrap();
    fsm.job_ended("done", true);
    assert!(!fsm.armed());
    assert!(seen.load(Ordering::SeqCst) >= 4);

    // One-way dry_run
    assert!(fsm.try_set_dry_run(true).is_ok());
    assert!(fsm.try_set_dry_run(false).is_err());
    assert!(fsm.arm().is_err());
    assert_eq!(fsm.status().banner(), "DRY-RUN");
}

#[test]
fn job_lifecycle_transitions_and_derive_mode() {
    assert!(allowed_transition(JobPhase::Idle, JobPhase::Starting));
    assert!(!allowed_transition(JobPhase::Idle, JobPhase::Running));
    assert!(allowed_transition(JobPhase::Running, JobPhase::Pausing));
    assert!(!allowed_transition(JobPhase::Pausing, JobPhase::Stopping));

    let lc = JobLifecycle::new();
    assert!(lc.begin_start("process", "start"));
    assert!(!lc.begin_start("frame", "second"));
    // Stop racing in start window keeps STOPPING after end_start
    assert!(lc.go(JobPhase::Stopping, "stop", None, None));
    lc.end_start(true);
    assert_eq!(lc.phase(), JobPhase::Stopping);
    assert!(!lc.state().starting);
    assert_eq!(lc.worker_ended("done"), JobPhase::Stopping);
    assert!(lc.end_job("stop complete", &[JobPhase::Stopping]));
    assert_eq!(lc.phase(), JobPhase::Idle);

    let st = PhaseState {
        phase: JobPhase::Pausing,
        mode: "process".into(),
        starting: false,
        worker: false,
    };
    assert_eq!(
        derive_mode(&st, true, false, false, Some(0), false),
        "pause"
    );
    let idle = PhaseState::default();
    assert_eq!(
        derive_mode(&idle, false, false, false, Some(0), false),
        "offline"
    );
    assert_eq!(
        derive_mode(&idle, true, false, false, Some(1), false),
        "origin"
    );
    assert_eq!(
        derive_mode(&idle, true, false, false, Some(2), false),
        "jog"
    );
    assert_eq!(
        derive_mode(&idle, true, false, false, Some(4), false),
        "process"
    );
    assert_eq!(
        derive_mode(&idle, true, false, false, Some(0), false),
        "ready"
    );
    assert_eq!(
        derive_mode(&idle, true, false, false, Some(0), true),
        "offline"
    );
}

#[test]
fn preflight_validates_all_codes_and_translates_head_minus_start() {
    let doc = rect_doc(0.0, 0.0, 100.0, 100.0, 1, false);
    let alarms = vec!["Emergency stop alarm".to_string()];
    let rep = preflight_check(PreflightInput {
        action: Some(PreflightAction::Start),
        document: Some(&doc),
        wire_extent: Some((600.0, 0.0, 900.0, 100.0)),
        job_start_mm: Some((0.0, 0.0)),
        head: Some((200.0, 0.0)), // translated xmax = 1100 > 1000!
        travel: Some(TravelLimits::new((0.0, 1000.0), (0.0, 1000.0), "card")),
        homed: Some(false),
        require_homed: true,
        armed: false,
        emits: true,
        alarms: &alarms,
        fault: "link lost",
        material_mismatch: Some("steel != alu".into()),
        lead_collisions: vec![Issue::new(
            IssueCode::LeadCollision,
            Severity::Warning,
            "lead hits part",
            Some((0, 0)),
        )],
        tip_risks: vec![Issue::new(
            IssueCode::TipRisk,
            Severity::Warning,
            "small slug may tip",
            Some((0, 0)),
        )],
        ..PreflightInput::default()
    });
    let codes = rep.codes();
    for expected in [
        "fault",
        "alarm",
        "not_homed",
        "not_armed",
        "layer_undefined",
        "out_of_travel",
        "material_mismatch",
        "lead_collision",
        "tip_risk",
    ] {
        assert!(codes.contains(expected), "missing {expected} in {codes:?}");
    }
    assert!((rep.extent.unwrap().2 - 1100.0).abs() < 0.5);

    // Bad geometry (NaN) + open contour
    let mut bad_doc = rect_doc(0.0, 0.0, 10.0, 10.0, 1, true);
    bad_doc.parts[0].contours[0].closed = false;
    bad_doc.parts[0].contours[0].segments[0] =
        Segment::Line(Line::new(Point::new(f64::NAN, 0.0), Point::new(1.0, 0.0)));
    let bad_rep = preflight_check(PreflightInput {
        action: Some(PreflightAction::Frame),
        document: Some(&bad_doc),
        ..PreflightInput::default()
    });
    assert!(bad_rep.codes().contains("bad_geometry"));

    // Demote cutting-only warnings for laser-off action
    let dem = demote_cutting_only(&preflight_input_to_frame_rep());
    assert!(dem.infos().iter().any(|i| i.code == IssueCode::OpenContour));

    // job_extent_mm
    let wire = vec![
        F::encode_step(100, 50, 5000, 0, 0).unwrap(),
        F::encode_step(-20, 0, 5000, 0, 0).unwrap(),
    ];
    let ext = job_extent_mm(&wire, (1000, 2000), 1000.0, 1000.0).unwrap();
    assert!((ext.0 - 1.0).abs() < 1e-6 && (ext.2 - 1.1).abs() < 1e-6);
}

fn preflight_input_to_frame_rep() -> rslaser_machine::PreflightReport {
    let mut doc = rect_doc(0.0, 0.0, 20.0, 20.0, 1, true);
    doc.parts[0].contours[0].closed = false;
    preflight_check(PreflightInput {
        action: Some(PreflightAction::DryRun),
        document: Some(&doc),
        ..PreflightInput::default()
    })
}

#[test]
fn event_bus_isolates_panicking_handler() {
    let bus = EventBus::new();
    let got = Arc::new(AtomicUsize::new(0));
    let got_c = Arc::clone(&got);
    bus.subscribe(Arc::new(|_ev| panic!("boom")));
    let id = bus.subscribe(Arc::new(move |_ev| {
        got_c.fetch_add(1, Ordering::SeqCst);
    }));
    bus.publish(MachineEvent::Armed);
    assert_eq!(got.load(Ordering::SeqCst), 1);
    assert_eq!(bus.handler_errors(), 1);
    assert!(matches!(
        bus.last_matching(|e| matches!(e, MachineEvent::Armed))
            .unwrap()
            .event,
        MachineEvent::Armed
    ));
    bus.unsubscribe(id);
    bus.publish(MachineEvent::LinkRestored);
    assert_eq!(got.load(Ordering::SeqCst), 1);
}

#[test]
fn audit_logger_never_blocks_caller_behind_stalled_disk() {
    let dir = tempfile::tempdir().unwrap();
    let logger = AuditLogger::open(dir.path(), 1024 * 1024, 2).unwrap();
    let release = Arc::new(AtomicBool::new(false));
    let rel_c = Arc::clone(&release);
    logger.set_audit_write_hook(Some(Arc::new(move |_line| {
        while !rel_c.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(5));
        }
    })));
    let t0 = Instant::now();
    for i in 0..25 {
        let mut fields = BTreeMap::new();
        fields.insert("seq".into(), json!(i));
        fields.insert("channel".into(), json!("halt"));
        logger.log_event("command", AuditLevel::Info, fields);
    }
    assert!(t0.elapsed() < Duration::from_millis(150));
    assert!(!logger.flush(Duration::from_millis(40)));
    release.store(true, Ordering::SeqCst);
    assert!(logger.flush(Duration::from_secs(5)));
    assert!(logger.drain_for_exit(Duration::from_secs(2)));
    let mut after = BTreeMap::new();
    after.insert("note".into(), json!("exit"));
    logger.log_event("after_exit_hook", AuditLevel::Warning, after);
    logger.write_crash("panic trace");
    let text = std::fs::read_to_string(dir.path().join("audit.log")).unwrap();
    let lines: Vec<serde_json::Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let seqs: Vec<i64> = lines
        .iter()
        .filter(|v| v["event"] == "command")
        .map(|v| v["seq"].as_i64().unwrap())
        .collect();
    assert_eq!(seqs, (0..25).collect::<Vec<_>>());
    assert_eq!(lines.last().unwrap()["event"], "after_exit_hook");
    assert!(
        std::fs::read_to_string(dir.path().join("crash.log"))
            .unwrap()
            .contains("panic trace")
    );
}

#[test]
fn os_file_lock_exclusive_and_owner_json_readable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("card.lock");
    let mut lock1 = OsFileLock::new(&path);
    let mut meta = BTreeMap::new();
    meta.insert("card".into(), json!("10.1.1.168:502"));
    lock1.acquire(meta).unwrap();
    assert!(lock1.is_held());

    let owner = read_owner(&path).unwrap();
    assert_eq!(owner.pid, std::process::id());
    assert_eq!(owner.extra.get("card").unwrap(), &json!("10.1.1.168:502"));

    let mut lock2 = OsFileLock::new(&path);
    match lock2.acquire(BTreeMap::new()) {
        Err(LockError::Held { owner, .. }) => {
            assert_eq!(owner.unwrap().pid, std::process::id());
        }
        other => panic!("expected LockError::Held, got {other:?}"),
    }

    drop(lock1);
    assert!(lock2.acquire(BTreeMap::new()).is_ok());
}

struct MockTarget {
    halts: parking_lot::Mutex<Vec<String>>,
    faults: parking_lot::Mutex<Vec<String>>,
}

impl HaltTarget for MockTarget {
    fn safe_halt(&self, reason: &str) {
        self.halts.lock().push(reason.into());
    }
    fn raise_fault(&self, reason: &str) {
        self.faults.lock().push(reason.into());
    }
}

#[test]
fn lifecycle_registry_weak_targets_and_halt_all() {
    let reg = LifecycleRegistry::new();
    let t = Arc::new(MockTarget {
        halts: parking_lot::Mutex::new(Vec::new()),
        faults: parking_lot::Mutex::new(Vec::new()),
    });
    let td: Arc<dyn HaltTarget> = t.clone();
    reg.register(&td);
    assert_eq!(reg.halt_all("signal", "SIGTERM", false), 1);
    assert_eq!(reg.halt_all("panic_hook", "boom", true), 1);
    assert_eq!(*t.halts.lock(), vec!["SIGTERM"]);
    assert_eq!(*t.faults.lock(), vec!["boom"]);
    drop(td);
    drop(t);
    assert_eq!(reg.targets().len(), 0);
}

#[test]
fn demo_controller_and_sleep_inhibitor_and_headlines() {
    let now = Arc::new(parking_lot::Mutex::new(10.0f64));
    let now_c = Arc::clone(&now);
    let ctl = DemoController::new(Some(Arc::new(move || *now_c.lock())), true);
    assert!(ctl.connect(None, None));
    assert!(!ctl.safety().armed);
    assert!(ctl.arm("test", "operator"));
    let doc = rect_doc(0.0, 0.0, 50.0, 50.0, 1, true);
    let g0 = ctl.start_generation();
    ctl.stop(true);
    assert_ne!(ctl.start_generation(), g0);
    let spec = JobSpec {
        mode: "dry_run".into(),
        dry_run: true,
        selected_only: false,
        bounds: Some((0.0, 0.0, 50.0, 50.0)),
        cut_bounds: Some((0.0, 0.0, 50.0, 50.0)),
        start_mm: (0.0, 0.0),
        points: vec![(50.0, 0.0)],
        speed_mm_s: 100.0,
        document: Some(doc),
    };
    assert!(!ctl.start_job(&spec, Some(g0)));
    assert!(ctl.start_job(&spec, Some(ctl.start_generation())));

    let inh = SleepInhibitor::acquire("job");
    assert!(inh.is_active());
    drop(inh);

    assert_eq!(
        headline_id("link lost: no reply"),
        "fault.headline.link_lost"
    );
    assert_eq!(
        headline("interlock door open"),
        "Safety door or guard is open"
    );
}
