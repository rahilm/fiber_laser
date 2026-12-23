//! Deep gap-closure Red-phase regression suite for `rslaser-ui`.
//!
//! Captures 34 concrete interactive, live-run, macOS `Cmd`/clipboard, CAD canvas,
//! nesting, orders, remnants, unit conversion, `TechForm`, Machine disconnect/XML,
//! superficial command, Help Markdown, and non-modal Practice coach defects uncovered
//! across adversarial audits.
//!
//! Strictly uses the current public APIs of `rslaser-ui` and its workspace crates,
//! compiles cleanly with `RUSTFLAGS="-D warnings"`, and genuinely fails Red against
//! the unfixed bugs.

use egui::accesskit::Role;
use egui::{Event, Key, Modifiers, PointerButton, Pos2, ViewportId, pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use rslaser_diag_report::Ledger;
use rslaser_machine::SafetyState;
use rslaser_model::{
    Arc as GeomArc, Contour, Craft, Document, LayerParams, Line, Part, Point, Segment,
};
use rslaser_nest::{NestPart, NestSheet};
use rslaser_services::remnants::RemnantLibrary;
use rslaser_services::usermodes::UserMode;
use rslaser_ui::{ActiveModal, AppConfig, AppTheme, RslaserApp, WorkspaceId};
use std::f64::consts::PI;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tempfile::tempdir;

const WIN_SIZE: egui::Vec2 = vec2(1400.0, 900.0);

fn mac_cmd() -> Modifiers {
    Modifiers {
        alt: false,
        ctrl: false,
        shift: false,
        mac_cmd: true,
        command: true,
    }
}

fn ctrl_mod() -> Modifiers {
    Modifiers {
        alt: false,
        ctrl: true,
        shift: false,
        mac_cmd: false,
        command: true,
    }
}

fn build_harness(data_dir: PathBuf, user_mode: UserMode) -> Harness<'static, RslaserApp> {
    Harness::builder()
        .with_size(WIN_SIZE)
        .build_eframe(move |cc| {
            RslaserApp::from_creation_context(
                cc,
                AppConfig {
                    theme: AppTheme::Dark,
                    user_mode,
                    demo_mode: false,
                    simulator_mode: true,
                    data_dir: Some(data_dir),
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

fn circle_contour(cx: f64, cy: f64, r: f64) -> Contour {
    let arc = GeomArc::from_center_radius_angles(Point::new(cx, cy), r, 0.0, 2.0 * PI);
    Contour::new(vec![Segment::Arc(arc)], true)
}

fn rect_part(name: &str, x: f64, y: f64, w: f64, h: f64, layer: i32) -> Part {
    let mut craft = Craft::default();
    craft.layer = layer;
    let mut part = Part::new(name, vec![rect_contour(x, y, w, h)], craft);
    part.layer = Some(layer);
    part
}

fn plate_with_holes_doc(w: f64, h: f64, hole_r: f64, speed_mm_s: f64) -> Document {
    let mut doc = Document::default();
    let mut layer = LayerParams::default();
    layer.index = 0;
    layer.speed = speed_mm_s;
    doc.layers.insert(0, layer);

    let mut contours = vec![rect_contour(0.0, 0.0, w, h)];
    let dx = w * 0.25;
    let dy = h * 0.30;
    for &(cx, cy) in &[(dx, dy), (w - dx, dy), (w - dx, h - dy), (dx, h - dy)] {
        contours.push(circle_contour(cx, cy, hole_r));
    }
    let mut craft = Craft::default();
    craft.layer = 0;
    let mut part = Part::new("Plate4Holes", contours, craft);
    part.layer = Some(0);
    doc.parts.push(part);
    doc
}

fn short_cut_doc(speed_mm_s: f64) -> Document {
    let mut doc = Document::default();
    let mut layer = LayerParams::default();
    layer.index = 0;
    layer.speed = speed_mm_s;
    doc.layers.insert(0, layer);
    doc.parts
        .push(rect_part("ShortTag", 10.0, 10.0, 20.0, 10.0, 0));
    doc
}

fn all_visible_labels(harness: &Harness<'static, RslaserApp>) -> String {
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

fn root_repaint_delay(harness: &Harness<'static, RslaserApp>) -> Duration {
    harness
        .output()
        .viewport_output
        .get(&ViewportId::ROOT)
        .map(|vo| vo.repaint_delay)
        .unwrap_or(Duration::MAX)
}

fn parse_eta_seconds(text: &str) -> Option<u64> {
    for line in text.lines() {
        let trimmed = line.trim();
        let Some(rest) = trimmed
            .strip_prefix("ETA ")
            .or_else(|| trimmed.strip_prefix("eta "))
        else {
            continue;
        };
        let Some(token) = rest.split_whitespace().next() else {
            continue;
        };
        let parts: Vec<&str> = token.split(':').collect();
        match parts.as_slice() {
            [mm, ss] => {
                let m = mm.parse::<u64>().ok()?;
                let s = ss.parse::<u64>().ok()?;
                return Some(m * 60 + s);
            }
            [hh, mm, ss] => {
                let h = hh.parse::<u64>().ok()?;
                let m = mm.parse::<u64>().ok()?;
                let s = ss.parse::<u64>().ok()?;
                return Some(h * 3600 + m * 60 + s);
            }
            _ => continue,
        }
    }
    None
}

fn parse_progress_pct(text: &str) -> Option<f32> {
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(num) = trimmed.strip_suffix('%')
            && let Ok(v) = num.trim().parse::<f32>()
        {
            return Some(v);
        }
    }
    None
}

fn world_to_window_pos(app: &RslaserApp, world_xy: [f64; 2]) -> Pos2 {
    let cam = &app.canvas().camera;
    let rel = cam.world_to_screen(world_xy);
    pos2(
        (cam.viewport_offset_logical[0] + rel[0]) as f32,
        (cam.viewport_offset_logical[1] + rel[1]) as f32,
    )
}

fn click_pos(harness: &mut Harness<'static, RslaserApp>, pos: Pos2) {
    harness.input_mut().events.push(Event::PointerMoved(pos));
    harness.input_mut().events.push(Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    harness.run_steps(1);
    harness.input_mut().events.push(Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    harness.run_steps(2);
}

fn drag_pos(harness: &mut Harness<'static, RslaserApp>, start: Pos2, end: Pos2) {
    let mid = pos2(0.5 * (start.x + end.x), 0.5 * (start.y + end.y));
    harness.input_mut().events.push(Event::PointerMoved(start));
    harness.input_mut().events.push(Event::PointerButton {
        pos: start,
        button: PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    harness.run_steps(1);
    harness.input_mut().events.push(Event::PointerMoved(mid));
    harness.run_steps(1);
    harness.input_mut().events.push(Event::PointerMoved(end));
    harness.run_steps(1);
    harness.input_mut().events.push(Event::PointerButton {
        pos: end,
        button: PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    harness.run_steps(2);
}

fn press_key(harness: &mut Harness<'static, RslaserApp>, key: Key, modifiers: Modifiers) {
    harness.input_mut().events.push(Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers,
    });
    harness.run_steps(1);
    harness.input_mut().events.push(Event::Key {
        key,
        physical_key: None,
        pressed: false,
        repeat: false,
        modifiers,
    });
    harness.run_steps(1);
}

fn write_minimal_dxf(path: &Path, w: f64, h: f64) {
    let dxf = format!(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n\
         0\nSECTION\n2\nENTITIES\n\
         0\nLINE\n8\n0\n10\n0.0\n20\n0.0\n11\n{w}\n21\n0.0\n\
         0\nLINE\n8\n0\n10\n{w}\n20\n0.0\n11\n{w}\n21\n{h}\n\
         0\nLINE\n8\n0\n10\n{w}\n20\n{h}\n11\n0.0\n21\n{h}\n\
         0\nLINE\n8\n0\n10\n0.0\n20\n{h}\n11\n0.0\n21\n0.0\n\
         0\nENDSEC\n0\nEOF\n"
    );
    std::fs::write(path, dxf).expect("write minimal dxf");
}

fn load_doc_and_sync(harness: &mut Harness<'static, RslaserApp>, doc: Document) {
    {
        let app = harness.state_mut();
        *app.document_mut() = doc;
        app.sync_document_to_scene();
    }
    harness.run_steps(2);
}

// =============================================================================
// 1. Dynamic ETA, Live Run Progress, Continuous Repaint & Job Completion Loop
// =============================================================================

#[test]
fn run_bar_never_displays_hardcoded_eta_0318_when_idle_empty_or_loaded() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    harness.run_steps(2);

    let empty_text = all_visible_labels(&harness);
    assert!(
        !empty_text.contains("ETA 03:18"),
        "Idle empty RunBar must NEVER display hardcoded 'ETA 03:18'; visible:\n{empty_text}"
    );

    // Load a real 400x200 plate with 4 holes on Layer 0 at 50 mm/s (~30 s toolpath, NOT 03:18).
    load_doc_and_sync(&mut harness, plate_with_holes_doc(400.0, 200.0, 12.0, 50.0));
    let loaded_text = all_visible_labels(&harness);
    assert!(
        !loaded_text.contains("ETA 03:18"),
        "Idle loaded RunBar must NEVER display hardcoded 'ETA 03:18'; visible:\n{loaded_text}"
    );
}

#[test]
fn run_live_requests_continuous_repaint_and_moves_head_with_decreasing_eta() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    // 100x50 plate + 4 R=4 holes (~400 mm total) at 50 mm/s => ~8 s toolpath.
    load_doc_and_sync(&mut harness, plate_with_holes_doc(100.0, 50.0, 4.0, 50.0));
    harness.state_mut().set_workspace(WorkspaceId::Run);
    harness.run_steps(2);

    if let Some(btn) = harness.query_by_label("Confirm Sheet") {
        btn.click();
        harness.run_steps(1);
    }
    assert!(harness.state_mut().dispatch_command("run.arm"));
    assert!(harness.state_mut().dispatch_command("run.start"));
    harness.run_steps(1);

    assert!(
        matches!(
            harness.state().safety.safety_state,
            SafetyState::Running { .. }
        ),
        "Job must enter SafetyState::Running after run.arm + run.start"
    );

    let repaint = root_repaint_delay(&harness);
    assert!(
        repaint <= Duration::from_millis(20),
        "While Running, egui must request continuous high-FPS repaint (<= 20 ms), got {repaint:?}"
    );

    let start_xyz = harness.state().head_xyz_mm();
    std::thread::sleep(Duration::from_millis(180));
    harness.run_steps(1);
    let mid1_xyz = harness.state().head_xyz_mm();
    let text1 = all_visible_labels(&harness);

    assert!(
        !text1.contains("ETA 03:18"),
        "Running RunBar must NOT display hardcoded 'ETA 03:18'; visible:\n{text1}"
    );
    let moved_mm =
        ((mid1_xyz[0] - start_xyz[0]).powi(2) + (mid1_xyz[1] - start_xyz[1]).powi(2)).sqrt();
    assert!(
        moved_mm > 0.5,
        "Head must move smoothly along contour during live run (start={start_xyz:?}, mid={mid1_xyz:?})"
    );
    let pct1 = parse_progress_pct(&text1).unwrap_or(0.0);
    assert!(
        pct1 > 0.0 && pct1 < 100.0,
        "RunBar progress must advance strictly between 0% and 100%, got {pct1}% in:\n{text1}"
    );

    let eta1 = parse_eta_seconds(&text1).unwrap_or_else(|| {
        panic!("Expected dynamic ETA mm:ss readout in RunBar; visible:\n{text1}")
    });
    std::thread::sleep(Duration::from_millis(1150));
    harness.run_steps(1);
    let text2 = all_visible_labels(&harness);
    let eta2 = parse_eta_seconds(&text2).unwrap_or_else(|| {
        panic!("Expected dynamic ETA mm:ss readout on second sample; visible:\n{text2}")
    });
    assert!(
        eta2 < eta1,
        "Dynamic ETA must decrease over elapsed wall time (first={eta1}s, second={eta2}s)"
    );
}

#[test]
fn scrubber_playback_requests_continuous_repaint_on_run_workspace() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    load_doc_and_sync(&mut harness, plate_with_holes_doc(200.0, 100.0, 8.0, 50.0));
    harness.state_mut().set_workspace(WorkspaceId::Run);
    harness.run_steps(2);

    // Toggle Scrubber Play via UI button.
    let play_btn = harness
        .query_by_label("Play preview")
        .or_else(|| harness.query_by_label("Play"))
        .expect("Run workspace must expose Scrubber Play button");
    play_btn.click();
    harness.run_steps(4);

    assert!(
        harness.query_by_label("Pause preview").is_some()
            || harness.query_by_label("Pause").is_some(),
        "Clicking Scrubber Play must enter playing state ('Pause preview')"
    );
    let repaint = root_repaint_delay(&harness);
    assert!(
        repaint <= Duration::from_millis(20),
        "While Scrubber preview is playing, egui must request continuous repaint (<= 20 ms), got {repaint:?}"
    );
}

#[test]
fn short_job_completion_automatically_disarms_from_running_state() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    load_doc_and_sync(&mut harness, short_cut_doc(200.0));
    harness.state_mut().set_workspace(WorkspaceId::Run);
    harness.run_steps(2);

    if let Some(btn) = harness.query_by_label("Confirm Sheet") {
        btn.click();
        harness.run_steps(1);
    }
    assert!(harness.state_mut().dispatch_command("run.arm"));
    assert!(harness.state_mut().dispatch_command("run.start"));
    harness.run_steps(1);
    assert!(matches!(
        harness.state().safety.safety_state,
        SafetyState::Running { .. }
    ));

    let deadline = Instant::now() + Duration::from_millis(1200);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(40));
        harness.run_steps(1);
        if matches!(harness.state().safety.safety_state, SafetyState::Disarmed) {
            break;
        }
    }

    assert_eq!(
        harness.state().safety.safety_state,
        SafetyState::Disarmed,
        "Completed short cut must automatically transition from Running to Disarmed without clicking Stop"
    );
}

#[test]
fn short_job_completion_records_production_ledger_and_updates_report() {
    let dir = tempdir().unwrap();
    let data_dir = dir.path().to_path_buf();
    let mut harness = build_harness(data_dir.clone(), UserMode::Engineer);
    load_doc_and_sync(&mut harness, short_cut_doc(200.0));
    harness.state_mut().set_workspace(WorkspaceId::Run);
    harness.run_steps(2);

    if let Some(btn) = harness.query_by_label("Confirm Sheet") {
        btn.click();
        harness.run_steps(1);
    }
    assert!(harness.state_mut().dispatch_command("run.arm"));
    assert!(harness.state_mut().dispatch_command("run.start"));
    harness.run_steps(1);

    let deadline = Instant::now() + Duration::from_millis(1200);
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(40));
        harness.run_steps(1);
        if matches!(harness.state().safety.safety_state, SafetyState::Disarmed) {
            break;
        }
    }

    let prod_path = data_dir.join("production.jsonl");
    assert!(
        prod_path.exists() && std::fs::metadata(&prod_path).unwrap().len() > 0,
        "Completed job must append a record to <data_dir>/production.jsonl ({prod_path:?})"
    );
    let ledger = Ledger::open(&data_dir).expect("open ledger");
    let jobs = ledger.production_jobs().expect("read production jobs");
    assert_eq!(
        jobs.len(),
        1,
        "Expected exactly 1 completed production job in Ledger, got {}",
        jobs.len()
    );

    harness.state_mut().set_workspace(WorkspaceId::Report);
    harness.run_steps(2);
    let report_text = all_visible_labels(&harness);
    assert!(
        report_text.contains("ShortTag") || report_text.contains("1 job"),
        "Report workspace must show the newly completed Ledger job; visible:\n{report_text}"
    );
}

// =============================================================================
// 2. macOS Cmd Shortcuts, Event::Copy/Cut/Paste, Open Recent, Dirty Guard & Modals
// =============================================================================

#[test]
fn cmd_k_toggles_command_palette_with_macos_command_modifiers() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    harness.run_steps(2);
    assert!(!harness.state().shell.palette.open);

    press_key(&mut harness, Key::K, mac_cmd());
    assert!(
        harness.state().shell.palette.open,
        "Cmd+K (mac_cmd=true, command=true, ctrl=false) must open Command Palette"
    );
}

#[test]
fn cmd_num2_switches_to_process_workspace_with_macos_command_modifiers() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    harness.run_steps(2);
    assert_eq!(harness.state().workspaces.active, WorkspaceId::Design);

    press_key(&mut harness, Key::Num2, mac_cmd());
    assert_eq!(
        harness.state().workspaces.active,
        WorkspaceId::Process,
        "Cmd+2 (mac_cmd=true, command=true, ctrl=false) must switch to Process workspace"
    );
}

