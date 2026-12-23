//! Red-Green TDD integration test suite for `rslaser-services`.

use indexmap::IndexMap;
use rslaser_model::{Contour, Craft, Document, LayerParams, Line, Part, Point, Segment};
use rslaser_services::commands::{CommandError, CommandRegistry, CommandSpec, search_commands};
use rslaser_services::config::{ConfigService, EXPECTED_CATALOG_COUNT};
use rslaser_services::costing::{CostInput, CostRates, estimate_cost};
use rslaser_services::document::DocumentService;
use rslaser_services::inheritance::{ValueOrigin, resolve_field};
use rslaser_services::intake::{IntakeStatus, IntakeStore};
use rslaser_services::material_check::{MaterialCheckResult, MaterialGate, SheetInfo};
use rslaser_services::orders::{OrderBook, parse_parts_csv, template_csv};
use rslaser_services::parts::{RecognitionMode, recognize_parts};
use rslaser_services::practice::{
    PracticeError, PracticeLessonId, PracticeService, default_lessons,
};
use rslaser_services::procedures::{
    Procedure, ProcedureState, ProcedureStep, SimDryRunRig, StepKind,
};
use rslaser_services::production::{ProductionOrder, ProductionService, StartGuardError};
use rslaser_services::queue::{JobQueue, QueueEntry, QueueStatus};
use rslaser_services::repair::{FindingKind, RepairOptions, analyze, repair};
use rslaser_services::technology::{
    LAYER_GP_PARAM_COUNT, Technology, TechnologyKey, TechnologyStore, apply_to_layer,
    layer_registry_count,
};
use rslaser_services::undo::{DEFAULT_MAX_COST_BYTES, DEFAULT_MAX_STEPS};
use rslaser_services::units::{QuantityKind, UnitSystem, Units};
use rslaser_services::usermodes::{
    PBKDF2_ITERATIONS, PinError, UserMode, UserModeService, hash_pin, verify_pin,
};
use rslaser_services::workspaces::{MAX_WORKSPACES, WorkspaceRegistry, WorkspaceSlot};
use serde_json::{Value, json};
use std::sync::Arc;

fn catalog_json() -> Vec<u8> {
    std::fs::read("../../test-fixtures/ui_services_catalog.json")
        .expect("ui_services_catalog.json fixture must exist")
}

fn rect_contour(x0: f64, y0: f64, x1: f64, y1: f64) -> Contour {
    Contour::new(
        vec![
            Segment::Line(Line::new(Point::new(x0, y0), Point::new(x1, y0))),
            Segment::Line(Line::new(Point::new(x1, y0), Point::new(x1, y1))),
            Segment::Line(Line::new(Point::new(x1, y1), Point::new(x0, y1))),
            Segment::Line(Line::new(Point::new(x0, y1), Point::new(x0, y0))),
        ],
        true,
    )
}

#[test]
fn config_service_loads_all_1219_catalog_entries_and_validates_ranges() {
    let raw = catalog_json();
    let parsed: Value = serde_json::from_slice(&raw).unwrap();
    let schema_len = parsed["config_schema"].as_array().unwrap().len();
    assert_eq!(schema_len, EXPECTED_CATALOG_COUNT);

    let mut cfg = ConfigService::load_catalog_json(&raw).unwrap();
    assert_eq!(cfg.len(), 1_219);
    let counts = cfg.source_counts();
    assert_eq!(counts["registry"], 1_040);
    assert_eq!(counts["app"], 112);
    let plugin_sum: usize = counts
        .iter()
        .filter(|(k, _)| k.starts_with("plugin:"))
        .map(|(_, v)| *v)
        .sum();
    assert_eq!(plugin_sum, 67);

    // Out-of-range enum index for A0.AxisIndex (0..=3) must fail validation.
    assert!(cfg.set("A0.AxisIndex", json!(99)).is_err());
    cfg.set("A0.AxisIndex", json!(2)).unwrap();
    assert_eq!(cfg.get("A0.AxisIndex"), Some(&json!(2)));

    let machine = cfg.machine();
    assert!(machine.work_width_mm > 0.0);
    assert!(machine.work_height_mm > 0.0);
}

