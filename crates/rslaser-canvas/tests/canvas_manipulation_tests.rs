//! Comprehensive tests for Sub-Wave 4A direct CAD canvas manipulation, handles,
//! node editing, arrow nudging, contour-pick snap suppression, ManualSort badges
//! and finish/cancel semantics, hover coordinate accuracy, context menu hook,
//! cursor icons, HUD zoom/snap/grid indicators, and zero-copy TinySkia caching.

use egui::{CursorIcon, Event, Key, Modifiers, PointerButton, Pos2, Rect, Shape, Vec2, pos2, vec2};
use rslaser_canvas::widget::{HANDLE_OFFSET_PX, ROTATE_STEM_PX};
use rslaser_canvas::{
    BackendKind, CadCanvasState, CadCanvasWidget, CanvasBackend, CanvasContour, CanvasEdit,
    CanvasMode, CanvasPart, CanvasScene, CanvasSegment, CanvasTool, CraftPickKind, EditPickKind,
    ThemeMode, ToolOutput,
};
use std::f64::consts::PI;
use std::sync::Arc;

const CANVAS_SIZE: Vec2 = vec2(800.0, 600.0);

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

struct Driver {
    ctx: egui::Context,
    state: CadCanvasState,
    offset: Pos2,
    time_s: f64,
}

impl Driver {
    fn new(state: CadCanvasState) -> Self {
        Self::with_offset(state, Pos2::ZERO)
    }

    fn with_offset(state: CadCanvasState, offset: Pos2) -> Self {
        Self {
            ctx: new_test_ctx(),
            state,
            offset,
            time_s: 0.0,
        }
    }

    fn step_full_mods(
        &mut self,
        mut events: Vec<Event>,
        modifiers: Modifiers,
    ) -> (usize, CursorIcon, Vec<egui::epaint::ClippedShape>) {
        self.time_s += 1.0 / 60.0;
        events.insert(0, Event::ModifiersChanged(modifiers));
        let win_size = vec2(self.offset.x + CANVAS_SIZE.x, self.offset.y + CANVAS_SIZE.y);
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, win_size)),
            time: Some(self.time_s),
            events,
            ..Default::default()
        };
        let mut out = self.ctx.run_ui(raw, |ui| {
            let child_rect = Rect::from_min_size(self.offset, CANVAS_SIZE);
            ui.scope_builder(egui::UiBuilder::new().max_rect(child_rect), |ui| {
                ui.add(CadCanvasWidget::new(&mut self.state).desired_size(CANVAS_SIZE));
            });
        });
        let uploads = out.textures_delta.set.len();
        let cursor = out.platform_output.cursor_icon;
        out.textures_delta.clear();
        (uploads, cursor, out.shapes)
    }

    fn step_full(
        &mut self,
        events: Vec<Event>,
    ) -> (usize, CursorIcon, Vec<egui::epaint::ClippedShape>) {
        self.step_full_mods(events, Modifiers::NONE)
    }

    fn step(&mut self, events: Vec<Event>) {
        let _ = self.step_full_mods(events, Modifiers::NONE);
    }

    fn step_mods(&mut self, events: Vec<Event>, mods: Modifiers) {
        let _ = self.step_full_mods(events, mods);
    }

    fn world_to_px(&self, w: [f64; 2]) -> Pos2 {
        let s = self.state.camera.world_to_screen(w);
        pos2(self.offset.x + s[0] as f32, self.offset.y + s[1] as f32)
    }

    fn click(&mut self, pos: Pos2, mods: Modifiers) {
        self.step_mods(
            vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: mods,
                },
            ],
            mods,
        );
        self.step_mods(
            vec![Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: mods,
            }],
            mods,
        );
    }

    fn right_click(&mut self, pos: Pos2) {
        self.step(vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Secondary,
                pressed: true,
                modifiers: Modifiers::NONE,
            },
        ]);
        self.step(vec![Event::PointerButton {
            pos,
            button: PointerButton::Secondary,
            pressed: false,
            modifiers: Modifiers::NONE,
        }]);
    }

    fn drag(&mut self, start: Pos2, end: Pos2, mods: Modifiers) {
        let mid = pos2(0.5 * (start.x + end.x), 0.5 * (start.y + end.y));
        self.step_mods(
            vec![
                Event::PointerMoved(start),
                Event::PointerButton {
                    pos: start,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: mods,
                },
            ],
            mods,
        );
        self.step_mods(vec![Event::PointerMoved(mid)], mods);
        self.step_mods(vec![Event::PointerMoved(end)], mods);
        self.step_mods(
            vec![Event::PointerButton {
                pos: end,
                button: PointerButton::Primary,
                pressed: false,
                modifiers: mods,
            }],
            mods,
        );
    }

    fn press_key(&mut self, key: Key, mods: Modifiers) {
        self.step_mods(
            vec![Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: mods,
            }],
            mods,
        );
        self.step_mods(
            vec![Event::Key {
                key,
                physical_key: None,
                pressed: false,
                repeat: false,
                modifiers: mods,
            }],
            mods,
        );
    }
}

