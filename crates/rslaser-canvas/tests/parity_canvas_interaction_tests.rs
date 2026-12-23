//! Red-phase parity tests for interactive `rslaser-canvas` behavior:
//! - Press-drag-release drawing (> 6 px drag threshold) for 2-click and 3-click draw tools
//! - Click-click & keyboard tool modifiers (`a`, `l`, `c`, `Backspace`, `Enter`, `+`, `-`)
//! - Distinct snap indicator kinds (`End`, `Mid`, `Center`, `Quadrant`, `Intersection`, `Grid`)
//!   and distinct immediate-backend snap marker shapes per kind
//! - Single-key canvas view/mode toggles (`V`, `H`, `N`, `L`, `K`, `J`, `S`, `P`) when focused,
//!   blocked when a `TextEdit` holds keyboard focus
//! - `tinyskia` static cache hit regression (no redundant texture re-upload on identical frame 2)

use egui::{Event, Key, Modifiers, PointerButton, Pos2, Rect, Shape, Vec2, pos2, vec2};
use rslaser_canvas::{
    BackendKind, CadCanvasState, CadCanvasWidget, CanvasBackend, CanvasContour, CanvasPart,
    CanvasScene, CanvasSegment, CanvasTool, CanvasToolDriver, DrawToolKind, SnapKind, SpatialIndex,
    ThemeMode, ToolButton, ToolMods, ToolOutput,
};
use std::sync::Arc;

const CANVAS_SIZE: Vec2 = vec2(640.0, 480.0);

/// Standalone `-p rslaser-canvas` runs without `eframe`'s `egui/default_fonts` feature unification,
/// so install a system TrueType font when `FontDefinitions::default()` has no bundled fonts.
fn new_test_ctx() -> egui::Context {
    let ctx = egui::Context::default();
    let mut fonts = egui::FontDefinitions::default();
    if fonts.font_data.is_empty() {
        let candidates = [
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Regular.ttf",
            "/System/Library/Fonts/Supplemental/Arial.ttf",
            "C:\\Windows\\Fonts\\arial.ttf",
        ];
        if let Some(bytes) = candidates.iter().find_map(|p| std::fs::read(p).ok()) {
            fonts.font_data.insert(
                "test_sans".to_string(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            fonts
                .families
                .entry(egui::FontFamily::Proportional)
                .or_default()
                .insert(0, "test_sans".to_string());
            fonts
                .families
                .entry(egui::FontFamily::Monospace)
                .or_default()
                .insert(0, "test_sans".to_string());
            ctx.set_fonts(fonts);
        }
    }
    ctx
}

struct CanvasDriver {
    ctx: egui::Context,
    state: CadCanvasState,
    time_s: f64,
}

impl CanvasDriver {
    fn new(state: CadCanvasState) -> Self {
        Self {
            ctx: new_test_ctx(),
            state,
            time_s: 0.0,
        }
    }

    fn step(&mut self, events: Vec<Event>) -> (usize, Vec<egui::epaint::ClippedShape>) {
        self.time_s += 1.0 / 60.0;
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, CANVAS_SIZE)),
            time: Some(self.time_s),
            events,
            ..Default::default()
        };
        let mut out = self.ctx.run_ui(raw, |ui| {
            ui.add(CadCanvasWidget::new(&mut self.state).desired_size(CANVAS_SIZE));
        });
        let tex_uploads = out.textures_delta.set.len();
        out.textures_delta.clear();
        (tex_uploads, out.shapes)
    }

    fn click(&mut self, pos: Pos2) {
        self.step(vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ]);
        self.step(vec![Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        }]);
    }

    fn press_drag_release(&mut self, start: Pos2, end: Pos2) {
        let mid = pos2(0.5 * (start.x + end.x), 0.5 * (start.y + end.y));
        self.step(vec![
            Event::PointerMoved(start),
            Event::PointerButton {
                pos: start,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ]);
        self.step(vec![Event::PointerMoved(mid)]);
        self.step(vec![Event::PointerMoved(end)]);
        self.step(vec![Event::PointerButton {
            pos: end,
            button: PointerButton::Primary,
            pressed: false,
            modifiers: Modifiers::NONE,
        }]);
    }

    fn press_key(&mut self, key: Key, text: Option<&str>) {
        let mut evs = vec![Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }];
        if let Some(t) = text {
            evs.push(Event::Text(t.to_string()));
        }
        self.step(evs);
        self.step(vec![Event::Key {
            key,
            physical_key: None,
            pressed: false,
            repeat: false,
            modifiers: Modifiers::NONE,
        }]);
    }
}