#[test]
fn document_undo_redo_enforces_bounds_and_preserves_chf_roundtrip_blob() {
    assert_eq!(DEFAULT_MAX_STEPS, 100);
    assert_eq!(DEFAULT_MAX_COST_BYTES, 256 * 1024 * 1024);

    let p0 = Part::new(
        "plate",
        vec![rect_contour(0.0, 0.0, 50.0, 50.0)],
        Craft::default(),
    );
    let uid = p0.uid;
    let doc = Document::new(vec![p0], IndexMap::new());
    let mut svc = DocumentService::new(doc);
    let opaque = Arc::new(b"OPAQUE_CHF_BLOB_V9".to_vec());
    svc.roundtrip_table_mut()
        .insert(uid, "chf", Arc::clone(&opaque));

    let snap_before = svc.plan_snapshot();
    svc.replace_contour_segments(
        "nudge right",
        uid,
        0,
        rect_contour(10.0, 0.0, 60.0, 50.0).segments,
        Some("nudge".into()),
    )
    .unwrap();
    assert!(svc.dirty());
    assert!(svc.can_undo());
    // Arc CoW snapshot taken before edit stays isolated.
    assert_eq!(
        snap_before.parts[0].contours[0].segments[0],
        rect_contour(0.0, 0.0, 50.0, 50.0).segments[0]
    );
    assert!(Arc::ptr_eq(
        svc.roundtrip_table().get(uid, "chf").unwrap(),
        &opaque
    ));

    assert!(svc.undo().is_some());
    assert!(!svc.dirty());
    assert_eq!(
        svc.plan_snapshot().parts[0].contours[0].segments[0],
        rect_contour(0.0, 0.0, 50.0, 50.0).segments[0]
    );
    assert!(svc.redo().is_some());
    assert_eq!(
        svc.plan_snapshot().parts[0].contours[0].segments[0],
        rect_contour(10.0, 0.0, 60.0, 50.0).segments[0]
    );
    assert_eq!(
        svc.roundtrip_table().get(uid, "chf").unwrap().as_slice(),
        b"OPAQUE_CHF_BLOB_V9"
    );
}

#[test]
fn technology_store_sqlite_versioning_diff_revert_and_apply_to_layer() {
    assert_eq!(layer_registry_count(), LAYER_GP_PARAM_COUNT);
    let mut store = TechnologyStore::open_in_memory().unwrap();
    let key = TechnologyKey {
        material: "S235".into(),
        thickness_mm: 3.0,
        gas: "N2".into(),
        nozzle: "D1.5".into(),
        power_w: 3000,
    };
    let mut params = IndexMap::new();
    params.insert("GP.CutSpeed".into(), json!(120.0));
    params.insert("GP.CutPower".into(), json!(100.0));
    params.insert("GP.CutFreq".into(), json!(5000.0));

    let v1 = Technology {
        id: "s235_3mm_n2".into(),
        version: 1,
        key: key.clone(),
        params: params.clone(),
        craft_defaults: IndexMap::new(),
        note: "factory".into(),
        is_example: false,
        verified: true,
        author: "factory".into(),
        timestamp_s: 1.0,
    };
    assert_eq!(store.save(&v1, true).unwrap(), 1);

    let mut v2 = v1.clone();
    v2.params.insert("GP.CutSpeed".into(), json!(135.0));
    v2.note = "tuned".into();
    assert_eq!(store.save(&v2, false).unwrap(), 2);

    let hist = store.history("s235_3mm_n2").unwrap();
    assert_eq!(hist.len(), 2);

    let diff = store.diff_factory("s235_3mm_n2").unwrap();
    assert_eq!(diff.changed.len(), 1);
    assert_eq!(diff.changed[0].key, "GP.CutSpeed");

    let reverted = store.revert("s235_3mm_n2", 1).unwrap();
    assert_eq!(reverted.params["GP.CutSpeed"], json!(120.0));

    let mut layer = LayerParams::new(1);
    apply_to_layer(&reverted, &mut layer);
    assert!((layer.speed - 120.0).abs() < 1e-9);
    assert_eq!(store.find_by_key(&key).unwrap().unwrap().id, "s235_3mm_n2");
}

