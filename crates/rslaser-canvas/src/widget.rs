//! Hybrid `egui` 2D CAD/CAM viewport widget (`CadCanvasWidget`).
//!
//! Combines:
//! - Auto-selected rendering backend (`WgpuInstanced` -> `TinySkiaCached` -> `Immediate`)
//! - Adaptive metric (`1-2-5 × 10^e mm`) & fractional/decimal imperial rulers
//! - `CanvasHud` with auto-folding `CanvasLegend` (`LEGEND_AUTO_H = 700`, `AREA_SHARE = 0.12`)
//! - `SelectionBand`: left-to-right solid blue **Window** (`contains`) vs
//!   right-to-left dashed green **Crossing** (`intersects`)
//! - Accessible keyboard part cycling (`PgDn` / `PgUp` / `Home` / `End`) and summary string
//! - Hover tooltip showing part name and layer number (never color alone!)

use crate::backends::immediate::{ImmediatePainterBackend, push_snap_marker};
use crate::backends::tinyskia_cached::TinySkiaCachedBackend;
use crate::backends::wgpu_instanced::{
    SegmentInstance, WgpuCanvasCallback, build_live_instances, build_static_instances,
};
use crate::backends::{BackendKind, CanvasBackend};
use crate::camera::{Camera2D, FitMode, LengthUnit, compute_ruler_ticks};
use crate::colors::{
    ResolvedTheme, Rgba, SELECTION_CROSSING_COLOR, SELECTION_WINDOW_COLOR, ThemeMode,
};
use crate::scene::{
    CanvasPart, CanvasScene, CanvasSegment, LinePattern, PIERCE_RING_RADIUS_PX,
    PIERCE_RING_WIDTH_PX, ToolpathRole,
};
use crate::spatial::{DEFAULT_PICK_TOL_PX, DEFAULT_SNAP_TOL_PX, SnapHit, SnapKind, SpatialIndex};
use crate::tools::{
    CanvasTool, CanvasToolDriver, Measurement, ToolButton, ToolKey, ToolMods, ToolOutput,
};
use egui::{
    Align2, Color32, CornerRadius, CursorIcon, FontId, Key, Painter, PointerButton, Pos2, Rect,
    Response, Sense, Shape, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, Vec2, pos2,
    vec2,
};
use std::f32::consts::FRAC_PI_2;
use std::f64::consts::PI;
use std::sync::Arc;

pub const RULER_MIN_PX: f32 = 18.0;
pub const HUD_LEGEND_AUTO_H: f32 = 700.0;
pub const HUD_AREA_SHARE: f32 = 0.12;
pub const TOOL_DRAG_THRESHOLD_PX: f32 = 4.0;
pub const HANDLE_SIZE_PX: f32 = 6.0;
pub const HANDLE_OFFSET_PX: f32 = 9.0;
pub const HANDLE_HIT_PX: f32 = 5.5;
pub const ROTATE_STEM_PX: f32 = 22.0;
pub const NODE_HANDLE_SIZE_PX: f32 = 6.0;
pub const NODE_HIT_PX: f32 = 7.0;

/// Direct geometry mutation emitted by interactive canvas gestures (drag-move, resize,
/// rotate, arrow-key nudge, and node editing). Consumed by the host document/undo stack.
#[derive(Debug, Clone, PartialEq)]
pub enum CanvasEdit {
    Translate {
        part_ids: Vec<u64>,
        dx_mm: f64,
        dy_mm: f64,
        coalesced_key: Option<&'static str>,
    },
    Scale {
        part_ids: Vec<u64>,
        anchor_mm: [f64; 2],
        sx: f64,
        sy: f64,
    },
    Rotate {
        part_ids: Vec<u64>,
        center_mm: [f64; 2],
        angle_rad: f64,
    },
    MoveVertex {
        part_id: u64,
        contour_index: usize,
        segment_index: usize,
        is_arc_mid: bool,
        new_pos_mm: [f64; 2],
    },
    DeleteVertex {
        part_id: u64,
        contour_index: usize,
        segment_index: usize,
    },
    InsertVertex {
        part_id: u64,
        contour_index: usize,
        segment_index: usize,
        pos_mm: [f64; 2],
    },
}

/// The 8 bounding-box resize handles plus the top rotation stem handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransformHandle {
    NW,
    N,
    NE,
    E,
    SE,
    S,
    SW,
    W,
    Rotate,
}

impl TransformHandle {
    pub const ALL: [TransformHandle; 9] = [
        Self::NW,
        Self::N,
        Self::NE,
        Self::E,
        Self::SE,
        Self::S,
        Self::SW,
        Self::W,
        Self::Rotate,
    ];