fn rect_part(id: u64, name: &str, x: f64, y: f64, w: f64, h: f64, selected: bool) -> CanvasPart {
    let mut p = CanvasPart::new(
        id,
        name,
        0,
        vec![CanvasContour::new(
            vec![
                CanvasSegment::line([x, y], [x + w, y]),
                CanvasSegment::line([x + w, y], [x + w, y + h]),
                CanvasSegment::line([x + w, y + h], [x, y + h]),
                CanvasSegment::line([x, y + h], [x, y]),
            ],
            true,
        )],
    );
    p.selected = selected;
    p
}

fn base_state(parts: Vec<CanvasPart>) -> CadCanvasState {
    let mut st = CadCanvasState::new(ThemeMode::Dark);
    st.preferred_backend = BackendKind::TinySkiaCached;
    let mut scene = CanvasScene::new(&st.theme.palette);
    scene.options.show_rulers = false;
    scene.options.show_grid = false;
    scene.parts = parts;
    scene.mark_static_dirty();
    st.scene = scene;
    st.camera.viewport_logical = [CANVAS_SIZE.x as f64, CANVAS_SIZE.y as f64];
    st.camera.center_mm = [100.0, 50.0];
    st.camera.scale = 2.0;
    st.camera.fit_mode = None;
    st.spatial.ensure_built(&st.scene);
    st
}

#[test]
fn tinyskia_idle_frame_short_circuits_with_zero_upload_and_no_double_snap() {
    let mut st = base_state(vec![rect_part(1, "A", 0.0, 0.0, 100.0, 80.0, false)]);
    st.scene.live.snap_markers = vec![[0.0, 0.0]];
    st.scene.mark_live_dirty();
    let mut drv = Driver::new(st);

    let (u1, _, shapes1) = drv.step_full(vec![]);
    assert!(u1 >= 1, "Frame 1 must upload initial tinyskia texture");
    let s1 = drv.state.tinyskia.stats();
    assert_eq!(s1.static_rebuilds, 1);
    assert_eq!(s1.full_renders, 1);
    // Foreground snap overlay draws the square End marker; the pixmap should NOT bake it in.
    let pm = drv.state.tinyskia.last_pixmap().expect("pixmap exists");
    let sp = drv.world_to_px([0.0, 0.0]);
    let marker_px_col = drv.state.theme.palette.marker;
    let sample_x = (sp.x.round() as u32 + 5).min(pm.width() - 1);
    let sample_y = (sp.y.round() as u32).min(pm.height() - 1);
    let idx = ((sample_y * pm.width() + sample_x) * 4) as usize;
    assert_ne!(
        [pm.data()[idx], pm.data()[idx + 1], pm.data()[idx + 2]],
        [marker_px_col.r, marker_px_col.g, marker_px_col.b],
        "Snap marker must NOT be double-drawn inside tinyskia pixmap"
    );
    assert!(
        shapes1.iter().any(|cs| matches!(cs.shape, Shape::Rect(_))),
        "Foreground overlay must draw snap marker shape"
    );

    // Frame 2..4: completely idle — zero texture uploads, zero full_renders, cached_composites increments!
    let prev_full = drv.state.tinyskia.stats().full_renders;
    let prev_comp = drv.state.tinyskia.stats().cached_composites;
    for _ in 0..3 {
        let (uploads, _, _) = drv.step_full(vec![]);
        assert_eq!(uploads, 0, "Idle frame must not re-upload texture");
    }
    let s2 = drv.state.tinyskia.stats();
    assert_eq!(s2.static_rebuilds, 1);
    assert_eq!(s2.full_renders, prev_full);
    assert_eq!(s2.cached_composites, prev_comp + 3);
}