#[test]
fn inheritance_resolves_four_levels_recipe_layer_part_contour() {
    let r = json!(100.0);
    let l = json!(90.0);
    let p = json!(80.0);
    let c = json!(70.0);

    let f0 = resolve_field("speed", Some(&r), None, None, None).unwrap();
    assert_eq!(f0.origin, ValueOrigin::Recipe);
    assert_eq!(f0.overridden_from, None);

    let f1 = resolve_field("speed", Some(&r), Some(&l), None, None).unwrap();
    assert_eq!(f1.origin, ValueOrigin::Layer);
    assert_eq!(f1.overridden_from, Some(ValueOrigin::Recipe));

    let f2 = resolve_field("speed", Some(&r), Some(&l), Some(&p), None).unwrap();
    assert_eq!(f2.origin, ValueOrigin::Part);
    assert_eq!(f2.value, p);

    let f3 = resolve_field("speed", Some(&r), Some(&l), Some(&p), Some(&c)).unwrap();
    assert_eq!(f3.origin, ValueOrigin::Contour);
    assert_eq!(f3.value, c);
}

#[test]
fn units_match_all_32_fixture_roundtrips_and_expression_parsing() {
    let parsed: Value = serde_json::from_slice(&catalog_json()).unwrap();
    let roundtrips = parsed["units"]["roundtrips"].as_array().unwrap();
    assert_eq!(roundtrips.len(), 32);

    for rt in roundtrips {
        let v = rt["v"]["v"].as_f64().unwrap();
        let src = rt["src"].as_str().unwrap();
        let dst = rt["dst"].as_str().unwrap();
        let fwd = Units::convert(v, src, dst).unwrap();
        let rev = Units::convert(fwd, dst, src).unwrap();
        assert!(
            (rev - v).abs() <= 1e-11,
            "{v} {src}->{dst}->{src} drifted to {rev}"
        );
    }

    let imp = Units::imperial();
    assert!((imp.parse("1/8\"", QuantityKind::Length).unwrap() - 3.175).abs() < 1e-9);
    assert!((imp.parse("2'6\"", QuantityKind::Length).unwrap() - 762.0).abs() < 1e-9);
    assert!((imp.parse("2' 6 1/2\"", QuantityKind::Length).unwrap() - 774.7).abs() < 1e-9);
    let met_de = Units::metric().with_decimal_point(',');
    assert!((met_de.parse("3,2 mm", QuantityKind::Length).unwrap() - 3.2).abs() < 1e-9);
    assert_eq!(
        Units {
            system: UnitSystem::Imperial,
            ..Units::imperial()
        }
        .suffix(QuantityKind::Length),
        "in"
    );
}

#[test]
fn user_modes_enforce_200k_pbkdf2_pins_and_command_gates() {
    assert_eq!(PBKDF2_ITERATIONS, 200_000);
    let salt = [0x11u8; 16];
    let h = hash_pin("2468", Some(&salt), PBKDF2_ITERATIONS);
    assert!(h.starts_with("pbkdf2-sha256$200000$"));
    assert!(verify_pin("2468", &h).unwrap());
    assert!(!verify_pin("0000", &h).unwrap());

    let mut svc = UserModeService::new(UserMode::Operator, h.clone(), h);
    assert!(matches!(
        svc.switch_to(UserMode::Engineer, None),
        Err(PinError::PinRequired(UserMode::Engineer))
    ));
    assert!(matches!(
        svc.switch_to(UserMode::Engineer, Some("9999")),
        Err(PinError::IncorrectPin(UserMode::Engineer))
    ));
    svc.switch_to(UserMode::Engineer, Some("2468")).unwrap();
    assert_eq!(svc.mode(), UserMode::Engineer);
    assert!(!svc.allows_command("hw.upgrade", None));
    assert!(svc.allows_command("run.start", None));
    // Stepping down never asks for a PIN.
    svc.switch_to(UserMode::Operator, None).unwrap();
    assert_eq!(svc.mode(), UserMode::Operator);
    assert_eq!(
        UserModeService::startup_mode(UserMode::Service, true, true),
        UserMode::Operator
    );
}

