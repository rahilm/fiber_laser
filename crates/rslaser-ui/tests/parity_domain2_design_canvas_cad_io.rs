//! Red-phase Domain 2 parity suite for `rslaser-ui`:
//! Design Workspace, Interactive Canvas -> Document/PartList/Undo commit,
//! File I/O (`.rsz`, `.dxf`, `.svg`, `.chf`, `.gcode`), Drag-and-Drop,
//! Clipboard/Selection/Transforms/CAD/CAM/Craft/Sort/PDF Labels,
//! Two-way 8-column `PartList` + filter grammar, `PropertiesPanel` + `LeadDiagram`,
//! and real `BitmapDialog` PNG engraving pipeline.

use egui::{Event, Key, Modifiers, PointerButton, Pos2, pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use rslaser_formats_cad::project::{Project, load_project, save_project};
use rslaser_model::{Contour, Craft, Document, Line, Part, Point, Segment};
use rslaser_ui::{ActiveModal, AppConfig, AppTheme, RslaserApp, WorkspaceId};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tempfile::tempdir;

#[derive(Debug)]
struct TestDroppedFile(PathBuf);

impl egui::DroppedFile for TestDroppedFile {
    fn path(&self) -> &Path {
        &self.0
    }

    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

const WIN_SIZE: egui::Vec2 = vec2(1400.0, 900.0);

fn build_app(demo_mode: bool, data_dir: PathBuf) -> RslaserApp {
    RslaserApp::new(AppConfig {
        theme: AppTheme::Dark,
        demo_mode,
        simulator_mode: true,
        data_dir: Some(data_dir),
        ..AppConfig::default()
    })
}

fn build_harness(demo_mode: bool, data_dir: PathBuf) -> Harness<'static, RslaserApp> {
    Harness::builder()
        .with_size(WIN_SIZE)
        .build_eframe(move |cc| {
            RslaserApp::from_creation_context(
                cc,
                AppConfig {
                    theme: AppTheme::Dark,
                    demo_mode,
                    simulator_mode: true,
                    data_dir: Some(data_dir),
                    ..AppConfig::default()
                },
            )
        })
}

fn rect_part(name: &str, x: f64, y: f64, w: f64, h: f64, layer: i32) -> Part {
    let segs = vec![
        Segment::Line(Line::new(Point::new(x, y), Point::new(x + w, y))),
        Segment::Line(Line::new(Point::new(x + w, y), Point::new(x + w, y + h))),
        Segment::Line(Line::new(Point::new(x + w, y + h), Point::new(x, y + h))),
        Segment::Line(Line::new(Point::new(x, y + h), Point::new(x, y))),
    ];
    let mut craft = Craft::default();
    craft.layer = layer;
    let mut part = Part::new(name, vec![Contour::new(segs, true)], craft);
    part.layer = Some(layer);
    part
}

fn canvas_pt(app: &RslaserApp, dx: f32, dy: f32) -> Pos2 {
    let off = app.canvas().camera.viewport_offset_logical;
    pos2(off[0] as f32 + dx, off[1] as f32 + dy)
}

fn click_pos(harness: &mut Harness<'static, RslaserApp>, pos: Pos2) {
    harness.input_mut().events.push(Event::PointerMoved(pos));
    harness.input_mut().events.push(Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed: true,
        modifiers: Modifiers::NONE,
    });
    harness.run();
    harness.input_mut().events.push(Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    harness.run();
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
    harness.run();
    harness.input_mut().events.push(Event::PointerMoved(mid));
    harness.run();
    harness.input_mut().events.push(Event::PointerMoved(end));
    harness.run();
    harness.input_mut().events.push(Event::PointerButton {
        pos: end,
        button: PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    harness.run();
}

fn press_key(harness: &mut Harness<'static, RslaserApp>, key: Key) {
    harness.input_mut().events.push(Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    });
    harness.run();
    harness.input_mut().events.push(Event::Key {
        key,
        physical_key: None,
        pressed: false,
        repeat: false,
        modifiers: Modifiers::NONE,
    });
    harness.run();
}

fn minimal_dxf_rect() -> &'static str {
    "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n\
0\nLINE\n8\n0\n10\n0.0\n20\n0.0\n11\n120.0\n21\n0.0\n\
0\nLINE\n8\n0\n10\n120.0\n20\n0.0\n11\n120.0\n21\n80.0\n\
0\nLINE\n8\n0\n10\n120.0\n20\n80.0\n11\n0.0\n21\n80.0\n\
0\nLINE\n8\n0\n10\n0.0\n20\n80.0\n11\n0.0\n21\n0.0\n\
0\nENDSEC\n0\nEOF\n"
}

fn minimal_svg_rect() -> &'static str {
    r##"<?xml version="1.0" encoding="UTF-8"?>
<svg xmlns="http://www.w3.org/2000/svg" width="100mm" height="60mm" viewBox="0 0 100 60">
  <rect x="10" y="10" width="80" height="40" fill="none" stroke="#000000" stroke-width="0.2"/>
</svg>"##
}