#[test]
fn cmd_z_triggers_undo_with_macos_command_modifiers() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    let mut doc = Document::default();
    let mut p = rect_part("Initial", 0.0, 0.0, 80.0, 50.0, 0);
    p.selected = true;
    doc.parts.push(p);
    load_doc_and_sync(&mut harness, doc);

    assert!(harness.state_mut().dispatch_command("edit.copy"));
    assert!(harness.state_mut().dispatch_command("edit.paste"));
    harness.run_steps(1);
    assert_eq!(harness.state().document().parts.len(), 2);

    press_key(&mut harness, Key::Z, mac_cmd());
    assert_eq!(
        harness.state().document().parts.len(),
        1,
        "Cmd+Z (mac_cmd=true, command=true, ctrl=false) must trigger edit.undo"
    );
}

#[test]
fn cmd_a_selects_all_parts_with_macos_command_modifiers() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    let mut doc = Document::default();
    doc.parts.push(rect_part("A", 0.0, 0.0, 40.0, 40.0, 0));
    doc.parts.push(rect_part("B", 100.0, 0.0, 40.0, 40.0, 0));
    load_doc_and_sync(&mut harness, doc);
    assert!(harness.state().document().parts.iter().all(|p| !p.selected));

    press_key(&mut harness, Key::A, mac_cmd());
    assert!(
        harness.state().document().parts.iter().all(|p| p.selected),
        "Cmd+A (mac_cmd=true, command=true, ctrl=false) must select all parts on Design canvas"
    );
}