#[test]
fn direct_drag_move_edge_interior_unselected_and_short_click_select() {
    let mut drv = Driver::new(base_state(vec![
        rect_part(10, "P1", 0.0, 0.0, 100.0, 80.0, true),
        rect_part(20, "P2", 140.0, 0.0, 60.0, 60.0, false),
    ]));
    drv.step(vec![]);

    // 1. Drag selected part by its top edge (+60 px, +40 px) => (+30 mm, -20 mm).
    let start = drv.world_to_px([50.0, 80.0]);
    let end = pos2(start.x + 60.0, start.y + 40.0);
    drv.drag(start, end, Modifiers::NONE);
    assert!(drv.state.selection_band.is_none());
    assert_eq!(
        drv.state.take_pending_edits(),
        vec![CanvasEdit::Translate {
            part_ids: vec![10],
            dx_mm: 30.0,
            dy_mm: -20.0,
            coalesced_key: None,
        }]
    );

    // 2. Drag selected part from its interior [50, 40].
    let i_start = drv.world_to_px([50.0, 40.0]);
    let i_end = pos2(i_start.x - 20.0, i_start.y - 30.0);
    drv.drag(i_start, i_end, Modifiers::NONE);
    assert_eq!(
        drv.state.take_pending_edits(),
        vec![CanvasEdit::Translate {
            part_ids: vec![10],
            dx_mm: -10.0,
            dy_mm: 15.0,
            coalesced_key: None,
        }]
    );

    // 3. Drag an unselected part's edge selects it immediately and translates only it.
    let p2_edge = drv.world_to_px([170.0, 60.0]);
    drv.drag(p2_edge, pos2(p2_edge.x + 40.0, p2_edge.y), Modifiers::NONE);
    assert_eq!(drv.state.selected_indices(), vec![1]);
    assert_eq!(
        drv.state.take_pending_edits(),
        vec![CanvasEdit::Translate {
            part_ids: vec![20],
            dx_mm: 20.0,
            dy_mm: 0.0,
            coalesced_key: None,
        }]
    );

    // 4. Short Shift+Click on selected P2 toggles it off without emitting an edit.
    drv.click(p2_edge, Modifiers::SHIFT);
    assert!(drv.state.take_pending_edits().is_empty());
    assert!(drv.state.selected_indices().is_empty());
}