// --------------------------------------------------------------------------- 1. Single Source of Truth

#[test]
fn demo_mode_false_starts_empty_and_renders_welcome_actions() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(false, dir.path().to_path_buf());
    harness.run();

    assert!(
        harness.state().document().parts.is_empty(),
        "demo_mode=false must start with empty Document, got {} parts",
        harness.state().document().parts.len()
    );
    assert!(
        harness.state().canvas().scene.parts.is_empty(),
        "demo_mode=false must start with empty CanvasScene, got {} parts",
        harness.state().canvas().scene.parts.len()
    );
    assert!(
        harness.state().part_list().rows.is_empty(),
        "demo_mode=false must start with empty PartList, got {} rows",
        harness.state().part_list().rows.len()
    );

    // Empty-canvas overlay quick actions must be reachable.
    let _ = harness.get_by_label_contains("Open File");
    let _ = harness.get_by_label_contains("Import");
    let _ = harness.get_by_label_contains("Draw Rectangle");
}

#[test]
fn demo_mode_true_populates_document_canvas_and_part_list_from_same_source() {
    let dir = tempdir().unwrap();
    let app = build_app(true, dir.path().to_path_buf());

    assert!(
        !app.document().parts.is_empty(),
        "demo_mode=true must populate Document.parts (not only canvas)"
    );
    assert_eq!(app.document().parts.len(), app.canvas().scene.parts.len());
    assert_eq!(app.document().parts.len(), app.part_list().rows.len());

    let doc_names: Vec<&str> = app
        .document()
        .parts
        .iter()
        .map(|p| p.name.as_str())
        .collect();
    let scene_names: Vec<&str> = app
        .canvas()
        .scene
        .parts
        .iter()
        .map(|p| p.name.as_str())
        .collect();
    let row_names: Vec<&str> = app
        .part_list()
        .rows
        .iter()
        .map(|r| r.name.as_str())
        .collect();
    assert_eq!(doc_names, scene_names);
    assert_eq!(doc_names, row_names);
}

// --------------------------------------------------------------------------- 2. End-to-End Canvas Draw -> Document/PartList/Undo

#[test]
fn canvas_draw_rect_commits_to_document_part_list_and_supports_undo_redo() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(false, dir.path().to_path_buf());
    harness.run();
    assert_eq!(harness.state().workspaces.active, WorkspaceId::Design);

    assert!(harness.state_mut().dispatch_command("draw.rect"));
    harness.run();

    let p0 = canvas_pt(harness.state(), 140.0, 160.0);
    let p1 = canvas_pt(harness.state(), 300.0, 260.0);
    drag_pos(&mut harness, p0, p1);

    assert_eq!(
        harness.state().document().parts.len(),
        1,
        "Drawing rect on canvas did not commit part to Document"
    );
    assert_eq!(harness.state().canvas().scene.parts.len(), 1);
    assert_eq!(harness.state().part_list().rows.len(), 1);
    assert!(
        harness.state().dirty(),
        "Committing drawn part must mark document dirty"
    );

    // Undo -> 0 parts, Redo -> 1 part.
    assert!(harness.state_mut().dispatch_command("edit.undo"));
    harness.run();
    assert_eq!(harness.state().document().parts.len(), 0);
    assert_eq!(harness.state().canvas().scene.parts.len(), 0);
    assert_eq!(harness.state().part_list().rows.len(), 0);

    assert!(harness.state_mut().dispatch_command("edit.redo"));
    harness.run();
    assert_eq!(harness.state().document().parts.len(), 1);
    assert_eq!(harness.state().canvas().scene.parts.len(), 1);
    assert_eq!(harness.state().part_list().rows.len(), 1);
}