#[test]
fn egui_event_copy_and_paste_duplicate_selected_part_on_design_canvas() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    let mut doc = Document::default();
    let mut p = rect_part("CopyMe", 0.0, 0.0, 60.0, 40.0, 0);
    p.selected = true;
    doc.parts.push(p);
    load_doc_and_sync(&mut harness, doc);

    harness.input_mut().events.push(Event::Copy);
    harness.run_steps(1);
    harness.input_mut().events.push(Event::Paste(String::new()));
    harness.run_steps(1);

    assert_eq!(
        harness.state().document().parts.len(),
        2,
        "Event::Copy followed by Event::Paste must duplicate the selected part (handles macOS egui-winit clipboard events)"
    );
}

#[test]
fn egui_event_cut_and_paste_round_trip_selected_part_on_design_canvas() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    let mut doc = Document::default();
    let mut p = rect_part("CutMe", 0.0, 0.0, 60.0, 40.0, 0);
    p.selected = true;
    doc.parts.push(p);
    load_doc_and_sync(&mut harness, doc);

    harness.input_mut().events.push(Event::Cut);
    harness.run_steps(1);
    assert_eq!(
        harness.state().document().parts.len(),
        0,
        "Event::Cut must remove selected part into clipboard"
    );

    harness.input_mut().events.push(Event::Paste(String::new()));
    harness.run_steps(1);
    assert_eq!(
        harness.state().document().parts.len(),
        1,
        "Event::Paste must restore the previously cut part"
    );
}

