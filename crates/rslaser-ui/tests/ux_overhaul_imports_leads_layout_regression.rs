//! Red-phase regression test suite locking in 4 UX/layout/geometry bug clusters:
//! 1. Two-column plugin workspace modal expands across frames and is not centered.
//! 2. Import/file/export commands must open `FileBrowserModal` when the dialog queue
//!    is empty, and `nest.import_part` must never be hijacked by an enabled
//!    `nest.import` provider plugin (e.g. Onshape) or skip straight to `ImportReview`.
//! 3. Arc (`kind = 2`) and Line+Arc (`kind = 3`) leads must be configurable via
//!    `craft.lead`, rendered as true arc toolpath segments in Design/Run scene sync,
//!    and honored by `DemoController::dry_run` motion (offset pierce point).
//! 4. Chrome and Run workspace must not render duplicate `"Stop"` buttons or duplicate
//!    `"SIMULATOR"` badges.

use egui::{Context, Pos2, RawInput, Rect, ViewportInfo, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use parking_lot::Mutex;
use rslaser_canvas::{CanvasSegment, ToolpathRole};
use rslaser_machine::{DemoController, MachineApi};
use rslaser_model::{
    Contour, Craft, Document, LayerParams, LeadParams, Line, Part, Point, Segment,
};
use rslaser_services::plugin_manager::current_host_platform;
use rslaser_services::usermodes::UserMode;
use rslaser_ui::{AppConfig, AppTheme, RslaserApp, WorkspaceId};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::tempdir;

const WIN_W: f32 = 1280.0;
const WIN_H: f32 = 800.0;

fn new_app(data_dir: &Path, plugins_dir: Option<PathBuf>) -> RslaserApp {
    RslaserApp::new(AppConfig {
        theme: AppTheme::Dark,
        user_mode: UserMode::Engineer,
        demo_mode: false,
        simulator_mode: true,
        enable_native_os_dialogs: false,
        data_dir: Some(data_dir.to_path_buf()),
        plugins_dir,
        restore_enabled_plugins: false,
        ..AppConfig::default()
    })
}

fn build_harness(data_dir: PathBuf, plugins_dir: Option<PathBuf>) -> Harness<'static, RslaserApp> {
    Harness::builder()
        .with_size(vec2(WIN_W, WIN_H))
        .build_eframe(move |cc| {
            RslaserApp::from_creation_context(
                cc,
                AppConfig {
                    theme: AppTheme::Dark,
                    user_mode: UserMode::Engineer,
                    demo_mode: false,
                    simulator_mode: true,
                    enable_native_os_dialogs: false,
                    data_dir: Some(data_dir),
                    plugins_dir,
                    restore_enabled_plugins: false,
                    ..AppConfig::default()
                },
            )
        })
}

fn rect_contour(x: f64, y: f64, w: f64, h: f64) -> Contour {
    Contour::new(
        vec![
            Segment::Line(Line::new(Point::new(x, y), Point::new(x + w, y))),
            Segment::Line(Line::new(Point::new(x + w, y), Point::new(x + w, y + h))),
            Segment::Line(Line::new(Point::new(x + w, y + h), Point::new(x, y + h))),
            Segment::Line(Line::new(Point::new(x, y + h), Point::new(x, y))),
        ],
        true,
    )
}

fn rect_doc(x: f64, y: f64, w: f64, h: f64, speed_mm_s: f64) -> Document {
    let mut doc = Document::default();
    let mut layer = LayerParams::new(0);
    layer.speed = speed_mm_s;
    layer.power_pct = 100.0;
    doc.layers.insert(0, layer);
    let mut craft = Craft::default();
    craft.layer = 0;
    let mut part = Part::new("TestRect_100x60", vec![rect_contour(x, y, w, h)], craft);
    part.layer = Some(0);
    part.selected = true;
    doc.parts.push(part);
    doc
}