#[test]
fn direct_drag_snaps_excluding_dragged_part_and_shift_bypasses_snap() {
    // Part 1 selected at [0..50, 0..50]; Part 2 stationary at [100..150, 0..50].
    let mut drv = Driver::new(base_state(vec![
        rect_part(1, "Moving", 0.0, 0.0, 50.0, 50.0, true),
        rect_part(2, "Target", 100.0, 0.0, 50.0, 50.0, false),
    ]));
    drv.step(vec![]);

    // Drag from [25, 25] to [99, 1] (within 8 px snap tol of Part 2 endpoint [100, 0]).
    let s = drv.world_to_px([25.0, 25.0]);
    let e = drv.world_to_px([99.0, 1.0]);
    drv.drag(s, e, Modifiers::NONE);
    let edits = drv.state.take_pending_edits();
    assert_eq!(edits.len(), 1);
    match &edits[0] {
        CanvasEdit::Translate {
            part_ids,
            dx_mm,
            dy_mm,
            ..
        } => {
            assert_eq!(part_ids, &[1]);
            assert!((*dx_mm - 75.0).abs() < 1e-6 && (*dy_mm - (-25.0)).abs() < 1e-6);
        }
        other => panic!("expected Translate, got {other:?}"),
    }

    // With Shift held, snap is bypassed and raw cursor displacement is emitted.
    drv.drag(s, e, Modifiers::SHIFT);
    let edits = drv.state.take_pending_edits();
    assert_eq!(edits.len(), 1);
    match &edits[0] {
        CanvasEdit::Translate { dx_mm, dy_mm, .. } => {
            assert!((*dx_mm - 74.0).abs() < 1e-6 && (*dy_mm - (-24.0)).abs() < 1e-6);
        }
        other => panic!("expected Translate, got {other:?}"),
    }
}

#[test]
fn resize_handles_corner_shift_aspect_alt_center_and_rotate_handle_shift_15deg() {
    let mut drv = Driver::new(base_state(vec![rect_part(
        1, "Box", 0.0, 0.0, 100.0, 80.0, true,
    )]));
    drv.step(vec![]);

    // Hover over SE handle (padded outward by HANDLE_OFFSET_PX) shows ResizeNwSe cursor.
    let se_px = drv.world_to_px([100.0, 0.0]) + vec2(HANDLE_OFFSET_PX, HANDLE_OFFSET_PX);
    let (_, cursor, _) = drv.step_full(vec![Event::PointerMoved(se_px)]);
    assert_eq!(cursor, CursorIcon::ResizeNwSe);

    // Drag SE handle so cursor lands at (150, -40) -> anchor NW (0, 80), sx=1.5, sy=1.5.
    let se_end = drv.world_to_px([150.0, -40.0]);
    drv.drag(se_px, se_end, Modifiers::NONE);
    let edits = drv.state.take_pending_edits();
    assert_eq!(edits.len(), 1);
    match &edits[0] {
        CanvasEdit::Scale {
            part_ids,
            anchor_mm,
            sx,
            sy,
        } => {
            assert_eq!(part_ids, &[1]);
            assert!((anchor_mm[0] - 0.0).abs() < 1e-6 && (anchor_mm[1] - 80.0).abs() < 1e-6);
            assert!((*sx - 1.5).abs() < 1e-3 && (*sy - 1.5).abs() < 1e-3);
        }
        other => panic!("expected Scale, got {other:?}"),
    }

    // Drag E edge handle with Alt -> scales horizontally around center (50, 40).
    let e_px = drv.world_to_px([100.0, 40.0]) + vec2(HANDLE_OFFSET_PX, 0.0);
    let e_end = drv.world_to_px([125.0, 40.0]);
    drv.drag(e_px, e_end, Modifiers::ALT);
    let edits = drv.state.take_pending_edits();
    assert_eq!(edits.len(), 1);
    match &edits[0] {
        CanvasEdit::Scale {
            anchor_mm, sx, sy, ..
        } => {
            assert!((anchor_mm[0] - 50.0).abs() < 1e-6 && (anchor_mm[1] - 40.0).abs() < 1e-6);
            assert!((*sx - 1.5).abs() < 1e-3 && (*sy - 1.0).abs() < 1e-6);
        }
        other => panic!("expected Scale, got {other:?}"),
    }

    // Drag SE corner with Shift -> locks aspect ratio (`|sx| == |sy|`).
    let se_asym = drv.world_to_px([200.0, 20.0]); // sx=2.0, sy=0.75 -> locked to 2.0, 2.0
    drv.drag(se_px, se_asym, Modifiers::SHIFT);
    let edits = drv.state.take_pending_edits();
    assert_eq!(edits.len(), 1);
    match &edits[0] {
        CanvasEdit::Scale { sx, sy, .. } => {
            assert!((*sx - 2.0).abs() < 1e-3 && (*sy - 2.0).abs() < 1e-3);
        }
        other => panic!("expected locked Scale, got {other:?}"),
    }

    // Drag Rotate handle 22 px above N=(50, 80) with Shift -> snaps to 15° increments.
    let n_px = drv.world_to_px([50.0, 80.0]);
    let rot_px = pos2(n_px.x, n_px.y - ROTATE_STEM_PX);
    // Target ~18° CW from straight up -> snaps to -15° (-PI/12).
    let ang_cw = (90.0 - 18.0_f64).to_radians();
    let rot_target = drv.world_to_px([50.0 + 80.0 * ang_cw.cos(), 40.0 + 80.0 * ang_cw.sin()]);
    drv.drag(rot_px, rot_target, Modifiers::SHIFT);
    let edits = drv.state.take_pending_edits();
    assert_eq!(edits.len(), 1);
    match &edits[0] {
        CanvasEdit::Rotate {
            part_ids,
            center_mm,
            angle_rad,
        } => {
            assert_eq!(part_ids, &[1]);
            assert!((center_mm[0] - 50.0).abs() < 1e-6 && (center_mm[1] - 40.0).abs() < 1e-6);
            assert!(
                (*angle_rad - (-PI / 12.0)).abs() < 1e-4,
                "expected snapped -15 deg, got {} deg",
                angle_rad.to_degrees()
            );
        }
        other => panic!("expected Rotate, got {other:?}"),
    }
}