#[test]
fn open_recent_menu_click_reloads_saved_rsz_document() {
    let dir = tempdir().unwrap();
    let recent_path = dir.path().join("recent_test.rsz");
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);

    let mut doc = Document::default();
    doc.parts.push(rect_part("R1", 0.0, 0.0, 50.0, 30.0, 0));
    doc.parts.push(rect_part("R2", 80.0, 0.0, 40.0, 40.0, 0));
    load_doc_and_sync(&mut harness, doc);

    harness
        .state_mut()
        .enqueue_file_dialog_paths([recent_path.clone()]);
    assert!(harness.state_mut().dispatch_command("file.save_as"));
    assert!(recent_path.exists(), "recent_test.rsz must be saved");

    // Start a clean empty document (saved just above, so not dirty).
    assert!(harness.state_mut().dispatch_command("file.new"));
    harness.run_steps(2);
    assert_eq!(harness.state().document().parts.len(), 0);

    // Open File -> Open Recent -> recent_test.rsz.
    harness.get_by_label("File").click();
    harness.run_steps(2);
    harness.get_by_label_contains("Open Recent").hover();
    harness.run_steps(2);
    harness.get_by_label("recent_test.rsz").click();
    harness.run_steps(2);

    assert_eq!(
        harness.state().document().parts.len(),
        2,
        "Clicking recent_test.rsz in File -> Open Recent must actually reopen the saved 2-part document"
    );
}

#[test]
fn dirty_file_new_shows_unsaved_changes_confirmation_instead_of_wiping() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    harness.run_steps(2);

    // Make document dirty via an undoable draw on the canvas.
    assert!(harness.state_mut().dispatch_command("draw.rect"));
    harness.run_steps(1);
    let a = pos2(
        harness.state().canvas().camera.viewport_offset_logical[0] as f32 + 120.0,
        harness.state().canvas().camera.viewport_offset_logical[1] as f32 + 140.0,
    );
    let b = pos2(a.x + 120.0, a.y + 80.0);
    drag_pos(&mut harness, a, b);
    assert!(harness.state().dirty(), "Drawn part must mark doc dirty");
    assert_eq!(harness.state().document().parts.len(), 1);

    assert!(harness.state_mut().dispatch_command("file.new"));
    harness.run_steps(2);
    let labels = all_visible_labels(&harness).to_ascii_lowercase();
    assert_eq!(
        harness.state().document().parts.len(),
        1,
        "file.new on a dirty document must NOT silently wipe unsaved parts without operator confirmation"
    );
    assert!(
        labels.contains("unsaved") || labels.contains("discard") || labels.contains("save"),
        "file.new on a dirty document must display an unsaved-changes confirmation prompt; visible:\n{labels}"
    );
}

#[test]
fn app_about_opens_dedicated_about_modal_distinct_from_help_browser() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    harness.run_steps(2);

    assert!(harness.state_mut().dispatch_command("app.about"));
    harness.run_steps(2);

    assert_ne!(
        harness.state().dialogs.active_modal,
        ActiveModal::Help,
        "app.about must open a dedicated About modal, NOT ActiveModal::Help"
    );
    let text = all_visible_labels(&harness);
    assert!(
        !text.contains("Offline Help Browser")
            && text.to_ascii_lowercase().contains("about")
            && text.to_ascii_lowercase().contains("rslaser"),
        "app.about must render a dedicated About dialog with version/product info; visible:\n{text}"
    );
}

#[test]
fn shell_shortcuts_opens_keyboard_shortcuts_doc_not_getting_started() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    harness.run_steps(2);

    assert!(harness.state_mut().dispatch_command("shell.shortcuts"));
    harness.run_steps(2);

    let topic = harness.state().dialogs.help.active_topic.clone();
    assert!(
        topic.to_ascii_lowercase().contains("keyboard"),
        "shell.shortcuts must open docs/user/keyboard.md ('Keyboard shortcuts'), got active_topic='{topic}'"
    );
    let text = all_visible_labels(&harness);
    assert!(
        text.contains("Keyboard shortcuts") && text.contains("Ctrl+C"),
        "HelpBrowser must display docs/user/keyboard.md content; visible:\n{text}"
    );
}

// =============================================================================
// 3. Direct CAD Canvas Drag-Move, Arrow Nudge, Focus-Freeze, StatusBar, Picks & Swatches
// =============================================================================

#[test]
fn design_canvas_direct_drag_moves_selected_part_and_undo_restores() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    let mut doc = Document::default();
    let mut p = rect_part("DragMe", 0.0, 0.0, 100.0, 80.0, 0);
    p.selected = true;
    doc.parts.push(p);
    load_doc_and_sync(&mut harness, doc);
    harness.state_mut().canvas_mut().camera.center_mm = [50.0, 40.0];
    harness.state_mut().canvas_mut().camera.scale = 2.0;
    harness.state_mut().canvas_mut().camera.fit_mode = None;
    harness.run_steps(2);

    let orig_bb = harness.state().document().parts[0].bbox();
    // Press directly on the selected part's top edge midpoint (50, 80) and drag (+60 px, +40 px).
    let start = world_to_window_pos(harness.state(), [50.0, 80.0]);
    let end = pos2(start.x + 60.0, start.y + 40.0);
    drag_pos(&mut harness, start, end);

    let moved_bb = harness.state().document().parts[0].bbox();
    assert!(
        (moved_bb.min.x - orig_bb.min.x - 30.0).abs() < 2.0
            && (moved_bb.min.y - orig_bb.min.y + 20.0).abs() < 2.0,
        "Dragging directly on a selected part by (+60px, +40px) at scale=2 px/mm must translate it by (+30mm, -20mm); orig={orig_bb:?}, moved={moved_bb:?}"
    );

    assert!(harness.state_mut().dispatch_command("edit.undo"));
    harness.run_steps(1);
    let undone_bb = harness.state().document().parts[0].bbox();
    assert!(
        (undone_bb.min.x - orig_bb.min.x).abs() < 1e-3
            && (undone_bb.min.y - orig_bb.min.y).abs() < 1e-3,
        "edit.undo must restore dragged part to original position; orig={orig_bb:?}, undone={undone_bb:?}"
    );
}

#[test]
fn arrow_key_nudge_moves_selected_part_and_coalesces_undo_with_descriptive_label() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    let mut doc = Document::default();
    let mut p = rect_part("NudgeMe", 0.0, 0.0, 100.0, 80.0, 0);
    p.selected = true;
    doc.parts.push(p);
    load_doc_and_sync(&mut harness, doc);

    let orig_min_x = harness.state().document().parts[0].bbox().min.x;
    for _ in 0..5 {
        press_key(&mut harness, Key::ArrowRight, Modifiers::NONE);
    }

    let nudged_min_x = harness.state().document().parts[0].bbox().min.x;
    assert!(
        (nudged_min_x - (orig_min_x + 5.0)).abs() < 1e-3,
        "5x ArrowRight presses must nudge selected part by +5.0 mm (orig={orig_min_x}, now={nudged_min_x})"
    );

    let undo_label = harness
        .state()
        .shell
        .menu_bar
        .undo_label
        .clone()
        .unwrap_or_default();
    assert!(
        !undo_label.is_empty() && undo_label != "Last edit",
        "Menu bar undo label must describe the real edit (not hardcoded 'Last edit'), got '{undo_label}'"
    );

    // Single undo must coalesce consecutive nudges back to origin.
    assert!(harness.state_mut().dispatch_command("edit.undo"));
    harness.run_steps(1);
    let undone_min_x = harness.state().document().parts[0].bbox().min.x;
    assert!(
        (undone_min_x - orig_min_x).abs() < 1e-3,
        "Single edit.undo must revert coalesced ArrowRight nudges (orig={orig_min_x}, undone={undone_min_x})"
    );
}