fn build_empty_canvas(backend: BackendKind) -> CadCanvasState {
    let mut state = CadCanvasState::new(ThemeMode::Dark);
    state.preferred_backend = backend;
    state.scene.options.table_size_mm = [640.0, 480.0];
    state.scene.options.show_rulers = false;
    state.scene.options.show_grid = false;
    state.camera.viewport_logical = [CANVAS_SIZE.x as f64, CANVAS_SIZE.y as f64];
    state.camera.scale = 1.0;
    state.camera.center_mm = [320.0, 240.0];
    state.camera.fit_mode = None;
    state
}

fn make_snap_reference_scene() -> CanvasScene {
    let state = CadCanvasState::new(ThemeMode::Dark);
    let mut scene = CanvasScene::new(&state.theme.palette);
    scene.options.table_size_mm = [640.0, 480.0];
    scene.options.show_rulers = false;

    // Horizontal line [0,0] -> [100,0] (End at [0,0]/[100,0], Mid at [50,0]).
    scene.parts.push(CanvasPart::new(
        1,
        "BaseLine",
        0,
        vec![CanvasContour::new(
            vec![CanvasSegment::line([0.0, 0.0], [100.0, 0.0])],
            false,
        )],
    ));
    // Asymmetric crossing line [30,-20] -> [30,80] (intersects BaseLine at [30,0],
    // which is neither an endpoint nor a midpoint of either segment).
    scene.parts.push(CanvasPart::new(
        2,
        "CrossLine",
        0,
        vec![CanvasContour::new(
            vec![CanvasSegment::line([30.0, -20.0], [30.0, 80.0])],
            false,
        )],
    ));
    // Full circle centered at [200,100], radius 40 (Center [200,100], Quadrant [240,100]).
    scene.parts.push(CanvasPart::new(
        3,
        "RefCircle",
        1,
        vec![CanvasContour::new(
            vec![CanvasSegment::arc(
                [240.0, 100.0],
                [240.0, 100.0],
                [200.0, 100.0],
                true,
            )],
            true,
        )],
    ));
    scene.mark_static_dirty();
    scene
}

// --------------------------------------------------------------------------- 1. Press-drag-release drawing

#[test]
fn press_drag_release_2click_tools_produce_valid_geometry() {
    let cases = [
        (DrawToolKind::Rect, true, 4usize),
        (DrawToolKind::Circle, true, 1usize),
        (DrawToolKind::Line, false, 1usize),
        (DrawToolKind::Polygon, true, 6usize),
    ];

    for (kind, expect_closed, min_segments) in cases {
        let mut st = build_empty_canvas(BackendKind::TinySkiaCached);
        st.tools.install(CanvasTool::draw(kind));
        let mut drv = CanvasDriver::new(st);
        drv.step(vec![]);

        // 160x120 px drag (> 6 px drag threshold) so egui emits drag_started/drag_stopped,
        // NOT clicked_by — catches widget.rs:497 ignoring drag gestures for draw tools.
        drv.press_drag_release(pos2(100.0, 100.0), pos2(260.0, 220.0));

        match drv.state.last_tool_output.clone() {
            Some(ToolOutput::Contours(cs)) => {
                assert!(!cs.is_empty(), "{kind:?}: expected non-empty contours");
                assert_eq!(
                    cs[0].closed, expect_closed,
                    "{kind:?}: unexpected closed flag"
                );
                assert!(
                    cs[0].segments.len() >= min_segments,
                    "{kind:?}: expected >= {min_segments} segments, got {}",
                    cs[0].segments.len()
                );
                let bb = cs[0].bbox;
                assert!(
                    (bb[2] - bb[0]) > 50.0 || (bb[3] - bb[1]) > 50.0,
                    "{kind:?}: contour bbox unexpectedly tiny: {bb:?}"
                );
            }
            other => panic!(
                "{kind:?}: press-drag-release (100,100)->(260,220) produced {other:?} instead of ToolOutput::Contours"
            ),
        }
    }
}

