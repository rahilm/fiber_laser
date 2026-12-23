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

use crate::backends::immediate::ImmediatePainterBackend;
use crate::backends::tinyskia_cached::TinySkiaCachedBackend;
use crate::backends::wgpu_instanced::{
    SegmentInstance, WgpuCanvasCallback, build_static_instances,
};
use crate::backends::{BackendKind, CanvasBackend};
use crate::camera::{Camera2D, FitMode, compute_ruler_ticks};
use crate::colors::{
    ResolvedTheme, Rgba, SELECTION_CROSSING_COLOR, SELECTION_WINDOW_COLOR, ThemeMode,
};
use crate::scene::{CanvasScene, PIERCE_RING_RADIUS_PX, PIERCE_RING_WIDTH_PX, ToolpathRole};
use crate::spatial::{DEFAULT_PICK_TOL_PX, SpatialIndex};
use crate::tools::{CanvasToolDriver, ToolButton, ToolKey, ToolMods, ToolOutput};
use egui::{
    Align2, Color32, CornerRadius, FontId, Key, Painter, PointerButton, Pos2, Rect, Response,
    Sense, Shape, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, Vec2, pos2, vec2,
};
use std::sync::Arc;

pub const RULER_MIN_PX: f32 = 18.0;
pub const HUD_LEGEND_AUTO_H: f32 = 700.0;
pub const HUD_AREA_SHARE: f32 = 0.12;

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
    pub last_a11y_announcement: String,
    pub immediate: ImmediatePainterBackend,
    pub tinyskia: TinySkiaCachedBackend,
    tinyskia_tex: Option<TextureHandle>,
    tinyskia_tex_gen: u64,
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
            last_a11y_announcement: String::new(),
            immediate: ImmediatePainterBackend::new(),
            tinyskia: TinySkiaCachedBackend::new(),
            tinyskia_tex: None,
            tinyskia_tex_gen: 0,
            wgpu_static_cache: None,
            last_active_backend: BackendKind::TinySkiaCached,
        }
    }

    pub fn set_theme(&mut self, mode: ThemeMode, colorblind_palette: bool) {
        self.theme = ResolvedTheme::new(mode, colorblind_palette);
        self.scene.live.apply_palette(&self.theme.palette);
        self.scene.mark_static_dirty();
        self.tinyskia.invalidate_static();
        self.wgpu_static_cache = None;
    }

    pub fn set_scene(&mut self, scene: CanvasScene) {
        self.scene = scene;
        self.spatial.ensure_built(&self.scene);
        self.fit_drawing(28.0);
        self.wgpu_static_cache = None;
        self.tinyskia.invalidate_static();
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
        self.handle_input(ui, rect, &response);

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
            self.immediate.paint(
                ui.ctx(),
                &painter,
                rect,
                &self.camera,
                &self.scene,
                &self.theme,
            );
            self.last_active_backend = BackendKind::Immediate;
        } else {
            self.paint_tinyskia_cached(ui.ctx(), &painter, rect);
            self.last_active_backend = BackendKind::TinySkiaCached;
        }

        // Screen-space overlays drawn crisp in egui on top of every backend.
        if self.scene.options.show_rulers {
            draw_rulers(&painter, rect, &self.camera, &self.scene, &self.theme);
        }
        if let Some(band) = &self.selection_band {
            draw_selection_band(&painter, band);
        }
        self.show_hud(ui, rect);

        // Accessible summary & hover tooltip (part name + layer number).
        let summary = self.a11y_summary();
        response
            .widget_info(|| egui::WidgetInfo::labeled(egui::Role::Canvas, true, summary.clone()));
        if self.tools.active.is_none() && self.selection_band.is_none() {
            if let Some(hover_pos) = response.hover_pos() {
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

        response
    }

    fn paint_tinyskia_cached(&mut self, ctx: &egui::Context, painter: &Painter, rect: Rect) {
        let prev_static = self.tinyskia.stats().static_rebuilds;
        let prev_under = self.tinyskia.stats().under_rebuilds;
        if self
            .tinyskia
            .render_cached(&self.camera, &self.scene, &self.theme)
            .is_ok()
        {
            let cur_stats = self.tinyskia.stats();
            let changed = self.tinyskia_tex.is_none()
                || self.tinyskia_tex_gen != self.scene.live_gen
                || cur_stats.static_rebuilds != prev_static
                || cur_stats.under_rebuilds != prev_under
                || cur_stats.cached_composites > 0;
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
        let key = self.scene.static_gen
            ^ (self.theme.mode as u64).rotate_left(16)
            ^ u64::from(self.theme.colorblind_palette).rotate_left(24);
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
        let bg = self.theme.palette.background.to_color32();
        painter.rect_filled(rect, 0.0, bg);
        let cb = WgpuCanvasCallback {
            upload_key: key,
            static_instances,
            live_instances: Vec::new(),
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

        // Keyboard part navigation when canvas is focused or no text field holds focus.
        let want_nav = response.has_focus() || !ui.ctx().egui_wants_keyboard_input();
        if want_nav {
            if self.tools.active.is_some() {
                if input.key_pressed(Key::Escape) {
                    self.tools.handle_key(ToolKey::Escape);
                    self.tools.sync_preview(&mut self.scene.live);
                    self.scene.mark_live_dirty();
                } else if input.key_pressed(Key::Enter) {
                    if let (_, Some(out)) = self.tools.handle_key(ToolKey::Return) {
                        self.last_tool_output = Some(out);
                    }
                    self.tools.sync_preview(&mut self.scene.live);
                    self.scene.mark_live_dirty();
                } else if input.key_pressed(Key::Backspace) {
                    self.tools.handle_key(ToolKey::Backspace);
                    self.tools.sync_preview(&mut self.scene.live);
                    self.scene.mark_live_dirty();
                }
            } else {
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

        // Active CAD interaction tool routing.
        if self.tools.active.is_some() {
            if let Some(pos) = response.hover_pos() {
                let local = [(pos.x - rect.min.x) as f64, (pos.y - rect.min.y) as f64];
                let w = self.camera.screen_to_world(local);
                self.tools.handle_move(
                    &self.scene,
                    &self.spatial,
                    w,
                    self.camera.mm_per_px(),
                    mods,
                );
                self.tools.sync_preview(&mut self.scene.live);
                self.scene.mark_live_dirty();
            }
            if response.clicked_by(PointerButton::Primary) {
                if let Some(pos) = response.interact_pointer_pos() {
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
                        self.last_tool_output = Some(out);
                    }
                    self.tools.sync_preview(&mut self.scene.live);
                    self.scene.mark_live_dirty();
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
                        self.last_tool_output = Some(out);
                    }
                    self.tools.sync_preview(&mut self.scene.live);
                    self.scene.mark_live_dirty();
                }
            }
            return;
        }

        // Rubber-band Window vs Crossing drag selection.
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

        // Single-click pick selection.
        if response.clicked_by(PointerButton::Primary) {
            response.request_focus();
            if let Some(pos) = response.interact_pointer_pos() {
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
                        if !add {
                            self.select_parts(&[], false);
                        }
                    }
                    Some(h) => {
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
        }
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
            .order(egui::Order::Foreground)
            .show(ui.ctx(), |ui| {
                egui::Frame::new()
                    .fill(bg)
                    .stroke(Stroke::new(1.0, border))
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(egui::Margin::symmetric(8, 4))
                    .show(ui, |ui| {
                        ui.set_max_width(max_w);
                        ui.horizontal_wrapped(|ui| {
                            let arrow = if self.hud_collapsed { ">" } else { "<" };
                            if ui.small_button(arrow).clicked() {
                                self.hud_collapsed = !self.hud_collapsed;
                            }
                            if !self.hud_collapsed {
                                let mut tp = self.scene.options.show_toolpath;
                                if ui
                                    .checkbox(&mut tp, egui::RichText::new("Toolpath").color(fg))
                                    .changed()
                                {
                                    self.scene.options.show_toolpath = tp;
                                    self.scene.mark_static_dirty();
                                }
                                if ui.small_button("Legend").clicked() {
                                    let cur = self.legend_wanted(rect.height());
                                    self.legend_choice = Some(!cur);
                                }
                                if ui.small_button("Fit drawing").clicked() {
                                    self.fit_drawing(inset as f64);
                                }
                                if ui.small_button("Fit table").clicked() {
                                    self.fit_table(inset as f64);
                                }
                            }
                            let status = match self.plan_state {
                                PlanState::Idle | PlanState::Ready => "",
                                PlanState::Planning => "Computing toolpath…",
                                PlanState::Failed => "Toolpath failed",
                            };
                            if !status.is_empty() {
                                ui.label(egui::RichText::new(status).color(fg));
                            }
                        });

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
                shapes.push(Shape::text(
                    fonts,
                    pos2(rect.min.x + 2.0, y - 2.0),
                    Align2::LEFT_BOTTOM,
                    label.clone(),
                    font.clone(),
                    fg,
                ));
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