#[test]
fn arrow_key_nudge_modifiers_y_up_and_text_edit_suppression() {
    let mut drv = Driver::new(base_state(vec![rect_part(
        1, "Nudge", 0.0, 0.0, 100.0, 80.0, true,
    )]));
    drv.state.nudge_step_mm = 2.0;
    drv.step(vec![]);

    drv.press_key(Key::ArrowRight, Modifiers::NONE);
    drv.press_key(Key::ArrowUp, Modifiers::SHIFT);
    drv.press_key(Key::ArrowDown, Modifiers::ALT);
    drv.press_key(Key::ArrowLeft, Modifiers::CTRL);
    let edits = drv.state.take_pending_edits();
    assert_eq!(
        edits,
        vec![
            CanvasEdit::Translate {
                part_ids: vec![1],
                dx_mm: 2.0,
                dy_mm: 0.0,
                coalesced_key: Some("nudge"),
            },
            CanvasEdit::Translate {
                part_ids: vec![1],
                dx_mm: 0.0,
                dy_mm: 20.0,
                coalesced_key: Some("nudge"),
            },
            CanvasEdit::Translate {
                part_ids: vec![1],
                dx_mm: 0.0,
                dy_mm: -0.2,
                coalesced_key: Some("nudge"),
            },
            CanvasEdit::Translate {
                part_ids: vec![1],
                dx_mm: -0.2,
                dy_mm: 0.0,
                coalesced_key: Some("nudge"),
            },
        ]
    );

    // Focused TextEdit suppresses nudging completely.
    let ctx = new_test_ctx();
    let mut text = String::new();
    let mut st = base_state(vec![rect_part(1, "Nudge", 0.0, 0.0, 100.0, 80.0, true)]);
    let edit_id = egui::Id::unique("nudge_block_edit");
    for evs in [
        vec![],
        vec![Event::Key {
            key: Key::ArrowRight,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        }],
    ] {
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(800.0, 640.0))),
                events: evs,
                ..Default::default()
            },
            |ui| {
                ui.add(egui::TextEdit::singleline(&mut text).id(edit_id))
                    .request_focus();
                ui.add(CadCanvasWidget::new(&mut st).desired_size(CANVAS_SIZE));
            },
        );
        out.textures_delta.clear();
    }
    assert!(st.take_pending_edits().is_empty());
}