#[test]
fn press_drag_release_rect_matches_dragged_world_dimensions() {
    let mut st = build_empty_canvas(BackendKind::TinySkiaCached);
    st.tools.install(CanvasTool::draw(DrawToolKind::Rect));
    let mut drv = CanvasDriver::new(st);
    drv.step(vec![]);

    drv.press_drag_release(pos2(100.0, 100.0), pos2(260.0, 220.0));

    let Some(ToolOutput::Contours(cs)) = drv.state.last_tool_output.clone() else {
        panic!("Rect press-drag-release did not emit ToolOutput::Contours");
    };
    let bb = cs[0].bbox;
    assert!(
        ((bb[2] - bb[0]) - 160.0).abs() < 1.5,
        "width={}",
        bb[2] - bb[0]
    );
    assert!(
        ((bb[3] - bb[1]) - 120.0).abs() < 1.5,
        "height={}",
        bb[3] - bb[1]
    );
}

#[test]
fn press_drag_release_3click_tools_produce_valid_geometry() {
    let cases = [
        (
            DrawToolKind::Ellipse,
            pos2(160.0, 160.0),
            pos2(280.0, 160.0),
            pos2(160.0, 220.0),
            8usize,
        ),
        (
            DrawToolKind::RoundRect,
            pos2(100.0, 100.0),
            pos2(260.0, 220.0),
            pos2(260.0, 120.0),
            8usize,
        ),
        (
            DrawToolKind::Star,
            pos2(200.0, 200.0),
            pos2(300.0, 200.0),
            pos2(245.0, 200.0),
            12usize,
        ),
    ];

    for (kind, p0, p1, p2, min_segments) in cases {
        let mut st = build_empty_canvas(BackendKind::TinySkiaCached);
        st.tools.install(CanvasTool::draw(kind));
        let mut drv = CanvasDriver::new(st);
        drv.step(vec![]);

        // First two points via > 6 px press-drag-release, third point via click.
        drv.press_drag_release(p0, p1);
        drv.click(p2);

        match drv.state.last_tool_output.clone() {
            Some(ToolOutput::Contours(cs)) => {
                assert!(!cs.is_empty(), "{kind:?}: expected non-empty contours");
                assert!(cs[0].closed, "{kind:?}: expected closed contour");
                assert!(
                    cs[0].segments.len() >= min_segments,
                    "{kind:?}: expected >= {min_segments} segments, got {}",
                    cs[0].segments.len()
                );
            }
            other => panic!(
                "{kind:?}: press-drag-release + 3rd click produced {other:?} instead of ToolOutput::Contours"
            ),
        }
    }
}

// --------------------------------------------------------------------------- 2. Click-click & keyboard tool modifiers

#[test]
fn polyline_keyboard_modifiers_arc_line_backspace_and_close_work_in_widget() {
    let mut st = build_empty_canvas(BackendKind::TinySkiaCached);
    st.tools.install(CanvasTool::draw(DrawToolKind::Polyline));
    let mut drv = CanvasDriver::new(st);
    drv.step(vec![]);

    drv.click(pos2(100.0, 140.0));
    drv.click(pos2(200.0, 140.0));
    drv.press_key(Key::A, Some("a")); // tangent arc mode
    drv.click(pos2(200.0, 240.0));
    drv.press_key(Key::L, Some("l")); // back to line mode
    drv.click(pos2(340.0, 240.0)); // extra vertex to undo
    drv.press_key(Key::Backspace, None); // undo (340, 240)
    drv.press_key(Key::C, Some("c")); // close & commit

    let Some(ToolOutput::Contours(cs)) = drv.state.last_tool_output.clone() else {
        panic!(
            "Polyline 'c' key did not close/commit contour (last_tool_output={:?})",
            drv.state.last_tool_output
        );
    };
    let contour = &cs[0];
    assert!(contour.closed, "Polyline must be closed after 'c'");
    assert!(
        contour
            .segments
            .iter()
            .any(|s| matches!(s, CanvasSegment::Arc { .. })),
        "Polyline 'a' modifier was dropped: expected at least one Arc segment, got {:?}",
        contour.segments
    );
    assert!(
        contour.bbox[2] < 320.0,
        "Backspace did not undo vertex (340,240); bbox={:?}",
        contour.bbox
    );
}

