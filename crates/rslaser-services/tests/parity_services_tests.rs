//! Comprehensive parity integration tests for `rslaser-services` across Domains 3, 4, and 5.

use indexmap::IndexMap;
use rslaser_model::{Arc, Contour, Craft, Document, LayerParams, Line, Part, Point, Segment};
use rslaser_services::alarm_history::{AlarmHistory, AlarmHistoryEntry};
use rslaser_services::config::{AppSettings, ConfigService};
use rslaser_services::costing::{CostRates, compute_document_cost_card, orifice_flow_l_min};
use rslaser_services::inheritance::{
    ValueOrigin, clear_part_override, effective_param, is_layer_outdated, reset_layer_overrides,
    set_layer_override, set_part_override, update_layer_from_store,
};
use rslaser_services::intake::IntakeStore;
use rslaser_services::material_check::{LoadSheetCardData, MaterialGate, SheetInfo};
use rslaser_services::nesting::{NestRunHistory, NestRunSummary, NestService};
use rslaser_services::orders::{OrderBook, nest_parts_for_orders, parse_parts_csv_bytes};
use rslaser_services::parts::{RecognitionMode, document_to_nest_parts, recognize_parts};
use rslaser_services::practice::{
    PracticeError, PracticeLessonId, PracticeService, is_practice_document, practice_document,
};
use rslaser_services::procedures::{ProcedureState, SimDryRunRig, all_procedures};
use rslaser_services::queue::{JobQueue, QueueEntry, QueueStatus};
use rslaser_services::remnants::{RemnantLibrary, RemnantStatus};
use rslaser_services::repair::{RepairOptions, repair};
use rslaser_services::technology::{
    EXAMPLE_NOTE, Technology, TechnologyKey, TechnologyStore, apply_to_layer, diff_recipes,
    validate_param,
};
use rslaser_services::thickness::{
    DEFAULT_PCT, MAX_PCT, MIN_MM, nearest_thickness, same_thickness,
};
use serde_json::json;
use std::f64::consts::PI;
use tempfile::tempdir;

fn rect_contour(x0: f64, y0: f64, w: f64, h: f64) -> Contour {
    let pts = [
        Point::new(x0, y0),
        Point::new(x0 + w, y0),
        Point::new(x0 + w, y0 + h),
        Point::new(x0, y0 + h),
    ];
    Contour::new(
        (0..4)
            .map(|i| Segment::Line(Line::new(pts[i], pts[(i + 1) % 4])))
            .collect(),
        true,
    )
}

fn make_tech(id: &str, mat: &str, thk: f64, speed: f64) -> Technology {
    let mut params = IndexMap::new();
    params.insert("GP.CutSpeed".to_string(), json!(speed));
    params.insert("GP.CutPower".to_string(), json!(100));
    params.insert("GP.CutPeakCurrent".to_string(), json!(90));
    params.insert("GP.CutFreq".to_string(), json!(5000));
    params.insert("GP.CutGasType".to_string(), json!(2));
    params.insert("GP.CutAirPressure".to_string(), json!(12.0));
    params.insert("GP.CutHeight".to_string(), json!(0.8));
    params.insert("GP.ManuType".to_string(), json!(2));
    Technology {
        id: id.to_string(),
        version: 1,
        key: TechnologyKey {
            material: mat.to_string(),
            thickness_mm: thk,
            gas: "N2".to_string(),
            nozzle: "1.5 single".to_string(),
            power_w: 1500,
        },
        params,
        craft_defaults: IndexMap::new(),
        note: "test".to_string(),
        is_example: false,
        verified: false,
        author: "tester".to_string(),
        timestamp_s: 1.0,
    }
}

#[test]
fn thickness_constants_and_matching_match_python_spec() {
    assert_eq!(DEFAULT_PCT, 3.0);
    assert_eq!(MAX_PCT, 10.0);
    assert_eq!(MIN_MM, 0.01);
    assert!(same_thickness(3.04, 3.0, Some(DEFAULT_PCT)));
    assert!(!same_thickness(3.175, 3.0, Some(DEFAULT_PCT)));
    let cands = [1.5, 3.0, 3.04, 6.0];
    let nearest = nearest_thickness(3.03, &cands, |v| *v, Some(DEFAULT_PCT));
    assert_eq!(nearest, vec![&3.04]);
}