#[test]
fn properties_panel_updates_width_when_switching_selected_part_on_canvas() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    let mut doc = Document::default();
    doc.parts.push(rect_part("P1", 0.0, 0.0, 100.0, 60.0, 0));
    doc.parts.push(rect_part("P2", 200.0, 0.0, 240.0, 60.0, 0));
    load_doc_and_sync(&mut harness, doc);
    harness.state_mut().canvas_mut().camera.center_mm = [220.0, 30.0];
    harness.state_mut().canvas_mut().camera.scale = 1.0;
    harness.state_mut().canvas_mut().camera.fit_mode = None;
    harness.run_steps(2);

    // Click Part 1 on Design canvas (gives the canvas egui focus!).
    let p1_edge = world_to_window_pos(harness.state(), [50.0, 60.0]);
    click_pos(&mut harness, p1_edge);
    assert!(harness.state().document().parts[0].selected);

    // Click Part 2 on Design canvas while canvas holds focus.
    let p2_edge = world_to_window_pos(harness.state(), [320.0, 60.0]);
    click_pos(&mut harness, p2_edge);
    assert!(harness.state().document().parts[1].selected);

    let width_val = harness
        .get_by_label("Width (mm)")
        .value()
        .unwrap_or_default();
    assert!(
        width_val.contains("240"),
        "PropertiesPanel Width (mm) must immediately update to 240 after clicking Part 2 on canvas (got '{width_val}')"
    );
}

#[test]
fn status_bar_does_not_report_fake_canvas_coords_outside_canvas_rect() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    harness.run_steps(2);

    // Compute what buggy screen_to_world([20.0, 200.0]) would emit from raw window coords.
    let bogus = harness
        .state()
        .canvas()
        .camera
        .screen_to_world([20.0, 200.0]);
    let bogus_str = format!("Cursor: {:.1}, {:.1} mm", bogus[0], bogus[1]);

    // Hover strictly over the left WorkspaceRail (outside the Design canvas rect).
    let rail_pos = pos2(20.0, 200.0);
    assert!(
        (rail_pos.x as f64) < harness.state().canvas().camera.viewport_offset_logical[0],
        "Test pointer (20, 200) must lie left of the Design canvas viewport"
    );
    harness
        .input_mut()
        .events
        .push(Event::PointerMoved(rail_pos));
    harness.run_steps(2);

    let text = all_visible_labels(&harness);
    assert!(
        !text.contains(&bogus_str),
        "StatusBar must NOT convert out-of-canvas WorkspaceRail coords using raw screen_to_world ({bogus_str}); visible:\n{text}"
    );
}

#[test]
fn manual_sort_click_order_and_enter_reorders_document_parts() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    let mut doc = Document::default();
    doc.parts.push(rect_part("PartA", 0.0, 0.0, 80.0, 80.0, 0));
    doc.parts
        .push(rect_part("PartB", 200.0, 0.0, 80.0, 80.0, 0));
    load_doc_and_sync(&mut harness, doc);
    harness.state_mut().canvas_mut().camera.center_mm = [140.0, 40.0];
    harness.state_mut().canvas_mut().camera.scale = 1.2;
    harness.state_mut().canvas_mut().camera.fit_mode = None;
    harness.run_steps(2);

    assert!(harness.state_mut().dispatch_command("sort.manual"));
    harness.run_steps(1);

    // Click PartB first, then PartA, then press Enter to commit manual order.
    let pb = world_to_window_pos(harness.state(), [240.0, 80.0]);
    let pa = world_to_window_pos(harness.state(), [40.0, 80.0]);
    click_pos(&mut harness, pb);
    click_pos(&mut harness, pa);
    press_key(&mut harness, Key::Enter, Modifiers::NONE);

    let names: Vec<&str> = harness
        .state()
        .document()
        .parts
        .iter()
        .map(|p| p.name.as_str())
        .collect();
    assert_eq!(
        names,
        vec!["PartB", "PartA"],
        "Manual sort must actually reorder Document.parts to [PartB, PartA], got {names:?}"
    );
}

#[test]
fn craft_start_point_and_microjoint_use_real_clicked_contour_arc_length() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    let mut doc = Document::default();
    doc.parts
        .push(rect_part("Rect100x80", 0.0, 0.0, 100.0, 80.0, 0));
    load_doc_and_sync(&mut harness, doc);
    harness.state_mut().canvas_mut().camera.center_mm = [50.0, 40.0];
    harness.state_mut().canvas_mut().camera.scale = 2.0;
    harness.state_mut().canvas_mut().camera.fit_mode = None;
    harness.run_steps(2);

    // 1. StartPoint at two distinct edges must produce distinct start_param values.
    assert!(harness.state_mut().dispatch_command("craft.start_point"));
    harness.run_steps(1);
    let top_mid = world_to_window_pos(harness.state(), [50.0, 80.0]);
    click_pos(&mut harness, top_mid);
    let s1 = harness.state().document().parts[0].craft.start_param;

    assert!(harness.state_mut().dispatch_command("craft.start_point"));
    harness.run_steps(1);
    let right_mid = world_to_window_pos(harness.state(), [100.0, 40.0]);
    click_pos(&mut harness, right_mid);
    let s2 = harness.state().document().parts[0].craft.start_param;

    assert!(
        s1.is_some() && s2.is_some() && (s1.unwrap() - s2.unwrap()).abs() > 1e-3,
        "craft.start_point must compute real arc-length from click location (got s1={s1:?}, s2={s2:?})"
    );

    // 2. Manual micro-joints at two distinct edges must produce distinct positions.
    assert!(harness.state_mut().dispatch_command("craft.mj_manual"));
    harness.run_steps(1);
    click_pos(&mut harness, top_mid);
    assert!(harness.state_mut().dispatch_command("craft.mj_manual"));
    harness.run_steps(1);
    let left_mid = world_to_window_pos(harness.state(), [0.0, 40.0]);
    click_pos(&mut harness, left_mid);

    let mjs = &harness.state().document().parts[0].craft.micro_joints;
    assert_eq!(mjs.len(), 2, "Expected 2 manual micro-joints placed");
    assert!(
        (mjs[0].position - mjs[1].position).abs() > 1e-3,
        "craft.mj_manual must store real clicked arc-length positions (not hardcoded 0.5): {mjs:?}"
    );
}