#[test]
fn polyline_enter_finishes_open_contour_in_widget() {
    let mut st = build_empty_canvas(BackendKind::TinySkiaCached);
    st.tools.install(CanvasTool::draw(DrawToolKind::Polyline));
    let mut drv = CanvasDriver::new(st);
    drv.step(vec![]);

    drv.click(pos2(80.0, 120.0));
    drv.click(pos2(180.0, 120.0));
    drv.click(pos2(180.0, 220.0));
    drv.press_key(Key::Enter, None);

    let Some(ToolOutput::Contours(cs)) = drv.state.last_tool_output.clone() else {
        panic!("Polyline Enter did not finish contour");
    };
    assert!(!cs[0].closed);
    assert_eq!(cs[0].segments.len(), 2);
}

#[test]
fn polygon_plus_and_minus_keys_change_side_count_in_widget() {
    // '+' twice: default 6 -> 8 sides.
    let mut st_plus = build_empty_canvas(BackendKind::TinySkiaCached);
    st_plus
        .tools
        .install(CanvasTool::draw(DrawToolKind::Polygon));
    let mut d_plus = CanvasDriver::new(st_plus);
    d_plus.step(vec![]);
    d_plus.press_key(Key::Plus, Some("+"));
    d_plus.press_key(Key::Plus, Some("+"));
    d_plus.click(pos2(240.0, 240.0));
    d_plus.click(pos2(320.0, 240.0));
    let Some(ToolOutput::Contours(cs_plus)) = d_plus.state.last_tool_output.clone() else {
        panic!("Polygon '+' test did not produce contour");
    };
    assert_eq!(
        cs_plus[0].segments.len(),
        8,
        "Polygon '+' key was dropped: expected 8 sides, got {}",
        cs_plus[0].segments.len()
    );

    // '-' twice: default 6 -> 4 sides.
    let mut st_minus = build_empty_canvas(BackendKind::TinySkiaCached);
    st_minus
        .tools
        .install(CanvasTool::draw(DrawToolKind::Polygon));
    let mut d_minus = CanvasDriver::new(st_minus);
    d_minus.step(vec![]);
    d_minus.press_key(Key::Minus, Some("-"));
    d_minus.press_key(Key::Minus, Some("-"));
    d_minus.click(pos2(240.0, 240.0));
    d_minus.click(pos2(320.0, 240.0));
    let Some(ToolOutput::Contours(cs_minus)) = d_minus.state.last_tool_output.clone() else {
        panic!("Polygon '-' test did not produce contour");
    };
    assert_eq!(
        cs_minus[0].segments.len(),
        4,
        "Polygon '-' key was dropped: expected 4 sides, got {}",
        cs_minus[0].segments.len()
    );
}

#[test]
fn star_plus_key_changes_point_count_in_widget() {
    let mut st = build_empty_canvas(BackendKind::TinySkiaCached);
    st.tools.install(CanvasTool::draw(DrawToolKind::Star));
    let mut drv = CanvasDriver::new(st);
    drv.step(vec![]);

    drv.press_key(Key::Plus, Some("+")); // 6 -> 7 points (14 segments)
    drv.click(pos2(240.0, 240.0));
    drv.click(pos2(340.0, 240.0));
    drv.click(pos2(280.0, 240.0));

    let Some(ToolOutput::Contours(cs)) = drv.state.last_tool_output.clone() else {
        panic!("Star '+' test did not produce contour");
    };
    assert_eq!(
        cs[0].segments.len(),
        14,
        "Star '+' key was dropped: expected 14 segments (7 points), got {}",
        cs[0].segments.len()
    );
}

// --------------------------------------------------------------------------- 3. Snap kinds & single-key toggles

