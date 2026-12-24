//! Domain 3 Test-First Parity Suite (Red Phase):
//! Nesting Workspace, True-Shape Concave/Hole Sheet Canvas, Multi-Sheet Switching,
//! `.nestproj` Round-Trip, Nest → Design/Run/Queue Handoff, Orders & CSV Intake,
//! Intake Approval Inbox, Remnant Library Lifecycle, and Production Reports
//! (real JSONL ledger KPIs, filters, UTF-8-BOM 24-col CSV, and `%PDF-1.4` A4 PDF export).
//!
//! Written strictly against the public API of `rslaser-ui` and its workspace crates.
//! Every test is designed to compile cleanly with `RUSTFLAGS="-D warnings"` and genuinely
//! fail Red against static placeholders, missing command handlers, single-sheet bugs,
//! and convex-polygon canvas corruption.

use egui::Shape;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use rslaser_diag_report::{AlarmRecord, CostRates, Ledger, ProductionRecord, RunSource, job_cost};
use rslaser_machine::SafetyState;
use rslaser_model::{Arc, Contour, Craft, Line, Part, Point, Segment};
use rslaser_nest::shapes::{contour_ring, point_in_ring};
use rslaser_nest::{NestJob, NestPart, NestSheet};
use rslaser_services::orders::parse_parts_csv;
use rslaser_ui::{ActiveModal, AppConfig, AppTheme, RslaserApp, WorkspaceId};
use serde_json::{Value, json};
use std::f64::consts::PI;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tempfile::tempdir;

// =========================================================================
// Geometry & Harness Helpers
// =========================================================================

fn make_app_with_data_dir(data_dir: &Path) -> RslaserApp {
    RslaserApp::new(AppConfig {
        theme: AppTheme::Dark,
        simulator_mode: true,
        data_dir: Some(data_dir.to_path_buf()),
        plugins_dir: Some(data_dir.join("plugins")),
        restore_enabled_plugins: false,
        ..AppConfig::default()
    })
}

fn make_harness(data_dir: &Path, size: egui::Vec2) -> Harness<'static, RslaserApp> {
    let dir = data_dir.to_path_buf();
    Harness::builder().with_size(size).build_eframe(move |cc| {
        RslaserApp::from_creation_context(
            cc,
            AppConfig {
                theme: AppTheme::Dark,
                simulator_mode: true,
                data_dir: Some(dir.clone()),
                plugins_dir: Some(dir.join("plugins")),
                restore_enabled_plugins: false,
                ..AppConfig::default()
            },
        )
    })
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

fn l_bracket_contour(outer: f64, notch: f64) -> Contour {
    // 200x200 with top-right 140x140 removed => legs 60 mm wide.
    // True area = 200^2 - 140^2 = 20400 mm^2 (ratio 0.51 of bbox).
    // Convex hull area = 200^2 - 0.5*140^2 = 30200 mm^2 (ratio 0.755 of bbox).
    let leg = outer - notch;
    Contour::new(
        vec![
            Segment::Line(Line::new(Point::new(0.0, 0.0), Point::new(outer, 0.0))),
            Segment::Line(Line::new(Point::new(outer, 0.0), Point::new(outer, leg))),
            Segment::Line(Line::new(Point::new(outer, leg), Point::new(leg, leg))),
            Segment::Line(Line::new(Point::new(leg, leg), Point::new(leg, outer))),
            Segment::Line(Line::new(Point::new(leg, outer), Point::new(0.0, outer))),
            Segment::Line(Line::new(Point::new(0.0, outer), Point::new(0.0, 0.0))),
        ],
        true,
    )
}

fn circle_contour(cx: f64, cy: f64, r: f64) -> Contour {
    let arc = Arc::from_center_radius_angles(Point::new(cx, cy), r, 0.0, 2.0 * PI);
    Contour::new(vec![Segment::Arc(arc)], true)
}

fn write_gear_ring_dxf(path: &Path) {
    // Concentric R=60 outer circle + R=25 inner bore at (100, 100) in mm (AC1015).
    let dxf = "\
0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n\
0\nCIRCLE\n8\n0\n10\n100.0\n20\n100.0\n30\n0.0\n40\n60.0\n\
0\nCIRCLE\n8\n0\n10\n100.0\n20\n100.0\n30\n0.0\n40\n25.0\n\
0\nENDSEC\n0\nEOF\n";
    std::fs::write(path, dxf).expect("write gear_ring.dxf");
}

fn write_open_rect_dxf(path: &Path) {
    // Four disconnected LINE entities forming a 100x60 box with 0.03 mm corner gaps (< 0.05 mm tol).
    let dxf = "\
0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n\
0\nLINE\n8\n0\n10\n0.0\n20\n0.0\n30\n0.0\n11\n99.97\n21\n0.0\n31\n0.0\n\
0\nLINE\n8\n0\n10\n100.0\n20\n0.0\n30\n0.0\n11\n100.0\n21\n59.97\n31\n0.0\n\
0\nLINE\n8\n0\n10\n100.0\n20\n60.0\n30\n0.0\n11\n0.03\n21\n60.0\n31\n0.0\n\
0\nLINE\n8\n0\n10\n0.0\n20\n60.0\n30\n0.0\n11\n0.0\n21\n0.03\n31\n0.0\n\
0\nENDSEC\n0\nEOF\n";
    std::fs::write(path, dxf).expect("write open_rect.dxf");
}

fn write_simple_dxf(path: &Path, w: f64, h: f64) {
    let dxf = format!(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n\
0\nLWPOLYLINE\n8\n0\n90\n4\n70\n1\n\
10\n0.0\n20\n0.0\n10\n{w}\n20\n0.0\n10\n{w}\n20\n{h}\n10\n0.0\n20\n{h}\n\
0\nENDSEC\n0\nEOF\n"
    );
    std::fs::write(path, dxf).expect("write simple dxf");
}