#[test]
fn design_layer_swatch_bar_click_assigns_selected_part_to_layer_3() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    let mut doc = Document::default();
    let mut p = rect_part("LayerTarget", 0.0, 0.0, 80.0, 60.0, 0);
    p.selected = true;
    doc.parts.push(p);
    load_doc_and_sync(&mut harness, doc);

    // All 11 layers (L0..L10) should be clickable swatches in the Design Layers panel.
    let l3_btn = harness
        .query_by_label("L3")
        .expect("Design Layers panel must render a clickable L3 swatch even when L3 starts empty");
    l3_btn.click();
    harness.run_steps(2);

    assert_eq!(
        harness.state().document().parts[0].layer,
        Some(3),
        "Clicking L3 swatch on Design workspace must assign selected part to Layer 3"
    );
}

// =============================================================================
// 4. Nest Stock Sheet Edits, Summary PDF Export, Orders Selection & Remnants
// =============================================================================

#[test]
fn nest_run_preserves_edited_stock_sheet_width_height_and_qty() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    {
        let app = harness.state_mut();
        app.set_workspace(WorkspaceId::Nest);
        app.workspaces.nest.sheet_width_mm = 3000.0;
        app.workspaces.nest.sheet_height_mm = 1500.0;
        let job = app.nest_job_mut();
        job.sheets = vec![NestSheet {
            id: 1,
            name: "Custom 800x600".to_string(),
            width: 800.0,
            height: 600.0,
            quantity: 2,
            boundary: None,
            holes: Vec::new(),
        }];
        job.parts = vec![NestPart {
            id: 1,
            name: "Panel".to_string(),
            parts: vec![rect_part("Panel", 0.0, 0.0, 500.0, 400.0, 0)],
            quantity: 1,
            allow_mirror: false,
            rotations_deg: vec![0.0, 90.0],
            allow_in_hole: false,
        }];
    }

    harness.state_mut().run_nesting();
    harness.run_steps(1);

    let sh = &harness.state().nest_job().sheets[0];
    assert!(
        (sh.width - 800.0).abs() < 1e-3 && (sh.height - 600.0).abs() < 1e-3 && sh.quantity == 2,
        "run_nesting must preserve edited stock sheet dimensions/qty (got {}x{} qty={})",
        sh.width,
        sh.height,
        sh.quantity
    );
    assert!(
        (harness.state().sheet_view().width_mm - 800.0).abs() < 1e-3,
        "SheetView width must match preserved 800 mm stock sheet, got {}",
        harness.state().sheet_view().width_mm
    );
}

#[test]
fn nest_export_writes_multi_sheet_nest_summary_pdf_not_qr_label() {
    let dir = tempdir().unwrap();
    let pdf_path = dir.path().join("nest_summary.pdf");
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    {
        let app = harness.state_mut();
        app.set_workspace(WorkspaceId::Nest);
        let job = app.nest_job_mut();
        job.sheets = vec![NestSheet {
            id: 1,
            name: "Sheet 1".to_string(),
            width: 1000.0,
            height: 600.0,
            quantity: 2,
            boundary: None,
            holes: Vec::new(),
        }];
        job.parts = vec![
            NestPart {
                id: 1,
                name: "BracketA".to_string(),
                parts: vec![rect_part("BracketA", 0.0, 0.0, 200.0, 120.0, 0)],
                quantity: 2,
                allow_mirror: false,
                rotations_deg: vec![0.0, 90.0],
                allow_in_hole: false,
            },
            NestPart {
                id: 2,
                name: "PlateB".to_string(),
                parts: vec![rect_part("PlateB", 0.0, 0.0, 300.0, 200.0, 0)],
                quantity: 1,
                allow_mirror: false,
                rotations_deg: vec![0.0, 90.0],
                allow_in_hole: false,
            },
        ];
    }
    harness.state_mut().run_nesting();
    harness
        .state_mut()
        .enqueue_file_dialog_paths([pdf_path.clone()]);
    assert!(harness.state_mut().dispatch_command("nest.export"));

    let raw = std::fs::read(&pdf_path).expect("read nest_summary.pdf");
    assert!(
        raw.starts_with(b"%PDF-1.4"),
        "nest.export must emit %PDF-1.4"
    );
    let pdf_text = String::from_utf8_lossy(&raw);
    assert!(
        !pdf_text.contains("[0 0 283") && !pdf_text.contains("/MediaBox [0 0 283.46"),
        "nest.export must NOT write a 100x60 mm QR label PDF"
    );
    assert!(
        pdf_text.to_ascii_lowercase().contains("utilization")
            || pdf_text.to_ascii_lowercase().contains("utilisation")
            || pdf_text.contains('%'),
        "nest.export summary PDF must include nest utilization/sheet summary content"
    );
}

#[test]
fn orders_to_nest_respects_checked_rows_not_just_filtered_indices() {
    let dir = tempdir().unwrap();
    let ss_dxf = dir.path().join("ss304_part.dxf");
    let al_dxf = dir.path().join("al5052_part.dxf");
    write_minimal_dxf(&ss_dxf, 100.0, 60.0);
    write_minimal_dxf(&al_dxf, 80.0, 50.0);

    let csv_path = dir.path().join("orders.csv");
    let csv = format!(
        "file,qty,material,thickness_mm,customer,order_ref\n\
         {},2,SS304,3.0,Acme,ORD-SS\n\
         {},3,AL5052,2.0,Beta,ORD-AL\n",
        ss_dxf.display(),
        al_dxf.display()
    );
    std::fs::write(&csv_path, csv).unwrap();

    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    harness.state_mut().enqueue_file_dialog_paths([csv_path]);
    assert!(harness.state_mut().dispatch_command("orders.import_csv"));
    harness.state_mut().set_workspace(WorkspaceId::Nest);
    harness.state_mut().workspaces.nest.sub_tab = 1; // Orders sub-tab
    harness.run_steps(2);

    // Check ONLY the first row (SS304) checkbox in the Orders table.
    let checkboxes: Vec<_> = harness.query_all_by_role(Role::CheckBox).collect();
    assert!(
        checkboxes.len() >= 2,
        "Orders table must render row checkboxes for both orders, found {}",
        checkboxes.len()
    );
    checkboxes[0].click();
    harness.run_steps(2);

    assert!(harness.state_mut().dispatch_command("orders.to_nest"));
    let parts = &harness.state().nest_job().parts;
    assert_eq!(
        parts.len(),
        1,
        "orders.to_nest must send ONLY the checked SS304 order row (not all filtered_indices); got {} part(s)",
        parts.len()
    );
    let sent_w = parts[0].parts[0].bbox().width();
    assert!(
        (sent_w - 100.0).abs() < 1.0,
        "Sent nest part must be the checked 100x60 mm SS304 order (got width={sent_w:.2} mm)"
    );
}