#[test]
fn technology_11_layer_xml_dedup_rename_diff_revert_and_manu_types() {
    let dir = tempdir().unwrap();
    // Validate GP.ManuType 0..=7
    for manu in 0..=7 {
        assert!(validate_param("GP.ManuType", &json!(manu), true).is_ok());
    }

    // Seeded 9 canonical recipes once per DB
    let mut store = TechnologyStore::open_for_profile(dir.path(), "fscut-main").unwrap();
    let list = store.list().unwrap();
    assert_eq!(list.len(), 9);
    for r in &list {
        assert!(r.is_example);
        assert_eq!(r.note, EXAMPLE_NOTE);
    }
    assert_eq!(store.metadata("7").unwrap().unwrap().1, Some(2.67)); // Aluminium AlMg3

    // Version dedup
    let mut custom = make_tech("cu_2mm", "Copper Cu-ETP", 2.0, 45.0);
    assert_eq!(store.save(&custom, true).unwrap(), 1);
    custom.params.insert("GP.CutSpeed".into(), json!(60.0));
    assert_eq!(store.save(&custom, false).unwrap(), 2);
    assert_eq!(store.save(&custom, false).unwrap(), 2);
    assert_eq!(store.list_versions("cu_2mm").unwrap().len(), 2);
    let prev_diff = store.diff_against_previous("cu_2mm").unwrap();
    assert_eq!(prev_diff.changed.len(), 1);

    // Rename keeps ID intact
    let renamed = store
        .rename_recipe(
            "cu_2mm",
            "Copper Cu-ETP Hard",
            2.5,
            "O2",
            "1.2 double",
            3000,
        )
        .unwrap();
    assert_eq!(renamed.id, "cu_2mm");
    assert_eq!(renamed.key.material, "Copper Cu-ETP Hard");
    assert_eq!(renamed.key.thickness_mm, 2.5);
    assert_eq!(
        store.get("cu_2mm").unwrap().unwrap().key.nozzle,
        "1.2 double"
    );

    // Diff recipes & revert
    let a = store.get_version("cu_2mm", 1).unwrap().unwrap();
    let b = store.get_version("cu_2mm", 2).unwrap().unwrap();
    assert!(!diff_recipes(&a, &b).changed.is_empty());
    let rev = store.revert_to_version("cu_2mm", 1).unwrap();
    assert_eq!(rev.params["GP.CutSpeed"], json!(45.0));

    // Reject invalid JSON format
    assert!(
        store
            .import_json(r#"{"format":"wrong/9","technologies":[]}"#)
            .is_err()
    );

    // Multi-layer 11-layer LayerPara.xml round-trip
    let mut xml_src = TechnologyStore::open_in_memory().unwrap();
    let mut ids = Vec::new();
    for layer in 0..11 {
        let id = format!("layer_{layer}");
        let t = make_tech(
            &id,
            &format!("Steel_{layer}"),
            1.0 + layer as f64,
            20.0 + layer as f64 * 4.0,
        );
        xml_src.save(&t, true).unwrap();
        ids.push(id);
    }
    let xml_path = dir.path().join("LayerPara.xml");
    xml_src.export_layer_xml(&ids, &xml_path).unwrap();

    let mut xml_dst = TechnologyStore::open_in_memory().unwrap();
    let imported = xml_dst
        .import_layer_xml(
            &xml_path,
            &TechnologyKey {
                material: "Steel".into(),
                thickness_mm: 1.0,
                gas: "N2".into(),
                nozzle: "1.5 single".into(),
                power_w: 1500,
            },
        )
        .unwrap();
    assert_eq!(imported, 11);
    assert_eq!(xml_dst.list().unwrap().len(), 11);
}

#[test]
fn inheritance_apply_clears_stale_fields_and_costing_computes_dynamic_18_rows() {
    let dir = tempdir().unwrap();
    let mut store = TechnologyStore::open_for_profile(dir.path(), "bench").unwrap();
    let rec1 = store.get("1").unwrap().unwrap();

    let mut layer = LayerParams::new(0);
    layer.extra.insert("placeholder".into(), json!(true));
    layer
        .extra
        .insert("values".into(), json!({"GP.CutSpeed": 999.0}));
    layer.extra.insert("gp".into(), json!({"GP.Note": "old"}));
    apply_to_layer(&rec1, &mut layer);
    assert!(!layer.extra.contains_key("placeholder"));
    assert!(!layer.extra.contains_key("values"));
    assert!(!layer.extra.contains_key("gp"));
    assert_eq!(layer.extra["technology"]["is_example"], json!(true));
    assert_eq!(layer.extra["technology"]["density_g_cm3"], json!(7.85));

    // Update recipe in store and check outdated detection + reset
    let mut v2 = rec1.clone();
    v2.params.insert("GP.CutSpeed".into(), json!(120.0));
    store.save(&v2, false).unwrap();
    assert_eq!(is_layer_outdated(&layer, &store), Some((1, 2)));
    assert_eq!(
        update_layer_from_store(&mut layer, &store).unwrap(),
        Some((1, 2))
    );
    assert!((layer.speed - 120.0).abs() < 1e-9);

    set_layer_override(&mut layer, "GP.CutSpeed", json!(85.0));
    let mut part = Part::new(
        "Plate",
        vec![
            rect_contour(0.0, 0.0, 1000.0, 500.0),
            rect_contour(80.0, 80.0, 40.0, 40.0),
        ],
        Craft::default(),
    );
    part.layer = Some(0);
    set_part_override(&mut part, "GP.CutSpeed", json!(55.0));
    let mut layers = IndexMap::new();
    layers.insert(0, layer);
    let mut doc = Document::new(vec![part], layers);
    let eff = effective_param(
        &doc,
        Some(&store),
        0,
        Some(&doc.parts[0]),
        None,
        "GP.CutSpeed",
    )
    .unwrap();
    assert_eq!(eff.source, ValueOrigin::Part);
    assert_eq!(eff.value, json!(55.0));

    clear_part_override(&mut doc.parts[0], "GP.CutSpeed");
    let eff2 = effective_param(
        &doc,
        Some(&store),
        0,
        Some(&doc.parts[0]),
        None,
        "GP.CutSpeed",
    )
    .unwrap();
    assert_eq!(eff2.source, ValueOrigin::Layer);
    assert_eq!(eff2.value, json!(85.0));

    reset_layer_overrides(doc.layers.get_mut(&0).unwrap(), Some(&store));
    let eff3 = effective_param(
        &doc,
        Some(&store),
        0,
        Some(&doc.parts[0]),
        None,
        "GP.CutSpeed",
    )
    .unwrap();
    assert_eq!(eff3.source, ValueOrigin::Recipe);
    assert_eq!(eff3.value, json!(120.0));

    // Cost card checks
    let empty_cc =
        compute_document_cost_card(&Document::default(), Some(&store), &CostRates::default());
    assert_eq!(empty_cc.rows.len(), 18);
    assert_eq!(empty_cc.total_cost, 0.0);

    let loaded_cc = compute_document_cost_card(&doc, Some(&store), &CostRates::default());
    assert_eq!(loaded_cc.rows.len(), 18);
    assert_eq!(loaded_cc.pierce_count, 2);
    assert!(loaded_cc.cut_length_mm > 3000.0);
    assert!(loaded_cc.net_mass_kg > 0.0);
    assert!(loaded_cc.total_cost > 0.0);
    assert!(orifice_flow_l_min(10.0, 1.5, "N2", 0.8) > 0.0);
}

#[test]
fn repair_parts_orders_intake_queue_remnants_and_material_gate_end_to_end() {
    let dir = tempdir().unwrap();

    // Repair micro-gap lines -> 1 closed 4-segment contour
    let segs = [
        Line::new(Point::new(0.0, 0.0), Point::new(99.97, 0.0)),
        Line::new(Point::new(100.0, 0.0), Point::new(100.0, 59.97)),
        Line::new(Point::new(100.0, 60.0), Point::new(0.03, 60.0)),
        Line::new(Point::new(0.0, 60.0), Point::new(0.0, 0.03)),
    ];
    let mut open_doc = Document::new(
        segs.iter()
            .enumerate()
            .map(|(i, l)| {
                Part::new(
                    format!("L{i}"),
                    vec![Contour::new(vec![Segment::Line(*l)], false)],
                    Craft::default(),
                )
            })
            .collect(),
        IndexMap::new(),
    );
    let rep = repair(&mut open_doc, &RepairOptions::default());
    assert!(rep.fixed_count >= 4);
    assert_eq!(open_doc.parts.len(), 1);
    assert_eq!(open_doc.parts[0].contours.len(), 1);
    assert!(open_doc.parts[0].contours[0].closed);
    assert_eq!(open_doc.parts[0].contours[0].segments.len(), 4);

    // Gear ring concentric circles -> 1 Part with 2 contours
    let gear_doc = Document::new(
        vec![
            Part::new(
                "outer",
                vec![Contour::new(
                    vec![Segment::Arc(Arc::from_center_radius_angles(
                        Point::new(50.0, 50.0),
                        60.0,
                        0.0,
                        2.0 * PI,
                    ))],
                    true,
                )],
                Craft::default(),
            ),
            Part::new(
                "inner",
                vec![Contour::new(
                    vec![Segment::Arc(Arc::from_center_radius_angles(
                        Point::new(50.0, 50.0),
                        25.0,
                        0.0,
                        2.0 * PI,
                    ))],
                    true,
                )],
                Craft::default(),
            ),
        ],
        IndexMap::new(),
    );
    assert_eq!(recognize_parts(&gear_doc, RecognitionMode::Nested).len(), 1);
    let specs = document_to_nest_parts(&gear_doc, None);
    assert_eq!(specs.len(), 1);
    assert_eq!(specs[0].parts[0].contours.len(), 2);

    // Orders CSV -> OrderBook -> nest_parts_for_orders
    let mut csv_bytes = vec![0xEF, 0xBB, 0xBF];
    csv_bytes.extend_from_slice(
        "Datei;Menge;Werkstoff;Stärke;Kunde;Auftrag;Termin;Prio\n\
gear.dxf;5;SS304;3,0;Firma A;AUF-900;31.12.2026;urgent\n"
            .as_bytes(),
    );
    let parsed = parse_parts_csv_bytes(&csv_bytes).unwrap();
    assert!(parsed.errors.is_empty());
    let mut book = OrderBook::open_for_data_dir(dir.path()).unwrap();
    book.add(parsed.lines[0].clone());
    book.save().unwrap();
    let (order_specs, probs) = nest_parts_for_orders(book.lines(), |_| Ok(gear_doc.clone()));
    assert!(probs.is_empty());
    assert_eq!(order_specs[0].quantity, 5);
    assert_eq!(
        order_specs[0].parts[0].extra["order"]["order_ref"],
        json!("AUF-900")
    );

    // Intake -> Queue persistence & deduplication
    let mut intake = IntakeStore::open(dir.path()).unwrap();
    let iid = intake.submit("job.dxf", "api", b"DXF").unwrap();
    let mut queue = JobQueue::open(dir.path()).unwrap();
    let q_entry = intake.approve_to_queue(&iid, &mut queue, "op1").unwrap();
    assert_eq!(q_entry.status, QueueStatus::Pending);
    assert!(!q_entry.auto_advance);

    queue.enqueue_deduplicated(
        QueueEntry::new_pending("S", "x.chf", "SS304", 3.0, 1),
        Some("sig1"),
    );
    queue.enqueue_deduplicated(
        QueueEntry::new_pending("S", "y.chf", "SS304", 3.0, 1),
        Some("sig1"),
    );
    assert_eq!(queue.entries().iter().filter(|e| e.name == "S").count(), 1);

    // Remnants lifecycle
    let mut rems = RemnantLibrary::open(dir.path()).unwrap();
    let cap = rems.capture_from_nested_sheet(
        600.0,
        400.0,
        &[(0.0, 0.0, 200.0, 200.0)],
        "SS304",
        3.0,
        3.0,
        50.0,
        40_000.0,
        "job1",
    );
    assert_eq!(cap[0].id, "R-0001");
    let sheet_spec = cap[0].to_nest_sheet(1);
    assert!(sheet_spec.boundary.is_some());
    rems.reserve("R-0001", "q1").unwrap();
    assert_eq!(rems.get("R-0001").unwrap().status, RemnantStatus::Reserved);
    rems.release("R-0001").unwrap();
    rems.mark_used("R-0001", "q1").unwrap();
    assert_eq!(rems.get("R-0001").unwrap().status, RemnantStatus::Used);

    // MaterialGate & LoadSheetCardData
    let mut mat_doc = gear_doc.clone();
    mat_doc.extra.insert("material".into(), json!("SS304"));
    mat_doc.extra.insert("thickness_mm".into(), json!(3.0));
    let card = LoadSheetCardData::from_document(&mat_doc, None);
    assert_eq!(card.material, "SS304");
    let mut gate = MaterialGate::default();
    assert!(
        gate.verify_before_armed_start(&mat_doc, None, 10.0)
            .is_err()
    );
    gate.confirm_loaded_sheet(SheetInfo {
        material: "SS304".into(),
        thickness_mm: 3.0,
        width_mm: 120.0,
        height_mm: 120.0,
    });
    assert!(gate.verify_before_armed_start(&mat_doc, None, 10.0).is_ok());

    // NestService async + history
    let mut ns: NestService<u32> = NestService::new();
    assert!(ns.start_async(|_, prog| {
        prog(0.5, "half");
        Ok(7)
    }));
    assert_eq!(ns.wait(), Some(Ok(7)));
    let mut hist = NestRunHistory::new();
    hist.record(NestRunSummary {
        sheets: 1,
        utilisation: 0.72,
        unplaced: 0,
        ..Default::default()
    });
    assert_eq!(hist.best().unwrap().utilisation, 0.72);
}

#[test]
fn config_toml_alarm_jsonl_procedures_and_practice_document_work() {
    let dir = tempdir().unwrap();

    // AppSettings TOML persistence
    let mut settings = AppSettings::default();
    settings.shell.theme = "light".to_string();
    settings.units.speed = "mm/min".to_string();
    settings.machine.active_profile_id = "grbl-bench".to_string();
    settings.save_to_data_dir(dir.path()).unwrap();
    let (loaded, path) = AppSettings::load_from_data_dir(dir.path()).unwrap();
    assert!(path.ends_with("config.toml"));
    assert_eq!(loaded, settings);

    // ConfigService JSON fallback + TOML save/load
    let raw = std::fs::read("../../test-fixtures/ui_services_catalog.json").unwrap();
    let mut cfg = ConfigService::load_catalog_json(&raw).unwrap();
    cfg.set("A0.AxisIndex", json!(1)).unwrap();
    cfg.save_to_data_dir(dir.path()).unwrap();
    let mut cfg2 = ConfigService::load_catalog_json(&raw).unwrap();
    cfg2.load_from_data_dir(dir.path()).unwrap();
    assert_eq!(cfg2.get("A0.AxisIndex"), Some(&json!(1)));

    // AlarmHistory JSONL persistence + ledger alarms.jsonl merging
    let mut ah = AlarmHistory::open_for_data_dir(dir.path(), 100).unwrap();
    let e = AlarmHistoryEntry {
        id: "a1".into(),
        code: 401,
        kind: "follower".into(),
        message: "Height alarm".into(),
        raised_at_s: 1_700_000_000.0,
        cleared_at_s: None,
        acknowledged: false,
    };
    ah.record(e.clone());
    assert_eq!(ah.active().len(), 1);
    AlarmHistory::append_ledger_alarm(
        dir.path(),
        &AlarmHistoryEntry {
            id: "a2".into(),
            code: 302,
            kind: "chiller".into(),
            message: "Chiller flow low".into(),
            raised_at_s: 1_700_000_100.0,
            cleared_at_s: Some(1_700_000_142.0),
            acknowledged: true,
        },
    )
    .unwrap();
    let ah2 = AlarmHistory::open_for_data_dir(dir.path(), 100).unwrap();
    assert_eq!(ah2.entries().len(), 2);

    // Procedures
    let procs = all_procedures();
    assert_eq!(procs.len(), 6);
    let mut p = procs[0].clone();
    let mut rig = SimDryRunRig::default();
    p.start().unwrap();
    let _ = p.execute_current_step(&mut rig).unwrap();
    assert!(p.back());
    p.abort("stop", &mut rig);
    assert_eq!(p.state, ProcedureState::Aborted);
    assert_eq!(rig.safe_halt_calls.len(), 1);

    // Practice
    let pdoc = practice_document();
    assert!(is_practice_document(&pdoc));
    assert_eq!(pdoc.parts.len(), 3);
    let mut psvc = PracticeService::new();
    assert!(matches!(
        psvc.start_lesson(PracticeLessonId::FirstCut, false),
        Err(PracticeError::SimulatorRequired)
    ));
    assert!(psvc.start_lesson(PracticeLessonId::FirstCut, true).is_ok());
    assert_eq!(psvc.complete_active(12.5), Some(PracticeLessonId::FirstCut));
    assert!(psvc.progress()["first_cut"].passed);
}
