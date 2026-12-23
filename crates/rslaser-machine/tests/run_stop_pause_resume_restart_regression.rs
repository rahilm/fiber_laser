//! Red-phase regression tests for `DemoController` stop / pause / resume / restart,
//! active-job `home()` guard, `move_to()` mode reporting, and event-publishing completeness.

use parking_lot::Mutex;
use rslaser_machine::{DemoController, MachineApi, MachineEvent, SafetyState};
use rslaser_model::{Contour, Craft, Document, LayerParams, Line, Part, Point, Segment};
use std::sync::Arc;

fn rect_doc(x0: f64, y0: f64, w: f64, h: f64, speed_mm_s: f64) -> Document {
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
    craft.layer = 0;
    let part = Part::new("rect", vec![Contour::new(segs, true)], craft);
    let mut doc = Document::new(vec![part], Default::default());
    let mut lp = LayerParams::new(0);
    lp.speed = speed_mm_s;
    lp.power_pct = 50.0;
    lp.frequency_hz = 5000.0;
    doc.layers.insert(0, lp);
    doc
}

fn new_demo_with_clock(start_s: f64) -> (DemoController, Arc<Mutex<f64>>) {
    let now = Arc::new(Mutex::new(start_s));
    let now_c = Arc::clone(&now);
    let ctl = DemoController::new(Some(Arc::new(move || *now_c.lock())), true);
    assert!(ctl.connect(None, None));
    (ctl, now)
}

#[test]
fn demo_stop_during_dry_run_resets_progress_and_allows_resume_or_fresh_restart() {
    let (ctl, now) = new_demo_with_clock(10.0);
    // Perimeter 320 mm at 50 mm/s => ~6.4 s cut time (+ brief initial rapid).
    let doc = rect_doc(10.0, 10.0, 100.0, 60.0, 50.0);

    ctl.dry_run(&doc);
    assert!(ctl.job_active(), "dry_run must become active");

    *now.lock() += 2.0;
    let mid = ctl.state();
    assert!(
        mid.progress > 0.1 && mid.progress < 0.9,
        "expected mid-job progress in (0.1, 0.9), got {}",
        mid.progress
    );
    assert_eq!(
        mid.outputs.get("laser").copied().unwrap_or(false),
        false,
        "dry_run must never emit laser"
    );

    ctl.stop(false);
    let stopped = ctl.state();
    assert!(
        !ctl.job_active(),
        "job_active() must be false after stop(false)"
    );
    assert_eq!(
        stopped.progress, 0.0,
        "stop(false) must reset stale progress to 0.0, got {}",
        stopped.progress
    );

    // Resuming from the stopped dry-run checkpoint must restore non-emitting dry_run motion.
    ctl.resume("contour_start", Some(&doc));
    assert!(
        ctl.job_active(),
        "resume(\"contour_start\") after stop(false) must restart motion from checkpoint"
    );
    let resumed_start = ctl.state();
    assert_eq!(
        resumed_start.mode, "dry_run",
        "resuming a stopped dry_run must preserve dry_run mode, got {}",
        resumed_start.mode
    );
    assert_eq!(
        resumed_start.outputs.get("laser").copied().unwrap_or(false),
        false,
        "resumed dry_run must keep laser output off"
    );

    *now.lock() += 2.0;
    let resumed_mid = ctl.state();
    assert_eq!(
        resumed_mid.outputs.get("laser").copied().unwrap_or(false),
        false,
        "resumed dry_run must keep laser output off mid-contour"
    );

    *now.lock() += 20.0;
    let resumed_done = ctl.state();
    assert!(
        !ctl.job_active(),
        "resumed dry_run must finish cleanly and clear job_active()"
    );
    assert!(
        (resumed_done.progress - 1.0).abs() < 1e-6,
        "resumed dry_run must reach progress 1.0, got {}",
        resumed_done.progress
    );

    // Fresh dry_run after stop must start cleanly from 0.0 and finish at 1.0.
    ctl.dry_run(&doc);
    *now.lock() += 1.0;
    assert!(ctl.job_active());
    ctl.stop(false);
    assert!(!ctl.job_active());

    ctl.dry_run(&doc);
    assert!(
        ctl.job_active(),
        "fresh dry_run after stop must start immediately"
    );
    assert!(ctl.state().progress < 0.05);
    *now.lock() += 20.0;
    let fresh_done = ctl.state();
    assert!(!ctl.job_active());
    assert!((fresh_done.progress - 1.0).abs() < 1e-6);

    // Armed live cut after stop must also start cleanly and complete at 1.0.
    ctl.dry_run(&doc);
    *now.lock() += 1.0;
    ctl.stop(false);
    assert!(!ctl.job_active());
    assert!(ctl.arm("restart cut test", "operator"));
    ctl.start(&doc, false);
    assert!(
        ctl.job_active(),
        "armed start() after stop must become active"
    );
    *now.lock() += 20.0;
    let cut_done = ctl.state();
    assert!(!ctl.job_active());
    assert!((cut_done.progress - 1.0).abs() < 1e-6);
    assert_eq!(ctl.safety().state, SafetyState::Disarmed);
}