#[test]
fn manual_remnant_creation_preserves_location_without_swapping_with_source() {
    let dir = tempdir().unwrap();
    let data_dir = dir.path().to_path_buf();
    let mut harness = build_harness(data_dir.clone(), UserMode::Engineer);
    harness.state_mut().set_workspace(WorkspaceId::Nest);
    harness.run_steps(2);

    harness.get_by_label("Remnants").click();
    harness.run_steps(2);
    harness.get_by_label("Add Manual Remnant").click();
    harness.run_steps(2);

    // Fill the Rack (manual_location) TextInput right after the "Rack:" label.
    let inputs = harness.query_all_by_role(Role::TextInput);
    let rack_input = inputs
        .last()
        .expect("Add Manual Remnant form must expose a Rack/location TextInput");
    rack_input.focus();
    rack_input.type_text("Rack-B4");
    harness.run_steps(1);
    harness.get_by_label("Save Remnant").click();
    harness.run_steps(2);

    let lib = RemnantLibrary::open(&data_dir).expect("open remnants.json");
    assert_eq!(lib.remnants().len(), 1, "Expected 1 manual remnant saved");
    let rem = &lib.remnants()[0];
    assert_eq!(
        rem.location, "Rack-B4",
        "Manual remnant must preserve location='Rack-B4' (got location='{}', source='{}')",
        rem.location, rem.source
    );
    assert_eq!(
        rem.source, "Manual",
        "Manual remnant source must be 'Manual' (got source='{}')",
        rem.source
    );
}

// =============================================================================
// 5. Units Conversion, TechForm ManuType=0, Honest Machine UI, Commands & Practice
// =============================================================================

#[test]
fn settings_units_change_to_mm_min_and_inches_updates_process_and_status_bar() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    harness.run_steps(2);

    assert!(harness.state_mut().dispatch_command("app.settings"));
    harness.run_steps(3);
    harness.state_mut().dialogs.settings.active_page = 1;
    harness.run_steps(2);
    harness.get_by_label("mm/min").click();
    harness.run_steps(2);
    harness.get_by_label("in").click();
    harness.run_steps(2);
    harness.get_by_label("Apply").click();
    harness.run_steps(2);
    harness.state_mut().close_modal();

    harness.state_mut().set_workspace(WorkspaceId::Process);
    harness.run_steps(2);
    let proc_text = all_visible_labels(&harness);
    assert!(
        proc_text.contains("mm/min"),
        "Process TechForm must display speeds in 'mm/min' after Settings units change; visible:\n{proc_text}"
    );
    assert!(
        !proc_text.contains("mm/s"),
        "StatusBar / Process UI must NOT stay hardcoded to 'mm/s' after switching Speed unit to 'mm/min'; visible:\n{proc_text}"
    );
}

#[test]
fn tech_form_manutype_zero_hides_pierce_stage_1() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    harness.state_mut().set_workspace(WorkspaceId::Process);
    harness.run_steps(2);

    {
        let tf = harness.state_mut().tech_form_mut();
        tf.show_all = false;
        tf.filter.clear();
        if let Some(entry) = tf.entry_mut("GP.ManuType") {
            entry.value = "0".to_string();
        }
    }
    harness.run_steps(2);

    let text = all_visible_labels(&harness);
    assert!(
        !text.contains("Pierce Stage 1"),
        "When GP.ManuType == 0 (No pierce), TechForm must hide 'Pierce Stage 1'; visible:\n{text}"
    );
}

#[test]
fn machine_tab0_disconnect_in_simulator_mode_shows_disconnected_and_safety_io_not_green_ok() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    harness.state_mut().set_workspace(WorkspaceId::Machine);
    harness.state_mut().workspaces.machine.selected_tab = 0;
    harness.run_steps(2);

    harness.get_by_label("Disconnect").click();
    harness.run_steps(2);

    let tab0_text = all_visible_labels(&harness);
    assert!(
        tab0_text.contains("Disconnected") || tab0_text.contains("Offline"),
        "Clicking Disconnect on Machine Tab 0 in simulator mode must show Disconnected/Offline; visible:\n{tab0_text}"
    );
    assert!(
        !tab0_text.lines().any(|l| l.trim() == "Connected"),
        "Machine Tab 0 must NOT lie and display 'Connected' after Disconnect in simulator mode"
    );

    // Monitor -> Safety I/O must NOT claim green 'OK (closed)' while offline/disconnected.
    harness.state_mut().workspaces.machine.selected_tab = 3;
    harness.run_steps(2);
    harness.get_by_label("Safety I/O").click();
    harness.run_steps(2);

    let sio_text = all_visible_labels(&harness);
    assert!(
        !sio_text.contains("OK (closed)"),
        "Monitor Safety I/O must NOT show hardcoded 'OK (closed)' while disconnected/offline; visible:\n{sio_text}"
    );
}

#[test]
fn machine_tab4_param_edit_confirm_and_export_xml_writes_edited_value() {
    let dir = tempdir().unwrap();
    let xml_path = dir.path().join("params_out.xml");
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Service);
    harness.state_mut().set_workspace(WorkspaceId::Machine);
    harness.state_mut().workspaces.machine.selected_tab = 4;
    harness.run_steps(2);

    let first_label = {
        let param_inputs: Vec<_> = harness
            .query_all_by_label_contains("Parameter ")
            .into_iter()
            .filter(|n| n.accesskit_node().role() == Role::TextInput)
            .collect();
        assert!(
            !param_inputs.is_empty(),
            "Machine Tab 4 must expose editable Parameter value text inputs in Service mode"
        );
        let lbl = param_inputs[0]
            .accesskit_node()
            .label()
            .unwrap()
            .to_string();
        param_inputs[0].focus();
        lbl
    };
    harness.run_steps(1);
    press_key(&mut harness, Key::A, ctrl_mod());
    press_key(&mut harness, Key::Backspace, Modifiers::NONE);
    harness.get_by_label(&first_label).type_text("4321");
    harness.run_steps(2);

    harness.get_by_label("Write / Apply Changes").click();
    harness.run_steps(2);
    harness.get_by_label("Confirm Write").click();
    harness.run_steps(2);

    harness
        .state_mut()
        .enqueue_file_dialog_paths([xml_path.clone()]);
    harness.get_by_label("Export XML").click();
    harness.run_steps(2);

    let xml_text = std::fs::read_to_string(&xml_path).expect("read exported params_out.xml");
    assert!(
        xml_text.contains("4321"),
        "Exported Tab 4 params_out.xml must contain the edited parameter value '4321'"
    );
}