#[test]
fn hover_world_mm_strictly_none_outside_canvas_rect() {
    let mut drv = Driver::with_offset(
        base_state(vec![rect_part(1, "A", 0.0, 0.0, 50.0, 50.0, false)]),
        pos2(60.0, 40.0),
    );
    // Pointer inside left sidebar (20, 200) -> outside canvas rect!
    drv.step(vec![Event::PointerMoved(pos2(20.0, 200.0))]);
    assert!(!drv.state.pointer_in_canvas);
    assert!(drv.state.hover_world_mm.is_none());

    // Pointer inside canvas at center -> exact world center [100, 50].
    let center = pos2(60.0 + CANVAS_SIZE.x * 0.5, 40.0 + CANVAS_SIZE.y * 0.5);
    drv.step(vec![Event::PointerMoved(center)]);
    assert!(drv.state.pointer_in_canvas);
    let w = drv
        .state
        .hover_world_mm
        .expect("hover coords inside canvas");
    assert!((w[0] - 100.0).abs() < 1e-3 && (w[1] - 50.0).abs() < 1e-3);

    // Move back outside -> cleared to None.
    drv.step(vec![Event::PointerMoved(pos2(10.0, 10.0))]);
    assert!(!drv.state.pointer_in_canvas);
    assert!(drv.state.hover_world_mm.is_none());
}

#[test]
fn pick_tools_disable_snap_and_manual_sort_badges_enter_and_right_click() {
    let mut drv = Driver::new(base_state(vec![
        rect_part(1, "PartA", 0.0, 0.0, 80.0, 80.0, false),
        rect_part(2, "PartB", 140.0, 0.0, 80.0, 80.0, false),
    ]));
    drv.step(vec![]);

    // 1. CraftPick near endpoint (0,0) at (2.0, 0.0) must NOT snap to (0,0).
    drv.state
        .tools
        .install(CanvasTool::craft_pick(CraftPickKind::StartPoint));
    let near_end = drv.world_to_px([2.0, 0.0]);
    drv.click(near_end, Modifiers::NONE);
    assert!(drv.state.active_snap.is_none());
    match drv.state.take_tool_output() {
        Some(ToolOutput::CraftPick { point, hit, .. }) => {
            assert!(hit.is_some());
            assert!((point[0] - 2.0).abs() < 1e-3 && point[1].abs() < 1e-3);
        }
        other => panic!("expected CraftPick, got {other:?}"),
    }

    // 2. EditPick near endpoint (80, 0) at (78.0, 0.0) must NOT snap to (80, 0).
    drv.state
        .tools
        .install(CanvasTool::edit_pick(EditPickKind::Split));
    let near_corner = drv.world_to_px([78.0, 0.0]);
    drv.click(near_corner, Modifiers::NONE);
    match drv.state.take_tool_output() {
        Some(ToolOutput::EditPick { point, .. }) => {
            assert!((point[0] - 78.0).abs() < 1e-3 && point[1].abs() < 1e-3);
        }
        other => panic!("expected EditPick, got {other:?}"),
    }

    // 3. ManualSort: click B then A -> live badges "1" and "2" rendered -> Enter finishes & exits!
    drv.state.tools.install(CanvasTool::manual_sort());
    let pb = drv.world_to_px([180.0, 80.0]);
    let pa = drv.world_to_px([40.0, 80.0]);
    drv.click(pb, Modifiers::NONE);
    drv.click(pa, Modifiers::NONE);
    let (_, _, shapes) = drv.step_full(vec![]);
    let badge_texts: Vec<String> = shapes
        .iter()
        .filter_map(|cs| match &cs.shape {
            Shape::Text(t) => Some(t.galley.text().to_string()),
            _ => None,
        })
        .collect();
    assert!(
        badge_texts.contains(&"1".to_string()) && badge_texts.contains(&"2".to_string()),
        "Expected ManualSort badges '1' and '2', got {badge_texts:?}"
    );
    drv.press_key(Key::Enter, Modifiers::NONE);
    assert!(drv.state.tools.active.is_none());
    assert_eq!(
        drv.state.take_tool_output(),
        Some(ToolOutput::ManualSortAssign {
            order: vec![(1, 0), (0, 0)]
        })
    );

    // 4. ManualSort right-click when non-empty finishes & exits cleanly without context menu.
    drv.state.tools.install(CanvasTool::manual_sort());
    drv.click(pa, Modifiers::NONE);
    drv.right_click(pa);
    assert!(drv.state.tools.active.is_none());
    assert_eq!(
        drv.state.take_tool_output(),
        Some(ToolOutput::ManualSortAssign {
            order: vec![(0, 0)]
        })
    );
    assert!(drv.state.take_pending_context_commands().is_empty());

    // 5. ManualSort empty right-click & Enter cancel cleanly with None output.
    drv.state.tools.install(CanvasTool::manual_sort());
    let _ = drv.state.take_tool_output();
    drv.press_key(Key::Enter, Modifiers::NONE);
    assert!(drv.state.tools.active.is_none());
    assert!(drv.state.take_tool_output().is_none());

    drv.state.tools.install(CanvasTool::manual_sort());
    drv.right_click(pa);
    assert!(drv.state.tools.active.is_none());
    assert!(drv.state.take_tool_output().is_none());
}