fn all_visible_text(harness: &Harness<'static, RslaserApp>) -> String {
    let mut out = Vec::new();
    for node in harness.query_all_by_label_contains("") {
        if let Some(lbl) = node.accesskit_node().label() {
            out.push(lbl.to_string());
        }
        if let Some(val) = node.value() {
            out.push(val);
        }
    }
    out.join("\n")
}

fn build_mock_onshape_rsplugin(tmp: &Path) -> PathBuf {
    let exe_suffix = std::env::consts::EXE_SUFFIX;
    let entry_name = format!("onshape_mock{exe_suffix}");
    let manifest_path = tmp.join("rslaser-plugin.toml");
    let src_path = tmp.join("onshape_mock.rs");
    let bin_path = tmp.join(&entry_name);
    let bundle_path = tmp.join("onshape-mock-0.2.0.rsplugin");
    let platform = current_host_platform();

    let manifest = format!(
        r#"[plugin]
id = "onshape_mock"
name = "Onshape CAD Importer"
version = "0.2.0"
entry = "{entry_name}"
runtime = "native-ipc"
platform = "{platform}"
api = "3"
rslaser = ">=0.1"
summary = "Two-column RichUiPanelSpec mock matching Onshape import modal"
min_mode = "engineer"

[permissions]
network = []
files = false
document = true
orders = true
queue = false
machine = false
secrets = false
pendant = false
"#
    );
    std::fs::write(&manifest_path, manifest).expect("write mock manifest");

    let metadata = json!({
        "id": "onshape_mock",
        "name": "Onshape CAD Importer",
        "version": "0.2.0",
        "api_version": "3.0.0",
        "summary": "Two-column CAD importer mock",
        "commands": [],
        "workspaces": [{
            "id": "ws_onshape",
            "title": "Import from Onshape...",
            "icon": null,
            "order": 10,
            "min_mode": "engineer",
            "slot": "nest.import",
            "description": "Import planar faces from Onshape CAD documents"
        }]
    });

    let panel_spec = json!({
        "title": "Import from Onshape",
        "subtitle": "Signed in as Ada Lovelace (ada@example.com) · cad.onshape.com",
        "status_pill": "Connected",
        "close_modal": false,
        "left_elements": [
            {"heading": "1. Documents & Parts"},
            {"badge": {"tone": "safe", "label": "CONNECTED", "detail": "Token valid · workspace Main"}},
            {"form_field": {"id": "search", "label": "Filter Documents", "kind": {"text": ""}, "value": "Robot", "enabled": true}},
            {"table": {
                "id": "parts_table",
                "columns": [
                    {"id": "name", "label": "Part Name", "priority": "primary", "width_px": null},
                    {"id": "material", "label": "Material", "priority": "secondary", "width_px": null},
                    {"id": "thk", "label": "Thickness", "priority": "compact", "width_px": null}
                ],
                "rows": [
                    {"id": "P1", "cells": ["Mounting Bracket Plate", "SS304", "3.0 mm"], "selected": true},
                    {"id": "P2", "cells": ["Drive Motor Flange", "Al 6061", "4.0 mm"], "selected": false},
                    {"id": "P3", "cells": ["Sensor Side Gusset", "S235", "2.0 mm"], "selected": false},
                    {"id": "P4", "cells": ["Linear Rail Spacer", "SS304", "1.5 mm"], "selected": false}
                ],
                "total_rows": 4,
                "empty_text": "No parts found",
                "row_selectable": true
            }},
            {"button_row": [
                {"id": "refresh", "label": "Refresh List", "enabled": true, "primary": false, "danger": false},
                {"id": "sign_out", "label": "Sign Out", "enabled": true, "primary": false, "danger": false}
            ]}
        ],
        "elements": [
            {"heading": "2. Largest Planar Face Preview"},
            {"badge": {"tone": "safe", "label": "CLEAN LARGEST-AREA FACE", "detail": "0 center marks · 5 closed contours"}},
            {"vector_preview": {
                "id": "cut_preview",
                "contours": [
                    {"closed": true, "segments": [
                        {"line": {"start": {"x": 0.0, "y": 0.0}, "end": {"x": 240.0, "y": 0.0}}},
                        {"line": {"start": {"x": 240.0, "y": 0.0}, "end": {"x": 240.0, "y": 150.0}}},
                        {"line": {"start": {"x": 240.0, "y": 150.0}, "end": {"x": 0.0, "y": 150.0}}},
                        {"line": {"start": {"x": 0.0, "y": 150.0}, "end": {"x": 0.0, "y": 0.0}}}
                    ]},
                    {"closed": true, "segments": [
                        {"arc": {"start": {"x": 54.0, "y": 40.0}, "end": {"x": 26.0, "y": 40.0}, "center": {"x": 40.0, "y": 40.0}, "cw": false}},
                        {"arc": {"start": {"x": 26.0, "y": 40.0}, "end": {"x": 54.0, "y": 40.0}, "center": {"x": 40.0, "y": 40.0}, "cw": false}}
                    ]}
                ],
                "width_mm": 240.0,
                "height_mm": 150.0,
                "hole_count": 1,
                "badge": "Largest planar face · 0 extra features",
                "caption": "240.0 x 150.0 mm · SS304 3.0 mm"
            }},
            "separator",
            {"form_field": {"id": "quantity", "label": "Quantity", "kind": {"number": 4.0}, "value": "4", "enabled": true}},
            {"form_field": {"id": "allow_rot", "label": "Allow 90 deg Rotations", "kind": {"toggle": true}, "value": "true", "enabled": true}},
            {"button_row": [
                {"id": "add_nest", "label": "Add to Nesting", "enabled": true, "primary": true, "danger": false},
                {"id": "add_doc", "label": "Open in Design", "enabled": true, "primary": false, "danger": false}
            ]}
        ]
    });

    let panel_json_str = serde_json::to_string(&panel_spec).unwrap();
    let meta_json_lit = serde_json::to_string(&serde_json::to_string(&metadata).unwrap()).unwrap();
    let panel_res_lit =
        serde_json::to_string(&serde_json::to_string(&panel_json_str).unwrap()).unwrap();

    let rust_src = format!(
        r#"use std::io::{{self, BufRead, Write}};

fn extract_req_id(line: &str) -> u64 {{
    let key = "\"req_id\":";
    if let Some(idx) = line.find(key) {{
        let rest = &line[idx + key.len()..];
        let digits: String = rest
            .chars()
            .skip_while(|c| c.is_whitespace())
            .take_while(|c| c.is_ascii_digit())
            .collect();
        if let Ok(n) = digits.parse::<u64>() {{
            return n;
        }}
    }}
    0
}}

fn main() {{
    let meta: &str = {meta_json_lit};
    let panel_res: &str = {panel_res_lit};
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    for line in stdin.lock().lines() {{
        let Ok(line) = line else {{ break }};
        let req_id = extract_req_id(&line);
        if line.contains("\"op\":\"describe\"") {{
            let _ = writeln!(stdout, "{{{{\"op\":\"response\",\"req_id\":{{req_id}},\"ok\":true,\"metadata\":{{meta}}}}}}");
            let _ = stdout.flush();
        }} else if line.contains("\"op\":\"activate\"") {{
            let _ = writeln!(stdout, "{{{{\"op\":\"response\",\"req_id\":{{req_id}},\"ok\":true}}}}");
            let _ = stdout.flush();
        }} else if line.contains("\"op\":\"render_workspace\"") || line.contains("\"op\":\"ui_event\"") {{
            let _ = writeln!(stdout, "{{{{\"op\":\"response\",\"req_id\":{{req_id}},\"ok\":true,\"result_json\":{{panel_res}}}}}}");
            let _ = stdout.flush();
        }} else if line.contains("\"op\":\"shutdown\"") {{
            break;
        }}
    }}
}}
"#
    );
    std::fs::write(&src_path, rust_src).expect("write mock plugin rust source");
    let rustc_bin = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
    let rustc_status = Command::new(&rustc_bin)
        .arg("--edition=2021")
        .arg(&src_path)
        .arg("-o")
        .arg(&bin_path)
        .status()
        .expect("compile mock native-ipc plugin with rustc");
    assert!(rustc_status.success(), "rustc failed on mock plugin");

    let packer_manifest =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../sdk/rsplugin-packer/Cargo.toml");
    let packer_name = format!("rsplugin-packer{exe_suffix}");
    let mut packer = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../sdk/rsplugin-packer/target/release")
        .join(&packer_name);
    if !packer.is_file()
        && let Ok(tdir) = std::env::var("CARGO_TARGET_DIR")
    {
        let alt = PathBuf::from(tdir).join("release").join(&packer_name);
        if alt.is_file() {
            packer = alt;
        }
    }
    if !packer.is_file() {
        let build_status = Command::new("cargo")
            .args([
                "build",
                "--manifest-path",
                packer_manifest.to_str().unwrap(),
                "--release",
            ])
            .status()
            .expect("build rsplugin-packer");
        assert!(build_status.success(), "building rsplugin-packer failed");
    }
    assert!(
        packer.is_file(),
        "expected rsplugin-packer at {}",
        packer.display()
    );
    let status = Command::new(&packer)
        .args([
            "pack-native",
            "--manifest",
            manifest_path.to_str().unwrap(),
            "--binary",
            bin_path.to_str().unwrap(),
            "--entry-name",
            &entry_name,
            "--platform",
            platform,
            "--output",
            bundle_path.to_str().unwrap(),
        ])
        .status()
        .expect("run rsplugin-packer");
    assert!(status.success(), "rsplugin-packer failed");
    bundle_path
}