fn collect_shape_texts(shapes: &[egui::epaint::ClippedShape]) -> Vec<String> {
    fn visit(shape: &Shape, out: &mut Vec<String>) {
        match shape {
            Shape::Text(ts) => out.push(ts.galley.text().to_string()),
            Shape::Vec(children) => {
                for child in children {
                    visit(child, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    for cs in shapes {
        visit(&cs.shape, &mut out);
    }
    out
}

fn collect_filled_meshes(shapes: &[egui::epaint::ClippedShape]) -> Vec<(usize, f64, f64)> {
    // Returns `(triangle_count, triangle_area_sum, bbox_area)` for solid untextured filled meshes.
    fn visit(shape: &Shape, out: &mut Vec<(usize, f64, f64)>) {
        match shape {
            Shape::Mesh(mesh)
                if mesh.texture_id == egui::TextureId::default()
                    && mesh.indices.len() >= 9
                    && mesh.vertices.iter().all(|v| v.color.a() > 0) =>
            {
                let mut tri_area = 0.0_f64;
                let mut tri_count = 0usize;
                for tri in mesh.indices.chunks_exact(3) {
                    let v0 = mesh.vertices[tri[0] as usize].pos;
                    let v1 = mesh.vertices[tri[1] as usize].pos;
                    let v2 = mesh.vertices[tri[2] as usize].pos;
                    let a = 0.5
                        * ((v1.x - v0.x) as f64 * (v2.y - v0.y) as f64
                            - (v2.x - v0.x) as f64 * (v1.y - v0.y) as f64)
                            .abs();
                    tri_area += a;
                    tri_count += 1;
                }
                let mut min_x = f64::INFINITY;
                let mut min_y = f64::INFINITY;
                let mut max_x = f64::NEG_INFINITY;
                let mut max_y = f64::NEG_INFINITY;
                for v in &mesh.vertices {
                    min_x = min_x.min(v.pos.x as f64);
                    min_y = min_y.min(v.pos.y as f64);
                    max_x = max_x.max(v.pos.x as f64);
                    max_y = max_y.max(v.pos.y as f64);
                }
                let bbox_area = (max_x - min_x).max(0.0) * (max_y - min_y).max(0.0);
                if bbox_area > 100.0 && tri_area > 10.0 {
                    out.push((tri_count, tri_area, bbox_area));
                }
            }
            Shape::Vec(children) => {
                for child in children {
                    visit(child, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    for cs in shapes {
        visit(&cs.shape, &mut out);
    }
    out
}

fn collect_filled_convex_paths(shapes: &[egui::epaint::ClippedShape]) -> usize {
    fn visit(shape: &Shape, count: &mut usize) {
        match shape {
            Shape::Path(ps) if ps.closed && ps.fill.a() > 0 && ps.points.len() >= 5 => {
                *count += 1;
            }
            Shape::Vec(children) => {
                for child in children {
                    visit(child, count);
                }
            }
            _ => {}
        }
    }
    let mut count = 0usize;
    for cs in shapes {
        visit(&cs.shape, &mut count);
    }
    count
}

fn accept_import_review_if_open(harness: &mut Harness<'_, RslaserApp>) {
    if harness.state().dialogs.active_modal == ActiveModal::ImportReview
        || harness.state().dialogs.import_review.open
    {
        if let Some(btn) = harness
            .query_by_label("Accept & Import")
            .or_else(|| harness.query_by_label("Import"))
        {
            btn.click();
            harness.run_steps(3);
        }
    }
}

fn write_german_orders_csv(csv_path: &Path, dxf_a: &str, dxf_b: &str) -> Vec<u8> {
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    let body = format!(
        "# Sample German semicolon parts list\n\
Datei;Menge;Werkstoff;Stärke;Kunde;Auftrag;Termin;Prio\n\
{dxf_a};10;SS304;3,0;Firma A;AUF-900;31.12.2026;urgent\n\
{dxf_b};4;Al5052;2.0;Firma B;AUF-901;2026-11-15;high\n"
    );
    bytes.extend_from_slice(body.as_bytes());
    std::fs::write(csv_path, &bytes).expect("write German orders CSV");
    bytes
}

fn seed_production_ledger(data_dir: &Path) -> PathBuf {
    let report_dir = data_dir.join("Report");
    let ledger = Ledger::open(&report_dir).expect("open Report ledger");
    let rates = CostRates::default();

    let now_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix epoch")
        .as_secs_f64();
    let mut day0_noon = (now_s / 86_400.0).floor() * 86_400.0 + 43_200.0;
    if day0_noon > now_s - 600.0 {
        day0_noon -= 86_400.0;
    }

    let make_rec = |name: &str,
                    start: f64,
                    dur: f64,
                    cut_m: f64,
                    pierces: u32,
                    mat: &str,
                    thk: f64,
                    util: f64,
                    alarms: u32,
                    source: RunSource| {
        let mut r = ProductionRecord {
            start,
            end: start + dur,
            name: name.to_string(),
            path: format!("/jobs/{name}.dxf"),
            mode: "process".to_string(),
            ok: true,
            reason: "done".to_string(),
            duration_s: dur,
            est_s: dur * 0.95,
            cut_m,
            move_m: 3.5,
            pierces,
            width_mm: 1000.0,
            height_mm: 500.0,
            material: mat.to_string(),
            thickness_mm: thk,
            utilisation: util,
            alarms,
            source,
            ..ProductionRecord::default()
        };
        r.cost = Some(job_cost(&r, &rates));
        r
    };

    // 3 Real jobs (2 within 7 days, 1 twelve days ago) => 3 Real total, 2 in 7d.
    // Real cut total = 12.5 + 8.2 + 15.3 = 36.0 m.
    ledger
        .append_job(&make_rec(
            "Panel_Real_01",
            day0_noon - 3_600.0,
            300.0,
            12.5,
            14,
            "SS304",
            3.0,
            0.62,
            1,
            RunSource::Real,
        ))
        .unwrap();
    ledger
        .append_job(&make_rec(
            "Bracket_Real_02",
            day0_noon - 2.0 * 86_400.0,
            210.0,
            8.2,
            9,
            "SS304",
            3.0,
            0.54,
            0,
            RunSource::Real,
        ))
        .unwrap();
    ledger
        .append_job(&make_rec(
            "Gusset_Real_03",
            day0_noon - 12.0 * 86_400.0,
            420.0,
            15.3,
            21,
            "Al5052",
            2.0,
            0.71,
            1,
            RunSource::Real,
        ))
        .unwrap();

    // 1 Simulator job on day 0 (excluded when Production only is ON).
    ledger
        .append_job(&make_rec(
            "Sim_Test_04",
            day0_noon - 1_800.0,
            600.0,
            44.0,
            30,
            "SS304",
            3.0,
            0.88,
            0,
            RunSource::Simulator,
        ))
        .unwrap();

    // Append a torn trailing JSONL line simulating a power loss mid-write.
    let mut raw = std::fs::read_to_string(ledger.production_path()).unwrap();
    raw.push_str("{\"start\": 1700000000.0, \"name\": \"CORRUPT_TORN_LINE\n");
    std::fs::write(ledger.production_path(), raw).unwrap();

    // 2 alarms in alarms.jsonl.
    ledger
        .append_alarm(&AlarmRecord {
            raised_at: day0_noon - 3_500.0,
            cleared_at: Some(day0_noon - 3_440.0),
            code: 401,
            kind: "follower".to_string(),
            text: "Capacitive height alarm".to_string(),
            axis: Some(2),
            job_name: "Panel_Real_01".to_string(),
        })
        .unwrap();
    ledger
        .append_alarm(&AlarmRecord {
            raised_at: day0_noon - 12.0 * 86_400.0 + 100.0,
            cleared_at: Some(day0_noon - 12.0 * 86_400.0 + 160.0),
            code: 402,
            kind: "gas".to_string(),
            text: "Assist gas low pressure".to_string(),
            axis: None,
            job_name: "Gusset_Real_03".to_string(),
        })
        .unwrap();

    report_dir
}

fn any_label_contains(harness: &Harness<'_, RslaserApp>, needle: &str) -> bool {
    harness.query_all_by_label_contains(needle).next().is_some()
}

// =========================================================================
// 1. Anti-Placeholder Nest Canvas & Empty Nest Job Regression
// =========================================================================

#[test]
fn nest_empty_job_has_zero_utilisation_not_hardcoded_demo_value() {
    let dir = tempdir().unwrap();
    let mut app = make_app_with_data_dir(dir.path());
    app.set_workspace(WorkspaceId::Nest);

    assert!(app.nest_job().parts.is_empty());
    assert_eq!(
        app.sheet_view().utilisation,
        0.0,
        "empty SheetView must start at 0.0 utilisation, not hardcoded 0.74 placeholder"
    );
    assert!(app.sheet_view().placed_contours.is_empty());
}

#[test]
fn nest_run_on_empty_parts_keeps_zero_utilisation_and_does_not_fake_increment() {
    let dir = tempdir().unwrap();
    let mut app = make_app_with_data_dir(dir.path());
    app.set_workspace(WorkspaceId::Nest);

    app.run_nesting();
    assert_eq!(
        app.sheet_view().utilisation,
        0.0,
        "run_nesting on empty parts must keep utilisation at 0.0 (no fake +0.02 increment)"
    );
    app.run_nesting();
    assert_eq!(
        app.sheet_view().utilisation,
        0.0,
        "repeated run_nesting on empty parts must remain 0.0"
    );
}

#[test]
fn nest_canvas_empty_job_paints_zero_fake_p1_to_p8_placeholder_labels() {
    let dir = tempdir().unwrap();
    let mut harness = make_harness(dir.path(), egui::vec2(1440.0, 960.0));
    harness.state_mut().set_workspace(WorkspaceId::Nest);
    harness.run_steps(3);

    let texts = collect_shape_texts(&harness.output().shapes);
    for fake in ["P1", "P2", "P3", "P4", "P5", "P6", "P7", "P8"] {
        assert!(
            !texts.iter().any(|t| t.trim() == fake),
            "empty Nest canvas must not paint fake placeholder box '{fake}'; painted texts={texts:?}"
        );
    }
    assert!(
        !texts.iter().any(|t| t.contains("74.0%")),
        "empty Nest canvas must not report hardcoded 74.0% usage; painted texts={texts:?}"
    );
}

// =========================================================================
// 2. Multi-File CAD Import into Nesting (Part Recognition + Gap Repair)
// =========================================================================

#[test]
fn nest_import_part_dxf_concentric_ring_becomes_single_part_with_hole() {
    let dir = tempdir().unwrap();
    let gear_path = dir.path().join("gear_ring.dxf");
    write_gear_ring_dxf(&gear_path);

    let mut harness = make_harness(dir.path(), egui::vec2(1440.0, 960.0));
    harness
        .state_mut()
        .enqueue_file_dialog_paths([gear_path.clone()]);
    assert!(harness.state_mut().dispatch_command("nest.import_part"));
    harness.run_steps(3);
    accept_import_review_if_open(&mut harness);

    assert_eq!(
        harness.state().nest_job().parts.len(),
        1,
        "concentric R=60 / R=25 DXF must be recognized as 1 NestPart (outer + bore hole), not 2"
    );
    let total_contours: usize = harness.state().nest_job().parts[0]
        .parts
        .iter()
        .map(|p| p.contours.len())
        .sum();
    assert_eq!(
        total_contours, 2,
        "gear_ring NestPart must hold 2 contours (outer R=60 + inner bore R=25)"
    );
}

#[test]
fn nest_import_part_dxf_open_rect_repairs_micro_gaps_into_single_closed_contour() {
    let dir = tempdir().unwrap();
    let rect_path = dir.path().join("open_rect.dxf");
    write_open_rect_dxf(&rect_path);

    let mut harness = make_harness(dir.path(), egui::vec2(1440.0, 960.0));
    harness
        .state_mut()
        .enqueue_file_dialog_paths([rect_path.clone()]);
    assert!(harness.state_mut().dispatch_command("nest.import_part"));
    harness.run_steps(3);
    accept_import_review_if_open(&mut harness);

    assert_eq!(
        harness.state().nest_job().parts.len(),
        1,
        "open_rect.dxf with 0.03 mm corner gaps must import and merge into 1 NestPart"
    );
    let contours: Vec<&Contour> = harness.state().nest_job().parts[0]
        .parts
        .iter()
        .flat_map(|p| p.contours.iter())
        .collect();
    assert_eq!(
        contours.len(),
        1,
        "4 exploded LINE segments within 0.05 mm tolerance must merge into 1 contour"
    );
    assert!(
        contours[0].closed,
        "repaired rectangle contour must be marked closed"
    );
}

#[test]
fn nest_import_part_multi_file_loads_both_ring_and_repaired_rect() {
    let dir = tempdir().unwrap();
    let gear_path = dir.path().join("gear_ring.dxf");
    let rect_path = dir.path().join("open_rect.dxf");
    write_gear_ring_dxf(&gear_path);
    write_open_rect_dxf(&rect_path);

    let mut harness = make_harness(dir.path(), egui::vec2(1440.0, 960.0));
    harness
        .state_mut()
        .enqueue_file_dialog_paths([gear_path, rect_path]);
    assert!(harness.state_mut().dispatch_command("nest.import_part"));
    harness.run_steps(3);
    accept_import_review_if_open(&mut harness);

    assert!(
        harness.state().pending_file_dialog_paths().is_empty(),
        "nest.import_part must consume all queued multi-select file paths"
    );
    assert_eq!(
        harness.state().nest_job().parts.len(),
        2,
        "importing gear_ring.dxf + open_rect.dxf must yield 2 NestParts"
    );
    let mut contour_counts: Vec<usize> = harness
        .state()
        .nest_job()
        .parts
        .iter()
        .map(|np| np.parts.iter().map(|p| p.contours.len()).sum())
        .collect();
    contour_counts.sort();
    assert_eq!(
        contour_counts,
        vec![1, 2],
        "expected 1 closed rect contour and 2 gear_ring contours (outer+hole)"
    );
}

#[test]
fn nest_import_part_dialog_reports_real_findings_count_for_open_geometry() {
    let dir = tempdir().unwrap();
    let rect_path = dir.path().join("open_rect.dxf");
    write_open_rect_dxf(&rect_path);

    let mut harness = make_harness(dir.path(), egui::vec2(1440.0, 960.0));
    harness.state_mut().enqueue_file_dialog_paths([rect_path]);
    assert!(harness.state_mut().dispatch_command("nest.import_part"));
    harness.run_steps(3);

    assert!(
        harness.state().dialogs.import_review.findings_count > 0,
        "ImportReviewDialog must populate real geometry findings_count > 0 for open_rect.dxf"
    );
}

// =========================================================================
// 3. Design -> Nest -> Multi-Sheet -> True-Shape Concave/Hole & .nestproj
// =========================================================================

#[test]
fn nest_add_part_transfers_design_document_parts_to_nest_job() {
    let dir = tempdir().unwrap();
    let mut app = make_app_with_data_dir(dir.path());
    app.document_mut().parts = vec![
        Part::new(
            "L_Bracket",
            vec![l_bracket_contour(200.0, 140.0)],
            Craft::default(),
        ),
        Part::new(
            "Ring_90mm_Bore",
            vec![
                circle_contour(70.0, 70.0, 70.0),
                circle_contour(70.0, 70.0, 45.0),
            ],
            Craft::default(),
        ),
        Part::new(
            "Plug_40x40",
            vec![rect_contour(0.0, 0.0, 40.0, 40.0)],
            Craft::default(),
        ),
    ];
    app.sync_document_to_scene();

    assert!(app.dispatch_command("nest.add_part"));
    assert_eq!(
        app.nest_job().parts.len(),
        3,
        "nest.add_part must transfer all 3 Design Document parts into nest_job.parts"
    );
}

#[test]
fn nest_canvas_renders_concave_l_shape_via_accurate_triangulated_mesh_not_convex_polygon() {
    let dir = tempdir().unwrap();
    let mut harness = make_harness(dir.path(), egui::vec2(1440.0, 960.0));
    {
        let app = harness.state_mut();
        app.workspaces.nest.sheet_width_mm = 350.0;
        app.workspaces.nest.sheet_height_mm = 250.0;
        *app.nest_job_mut() = NestJob {
            parts: vec![NestPart {
                id: 1,
                name: "L_Bracket".to_string(),
                parts: vec![Part::new(
                    "L_Bracket",
                    vec![l_bracket_contour(200.0, 140.0)],
                    Craft::default(),
                )],
                quantity: 1,
                allow_mirror: false,
                rotations_deg: vec![0.0],
                allow_in_hole: false,
            }],
            sheets: vec![NestSheet {
                id: 1,
                name: "Sheet 1".to_string(),
                width: 350.0,
                height: 250.0,
                quantity: 1,
                boundary: None,
                holes: Vec::new(),
            }],
            result: Default::default(),
        };
        app.set_workspace(WorkspaceId::Nest);
        app.run_nesting();
    }
    harness.run_steps(3);

    let shapes = &harness.output().shapes;
    let convex_filled = collect_filled_convex_paths(shapes);
    assert_eq!(
        convex_filled, 0,
        "SheetCanvas must not fill concave L-shapes with Shape::convex_polygon (found {convex_filled} filled PathShapes)"
    );

    let meshes = collect_filled_meshes(shapes);
    let has_accurate_l_mesh = meshes.iter().any(|&(tri_count, tri_area, bbox_area)| {
        let ratio = tri_area / bbox_area;
        // True L-shape ratio = 20400/40000 = 0.51; convex hull would be 30200/40000 = 0.755.
        tri_count >= 4 && (ratio - 0.51).abs() < 0.06
    });
    assert!(
        has_accurate_l_mesh,
        "expected triangulated Shape::Mesh for L-bracket with area ratio ~0.51 (not convex hull ~0.755); meshes={meshes:?}"
    );
}

#[test]
fn nest_multi_sheet_switching_updates_sheet_view_to_sheet_2_layout() {
    let dir = tempdir().unwrap();
    let mut harness = make_harness(dir.path(), egui::vec2(1440.0, 960.0));
    {
        let app = harness.state_mut();
        app.workspaces.nest.sheet_width_mm = 350.0;
        app.workspaces.nest.sheet_height_mm = 250.0;
        *app.nest_job_mut() = NestJob {
            parts: vec![
                NestPart {
                    id: 1,
                    name: "L_Bracket".to_string(),
                    parts: vec![Part::new(
                        "L_Bracket",
                        vec![l_bracket_contour(200.0, 140.0)],
                        Craft::default(),
                    )],
                    quantity: 2,
                    allow_mirror: false,
                    rotations_deg: vec![0.0, 90.0, 180.0, 270.0],
                    allow_in_hole: false,
                },
                NestPart {
                    id: 2,
                    name: "Ring_90mm".to_string(),
                    parts: vec![Part::new(
                        "Ring_90mm",
                        vec![
                            circle_contour(70.0, 70.0, 70.0),
                            circle_contour(70.0, 70.0, 45.0),
                        ],
                        Craft::default(),
                    )],
                    quantity: 2,
                    allow_mirror: false,
                    rotations_deg: vec![0.0],
                    allow_in_hole: false,
                },
                NestPart {
                    id: 3,
                    name: "Plug_40x40".to_string(),
                    parts: vec![Part::new(
                        "Plug_40x40",
                        vec![rect_contour(0.0, 0.0, 40.0, 40.0)],
                        Craft::default(),
                    )],
                    quantity: 2,
                    allow_mirror: false,
                    rotations_deg: vec![0.0, 90.0],
                    allow_in_hole: true,
                },
            ],
            sheets: vec![
                NestSheet {
                    id: 1,
                    name: "Sheet 1".to_string(),
                    width: 350.0,
                    height: 250.0,
                    quantity: 1,
                    boundary: None,
                    holes: Vec::new(),
                },
                NestSheet {
                    id: 2,
                    name: "Sheet 2".to_string(),
                    width: 400.0,
                    height: 280.0,
                    quantity: 1,
                    boundary: None,
                    holes: Vec::new(),
                },
            ],
            result: Default::default(),
        };
        app.set_workspace(WorkspaceId::Nest);
        app.run_nesting();
        assert!(
            app.nest_job().result.layouts.len() >= 2,
            "expected multi-sheet result (>= 2 layouts), got {}",
            app.nest_job().result.layouts.len()
        );
    }
    harness.run_steps(3);

    let sheet2_tab = harness
        .query_by_label_contains("Sheet 2")
        .or_else(|| harness.query_by_label_contains("2 / 2"))
        .expect("Nest workspace must expose Sheet 2 selector tab for multi-sheet layouts");
    sheet2_tab.click();
    harness.run_steps(3);

    assert!(
        (harness.state().sheet_view().width_mm - 400.0).abs() < 1e-3
            && (harness.state().sheet_view().height_mm - 280.0).abs() < 1e-3,
        "switching to Sheet 2 must update SheetView dimensions to 400x280 mm (got {}x{})",
        harness.state().sheet_view().width_mm,
        harness.state().sheet_view().height_mm
    );
}

#[test]
fn nest_part_in_hole_places_plug_inside_ring_bore_and_exposes_ui_toggle() {
    let dir = tempdir().unwrap();
    let mut harness = make_harness(dir.path(), egui::vec2(1440.0, 960.0));
    {
        let app = harness.state_mut();
        app.workspaces.nest.sheet_width_mm = 160.0;
        app.workspaces.nest.sheet_height_mm = 160.0;
        *app.nest_job_mut() = NestJob {
            parts: vec![
                NestPart {
                    id: 1,
                    name: "BigRing".to_string(),
                    parts: vec![Part::new(
                        "BigRing",
                        vec![
                            circle_contour(70.0, 70.0, 70.0),
                            circle_contour(70.0, 70.0, 45.0),
                        ],
                        Craft::default(),
                    )],
                    quantity: 1,
                    allow_mirror: false,
                    rotations_deg: vec![0.0],
                    allow_in_hole: false,
                },
                NestPart {
                    id: 2,
                    name: "HolePlug".to_string(),
                    parts: vec![Part::new(
                        "HolePlug",
                        vec![rect_contour(0.0, 0.0, 40.0, 40.0)],
                        Craft::default(),
                    )],
                    quantity: 1,
                    allow_mirror: false,
                    rotations_deg: vec![0.0],
                    allow_in_hole: true,
                },
            ],
            sheets: vec![NestSheet {
                id: 1,
                name: "TightSheet".to_string(),
                width: 160.0,
                height: 160.0,
                quantity: 1,
                boundary: None,
                holes: Vec::new(),
            }],
            result: Default::default(),
        };
        app.set_workspace(WorkspaceId::Nest);
        app.run_nesting();
    }
    harness.run_steps(3);

    // Solver must place both the ring and the plug inside its 90 mm bore.
    assert_eq!(
        harness.state().nest_job().result.placed.get(&1).copied(),
        Some(1)
    );
    assert_eq!(
        harness.state().nest_job().result.placed.get(&2).copied(),
        Some(1)
    );
    let layout = &harness.state().nest_job().result.layouts[0];
    let ring_pl = layout.placements.iter().find(|p| p.part_id == 1).unwrap();
    let plug_pl = layout.placements.iter().find(|p| p.part_id == 2).unwrap();
    let ring_center = ring_pl.apply(Point::new(70.0, 70.0));
    let plug_center = plug_pl.apply(Point::new(20.0, 20.0));
    assert!(
        ring_center.dist_to(plug_center) < 45.0,
        "HolePlug center ({plug_center:?}) must sit inside BigRing 45mm bore around ({ring_center:?})"
    );

    // UI must expose editable part-in-hole control in the Nest workspace (avoid matching "HolePlug").
    assert!(
        any_label_contains(&harness, "in hole")
            || any_label_contains(&harness, "In hole")
            || any_label_contains(&harness, "part-in-part")
            || any_label_contains(&harness, "Part-in-part")
            || any_label_contains(&harness, "allow_in_hole"),
        "Nest workspace must expose an editable allow_in_hole / part-in-part option"
    );
}

#[test]
fn nest_project_save_as_and_open_round_trips_via_file_dialog_queue() {
    let dir = tempdir().unwrap();
    let proj_path = dir.path().join("shop_job.nestproj");
    let mut app = make_app_with_data_dir(dir.path());
    app.workspaces.nest.sheet_width_mm = 600.0;
    app.workspaces.nest.sheet_height_mm = 400.0;
    *app.nest_job_mut() = NestJob {
        parts: vec![
            NestPart {
                id: 1,
                name: "GussetA".to_string(),
                parts: vec![Part::new(
                    "GussetA",
                    vec![rect_contour(0.0, 0.0, 120.0, 80.0)],
                    Craft::default(),
                )],
                quantity: 3,
                allow_mirror: false,
                rotations_deg: vec![0.0, 90.0],
                allow_in_hole: false,
            },
            NestPart {
                id: 2,
                name: "SpacerB".to_string(),
                parts: vec![Part::new(
                    "SpacerB",
                    vec![rect_contour(0.0, 0.0, 60.0, 40.0)],
                    Craft::default(),
                )],
                quantity: 5,
                allow_mirror: false,
                rotations_deg: vec![0.0, 90.0, 180.0, 270.0],
                allow_in_hole: true,
            },
        ],
        sheets: vec![
            NestSheet {
                id: 1,
                name: "Sheet 1".to_string(),
                width: 600.0,
                height: 400.0,
                quantity: 2,
                boundary: None,
                holes: Vec::new(),
            },
            NestSheet {
                id: 2,
                name: "Sheet 2".to_string(),
                width: 500.0,
                height: 300.0,
                quantity: 1,
                boundary: None,
                holes: Vec::new(),
            },
        ],
        result: Default::default(),
    };
    app.run_nesting();
    let expected_placements: usize = app
        .nest_job()
        .result
        .layouts
        .iter()
        .map(|l| l.placements.len())
        .sum();
    assert!(expected_placements >= 8);

    app.enqueue_file_dialog_paths([proj_path.clone()]);
    assert!(app.dispatch_command("nest.save_as"));
    assert!(
        proj_path.is_file() && std::fs::metadata(&proj_path).unwrap().len() > 0,
        "nest.save_as must write a non-empty .nestproj file to the queued path"
    );

    let mut reopened = make_app_with_data_dir(dir.path());
    reopened.enqueue_file_dialog_paths([proj_path]);
    assert!(reopened.dispatch_command("nest.open"));
    assert_eq!(reopened.nest_job().parts.len(), 2);
    assert_eq!(reopened.nest_job().parts[0].quantity, 3);
    assert_eq!(reopened.nest_job().parts[1].quantity, 5);
    assert_eq!(reopened.nest_job().sheets.len(), 2);
    let reopened_placements: usize = reopened
        .nest_job()
        .result
        .layouts
        .iter()
        .map(|l| l.placements.len())
        .sum();
    assert_eq!(reopened_placements, expected_placements);
}

// =========================================================================
// 4. Nest -> Design / Run / Queue Handoff
// =========================================================================

#[test]
fn nest_to_main_applies_selected_sheet_with_nest_metadata_and_is_undoable() {
    let dir = tempdir().unwrap();
    let mut harness = make_harness(dir.path(), egui::vec2(1440.0, 960.0));
    {
        let app = harness.state_mut();
        app.workspaces.nest.sheet_width_mm = 260.0;
        app.workspaces.nest.sheet_height_mm = 200.0;
        app.document_mut().parts = vec![Part::new(
            "OriginalDocPart",
            vec![rect_contour(0.0, 0.0, 50.0, 50.0)],
            Craft::default(),
        )];
        app.sync_document_to_scene();
        *app.nest_job_mut() = NestJob {
            parts: vec![NestPart {
                id: 1,
                name: "BigPlate".to_string(),
                parts: vec![Part::new(
                    "BigPlate",
                    vec![rect_contour(0.0, 0.0, 220.0, 160.0)],
                    Craft::default(),
                )],
                quantity: 2,
                allow_mirror: false,
                rotations_deg: vec![0.0],
                allow_in_hole: false,
            }],
            sheets: vec![NestSheet {
                id: 1,
                name: "Sheet".to_string(),
                width: 260.0,
                height: 200.0,
                quantity: 3,
                boundary: None,
                holes: Vec::new(),
            }],
            result: Default::default(),
        };
        app.set_workspace(WorkspaceId::Nest);
        app.run_nesting();
        assert_eq!(app.nest_job().result.layouts.len(), 2);
    }
    harness.run_steps(3);

    let sheet2 = harness
        .query_by_label_contains("Sheet 2")
        .or_else(|| harness.query_by_label_contains("2 / 2"))
        .expect("Nest UI must offer Sheet 2 tab before applying single sheet to Design");
    sheet2.click();
    harness.run_steps(2);

    assert!(harness.state_mut().dispatch_command("nest.to_main"));
    assert_eq!(harness.state().workspaces.active, WorkspaceId::Design);
    assert_eq!(
        harness.state().document().parts.len(),
        1,
        "nest.to_main must apply only the selected sheet (1 part on Sheet 2), not dump all sheets"
    );
    assert!(
        harness.state().document().parts[0]
            .extra
            .contains_key("nest"),
        "applied nested Part must retain extra[\"nest\"] metadata"
    );

    assert!(harness.state_mut().dispatch_command("edit.undo"));
    assert_eq!(
        harness.state().document().parts.len(),
        1,
        "edit.undo must restore the prior Document"
    );
    assert_eq!(
        harness.state().document().parts[0].name,
        "OriginalDocPart",
        "edit.undo after nest.to_main must restore OriginalDocPart"
    );
}

#[test]
fn nest_send_queue_persists_deduplicated_sheets_and_stays_disarmed() {
    let dir = tempdir().unwrap();
    let mut harness = make_harness(dir.path(), egui::vec2(1440.0, 960.0));
    {
        let app = harness.state_mut();
        app.workspaces.nest.sheet_width_mm = 260.0;
        app.workspaces.nest.sheet_height_mm = 200.0;
        *app.nest_job_mut() = NestJob {
            parts: vec![NestPart {
                id: 1,
                name: "IdenticalPlate".to_string(),
                parts: vec![Part::new(
                    "IdenticalPlate",
                    vec![rect_contour(0.0, 0.0, 220.0, 160.0)],
                    Craft::default(),
                )],
                quantity: 2,
                allow_mirror: false,
                rotations_deg: vec![0.0],
                allow_in_hole: false,
            }],
            sheets: vec![NestSheet {
                id: 1,
                name: "StdSheet".to_string(),
                width: 260.0,
                height: 200.0,
                quantity: 3,
                boundary: None,
                holes: Vec::new(),
            }],
            result: Default::default(),
        };
        app.set_workspace(WorkspaceId::Nest);
        app.run_nesting();
        assert_eq!(app.nest_job().result.layouts.len(), 2);
    }
    harness.run_steps(3);

    harness.get_by_label("Send to Queue").click();
    harness.run_steps(3);

    assert!(
        !harness
            .state()
            .log_lines()
            .iter()
            .any(|l| l.contains("Unknown command: nest.send_queue")),
        "nest.send_queue must be handled, not logged as Unknown command"
    );
    assert_eq!(
        harness.state().safety.safety_state,
        SafetyState::Disarmed,
        "sending sheets to queue must leave machine Disarmed awaiting operator confirmation"
    );
    assert!(!harness.state().run_canvas().laser_firing);

    let queue_path = dir.path().join("production").join("queue.json");
    assert!(
        queue_path.is_file(),
        "Send to Queue must persist {}",
        queue_path.display()
    );
    let qjson: Value = serde_json::from_slice(&std::fs::read(&queue_path).unwrap()).unwrap();
    let entries = qjson
        .get("entries")
        .or_else(|| qjson.get("items"))
        .and_then(|v| v.as_array())
        .or_else(|| qjson.as_array())
        .expect("queue.json must contain an array of entries");
    assert_eq!(
        entries.len(),
        1,
        "two identical nested sheets must be deduplicated into 1 queue entry with quantity=2; got {entries:?}"
    );
    let qty = entries[0]
        .get("sheets_total")
        .or_else(|| entries[0].get("quantity"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    assert_eq!(
        qty, 2,
        "deduplicated queue entry must have quantity/sheets_total == 2"
    );
}

#[test]
fn nest_open_sheet_in_run_switches_to_run_without_starting_motion() {
    let dir = tempdir().unwrap();
    let mut harness = make_harness(dir.path(), egui::vec2(1440.0, 960.0));
    {
        let app = harness.state_mut();
        app.workspaces.nest.sheet_width_mm = 260.0;
        app.workspaces.nest.sheet_height_mm = 200.0;
        *app.nest_job_mut() = NestJob {
            parts: vec![NestPart {
                id: 1,
                name: "PlateRun".to_string(),
                parts: vec![Part::new(
                    "PlateRun",
                    vec![rect_contour(0.0, 0.0, 220.0, 160.0)],
                    Craft::default(),
                )],
                quantity: 2,
                allow_mirror: false,
                rotations_deg: vec![0.0],
                allow_in_hole: false,
            }],
            sheets: vec![NestSheet {
                id: 1,
                name: "StdSheet".to_string(),
                width: 260.0,
                height: 200.0,
                quantity: 3,
                boundary: None,
                holes: Vec::new(),
            }],
            result: Default::default(),
        };
        app.set_workspace(WorkspaceId::Nest);
        app.run_nesting();
    }
    harness.run_steps(3);

    let open_btn = harness
        .query_by_label_contains("Open sheet")
        .or_else(|| harness.query_by_label_contains("Open in Run"))
        .expect("Nest workspace must provide an 'Open sheet n of N in Run' action button");
    open_btn.click();
    harness.run_steps(3);

    assert_eq!(harness.state().workspaces.active, WorkspaceId::Run);
    assert_eq!(harness.state().safety.safety_state, SafetyState::Disarmed);
    assert!(!harness.state().run_canvas().laser_firing);
}

// =========================================================================
// 5. Orders Workspace & CSV / Plugin Intake
// =========================================================================

#[test]
fn orders_workspace_empty_data_dir_has_no_hardcoded_ord_1042_rows() {
    let dir = tempdir().unwrap();
    let mut harness = make_harness(dir.path(), egui::vec2(1440.0, 960.0));
    harness.state_mut().set_workspace(WorkspaceId::Nest);
    harness.state_mut().workspaces.nest.sub_tab = 1; // Orders
    harness.run_steps(3);

    for fake_id in ["ORD-1042", "ORD-1043", "ORD-1044"] {
        assert!(
            !any_label_contains(&harness, fake_id),
            "empty Orders workspace must not display hardcoded placeholder order '{fake_id}'"
        );
    }
}

#[test]
fn orders_parse_parts_csv_service_supports_semicolon_german_headers_urgent_and_ddmmyyyy() {
    let dir = tempdir().unwrap();
    let csv_path = dir.path().join("orders_de.csv");
    let raw = write_german_orders_csv(&csv_path, "bracket_de.dxf", "flange_de.dxf");

    let parsed = parse_parts_csv(&raw).expect("parse German semicolon CSV");
    assert!(
        parsed.errors.is_empty(),
        "expected zero CSV errors for valid German semicolon CSV, got {:?}",
        parsed.errors
    );
    assert_eq!(parsed.lines.len(), 2, "expected 2 order lines");
    assert_eq!(parsed.lines[0].file, "bracket_de.dxf");
    assert_eq!(parsed.lines[0].quantity, 10);
    assert!((parsed.lines[0].thickness_mm - 3.0).abs() < 1e-9);
    assert_eq!(parsed.lines[0].customer, "Firma A");
    assert_eq!(parsed.lines[0].order_ref, "AUF-900");
    assert_eq!(parsed.lines[0].due, "2026-12-31");
    assert_eq!(
        parsed.lines[0].priority, 2,
        "'urgent' must map to priority 2"
    );
    assert_eq!(parsed.lines[1].priority, 1, "'high' must map to priority 1");
}

#[test]
fn orders_import_csv_displays_rows_and_persists_across_restart() {
    let dir = tempdir().unwrap();
    let dxf_a = dir.path().join("bracket_de.dxf");
    let dxf_b = dir.path().join("flange_de.dxf");
    write_simple_dxf(&dxf_a, 120.0, 80.0);
    write_simple_dxf(&dxf_b, 90.0, 90.0);
    let csv_path = dir.path().join("orders_de.csv");
    write_german_orders_csv(&csv_path, dxf_a.to_str().unwrap(), dxf_b.to_str().unwrap());

    let mut harness = make_harness(dir.path(), egui::vec2(1440.0, 960.0));
    harness.state_mut().set_workspace(WorkspaceId::Nest);
    harness.state_mut().workspaces.nest.sub_tab = 1;
    harness.state_mut().enqueue_file_dialog_paths([csv_path]);
    assert!(harness.state_mut().dispatch_command("orders.import_csv"));
    harness.run_steps(3);

    assert!(any_label_contains(&harness, "AUF-900"));
    assert!(any_label_contains(&harness, "AUF-901"));
    assert!(any_label_contains(&harness, "2026-12-31"));
    assert!(any_label_contains(&harness, "Firma A"));

    let orders_json = dir.path().join("production").join("orders.json");
    assert!(
        orders_json.is_file(),
        "orders.import_csv must persist {}",
        orders_json.display()
    );

    // Fresh app instance sharing data_dir must reload persisted orders.
    let mut restarted = make_harness(dir.path(), egui::vec2(1440.0, 960.0));
    restarted.state_mut().set_workspace(WorkspaceId::Nest);
    restarted.state_mut().workspaces.nest.sub_tab = 1;
    restarted.run_steps(3);
    assert!(
        any_label_contains(&restarted, "AUF-900"),
        "persisted orders must reappear in Orders UI after restart"
    );
}

#[test]
fn orders_filter_by_material_thickness_and_send_to_nest_attaches_order_ref() {
    let dir = tempdir().unwrap();
    let dxf_a = dir.path().join("bracket_de.dxf");
    let dxf_b = dir.path().join("flange_de.dxf");
    write_simple_dxf(&dxf_a, 120.0, 80.0);
    write_simple_dxf(&dxf_b, 90.0, 90.0);
    let csv_path = dir.path().join("orders_de.csv");
    write_german_orders_csv(&csv_path, dxf_a.to_str().unwrap(), dxf_b.to_str().unwrap());

    let mut harness = make_harness(dir.path(), egui::vec2(1440.0, 960.0));
    harness.state_mut().set_workspace(WorkspaceId::Nest);
    harness.state_mut().workspaces.nest.sub_tab = 1;
    harness.state_mut().enqueue_file_dialog_paths([csv_path]);
    assert!(harness.state_mut().dispatch_command("orders.import_csv"));
    harness.run_steps(3);

    // Select the SS304 / 3 mm material×thickness group before sending to Nest.
    let group_btn = harness
        .query_by_label_contains("SS304 ·")
        .expect("Orders UI must expose material x thickness group selector for SS304");
    group_btn.click();
    harness.run_steps(2);

    assert!(harness.state_mut().dispatch_command("orders.to_nest"));
    harness.run_steps(3);

    assert_eq!(
        harness.state().nest_job().parts.len(),
        1,
        "orders.to_nest on selected SS304 3.0mm group must load only bracket_de.dxf"
    );
    let np = &harness.state().nest_job().parts[0];
    assert_eq!(np.quantity, 10);
    let order_meta = np
        .parts
        .iter()
        .find_map(|p| p.extra.get("order"))
        .expect("NestPart loaded from orders.to_nest must attach Part.extra[\"order\"]");
    assert!(
        order_meta.to_string().contains("AUF-900"),
        "Part.extra[\"order\"] must carry order_ref AUF-900; got {order_meta}"
    );
}

// =========================================================================
// 6. Intake Approval Inbox & Remnant Library Lifecycle
// =========================================================================

#[test]
fn approval_ui_empty_data_dir_hides_hardcoded_demo_jobs() {
    let dir = tempdir().unwrap();
    let mut harness = make_harness(dir.path(), egui::vec2(1440.0, 960.0));
    harness.state_mut().set_workspace(WorkspaceId::Run);
    harness.run_steps(3);

    for fake_job in ["Bracket_SS304_3mm", "Flange_Al5052_2mm"] {
        assert!(
            !any_label_contains(&harness, fake_job),
            "empty Run/Approval UI must not display hardcoded demo job '{fake_job}'"
        );
    }
}

#[test]
fn approval_inbox_disk_submission_approve_moves_to_queue_and_reject_deletes_upload() {
    let dir = tempdir().unwrap();
    let inbox_dir = dir.path().join("production").join("inbox");
    let files_dir = inbox_dir.join("files");
    std::fs::create_dir_all(&files_dir).unwrap();

    let file_a = files_dir.join("ext_part_a.dxf");
    let file_b = files_dir.join("ext_part_b.dxf");
    write_simple_dxf(&file_a, 80.0, 50.0);
    write_simple_dxf(&file_b, 90.0, 60.0);

    let sub_a = json!({
        "id": "intake_a",
        "name": "External_Bracket_A",
        "path": file_a.to_str().unwrap(),
        "quantity": 2,
        "material": "SS304",
        "thickness_mm": 3.0,
        "sheet": "3000x1500",
        "note": "Urgent API job",
        "reference": "ERP-101",
        "source": "api",
        "client": "127.0.0.1",
        "submitted": 1_760_000_000.0,
        "upload": true
    });
    let sub_b = json!({
        "id": "intake_b",
        "name": "External_Reject_B",
        "path": file_b.to_str().unwrap(),
        "quantity": 1,
        "material": "Al5052",
        "thickness_mm": 2.0,
        "sheet": "2000x1000",
        "note": "Wrong thickness",
        "reference": "ERP-102",
        "source": "api",
        "client": "127.0.0.1",
        "submitted": 1_760_000_001.0,
        "upload": true
    });
    std::fs::write(
        inbox_dir.join("intake_a.json"),
        serde_json::to_vec_pretty(&sub_a).unwrap(),
    )
    .unwrap();
    std::fs::write(
        inbox_dir.join("intake_b.json"),
        serde_json::to_vec_pretty(&sub_b).unwrap(),
    )
    .unwrap();

    let mut harness = make_harness(dir.path(), egui::vec2(1440.0, 960.0));
    harness.state_mut().set_workspace(WorkspaceId::Run);
    harness.run_steps(4);

    assert!(
        any_label_contains(&harness, "External_Bracket_A"),
        "Approval UI must load disk inbox submission External_Bracket_A"
    );
    assert!(
        any_label_contains(&harness, "External_Reject_B"),
        "Approval UI must load disk inbox submission External_Reject_B"
    );

    // Approve first job -> moves to queue.json, machine stays Disarmed.
    harness.get_by_label_contains("External_Bracket_A").click();
    harness.run_steps(2);
    harness.get_by_label("Approve").click();
    harness.run_steps(3);
    assert_eq!(harness.state().safety.safety_state, SafetyState::Disarmed);

    let queue_path = dir.path().join("production").join("queue.json");
    assert!(
        queue_path.is_file(),
        "approving intake job must move it into persisted queue.json"
    );
    let q_text = std::fs::read_to_string(&queue_path).unwrap();
    assert!(
        q_text.contains("External_Bracket_A"),
        "queue.json must contain approved job External_Bracket_A"
    );

    // Reject second job -> removes staged upload file from disk.
    harness.get_by_label_contains("External_Reject_B").click();
    harness.run_steps(2);
    harness.get_by_label("Reject").click();
    harness.run_steps(3);
    assert!(
        !file_b.exists(),
        "rejecting uploaded intake submission must delete staged upload {}",
        file_b.display()
    );
}

#[test]
fn remnant_library_loads_r0001_defect_hole_and_nests_avoiding_hole() {
    let dir = tempdir().unwrap();
    let prod_dir = dir.path().join("production");
    std::fs::create_dir_all(&prod_dir).unwrap();
    let remnants_json = json!({
        "format": "rslaser-remnants/1",
        "next": 2,
        "remnants": [{
            "id": "R-0001",
            "material": "SS304",
            "thickness_mm": 3.0,
            "status": "available",
            "location": "Rack A1",
            "source": "Job-Prior",
            "rings": [
                [[0.0, 0.0], [400.0, 0.0], [400.0, 300.0], [0.0, 300.0]],
                [[150.0, 80.0], [250.0, 80.0], [250.0, 220.0], [150.0, 220.0]]
            ]
        }]
    });
    std::fs::write(
        prod_dir.join("remnants.json"),
        serde_json::to_vec_pretty(&remnants_json).unwrap(),
    )
    .unwrap();

    let mut harness = make_harness(dir.path(), egui::vec2(1440.0, 960.0));
    harness.state_mut().set_workspace(WorkspaceId::Nest);
    harness.run_steps(3);

    // Remnant R-0001 must be offered as stock in the Nest workspace.
    let rem_item = harness
        .query_by_label_contains("R-0001")
        .expect("Nest workspace must list available remnant R-0001 from remnants.json");
    rem_item.click();
    harness.run_steps(2);

    // Add eight 60x60 parts and run nesting on remnant stock.
    harness.state_mut().nest_job_mut().parts = vec![NestPart {
        id: 1,
        name: "Tile60".to_string(),
        parts: vec![Part::new(
            "Tile60",
            vec![rect_contour(0.0, 0.0, 60.0, 60.0)],
            Craft::default(),
        )],
        quantity: 8,
        allow_mirror: false,
        rotations_deg: vec![0.0],
        allow_in_hole: false,
    }];
    harness.state_mut().run_nesting();
    harness.run_steps(2);

    let defect_hole = [[150.0, 80.0], [250.0, 80.0], [250.0, 220.0], [150.0, 220.0]];
    let outer = [[0.0, 0.0], [400.0, 0.0], [400.0, 300.0], [0.0, 300.0]];
    let layout = harness
        .state()
        .nest_job()
        .result
        .layouts
        .first()
        .expect("expected layout on remnant R-0001");
    assert!(!layout.placements.is_empty());

    let tile_ring = contour_ring(&rect_contour(0.0, 0.0, 60.0, 60.0), 0.5);
    for pl in &layout.placements {
        for xy in &tile_ring {
            let p = pl.apply(Point::new(xy[0], xy[1]));
            assert!(
                point_in_ring([p.x, p.y], &outer),
                "placed point ({}, {}) escaped remnant R-0001 exterior",
                p.x,
                p.y
            );
            assert!(
                !point_in_ring([p.x, p.y], &defect_hole),
                "placed point ({}, {}) intruded into remnant R-0001 defect hole",
                p.x,
                p.y
            );
        }
    }
}

#[test]
fn remnant_capture_from_nested_sheet_creates_r0001_with_staircase_rings() {
    let dir = tempdir().unwrap();
    let mut harness = make_harness(dir.path(), egui::vec2(1440.0, 960.0));
    {
        let app = harness.state_mut();
        app.workspaces.nest.sheet_width_mm = 500.0;
        app.workspaces.nest.sheet_height_mm = 300.0;
        *app.nest_job_mut() = NestJob {
            parts: vec![NestPart {
                id: 1,
                name: "CornerBlock".to_string(),
                parts: vec![Part::new(
                    "CornerBlock",
                    vec![rect_contour(0.0, 0.0, 150.0, 150.0)],
                    Craft::default(),
                )],
                quantity: 1,
                allow_mirror: false,
                rotations_deg: vec![0.0],
                allow_in_hole: false,
            }],
            sheets: vec![NestSheet {
                id: 1,
                name: "Sheet 1".to_string(),
                width: 500.0,
                height: 300.0,
                quantity: 1,
                boundary: None,
                holes: Vec::new(),
            }],
            result: Default::default(),
        };
        app.set_workspace(WorkspaceId::Nest);
        app.run_nesting();
    }
    harness.run_steps(3);

    let capture_btn = harness
        .query_by_label_contains("Save remnant")
        .or_else(|| harness.query_by_label_contains("Capture remnant"))
        .expect("Nest workspace must expose a button to capture leftover remnant");
    capture_btn.click();
    harness.run_steps(3);

    let remnants_path = dir.path().join("production").join("remnants.json");
    assert!(
        remnants_path.is_file(),
        "capturing remnant must persist {}",
        remnants_path.display()
    );
    let data: Value = serde_json::from_slice(&std::fs::read(&remnants_path).unwrap()).unwrap();
    let list = data["remnants"].as_array().expect("remnants array");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["id"].as_str(), Some("R-0001"));
    let rings = list[0]["rings"].as_array().expect("remnant rings array");
    assert!(!rings.is_empty() && rings[0].as_array().unwrap().len() >= 4);
}

// =========================================================================
// 7. Production Report Workspace & Real CSV / A4 PDF Exports
// =========================================================================

#[test]
fn report_workspace_empty_data_dir_shows_zeroes_not_hardcoded_demo_metrics() {
    let dir = tempdir().unwrap();
    let mut harness = make_harness(dir.path(), egui::vec2(1440.0, 960.0));
    harness.state_mut().set_workspace(WorkspaceId::Report);
    harness.run_steps(3);

    assert!(
        harness.state().day_chart().bars.is_empty(),
        "empty Report ledger must yield empty day_chart().bars, not 30 synthetic (d*17)%41 bars"
    );
    for fake in [
        "128",
        "1,482 m",
        "34.6 h",
        "76.4 %",
        "98.2 %",
        "18.4 m³",
        "6m 14s",
        "Bracket_SS304",
        "Flange_Al5052",
    ] {
        assert!(
            !any_label_contains(&harness, fake),
            "empty Report workspace must not display hardcoded placeholder '{fake}'"
        );
    }
}

#[test]
fn report_workspace_computes_real_ledger_kpis_skips_torn_line_and_shows_alarms() {
    let dir = tempdir().unwrap();
    let _report_dir = seed_production_ledger(dir.path());

    let mut harness = make_harness(dir.path(), egui::vec2(1440.0, 960.0));
    harness.state_mut().set_workspace(WorkspaceId::Report);
    harness.run_steps(3);

    for fake in [
        "128",
        "1,482 m",
        "34.6 h",
        "76.4 %",
        "Bracket_SS304",
        "Flange_Al5052",
    ] {
        assert!(
            !any_label_contains(&harness, fake),
            "Report workspace must replace hardcoded demo metric '{fake}' with real ledger data"
        );
    }

    // 3 distinct past UTC days in Real ledger (torn trailing line skipped, Simulator excluded).
    assert_eq!(
        harness.state().day_chart().bars.len(),
        3,
        "day_chart().bars must reflect the 3 real production days (not 30 synthetic bars)"
    );
    assert!(any_label_contains(&harness, "Panel_Real_01"));
    assert!(any_label_contains(&harness, "Bracket_Real_02"));
    assert!(any_label_contains(&harness, "Gusset_Real_03"));
    assert!(
        !any_label_contains(&harness, "CORRUPT_TORN_LINE"),
        "torn JSONL line must be silently skipped"
    );
    assert!(
        !any_label_contains(&harness, "Sim_Test_04"),
        "Production only must hide Simulator runs by default"
    );
    assert!(
        any_label_contains(&harness, "36.0") || any_label_contains(&harness, "36 m"),
        "expected computed cut length total 36.0 m across the 3 real jobs"
    );
    assert!(
        any_label_contains(&harness, "2 alarms") || any_label_contains(&harness, "401"),
        "expected real alarm count 2 from alarms.jsonl (not hardcoded 3)"
    );
}

#[test]
fn report_workspace_production_only_and_period_filters_update_kpis() {
    let dir = tempdir().unwrap();
    let _report_dir = seed_production_ledger(dir.path());

    let mut harness = make_harness(dir.path(), egui::vec2(1440.0, 960.0));
    harness.state_mut().set_workspace(WorkspaceId::Report);
    harness.run_steps(3);

    assert!(
        harness.state().workspaces.report.real_sources_only,
        "Report workspace must default to Production only = true"
    );
    assert!(
        !any_label_contains(&harness, "Sim_Test_04"),
        "Simulator job must be hidden when Production only is checked"
    );
    assert_eq!(harness.state().day_chart().bars.len(), 3);

    // Toggle "Production only" off -> Simulator job appears (4 total jobs, 80.0 m cut).
    harness.get_by_label("Production only").click();
    harness.run_steps(3);
    assert!(
        !harness.state().workspaces.report.real_sources_only,
        "clicking Production only must disable source filter"
    );
    assert!(
        any_label_contains(&harness, "Sim_Test_04"),
        "unchecking Production only must include Simulator job Sim_Test_04 (4 total jobs)"
    );
    assert!(
        any_label_contains(&harness, "80.0") || any_label_contains(&harness, "80 m"),
        "total cut length including Sim_Test_04 must rise from 36.0 m to 80.0 m"
    );

    // Toggle back on and switch to 7d -> Gusset_Real_03 (12d old) excluded, 2 real jobs remain.
    harness.get_by_label("Production only").click();
    harness.run_steps(2);
    harness.get_by_label("7d").click();
    harness.run_steps(3);
    assert_eq!(
        harness.state().day_chart().bars.len(),
        2,
        "7d Real filter must leave 2 daily bars (today + 2d ago)"
    );
    assert!(!any_label_contains(&harness, "Gusset_Real_03"));
}

#[test]
fn report_workspace_exports_real_utf8_bom_24col_csv_and_pdf14_to_disk() {
    let dir = tempdir().unwrap();
    let _report_dir = seed_production_ledger(dir.path());
    let csv_out = dir.path().join("report.csv");
    let pdf_out = dir.path().join("report.pdf");

    let mut harness = make_harness(dir.path(), egui::vec2(1440.0, 960.0));
    harness.state_mut().set_workspace(WorkspaceId::Report);
    harness.run_steps(3);

    // Export UTF-8-BOM 24-column CSV.
    harness
        .state_mut()
        .enqueue_file_dialog_paths([csv_out.clone()]);
    harness.get_by_label("Export CSV").click();
    harness.run_steps(3);

    assert!(
        csv_out.is_file(),
        "Export CSV must write real file to queued dialog path {}",
        csv_out.display()
    );
    let csv_bytes = std::fs::read(&csv_out).unwrap();
    assert!(
        csv_bytes.starts_with(&[0xEF, 0xBB, 0xBF]),
        "exported CSV must start with UTF-8 BOM (EF BB BF)"
    );
    let csv_text = std::str::from_utf8(&csv_bytes[3..]).expect("valid UTF-8 CSV");
    let header_line = csv_text.lines().next().expect("CSV header line");
    let cols: Vec<&str> = header_line.split(',').collect();
    assert_eq!(
        cols.len(),
        24,
        "exported CSV header must have exactly 24 ledger columns; got {cols:?}"
    );
    assert!(csv_text.contains("Panel_Real_01"));
    assert!(csv_text.contains("Bracket_Real_02"));
    assert!(csv_text.contains("Gusset_Real_03"));
    assert!(
        !csv_text.contains("Sim_Test_04"),
        "Production-only CSV export must exclude Simulator job"
    );

    // Export pure-Rust A4 %PDF-1.4 report.
    harness
        .state_mut()
        .enqueue_file_dialog_paths([pdf_out.clone()]);
    harness.get_by_label("Export A4 PDF").click();
    harness.run_steps(3);

    assert!(
        pdf_out.is_file(),
        "Export A4 PDF must write real file to queued dialog path {}",
        pdf_out.display()
    );
    let pdf_bytes = std::fs::read(&pdf_out).unwrap();
    assert!(
        pdf_bytes.starts_with(b"%PDF-1.4"),
        "exported PDF must start with %PDF-1.4 magic header"
    );
    assert!(
        pdf_bytes.len() > 500,
        "exported A4 PDF must be non-empty (got {} bytes)",
        pdf_bytes.len()
    );
}