#[test]
fn node_mode_drag_vertex_arc_mid_delete_and_double_click_insert() {
    // Closed contour with 1 line and 1 semicircular arc.
    let arc_part = {
        let mut p = CanvasPart::new(
            7,
            "ArcShape",
            0,
            vec![CanvasContour::new(
                vec![
                    CanvasSegment::line([0.0, 0.0], [100.0, 0.0]),
                    CanvasSegment::arc([100.0, 0.0], [0.0, 0.0], [50.0, 0.0], true),
                ],
                true,
            )],
        );
        p.selected = true;
        p
    };
    let mut drv = Driver::new(base_state(vec![arc_part]));
    drv.state.mode = CanvasMode::Node;
    drv.step(vec![]);

    // 1. Drag start vertex (0, 0) to (-10, -20).
    let v0 = drv.world_to_px([0.0, 0.0]);
    let v0_end = drv.world_to_px([-10.0, -20.0]);
    drv.drag(v0, v0_end, Modifiers::NONE);
    let edits = drv.state.take_pending_edits();
    assert_eq!(edits.len(), 1);
    match &edits[0] {
        CanvasEdit::MoveVertex {
            part_id,
            contour_index,
            segment_index,
            is_arc_mid,
            new_pos_mm,
        } => {
            assert_eq!(
                (*part_id, *contour_index, *segment_index, *is_arc_mid),
                (7, 0, 0, false)
            );
            assert!(
                (new_pos_mm[0] - (-10.0)).abs() < 1e-3 && (new_pos_mm[1] - (-20.0)).abs() < 1e-3
            );
        }
        other => panic!("expected MoveVertex, got {other:?}"),
    }

    // 2. Drag arc midpoint (50, 50) to (50, 70).
    let amid = drv.world_to_px([50.0, 50.0]);
    let amid_end = drv.world_to_px([50.0, 70.0]);
    drv.drag(amid, amid_end, Modifiers::NONE);
    let edits = drv.state.take_pending_edits();
    assert_eq!(edits.len(), 1);
    assert!(matches!(
        &edits[0],
        CanvasEdit::MoveVertex {
            part_id: 7,
            contour_index: 0,
            segment_index: 1,
            is_arc_mid: true,
            ..
        }
    ));

    // 3. Hover vertex (100, 0) and press Delete -> DeleteVertex.
    let v1 = drv.world_to_px([100.0, 0.0]);
    drv.step(vec![Event::PointerMoved(v1)]);
    drv.press_key(Key::Delete, Modifiers::NONE);
    assert_eq!(
        drv.state.take_pending_edits(),
        vec![CanvasEdit::DeleteVertex {
            part_id: 7,
            contour_index: 0,
            segment_index: 1,
        }]
    );

    // 4. Double-click line segment near (50, 1) -> InsertVertex projected to (50, 0).
    let seg_mid = drv.world_to_px([50.0, 1.0]);
    drv.click(seg_mid, Modifiers::NONE);
    drv.click(seg_mid, Modifiers::NONE);
    let edits = drv.state.take_pending_edits();
    assert_eq!(edits.len(), 1);
    match &edits[0] {
        CanvasEdit::InsertVertex {
            part_id,
            contour_index,
            segment_index,
            pos_mm,
        } => {
            assert_eq!((*part_id, *contour_index, *segment_index), (7, 0, 0));
            assert!((pos_mm[0] - 50.0).abs() < 1e-3 && pos_mm[1].abs() < 1e-3);
        }
        other => panic!("expected InsertVertex, got {other:?}"),
    }
}