#[test]
fn job_queue_chains_keep_armed_then_disarms_on_final_sheet() {
    let mut q = JobQueue::new();
    q.set_auto_chain_armed(true);
    let e1 = QueueEntry {
        id: "q1".into(),
        name: "sheet_job".into(),
        file_path: "a.rsz".into(),
        material: "S235".into(),
        thickness_mm: 3.0,
        sheets_total: 2,
        sheets_done: 0,
        auto_advance: true,
        status: QueueStatus::Pending,
    };
    q.enqueue(e1);
    let s1 = q.start_next().unwrap();
    assert!(s1.keep_armed_after_next_job);
    assert!(!s1.disarm_now);

    let after_first = q.complete_active_sheet(true).unwrap();
    assert_eq!(after_first.next_sheet_no, Some(2));
    assert!(!after_first.disarm_now);

    let after_final = q.complete_active_sheet(true).unwrap();
    assert!(after_final.next_entry_id.is_none());
    assert!(!after_final.keep_armed_after_next_job);
    assert!(after_final.disarm_now);
}

#[test]
fn material_gate_blocks_mismatch_and_audits_override() {
    let mut gate = MaterialGate::default();
    let recipe = TechnologyKey {
        material: "S235".into(),
        thickness_mm: 3.0,
        gas: "N2".into(),
        nozzle: "D1.5".into(),
        power_w: 3000,
    };
    let ok_sheet = SheetInfo {
        material: "S235".into(),
        thickness_mm: 3.02,
        width_mm: 1500.0,
        height_mm: 3000.0,
    };
    assert_eq!(gate.check(&ok_sheet, &recipe), MaterialCheckResult::Matched);

    let bad_sheet = SheetInfo {
        material: "304".into(),
        thickness_mm: 6.0,
        width_mm: 1500.0,
        height_mm: 3000.0,
    };
    assert!(matches!(
        gate.check(&bad_sheet, &recipe),
        MaterialCheckResult::Mismatch { .. }
    ));
    assert!(gate.apply_override(&bad_sheet, &recipe, "op1", "").is_err());
    let ov = gate
        .apply_override(&bad_sheet, &recipe, "op1", "test coupon verified")
        .unwrap();
    assert_eq!(ov.operator, "op1");
    assert_eq!(gate.overrides().len(), 1);
}

#[test]
fn repair_analyzer_detects_open_contour_and_duplicate() {
    let open = Contour::new(
        vec![
            Segment::Line(Line::new(Point::new(0.0, 0.0), Point::new(10.0, 0.0))),
            Segment::Line(Line::new(Point::new(10.0, 0.0), Point::new(10.0, 10.0))),
            Segment::Line(Line::new(Point::new(10.0, 10.0), Point::new(0.0, 0.2))),
        ],
        false,
    );
    let sq = rect_contour(20.0, 0.0, 40.0, 20.0);
    let mut doc = Document::new(
        vec![Part::new("p", vec![open, sq.clone(), sq], Craft::default())],
        IndexMap::new(),
    );
    let opts = RepairOptions::default();
    let report = analyze(&doc, &opts);
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.kind == FindingKind::OpenContour)
    );
    assert!(
        report
            .findings
            .iter()
            .any(|f| f.kind == FindingKind::Duplicate)
    );

    let fixed = repair(&mut doc, &opts);
    assert!(fixed.fixed_count >= 2);
}

#[test]
fn procedures_abort_calls_safe_halt_and_practice_requires_simulator() {
    let mut rig = SimDryRunRig::default();
    let mut proc = Procedure::new(
        "edge",
        "Edge Seek",
        vec![ProcedureStep {
            id: "s1".into(),
            title: "Move".into(),
            text: "Move to sheet corner".into(),
            kind: StepKind::Action,
            auto_advance: false,
            requires_armed: false,
        }],
    );
    proc.start().unwrap();
    proc.abort("operator cancel", &mut rig);
    assert_eq!(proc.state, ProcedureState::Aborted);
    assert_eq!(rig.safe_halt_calls.len(), 1);

    let lessons = default_lessons();
    assert_eq!(lessons.len(), 6);
    let mut practice = PracticeService::new();
    assert!(matches!(
        practice.start_lesson(PracticeLessonId::FirstCut, false),
        Err(PracticeError::SimulatorRequired)
    ));
}