    pub fn cursor_icon(self) -> CursorIcon {
        match self {
            Self::NW | Self::SE => CursorIcon::ResizeNwSe,
            Self::NE | Self::SW => CursorIcon::ResizeNeSw,
            Self::N | Self::S => CursorIcon::ResizeVertical,
            Self::E | Self::W => CursorIcon::ResizeHorizontal,
            Self::Rotate => CursorIcon::Grab,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NodeHandleKey {
    part_id: u64,
    contour_index: usize,
    segment_index: usize,
    is_arc_mid: bool,
}

#[derive(Debug, Clone)]
enum ActiveDrag {
    MoveCandidate {
        origin_px: Pos2,
        origin_world: [f64; 2],
        part_ids: Vec<u64>,
        hit_part_index: usize,
        hit_contour_index: Option<usize>,
        was_selected: bool,
        add_mod: bool,
        current_world: [f64; 2],
        dx_mm: f64,
        dy_mm: f64,
        current_px: Pos2,
        dragging: bool,
    },
    Resize {
        handle: TransformHandle,
        orig_bbox: [f64; 4],
        part_ids: Vec<u64>,
        anchor_mm: [f64; 2],
        sx: f64,
        sy: f64,
        current_px: Pos2,
    },
    Rotate {
        center_mm: [f64; 2],
        start_angle_rad: f64,
        angle_rad: f64,
        part_ids: Vec<u64>,
        current_px: Pos2,
    },
    NodeVertex {
        key: NodeHandleKey,
        orig_pos_mm: [f64; 2],
        current_pos_mm: [f64; 2],
        origin_px: Pos2,
        dragging: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TinySkiaTexKey {
    view: [u64; 7],
    pm_size: [u32; 2],
    static_gen: u64,
    live_gen: u64,
    theme_mode: ThemeMode,
    colorblind: bool,
    opts_bits: u16,
    unit: LengthUnit,
    table_bits: [u64; 2],
}

impl TinySkiaTexKey {
    fn from(state: &CadCanvasState, pm_size: [u32; 2]) -> Self {
        let opts = &state.scene.options;
        let opts_bits = u16::from(opts.show_grid)
            | (u16::from(opts.show_leads) << 1)
            | (u16::from(opts.show_kerf) << 2)
            | (u16::from(opts.show_microjoints) << 3)
            | (u16::from(opts.show_pierce_points) << 4)
            | (u16::from(opts.show_move_path) << 5)
            | (u16::from(opts.show_toolpath) << 6)
            | (u16::from(opts.show_index) << 7)
            | (u16::from(opts.show_start) << 8)
            | (u16::from(opts.show_direction) << 9)
            | (u16::from(opts.show_bbox) << 10)
            | (u16::from(opts.unclosed_red) << 11);
        Self {
            view: state.camera.view_cache_key(),
            pm_size,
            static_gen: state.scene.static_gen,
            live_gen: state.scene.live_gen,
            theme_mode: state.theme.mode,
            colorblind: state.theme.colorblind_palette,
            opts_bits,
            unit: opts.length_unit,
            table_bits: [
                opts.table_size_mm[0].to_bits(),
                opts.table_size_mm[1].to_bits(),
            ],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CanvasMode {
    Select,
    Pan,
    Node,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanState {
    Idle,
    Planning,
    Ready,
    Failed,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SelectionBandState {
    pub origin_px: Pos2,
    pub current_px: Pos2,
    pub crossing: bool,
}

impl SelectionBandState {
    pub fn rect(&self) -> Rect {
        Rect::from_two_pos(self.origin_px, self.current_px)
    }
}

/// Persistent widget state for `CadCanvasWidget`.
pub struct CadCanvasState {
    pub camera: Camera2D,
    pub scene: CanvasScene,
    pub theme: ResolvedTheme,
    pub spatial: SpatialIndex,
    pub tools: CanvasToolDriver,
    pub mode: CanvasMode,
    pub plan_state: PlanState,
    pub preferred_backend: BackendKind,
    pub hud_collapsed: bool,
    pub legend_choice: Option<bool>,
    pub selection_band: Option<SelectionBandState>,
    pub selection_changed: bool,
    pub last_tool_output: Option<ToolOutput>,
    pub active_snap: Option<SnapHit>,
    pub hovered_contour: Option<(u64, usize)>,
    pub picked_contour: Option<(u64, usize, [f64; 2])>,
    pub active_measurement: Option<Measurement>,
    pub show_shortcut_help: bool,
    pub modal_open: bool,
    pub grid_snap: bool,
    pub nudge_step_mm: f64,
    pub pointer_in_canvas: bool,
    pub hover_world_mm: Option<[f64; 2]>,
    pub pending_edits: Vec<CanvasEdit>,
    pub pending_context_commands: Vec<String>,
    pub last_context_world_mm: Option<[f64; 2]>,
    pub last_a11y_announcement: String,
    pub immediate: ImmediatePainterBackend,
    pub tinyskia: TinySkiaCachedBackend,
    tinyskia_tex: Option<TextureHandle>,
    tinyskia_tex_gen: u64,
    tinyskia_tex_key: Option<TinySkiaTexKey>,
    tool_drag_origin_px: Option<Pos2>,
    active_drag: Option<ActiveDrag>,
    hovered_handle: Option<TransformHandle>,
    hovered_node: Option<NodeHandleKey>,
    drag_snap_marker: Option<SnapHit>,
    wgpu_static_cache: Option<(u64, Arc<Vec<SegmentInstance>>, [f64; 2])>,
    pub last_active_backend: BackendKind,
}

impl CadCanvasState {
    pub fn new(theme_mode: ThemeMode) -> Self {
        let theme = ResolvedTheme::new(theme_mode, false);
        let scene = CanvasScene::new(&theme.palette);
        Self {
            camera: Camera2D::default(),
            scene,
            theme,
            spatial: SpatialIndex::new(),
            tools: CanvasToolDriver::new(),
            mode: CanvasMode::Select,
            plan_state: PlanState::Idle,
            preferred_backend: BackendKind::Auto,
            hud_collapsed: false,
            legend_choice: None,
            selection_band: None,
            selection_changed: false,
            last_tool_output: None,
            active_snap: None,
            hovered_contour: None,
            picked_contour: None,
            active_measurement: None,
            show_shortcut_help: false,
            modal_open: false,
            grid_snap: false,
            nudge_step_mm: 1.0,
            pointer_in_canvas: false,
            hover_world_mm: None,
            pending_edits: Vec::new(),
            pending_context_commands: Vec::new(),
            last_context_world_mm: None,
            last_a11y_announcement: String::new(),
            immediate: ImmediatePainterBackend::new(),
            tinyskia: TinySkiaCachedBackend::new(),
            tinyskia_tex: None,
            tinyskia_tex_gen: 0,
            tinyskia_tex_key: None,
            tool_drag_origin_px: None,
            active_drag: None,
            hovered_handle: None,
            hovered_node: None,
            drag_snap_marker: None,
            wgpu_static_cache: None,
            last_active_backend: BackendKind::TinySkiaCached,
        }
    }

    pub fn take_tool_output(&mut self) -> Option<ToolOutput> {
        self.last_tool_output.take()
    }

    pub fn take_pending_edits(&mut self) -> Vec<CanvasEdit> {
        std::mem::take(&mut self.pending_edits)
    }

    pub fn take_pending_context_commands(&mut self) -> Vec<String> {
        std::mem::take(&mut self.pending_context_commands)
    }

    pub fn selected_part_ids(&self) -> Vec<u64> {
        self.scene
            .parts
            .iter()
            .filter_map(|p| p.selected.then_some(p.id))
            .collect()
    }

    pub fn set_theme(&mut self, mode: ThemeMode, colorblind_palette: bool) {
        self.theme = ResolvedTheme::new(mode, colorblind_palette);
        self.scene.live.apply_palette(&self.theme.palette);
        self.scene.mark_static_dirty();
        self.tinyskia.invalidate_static();
        self.tinyskia_tex_key = None;
        self.wgpu_static_cache = None;
    }

    pub fn set_scene(&mut self, scene: CanvasScene) {
        self.scene = scene;
        self.spatial.ensure_built(&self.scene);
        self.fit_drawing(28.0);
        self.wgpu_static_cache = None;
        self.tinyskia.invalidate_static();
        self.tinyskia_tex_key = None;
    }

    /// Incrementally replace parts while preserving selection (by `id`), attached rasters,
    /// view options, toolpath overlay, live overlays, and camera zoom/pan.
    pub fn sync_parts_preserving_view(&mut self, parts: Vec<CanvasPart>) {
        self.scene.sync_parts_preserving_view(parts);
        self.spatial.ensure_built(&self.scene);
        self.wgpu_static_cache = None;
        self.tinyskia_tex_key = None;
    }

    pub fn fit_drawing(&mut self, top_inset_px: f64) {
        self.camera.table_size_mm = self.scene.options.table_size_mm;
        self.camera
            .fit_drawing(self.scene.drawing_bbox(), top_inset_px);
    }

    pub fn fit_table(&mut self, top_inset_px: f64) {
        self.camera.table_size_mm = self.scene.options.table_size_mm;
        self.camera.fit_table(top_inset_px);
    }

    pub fn selected_indices(&self) -> Vec<usize> {
        self.scene
            .parts
            .iter()
            .enumerate()
            .filter_map(|(i, p)| p.selected.then_some(i))
            .collect()
    }

    pub fn select_parts(&mut self, indices: &[usize], add: bool) {
        for (i, part) in self.scene.parts.iter_mut().enumerate() {
            part.selected = (part.selected && add) || indices.contains(&i);
        }
        self.scene.mark_static_dirty();
        self.selection_changed = true;
    }

    /// Accessible summary description matching `canvas_a11y.py::summary`.
    pub fn a11y_summary(&self) -> String {
        let n = self.scene.parts.len();
        if n == 0 {
            return "Empty drawing canvas".to_string();
        }
        let sel = self.selected_indices();
        let base = format!("{n} parts, {} selected.", sel.len());
        if sel.len() == 1 {
            format!("{base} Selected: {}", self.part_a11y_text(sel[0]))
        } else {
            base
        }
    }

    pub fn part_a11y_text(&self, i: usize) -> String {
        let n = self.scene.parts.len();
        let p = &self.scene.parts[i];
        let name = if p.name.trim().is_empty() {
            format!("Part {}", i + 1)
        } else {
            p.name.clone()
        };
        let w = (p.bbox[2] - p.bbox[0]).abs();
        let h = (p.bbox[3] - p.bbox[1]).abs();
        format!("Part {} of {}: {}, {:.1} × {:.1} mm", i + 1, n, name, w, h)
    }

    /// Cycle selected part via `PgDn` (`+1`), `PgUp` (`-1`), `Home` (`first`), or `End` (`last`).
    pub fn cycle_part(&mut self, step: PartCycleStep) -> Option<usize> {
        let n = self.scene.parts.len();
        if n == 0 || self.tools.active.is_some() {
            return None;
        }
        let sel = self.selected_indices();
        let idx = match step {
            PartCycleStep::First => 0,
            PartCycleStep::Last => n - 1,
            PartCycleStep::Delta(d) => {
                if sel.is_empty() {
                    if d > 0 { 0 } else { n - 1 }
                } else {
                    let cur = if d > 0 { *sel.last().unwrap() } else { sel[0] };
                    (cur as isize + d).rem_euclid(n as isize) as usize
                }
            }
        };
        self.select_parts(&[idx], false);
        let bb = self.scene.parts[idx].bbox;
        let vis = self.camera.visible_world_rect();
        if !crate::scene::bbox_intersects(vis, bb) {
            self.camera
                .center_on([0.5 * (bb[0] + bb[2]), 0.5 * (bb[1] + bb[3])]);
        }
        self.last_a11y_announcement = self.part_a11y_text(idx);
        Some(idx)
    }

    pub fn legend_wanted(&self, view_h: f32) -> bool {
        if let Some(choice) = self.legend_choice {
            return choice;
        }
        view_h >= HUD_LEGEND_AUTO_H
    }

    /// Render the widget into `ui` filling `desired_size` (or remaining space).
    pub fn show(&mut self, ui: &mut Ui, desired_size: Option<Vec2>) -> Response {
        let size = desired_size.unwrap_or_else(|| ui.available_size());
        let size = vec2(size.x.max(64.0), size.y.max(64.0));
        let (rect, response) = ui.allocate_exact_size(size, Sense::click_and_drag());

        let dpr = ui.ctx().pixels_per_point() as f64;
        let new_vp = [rect.width() as f64, rect.height() as f64];
        let resized = (self.camera.viewport_logical[0] - new_vp[0]).abs() > 0.5
            || (self.camera.viewport_logical[1] - new_vp[1]).abs() > 0.5;
        self.camera.viewport_logical = new_vp;
        self.camera.viewport_offset_logical = [rect.min.x as f64, rect.min.y as f64];
        self.camera.dpr = dpr;
        if resized {
            if let Some(mode) = self.camera.fit_mode {
                let top = if self.scene.options.show_rulers {
                    28.0
                } else {
                    8.0
                };
                match mode {
                    FitMode::Drawing => self.fit_drawing(top),
                    FitMode::Table => self.fit_table(top),
                }
            }
        }

        self.spatial.ensure_built(&self.scene);
        self.spatial
            .set_grid_snap(self.scene.options.show_grid || self.grid_snap, None);
        let tool_was_active = self.tools.active.is_some();
        let pan_drag = response.dragged_by(PointerButton::Middle)
            || (self.mode == CanvasMode::Pan && response.dragged_by(PointerButton::Primary));

        // Track exact canvas-relative hover coordinates; strictly None when pointer leaves `rect`.
        let hover_in_rect = response
            .hover_pos()
            .or_else(|| ui.input(|i| i.pointer.hover_pos()))
            .or_else(|| {
                if self.active_drag.is_some() || pan_drag {
                    ui.input(|i| i.pointer.interact_pos())
                } else {
                    None
                }
            })
            .filter(|p| rect.contains(*p));
        if let Some(hp) = hover_in_rect {
            let local = [(hp.x - rect.min.x) as f64, (hp.y - rect.min.y) as f64];
            self.pointer_in_canvas = true;
            self.hover_world_mm = Some(self.camera.screen_to_world(local));
        } else {
            self.pointer_in_canvas = false;
            self.hover_world_mm = None;
        }

        self.handle_input(ui, rect, &response);
        self.update_cursor_icon(ui.ctx(), &response, pan_drag);

        // Select backend automatically in Hybrid mode.
        let use_wgpu = matches!(self.preferred_backend, BackendKind::WgpuInstanced)
            || (matches!(self.preferred_backend, BackendKind::Auto)
                && ui.ctx().data(|d| {
                    d.get_temp::<bool>(egui::Id::unique("rslaser_wgpu_active"))
                        .unwrap_or(false)
                })
                && self.scene.contour_count() > 300);

        let painter = ui.painter_at(rect);
        if use_wgpu {
            self.paint_wgpu_callback(&painter, rect);
            self.last_active_backend = BackendKind::WgpuInstanced;
        } else if matches!(self.preferred_backend, BackendKind::Immediate) {
            self.immediate.paint_with_snap_option(
                ui.ctx(),
                &painter,
                rect,
                &self.camera,
                &self.scene,
                &self.theme,
                false,
            );
            self.last_active_backend = BackendKind::Immediate;
        } else {
            self.paint_tinyskia_cached(ui.ctx(), &painter, rect);
            self.last_active_backend = BackendKind::TinySkiaCached;
        }

        // Screen-space overlays drawn crisp in egui on top of every backend.
        if self
            .tools
            .active
            .as_ref()
            .is_some_and(|t| t.wants_hover_pick())
        {
            self.draw_hovered_contour(&painter, rect);
        }
        self.draw_manual_sort_badges(&painter, rect);
        if self.tools.active.is_none() && self.mode == CanvasMode::Select {
            if self.active_drag.is_some() {
                self.draw_active_drag_preview(&painter, rect);
            } else {
                self.draw_transform_handles(&painter, rect);
            }
        } else if self.tools.active.is_none() && self.mode == CanvasMode::Node {
            if self.active_drag.is_some() {
                self.draw_active_drag_preview(&painter, rect);
            }
            self.draw_node_handles(&painter, rect);
        }
        self.draw_measurement_overlay(&painter, rect);
        if self.scene.options.show_rulers {
            draw_rulers(&painter, rect, &self.camera, &self.scene, &self.theme);
        }
        if let Some(band) = &self.selection_band {
            draw_selection_band(&painter, band);
        }
        self.show_hud(ui, rect);
        if self.show_shortcut_help {
            self.show_shortcut_overlay(ui, rect);
        }
        self.draw_snap_markers_overlay(ui.ctx(), rect);

        // Accessible summary & hover tooltip (part name + layer number).
        let summary = self.a11y_summary();
        response
            .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Canvas, true, summary.clone()));
        if self.tools.active.is_none()
            && self.selection_band.is_none()
            && self.active_drag.is_none()
            && self.hovered_handle.is_none()
        {
            if let Some(hover_pos) = response.hover_pos().filter(|p| rect.contains(*p)) {
                let local = [
                    (hover_pos.x - rect.min.x) as f64,
                    (hover_pos.y - rect.min.y) as f64,
                ];
                let w = self.camera.screen_to_world(local);
                if let Some(hit) = self.spatial.pick(
                    &self.scene.parts,
                    w,
                    self.camera.mm_per_px(),
                    DEFAULT_PICK_TOL_PX,
                ) {
                    let part = &self.scene.parts[hit.part_index];
                    let tip = if part.name.is_empty() {
                        format!("Layer {}", part.layer)
                    } else {
                        format!("{} (Layer {})", part.name, part.layer)
                    };
                    egui::Tooltip::always_open(
                        ui.ctx().clone(),
                        ui.layer_id(),
                        egui::Id::unique("rslaser_canvas_hover"),
                        egui::PopupAnchor::Pointer,
                    )
                    .show(|ui| {
                        ui.label(tip);
                    });
                }
            }
        }

        // Right-click context menu hook when no interactive CAD tool was active.
        if !tool_was_active && self.tools.active.is_none() {
            let has_selection = self.scene.parts.iter().any(|p| p.selected);
            response.context_menu(|ui| {
                let items: [(&str, &str, bool); 13] = [
                    ("Cut", "edit.cut", has_selection),
                    ("Copy", "edit.copy", has_selection),
                    ("Paste", "edit.paste", true),
                    ("Duplicate", "edit.duplicate", has_selection),
                    ("Delete", "edit.delete", has_selection),
                    ("Group", "tool.group", has_selection),
                    ("Ungroup", "tool.group_explode", has_selection),
                    ("Select Same Layer", "select.similar", has_selection),
                    ("Auto Leads", "craft.lead", has_selection),
                    ("Reverse Direction", "craft.reverse", has_selection),
                    ("Zoom to Selection", "view.zoom_selection", has_selection),
                    ("Fit Drawing", "view.zoom_fit", true),
                    ("Fit Table", "view.fit_table", true),
                ];
                for (idx, (label, cmd_id, enabled)) in items.into_iter().enumerate() {
                    if idx == 5 || idx == 8 || idx == 10 {
                        ui.separator();
                    }
                    if ui.add_enabled(enabled, egui::Button::new(label)).clicked() {
                        self.pending_context_commands.push(cmd_id.to_string());
                        ui.close();
                    }
                }
            });
        }

        response
    }

    fn paint_tinyskia_cached(&mut self, ctx: &egui::Context, painter: &Painter, rect: Rect) {
        let (_origin, pm_size) = self.camera.cache_device_rect();
        let tex_key = TinySkiaTexKey::from(self, pm_size);
        if self.tinyskia_tex.is_some()
            && self.tinyskia_tex_key.as_ref() == Some(&tex_key)
            && self.tinyskia_tex_gen == self.scene.live_gen
            && self.tinyskia.has_static_cache()
        {
            self.tinyskia.record_cache_hit();
            if let Some(tex) = &self.tinyskia_tex {
                painter.image(
                    tex.id(),
                    rect,
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
            return;
        }
        let prev_static = self.tinyskia.stats().static_rebuilds;
        let prev_under = self.tinyskia.stats().under_rebuilds;
        if self
            .tinyskia
            .render_cached_widget(&self.camera, &self.scene, &self.theme, false)
            .is_ok()
        {
            let cur_stats = self.tinyskia.stats();
            let changed = self.tinyskia_tex.is_none()
                || self.tinyskia_tex_gen != self.scene.live_gen
                || self.tinyskia_tex_key.as_ref() != Some(&tex_key)
                || cur_stats.static_rebuilds != prev_static
                || cur_stats.under_rebuilds != prev_under;
            if changed {
                if let Some(img) = self.tinyskia.last_color_image() {
                    if let Some(tex) = &mut self.tinyskia_tex {
                        tex.set(img, TextureOptions::NEAREST);
                    } else {
                        self.tinyskia_tex = Some(ctx.load_texture(
                            "rslaser_tinyskia_fb",
                            img,
                            TextureOptions::NEAREST,
                        ));
                    }
                    self.tinyskia_tex_gen = self.scene.live_gen;
                    self.tinyskia_tex_key = Some(tex_key);
                }
            }
            if let Some(tex) = &self.tinyskia_tex {
                painter.image(
                    tex.id(),
                    rect,
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
        }
    }

    fn paint_wgpu_callback(&mut self, painter: &Painter, rect: Rect) {
        let origin = self
            .scene
            .drawing_bbox()
            .map(|bb| [0.5 * (bb[0] + bb[2]), 0.5 * (bb[1] + bb[3])])
            .unwrap_or([0.0, 0.0]);
        let opts = &self.scene.options;
        let opts_bits = u64::from(opts.show_grid)
            | (u64::from(opts.show_leads) << 1)
            | (u64::from(opts.show_kerf) << 2)
            | (u64::from(opts.show_microjoints) << 3)
            | (u64::from(opts.show_pierce_points) << 4)
            | (u64::from(opts.show_move_path) << 5)
            | (u64::from(opts.show_toolpath) << 6)
            | (u64::from(opts.show_index) << 7)
            | (u64::from(opts.show_start) << 8)
            | (u64::from(opts.show_direction) << 9)
            | (u64::from(opts.show_bbox) << 10)
            | (u64::from(opts.unclosed_red) << 11);
        let key = self.scene.static_gen
            ^ (self.theme.mode as u64).rotate_left(16)
            ^ u64::from(self.theme.colorblind_palette).rotate_left(24)
            ^ opts_bits.rotate_left(32);
        let static_instances = if self
            .wgpu_static_cache
            .as_ref()
            .is_some_and(|(k, _, _)| *k == key)
        {
            None
        } else {
            let built = Arc::new(build_static_instances(
                &self.scene,
                &self.theme,
                origin,
                Some(&self.camera),
            ));
            self.wgpu_static_cache = Some((key, built.clone(), origin));
            Some(built)
        };
        let live_instances = if self.scene.live.has_any() {
            build_live_instances(&self.scene, &self.theme, origin, &self.camera)
        } else {
            Vec::new()
        };
        let bg = self.theme.palette.background.to_color32();
        painter.rect_filled(rect, 0.0, bg);
        let cb = WgpuCanvasCallback {
            upload_key: key,
            static_instances,
            live_instances,
            cam_offset_mm: [
                (self.camera.center_mm[0] - origin[0]) as f32,
                (self.camera.center_mm[1] - origin[1]) as f32,
            ],
            viewport_px: [
                rect.width() * self.camera.dpr as f32,
                rect.height() * self.camera.dpr as f32,
            ],
            scale_dev: (self.camera.scale * self.camera.dpr) as f32,
            dpr: self.camera.dpr as f32,
            lod_enabled: self.scene.is_lod_active(),
        };
        painter.add(egui_wgpu::Callback::new_paint_callback(rect, cb));
    }

    fn handle_input(&mut self, ui: &Ui, rect: Rect, response: &Response) {
        self.selection_changed = false;
        let input = ui.input(|i| i.clone());
        let mods = ToolMods {
            shift: input.modifiers.shift,
            ctrl: input.modifiers.ctrl || input.modifiers.command,
            alt: input.modifiers.alt,
        };
        let add = mods.ctrl || mods.shift;

        // Keyboard tool modifiers & single-key canvas view toggles when canvas is focused
        // or no text field holds keyboard focus and no modal dialog is open.
        let modal_blocks = self.modal_open
            || ui.ctx().data(|d| {
                d.get_temp::<bool>(egui::Id::unique("rslaser_modal_blocks_shortcuts"))
                    .unwrap_or(false)
            });
        let want_nav =
            !modal_blocks && (response.has_focus() || !ui.ctx().egui_wants_keyboard_input());
        let no_chord = !mods.ctrl && !mods.alt;
        if want_nav {
            let key_actions = collect_key_actions(&input, no_chord);
            for tk in key_actions {
                let mut consumed = false;
                if self.tools.active.is_some() {
                    let (used, out) = self.tools.handle_key(tk.clone());
                    consumed = used;
                    if let Some(o) = out {
                        self.record_tool_output(o);
                    }
                    if self.tools.active.is_none() {
                        self.tool_drag_origin_px = None;
                        self.active_snap = None;
                        self.hovered_contour = None;
                    }
                    if used {
                        self.tools.sync_preview(&mut self.scene.live);
                        self.scene.mark_live_dirty();
                    }
                }
                if !consumed && no_chord {
                    match tk {
                        ToolKey::Char(ch) => match ch.to_ascii_lowercase() {
                            'v' => {
                                self.scene.options.show_move_path =
                                    !self.scene.options.show_move_path;
                                self.scene.mark_static_dirty();
                            }
                            'n' => {
                                self.scene.options.show_index = !self.scene.options.show_index;
                                self.scene.mark_static_dirty();
                            }
                            'l' => {
                                self.scene.options.show_leads = !self.scene.options.show_leads;
                                self.scene.mark_static_dirty();
                            }
                            'k' => {
                                self.scene.options.show_kerf = !self.scene.options.show_kerf;
                                self.scene.mark_static_dirty();
                            }
                            'j' => {
                                self.scene.options.show_microjoints =
                                    !self.scene.options.show_microjoints;
                                self.scene.mark_static_dirty();
                            }
                            's' => {
                                self.scene.options.show_start = !self.scene.options.show_start;
                                self.scene.mark_static_dirty();
                            }
                            'p' => {
                                self.scene.options.show_pierce_points =
                                    !self.scene.options.show_pierce_points;
                                self.scene.mark_static_dirty();
                            }
                            'h' => {
                                let top = if self.scene.options.show_rulers {
                                    28.0
                                } else {
                                    8.0
                                };
                                self.fit_drawing(top);
                            }
                            '?' => {
                                self.show_shortcut_help = !self.show_shortcut_help;
                            }
                            _ => {}
                        },
                        ToolKey::Escape => {
                            if self.active_drag.is_some() {
                                self.active_drag = None;
                                self.drag_snap_marker = None;
                            } else if self.show_shortcut_help {
                                self.show_shortcut_help = false;
                            } else if self.active_measurement.is_some() {
                                self.active_measurement = None;
                            }
                        }
                        _ => {}
                    }
                }
            }
            if self.tools.active.is_none() {
                if input.key_pressed(Key::PageDown) {
                    self.cycle_part(PartCycleStep::Delta(1));
                } else if input.key_pressed(Key::PageUp) {
                    self.cycle_part(PartCycleStep::Delta(-1));
                } else if input.key_pressed(Key::Home) {
                    self.cycle_part(PartCycleStep::First);
                } else if input.key_pressed(Key::End) {
                    self.cycle_part(PartCycleStep::Last);
                }
            }
        }

        // Arrow-key nudging (Select mode) and vertex deletion (Node mode) when no text input holds focus
        // and no modal dialog is open.
        let allow_canvas_kbd = !modal_blocks
            && !ui.ctx().text_edit_focused()
            && (response.has_focus()
                || response.hovered()
                || !ui.ctx().egui_wants_keyboard_input());
        if allow_canvas_kbd && self.tools.active.is_none() {
            if self.mode == CanvasMode::Select {
                let mult = if mods.shift {
                    10.0
                } else if mods.alt || mods.ctrl {
                    0.1
                } else {
                    1.0
                };
                let step = self.nudge_step_mm.max(1e-6) * mult;
                let mut dx = 0.0_f64;
                let mut dy = 0.0_f64;
                if input.key_pressed(Key::ArrowLeft) {
                    dx -= step;
                }
                if input.key_pressed(Key::ArrowRight) {
                    dx += step;
                }
                if input.key_pressed(Key::ArrowUp) {
                    dy += step;
                }
                if input.key_pressed(Key::ArrowDown) {
                    dy -= step;
                }
                if dx != 0.0 || dy != 0.0 {
                    let part_ids = self.selected_part_ids();
                    if !part_ids.is_empty() {
                        self.pending_edits.push(CanvasEdit::Translate {
                            part_ids,
                            dx_mm: dx,
                            dy_mm: dy,
                            coalesced_key: Some("nudge"),
                        });
                    }
                }
            } else if self.mode == CanvasMode::Node
                && (input.key_pressed(Key::Delete) || input.key_pressed(Key::Backspace))
            {
                if let Some(node) = self.hovered_node {
                    if !node.is_arc_mid {
                        self.pending_edits.push(CanvasEdit::DeleteVertex {
                            part_id: node.part_id,
                            contour_index: node.contour_index,
                            segment_index: node.segment_index,
                        });
                        self.hovered_node = None;
                    }
                }
            }
        }

        // Cursor-anchored wheel zoom.
        let scroll_y: f32 = input
            .raw
            .events
            .iter()
            .filter_map(|ev| match ev {
                egui::Event::MouseWheel { delta, .. } => Some(delta.y),
                _ => None,
            })
            .sum();
        if response.hovered() && scroll_y != 0.0 {
            let sp = response.hover_pos().unwrap_or_else(|| rect.center());
            let local = [(sp.x - rect.min.x) as f64, (sp.y - rect.min.y) as f64];
            self.camera.wheel_zoom(local, scroll_y);
        }

        // Middle-button pan (or left drag in Pan mode).
        let pan_drag = response.dragged_by(PointerButton::Middle)
            || (self.mode == CanvasMode::Pan && response.dragged_by(PointerButton::Primary));
        if pan_drag {
            let d = response.drag_delta();
            self.camera.pan_screen_delta([d.x as f64, d.y as f64]);
            return;
        }

        // Active CAD interaction tool routing (supports BOTH click-click AND press-drag-release).
        if self.tools.active.is_some() {
            self.active_drag = None;
            self.hovered_handle = None;
            self.hovered_node = None;
            self.drag_snap_marker = None;
            let move_pos = response.hover_pos().or_else(|| {
                if self.tool_drag_origin_px.is_some() || response.is_pointer_button_down_on() {
                    input
                        .pointer
                        .interact_pos()
                        .or_else(|| input.pointer.latest_pos())
                } else {
                    None
                }
            });
            if let Some(pos) = move_pos {
                let local = [(pos.x - rect.min.x) as f64, (pos.y - rect.min.y) as f64];
                let w = self.camera.screen_to_world(local);
                let prev_snap = self.tools.last_snap_hit;
                let prev_preview = self.scene.live.tool_preview_polylines.clone();
                let prev_hover = self.tools.last_hover_hit;
                self.tools.handle_move(
                    &self.scene,
                    &self.spatial,
                    w,
                    self.camera.mm_per_px(),
                    mods,
                );
                self.active_snap = self.tools.last_snap_hit;
                self.hovered_contour = self.tools.last_hover_hit.and_then(|h| {
                    self.scene
                        .parts
                        .get(h.part_index)
                        .map(|p| (p.id, h.contour_index))
                });
                self.tools.sync_preview(&mut self.scene.live);
                if self.tools.last_snap_hit != prev_snap
                    || self.tools.last_hover_hit != prev_hover
                    || self.scene.live.tool_preview_polylines != prev_preview
                {
                    self.scene.mark_live_dirty();
                }
            }

            if input.pointer.button_pressed(PointerButton::Primary)
                && response.is_pointer_button_down_on()
            {
                response.request_focus();
                if let Some(pos) = input
                    .pointer
                    .press_origin()
                    .or_else(|| input.pointer.interact_pos())
                {
                    self.tool_drag_origin_px = Some(pos);
                    let local = [(pos.x - rect.min.x) as f64, (pos.y - rect.min.y) as f64];
                    let w = self.camera.screen_to_world(local);
                    if let Some(out) = self.tools.handle_press(
                        &self.scene,
                        &self.spatial,
                        w,
                        self.camera.mm_per_px(),
                        ToolButton::Left,
                        mods,
                    ) {
                        self.record_tool_output(out);
                    }
                    self.active_snap = self.tools.last_snap_hit;
                    if self.tools.active.is_none() {
                        self.tool_drag_origin_px = None;
                        self.hovered_contour = None;
                    }
                    self.tools.sync_preview(&mut self.scene.live);
                    self.scene.mark_live_dirty();
                }
            }

            if input.pointer.button_released(PointerButton::Primary) {
                if let Some(origin) = self.tool_drag_origin_px.take() {
                    if let Some(pos) = input
                        .pointer
                        .interact_pos()
                        .or_else(|| input.pointer.latest_pos())
                    {
                        let drag_dist = origin.distance(pos);
                        let supports_drag = self
                            .tools
                            .active
                            .as_ref()
                            .is_some_and(|t| t.supports_drag_release());
                        if drag_dist >= TOOL_DRAG_THRESHOLD_PX && supports_drag {
                            let local = [(pos.x - rect.min.x) as f64, (pos.y - rect.min.y) as f64];
                            let w = self.camera.screen_to_world(local);
                            if let Some(out) = self.tools.handle_press(
                                &self.scene,
                                &self.spatial,
                                w,
                                self.camera.mm_per_px(),
                                ToolButton::Left,
                                mods,
                            ) {
                                self.record_tool_output(out);
                            }
                            self.active_snap = self.tools.last_snap_hit;
                            if self.tools.active.is_none() {
                                self.hovered_contour = None;
                            }
                            self.tools.sync_preview(&mut self.scene.live);
                            self.scene.mark_live_dirty();
                        }
                    }
                }
            }

            if response.clicked_by(PointerButton::Secondary) {
                if let Some(pos) = response.interact_pointer_pos() {
                    let local = [(pos.x - rect.min.x) as f64, (pos.y - rect.min.y) as f64];
                    let w = self.camera.screen_to_world(local);
                    if let Some(out) = self.tools.handle_press(
                        &self.scene,
                        &self.spatial,
                        w,
                        self.camera.mm_per_px(),
                        ToolButton::Right,
                        mods,
                    ) {
                        self.record_tool_output(out);
                    }
                    self.active_snap = self.tools.last_snap_hit;
                    if self.tools.active.is_none() {
                        self.tool_drag_origin_px = None;
                        self.hovered_contour = None;
                    }
                    self.tools.sync_preview(&mut self.scene.live);
                    self.scene.mark_live_dirty();
                }
            }
            return;
        }
        self.tool_drag_origin_px = None;
        self.active_snap = None;

        // Capture world coordinate on right-click inside canvas for context-menu actions.
        if response.secondary_clicked() {
            if let Some(pos) = response
                .interact_pointer_pos()
                .filter(|p| rect.contains(*p))
            {
                let local = [(pos.x - rect.min.x) as f64, (pos.y - rect.min.y) as f64];
                self.last_context_world_mm = Some(self.camera.screen_to_world(local));
            }
        }

        if self.mode == CanvasMode::Pan {
            self.hovered_handle = None;
            self.hovered_node = None;
            self.active_drag = None;
            self.drag_snap_marker = None;
            return;
        }

        // Track hovered contour, transform handle, and node handle without dirtying render caches.
        let hover_pos = response.hover_pos().filter(|p| rect.contains(*p));
        if let Some(hp) = hover_pos {
            let local = [(hp.x - rect.min.x) as f64, (hp.y - rect.min.y) as f64];
            let w = self.camera.screen_to_world(local);
            self.hovered_contour = self
                .spatial
                .pick(
                    &self.scene.parts,
                    w,
                    self.camera.mm_per_px(),
                    DEFAULT_PICK_TOL_PX,
                )
                .and_then(|h| {
                    self.scene
                        .parts
                        .get(h.part_index)
                        .map(|p| (p.id, h.contour_index))
                });
            if self.mode == CanvasMode::Select && self.active_drag.is_none() {
                self.hovered_handle = self.hit_transform_handle(hp, rect);
                self.hovered_node = None;
            } else if self.mode == CanvasMode::Node && self.active_drag.is_none() {
                self.hovered_handle = None;
                self.hovered_node = self.hit_node_handle(hp, rect).map(|(k, _)| k);
            }
        } else {
            self.hovered_contour = None;
            if self.active_drag.is_none() {
                self.hovered_handle = None;
                self.hovered_node = None;
            }
        }

        // Node-editing mode: drag vertex/arc-midpoint handles, double-click segment to insert.
        if self.mode == CanvasMode::Node {
            if self.active_drag.is_none()
                && input.pointer.button_pressed(PointerButton::Primary)
                && response.is_pointer_button_down_on()
            {
                if let Some(pos) = input
                    .pointer
                    .press_origin()
                    .or_else(|| input.pointer.interact_pos())
                {
                    if let Some((key, orig_pos_mm)) = self.hit_node_handle(pos, rect) {
                        response.request_focus();
                        self.active_drag = Some(ActiveDrag::NodeVertex {
                            key,
                            orig_pos_mm,
                            current_pos_mm: orig_pos_mm,
                            origin_px: pos,
                            dragging: false,
                        });
                    }
                }
            }
            if let Some(ActiveDrag::NodeVertex {
                key,
                orig_pos_mm,
                current_pos_mm,
                origin_px,
                dragging,
            }) = self.active_drag.as_mut()
            {
                if let Some(pos) = input
                    .pointer
                    .interact_pos()
                    .or_else(|| input.pointer.latest_pos())
                {
                    if !*dragging && origin_px.distance(pos) >= TOOL_DRAG_THRESHOLD_PX {
                        *dragging = true;
                    }
                    let local = [(pos.x - rect.min.x) as f64, (pos.y - rect.min.y) as f64];
                    let raw_w = self.camera.screen_to_world(local);
                    if *dragging && self.tools.snap_enabled && !mods.shift {
                        if let Some(hit) = self.spatial.snap_excluding(
                            &self.scene.parts,
                            raw_w,
                            self.camera.mm_per_px(),
                            DEFAULT_SNAP_TOL_PX,
                            false,
                            &[],
                            &[key.part_id],
                        ) {
                            *current_pos_mm = hit.point;
                            self.drag_snap_marker = Some(hit);
                        } else {
                            *current_pos_mm = raw_w;
                            self.drag_snap_marker = None;
                        }
                    } else {
                        *current_pos_mm = raw_w;
                        self.drag_snap_marker = None;
                    }
                }
                if input.pointer.button_released(PointerButton::Primary)
                    || !input.pointer.primary_down()
                {
                    let finished_key = *key;
                    let finished_orig = *orig_pos_mm;
                    let finished_pos = *current_pos_mm;
                    let was_dragging = *dragging;
                    self.active_drag = None;
                    self.drag_snap_marker = None;
                    if was_dragging
                        && ((finished_pos[0] - finished_orig[0]).abs() > 1e-6
                            || (finished_pos[1] - finished_orig[1]).abs() > 1e-6)
                    {
                        self.pending_edits.push(CanvasEdit::MoveVertex {
                            part_id: finished_key.part_id,
                            contour_index: finished_key.contour_index,
                            segment_index: finished_key.segment_index,
                            is_arc_mid: finished_key.is_arc_mid,
                            new_pos_mm: finished_pos,
                        });
                    }
                }
                return;
            }
            if response.double_clicked_by(PointerButton::Primary) {
                if let Some(pos) = response.interact_pointer_pos() {
                    let local = [(pos.x - rect.min.x) as f64, (pos.y - rect.min.y) as f64];
                    let w = self.camera.screen_to_world(local);
                    let tol_mm = DEFAULT_PICK_TOL_PX * self.camera.mm_per_px().max(1e-12);
                    if let Some((part_id, ci, si, proj)) = self.pick_selected_segment(w, tol_mm) {
                        self.pending_edits.push(CanvasEdit::InsertVertex {
                            part_id,
                            contour_index: ci,
                            segment_index: si,
                            pos_mm: proj,
                        });
                        return;
                    }
                }
            }
            // Allow single-click selection switching while in Node mode.
            if response.clicked_by(PointerButton::Primary) {
                response.request_focus();
                if let Some(pos) = response.interact_pointer_pos() {
                    self.handle_select_click(pos, rect, add);
                }
            }
            return;
        }

        // Select mode: Resize handles, Rotate handle, direct drag-move, or empty-space marquee.
        if self.active_drag.is_none()
            && self.selection_band.is_none()
            && input.pointer.button_pressed(PointerButton::Primary)
            && response.is_pointer_button_down_on()
        {
            if let Some(pos) = input
                .pointer
                .press_origin()
                .or_else(|| input.pointer.interact_pos())
            {
                let local = [(pos.x - rect.min.x) as f64, (pos.y - rect.min.y) as f64];
                let w = self.camera.screen_to_world(local);
                // 1. Check selection bbox resize & rotation handles first.
                if let Some(handle) = self.hit_transform_handle(pos, rect) {
                    if let Some(bb) = self.scene.selection_bbox() {
                        let part_ids = self.selected_part_ids();
                        if !part_ids.is_empty() {
                            response.request_focus();
                            if handle == TransformHandle::Rotate {
                                let center = [0.5 * (bb[0] + bb[2]), 0.5 * (bb[1] + bb[3])];
                                let start_angle = (w[1] - center[1]).atan2(w[0] - center[0]);
                                self.active_drag = Some(ActiveDrag::Rotate {
                                    center_mm: center,
                                    start_angle_rad: start_angle,
                                    angle_rad: 0.0,
                                    part_ids,
                                    current_px: pos,
                                });
                            } else {
                                let anchor = handle_anchor_mm(handle, bb, mods.alt);
                                self.active_drag = Some(ActiveDrag::Resize {
                                    handle,
                                    orig_bbox: bb,
                                    part_ids,
                                    anchor_mm: anchor,
                                    sx: 1.0,
                                    sy: 1.0,
                                    current_px: pos,
                                });
                            }
                            self.hovered_handle = Some(handle);
                        }
                    }
                } else if let Some((hit_pi, hit_ci)) = self.hit_part_for_select_drag(w) {
                    // 2. Press on a part contour or selected part's interior/bbox -> MoveCandidate!
                    response.request_focus();
                    let was_selected = self.scene.parts[hit_pi].selected;
                    if !was_selected && !add {
                        self.select_parts(&[hit_pi], false);
                    }
                    let mut part_ids = self.selected_part_ids();
                    let hit_id = self.scene.parts[hit_pi].id;
                    if !part_ids.contains(&hit_id) {
                        part_ids.push(hit_id);
                    }
                    if let Some(ci) = hit_ci {
                        self.picked_contour = Some((hit_id, ci, w));
                    }
                    self.active_drag = Some(ActiveDrag::MoveCandidate {
                        origin_px: pos,
                        origin_world: w,
                        part_ids,
                        hit_part_index: hit_pi,
                        hit_contour_index: hit_ci,
                        was_selected,
                        add_mod: add,
                        current_world: w,
                        dx_mm: 0.0,
                        dy_mm: 0.0,
                        current_px: pos,
                        dragging: false,
                    });
                }
            }
        }

        if let Some(drag) = self.active_drag.as_mut() {
            let cur_pos = input
                .pointer
                .interact_pos()
                .or_else(|| input.pointer.latest_pos());
            let mut new_snap_marker: Option<SnapHit> = None;
            match drag {
                ActiveDrag::MoveCandidate {
                    origin_px,
                    origin_world,
                    part_ids,
                    current_world,
                    dx_mm,
                    dy_mm,
                    current_px,
                    dragging,
                    hit_part_index,
                    was_selected,
                    add_mod,
                    ..
                } => {
                    if let Some(pos) = cur_pos {
                        *current_px = pos;
                        if !*dragging && origin_px.distance(pos) >= TOOL_DRAG_THRESHOLD_PX {
                            *dragging = true;
                            if !*was_selected && *add_mod {
                                self.scene.parts[*hit_part_index].selected = true;
                                self.scene.mark_static_dirty();
                                self.selection_changed = true;
                            }
                        }
                        let local = [(pos.x - rect.min.x) as f64, (pos.y - rect.min.y) as f64];
                        let raw_w = self.camera.screen_to_world(local);
                        if *dragging && self.tools.snap_enabled && !mods.shift {
                            if let Some(hit) = self.spatial.snap_excluding(
                                &self.scene.parts,
                                raw_w,
                                self.camera.mm_per_px(),
                                DEFAULT_SNAP_TOL_PX,
                                false,
                                &[],
                                part_ids,
                            ) {
                                *current_world = hit.point;
                                new_snap_marker = Some(hit);
                            } else {
                                *current_world = raw_w;
                            }
                        } else {
                            *current_world = raw_w;
                        }
                        *dx_mm = current_world[0] - origin_world[0];
                        *dy_mm = current_world[1] - origin_world[1];
                    }
                }
                ActiveDrag::Resize {
                    handle,
                    orig_bbox,
                    anchor_mm,
                    sx,
                    sy,
                    current_px,
                    ..
                } => {
                    if let Some(pos) = cur_pos {
                        *current_px = pos;
                        let local = [(pos.x - rect.min.x) as f64, (pos.y - rect.min.y) as f64];
                        let w = self.camera.screen_to_world(local);
                        *anchor_mm = handle_anchor_mm(*handle, *orig_bbox, mods.alt);
                        let (nsx, nsy) = compute_scale_from_handle(
                            *handle, *orig_bbox, *anchor_mm, w, mods.shift,
                        );
                        *sx = nsx;
                        *sy = nsy;
                    }
                }
                ActiveDrag::Rotate {
                    center_mm,
                    start_angle_rad,
                    angle_rad,
                    current_px,
                    ..
                } => {
                    if let Some(pos) = cur_pos {
                        *current_px = pos;
                        let local = [(pos.x - rect.min.x) as f64, (pos.y - rect.min.y) as f64];
                        let w = self.camera.screen_to_world(local);
                        let cur_angle = (w[1] - center_mm[1]).atan2(w[0] - center_mm[0]);
                        let mut delta = normalize_angle_rad(cur_angle - *start_angle_rad);
                        if mods.shift {
                            let step = PI / 12.0; // 15 deg
                            delta = (delta / step).round_ties_even() * step;
                        }
                        *angle_rad = delta;
                    }
                }
                ActiveDrag::NodeVertex { .. } => {}
            }
            self.drag_snap_marker = new_snap_marker;

            if input.pointer.button_released(PointerButton::Primary)
                || !input.pointer.primary_down()
            {
                let finished = self.active_drag.take().unwrap();
                self.drag_snap_marker = None;
                match finished {
                    ActiveDrag::MoveCandidate {
                        part_ids,
                        hit_part_index,
                        hit_contour_index,
                        origin_world,
                        was_selected,
                        add_mod,
                        dx_mm,
                        dy_mm,
                        dragging,
                        ..
                    } => {
                        if dragging {
                            if dx_mm.abs() > 1e-6 || dy_mm.abs() > 1e-6 {
                                self.pending_edits.push(CanvasEdit::Translate {
                                    part_ids,
                                    dx_mm,
                                    dy_mm,
                                    coalesced_key: None,
                                });
                            }
                        } else {
                            if let Some(part) = self.scene.parts.get(hit_part_index) {
                                if let Some(ci) = hit_contour_index {
                                    self.picked_contour = Some((part.id, ci, origin_world));
                                }
                            }
                            if add_mod && was_selected {
                                self.scene.parts[hit_part_index].selected = false;
                                self.scene.mark_static_dirty();
                                self.selection_changed = true;
                            } else {
                                self.select_parts(&[hit_part_index], add_mod);
                            }
                        }
                    }
                    ActiveDrag::Resize {
                        part_ids,
                        anchor_mm,
                        sx,
                        sy,
                        ..
                    } => {
                        if (sx - 1.0).abs() > 1e-4 || (sy - 1.0).abs() > 1e-4 {
                            self.pending_edits.push(CanvasEdit::Scale {
                                part_ids,
                                anchor_mm,
                                sx,
                                sy,
                            });
                        }
                    }
                    ActiveDrag::Rotate {
                        part_ids,
                        center_mm,
                        angle_rad,
                        ..
                    } => {
                        if angle_rad.abs() > 1e-4 {
                            self.pending_edits.push(CanvasEdit::Rotate {
                                part_ids,
                                center_mm,
                                angle_rad,
                            });
                        }
                    }
                    ActiveDrag::NodeVertex { .. } => {}
                }
            }
            return;
        }

        // Rubber-band Window vs Crossing drag selection (only on empty space).
        if response.drag_started_by(PointerButton::Primary) {
            if let Some(pos) = input.pointer.press_origin() {
                response.request_focus();
                self.selection_band = Some(SelectionBandState {
                    origin_px: pos,
                    current_px: pos,
                    crossing: false,
                });
            }
        }
        if let Some(band) = self.selection_band.as_mut() {
            if let Some(pos) = input.pointer.interact_pos() {
                band.current_px = pos;
                band.crossing = pos.x < band.origin_px.x;
            }
            if response.drag_stopped_by(PointerButton::Primary) || !input.pointer.primary_down() {
                let finished = self.selection_band.take().unwrap();
                let dist_m = (finished.current_px.x - finished.origin_px.x).abs()
                    + (finished.current_px.y - finished.origin_px.y).abs();
                if dist_m >= 4.0 {
                    let a = self.camera.screen_to_world([
                        (finished.origin_px.x - rect.min.x) as f64,
                        (finished.origin_px.y - rect.min.y) as f64,
                    ]);
                    let b = self.camera.screen_to_world([
                        (finished.current_px.x - rect.min.x) as f64,
                        (finished.current_px.y - rect.min.y) as f64,
                    ]);
                    let r = [
                        a[0].min(b[0]),
                        a[1].min(b[1]),
                        a[0].max(b[0]),
                        a[1].max(b[1]),
                    ];
                    let hits = self
                        .spatial
                        .marquee_select(&self.scene.parts, r, finished.crossing);
                    self.select_parts(&hits, add);
                }
            }
            return;
        }

        // Single-click pick selection (empty space deselects; fallback when not handled by drag release).
        if response.clicked_by(PointerButton::Primary) {
            response.request_focus();
            if let Some(pos) = response.interact_pointer_pos() {
                self.handle_select_click(pos, rect, add);
            }
        }
    }

    fn handle_select_click(&mut self, pos: Pos2, rect: Rect, add: bool) {
        let local = [(pos.x - rect.min.x) as f64, (pos.y - rect.min.y) as f64];
        let w = self.camera.screen_to_world(local);
        let hit = self.spatial.pick(
            &self.scene.parts,
            w,
            self.camera.mm_per_px(),
            DEFAULT_PICK_TOL_PX,
        );
        match hit {
            None => {
                self.picked_contour = None;
                if !add {
                    self.select_parts(&[], false);
                }
            }
            Some(h) => {
                if let Some(part) = self.scene.parts.get(h.part_index) {
                    self.picked_contour = Some((part.id, h.contour_index, w));
                }
                if add && self.scene.parts[h.part_index].selected {
                    self.scene.parts[h.part_index].selected = false;
                    self.scene.mark_static_dirty();
                    self.selection_changed = true;
                } else {
                    self.select_parts(&[h.part_index], add);
                }
            }
        }
    }

    fn hit_part_for_select_drag(&self, w: [f64; 2]) -> Option<(usize, Option<usize>)> {
        if let Some(hit) = self.spatial.pick(
            &self.scene.parts,
            w,
            self.camera.mm_per_px(),
            DEFAULT_PICK_TOL_PX,
        ) {
            return Some((hit.part_index, Some(hit.contour_index)));
        }
        // When clicking inside an already-selected part's bbox, treat as a grab on that part.
        for (pi, part) in self.scene.parts.iter().enumerate().rev() {
            if !part.selected || (part.contours.is_empty() && part.raster.is_none()) {
                continue;
            }
            let bb = part.bbox;
            if w[0] >= bb[0] && w[0] <= bb[2] && w[1] >= bb[1] && w[1] <= bb[3] {
                return Some((pi, None));
            }
        }
        None
    }

    fn hit_transform_handle(&self, pos: Pos2, rect: Rect) -> Option<TransformHandle> {
        let bb = self.scene.selection_bbox()?;
        let positions = handle_screen_positions(bb, &self.camera, rect);
        let mut best: Option<(TransformHandle, f32)> = None;
        for (handle, hp) in positions {
            let d = hp.distance(pos);
            if d <= HANDLE_HIT_PX && best.is_none_or(|(_, bd)| d < bd) {
                best = Some((handle, d));
            }
        }
        best.map(|(h, _)| h)
    }

    fn hit_node_handle(&self, pos: Pos2, rect: Rect) -> Option<(NodeHandleKey, [f64; 2])> {
        let mut best: Option<(NodeHandleKey, [f64; 2], f32)> = None;
        for part in &self.scene.parts {
            if !part.selected {
                continue;
            }
            for (ci, contour) in part.contours.iter().enumerate() {
                for (si, seg) in contour.segments.iter().enumerate() {
                    let sp = seg.start();
                    let s = self.camera.world_to_screen(sp);
                    let p = pos2(rect.min.x + s[0] as f32, rect.min.y + s[1] as f32);
                    let d = p.distance(pos);
                    if d <= NODE_HIT_PX && best.is_none_or(|(_, _, bd)| d < bd) {
                        best = Some((
                            NodeHandleKey {
                                part_id: part.id,
                                contour_index: ci,
                                segment_index: si,
                                is_arc_mid: false,
                            },
                            sp,
                            d,
                        ));
                    }
                    if matches!(seg, CanvasSegment::Arc { .. }) {
                        let mp = seg.point_at(0.5);
                        let ms = self.camera.world_to_screen(mp);
                        let mp_px = pos2(rect.min.x + ms[0] as f32, rect.min.y + ms[1] as f32);
                        let md = mp_px.distance(pos);
                        if md <= NODE_HIT_PX && best.is_none_or(|(_, _, bd)| md < bd) {
                            best = Some((
                                NodeHandleKey {
                                    part_id: part.id,
                                    contour_index: ci,
                                    segment_index: si,
                                    is_arc_mid: true,
                                },
                                mp,
                                md,
                            ));
                        }
                    }
                }
                if !contour.closed {
                    if let Some(last) = contour.segments.last() {
                        let ep = last.end();
                        let s = self.camera.world_to_screen(ep);
                        let p = pos2(rect.min.x + s[0] as f32, rect.min.y + s[1] as f32);
                        let d = p.distance(pos);
                        if d <= NODE_HIT_PX && best.is_none_or(|(_, _, bd)| d < bd) {
                            best = Some((
                                NodeHandleKey {
                                    part_id: part.id,
                                    contour_index: ci,
                                    segment_index: contour.segments.len(),
                                    is_arc_mid: false,
                                },
                                ep,
                                d,
                            ));
                        }
                    }
                }
            }
        }
        best.map(|(k, p, _)| (k, p))
    }

    fn pick_selected_segment(
        &self,
        world_pt: [f64; 2],
        tol_mm: f64,
    ) -> Option<(u64, usize, usize, [f64; 2])> {
        let mut best_d = tol_mm;
        let mut best: Option<(u64, usize, usize, [f64; 2])> = None;
        for part in &self.scene.parts {
            if !part.selected {
                continue;
            }
            for (ci, contour) in part.contours.iter().enumerate() {
                for (si, seg) in contour.segments.iter().enumerate() {
                    let d = seg.distance_to_point(world_pt);
                    if d <= best_d {
                        best_d = d;
                        best = Some((part.id, ci, si, seg.project_point(world_pt)));
                    }
                }
            }
        }
        best
    }

    fn update_cursor_icon(&self, ctx: &egui::Context, response: &Response, pan_drag: bool) {
        if pan_drag {
            ctx.set_cursor_icon(CursorIcon::Grabbing);
            return;
        }
        if let Some(drag) = &self.active_drag {
            let icon = match drag {
                ActiveDrag::MoveCandidate { dragging: true, .. } => CursorIcon::Move,
                ActiveDrag::MoveCandidate {
                    dragging: false, ..
                } => CursorIcon::Default,
                ActiveDrag::Resize { handle, .. } => handle.cursor_icon(),
                ActiveDrag::Rotate { .. } => CursorIcon::Grabbing,
                ActiveDrag::NodeVertex { .. } => CursorIcon::Grabbing,
            };
            ctx.set_cursor_icon(icon);
            return;
        }
        if !response.hovered() {
            return;
        }
        if self.mode == CanvasMode::Pan {
            ctx.set_cursor_icon(CursorIcon::Grab);
        } else if self.tools.active.is_some() {
            ctx.set_cursor_icon(CursorIcon::Crosshair);
        } else if self.mode == CanvasMode::Node {
            if self.hovered_node.is_some() {
                ctx.set_cursor_icon(CursorIcon::PointingHand);
            } else {
                ctx.set_cursor_icon(CursorIcon::Default);
            }
        } else if let Some(handle) = self.hovered_handle {
            ctx.set_cursor_icon(handle.cursor_icon());
        } else if let Some(w) = self.hover_world_mm {
            if self
                .hit_part_for_select_drag(w)
                .is_some_and(|(pi, _)| self.scene.parts[pi].selected)
            {
                ctx.set_cursor_icon(CursorIcon::Move);
            }
        }
    }

    fn record_tool_output(&mut self, out: ToolOutput) {
        match &out {
            ToolOutput::EditPick {
                point,
                hit: Some(h),
                ..
            }
            | ToolOutput::CraftPick {
                point,
                hit: Some(h),
                ..
            } => {
                if let Some(part) = self.scene.parts.get(h.part_index) {
                    self.picked_contour = Some((part.id, h.contour_index, *point));
                }
            }
            ToolOutput::Measure(m) => {
                self.active_measurement = Some(*m);
            }
            _ => {}
        }
        self.last_tool_output = Some(out);
    }

    fn draw_hovered_contour(&self, painter: &Painter, rect: Rect) {
        let Some((part_id, contour_idx)) = self.hovered_contour else {
            return;
        };
        let Some(part) = self.scene.parts.iter().find(|p| p.id == part_id) else {
            return;
        };
        let Some(contour) = part.contours.get(contour_idx) else {
            return;
        };
        let pts = contour.flatten(0.05);
        if pts.len() < 2 {
            return;
        }
        let spts: Vec<Pos2> = pts
            .into_iter()
            .map(|p| {
                let s = self.camera.world_to_screen(p);
                pos2(rect.min.x + s[0] as f32, rect.min.y + s[1] as f32)
            })
            .collect();
        let stroke = Stroke::new(2.5, self.theme.palette.selected.to_color32());
        let clipped = painter.with_clip_rect(rect);
        if contour.closed {
            clipped.add(Shape::closed_line(spts, stroke));
        } else {
            clipped.add(Shape::line(spts, stroke));
        }
    }

    fn draw_measurement_overlay(&self, painter: &Painter, rect: Rect) {
        let measure = self
            .tools
            .active
            .as_ref()
            .and_then(|t| t.active_measure_preview())
            .or(self.active_measurement);
        let Some(m) = measure else {
            return;
        };
        let s0 = self.camera.world_to_screen(m.p0);
        let s1 = self.camera.world_to_screen(m.p1);
        let p0 = pos2(rect.min.x + s0[0] as f32, rect.min.y + s0[1] as f32);
        let p1 = pos2(rect.min.x + s1[0] as f32, rect.min.y + s1[1] as f32);
        let pal = &self.theme.palette;
        let clipped = painter.with_clip_rect(rect);
        let line_stroke = Stroke::new(1.5, pal.marker.to_color32());

        // Draw dashed line + endpoint ticks when MeasureTool is no longer actively drawing the preview.
        if self.tools.active.is_none() {
            let mut seg_shapes = Vec::new();
            let arr = LinePattern::Dash.dash_array(1.5);
            let dx = p1.x - p0.x;
            let dy = p1.y - p0.y;
            let len = (dx * dx + dy * dy).sqrt();
            if len > 1e-3 {
                let ux = dx / len;
                let uy = dy / len;
                let mut d = 0.0_f32;
                let mut idx = 0_usize;
                while d < len {
                    let nd = (d + arr[idx % arr.len()]).min(len);
                    if (idx & 1) == 0 {
                        seg_shapes.push(Shape::line_segment(
                            [
                                pos2(p0.x + ux * d, p0.y + uy * d),
                                pos2(p0.x + ux * nd, p0.y + uy * nd),
                            ],
                            line_stroke,
                        ));
                    }
                    d = nd;
                    idx += 1;
                }
            }
            for pt in [p0, p1] {
                seg_shapes.push(Shape::circle_stroke(pt, 4.0, line_stroke));
            }
            clipped.extend(seg_shapes);
        }

        let label = format!(
            "ΔX {:.2}  ΔY {:.2}  L {:.2} mm  θ {:.1}°",
            m.dx,
            m.dy,
            m.length,
            m.angle_deg()
        );
        let mid = pos2(0.5 * (p0.x + p1.x), 0.5 * (p0.y + p1.y) - 10.0);
        let bg = pal.background.with_alpha(230).to_color32();
        let fg = pal.cut.to_color32();
        let border = pal.marker.to_color32();
        let galley = clipped.layout_no_wrap(label, FontId::monospace(11.0), fg);
        let box_rect = Rect::from_center_size(mid, galley.size() + vec2(10.0, 6.0));
        clipped.rect(
            box_rect,
            CornerRadius::same(4),
            bg,
            Stroke::new(1.0, border),
            StrokeKind::Inside,
        );
        clipped.galley(box_rect.min + vec2(5.0, 3.0), galley, fg);
    }

    fn draw_manual_sort_badges(&self, painter: &Painter, rect: Rect) {
        let Some(CanvasTool::ManualSort { state }) = &self.tools.active else {
            return;
        };
        if state.sequence.is_empty() {
            return;
        }
        let pal = &self.theme.palette;
        let accent = pal.selected;
        let accent_c32 = accent.to_color32();
        let bg_c32 = pal.background.to_color32();
        let text_c32 = contrasting_fg(accent);
        let clipped = painter.with_clip_rect(rect);
        let mut placed: Vec<Pos2> = Vec::with_capacity(state.sequence.len());

        for (seq_idx, &(part_index, contour_index)) in state.sequence.iter().enumerate() {
            let Some(part) = self.scene.parts.get(part_index) else {
                continue;
            };
            let Some(contour) = part.contours.get(contour_index) else {
                continue;
            };
            let pts = contour.flatten(0.1);
            if pts.len() >= 2 {
                let spts: Vec<Pos2> = pts
                    .into_iter()
                    .map(|p| {
                        let s = self.camera.world_to_screen(p);
                        pos2(rect.min.x + s[0] as f32, rect.min.y + s[1] as f32)
                    })
                    .collect();
                let st = Stroke::new(2.0, accent_c32);
                if contour.closed {
                    clipped.add(Shape::closed_line(spts, st));
                } else {
                    clipped.add(Shape::line(spts, st));
                }
            }
            let bb = contour.bbox;
            let world_center = if (bb[2] - bb[0]).abs() > 1e-6 || (bb[3] - bb[1]).abs() > 1e-6 {
                [0.5 * (bb[0] + bb[2]), 0.5 * (bb[1] + bb[3])]
            } else {
                contour.start_point().unwrap_or([bb[0], bb[1]])
            };
            let s = self.camera.world_to_screen(world_center);
            let mut center = pos2(rect.min.x + s[0] as f32, rect.min.y + s[1] as f32);
            while placed.iter().any(|p| p.distance(center) < 16.0) {
                center.y -= 20.0;
            }
            placed.push(center);
            clipped.circle_filled(center, 10.0, accent_c32);
            clipped.circle_stroke(center, 10.0, Stroke::new(1.5, bg_c32));
            clipped.text(
                center,
                Align2::CENTER_CENTER,
                (seq_idx + 1).to_string(),
                FontId::proportional(11.0),
                text_c32,
            );
        }
    }

    fn draw_transform_handles(&self, painter: &Painter, rect: Rect) {
        let Some(bb) = self.scene.selection_bbox() else {
            return;
        };
        let clipped = painter.with_clip_rect(rect);
        let pal = &self.theme.palette;
        let accent = pal.selected.to_color32();
        let fill = pal.background.to_color32();
        let frame_stroke = Stroke::new(1.0, accent);

        let tl = {
            let s = self.camera.world_to_screen([bb[0], bb[3]]);
            pos2(rect.min.x + s[0] as f32, rect.min.y + s[1] as f32)
        };
        let br = {
            let s = self.camera.world_to_screen([bb[2], bb[1]]);
            pos2(rect.min.x + s[0] as f32, rect.min.y + s[1] as f32)
        };
        let box_rect = Rect::from_two_pos(tl, br).expand(HANDLE_OFFSET_PX);
        clipped.rect_stroke(box_rect, 0.0, frame_stroke, StrokeKind::Middle);

        let positions = handle_screen_positions(bb, &self.camera, rect);
        let n_pos = positions
            .iter()
            .find(|(h, _)| *h == TransformHandle::N)
            .map(|(_, p)| *p);
        let rot_pos = positions
            .iter()
            .find(|(h, _)| *h == TransformHandle::Rotate)
            .map(|(_, p)| *p);
        if let (Some(np), Some(rp)) = (n_pos, rot_pos) {
            clipped.line_segment([np, rp], frame_stroke);
        }
        for (handle, hp) in positions {
            let is_hov = self.hovered_handle == Some(handle);
            let h_fill = if is_hov { accent } else { fill };
            if handle == TransformHandle::Rotate {
                clipped.circle_filled(hp, 4.5, h_fill);
                clipped.circle_stroke(hp, 4.5, Stroke::new(1.2, accent));
            } else {
                let hr = Rect::from_center_size(hp, Vec2::splat(HANDLE_SIZE_PX));
                clipped.rect_filled(hr, 0.0, h_fill);
                clipped.rect_stroke(hr, 0.0, frame_stroke, StrokeKind::Middle);
            }
        }
    }

    fn draw_active_drag_preview(&self, painter: &Painter, rect: Rect) {
        let Some(drag) = &self.active_drag else {
            return;
        };
        let clipped = painter.with_clip_rect(rect);
        let pal = &self.theme.palette;
        let accent = pal.preview.to_color32();
        let ghost_stroke = Stroke::new(1.25, accent);
        let to_screen = |w: [f64; 2]| -> Pos2 {
            let s = self.camera.world_to_screen(w);
            pos2(rect.min.x + s[0] as f32, rect.min.y + s[1] as f32)
        };

        match drag {
            ActiveDrag::MoveCandidate {
                part_ids,
                dx_mm,
                dy_mm,
                current_px,
                dragging: true,
                ..
            } => {
                for part in &self.scene.parts {
                    if !part_ids.contains(&part.id) {
                        continue;
                    }
                    for contour in &part.contours {
                        let pts = contour.flatten(0.1);
                        if pts.len() < 2 {
                            continue;
                        }
                        let spts: Vec<Pos2> = pts
                            .into_iter()
                            .map(|p| to_screen([p[0] + dx_mm, p[1] + dy_mm]))
                            .collect();
                        if contour.closed {
                            clipped.add(Shape::closed_line(spts, ghost_stroke));
                        } else {
                            clipped.add(Shape::line(spts, ghost_stroke));
                        }
                    }
                }
                let len = dx_mm.hypot(*dy_mm);
                let label = format!("ΔX {dx_mm:.2}  ΔY {dy_mm:.2}  L {len:.2} mm");
                draw_badge_label(&clipped, *current_px + vec2(12.0, -18.0), &label, pal);
            }
            ActiveDrag::MoveCandidate {
                dragging: false, ..
            } => {
                self.draw_transform_handles(painter, rect);
            }
            ActiveDrag::Resize {
                orig_bbox,
                part_ids,
                anchor_mm,
                sx,
                sy,
                current_px,
                ..
            } => {
                let sc = |p: [f64; 2]| -> [f64; 2] {
                    [
                        anchor_mm[0] + (p[0] - anchor_mm[0]) * sx,
                        anchor_mm[1] + (p[1] - anchor_mm[1]) * sy,
                    ]
                };
                for part in &self.scene.parts {
                    if !part_ids.contains(&part.id) {
                        continue;
                    }
                    for contour in &part.contours {
                        let pts = contour.flatten(0.1);
                        if pts.len() < 2 {
                            continue;
                        }
                        let spts: Vec<Pos2> = pts.into_iter().map(|p| to_screen(sc(p))).collect();
                        if contour.closed {
                            clipped.add(Shape::closed_line(spts, ghost_stroke));
                        } else {
                            clipped.add(Shape::line(spts, ghost_stroke));
                        }
                    }
                }
                let p0 = sc([orig_bbox[0], orig_bbox[1]]);
                let p1 = sc([orig_bbox[2], orig_bbox[3]]);
                let r = Rect::from_two_pos(to_screen(p0), to_screen(p1));
                clipped.rect_stroke(r, 0.0, Stroke::new(1.0, accent), StrokeKind::Middle);
                let w_mm = ((orig_bbox[2] - orig_bbox[0]) * sx).abs();
                let h_mm = ((orig_bbox[3] - orig_bbox[1]) * sy).abs();
                let label = format!("{w_mm:.2} × {h_mm:.2} mm");
                draw_badge_label(&clipped, *current_px + vec2(12.0, -18.0), &label, pal);
            }
            ActiveDrag::Rotate {
                center_mm,
                angle_rad,
                part_ids,
                current_px,
                ..
            } => {
                let (s, c) = angle_rad.sin_cos();
                let rot = |p: [f64; 2]| -> [f64; 2] {
                    let dx = p[0] - center_mm[0];
                    let dy = p[1] - center_mm[1];
                    [
                        center_mm[0] + dx * c - dy * s,
                        center_mm[1] + dx * s + dy * c,
                    ]
                };
                for part in &self.scene.parts {
                    if !part_ids.contains(&part.id) {
                        continue;
                    }
                    for contour in &part.contours {
                        let pts = contour.flatten(0.1);
                        if pts.len() < 2 {
                            continue;
                        }
                        let spts: Vec<Pos2> = pts.into_iter().map(|p| to_screen(rot(p))).collect();
                        if contour.closed {
                            clipped.add(Shape::closed_line(spts, ghost_stroke));
                        } else {
                            clipped.add(Shape::line(spts, ghost_stroke));
                        }
                    }
                }
                let cp = to_screen(*center_mm);
                clipped.line_segment([cp, *current_px], Stroke::new(1.0, accent));
                clipped.circle_stroke(cp, 3.0, Stroke::new(1.0, accent));
                let deg = angle_rad.to_degrees();
                let label = format!("θ {deg:+.1}°");
                draw_badge_label(&clipped, *current_px + vec2(12.0, -18.0), &label, pal);
            }
            ActiveDrag::NodeVertex {
                key,
                current_pos_mm,
                dragging: true,
                ..
            } => {
                if let Some(part) = self.scene.parts.iter().find(|p| p.id == key.part_id) {
                    if let Some(contour) = part.contours.get(key.contour_index) {
                        let mut preview_segs = contour.segments.clone();
                        let n = preview_segs.len();
                        if key.is_arc_mid {
                            if let Some(seg) = preview_segs.get_mut(key.segment_index) {
                                let p0 = seg.start();
                                let p1 = seg.end();
                                if let Some(arc) = arc_through_three_pts(p0, *current_pos_mm, p1) {
                                    *seg = arc;
                                }
                            }
                        } else {
                            if key.segment_index < n {
                                match &mut preview_segs[key.segment_index] {
                                    CanvasSegment::Line { p0, .. } => *p0 = *current_pos_mm,
                                    CanvasSegment::Arc { p0, .. } => *p0 = *current_pos_mm,
                                }
                            }
                            if contour.closed && n > 0 {
                                let prev_idx = (key.segment_index + n - 1) % n;
                                match &mut preview_segs[prev_idx] {
                                    CanvasSegment::Line { p1, .. } => *p1 = *current_pos_mm,
                                    CanvasSegment::Arc { p1, .. } => *p1 = *current_pos_mm,
                                }
                            } else if key.segment_index > 0 && key.segment_index <= n {
                                match &mut preview_segs[key.segment_index - 1] {
                                    CanvasSegment::Line { p1, .. } => *p1 = *current_pos_mm,
                                    CanvasSegment::Arc { p1, .. } => *p1 = *current_pos_mm,
                                }
                            }
                        }
                        let mut pts = Vec::new();
                        for seg in &preview_segs {
                            seg.flatten_into(0.1, &mut pts);
                        }
                        if pts.len() >= 2 {
                            let spts: Vec<Pos2> = pts.into_iter().map(to_screen).collect();
                            if contour.closed {
                                clipped.add(Shape::closed_line(spts, ghost_stroke));
                            } else {
                                clipped.add(Shape::line(spts, ghost_stroke));
                            }
                        }
                    }
                }
            }
            ActiveDrag::NodeVertex {
                dragging: false, ..
            } => {}
        }
    }

    fn draw_node_handles(&self, painter: &Painter, rect: Rect) {
        let clipped = painter.with_clip_rect(rect);
        let pal = &self.theme.palette;
        let accent = pal.selected.to_color32();
        let marker = pal.marker.to_color32();
        let fill_bg = pal.background.to_color32();
        let stroke = Stroke::new(1.2, accent);
        let mid_stroke = Stroke::new(1.2, marker);

        for part in &self.scene.parts {
            if !part.selected {
                continue;
            }
            for (ci, contour) in part.contours.iter().enumerate() {
                for (si, seg) in contour.segments.iter().enumerate() {
                    let s = self.camera.world_to_screen(seg.start());
                    let p = pos2(rect.min.x + s[0] as f32, rect.min.y + s[1] as f32);
                    let key = NodeHandleKey {
                        part_id: part.id,
                        contour_index: ci,
                        segment_index: si,
                        is_arc_mid: false,
                    };
                    let hov = self.hovered_node == Some(key);
                    let hr = Rect::from_center_size(p, Vec2::splat(NODE_HANDLE_SIZE_PX));
                    clipped.rect_filled(hr, 0.0, if hov { accent } else { fill_bg });
                    clipped.rect_stroke(hr, 0.0, stroke, StrokeKind::Middle);

                    if matches!(seg, CanvasSegment::Arc { .. }) {
                        let ms = self.camera.world_to_screen(seg.point_at(0.5));
                        let mp = pos2(rect.min.x + ms[0] as f32, rect.min.y + ms[1] as f32);
                        let mkey = NodeHandleKey {
                            part_id: part.id,
                            contour_index: ci,
                            segment_index: si,
                            is_arc_mid: true,
                        };
                        let mhov = self.hovered_node == Some(mkey);
                        let r = 4.0_f32;
                        let diamond = vec![
                            pos2(mp.x, mp.y - r),
                            pos2(mp.x + r, mp.y),
                            pos2(mp.x, mp.y + r),
                            pos2(mp.x - r, mp.y),
                        ];
                        clipped.add(Shape::convex_polygon(
                            diamond,
                            if mhov { marker } else { fill_bg },
                            mid_stroke,
                        ));
                    }
                }
                if !contour.closed {
                    if let Some(last) = contour.segments.last() {
                        let s = self.camera.world_to_screen(last.end());
                        let p = pos2(rect.min.x + s[0] as f32, rect.min.y + s[1] as f32);
                        let key = NodeHandleKey {
                            part_id: part.id,
                            contour_index: ci,
                            segment_index: contour.segments.len(),
                            is_arc_mid: false,
                        };
                        let hov = self.hovered_node == Some(key);
                        let hr = Rect::from_center_size(p, Vec2::splat(NODE_HANDLE_SIZE_PX));
                        clipped.rect_filled(hr, 0.0, if hov { accent } else { fill_bg });
                        clipped.rect_stroke(hr, 0.0, stroke, StrokeKind::Middle);
                    }
                }
            }
        }
    }

    fn draw_snap_markers_overlay(&self, ctx: &egui::Context, rect: Rect) {
        if self.scene.live.snap_markers.is_empty() && self.drag_snap_marker.is_none() {
            return;
        }
        let painter = ctx
            .layer_painter(egui::LayerId::new(
                egui::Order::Background,
                egui::Id::unique("rslaser_canvas_snap_overlay"),
            ))
            .with_clip_rect(rect);
        let m_color = self.theme.palette.marker.to_color32();
        let m_stroke = Stroke::new(1.5, m_color);
        let mut shapes = Vec::with_capacity(self.scene.live.snap_markers.len() * 3 + 3);
        for (i, &mp) in self.scene.live.snap_markers.iter().enumerate() {
            let s = self.camera.world_to_screen(mp);
            let center = pos2(rect.min.x + s[0] as f32, rect.min.y + s[1] as f32);
            let kind = self
                .scene
                .live
                .snap_marker_kinds
                .get(i)
                .copied()
                .unwrap_or(SnapKind::End);
            push_snap_marker(&mut shapes, center, kind, m_stroke, m_color);
        }
        if let Some(hit) = self.drag_snap_marker {
            let s = self.camera.world_to_screen(hit.point);
            let center = pos2(rect.min.x + s[0] as f32, rect.min.y + s[1] as f32);
            push_snap_marker(&mut shapes, center, hit.kind, m_stroke, m_color);
        }
        painter.extend(shapes);
    }

    fn show_shortcut_overlay(&self, ui: &Ui, rect: Rect) {
        let pal = self.theme.palette;
        let bg = pal.background.with_alpha(235).to_color32();
        let fg = pal.cut.to_color32();
        let border = pal.table.to_color32();
        let pos = pos2(
            (rect.max.x - 240.0).max(rect.min.x + 8.0),
            rect.min.y + 26.0,
        );
        egui::Area::new(egui::Id::unique("rslaser_canvas_shortcuts"))
            .fixed_pos(pos)
            .order(egui::Order::Background)
            .show(ui.ctx(), |ui| {
                egui::Frame::new()
                    .fill(bg)
                    .stroke(Stroke::new(1.0, border))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.label(egui::RichText::new("Canvas Shortcuts").strong().color(fg));
                        for (k, desc) in [
                            ("V", "Toggle rapids / travel"),
                            ("N", "Toggle order numbers"),
                            ("L", "Toggle leads"),
                            ("K", "Toggle kerf"),
                            ("J", "Toggle micro-joints"),
                            ("S", "Toggle start points"),
                            ("P", "Toggle pierce points"),
                            ("H", "Fit drawing"),
                            ("?", "Toggle this legend"),
                            ("a / l / c", "Polyline arc / line / close"),
                            ("+ / -", "Polygon / Star sides (3..64)"),
                            ("Backspace", "Undo last vertex"),
                            ("Enter", "Finish open contour"),
                            ("Esc", "Cancel active tool"),
                            ("PgDn/PgUp", "Cycle parts"),
                        ] {
                            ui.label(
                                egui::RichText::new(format!("{k:>9}  {desc}"))
                                    .monospace()
                                    .small()
                                    .color(fg),
                            );
                        }
                    });
            });
    }

    fn show_hud(&mut self, ui: &mut Ui, rect: Rect) {
        let inset = if self.scene.options.show_rulers {
            RULER_MIN_PX + 4.0
        } else {
            8.0
        };
        let max_w = (rect.width() - inset - 8.0).max(80.0);
        let hud_pos = pos2(rect.min.x + inset, rect.min.y + inset);
        let pal = self.theme.palette;
        let bg = pal.background.with_alpha(230).to_color32();
        let border = pal.table.to_color32();
        let fg = pal.cut.to_color32();

        egui::Area::new(egui::Id::unique("rslaser_canvas_hud"))
            .fixed_pos(hud_pos)
            .order(egui::Order::Background)
            .show(ui.ctx(), |ui| {
                egui::Frame::new()
                    .fill(bg)
                    .stroke(Stroke::new(1.0, border))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(egui::Margin::symmetric(8, 2))
                    .show(ui, |ui| {
                        ui.set_max_width(max_w);
                        ui.allocate_ui_with_layout(
                            vec2(max_w.min(ui.available_width()), 24.0),
                            egui::Layout::left_to_right(egui::Align::Center),
                            |ui| {
                                ui.spacing_mut().item_spacing = vec2(6.0, 0.0);
                                let arrow = if self.hud_collapsed { ">" } else { "<" };
                                if ui.small_button(arrow).clicked() {
                                    self.hud_collapsed = !self.hud_collapsed;
                                }
                                if !self.hud_collapsed {
                                    let mut tp = self.scene.options.show_toolpath;
                                    if ui
                                        .checkbox(
                                            &mut tp,
                                            egui::RichText::new("Toolpath").small().color(fg),
                                        )
                                        .changed()
                                    {
                                        self.scene.options.show_toolpath = tp;
                                        self.scene.mark_static_dirty();
                                    }
                                    if self.scene.options.show_toolpath
                                        && ui.small_button("Legend").clicked()
                                    {
                                        let cur = self.legend_wanted(rect.height());
                                        self.legend_choice = Some(!cur);
                                    }
                                    if ui.small_button("Fit drawing").clicked() {
                                        self.fit_drawing(inset as f64);
                                    }
                                    if ui.small_button("Fit table").clicked() {
                                        self.fit_table(inset as f64);
                                    }
                                    let zoom_pct = (self.camera.scale * 100.0).max(1.0);
                                    ui.label(
                                        egui::RichText::new(format!("{zoom_pct:.0}%"))
                                            .monospace()
                                            .small()
                                            .color(fg),
                                    );
                                    if ui
                                        .selectable_label(
                                            self.tools.snap_enabled,
                                            egui::RichText::new("Snap").small().color(fg),
                                        )
                                        .clicked()
                                    {
                                        self.tools.snap_enabled = !self.tools.snap_enabled;
                                    }
                                    if ui
                                        .selectable_label(
                                            self.scene.options.show_grid,
                                            egui::RichText::new("Grid").small().color(fg),
                                        )
                                        .clicked()
                                    {
                                        self.scene.options.show_grid =
                                            !self.scene.options.show_grid;
                                        self.scene.mark_static_dirty();
                                    }
                                }
                                let status = match self.plan_state {
                                    PlanState::Idle | PlanState::Ready => "",
                                    PlanState::Planning => "Computing toolpath…",
                                    PlanState::Failed => "Toolpath failed",
                                };
                                if !status.is_empty() {
                                    ui.label(egui::RichText::new(status).small().color(fg));
                                }
                            },
                        );

                        let auto_area_ok = rect.height() >= HUD_LEGEND_AUTO_H
                            && (max_w * 48.0) <= rect.width() * rect.height() * HUD_AREA_SHARE;
                        let show_legend = !self.hud_collapsed
                            && self.scene.options.show_toolpath
                            && match self.legend_choice {
                                Some(v) => v,
                                None => auto_area_ok,
                            };
                        if show_legend {
                            ui.horizontal_wrapped(|ui| {
                                let entries = [
                                    (LegendEntry::Role(ToolpathRole::LeadIn), "Lead-in"),
                                    (LegendEntry::Pierce, "Pierce"),
                                    (LegendEntry::Role(ToolpathRole::LeadOut), "Lead-out"),
                                    (LegendEntry::Role(ToolpathRole::Kerf), "Kerf"),
                                    (LegendEntry::Role(ToolpathRole::Gap), "Gap"),
                                    (LegendEntry::Role(ToolpathRole::Rapid), "Rapid"),
                                ];
                                for (entry, label) in entries {
                                    let (sw_rect, _) =
                                        ui.allocate_exact_size(vec2(24.0, 12.0), Sense::hover());
                                    draw_legend_swatch(ui.painter(), sw_rect, entry, &pal);
                                    ui.label(egui::RichText::new(label).small().color(fg));
                                }
                            });
                        }
                    });
            });
    }
}

/// `egui::Widget` wrapper over [`CadCanvasState`] for ergonomic `ui.add(...)` usage.
pub struct CadCanvasWidget<'a> {
    state: &'a mut CadCanvasState,
    desired_size: Option<Vec2>,
}

impl<'a> CadCanvasWidget<'a> {
    pub fn new(state: &'a mut CadCanvasState) -> Self {
        Self {
            state,
            desired_size: None,
        }
    }

    pub fn desired_size(mut self, size: Vec2) -> Self {
        self.desired_size = Some(size);
        self
    }
}

impl egui::Widget for CadCanvasWidget<'_> {
    fn ui(self, ui: &mut Ui) -> Response {
        self.state.show(ui, self.desired_size)
    }
}

fn handle_world_position(handle: TransformHandle, bb: [f64; 4]) -> [f64; 2] {
    let mx = 0.5 * (bb[0] + bb[2]);
    let my = 0.5 * (bb[1] + bb[3]);
    match handle {
        TransformHandle::NW => [bb[0], bb[3]],
        TransformHandle::N | TransformHandle::Rotate => [mx, bb[3]],
        TransformHandle::NE => [bb[2], bb[3]],
        TransformHandle::E => [bb[2], my],
        TransformHandle::SE => [bb[2], bb[1]],
        TransformHandle::S => [mx, bb[1]],
        TransformHandle::SW => [bb[0], bb[1]],
        TransformHandle::W => [bb[0], my],
    }
}

fn handle_screen_positions(
    bb: [f64; 4],
    cam: &Camera2D,
    rect: Rect,
) -> [(TransformHandle, Pos2); 9] {
    let to_px = |w: [f64; 2]| -> Pos2 {
        let s = cam.world_to_screen(w);
        pos2(rect.min.x + s[0] as f32, rect.min.y + s[1] as f32)
    };
    let o = HANDLE_OFFSET_PX;
    let nw = to_px(handle_world_position(TransformHandle::NW, bb)) + vec2(-o, -o);
    let n_edge = to_px(handle_world_position(TransformHandle::N, bb));
    let n = n_edge + vec2(0.0, -o);
    let ne = to_px(handle_world_position(TransformHandle::NE, bb)) + vec2(o, -o);
    let e = to_px(handle_world_position(TransformHandle::E, bb)) + vec2(o, 0.0);
    let se = to_px(handle_world_position(TransformHandle::SE, bb)) + vec2(o, o);
    let s = to_px(handle_world_position(TransformHandle::S, bb)) + vec2(0.0, o);
    let sw = to_px(handle_world_position(TransformHandle::SW, bb)) + vec2(-o, o);
    let w = to_px(handle_world_position(TransformHandle::W, bb)) + vec2(-o, 0.0);
    [
        (TransformHandle::NW, nw),
        (TransformHandle::N, n),
        (TransformHandle::NE, ne),
        (TransformHandle::E, e),
        (TransformHandle::SE, se),
        (TransformHandle::S, s),
        (TransformHandle::SW, sw),
        (TransformHandle::W, w),
        (
            TransformHandle::Rotate,
            pos2(n_edge.x, n_edge.y - ROTATE_STEM_PX),
        ),
    ]
}

fn handle_anchor_mm(handle: TransformHandle, bb: [f64; 4], around_center: bool) -> [f64; 2] {
    let mx = 0.5 * (bb[0] + bb[2]);
    let my = 0.5 * (bb[1] + bb[3]);
    if around_center {
        return [mx, my];
    }
    match handle {
        TransformHandle::NW => [bb[2], bb[1]],
        TransformHandle::N => [mx, bb[1]],
        TransformHandle::NE => [bb[0], bb[1]],
        TransformHandle::E => [bb[0], my],
        TransformHandle::SE => [bb[0], bb[3]],
        TransformHandle::S => [mx, bb[3]],
        TransformHandle::SW => [bb[2], bb[3]],
        TransformHandle::W => [bb[2], my],
        TransformHandle::Rotate => [mx, my],
    }
}

fn compute_scale_from_handle(
    handle: TransformHandle,
    orig_bbox: [f64; 4],
    anchor: [f64; 2],
    cursor_world: [f64; 2],
    shift_lock_aspect: bool,
) -> (f64, f64) {
    let hp = handle_world_position(handle, orig_bbox);
    let ref_dx = hp[0] - anchor[0];
    let ref_dy = hp[1] - anchor[1];
    let uses_x = matches!(
        handle,
        TransformHandle::NW
            | TransformHandle::W
            | TransformHandle::SW
            | TransformHandle::NE
            | TransformHandle::E
            | TransformHandle::SE
    );
    let uses_y = matches!(
        handle,
        TransformHandle::NW
            | TransformHandle::N
            | TransformHandle::NE
            | TransformHandle::SW
            | TransformHandle::S
            | TransformHandle::SE
    );
    let mut sx = if uses_x && ref_dx.abs() > 1e-6 {
        (cursor_world[0] - anchor[0]) / ref_dx
    } else {
        1.0
    };
    let mut sy = if uses_y && ref_dy.abs() > 1e-6 {
        (cursor_world[1] - anchor[1]) / ref_dy
    } else {
        1.0
    };
    if shift_lock_aspect && uses_x && uses_y {
        let mag = sx.abs().max(sy.abs()).max(1e-3);
        sx = mag * if sx < 0.0 { -1.0 } else { 1.0 };
        sy = mag * if sy < 0.0 { -1.0 } else { 1.0 };
    }
    if uses_x && sx.abs() < 1e-3 {
        sx = if sx < 0.0 { -1e-3 } else { 1e-3 };
    }
    if uses_y && sy.abs() < 1e-3 {
        sy = if sy < 0.0 { -1e-3 } else { 1e-3 };
    }
    (sx, sy)
}

fn normalize_angle_rad(mut a: f64) -> f64 {
    while a <= -PI {
        a += std::f64::consts::TAU;
    }
    while a > PI {
        a -= std::f64::consts::TAU;
    }
    a
}

fn arc_through_three_pts(p0: [f64; 2], pmid: [f64; 2], p1: [f64; 2]) -> Option<CanvasSegment> {
    let d =
        2.0 * (p0[0] * (pmid[1] - p1[1]) + pmid[0] * (p1[1] - p0[1]) + p1[0] * (p0[1] - pmid[1]));
    if d.abs() < 1e-9 {
        return Some(CanvasSegment::line(p0, p1));
    }
    let a2 = p0[0] * p0[0] + p0[1] * p0[1];
    let b2 = pmid[0] * pmid[0] + pmid[1] * pmid[1];
    let c2 = p1[0] * p1[0] + p1[1] * p1[1];
    let cx = (a2 * (pmid[1] - p1[1]) + b2 * (p1[1] - p0[1]) + c2 * (p0[1] - pmid[1])) / d;
    let cy = (a2 * (p1[0] - pmid[0]) + b2 * (p0[0] - p1[0]) + c2 * (pmid[0] - p0[0])) / d;
    let cross = (pmid[0] - p0[0]) * (p1[1] - p0[1]) - (pmid[1] - p0[1]) * (p1[0] - p0[0]);
    Some(CanvasSegment::arc(p0, p1, [cx, cy], cross >= 0.0))
}

fn contrasting_fg(bg: Rgba) -> Color32 {
    let lum = 0.2126 * (bg.r as f32) + 0.7152 * (bg.g as f32) + 0.0722 * (bg.b as f32);
    if lum > 135.0 {
        Color32::from_rgb(16, 18, 22)
    } else {
        Color32::from_rgb(245, 247, 250)
    }
}

fn draw_badge_label(painter: &Painter, pos: Pos2, label: &str, pal: &crate::colors::CanvasPalette) {
    let bg = pal.background.with_alpha(230).to_color32();
    let fg = pal.cut.to_color32();
    let border = pal.preview.to_color32();
    let galley = painter.layout_no_wrap(label.to_string(), FontId::monospace(11.0), fg);
    let box_rect = Rect::from_min_size(pos, galley.size() + vec2(10.0, 6.0));
    painter.rect(
        box_rect,
        CornerRadius::same(4),
        bg,
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );
    painter.galley(box_rect.min + vec2(5.0, 3.0), galley, fg);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartCycleStep {
    First,
    Last,
    Delta(isize),
}

#[derive(Debug, Clone, Copy)]
enum LegendEntry {
    Role(ToolpathRole),
    Pierce,
}

fn draw_legend_swatch(
    painter: &Painter,
    rect: Rect,
    entry: LegendEntry,
    pal: &crate::colors::CanvasPalette,
) {
    let y = rect.center().y;
    match entry {
        LegendEntry::Pierce => {
            painter.circle_stroke(
                rect.center(),
                PIERCE_RING_RADIUS_PX as f32,
                Stroke::new(PIERCE_RING_WIDTH_PX as f32, pal.pierce.to_color32()),
            );
        }
        LegendEntry::Role(role) => {
            let col = role.color(pal);
            if role == ToolpathRole::Kerf {
                painter.line_segment(
                    [pos2(rect.min.x + 2.0, y), pos2(rect.max.x - 2.0, y)],
                    Stroke::new(6.0, col.with_alpha(80).to_color32()),
                );
            }
            let st = Stroke::new(role.width_px(), col.to_color32());
            let mut x = rect.min.x + 1.0;
            let end_x = rect.max.x - 1.0;
            let pat = role.pattern().dash_array(role.width_px());
            if pat.is_empty() {
                painter.line_segment([pos2(x, y), pos2(end_x, y)], st);
            } else {
                let mut idx = 0_usize;
                while x < end_x {
                    let nx = (x + pat[idx % pat.len()]).min(end_x);
                    if (idx & 1) == 0 {
                        painter.line_segment([pos2(x, y), pos2(nx, y)], st);
                    }
                    x = nx;
                    idx += 1;
                }
            }
        }
    }
}

fn draw_selection_band(painter: &Painter, band: &SelectionBandState) {
    let color: Rgba = if band.crossing {
        SELECTION_CROSSING_COLOR
    } else {
        SELECTION_WINDOW_COLOR
    };
    let r = band.rect();
    painter.rect_filled(r, 0.0, color.with_alpha(40).to_color32());
    let stroke = Stroke::new(1.0, color.to_color32());
    if band.crossing {
        let pts = [
            r.left_top(),
            r.right_top(),
            r.right_bottom(),
            r.left_bottom(),
        ];
        for i in 0..4 {
            let a = pts[i];
            let b = pts[(i + 1) % 4];
            let dx = b.x - a.x;
            let dy = b.y - a.y;
            let len = (dx * dx + dy * dy).sqrt();
            if len < 1e-3 {
                continue;
            }
            let ux = dx / len;
            let uy = dy / len;
            let mut d = 0.0_f32;
            let mut on = true;
            while d < len {
                let step = if on { 5.0_f32 } else { 3.0_f32 };
                let nd = (d + step).min(len);
                if on {
                    painter.line_segment(
                        [
                            pos2(a.x + ux * d, a.y + uy * d),
                            pos2(a.x + ux * nd, a.y + uy * nd),
                        ],
                        stroke,
                    );
                }
                d = nd;
                on = !on;
            }
        }
    } else {
        painter.rect_stroke(r, 0.0, stroke, StrokeKind::Inside);
    }
}

/// Top & left adaptive metric/imperial screen-space rulers matching `canvas.py::_draw_rulers`.
pub fn draw_rulers(
    painter: &Painter,
    rect: Rect,
    cam: &Camera2D,
    scene: &CanvasScene,
    theme: &ResolvedTheme,
) {
    let r = RULER_MIN_PX;
    let pal = &theme.palette;
    let bg = pal.background.with_alpha(210).to_color32();
    let fg = pal.ruler.to_color32();
    let stroke = Stroke::new(1.0, fg);
    let font = FontId::proportional(10.0);

    let ticks = compute_ruler_ticks(cam, scene.options.length_unit, 56.0);
    let px_minor = ticks.minor_mm * cam.scale;

    let mut shapes = Vec::with_capacity(ticks.x_ticks.len() + ticks.y_ticks.len() + 16);
    shapes.push(Shape::rect_filled(
        Rect::from_min_max(rect.min, pos2(rect.max.x, rect.min.y + r)),
        0.0,
        bg,
    ));
    shapes.push(Shape::rect_filled(
        Rect::from_min_max(rect.min, pos2(rect.min.x + r, rect.max.y)),
        0.0,
        bg,
    ));
    shapes.push(Shape::line_segment(
        [
            pos2(rect.min.x + r, rect.min.y + r),
            pos2(rect.max.x, rect.min.y + r),
        ],
        stroke,
    ));
    shapes.push(Shape::line_segment(
        [
            pos2(rect.min.x + r, rect.min.y + r),
            pos2(rect.min.x + r, rect.max.y),
        ],
        stroke,
    ));

    painter.ctx().fonts_mut(|fonts| {
        for (sx, label) in &ticks.x_ticks {
            let x = rect.min.x + *sx as f32;
            if px_minor >= 4.0 {
                for i in 1..ticks.subdivisions {
                    let mx = x + (i as f32) * (px_minor as f32);
                    if mx >= rect.min.x + r && mx <= rect.max.x {
                        shapes.push(Shape::line_segment(
                            [pos2(mx, rect.min.y + r - 4.0), pos2(mx, rect.min.y + r)],
                            stroke,
                        ));
                    }
                }
            }
            if x >= rect.min.x + r && x <= rect.max.x {
                shapes.push(Shape::line_segment(
                    [pos2(x, rect.min.y), pos2(x, rect.min.y + r)],
                    stroke,
                ));
                shapes.push(Shape::text(
                    fonts,
                    pos2(x + 2.0, rect.min.y + r - 3.0),
                    Align2::LEFT_BOTTOM,
                    label.clone(),
                    font.clone(),
                    fg,
                ));
            }
        }
        for (sy, label) in &ticks.y_ticks {
            let y = rect.min.y + *sy as f32;
            if px_minor >= 4.0 {
                for i in 1..ticks.subdivisions {
                    let my = y - (i as f32) * (px_minor as f32);
                    if my >= rect.min.y + r && my <= rect.max.y {
                        shapes.push(Shape::line_segment(
                            [pos2(rect.min.x + r - 4.0, my), pos2(rect.min.x + r, my)],
                            stroke,
                        ));
                    }
                }
            }
            if y >= rect.min.y + r && y <= rect.max.y {
                shapes.push(Shape::line_segment(
                    [pos2(rect.min.x, y), pos2(rect.min.x + r, y)],
                    stroke,
                ));
                let galley = fonts.layout_no_wrap(label.clone(), font.clone(), fg);
                let mut ts =
                    egui::epaint::TextShape::new(pos2(rect.min.x + 2.0, y - 2.0), galley, fg);
                ts.angle = -FRAC_PI_2;
                shapes.push(Shape::Text(ts));
            }
        }
        // Unit corner box
        shapes.push(Shape::rect_filled(
            Rect::from_min_size(rect.min, vec2(r, r)),
            0.0,
            bg,
        ));
        shapes.push(Shape::text(
            fonts,
            pos2(rect.min.x + r * 0.5, rect.min.y + r * 0.5),
            Align2::CENTER_CENTER,
            ticks.unit_suffix,
            font,
            fg,
        ));
    });

    painter.with_clip_rect(rect).extend(shapes);
}

/// Collect deduplicated tool and canvas shortcut key actions for the current frame.
/// Skips `Ctrl`/`Cmd`/`Alt` chords so global shortcuts (`Ctrl+C`, `Ctrl+S`, etc.) pass through.
fn collect_key_actions(input: &egui::InputState, no_chord: bool) -> Vec<ToolKey> {
    let mut actions = Vec::new();
    let mut seen_chars: Vec<char> = Vec::new();

    if no_chord {
        for ev in &input.raw.events {
            if let egui::Event::Text(text) = ev {
                for raw_ch in text.chars() {
                    let ch = match raw_ch {
                        '=' | '+' => '+',
                        '-' => '-',
                        '?' => '?',
                        c => c.to_ascii_lowercase(),
                    };
                    if !seen_chars.contains(&ch) {
                        seen_chars.push(ch);
                        actions.push(ToolKey::Char(ch));
                    }
                }
            }
        }
    }

    for ev in &input.raw.events {
        let egui::Event::Key {
            key,
            pressed: true,
            repeat: false,
            modifiers,
            ..
        } = ev
        else {
            continue;
        };
        if modifiers.ctrl || modifiers.command || modifiers.alt {
            continue;
        }
        match key {
            Key::Escape => actions.push(ToolKey::Escape),
            Key::Enter => actions.push(ToolKey::Return),
            Key::Backspace => actions.push(ToolKey::Backspace),
            Key::Delete => actions.push(ToolKey::Delete),
            Key::A
            | Key::L
            | Key::C
            | Key::V
            | Key::N
            | Key::K
            | Key::J
            | Key::S
            | Key::P
            | Key::H
            | Key::Plus
            | Key::Equals
            | Key::Minus
            | Key::Slash
                if no_chord =>
            {
                let ch = match key {
                    Key::A => 'a',
                    Key::L => 'l',
                    Key::C => 'c',
                    Key::V => 'v',
                    Key::N => 'n',
                    Key::K => 'k',
                    Key::J => 'j',
                    Key::S => 's',
                    Key::P => 'p',
                    Key::H => 'h',
                    Key::Plus | Key::Equals => '+',
                    Key::Minus => '-',
                    Key::Slash if modifiers.shift => '?',
                    _ => continue,
                };
                if !seen_chars.contains(&ch) {
                    seen_chars.push(ch);
                    actions.push(ToolKey::Char(ch));
                }
            }
            _ => {}
        }
    }

    actions
}