#[test]
fn canvas_all_draw_commands_commit_and_preserve_camera_and_view_options() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(false, dir.path().to_path_buf());
    harness.run();

    // Draw initial rectangle.
    assert!(harness.state_mut().dispatch_command("draw.rect"));
    harness.run();
    let a = canvas_pt(harness.state(), 120.0, 160.0);
    let b = canvas_pt(harness.state(), 240.0, 240.0);
    drag_pos(&mut harness, a, b);
    assert_eq!(
        harness.state().document().parts.len(),
        1,
        "draw.rect must add 1 part"
    );

    // Customize camera zoom/pan + view options + selection; drawing a second shape
    // MUST preserve all of them (no fit_drawing reset on incremental sync!).
    {
        let cam = &mut harness.state_mut().canvas_mut().camera;
        cam.scale = 2.35;
        cam.center_mm = [412.5, 287.25];
        cam.fit_mode = None;
        let opts = &mut harness.state_mut().canvas_mut().scene.options;
        opts.show_bbox = true;
        opts.show_grid = true;
        opts.show_direction = false;
    }
    let saved_scale = harness.state().canvas().camera.scale;
    let saved_center = harness.state().canvas().camera.center_mm;
    let saved_opts = harness.state().canvas().scene.options.clone();

    let mut expected = 1usize;

    // 2-point drag tools.
    for cmd in ["draw.circle", "draw.line", "draw.polygon"] {
        assert!(harness.state_mut().dispatch_command(cmd), "dispatch {cmd}");
        harness.run();
        let p0 = canvas_pt(harness.state(), 160.0, 180.0);
        let p1 = canvas_pt(harness.state(), 260.0, 260.0);
        drag_pos(&mut harness, p0, p1);
        expected += 1;
        assert_eq!(
            harness.state().document().parts.len(),
            expected,
            "{cmd} did not commit a part to Document"
        );
    }

    // Camera & view options preserved after incremental commits.
    assert!(
        (harness.state().canvas().camera.scale - saved_scale).abs() < 1e-6,
        "Drawing reset camera scale from {saved_scale} to {}",
        harness.state().canvas().camera.scale
    );
    assert!(
        (harness.state().canvas().camera.center_mm[0] - saved_center[0]).abs() < 1e-6
            && (harness.state().canvas().camera.center_mm[1] - saved_center[1]).abs() < 1e-6,
        "Drawing reset camera center from {saved_center:?} to {:?}",
        harness.state().canvas().camera.center_mm
    );
    assert_eq!(
        harness.state().canvas().scene.options,
        saved_opts,
        "Drawing clobbered CanvasScene.options"
    );

    // Multi-vertex Enter-finished tools (`draw.pline`, `draw.curve`).
    for cmd in ["draw.pline", "draw.curve"] {
        assert!(harness.state_mut().dispatch_command(cmd), "dispatch {cmd}");
        harness.run();
        let p0 = canvas_pt(harness.state(), 140.0, 180.0);
        let p1 = canvas_pt(harness.state(), 220.0, 180.0);
        let p2 = canvas_pt(harness.state(), 220.0, 260.0);
        click_pos(&mut harness, p0);
        click_pos(&mut harness, p1);
        click_pos(&mut harness, p2);
        press_key(&mut harness, Key::Enter);
        expected += 1;
        assert_eq!(
            harness.state().document().parts.len(),
            expected,
            "{cmd} did not commit a part to Document"
        );
    }

    // 3-click tools (`draw.star`, `draw.ellipse`, `draw.round_rect`).
    for (cmd, p0, p1, p2) in [
        ("draw.star", (220.0, 220.0), (300.0, 220.0), (255.0, 220.0)),
        (
            "draw.ellipse",
            (220.0, 220.0),
            (310.0, 220.0),
            (220.0, 265.0),
        ),
        (
            "draw.round_rect",
            (150.0, 150.0),
            (290.0, 250.0),
            (290.0, 170.0),
        ),
    ] {
        assert!(harness.state_mut().dispatch_command(cmd), "dispatch {cmd}");
        harness.run();
        let s0 = canvas_pt(harness.state(), p0.0, p0.1);
        let s1 = canvas_pt(harness.state(), p1.0, p1.1);
        let s2 = canvas_pt(harness.state(), p2.0, p2.1);
        click_pos(&mut harness, s0);
        click_pos(&mut harness, s1);
        click_pos(&mut harness, s2);
        expected += 1;
        assert_eq!(
            harness.state().document().parts.len(),
            expected,
            "{cmd} did not commit a part to Document"
        );
    }

    // 1-click point tool.
    assert!(harness.state_mut().dispatch_command("draw.point"));
    harness.run();
    let pt = canvas_pt(harness.state(), 200.0, 200.0);
    click_pos(&mut harness, pt);
    expected += 1;
    assert_eq!(
        harness.state().document().parts.len(),
        expected,
        "draw.point did not commit a part to Document"
    );

    // Place tools (`draw.text`, `draw.qr`): confirm dialog if shown, then place on canvas.
    for cmd in ["draw.text", "draw.qr"] {
        let before = harness.state().document().parts.len();
        assert!(harness.state_mut().dispatch_command(cmd), "dispatch {cmd}");
        harness.run();
        if harness.state().dialogs.active_modal != ActiveModal::None {
            if let Some(btn) = harness.query_by_label_contains("OK") {
                btn.click();
                harness.run();
            } else if let Some(btn) = harness.query_by_label_contains("Place") {
                btn.click();
                harness.run();
            }
        }
        if harness.state().document().parts.len() == before {
            let p = canvas_pt(harness.state(), 240.0, 240.0);
            click_pos(&mut harness, p);
        }
        expected += 1;
        assert_eq!(
            harness.state().document().parts.len(),
            expected,
            "{cmd} did not commit a part to Document"
        );
    }
}