#[test]
fn align_distribute_popover_buttons_align_and_distribute_without_unknown_command() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    let mut doc = Document::default();
    let mut p0 = rect_part("P0", 0.0, 0.0, 40.0, 20.0, 0);
    let mut p1 = rect_part("P1", 100.0, 50.0, 60.0, 20.0, 0);
    let mut p2 = rect_part("P2", 300.0, 120.0, 40.0, 20.0, 0);
    p0.selected = true;
    p1.selected = true;
    p2.selected = true;
    doc.parts = vec![p0, p1, p2];
    load_doc_and_sync(&mut harness, doc);

    // Click "Align…" -> "Center H".
    harness.get_by_label("Align…").click();
    harness.run_steps(2);
    harness.get_by_label("Center H").click();
    harness.run_steps(2);

    let centers: Vec<f64> = harness
        .state()
        .document()
        .parts
        .iter()
        .map(|p| {
            let bb = p.bbox();
            0.5 * (bb.min.x + bb.max.x)
        })
        .collect();
    assert!(
        (centers[0] - centers[1]).abs() < 1e-3 && (centers[1] - centers[2]).abs() < 1e-3,
        "Align 'Center H' popover button must align all 3 horizontal centers, got {centers:?}"
    );
    assert!(
        !harness
            .state()
            .log_lines()
            .iter()
            .any(|l| l.contains("Unknown command")),
        "Align 'Center H' must NOT emit 'Unknown command' logs: {:?}",
        harness.state().log_lines()
    );

    // Reset X positions and click "Align…" -> "Distribute H".
    {
        let app = harness.state_mut();
        app.document_mut().parts[0] = rect_part("P0", 0.0, 0.0, 40.0, 20.0, 0);
        app.document_mut().parts[1] = rect_part("P1", 80.0, 0.0, 40.0, 20.0, 0);
        app.document_mut().parts[2] = rect_part("P2", 280.0, 0.0, 40.0, 20.0, 0);
        for p in &mut app.document_mut().parts {
            p.selected = true;
        }
        app.sync_document_preserving_view();
    }
    harness.run_steps(1);
    harness.get_by_label("Align…").click();
    harness.run_steps(2);
    harness.get_by_label("Distribute H").click();
    harness.run_steps(2);

    let xs: Vec<f64> = harness
        .state()
        .document()
        .parts
        .iter()
        .map(|p| p.bbox().min.x)
        .collect();
    let gap01 = xs[1] - (xs[0] + 40.0);
    let gap12 = xs[2] - (xs[1] + 40.0);
    assert!(
        (gap01 - gap12).abs() < 1e-3,
        "Align 'Distribute H' popover button must equalize horizontal gaps (got gap01={gap01}, gap12={gap12}, xs={xs:?})"
    );
    assert!(
        !harness
            .state()
            .log_lines()
            .iter()
            .any(|l| l.contains("Unknown command")),
        "Align 'Distribute H' must NOT emit 'Unknown command' logs: {:?}",
        harness.state().log_lines()
    );
}

#[test]
fn sort_grid_is_undoable_and_restores_original_part_order() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    let mut doc = Document::default();
    doc.parts
        .push(rect_part("P_far", 400.0, 300.0, 50.0, 50.0, 0));
    doc.parts
        .push(rect_part("P_mid", 200.0, 150.0, 50.0, 50.0, 0));
    doc.parts
        .push(rect_part("P_origin", 0.0, 0.0, 50.0, 50.0, 0));
    load_doc_and_sync(&mut harness, doc);

    let original_names: Vec<String> = harness
        .state()
        .document()
        .parts
        .iter()
        .map(|p| p.name.clone())
        .collect();
    let original_order = harness.state().document().extra.get("order").cloned();

    assert!(harness.state_mut().dispatch_command("sort.grid"));
    harness.run_steps(1);
    let sorted_names: Vec<String> = harness
        .state()
        .document()
        .parts
        .iter()
        .map(|p| p.name.clone())
        .collect();
    let sorted_order = harness.state().document().extra.get("order").cloned();
    assert!(
        sorted_names != original_names || sorted_order != original_order,
        "sort.grid must update part order or document.extra['order']"
    );

    assert!(harness.state_mut().dispatch_command("edit.undo"));
    harness.run_steps(1);
    let undone_names: Vec<String> = harness
        .state()
        .document()
        .parts
        .iter()
        .map(|p| p.name.clone())
        .collect();
    let undone_order = harness.state().document().extra.get("order").cloned();
    assert!(
        undone_names == original_names && undone_order == original_order,
        "edit.undo after sort.grid must restore original order (orig_names={original_names:?}, orig_order={original_order:?}, undone_names={undone_names:?}, undone_order={undone_order:?})"
    );
}

#[test]
fn help_browser_settings_md_renders_cleanly_without_raw_markdown_syntax() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    harness.run_steps(2);

    assert!(harness.state_mut().dispatch_command("app.help"));
    harness.state_mut().dialogs.help.open_doc("settings.md");
    harness.run_steps(2);

    let text = all_visible_labels(&harness);
    assert!(
        !text.contains("**"),
        "HelpBrowser must parse inline Markdown bold rather than rendering raw '**' markers; sample:\n{}",
        text.lines().find(|l| l.contains("**")).unwrap_or_default()
    );
    assert!(
        !text.contains("|---|") && !text.contains("| --- |"),
        "HelpBrowser must render Markdown tables cleanly without raw '|---|' separator rows"
    );
}

#[test]
fn practice_coach_window_does_not_block_f5_f6_and_auto_advances_lesson1() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    load_doc_and_sync(&mut harness, short_cut_doc(100.0));
    harness.state_mut().set_workspace(WorkspaceId::Run);
    harness.run_steps(2);

    assert!(harness.state_mut().dispatch_command("practice.open"));
    harness.run_steps(2);
    assert_eq!(harness.state().dialogs.active_modal, ActiveModal::Practice);

    // Non-modal Practice coach must NOT block F6 motion key (Frame).
    let before_xyz = harness.state().head_xyz_mm();
    press_key(&mut harness, Key::F6, Modifiers::NONE);
    std::thread::sleep(Duration::from_millis(80));
    harness.run_steps(2);
    let after_xyz = harness.state().head_xyz_mm();
    let frame_logged = harness
        .state()
        .log_lines()
        .iter()
        .any(|l| l.to_ascii_lowercase().contains("fram"));
    assert!(
        frame_logged || after_xyz != before_xyz,
        "F6 (Frame) must NOT be blocked while the non-modal Practice coach window is open (logs={:?})",
        harness.state().log_lines()
    );

    // Completing Lesson 1's real action (Confirm Sheet on Run workspace) must auto-advance step_done.
    harness.get_by_label("Confirm Sheet").click();
    harness.run_steps(2);
    assert!(
        harness
            .state()
            .dialogs
            .practice
            .step_done
            .iter()
            .any(|&d| d),
        "Performing Lesson 1's real action ('Confirm Sheet') must auto-check at least one step in PracticeCoachDialog"
    );
}
