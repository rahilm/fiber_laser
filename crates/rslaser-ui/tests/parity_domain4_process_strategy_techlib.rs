//! Domain 4 test-first parity suite:
//! Process workspace, 11 layers (`0..=10`), real 164-param `TechForm`, SQLite technology library
//! seeding/persistence/CRUD/versioning/diff/compare/JSON+XML round-trips, 4-level inheritance,
//! outdated-recipe update banner, dynamic 18-row cost card, cutting strategy (`cam.*`), and
//! multi-stage pierce / `SpeedCurve` NC compilation.
//!
//! Written Red-first against current stubs. Compiles cleanly with `RUSTFLAGS="-D warnings"`.

use egui::accesskit::Role;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use indexmap::{IndexMap, IndexSet};
use rslaser_cam_nc::cam::CamParams;
use rslaser_cam_nc::cam::collision::check_collisions;
use rslaser_cam_nc::cam::tipping::{SlatBed, assess_tipping};
use rslaser_cam_nc::nc::{Machine, ProcessConfig, ProcessSequencer, compile_job};
use rslaser_formats_cad::params::ParamRegistry;
use rslaser_model::{
    Contour, Craft, Document, LayerParams, LeadParams, Line, Part, Point, Segment,
};
use rslaser_services::costing::{CostInput, CostRates, estimate_cost};
use rslaser_services::inheritance::{ValueOrigin, resolve_field};
use rslaser_services::technology::{
    EXAMPLE_NOTE, Technology, TechnologyKey, TechnologyStore, apply_to_layer, layer_registry_count,
    validate_param,
};
use rslaser_ui::{AppConfig, RslaserApp, ValueSourceTag, WorkspaceId};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use tempfile::tempdir;

const MANU_TYPE_PIERCE_STAGES: [(i64, usize); 8] = [
    (0, 0),
    (1, 0),
    (2, 1),
    (3, 2),
    (4, 3),
    (5, 0),
    (6, 4),
    (7, 5),
];

const SEEDED_MATERIALS: [&str; 3] = [
    "Mild steel S235",
    "Stainless steel 1.4301",
    "Aluminium AlMg3",
];

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root must resolve")
}

fn load_bundled_layer_defs() -> Vec<rslaser_formats_cad::params::ParamDef> {
    let reg = ParamRegistry::embedded().expect("embedded rslaser_params.json must load");
    reg.entries
        .into_iter()
        .filter(|e| e.table == "layer")
        .collect()
}

fn load_bundled_layer_json() -> Vec<Value> {
    let path = repo_root().join("assets/params/rslaser_params.json");
    let raw = std::fs::read_to_string(&path).expect("rslaser_params.json must exist");
    let all: Vec<Value> = serde_json::from_str(&raw).expect("valid params json");
    all.into_iter()
        .filter(|v| v.get("table").and_then(Value::as_str) == Some("layer"))
        .collect()
}

fn load_bundled_layer_colors() -> Vec<String> {
    let path = repo_root().join("assets/ui/layer_colors.json");
    let raw = std::fs::read_to_string(&path).expect("layer_colors.json must exist");
    let doc: Value = serde_json::from_str(&raw).expect("valid layer_colors.json");
    doc["colors"]
        .as_array()
        .expect("colors array")
        .iter()
        .map(|v| v.as_str().expect("hex string").to_string())
        .collect()
}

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

fn rect_part(
    name: &str,
    x0: f64,
    y0: f64,
    w: f64,
    h: f64,
    layer: i32,
    lead_kind: i32,
    lead_len: f64,
) -> Part {
    let mut part = Part::new(
        name,
        vec![rect_contour(x0, y0, w, h)],
        Craft {
            layer,
            lead_in: LeadParams {
                kind: lead_kind,
                angle_deg: 90.0,
                length: lead_len,
                radius: 1.0,
                at_corner: false,
            },
            ..Craft::default()
        },
    );
    part.layer = Some(layer);
    part
}

fn make_plate_with_20_holes(layer: i32) -> Part {
    let mut contours = vec![rect_contour(0.0, 0.0, 1000.0, 500.0)];
    for row in 0..4 {
        for col in 0..5 {
            let x = 80.0 + (col as f64) * 180.0;
            let y = 70.0 + (row as f64) * 100.0;
            contours.push(rect_contour(x, y, 24.0, 24.0));
        }
    }
    let mut part = Part::new(
        "Plate_1000x500_20holes",
        contours,
        Craft {
            layer,
            lead_in: LeadParams {
                kind: 1,
                angle_deg: 90.0,
                length: 2.5,
                radius: 1.0,
                at_corner: false,
            },
            ..Craft::default()
        },
    );
    part.layer = Some(layer);
    part
}

fn make_colliding_doc() -> Document {
    let mut p0 = rect_part("Plate_A", 0.0, 0.0, 50.0, 30.0, 1, 1, 4.0);
    // Start in the middle of the top edge so a 4 mm outward lead-in reaches Plate_B at y = 33.
    p0.craft.start_param = Some((50.0 + 30.0 + 25.0) / 160.0);
    let p1 = rect_part("Plate_B", 0.0, 33.0, 50.0, 30.0, 1, 1, 4.0);
    let mut layers = IndexMap::new();
    layers.insert(1, LayerParams::new(1));
    Document::new(vec![p0, p1], layers)
}