// --------------------------------------------------------------------------- 3. File I/O & Drag-Drop

#[test]
fn file_import_dxf_and_svg_load_parts_into_document() {
    let dir = tempdir().unwrap();
    let dxf_path = dir.path().join("plate.dxf");
    std::fs::write(&dxf_path, minimal_dxf_rect()).unwrap();
    let svg_path = dir.path().join("bracket.svg");
    std::fs::write(&svg_path, minimal_svg_rect()).unwrap();

    let mut app = build_app(false, dir.path().to_path_buf());
    app.enqueue_file_dialog_paths([dxf_path]);
    assert!(app.dispatch_command("file.import"));
    assert!(
        !app.document().parts.is_empty(),
        "file.import with queued .dxf path did not import parts into Document"
    );
    let after_dxf = app.document().parts.len();
    assert_eq!(app.canvas().scene.parts.len(), after_dxf);

    app.enqueue_file_dialog_paths([svg_path]);
    assert!(app.dispatch_command("file.import"));
    assert!(
        app.document().parts.len() > after_dxf,
        "file.import with queued .svg path did not add parts to Document"
    );
}

#[test]
fn file_save_as_new_and_open_roundtrip_rsz_archive() {
    let dir = tempdir().unwrap();
    let rsz_path = dir.path().join("roundtrip.rsz");

    let mut app = build_app(false, dir.path().to_path_buf());
    app.document_mut()
        .parts
        .push(rect_part("RoundTripPlate", 10.0, 20.0, 150.0, 90.0, 1));
    app.sync_document_to_scene();

    app.enqueue_file_dialog_paths([rsz_path.clone()]);
    assert!(app.dispatch_command("file.save_as"));
    assert!(rsz_path.exists(), "file.save_as did not write {rsz_path:?}");
    assert!(!app.dirty(), "file.save_as must clear dirty flag");

    // Verify archive written by file.save_as is a genuine .rsz readable by rslaser-formats-cad.
    let loaded = load_project(&rsz_path).expect("saved .rsz must load cleanly");
    assert_eq!(loaded.document.parts.len(), 1);
    assert_eq!(loaded.document.parts[0].name, "RoundTripPlate");

    // file.new must clear Document, CanvasScene, and PartList.
    assert!(app.dispatch_command("file.new"));
    assert!(
        app.document().parts.is_empty(),
        "file.new must clear Document.parts"
    );
    assert!(
        app.canvas().scene.parts.is_empty(),
        "file.new must clear CanvasScene.parts"
    );
    assert!(
        app.part_list().rows.is_empty(),
        "file.new must clear PartList.rows"
    );

    // Seed a valid .rsz independently and verify file.open restores parts identically.
    let fixture_rsz = dir.path().join("fixture.rsz");
    let mut doc = Document::default();
    doc.parts
        .push(rect_part("LoadedA", 0.0, 0.0, 120.0, 60.0, 0));
    doc.parts
        .push(rect_part("LoadedB", 150.0, 0.0, 80.0, 80.0, 2));
    save_project(&fixture_rsz, &Project::new(doc)).unwrap();

    app.enqueue_file_dialog_paths([fixture_rsz]);
    assert!(app.dispatch_command("file.open"));
    assert_eq!(
        app.document().parts.len(),
        2,
        "file.open did not load parts from .rsz archive"
    );
    assert_eq!(app.document().parts[0].name, "LoadedA");
    assert_eq!(app.document().parts[1].name, "LoadedB");
    assert_eq!(app.canvas().scene.parts.len(), 2);
}