#[test]
fn orders_csv_and_intake_approval_gate_work() {
    let csv_bytes = format!(
        "{}bracket.dxf,10,S235,3.0,Acme,PO-1,2026-12-31,1,notes,nested\n",
        template_csv()
    );
    let parsed = parse_parts_csv(csv_bytes.as_bytes()).unwrap();
    assert_eq!(parsed.lines.len(), 1);
    assert!(parsed.errors.is_empty());
    let mut book = OrderBook::new();
    let id = book.add(parsed.lines[0].clone());
    assert!(!id.is_empty());
    assert_eq!(book.group_by_material_thickness().len(), 1);

    let mut intake = IntakeStore::new();
    let iid = intake.submit("part.dxf", "api", b"DXF").unwrap();
    assert_eq!(intake.pending_count(), 1);
    let approved = intake.approve(&iid, "alice").unwrap();
    assert_eq!(approved.status, IntakeStatus::Approved);
}

#[test]
fn production_start_guard_blocks_over_production() {
    let mut prod = ProductionService::new();
    prod.register_order(ProductionOrder {
        id: "wo1".into(),
        name: "Bracket run".into(),
        planned_qty: 2,
        completed_qty: 2,
        allow_overrun: false,
    });
    assert!(matches!(
        prod.can_start("wo1"),
        Err(StartGuardError::PlannedQuantityReached { .. })
    ));
}

#[test]
fn costing_and_part_in_part_recognition_work() {
    let cost = estimate_cost(
        &CostInput {
            total_time_s: 360.0,
            cut_time_s: 300.0,
            cut_length_m: 12.0,
            rapid_length_m: 4.0,
            pierces: 15,
            sheet_area_m2: 1.5,
        },
        &CostRates::default(),
    );
    assert!(cost.total > 0.0);

    let outer = rect_contour(0.0, 0.0, 100.0, 100.0);
    let hole = rect_contour(20.0, 20.0, 80.0, 80.0);
    let nested_doc = Document::new(
        vec![Part::new("ring", vec![outer, hole], Craft::default())],
        IndexMap::new(),
    );
    let sets = recognize_parts(&nested_doc, RecognitionMode::Nested);
    assert_eq!(sets.len(), 1);
    assert_eq!(sets[0].hole_contour_indices.len(), 1);
}

#[test]
fn command_registry_rejects_duplicates_and_caps_workspaces_at_six() {
    let mut cmds = CommandRegistry::new();
    let spec = CommandSpec {
        id: "file.open".into(),
        label: "Open drawing".into(),
        owner: "core".into(),
        min_mode: UserMode::Operator,
        workspace: "design".into(),
        shortcut: "Ctrl+O".into(),
        checkable: false,
        takes_arg: false,
    };
    cmds.register(spec.clone()).unwrap();
    assert!(matches!(
        cmds.register(spec),
        Err(CommandError::DuplicateId(_))
    ));
    assert_eq!(
        search_commands(&cmds, "open", UserMode::Operator, 5).len(),
        1
    );

    let mut ws = WorkspaceRegistry::new();
    for i in 0..MAX_WORKSPACES {
        ws.register(WorkspaceSlot {
            id: format!("ws_{i}"),
            title: format!("WS {i}"),
            order: i as u32,
            min_mode: UserMode::Operator,
            exclusive_mode: i == 3,
            description: String::new(),
        })
        .unwrap();
    }
    assert!(
        ws.register(WorkspaceSlot {
            id: "overflow".into(),
            title: "Overflow".into(),
            order: 99,
            min_mode: UserMode::Operator,
            exclusive_mode: false,
            description: String::new(),
        })
        .is_err()
    );
}