#[test]
fn right_click_context_menu_records_world_pos_and_dispatches_commands() {
    let mut drv = Driver::new(base_state(vec![rect_part(
        1, "CtxPart", 0.0, 0.0, 80.0, 60.0, true,
    )]));
    drv.step(vec![]);

    let wp = [40.0, 30.0];
    let px = drv.world_to_px(wp);
    drv.right_click(px);
    let got = drv
        .state
        .last_context_world_mm
        .expect("context world pos captured");
    assert!((got[0] - 40.0).abs() < 1e-3 && (got[1] - 30.0).abs() < 1e-3);

    // Context menu must render all 13 commands when no tool is active.
    let (_, _, shapes) = drv.step_full(vec![]);
    let texts: Vec<String> = shapes
        .iter()
        .filter_map(|cs| match &cs.shape {
            Shape::Text(t) => Some(t.galley.text().to_string()),
            _ => None,
        })
        .collect();
    for expected in [
        "Cut",
        "Copy",
        "Paste",
        "Duplicate",
        "Delete",
        "Group",
        "Ungroup",
        "Select Same Layer",
        "Auto Leads",
        "Reverse Direction",
        "Zoom to Selection",
        "Fit Drawing",
        "Fit Table",
    ] {
        assert!(
            texts.iter().any(|t| t == expected),
            "Missing context menu item '{expected}'; visible texts: {texts:?}"
        );
    }

    // HUD displays Zoom %, Snap, and Grid indicators.
    assert!(
        texts.iter().any(|t| t == "200%"),
        "HUD must display current zoom percentage '200%'; visible: {texts:?}"
    );
    assert!(texts.iter().any(|t| t == "Snap"));
    assert!(texts.iter().any(|t| t == "Grid"));
}

#[test]
fn cursor_icons_reflect_pan_tool_and_selected_part_hover() {
    let mut drv = Driver::new(base_state(vec![rect_part(
        1, "Sel", 0.0, 0.0, 80.0, 60.0, true,
    )]));
    drv.step(vec![]);
    let inside_part = drv.world_to_px([40.0, 30.0]);
    let (_, icon_move, _) = drv.step_full(vec![Event::PointerMoved(inside_part)]);
    assert_eq!(icon_move, CursorIcon::Move);

    drv.state.mode = CanvasMode::Pan;
    let (_, icon_grab, _) = drv.step_full(vec![Event::PointerMoved(inside_part)]);
    assert_eq!(icon_grab, CursorIcon::Grab);

    drv.state.mode = CanvasMode::Select;
    drv.state
        .tools
        .install(CanvasTool::craft_pick(CraftPickKind::Bridge));
    let (_, icon_cross, _) = drv.step_full(vec![Event::PointerMoved(inside_part)]);
    assert_eq!(icon_cross, CursorIcon::Crosshair);
}