#[test]
fn dropped_dxf_and_svg_files_import_into_document() {
    let dir = tempdir().unwrap();
    let dxf_path = dir.path().join("drop.dxf");
    std::fs::write(&dxf_path, minimal_dxf_rect()).unwrap();
    let svg_path = dir.path().join("drop.svg");
    std::fs::write(&svg_path, minimal_svg_rect()).unwrap();

    let mut harness = build_harness(false, dir.path().to_path_buf());
    harness.run();

    harness
        .input_mut()
        .dropped_files
        .push(Arc::new(TestDroppedFile(dxf_path)));
    harness.run();
    assert!(
        !harness.state().document().parts.is_empty(),
        "Dropping a .dxf file onto the app did not import parts"
    );
    let after_dxf = harness.state().document().parts.len();

    harness
        .input_mut()
        .dropped_files
        .push(Arc::new(TestDroppedFile(svg_path)));
    harness.run();
    assert!(
        harness.state().document().parts.len() > after_dxf,
        "Dropping a .svg file onto the app did not import parts"
    );
}

#[test]
fn file_export_chf_dxf_and_gcode_write_valid_non_empty_files() {
    let dir = tempdir().unwrap();
    let chf_path = dir.path().join("out.chf");
    let dxf_path = dir.path().join("out.dxf");
    let nc_path = dir.path().join("out.gcode");

    let mut app = build_app(false, dir.path().to_path_buf());
    app.document_mut()
        .parts
        .push(rect_part("ExportRect", 0.0, 0.0, 100.0, 50.0, 0));
    app.sync_document_to_scene();

    app.enqueue_file_dialog_paths([chf_path.clone()]);
    assert!(app.dispatch_command("file.export_chf"));
    assert!(
        chf_path.exists() && std::fs::metadata(&chf_path).unwrap().len() > 0,
        "file.export_chf did not write non-empty .chf file"
    );

    app.enqueue_file_dialog_paths([dxf_path.clone()]);
    assert!(app.dispatch_command("file.save_as"));
    let dxf_txt =
        std::fs::read_to_string(&dxf_path).expect("file.save_as out.dxf did not create DXF file");
    assert!(
        dxf_txt.contains("ENTITIES") && dxf_txt.contains("EOF"),
        "Exported DXF missing ENTITIES/EOF sections"
    );

    app.enqueue_file_dialog_paths([nc_path.clone()]);
    assert!(app.dispatch_command("file.save_as"));
    let nc_txt = std::fs::read_to_string(&nc_path)
        .expect("file.save_as out.gcode did not create G-code file");
    assert!(
        nc_txt.contains("G01") || nc_txt.contains("G1 "),
        "Exported G-code missing linear cut moves: {nc_txt}"
    );
}

// --------------------------------------------------------------------------- 4. Clipboard, Selection, Transform, CAM, Craft, Labels