#[test]
fn spatial_snap_distinguishes_end_mid_center_quadrant_intersection_and_grid() {
    let mut scene = make_snap_reference_scene();
    scene.options.show_grid = true;
    let mut idx = SpatialIndex::new();
    idx.ensure_built(&scene);

    let end = idx
        .snap(&scene.parts, [1.0, 1.0], 1.0, 8.0, false, &[])
        .expect("Endpoint snap");
    assert_eq!(end.kind, SnapKind::End);

    let mid = idx
        .snap(&scene.parts, [51.0, 1.0], 1.0, 8.0, false, &[])
        .expect("Midpoint snap");
    assert_eq!(mid.kind, SnapKind::Mid);

    let ctr = idx
        .snap(&scene.parts, [201.0, 99.0], 1.0, 8.0, false, &[])
        .expect("Center snap");
    assert_eq!(ctr.kind, SnapKind::Center);

    let quad = idx
        .snap(&scene.parts, [239.0, 101.0], 1.0, 8.0, false, &[])
        .expect("Quadrant snap");
    assert_eq!(quad.kind, SnapKind::Quadrant);

    // Intersection snap at asymmetric line crossing [30, 0].
    let inter = idx
        .snap(&scene.parts, [31.0, 1.0], 1.0, 8.0, false, &[])
        .expect("Expected Intersection snap at [30, 0]");
    assert!(
        (inter.point[0] - 30.0).abs() < 1e-6 && inter.point[1].abs() < 1e-6,
        "Expected snap at intersection [30,0], got {:?}",
        inter.point
    );
    assert!(
        !matches!(
            inter.kind,
            SnapKind::End | SnapKind::Mid | SnapKind::Center | SnapKind::Quadrant
        ),
        "Intersection snap collapsed into {:?} instead of a distinct SnapKind::Intersection",
        inter.kind
    );

    // Grid snap far away from geometry when show_grid is enabled.
    let grid = idx
        .snap(&scene.parts, [401.0, 399.0], 1.0, 8.0, false, &[])
        .expect("Expected Grid snap near [400, 400] when grid is enabled");
    assert!(
        !matches!(
            grid.kind,
            SnapKind::End | SnapKind::Mid | SnapKind::Center | SnapKind::Quadrant
        ),
        "Grid snap collapsed into {:?} instead of a distinct SnapKind::Grid",
        grid.kind
    );
}

#[test]
fn immediate_backend_renders_distinct_snap_indicator_shapes_per_kind() {
    fn snap_shape_signature(world_pt: [f64; 2]) -> Vec<String> {
        let mut st = build_empty_canvas(BackendKind::Immediate);
        st.scene = make_snap_reference_scene();
        st.scene.options.show_rulers = false;
        st.scene.options.show_grid = false;
        st.camera.center_mm = [120.0, 60.0];
        st.camera.scale = 1.5;
        st.spatial.ensure_built(&st.scene);

        let mut drv = CanvasDriver::new(st);
        let (_, base_shapes) = drv.step(vec![]);
        let base_count = base_shapes.len();

        drv.state
            .tools
            .install(CanvasTool::draw(DrawToolKind::Line));
        let sp = drv.state.camera.world_to_screen(world_pt);
        let (_, with_snap) = drv.step(vec![Event::PointerMoved(pos2(sp[0] as f32, sp[1] as f32))]);
        assert!(
            drv.state.tools.last_snap.is_some(),
            "Expected tool driver to snap near {world_pt:?}"
        );

        let mut sig = Vec::new();
        for clipped in with_snap.iter().skip(base_count) {
            let tag = match &clipped.shape {
                Shape::Rect(_) => "rect".to_string(),
                Shape::Circle(_) => "circle".to_string(),
                Shape::LineSegment { .. } => "line".to_string(),
                Shape::Path(p) => format!("path:{}", p.points.len()),
                _ => "other".to_string(),
            };
            sig.push(tag);
        }
        sig
    }

    let sig_end = snap_shape_signature([0.0, 0.0]);
    let sig_mid = snap_shape_signature([50.0, 0.0]);
    let sig_center = snap_shape_signature([200.0, 100.0]);
    let sig_quad = snap_shape_signature([240.0, 100.0]);

    assert_ne!(
        sig_end, sig_mid,
        "End and Mid snap markers rendered identical shapes: {sig_end:?}"
    );
    assert_ne!(
        sig_end, sig_center,
        "End and Center snap markers rendered identical shapes: {sig_end:?}"
    );
    assert_ne!(
        sig_mid, sig_quad,
        "Mid and Quadrant snap markers rendered identical shapes: {sig_mid:?}"
    );
    assert_ne!(
        sig_center, sig_quad,
        "Center and Quadrant snap markers rendered identical shapes: {sig_center:?}"
    );

    let mut drv = CanvasToolDriver::new();
    let scene = make_snap_reference_scene();
    let mut idx = SpatialIndex::new();
    idx.ensure_built(&scene);
    drv.install(CanvasTool::draw(DrawToolKind::Line));
    let _ = drv.handle_press(
        &scene,
        &idx,
        [0.5, 0.5],
        1.0,
        ToolButton::Left,
        ToolMods::default(),
    );
    assert!(drv.active.is_some());
}

