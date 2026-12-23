//! Cross-driver multi-machine safety & transport conformance test suite.
//!
//! Verifies that `MachineRegistry` and `MachineHost` supervise multiple machines
//! with completely different communication layers and execution paradigms:
//! 1. `FscutDriver` — Datagram Step-FIFO (`ExecutionParadigm::HostPlannedStepFifo`)
//! 2. `GrblHalDriver` — Byte-Stream G-Code (`ExecutionParadigm::ControllerPlannedGcode`)

use rslaser_controller::{SystemClock, default_machine_registry};
use rslaser_hal::{EndpointUri, ExecutionParadigm, MachineProfile};
use rslaser_machine::{FaultRecord, MachineApi, SafetyState};
use rslaser_model::{Contour, Craft, Document, LayerParams, Line, Part, Point, Segment};
use std::sync::Arc;

fn square_cut_doc(size_mm: f64) -> Document {
    let segs = vec![
        Segment::Line(Line::new(Point::new(0.0, 0.0), Point::new(size_mm, 0.0))),
        Segment::Line(Line::new(
            Point::new(size_mm, 0.0),
            Point::new(size_mm, size_mm),
        )),
        Segment::Line(Line::new(
            Point::new(size_mm, size_mm),
            Point::new(0.0, size_mm),
        )),
        Segment::Line(Line::new(Point::new(0.0, size_mm), Point::new(0.0, 0.0))),
    ];
    let mut craft = Craft::default();
    craft.layer = 1;
    let mut doc = Document::new(
        vec![Part::new("sq", vec![Contour::new(segs, true)], craft)],
        Default::default(),
    );
    let mut lp = LayerParams::new(1);
    lp.speed = 40.0;
    lp.power_pct = 50.0;
    lp.frequency_hz = 5000.0;
    doc.layers.insert(1, lp);
    doc
}

#[test]
fn multi_machine_registry_runs_fscut_fifo_and_grblhal_stream_with_unified_safety() {
    let clock = Arc::new(SystemClock::new());
    let mut reg = default_machine_registry(clock);

    let mut fscut_prof =
        MachineProfile::fscut_default("fiber_6kw", "Fiber 6kW Sheet Cutter", "127.0.0.1", 502);
    fscut_prof.endpoint = EndpointUri::Sim {
        instance_id: "fscut_sim_1".to_string(),
    };
    fscut_prof.safety_deadlines.require_homed = false;

    let mut grbl_prof = MachineProfile::grblhal_default(
        "co2_grbl",
        "grblHAL Serial Gantry",
        EndpointUri::Sim {
            instance_id: "grbl_sim_1".to_string(),
        },
    );
    grbl_prof.safety_deadlines.require_homed = false;

    reg.add_profile(fscut_prof.clone());
    reg.add_profile(grbl_prof.clone());

    // 1. Activate Fiber Laser (Step-FIFO over Datagram transport)
    let fiber_host = reg.switch_active("fiber_6kw").expect("activate fiber_6kw");
    assert!(fiber_host.connect_profile(&fscut_prof));
    assert_eq!(
        fiber_host.capabilities().unwrap().paradigm,
        ExecutionParadigm::HostPlannedStepFifo
    );
    assert_eq!(fiber_host.safety().state, SafetyState::Disarmed);

    let doc = square_cut_doc(20.0);

    // Disarmed emission job MUST be refused on Fiber Laser.
    fiber_host.start(&doc, false);
    assert_eq!(fiber_host.safety().state, SafetyState::Disarmed);

    // Armed -> switching profiles MUST be refused while armed!
    assert!(fiber_host.arm("operator key", "ui"));
    assert!(
        reg.switch_active("co2_grbl").is_err(),
        "must refuse machine switch while active machine is armed"
    );

    // Execute armed cut on Fiber Laser -> auto-disarms upon completion.
    fiber_host.start(&doc, false);
    assert!(
        !fiber_host.safety().armed,
        "must auto-disarm after cut finishes"
    );

    // 2. Switch safely to grblHAL (G-Code over Stream transport) now that Fiber is disarmed!
    let grbl_host = reg
        .switch_active("co2_grbl")
        .expect("switch to grblHAL while disarmed");
    assert!(grbl_host.connect_profile(&grbl_prof));
    assert_eq!(
        grbl_host.capabilities().unwrap().paradigm,
        ExecutionParadigm::ControllerPlannedGcode
    );
    assert_eq!(grbl_host.safety().state, SafetyState::Disarmed);

    // Disarmed emission job MUST also be refused on grblHAL.
    grbl_host.start(&doc, false);
    assert_eq!(grbl_host.safety().state, SafetyState::Disarmed);

    // Dry-run works while disarmed (S0 throughout), and armed cut executes & auto-disarms.
    grbl_host.dry_run(&doc);
    assert!(!grbl_host.safety().armed);

    assert!(grbl_host.arm("operator key", "ui"));
    grbl_host.start(&doc, false);
    assert!(!grbl_host.safety().armed);

    // 3. Latch a fault on grblHAL, switch back to Fiber, then back to grblHAL:
    //    fault latch MUST persist per machine profile!
    reg.record_fault("co2_grbl", FaultRecord::new("chiller flow lost"));
    let _fiber_again = reg.switch_active("fiber_6kw").expect("switch to fiber");
    let snapshots = reg.fleet_status_snapshots();
    assert_eq!(snapshots.len(), 2);
    let grbl_snap = snapshots.iter().find(|s| s["id"] == "co2_grbl").unwrap();
    assert_eq!(grbl_snap["faulted"], true);
    assert_eq!(grbl_snap["fault_reason"], "chiller flow lost");

    let grbl_faulted = reg
        .switch_active("co2_grbl")
        .expect("switch back to faulted grbl");
    assert!(grbl_faulted.connect_profile(&grbl_prof));
    assert!(
        grbl_faulted.safety().state.is_faulted(),
        "reconnecting a machine with a latched fault must remain Faulted until explicit reset"
    );
}