fn wait_for_mock_panel(app: &RslaserApp) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while app
        .plugin_manager()
        .latest_panel("onshape_mock", "ws_onshape")
        .is_none()
    {
        if Instant::now() > deadline {
            panic!(
                "timed out waiting for mock onshape panel; err={:?}, logs={:?}",
                app.plugin_manager().last_plugin_error("onshape_mock"),
                app.log_lines()
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn dist_to_segment(px: f64, py: f64, x0: f64, y0: f64, x1: f64, y1: f64) -> f64 {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let len2 = dx * dx + dy * dy;
    if len2 <= 1e-12 {
        return (px - x0).hypot(py - y0);
    }
    let t = (((px - x0) * dx + (py - y0) * dy) / len2).clamp(0.0, 1.0);
    (px - (x0 + t * dx)).hypot(py - (y0 + t * dy))
}

fn dist_to_rect_boundary(px: f64, py: f64, x0: f64, y0: f64, x1: f64, y1: f64) -> f64 {
    [
        dist_to_segment(px, py, x0, y0, x1, y0),
        dist_to_segment(px, py, x1, y0, x1, y1),
        dist_to_segment(px, py, x1, y1, x0, y1),
        dist_to_segment(px, py, x0, y1, x0, y0),
    ]
    .into_iter()
    .fold(f64::INFINITY, f64::min)
}

#[test]
fn plugin_modal_does_not_expand_across_frames_and_is_centered() {
    let data_dir = tempdir().unwrap();
    let plugins_dir = tempdir().unwrap();
    let bundle_tmp = tempdir().unwrap();
    let bundle_path = build_mock_onshape_rsplugin(bundle_tmp.path());

    let mut app = new_app(data_dir.path(), Some(plugins_dir.path().to_path_buf()));
    app.set_workspace(WorkspaceId::Nest);
    app.plugin_manager_mut()
        .install_from_file(&bundle_path)
        .expect("install mock onshape plugin");
    app.plugin_manager_mut()
        .set_enabled("onshape_mock", true)
        .expect("enable mock onshape plugin");
    wait_for_mock_panel(&app);

    app.open_plugin_workspace("onshape_mock".to_string(), "ws_onshape".to_string());
    let modal_id = egui::Id::unique(("plugin_workspace_modal", "onshape_mock", "ws_onshape"));

    let ctx = Context::default();
    ctx.set_pixels_per_point(1.0);
    let mut rect3 = None;
    let mut rect40 = None;
    for frame in 1..=40u64 {
        let mut raw = RawInput::default();
        raw.screen_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(WIN_W, WIN_H)));
        raw.time = Some(frame as f64 * (1.0 / 60.0));
        raw.predicted_dt = 1.0 / 60.0;
        let mut vp = ViewportInfo::default();
        vp.native_pixels_per_point = Some(1.0);
        raw.viewports.insert(raw.viewport_id, vp);

        let mut output = ctx.run_ui(raw, |ui| {
            app.render_frame(ui);
        });
        output.textures_delta.clear();

        let rect = ctx.memory(|m| m.area_rect(modal_id));
        if frame == 3 {
            rect3 = rect;
        } else if frame == 40 {
            rect40 = rect;
        }
    }

    let rect3 = rect3.expect("plugin workspace modal area_rect missing at frame 3");
    let rect40 = rect40.expect("plugin workspace modal area_rect missing at frame 40");
    let width_delta = (rect40.width() - rect3.width()).abs();
    let center_x_err = (rect40.center().x - WIN_W * 0.5).abs();

    let mut failures = Vec::new();
    if width_delta >= 0.5 {
        failures.push(format!(
            "modal width expanded across frames: frame3={:.2} px, frame40={:.2} px (delta={:.2} px, expected < 0.5 px)",
            rect3.width(),
            rect40.width(),
            rect40.width() - rect3.width(),
        ));
    }
    if center_x_err >= 40.0 {
        failures.push(format!(
            "modal is not centered horizontally: center_x={:.2} px, rect40={rect40:?} (expected within 40 px of {:.1})",
            rect40.center().x,
            WIN_W * 0.5,
        ));
    }
    assert!(
        failures.is_empty(),
        "plugin modal layout regressions:\n- {}",
        failures.join("\n- ")
    );
}

#[test]
fn all_import_and_file_actions_open_file_dialog_and_nest_import_never_hijacks_onshape() {
    let data_dir = tempdir().unwrap();
    let plugins_dir = tempdir().unwrap();
    let bundle_tmp = tempdir().unwrap();
    let bundle_path = build_mock_onshape_rsplugin(bundle_tmp.path());

    let mut harness = build_harness(
        data_dir.path().to_path_buf(),
        Some(plugins_dir.path().to_path_buf()),
    );
    {
        let app = harness.state_mut();
        app.plugin_manager_mut()
            .install_from_file(&bundle_path)
            .expect("install mock onshape plugin");
        app.plugin_manager_mut()
            .set_enabled("onshape_mock", true)
            .expect("enable mock onshape plugin");
        wait_for_mock_panel(app);
        assert!(
            !app.plugin_manager().nest_import_providers().is_empty(),
            "expected enabled nest.import provider plugin"
        );
    }
    harness.run_steps(2);

    let mut failures = Vec::new();

    let commands = [
        "nest.import_part",
        "nest.open",
        "nest.save_as",
        "tech.import_json",
        "tech.export_json",
        "tech.import_xml",
        "tech.export_xml",
        "labels.part_labels",
    ];

    for cmd in commands {
        assert!(
            harness.state().pending_file_dialog_paths().is_empty(),
            "file dialog queue must be empty before dispatching {cmd}"
        );
        let dispatched = harness.state_mut().dispatch_command(cmd);
        harness.run_steps(2);

        let has_up = harness.query_by_label("Up ..").is_some();
        let has_cancel = harness.query_by_label("Cancel").is_some();
        let has_onshape = harness.query_by_label("Import from Onshape").is_some();
        let has_import_repair = harness
            .query_by_label_contains("Import Repair Review")
            .is_some();

        if !dispatched {
            failures.push(format!("{cmd}: dispatch_command returned false"));
        }
        if cmd == "nest.import_part" {
            if has_onshape {
                failures.push(format!(
                    "{cmd}: hijacked by Onshape plugin modal instead of opening FileBrowserModal"
                ));
            }
            if has_import_repair {
                failures.push(format!(
                    "{cmd}: opened Import Repair Review directly instead of FileBrowserModal"
                ));
            }
        }
        if !has_up || !has_cancel {
            failures.push(format!(
                "{cmd}: did not open FileBrowserModal (has_up={has_up}, has_cancel={has_cancel})"
            ));
        }

        if let Some(cancel_btn) = harness.query_by_label("Cancel") {
            cancel_btn.click();
            harness.run_steps(2);
        } else {
            harness.state_mut().close_modal();
            harness.run_steps(1);
        }
    }

    assert!(
        failures.is_empty(),
        "file dialog / nest.import_part regressions:\n- {}",
        failures.join("\n- ")
    );
}

#[test]
fn arc_and_line_arc_leads_configurable_and_rendered_in_design_run_and_demo_motion() {
    let data_dir = tempdir().unwrap();
    let mut harness = build_harness(data_dir.path().to_path_buf(), None);
    let cut_speed_mm_s = 20.0;
    {
        let app = harness.state_mut();
        *app.document_mut() = rect_doc(10.0, 10.0, 100.0, 60.0, cut_speed_mm_s);
        app.canvas_mut().scene.options.show_toolpath = true;
        app.canvas_mut().scene.options.show_leads = true;
        app.sync_document_to_scene();
    }
    harness.run_steps(2);

    let mut failures = Vec::new();

    // (a) Dispatching `craft.lead` must open a Lead Lines configuration modal with Arc, Line+Arc, and Radius.
    assert!(harness.state_mut().dispatch_command("craft.lead"));
    harness.run_steps(2);
    let modal_text = all_visible_text(&harness);
    let has_lead_heading = modal_text.contains("Lead");
    let has_arc = modal_text.contains("Arc");
    let has_line_arc = modal_text.contains("Line+Arc");
    let has_radius = modal_text.contains("Radius");
    if !(has_lead_heading && has_arc && has_line_arc && has_radius) {
        failures.push(format!(
            "craft.lead did not open configurable Lead Lines dialog (has_lead={has_lead_heading}, has_arc={has_arc}, has_line_arc={has_line_arc}, has_radius={has_radius})"
        ));
    }

    // (b) Configure Arc lead-in (kind=2) and Line+Arc lead-out (kind=3) and check canvas toolpath overlay.
    let doc_snapshot = {
        let app = harness.state_mut();
        let part = &mut app.document_mut().parts[0];
        part.craft.lead_in = LeadParams {
            kind: 2,
            angle_deg: 90.0,
            length: 5.0,
            radius: 5.0,
            at_corner: false,
        };
        part.craft.lead_out = LeadParams {
            kind: 3,
            angle_deg: 90.0,
            length: 6.0,
            radius: 2.0,
            at_corner: false,
        };
        app.canvas_mut().scene.options.show_toolpath = true;
        app.canvas_mut().scene.options.show_leads = true;
        app.sync_document_to_scene();

        let lead_in_arc =
            app.canvas().scene.toolpath.segments.iter().any(|s| {
                s.role == ToolpathRole::LeadIn && matches!(s.seg, CanvasSegment::Arc { .. })
            });
        let lead_out_arc =
            app.canvas().scene.toolpath.segments.iter().any(|s| {
                s.role == ToolpathRole::LeadOut && matches!(s.seg, CanvasSegment::Arc { .. })
            });
        if !lead_in_arc {
            failures.push(
                "canvas toolpath overlay has no CanvasSegment::Arc with ToolpathRole::LeadIn for kind=2".to_string(),
            );
        }
        if !lead_out_arc {
            failures.push(
                "canvas toolpath overlay has no CanvasSegment::Arc with ToolpathRole::LeadOut for kind=3".to_string(),
            );
        }
        app.document().clone()
    };

    // (c) Verify DemoController::dry_run pierces/starts cut-speed motion at the offset arc lead-in pierce point.
    let now = Arc::new(Mutex::new(0.0_f64));
    let now_c = Arc::clone(&now);
    let ctl = DemoController::new(Some(Arc::new(move || *now_c.lock())), true);
    assert!(ctl.connect(None, None));
    ctl.dry_run(&doc_snapshot);

    let mut first_cut_xy: Option<(f64, f64)> = None;
    for step in 1..=250 {
        *now.lock() = step as f64 * 0.002;
        let st = ctl.snapshot();
        if st.speed > 0.0 && st.speed <= cut_speed_mm_s * 1.5 {
            first_cut_xy = Some((st.x, st.y));
            break;
        }
    }

    match first_cut_xy {
        Some((px, py)) => {
            let boundary_dist = dist_to_rect_boundary(px, py, 10.0, 10.0, 110.0, 70.0);
            if boundary_dist < 1.5 {
                failures.push(format!(
                    "DemoController started cutting at ({px:.2}, {py:.2}), only {boundary_dist:.2} mm from raw contour boundary (expected >= 1.5 mm offset arc lead-in pierce point)"
                ));
            }
        }
        None => {
            failures.push(
                "DemoController::dry_run never entered cut-speed motion within 0.5 s".to_string(),
            );
        }
    }

    assert!(
        failures.is_empty(),
        "arc / line+arc lead regressions:\n- {}",
        failures.join("\n- ")
    );
}

fn count_text_shapes_exact(shapes: &[egui::epaint::ClippedShape], target: &str) -> usize {
    fn walk(shape: &egui::Shape, target: &str, count: &mut usize) {
        match shape {
            egui::Shape::Text(ts) => {
                if ts.galley.text().trim() == target {
                    *count += 1;
                }
            }
            egui::Shape::Vec(children) => {
                for c in children {
                    walk(c, target, count);
                }
            }
            _ => {}
        }
    }
    let mut count = 0;
    for cs in shapes {
        walk(&cs.shape, target, &mut count);
    }
    count
}

#[test]
fn chrome_and_run_workspace_have_no_duplicate_stop_or_duplicate_simulator_badges() {
    let data_dir = tempdir().unwrap();
    let mut harness = build_harness(data_dir.path().to_path_buf(), None);
    harness.state_mut().set_workspace(WorkspaceId::Run);
    harness.run_steps(2);

    let stop_count = harness
        .query_all_by_role(egui::Role::Button)
        .filter(|n| n.accesskit_node().label().as_deref() == Some("Stop"))
        .count();

    // `icons::state_chip` paints badge text directly via `painter.galley(...)` without
    // emitting an accesskit `Role::Label`, so count rendered `Shape::Text` galleys directly.
    let sim_data_dir = tempdir().unwrap();
    let mut sim_app = new_app(sim_data_dir.path(), None);
    sim_app.set_workspace(WorkspaceId::Run);
    let ctx = Context::default();
    ctx.set_pixels_per_point(1.0);
    let mut simulator_badge_count = 0usize;
    for frame in 1..=2u64 {
        let mut raw = RawInput::default();
        raw.screen_rect = Some(Rect::from_min_size(Pos2::ZERO, vec2(WIN_W, WIN_H)));
        raw.time = Some(frame as f64 * (1.0 / 60.0));
        raw.predicted_dt = 1.0 / 60.0;
        let mut vp = ViewportInfo::default();
        vp.native_pixels_per_point = Some(1.0);
        raw.viewports.insert(raw.viewport_id, vp);
        let mut output = ctx.run_ui(raw, |ui| {
            sim_app.render_frame(ui);
        });
        output.textures_delta.clear();
        if frame == 2 {
            simulator_badge_count = count_text_shapes_exact(&output.shapes, "SIMULATOR");
        }
    }

    let mut failures = Vec::new();
    if stop_count != 1 {
        failures.push(format!(
            "expected exactly 1 'Stop' button in Run workspace, found {stop_count}"
        ));
    }
    if simulator_badge_count != 1 {
        failures.push(format!(
            "expected exactly 1 'SIMULATOR' badge across chrome and Run workspace, found {simulator_badge_count}"
        ));
    }

    assert!(
        failures.is_empty(),
        "duplicate Run/chrome controls regressions:\n- {}",
        failures.join("\n- ")
    );
}