#[test]
fn selection_clipboard_delete_and_undo_mutate_document_parts() {
    let dir = tempdir().unwrap();
    let mut app = build_app(false, dir.path().to_path_buf());
    app.document_mut()
        .parts
        .push(rect_part("P1", 0.0, 0.0, 40.0, 40.0, 0));
    app.document_mut()
        .parts
        .push(rect_part("P2", 60.0, 0.0, 40.0, 40.0, 1));
    app.sync_document_to_scene();

    assert!(app.dispatch_command("select.all"));
    assert_eq!(
        app.document().parts.iter().filter(|p| p.selected).count(),
        2,
        "select.all did not select all document parts"
    );

    assert!(app.dispatch_command("select.invert"));
    assert_eq!(
        app.document().parts.iter().filter(|p| p.selected).count(),
        0,
        "select.invert did not clear selected parts"
    );

    // Select first part, copy & paste -> 3 parts, undo -> 2 parts.
    app.document_mut().parts[0].selected = true;
    app.sync_document_to_scene();
    assert!(app.dispatch_command("edit.copy"));
    assert!(app.dispatch_command("edit.paste"));
    assert_eq!(
        app.document().parts.len(),
        3,
        "edit.copy + edit.paste did not duplicate selected part"
    );
    assert!(app.dispatch_command("edit.undo"));
    assert_eq!(
        app.document().parts.len(),
        2,
        "edit.undo did not revert paste"
    );

    // Delete selected part -> 1 part, undo -> 2 parts.
    app.document_mut().parts[0].selected = true;
    app.sync_document_to_scene();
    assert!(app.dispatch_command("edit.delete"));
    assert_eq!(
        app.document().parts.len(),
        1,
        "edit.delete did not remove selected part"
    );
    assert!(app.dispatch_command("edit.undo"));
    assert_eq!(
        app.document().parts.len(),
        2,
        "edit.undo did not restore deleted part"
    );
}

#[test]
fn transforms_mutate_part_bounding_boxes() {
    let dir = tempdir().unwrap();
    let mut app = build_app(false, dir.path().to_path_buf());
    let mut p = rect_part("Box", 10.0, 20.0, 100.0, 40.0, 0);
    p.selected = true;
    app.document_mut().parts.push(p);
    app.sync_document_to_scene();

    // Rotate 90° CW: width 100×40 becomes 40×100.
    assert!(app.dispatch_command("xform.rot_cw90"));
    let bb_rot = app.document().parts[0].bbox();
    assert!(
        (bb_rot.width() - 40.0).abs() < 1e-3 && (bb_rot.height() - 100.0).abs() < 1e-3,
        "xform.rot_cw90 expected 40x100 bbox, got {}x{}",
        bb_rot.width(),
        bb_rot.height()
    );

    // Rotate 90° CCW: back to 100×40.
    assert!(app.dispatch_command("xform.rot_ccw90"));
    let bb_back = app.document().parts[0].bbox();
    assert!(
        (bb_back.width() - 100.0).abs() < 1e-3 && (bb_back.height() - 40.0).abs() < 1e-3,
        "xform.rot_ccw90 expected 100x40 bbox, got {}x{}",
        bb_back.width(),
        bb_back.height()
    );

    // Mirror H & V preserve dimensions and keep valid geometry.
    assert!(app.dispatch_command("xform.mirror_h"));
    assert!(app.dispatch_command("xform.mirror_v"));
    let bb_m = app.document().parts[0].bbox();
    assert!((bb_m.width() - 100.0).abs() < 1e-3);

    // Scale 200% doubles dimensions to 200×80.
    assert!(app.dispatch_command("xform.scale_200"));
    let bb_s = app.document().parts[0].bbox();
    assert!(
        (bb_s.width() - 200.0).abs() < 1e-3 && (bb_s.height() - 80.0).abs() < 1e-3,
        "xform.scale_200 expected 200x80 bbox, got {}x{}",
        bb_s.width(),
        bb_s.height()
    );

    // Align left with a second part at x=250.
    let mut p2 = rect_part("Anchor", 250.0, 120.0, 50.0, 50.0, 0);
    p2.selected = true;
    app.document_mut().parts[0].selected = true;
    app.document_mut().parts.push(p2);
    app.sync_document_to_scene();
    assert!(app.dispatch_command("xform.align_left"));
    let x0 = app.document().parts[0].bbox().min.x;
    let x1 = app.document().parts[1].bbox().min.x;
    assert!(
        (x0 - x1).abs() < 1e-3,
        "xform.align_left did not align left edges: x0={x0}, x1={x1}"
    );
}