#[test]
fn canvas_single_key_toggles_fire_when_focused_and_ignore_when_text_edit_focused() {
    let mut st = build_empty_canvas(BackendKind::TinySkiaCached);
    st.scene = make_snap_reference_scene();
    st.scene.options.show_rulers = false;
    let mut drv = CanvasDriver::new(st);
    drv.step(vec![]);

    // Focus the canvas with a benign click in empty space.
    drv.click(pos2(520.0, 380.0));

    // Mode keys V / N.
    let mode_before = drv.state.mode;
    let opts_before = drv.state.scene.options.clone();
    drv.press_key(Key::N, Some("n"));
    assert!(
        drv.state.mode != mode_before || drv.state.scene.options != opts_before,
        "Single-key 'N' had no effect on focused canvas"
    );
    drv.press_key(Key::V, Some("v"));

    // View toggle keys L / K / J / S / P must each toggle a ViewOptions flag.
    for (key, ch) in [
        (Key::L, "l"),
        (Key::K, "k"),
        (Key::J, "j"),
        (Key::S, "s"),
        (Key::P, "p"),
    ] {
        let before = drv.state.scene.options.clone();
        drv.press_key(key, Some(ch));
        let after = drv.state.scene.options.clone();
        assert_ne!(
            after, before,
            "Single-key '{ch}' did not toggle any CanvasScene.options flag when canvas was focused"
        );
    }

    // Verify single-key shortcuts are suppressed when a TextEdit has keyboard focus.
    let mut text = String::new();
    let mut canvas = build_empty_canvas(BackendKind::TinySkiaCached);
    canvas.scene = make_snap_reference_scene();
    canvas.scene.options.show_rulers = false;
    let ctx = new_test_ctx();
    let edit_id = egui::Id::unique("parity_test_text_edit");
    let frame_with_edit = |ctx: &egui::Context,
                           canvas: &mut CadCanvasState,
                           text: &mut String,
                           events: Vec<Event>| {
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(640.0, 520.0))),
            events,
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            let r = ui.add(egui::TextEdit::singleline(text).id(edit_id));
            r.request_focus();
            ui.add(CadCanvasWidget::new(canvas).desired_size(CANVAS_SIZE));
        });
        out.textures_delta.clear();
    };
    frame_with_edit(&ctx, &mut canvas, &mut text, vec![]);
    let frozen_opts = canvas.scene.options.clone();
    let frozen_mode = canvas.mode;
    for (key, ch) in [
        (Key::V, "v"),
        (Key::N, "n"),
        (Key::L, "l"),
        (Key::K, "k"),
        (Key::J, "j"),
        (Key::S, "s"),
        (Key::P, "p"),
    ] {
        frame_with_edit(
            &ctx,
            &mut canvas,
            &mut text,
            vec![
                Event::Key {
                    key,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                },
                Event::Text(ch.to_string()),
            ],
        );
    }
    assert_eq!(canvas.scene.options, frozen_opts);
    assert_eq!(canvas.mode, frozen_mode);
}

// --------------------------------------------------------------------------- 4. tinyskia static cache hit regression

#[test]
fn tinyskia_cached_reuses_texture_on_identical_second_frame() {
    let mut state = build_empty_canvas(BackendKind::TinySkiaCached);
    state.scene = make_snap_reference_scene();
    state.spatial.ensure_built(&state.scene);
    let mut drv = CanvasDriver::new(state);

    // Frame 1: cold render must rasterize static layer once and upload texture once.
    let (uploads_f1, _) = drv.step(vec![]);
    assert!(
        uploads_f1 > 0,
        "Frame 1 must upload initial tinyskia texture"
    );
    assert_eq!(drv.state.tinyskia.stats().static_rebuilds, 1);

    // Frame 2: identical static_gen, viewport size, and camera zoom/pan -> zero rebuilds
    // AND zero texture re-upload (catches widget.rs:343 `cached_composites > 0` inverted bug!).
    let (uploads_f2, _) = drv.step(vec![]);
    let stats = drv.state.tinyskia.stats();
    assert_eq!(
        stats.static_rebuilds, 1,
        "Frame 2 must not re-rasterize static pixmap"
    );
    assert!(
        stats.cached_composites >= 1,
        "Frame 2 must report a cached composite hit"
    );
    assert_eq!(
        uploads_f2, 0,
        "Frame 2 re-uploaded tinyskia texture ({uploads_f2} entries) despite cache hit (widget.rs:343 `cached_composites > 0` bug)"
    );
}