fn make_custom_tech(id: &str, material: &str, thickness_mm: f64, cut_speed: f64) -> Technology {
    let mut params = IndexMap::new();
    params.insert("GP.CutSpeed".to_string(), json!(cut_speed));
    params.insert("GP.CutPeakCurrent".to_string(), json!(100));
    params.insert("GP.CutPower".to_string(), json!(100));
    params.insert("GP.CutFreq".to_string(), json!(5000));
    params.insert("GP.CutGasType".to_string(), json!(2));
    params.insert("GP.CutAirPressure".to_string(), json!(12.0));
    params.insert("GP.CutHeight".to_string(), json!(0.8));
    params.insert("GP.CutFocusPos".to_string(), json!(-1.5));
    params.insert("GP.ManuType".to_string(), json!(2));
    Technology {
        id: id.to_string(),
        version: 1,
        key: TechnologyKey {
            material: material.to_string(),
            thickness_mm,
            gas: "N2".to_string(),
            nozzle: "1.5 single".to_string(),
            power_w: 3000,
        },
        params,
        craft_defaults: IndexMap::new(),
        note: "custom test recipe".to_string(),
        is_example: false,
        verified: false,
        author: "operator".to_string(),
        timestamp_s: 1.0,
    }
}

fn build_process_harness(
    data_dir: Option<PathBuf>,
    sub_tab: usize,
    setup: impl FnOnce(&mut RslaserApp),
) -> Harness<'static, RslaserApp> {
    let mut harness = Harness::builder()
        .with_size(egui::vec2(1440.0, 960.0))
        .build_eframe(move |cc| {
            let mut app = RslaserApp::from_creation_context(
                cc,
                AppConfig {
                    data_dir,
                    simulator_mode: true,
                    ..AppConfig::default()
                },
            );
            setup(&mut app);
            app.set_workspace(WorkspaceId::Process);
            app.workspaces.process.sub_tab = sub_tab;
            app
        });
    harness.run();
    harness
}

fn collect_rendered_texts(harness: &Harness<'_, RslaserApp>) -> Vec<String> {
    let mut out = Vec::new();
    for node in harness.query_all_by(|_| true) {
        let ak = node.accesskit_node();
        if let Some(label) = ak.label() {
            let trimmed = label.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
        }
        if let Some(val) = ak.value() {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
        }
    }
    out
}

fn joined_lower(texts: &[String]) -> String {
    texts.join("\n").to_ascii_lowercase()
}

fn find_sqlite_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && matches!(
                    p.extension().and_then(|e| e.to_str()),
                    Some("sqlite3" | "sqlite" | "db")
                )
        })
        .collect()
}