#[test]
fn cam_craft_sort_and_pdf_label_commands_execute_real_mutations() {
    let dir = tempdir().unwrap();
    let mut app = build_app(false, dir.path().to_path_buf());
    let mut p = rect_part("CutPart", 0.0, 0.0, 80.0, 60.0, 0);
    p.selected = true;
    app.document_mut().parts.push(p);
    app.sync_document_to_scene();

    // Reverse contour direction must flip segment orientation.
    let orig_start = app.document().parts[0].contours[0].segments[0].start();
    assert!(app.dispatch_command("craft.reverse"));
    let rev_start = app.document().parts[0].contours[0].segments[0].start();
    assert_ne!(
        orig_start, rev_start,
        "craft.reverse did not reverse contour segment order/direction"
    );

    // Overcut, gap, seal, microjoint, cool_auto mutate craft attributes.
    assert!(app.dispatch_command("craft.overcut"));
    assert!(
        app.document().parts[0].craft.overcut.is_some()
            || app.document().parts[0].contours[0]
                .craft
                .as_ref()
                .is_some_and(|c| c.overcut.is_some()),
        "craft.overcut did not set overcut attribute"
    );
    assert!(app.dispatch_command("craft.mj_auto"));
    assert!(
        !app.document().parts[0].craft.micro_joints.is_empty()
            || app.document().parts[0].contours[0]
                .craft
                .as_ref()
                .is_some_and(|c| !c.micro_joints.is_empty()),
        "craft.mj_auto did not add micro-joints"
    );
    assert!(app.dispatch_command("craft.cool_auto"));
    assert!(
        !app.document().parts[0].craft.cool_points.is_empty()
            || app.document().parts[0].contours[0]
                .craft
                .as_ref()
                .is_some_and(|c| !c.cool_points.is_empty()),
        "craft.cool_auto did not add cool points"
    );
    assert!(app.dispatch_command("craft.seal"));
    assert!(app.dispatch_command("craft.gap"));

    // CAM & Geometry ops dispatch cleanly (real catalog IDs).
    for cmd in [
        "camx.cleanup",
        "tool.optimize",
        "tool.share_edge",
        "cam.lead_fix",
        "geom.smooth",
        "sort.grid",
        "sort.in_out",
    ] {
        assert!(app.dispatch_command(cmd), "dispatch {cmd}");
    }

    // PDF Labels export writes a real %PDF-1.4 file.
    let labels_pdf = dir.path().join("part_labels.pdf");
    app.enqueue_file_dialog_paths([labels_pdf.clone()]);
    assert!(app.dispatch_command("labels.part_labels"));
    let pdf_bytes =
        std::fs::read(&labels_pdf).expect("labels.part_labels did not write PDF to disk");
    assert!(
        pdf_bytes.starts_with(b"%PDF-1.4"),
        "labels.part_labels did not emit valid %PDF-1.4 header"
    );

    let ticket_pdf = dir.path().join("job_ticket.pdf");
    app.enqueue_file_dialog_paths([ticket_pdf.clone()]);
    assert!(app.dispatch_command("labels.job_tickets"));
    let ticket_bytes =
        std::fs::read(&ticket_pdf).expect("labels.job_tickets did not write PDF to disk");
    assert!(
        ticket_bytes.starts_with(b"%PDF-1.4"),
        "labels.job_tickets did not emit valid %PDF-1.4 header"
    );

    assert!(app.dispatch_command("labels.etch_part_ids"));
}

// --------------------------------------------------------------------------- 5. PartList, PropertiesPanel, LeadDiagram & BitmapDialog

#[test]
fn part_list_8_columns_filter_grammar_and_two_way_selection() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(false, dir.path().to_path_buf());
    {
        let doc = harness.state_mut().document_mut();
        doc.parts
            .push(rect_part("Small_100x80", 0.0, 0.0, 100.0, 80.0, 0));
        doc.parts
            .push(rect_part("Med_200x120", 140.0, 0.0, 200.0, 120.0, 1));
        doc.parts
            .push(rect_part("Large_260x180", 380.0, 0.0, 260.0, 180.0, 2));
    }
    harness.state_mut().sync_document_to_scene();
    harness.run();

    // Filter grammar: #2, >150, <150.
    harness.state_mut().part_list_mut().filter = "#2".to_string();
    assert_eq!(
        harness.state().part_list().visible_count(),
        1,
        "PartList filter '#2' must match exactly 1 row (part #2)"
    );
    harness.state_mut().part_list_mut().filter = ">150".to_string();
    assert_eq!(
        harness.state().part_list().visible_count(),
        2,
        "PartList filter '>150' must match 200x120 and 260x180"
    );
    harness.state_mut().part_list_mut().filter = "<150".to_string();
    assert_eq!(
        harness.state().part_list().visible_count(),
        1,
        "PartList filter '<150' must match only 100x80"
    );
    harness.state_mut().part_list_mut().filter.clear();
    harness.run();

    // 8 columns must be present in PartList header.
    for header in [
        "#", "Name", "Layer", "Tech", "State", "Size", "Order", "Contours",
    ] {
        assert!(
            harness.query_by_label(header).is_some(),
            "PartList missing required column header '{header}'"
        );
    }

    // Two-way selection: clicking row 2 updates canvas & document selection.
    harness.get_by_label_contains("Med_200x120").click();
    harness.run();
    assert_eq!(
        harness.state().canvas().selected_indices(),
        vec![1],
        "Clicking row in PartList did not sync selection to CadCanvasState"
    );
    assert!(
        harness.state().document().parts[1].selected,
        "Clicking row in PartList did not set Document.parts[1].selected"
    );
}