#[test]
fn demo_home_rejected_while_job_active_and_move_to_does_not_emit_fake_dry_run_job_finished() {
    let (ctl, now) = new_demo_with_clock(10.0);
    let doc = rect_doc(20.0, 20.0, 100.0, 60.0, 50.0);

    ctl.dry_run(&doc);
    *now.lock() += 1.0;
    let before_home = ctl.state();
    assert!(ctl.job_active());
    assert_eq!(before_home.mode, "dry_run");

    // Calling home() during an active job must be refused without clobbering the trajectory.
    ctl.home("XY");
    let after_home = ctl.state();
    assert!(
        ctl.job_active(),
        "home() during active job must not wedge or drop job_active()"
    );
    assert_eq!(
        after_home.mode, "dry_run",
        "home() during active dry_run must not overwrite mode with '{}'",
        after_home.mode
    );

    ctl.stop(false);
    assert!(!ctl.job_active());

    // Capture events emitted strictly during idle move_to().
    let captured = Arc::new(Mutex::new(Vec::<MachineEvent>::new()));
    let cap_c = Arc::clone(&captured);
    let sub_id = ctl.events().subscribe(Arc::new(move |env| {
        cap_c.lock().push(env.event.clone());
    }));

    ctl.move_to(50.0, 50.0);
    *now.lock() += 2.0;
    let idle_after_move = ctl.state();
    ctl.events().unsubscribe(sub_id);

    assert!((idle_after_move.x - 50.0).abs() < 1e-3);
    assert!((idle_after_move.y - 50.0).abs() < 1e-3);

    let fake_dry_run_finishes: Vec<_> = captured
        .lock()
        .iter()
        .filter(|ev| matches!(ev, MachineEvent::JobFinished { mode, .. } if mode == "dry_run"))
        .cloned()
        .collect();
    assert!(
        fake_dry_run_finishes.is_empty(),
        "idle move_to() must not emit fake JobFinished {{ mode: \"dry_run\" }}: {fake_dry_run_finishes:?}"
    );
}

#[test]
fn demo_back_to_back_job_completion_and_next_call_never_drops_job_finished_event() {
    let (ctl, now) = new_demo_with_clock(10.0);
    // Short 20x10 rect at 200 mm/s => finishes well within 1 s.
    let doc = rect_doc(0.0, 0.0, 20.0, 10.0, 200.0);

    let finished = Arc::new(Mutex::new(Vec::<(String, bool)>::new()));
    let fin_c = Arc::clone(&finished);
    let sub_id = ctl.events().subscribe(Arc::new(move |env| {
        if let MachineEvent::JobFinished { mode, ok, .. } = &env.event {
            fin_c.lock().push((mode.clone(), *ok));
        }
    }));

    // Case 1: jog_step() called immediately after completion before state() is polled.
    ctl.dry_run(&doc);
    assert!(ctl.job_active());
    *now.lock() += 5.0;
    ctl.jog_step("X", 1, 1.0, false);
    assert_eq!(
        finished.lock().len(),
        1,
        "jog_step() after job end must publish JobFinished instead of discarding advance() events"
    );
    assert_eq!(finished.lock()[0], ("dry_run".to_string(), true));

    // Case 2: home() called immediately after completion before state() is polled.
    finished.lock().clear();
    ctl.dry_run(&doc);
    assert!(ctl.job_active());
    *now.lock() += 5.0;
    ctl.home("XY");
    assert_eq!(
        finished.lock().len(),
        1,
        "home() after job end must publish JobFinished instead of discarding advance() events"
    );
    assert_eq!(finished.lock()[0], ("dry_run".to_string(), true));

    // Wait for homing move to finish before starting Case 3.
    *now.lock() += 5.0;
    let _ = ctl.state();

    // Case 3: start() called immediately after completion before state() is polled.
    finished.lock().clear();
    ctl.dry_run(&doc);
    assert!(ctl.job_active());
    *now.lock() += 5.0;
    assert!(ctl.arm("back to back cut", "operator"));
    ctl.start(&doc, false);
    assert!(
        finished.lock().iter().any(|(m, ok)| m == "dry_run" && *ok),
        "start() after prior dry_run completion must publish JobFinished (got {:?})",
        *finished.lock()
    );

    ctl.events().unsubscribe(sub_id);
}