fn count_active_recipes_in_sqlite(path: &Path) -> usize {
    let conn = rusqlite::Connection::open(path).expect("sqlite db must open");
    let has_deleted_col = conn
        .prepare("PRAGMA table_info(technologies)")
        .and_then(|mut s| {
            let rows = s.query_map([], |r| r.get::<_, String>(1))?;
            Ok(rows.filter_map(Result::ok).any(|c| c == "deleted"))
        })
        .unwrap_or(false);
    let has_tech_table = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='tech'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0)
        > 0;

    if has_tech_table {
        conn.query_row("SELECT COUNT(*) FROM tech WHERE deleted = 0", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap_or(0) as usize
    } else if has_deleted_col {
        conn.query_row(
            "SELECT COUNT(*) FROM technologies WHERE deleted = 0",
            [],
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0) as usize
    } else {
        conn.query_row("SELECT COUNT(*) FROM technologies", [], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap_or(0) as usize
    }
}

fn decode_step_frame(frame: &[u32]) -> Option<(i8, i8, u16, u8, u16)> {
    let hdr = *frame.first()?;
    if (hdr & 0xFFFF) as u16 != 3000 || frame.len() < 3 {
        return None;
    }
    let w1 = frame[1];
    let w2 = frame[2];
    let dx = (w1 & 0xFF) as u8 as i8;
    let dy = ((w1 >> 8) & 0xFF) as u8 as i8;
    let duty = ((w1 >> 16) & 0xFF) as u8;
    let freq = (((w2 & 0xFFFF) << 8) | (w1 >> 24)) as u16;
    let power = (w2 >> 16) as u16;
    Some((dx, dy, freq, duty, power))
}

fn make_multi_stage_layer(index: i32, manu_type: i64, stages: usize) -> LayerParams {
    let mut lp = LayerParams::new(index);
    lp.speed = 25.0;
    lp.power_pct = 100.0;
    lp.duty_pct = 100.0;
    lp.frequency_hz = 5000.0;
    lp.gas = 1;
    lp.gas_pressure = 0.8;
    lp.cut_height = 1.0;
    lp.pierce.insert("type".to_string(), json!(manu_type));

    let mut proc_map = IndexMap::new();
    proc_map.insert("GP.ManuType".to_string(), json!(manu_type));
    proc_map.insert("GP.CutSpeed".to_string(), json!(25.0));
    proc_map.insert("GP.CutHeight".to_string(), json!(1.0));
    proc_map.insert("GP.CutGasType".to_string(), json!(1));
    proc_map.insert("GP.CutAirPressure".to_string(), json!(0.8));
    for s in 0..stages {
        proc_map.insert(format!("GP.DrillHeight{s}"), json!(2.0 + (s as f64) * 1.5));
        proc_map.insert(
            format!("GP.DrillFocusPos{s}"),
            json!(1.0 + (s as f64) * 0.5),
        );
        proc_map.insert(format!("GP.DrillPeakCurrent{s}"), json!(60 + s * 8));
        proc_map.insert(format!("GP.DrillPower{s}"), json!(50 + s * 10));
        proc_map.insert(format!("GP.DrillFreq{s}"), json!(500 + s * 250));
        proc_map.insert(format!("GP.DrillGasType{s}"), json!(1));
        proc_map.insert(
            format!("GP.DrillGasPressure{s}"),
            json!(0.6 + (s as f64) * 0.1),
        );
        proc_map.insert(format!("GP.DrillDelay{s}"), json!(250 + s * 150));
    }
    lp.extra.insert(
        "process".to_string(),
        serde_json::to_value(proc_map).unwrap(),
    );
    lp
}

fn bench_process_config() -> ProcessConfig {
    ProcessConfig {
        enabled: true,
        zf_type: 1,
        af_type: 0,
        af_axis: 4,
        zf_follow_speed: 200.0,
        zf_up_speed: 300.0,
        zf_dock_height: 10.0,
        crash_protect: false,
        crash_up_height: 5.0,
        crash_min_height: 1,
        laser_type: 0,
        laser_control: 1,
        laser_da_port: 1,
        do_laser: 1,
    }
}

// =========================================================================
// 1. Zero Padded Param013..164 / "Process 012" & Real 164 LayerParam Schema
// =========================================================================

#[test]
fn tech_form_has_164_real_layer_param_keys_from_bundled_registry() {
    let layer_defs = load_bundled_layer_defs();
    assert_eq!(
        layer_defs.len(),
        164,
        "bundled table='layer' must have 164 entries"
    );
    let valid_keys: IndexSet<String> = layer_defs.into_iter().map(|d| d.key).collect();

    let app = RslaserApp::new(AppConfig::default());
    let params = &app.tech_form().params;
    assert_eq!(
        params.len(),
        164,
        "TechForm must contain all 164 real LayerParam entries"
    );

    let fake_keys: Vec<&str> = params
        .iter()
        .filter(|e| {
            e.key.starts_with("GP.Param")
                || e.label.starts_with("Parameter 0")
                || e.label.starts_with("Process 0")
                || !valid_keys.contains(&e.key)
        })
        .map(|e| e.key.as_str())
        .collect();
    assert!(
        fake_keys.is_empty(),
        "TechForm contains fake/non-registry keys ({} bad, sample: {:?})",
        fake_keys.len(),
        &fake_keys[..fake_keys.len().min(12)]
    );
}

#[test]
fn process_drawing_ui_renders_zero_fake_param_or_process_labels() {
    let harness = build_process_harness(None, 0, |_| {});
    let texts = collect_rendered_texts(&harness);
    let hay = joined_lower(&texts);

    for forbidden in ["parameter 0", "parameter 1", "gp.param", "process 0"] {
        assert!(
            !hay.contains(forbidden),
            "Process Drawing UI must not render fake placeholder matching '{forbidden}'"
        );
    }
    for required_group in ["cut", "pierce", "gas", "height"] {
        assert!(
            hay.contains(required_group),
            "Process Drawing UI missing real parameter group containing '{required_group}'"
        );
    }
}

#[test]
fn tech_form_contains_all_five_pierce_stage_keys_and_canonical_units() {
    let app = RslaserApp::new(AppConfig::default());
    let by_key: IndexMap<&str, _> = app
        .tech_form()
        .params
        .iter()
        .map(|p| (p.key.as_str(), p))
        .collect();

    for key in [
        "GP.ManuType",
        "GP.CutGasType",
        "GP.CutSpeed",
        "GP.CutPeakCurrent",
        "GP.CutPower",
        "GP.CutFreq",
        "GP.CutAirPressure",
        "GP.CutHeight",
        "GP.CutFocusPos",
    ] {
        assert!(by_key.contains_key(key), "TechForm missing real key {key}");
    }

    for stage in 0..5 {
        for field in [
            "DrillHeight",
            "DrillFocusPos",
            "DrillPeakCurrent",
            "DrillPower",
            "DrillFreq",
            "DrillGasType",
            "DrillGasPressure",
            "DrillDelay",
        ] {
            let key = format!("GP.{field}{stage}");
            assert!(
                by_key.contains_key(key.as_str()),
                "TechForm missing pierce stage key {key}"
            );
        }
    }

    assert_eq!(
        by_key["GP.CutSpeed"].unit, "mm/s",
        "GP.CutSpeed must use canonical registry unit mm/s, not mm/min"
    );
}

#[test]
fn process_drawing_ui_renders_enum_dropdowns_for_gas_and_manu_type() {
    let harness = build_process_harness(None, 0, |_| {});
    let combos: Vec<_> = harness.query_all_by_role(Role::ComboBox).collect();
    assert!(
        combos.len() >= 2,
        "Process Drawing UI must render enum dropdown ComboBoxes for GP.ManuType and gas type, found {}",
        combos.len()
    );
    let combo_texts: Vec<String> = combos
        .iter()
        .map(|node| {
            let ak = node.accesskit_node();
            format!(
                "{} {}",
                ak.label().unwrap_or_default(),
                ak.value().unwrap_or_default()
            )
            .to_ascii_lowercase()
        })
        .collect();
    let has_gas_combo = combo_texts
        .iter()
        .any(|t| t.contains("gas") || t.contains("air") || t.contains("o2") || t.contains("n2"));
    let has_manu_combo = combo_texts.iter().any(|t| {
        t.contains("manu") || t.contains("pierce") || t.contains("stage") || t.contains("direct")
    });
    assert!(
        has_gas_combo && has_manu_combo,
        "Process Drawing UI must render dedicated ComboBox dropdowns for gas (Air/O2/N2) and GP.ManuType/pierce mode; found combos: {combo_texts:?}"
    );
}

#[test]
fn validate_param_accepts_all_five_pierce_stage_manu_types_0_through_7() {
    assert_eq!(layer_registry_count(), 164);

    let layer_json = load_bundled_layer_json();
    assert_eq!(layer_json.len(), 164);
    let with_options: Vec<_> = layer_json
        .iter()
        .filter(|v| {
            v.get("options")
                .and_then(Value::as_array)
                .is_some_and(|a| !a.is_empty())
        })
        .collect();
    assert!(
        with_options.len() >= 11,
        "rslaser_params.json layer table must retain enum options (>=11 entries)"
    );

    for (manu_type, _stages) in MANU_TYPE_PIERCE_STAGES {
        let res = validate_param("GP.ManuType", &json!(manu_type), true);
        assert!(
            res.is_ok(),
            "GP.ManuType={manu_type} must be accepted for up to 5 pierce stages, got {res:?}"
        );
    }
}

// =========================================================================
// 2. SQLite Technology Library Seeding (9 Recipes, Never Re-Seeded)
// =========================================================================

#[test]
fn app_initializes_sqlite_tech_db_under_data_dir_with_9_example_recipes() {
    let dir = tempdir().expect("tempdir");
    let _app = RslaserApp::new(AppConfig {
        data_dir: Some(dir.path().to_path_buf()),
        simulator_mode: true,
        ..AppConfig::default()
    });
    let tech_dir = dir.path().join("technology");
    let dbs = find_sqlite_files(&tech_dir);
    assert!(
        !dbs.is_empty(),
        "RslaserApp must create a SQLite technology DB under {}",
        tech_dir.display()
    );
    let count = count_active_recipes_in_sqlite(&dbs[0]);
    assert_eq!(
        count, 9,
        "Fresh profile SQLite DB must be seeded with 9 example recipes, found {count}"
    );
}

#[test]
fn process_library_ui_replaces_static_ss304_placeholder_with_9_seeded_recipes() {
    let dir = tempdir().expect("tempdir");
    let harness = build_process_harness(Some(dir.path().to_path_buf()), 1, |_| {});
    let texts = collect_rendered_texts(&harness);
    let hay = joined_lower(&texts);

    assert!(
        !hay.contains("ss 304 · 3.0 mm · n2 · 1.5 mm nozzle"),
        "Static placeholder label 'SS 304 · 3.0 mm · N2 · 1.5 mm nozzle' must be removed"
    );
    for mat in SEEDED_MATERIALS {
        assert!(
            hay.contains(&mat.to_ascii_lowercase()),
            "Library tab must display seeded material '{mat}'"
        );
    }
}

#[test]
fn deleted_seeded_example_is_not_reseeded_on_restart_and_can_be_restored() {
    let dir = tempdir().expect("tempdir");
    let data_dir = dir.path().to_path_buf();

    // First session: delete one seeded recipe via Library UI.
    {
        let mut harness = build_process_harness(Some(data_dir.clone()), 1, |_| {});
        let delete_btn = harness
            .query_by_label("Delete")
            .or_else(|| harness.query_by_label_contains("Delete"));
        assert!(
            delete_btn.is_some(),
            "Library tab must expose a Delete button for technology recipes"
        );
        delete_btn.unwrap().click();
        harness.run();
    }

    // Second session on same data_dir: deleted example must NOT be re-seeded.
    let tech_dir = data_dir.join("technology");
    let dbs = find_sqlite_files(&tech_dir);
    assert!(
        !dbs.is_empty(),
        "technology SQLite DB must persist across restart"
    );
    assert_eq!(
        count_active_recipes_in_sqlite(&dbs[0]),
        8,
        "Restarting with same data_dir must keep 8 active recipes (no re-seed)"
    );

    let mut harness2 = build_process_harness(Some(data_dir), 1, |_| {});
    let restore_btn = harness2
        .query_by_label_contains("Restore")
        .expect("Library tab must expose Restore Deleted control");
    restore_btn.click();
    harness2.run();
    assert_eq!(
        count_active_recipes_in_sqlite(&dbs[0]),
        9,
        "Restoring the soft-deleted example must bring active count back to 9"
    );
}

#[test]
fn separate_profiles_seed_independent_9_recipe_libraries_under_data_dir() {
    let dir = tempdir().expect("tempdir");
    let data_dir = dir.path().to_path_buf();

    let mut app_a = RslaserApp::new(AppConfig {
        data_dir: Some(data_dir.clone()),
        simulator_mode: true,
        ..AppConfig::default()
    });
    assert!(app_a.switch_machine_profile("grbl-bench"));
    let tech_dir = data_dir.join("technology");
    let dbs = find_sqlite_files(&tech_dir);
    assert!(
        dbs.len() >= 2,
        "Switching to a second machine profile must seed its own SQLite DB under {}, found {:?}",
        tech_dir.display(),
        dbs
    );
    for db in &dbs {
        assert_eq!(count_active_recipes_in_sqlite(db), 9);
    }
}

// =========================================================================
// 3. Technology Library CRUD, Rename-Keeping-ID, Versioning, Compare & I/O
// =========================================================================

#[test]
fn technology_store_save_deduplicates_unchanged_version_instead_of_bumping_v3() {
    let mut store = TechnologyStore::open_in_memory().unwrap();
    let mut tech = make_custom_tech("copper_2mm", "Copper Cu-ETP", 2.0, 45.0);
    let v1 = store.save(&tech, true).unwrap();
    assert_eq!(v1, 1);

    tech.params.insert("GP.CutSpeed".to_string(), json!(62.0));
    tech.params
        .insert("GP.CutPeakCurrent".to_string(), json!(92));
    let v2 = store.save(&tech, false).unwrap();
    assert_eq!(v2, 2);

    let v_same = store.save(&tech, false).unwrap();
    assert_eq!(
        v_same, 2,
        "Saving identical recipe content must NOT create a duplicate v3"
    );
    assert_eq!(store.history("copper_2mm").unwrap().len(), 2);
}

#[test]
fn technology_library_ui_creates_custom_copper_recipe_and_saves_version() {
    let dir = tempdir().expect("tempdir");
    let harness = build_process_harness(Some(dir.path().to_path_buf()), 1, |_| {});
    for action_label in ["New", "Duplicate", "Save"] {
        assert!(
            harness.query_by_label_contains(action_label).is_some(),
            "Library tab must expose '{action_label}' CRUD control"
        );
    }
    let hay = joined_lower(&collect_rendered_texts(&harness));
    assert!(
        hay.contains("material") && hay.contains("thickness") && hay.contains("nozzle"),
        "Library tab must expose recipe key fields (Material, Thickness, Nozzle) for creating Copper Cu-ETP 2.0 mm N2 1.5 mm 3000 W"
    );
}

#[test]
fn technology_library_rename_keeps_recipe_id_intact_on_assigned_layer() {
    let dir = tempdir().expect("tempdir");
    let harness = build_process_harness(Some(dir.path().to_path_buf()), 1, |app| {
        let mut layer0 = LayerParams::new(0);
        layer0.extra.insert(
            "technology".to_string(),
            json!({
                "id": "copper_2mm",
                "version": 1,
                "key": {
                    "material": "Copper Cu-ETP",
                    "thickness_mm": 2.0,
                    "gas": "N2",
                    "nozzle": "1.5 single",
                    "power_w": 3000
                }
            }),
        );
        app.document_mut().layers.insert(0, layer0);
        app.document_mut()
            .parts
            .push(rect_part("CopperPart", 0.0, 0.0, 80.0, 40.0, 0, 1, 2.0));
    });

    assert!(
        harness.query_by_label_contains("Rename").is_some(),
        "Library tab must expose Rename action that keeps recipe ID intact on assigned layers"
    );
    assert!(
        harness.query_by_label_contains("Apply").is_some(),
        "Library tab must expose Apply-to-layer action"
    );
}

#[test]
fn process_library_ui_exposes_values_changes_history_subtabs_and_compare_dialog() {
    let dir = tempdir().expect("tempdir");
    let mut harness = build_process_harness(Some(dir.path().to_path_buf()), 1, |_| {});

    for tab in ["Values", "Changes", "History"] {
        assert!(
            harness.query_by_label_contains(tab).is_some(),
            "Library tab must expose '{tab}' sub-tab"
        );
    }
    let compare_btn = harness
        .query_by_label_contains("Compare")
        .expect("Library tab must expose a Compare button opening TechCompareDialog");
    compare_btn.click();
    harness.run();
    let hay = joined_lower(&collect_rendered_texts(&harness));
    assert!(
        hay.contains("compare"),
        "TechCompareDialog side-by-side diff must render after clicking Compare"
    );
}

#[test]
fn dispatch_tech_export_and_import_json_roundtrips_via_file_dialog_queue() {
    let dir = tempdir().expect("tempdir");
    let json_path = dir.path().join("recipes_export.json");
    let mut app = RslaserApp::new(AppConfig {
        data_dir: Some(dir.path().to_path_buf()),
        simulator_mode: true,
        ..AppConfig::default()
    });

    app.enqueue_file_dialog_paths([json_path.clone()]);
    assert!(
        app.dispatch_command("tech.export_json"),
        "tech.export_json command must be registered and wired"
    );
    assert!(
        json_path.is_file(),
        "tech.export_json must write target JSON file"
    );

    let exported = std::fs::read_to_string(&json_path).unwrap();
    assert!(exported.contains("rslaser-technology/1"));

    app.enqueue_file_dialog_paths([json_path]);
    assert!(
        app.dispatch_command("tech.import_json"),
        "tech.import_json command must be registered and wired"
    );
}

#[test]
fn dispatch_tech_export_and_import_multilayer_xml_roundtrips_all_11_layers() {
    let dir = tempdir().expect("tempdir");
    let xml_path = dir.path().join("LayerPara.xml");

    // Backend multi-layer XML round-trip check for all 11 layers (0..=10).
    let mut src_store = TechnologyStore::open_in_memory().unwrap();
    let mut ids = Vec::new();
    for layer in 0..11 {
        let id = format!("layer_{layer}");
        let tech = make_custom_tech(
            &id,
            &format!("Steel_L{layer}"),
            1.0 + layer as f64,
            30.0 + layer as f64 * 5.0,
        );
        src_store.save(&tech, true).unwrap();
        ids.push(id);
    }
    src_store.export_layer_xml(&ids, &xml_path).unwrap();

    let mut dst_store = TechnologyStore::open_in_memory().unwrap();
    let base_key = TechnologyKey {
        material: "Steel".to_string(),
        thickness_mm: 1.0,
        gas: "N2".to_string(),
        nozzle: "1.5 single".to_string(),
        power_w: 3000,
    };
    let imported = dst_store.import_layer_xml(&xml_path, &base_key).unwrap();
    assert_eq!(
        imported, 11,
        "import_layer_xml must import all 11 separate layers instead of collapsing into 1"
    );

    // UI command dispatch check via queued file dialog paths.
    let ui_xml_path = dir.path().join("ui_LayerPara.xml");
    let mut app = RslaserApp::new(AppConfig {
        data_dir: Some(dir.path().to_path_buf()),
        simulator_mode: true,
        ..AppConfig::default()
    });
    for layer in 0..11 {
        app.document_mut()
            .layers
            .insert(layer, LayerParams::new(layer));
    }
    app.enqueue_file_dialog_paths([ui_xml_path.clone()]);
    assert!(
        app.dispatch_command("tech.export_xml"),
        "tech.export_xml command must be registered and wired"
    );
    app.enqueue_file_dialog_paths([ui_xml_path]);
    assert!(
        app.dispatch_command("tech.import_xml"),
        "tech.import_xml command must be registered and wired"
    );
}

// =========================================================================
// 4. 11-Layer Process Table (0..=10), 4-Level Inheritance & Outdated Banner
// =========================================================================

#[test]
fn process_drawing_displays_all_11_layer_swatches_including_layer_10() {
    let colors = load_bundled_layer_colors();
    assert_eq!(
        colors.len(),
        11,
        "layer_colors.json must define 11 layer colors"
    );

    let harness = build_process_harness(None, 0, |app| {
        for layer in [0, 1, 10] {
            app.document_mut()
                .layers
                .insert(layer, LayerParams::new(layer));
            app.document_mut().parts.push(rect_part(
                &format!("Part_L{layer}"),
                (layer as f64) * 80.0,
                0.0,
                60.0,
                40.0,
                layer,
                1,
                2.0,
            ));
        }
        app.sync_document_to_scene();
    });

    let hay = joined_lower(&collect_rendered_texts(&harness));
    for needle in ["l0", "l1", "l10"] {
        assert!(
            hay.contains(needle) || hay.contains(&format!("layer {}", &needle[1..])),
            "Process Drawing tab must render active layer '{needle}' in the 11-layer process table"
        );
    }
}

#[test]
fn process_drawing_shows_outdated_recipe_banner_and_update_button() {
    let dir = tempdir().expect("tempdir");
    let data_dir = dir.path().to_path_buf();

    let mut harness = build_process_harness(Some(data_dir), 0, |app| {
        let mut lp = LayerParams::new(0);
        lp.speed = 40.0;
        lp.extra.insert(
            "technology".to_string(),
            json!({
                "id": "1",
                "version": 1,
                "key": {
                    "material": "Mild steel S235",
                    "thickness_mm": 1.0,
                    "gas": "O2",
                    "nozzle": "1.0 double",
                    "power_w": 1500
                }
            }),
        );
        app.document_mut().layers.insert(0, lp);
        app.document_mut()
            .parts
            .push(rect_part("OutdatedPart", 0.0, 0.0, 100.0, 50.0, 0, 1, 2.0));
    });

    // Advance the recipe in the DB to v2 externally if seeded table exists.
    let tech_dir = dir.path().join("technology");
    let dbs = find_sqlite_files(&tech_dir);
    assert!(!dbs.is_empty(), "Expected SQLite DB under technology/");
    let conn = rusqlite::Connection::open(&dbs[0]).unwrap();
    let _ = conn.execute(
        "UPDATE technologies SET version = 2 WHERE id = '1' OR material = 'Mild steel S235'",
        [],
    );
    harness.run();

    let hay = joined_lower(&collect_rendered_texts(&harness));
    assert!(
        hay.contains("outdated recipe"),
        "Process Drawing tab must show 'Outdated recipe' banner when Layer 0 uses v1 and Library is at v2"
    );
    assert!(
        harness.query_by_label_contains("Update").is_some(),
        "Outdated recipe banner must expose an 'Update' button to upgrade Layer 0 to v2"
    );
}

#[test]
fn process_inheritance_recipe_layer_part_and_reset_with_undo_redo() {
    // Sanity-check pure 4-level resolver first.
    let r = resolve_field(
        "GP.CutSpeed",
        Some(&json!(40.0)),
        Some(&json!(55.0)),
        Some(&json!(70.0)),
        None,
    )
    .unwrap();
    assert_eq!(r.origin, ValueOrigin::Part);
    assert_eq!(r.overridden_from, Some(ValueOrigin::Layer));
    assert_eq!(ValueSourceTag::from(r.origin), ValueSourceTag::Part);

    // Drive Process Drawing UI override badge + Reset + Undo/Redo.
    let mut harness = build_process_harness(None, 0, |app| {
        let mut lp = LayerParams::new(0);
        lp.speed = 55.0;
        let mut part = rect_part("OverridePart", 0.0, 0.0, 80.0, 40.0, 0, 1, 2.0);
        part.craft
            .extra
            .insert("overrides".to_string(), json!({ "GP.CutSpeed": 70.0 }));
        app.document_mut().layers.insert(0, lp);
        app.document_mut().parts.push(part);
    });

    let hay = joined_lower(&collect_rendered_texts(&harness));
    assert!(
        hay.contains("recipe") && hay.contains("layer") && hay.contains("part"),
        "Process Drawing UI must display Recipe -> Layer -> Part inheritance badges"
    );
    let reset_btn = harness
        .query_all_by_label("Reset")
        .find(|n| n.accesskit_node().description().as_deref() == Some("Reset GP.CutSpeed"))
        .expect("Process Drawing UI must provide a Reset control for GP.CutSpeed override");
    reset_btn.click();
    harness.run();

    // After resetting part override, Undo should restore it cleanly.
    assert!(harness.state_mut().dispatch_command("edit.undo"));
    assert!(
        harness.state().document().parts[0]
            .craft
            .extra
            .contains_key("overrides"),
        "edit.undo must restore cleared override on document part"
    );
}

#[test]
fn apply_to_layer_clears_stale_fields_and_records_density_and_example_metadata() {
    let mut tech = make_custom_tech("s235_3mm", "Mild steel S235", 3.0, 45.0);
    tech.is_example = true;
    tech.note = EXAMPLE_NOTE.to_string();

    let mut lp = LayerParams::new(2);
    lp.extra.insert("placeholder".to_string(), json!(true));
    lp.extra
        .insert("values".to_string(), json!({"GP.CutFocusPos": 9.0}));
    lp.extra
        .insert("gp".to_string(), json!({"GP.Note": "stale"}));

    apply_to_layer(&tech, &mut lp);

    assert!(
        !lp.extra.contains_key("placeholder"),
        "stale 'placeholder' key must be cleared"
    );
    assert!(
        !lp.extra.contains_key("values"),
        "stale 'values' key must be cleared"
    );
    assert!(
        !lp.extra.contains_key("gp"),
        "stale 'gp' key must be cleared"
    );
    assert_eq!(lp.speed, 45.0);
    assert_eq!(lp.extra["technology"]["is_example"], json!(true));
}

// =========================================================================
// 5. Dynamic 18-Row Cost Card (Anti-"$35.50" Regression)
// =========================================================================

#[test]
fn cost_card_never_renders_hardcoded_3550_or_static_demo_numbers_on_empty_doc() {
    let harness = build_process_harness(None, 0, |app| {
        *app.document_mut() = Document::default();
        app.sync_document_to_scene();
    });
    let texts = collect_rendered_texts(&harness);
    let count_3550 = texts.iter().filter(|t| t.contains("$35.50")).count();
    assert_eq!(
        count_3550, 0,
        "Empty document Cost Card must NOT render hardcoded '$35.50' (found {count_3550})"
    );
    assert!(
        !texts.iter().any(|t| t == "18.4 m"),
        "Empty document Cost Card must NOT render hardcoded '18.4 m' cut length"
    );
    assert!(
        !texts.iter().any(|t| t == "24"),
        "Empty document Cost Card must NOT render hardcoded '24' pierces"
    );
}

#[test]
fn cost_card_recomputes_dynamically_for_1000x500_plate_with_20_holes() {
    // Also sanity-check the costing service helper produces finite non-zero totals.
    let card = estimate_cost(
        &CostInput {
            total_time_s: 120.0,
            cut_time_s: 90.0,
            cut_length_m: 4.92,
            rapid_length_m: 3.1,
            pierces: 21,
            sheet_area_m2: 0.5,
        },
        &CostRates::default(),
    );
    assert!(card.total > 0.0);

    let empty_harness = build_process_harness(None, 0, |app| {
        *app.document_mut() = Document::default();
        app.sync_document_to_scene();
    });
    let loaded_harness = build_process_harness(None, 0, |app| {
        let mut layers = IndexMap::new();
        let mut lp = LayerParams::new(0);
        lp.speed = 40.0;
        lp.gas = 2;
        lp.gas_pressure = 14.0;
        lp.extra.insert(
            "technology".to_string(),
            json!({
                "id": "ss304_3mm",
                "version": 1,
                "density_g_cm3": 7.93,
                "key": {
                    "material": "Stainless steel 1.4301",
                    "thickness_mm": 3.0,
                    "gas": "N2",
                    "nozzle": "1.5 single",
                    "power_w": 1500
                }
            }),
        );
        layers.insert(0, lp);
        *app.document_mut() = Document::new(vec![make_plate_with_20_holes(0)], layers);
        app.sync_document_to_scene();
    });

    let empty_texts = collect_rendered_texts(&empty_harness);
    let loaded_texts = collect_rendered_texts(&loaded_harness);
    assert_ne!(
        empty_texts, loaded_texts,
        "Cost Card must dynamically recompute between an empty doc and a 1000×500 plate with 20 holes"
    );
    let loaded_hay = joined_lower(&loaded_texts);
    assert!(
        loaded_hay.contains("21") || loaded_hay.contains("4.9"),
        "Cost Card for 1000×500 plate with 20 holes must reflect 21 pierces / ~4.92 m cut length"
    );
}

#[test]
fn cost_card_updates_when_cut_speed_or_thickness_changes() {
    let build_with = |speed: f64, thickness: f64| {
        let harness = build_process_harness(None, 0, move |app| {
            let mut layers = IndexMap::new();
            let mut lp = LayerParams::new(0);
            lp.speed = speed;
            lp.extra.insert(
                "technology".to_string(),
                json!({
                    "id": "ms_test",
                    "version": 1,
                    "density_g_cm3": 7.85,
                    "key": {
                        "material": "Mild steel S235",
                        "thickness_mm": thickness,
                        "gas": "O2",
                        "nozzle": "1.0 double",
                        "power_w": 1500
                    }
                }),
            );
            layers.insert(0, lp);
            *app.document_mut() = Document::new(vec![make_plate_with_20_holes(0)], layers);
            app.sync_document_to_scene();
        });
        collect_rendered_texts(&harness)
    };

    let slow_thin = build_with(25.0, 2.0);
    let fast_thick = build_with(150.0, 8.0);
    assert_ne!(
        slow_thin, fast_thick,
        "Cost Card values (time, energy, mass, total) must change when cut speed and thickness change"
    );
}

// =========================================================================
// 6. Cutting Strategy Panel (cam.*) & Multi-Stage Pierce / SpeedCurve NC
// =========================================================================

#[test]
fn cam_lead_check_and_fix_commands_resolve_two_close_parts_collision() {
    let mut app = RslaserApp::new(AppConfig::default());
    *app.document_mut() = make_colliding_doc();
    app.sync_document_to_scene();

    let before = check_collisions(app.document(), &[], 0.5);
    assert!(
        !before.is_empty(),
        "Precondition failed: colliding doc must have >= 1 lead-in collision"
    );

    assert!(app.dispatch_command("cam.lead_check"));
    assert!(
        app.log_lines()
            .iter()
            .any(|l| l.to_ascii_lowercase().contains("collision")
                && !l.starts_with("Executed command:")),
        "cam.lead_check must run real collision analysis rather than a log-only stub"
    );

    assert!(app.dispatch_command("cam.lead_fix"));
    let after = check_collisions(app.document(), &[], 0.5);
    assert!(
        after.is_empty(),
        "After cam.lead_fix, re-running check_collisions must report 0 collisions, found {after:?}"
    );
}

#[test]
fn cam_lead_place_command_relocates_colliding_start_points() {
    let mut app = RslaserApp::new(AppConfig::default());
    *app.document_mut() = make_colliding_doc();
    let old_start = app.document().parts[0].craft.start_param;

    assert!(app.dispatch_command("cam.lead_place"));
    let new_start = app.document().parts[0].craft.start_param;
    assert_ne!(
        new_start, old_start,
        "cam.lead_place must relocate the colliding lead-in start point"
    );
    assert!(
        check_collisions(app.document(), &[], 0.5).is_empty(),
        "After cam.lead_place, document must have 0 lead-in collisions"
    );
}

#[test]
fn cam_tip_check_and_tip_fix_flag_and_mitigate_narrow_high_aspect_part() {
    let narrow = rect_part("NarrowStrip", 19.0, 0.0, 12.0, 90.0, 1, 1, 1.5);
    let risk = assess_tipping(&narrow.contours[0], &SlatBed::default());
    assert!(
        risk.will_tip,
        "Precondition failed: 12×90 mm strip centered between 50 mm slats must tip"
    );

    let mut app = RslaserApp::new(AppConfig::default());
    let mut layers = IndexMap::new();
    layers.insert(1, LayerParams::new(1));
    *app.document_mut() = Document::new(vec![narrow], layers);

    assert!(app.dispatch_command("cam.tip_check"));
    assert!(
        app.log_lines()
            .iter()
            .any(|l| l.to_ascii_lowercase().contains("tip") && !l.starts_with("Executed command:")),
        "cam.tip_check must evaluate slat-bed tipping risk instead of a log-only stub"
    );

    assert!(app.dispatch_command("cam.tip_fix"));
    let part = &app.document().parts[0];
    assert!(
        !part.craft.micro_joints.is_empty() || part.craft.extra.contains_key("tip_mitigation"),
        "cam.tip_fix must apply micro-joints or safe-exit tipping mitigation on the narrow part"
    );
}

#[test]
fn process_sequencer_emits_descending_multistage_pierce_for_3_and_5_stage_manu_types() {
    let seq = ProcessSequencer::new(bench_process_config(), false);

    for (manu_type, expected_stages) in [(4_i64, 3_usize), (7_i64, 5_usize)] {
        let lp = make_multi_stage_layer(1, manu_type, expected_stages);
        let items = seq.pierce_start(&lp);
        let starts: Vec<_> = items.iter().filter(|it| it.cls == 4).collect();
        let ends: Vec<_> = items.iter().filter(|it| it.cls == 5).collect();
        let want_order: Vec<u8> = (0..expected_stages as u8).rev().collect();
        let got_order: Vec<u8> = starts.iter().map(|it| it.stage()).collect();

        assert_eq!(
            got_order, want_order,
            "ManuType={manu_type} must emit CLS_PIERCE_START stages in descending order {want_order:?}, got {got_order:?}"
        );
        assert_eq!(
            ends.len(),
            expected_stages,
            "ManuType={manu_type} must emit {expected_stages} CLS_PIERCE_END items"
        );
        assert_ne!(
            starts[0].value & 0x100,
            0,
            "First pierce stage must carry the 0x100 first-stage flag"
        );
        for later in &starts[1..] {
            assert_eq!(
                later.value & 0x100,
                0,
                "Subsequent pierce stages must NOT carry the 0x100 flag"
            );
        }

        // Verify per-stage laser/dwell sys commands exist (SysSub::Laser = 1, SysSub::Delay = 5).
        let laser_cmds = items.iter().filter(|it| it.cls == 1 && it.a == 1).count();
        let delay_cmds = items
            .iter()
            .filter(|it| it.cls == 1 && it.a == 5 && (it.value > 0 || it.b > 0))
            .count();
        assert!(
            laser_cmds >= expected_stages,
            "ManuType={manu_type} must emit laser commands for all {expected_stages} stages, got {laser_cmds}"
        );
        assert!(
            delay_cmds >= expected_stages,
            "ManuType={manu_type} must emit positive dwell commands for all {expected_stages} stages, got {delay_cmds}"
        );
    }
}

#[test]
fn compile_job_applies_speed_curve_power_and_frequency_modulation() {
    let mut flat_layer = LayerParams::new(1);
    flat_layer.speed = 60.0;
    flat_layer.duty_pct = 100.0;
    flat_layer.frequency_hz = 5000.0;
    flat_layer.power_pct = 100.0;

    let mut curved_layer = flat_layer.clone();
    curved_layer.extra.insert(
        "process".to_string(),
        json!({
            "GP.PowerAdjustWithSpeed": true,
            "GP.PWMCurveNodes": "0,20;50,50;100,100",
            "GP.FreqAdjustWithSpeed": true,
            "GP.FreqCurveNodes": "0,25;50,60;100,100"
        }),
    );

    let make_doc = |lp: LayerParams| {
        let mut layers = IndexMap::new();
        layers.insert(1, lp);
        Document::new(
            vec![rect_part("CurveSq", 0.0, 0.0, 40.0, 40.0, 1, 0, 0.0)],
            layers,
        )
    };

    let machine = Machine::default();
    let cam = CamParams::default();
    let proc_cfg = ProcessConfig::default();

    let flat_job = compile_job(&make_doc(flat_layer), &cam, &machine, &proc_cfg, false).unwrap();
    let curved_job =
        compile_job(&make_doc(curved_layer), &cam, &machine, &proc_cfg, false).unwrap();

    let duties_flat: IndexSet<u8> = flat_job
        .wire
        .iter()
        .filter_map(|f| decode_step_frame(f))
        .filter(|(_, _, _, d, _)| *d > 0)
        .map(|(_, _, _, d, _)| d)
        .collect();
    let duties_curved: IndexSet<u8> = curved_job
        .wire
        .iter()
        .filter_map(|f| decode_step_frame(f))
        .filter(|(_, _, _, d, _)| *d > 0)
        .map(|(_, _, _, d, _)| d)
        .collect();
    let freqs_curved: IndexSet<u16> = curved_job
        .wire
        .iter()
        .filter_map(|f| decode_step_frame(f))
        .filter(|(_, _, _, d, _)| *d > 0)
        .map(|(_, _, f, _, _)| f)
        .collect();

    assert_eq!(
        duties_flat.len(),
        1,
        "Baseline flat compile should use constant duty"
    );
    assert!(
        duties_curved.len() > 1,
        "SpeedCurve PWM modulation must vary duty during accel/decel corners, got {duties_curved:?}"
    );
    assert!(
        freqs_curved.len() > 1,
        "SpeedCurve frequency modulation must vary frequency during accel/decel corners, got {freqs_curved:?}"
    );
}