#[test]
fn properties_panel_mutates_document_layer_size_and_lead_diagram() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(false, dir.path().to_path_buf());
    let mut p = rect_part("PropBox", 10.0, 10.0, 100.0, 60.0, 0);
    p.selected = true;
    harness.state_mut().document_mut().parts.push(p);
    harness.state_mut().sync_document_to_scene();
    harness.run();

    // Width/Height/Layer edit controls must be exposed in PropertiesPanel and mutate Document.
    let width_input = harness.get_by_label_contains("Width");
    width_input.click();
    harness.input_mut().events.push(Event::Key {
        key: Key::A,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::CTRL,
    });
    harness
        .input_mut()
        .events
        .push(Event::Text("150".to_string()));
    press_key(&mut harness, Key::Enter);
    assert!(
        (harness.state().document().parts[0].bbox().width() - 150.0).abs() < 1.0,
        "Editing Width in PropertiesPanel did not mutate Document part width (got {})",
        harness.state().document().parts[0].bbox().width()
    );

    // Lead-in length edit must update LeadDiagram and Document part craft.
    let orig_lead = harness.state().lead_diagram().length_mm;
    let lead_input = harness.get_by_label_contains("Lead-in");
    lead_input.click();
    harness.input_mut().events.push(Event::Key {
        key: Key::A,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::CTRL,
    });
    harness
        .input_mut()
        .events
        .push(Event::Text("6.5".to_string()));
    press_key(&mut harness, Key::Enter);
    assert!(
        (harness.state().lead_diagram().length_mm - orig_lead).abs() > 0.1,
        "Editing Lead-in in PropertiesPanel did not update LeadDiagram"
    );
    assert!(
        (harness.state().document().parts[0].craft.lead_in.length - 6.5).abs() < 0.1,
        "Editing Lead-in in PropertiesPanel did not mutate Document craft.lead_in.length"
    );
}

#[test]
fn bitmap_dialog_loads_png_applies_dither_and_adds_raster_part() {
    let dir = tempdir().unwrap();
    let png_path = dir.path().join("gradient_32x32.png");
    let img = image::RgbImage::from_fn(32, 32, |x, y| {
        let v = ((x * 4 + y * 4).min(255)) as u8;
        image::Rgb([v, v, v])
    });
    img.save(&png_path).unwrap();

    let mut harness = build_harness(false, dir.path().to_path_buf());
    harness.run();

    // Canonical 350-catalog command ID is "file.bitmap" (catches dead "bitmap.engrave" match arm!).
    assert!(harness.state_mut().dispatch_command("file.bitmap"));
    harness.run();
    assert_eq!(
        harness.state().dialogs.active_modal,
        ActiveModal::Bitmap,
        "file.bitmap must open ActiveModal::Bitmap"
    );
    assert!(harness.state().dialogs.bitmap.open);

    // Load PNG via deterministic headless file dialog queue.
    harness.state_mut().enqueue_file_dialog_paths([png_path]);
    harness.get_by_label_contains("Open image").click();
    harness.run();

    // Apply dither/halftone and accept.
    if let Some(dither) = harness.query_by_label_contains("Dither") {
        dither.click();
        harness.run();
    }
    let accept = harness
        .query_by_label_contains("Accept")
        .or_else(|| harness.query_by_label_contains("Add to drawing"))
        .or_else(|| harness.query_by_label_contains("OK"))
        .expect("BitmapDialog must offer an Accept / Add to drawing / OK action");
    accept.click();
    harness.run();

    assert!(
        harness
            .state()
            .document()
            .parts
            .iter()
            .any(|p| p.raster.is_some()),
        "Accepting BitmapDialog must add a raster engraving Part to Document.parts"
    );
}
