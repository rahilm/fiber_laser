//! Backend A: Pure `egui::Painter` immediate-mode CAD rendering backend.
//!
//! Draws CAD contours, toolpath roles, zoom-invariant markers, raster textures, and
//! live overlays directly via `egui::Shape` tessellation every frame.

use crate::backends::{
    RenderStats, arrow_chevron_segments, is_tiny_contour, should_draw_kerf_band,
};
use crate::camera::{Camera2D, compute_ruler_ticks};
use crate::colors::{ResolvedTheme, Rgba};
use crate::scene::{
    ARROW_CHEVRON_PX, CanvasScene, CanvasSegment, HAIRLINE_PX, LEAD_GLYPH_MIN_PX, LinePattern,
    PIERCE_RING_RADIUS_PX, PIERCE_RING_WIDTH_PX, START_DOT_RADIUS_PX, ToolpathRole,
    bbox_intersects,
};
use crate::spatial::SnapKind;
use egui::{
    Align2, Color32, ColorImage, FontId, Painter, Pos2, Rect, Shape, Stroke, TextureHandle,
    TextureOptions, Vec2, pos2,
};
use indexmap::IndexMap;
use std::time::Instant;

#[derive(Default)]
pub struct ImmediatePainterBackend {
    stats: RenderStats,
    raster_textures: IndexMap<(u64, u32, bool), TextureHandle>,
}

impl ImmediatePainterBackend {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn stats(&self) -> RenderStats {
        self.stats
    }

    pub fn reset_stats(&mut self) {
        self.stats = RenderStats::default();
    }

    /// Paint the full CAD scene into `painter` clipped to `rect`.
    /// Returns shapes emitted and frame time in `self.stats`.
    pub fn paint(
        &mut self,
        ctx: &egui::Context,
        painter: &Painter,
        rect: Rect,
        cam: &Camera2D,
        scene: &CanvasScene,
        theme: &ResolvedTheme,
    ) {
        self.paint_inner(ctx, painter, rect, cam, scene, theme, true);
    }

    pub(crate) fn paint_with_snap_option(
        &mut self,
        ctx: &egui::Context,
        painter: &Painter,
        rect: Rect,
        cam: &Camera2D,
        scene: &CanvasScene,
        theme: &ResolvedTheme,
        draw_snap: bool,
    ) {
        self.paint_inner(ctx, painter, rect, cam, scene, theme, draw_snap);
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_inner(
        &mut self,
        ctx: &egui::Context,
        painter: &Painter,
        rect: Rect,
        cam: &Camera2D,
        scene: &CanvasScene,
        theme: &ResolvedTheme,
        draw_snap: bool,
    ) {
        let t0 = Instant::now();
        let origin = rect.min;
        let to_pos = |world: [f64; 2]| -> Pos2 {
            let s = cam.world_to_screen(world);
            pos2(origin.x + s[0] as f32, origin.y + s[1] as f32)
        };
        let mut shapes: Vec<Shape> = Vec::with_capacity(scene.parts.len().saturating_mul(2) + 64);
        let mut segments_drawn = 0_usize;
        let mut dots_lod = 0_usize;

        let pal = &theme.palette;
        // Background
        shapes.push(Shape::rect_filled(rect, 0.0, pal.background.to_color32()));

        // Dotted grid
        if scene.options.show_grid {
            let ticks = compute_ruler_ticks(cam, scene.options.length_unit, 56.0);
            let grid_color = pal.table.with_alpha(120).to_color32();
            let stroke = Stroke::new(1.0, grid_color);
            for (sx, _) in &ticks.x_ticks {
                let x = origin.x + *sx as f32;
                if x >= rect.min.x && x <= rect.max.x {
                    push_dashed_segment(
                        &mut shapes,
                        pos2(x, rect.min.y),
                        pos2(x, rect.max.y),
                        stroke,
                        LinePattern::Dot,
                    );
                }
            }
            for (sy, _) in &ticks.y_ticks {
                let y = origin.y + *sy as f32;
                if y >= rect.min.y && y <= rect.max.y {
                    push_dashed_segment(
                        &mut shapes,
                        pos2(rect.min.x, y),
                        pos2(rect.max.x, y),
                        stroke,
                        LinePattern::Dot,
                    );
                }
            }
        }

        // Table boundary (dashed) & XY origin axes (60 mm)
        let [tw, th] = scene.options.table_size_mm;
        let tb_pts = [
            to_pos([0.0, 0.0]),
            to_pos([tw, 0.0]),
            to_pos([tw, th]),
            to_pos([0.0, th]),
        ];
        let tb_stroke = Stroke::new(HAIRLINE_PX as f32, pal.table.to_color32());
        for i in 0..4 {
            push_dashed_segment(
                &mut shapes,
                tb_pts[i],
                tb_pts[(i + 1) % 4],
                tb_stroke,
                LinePattern::Dash,
            );
        }
        shapes.push(Shape::line_segment(
            [to_pos([0.0, 0.0]), to_pos([60.0, 0.0])],
            Stroke::new(HAIRLINE_PX as f32, pal.axis_x.to_color32()),
        ));
        shapes.push(Shape::line_segment(
            [to_pos([0.0, 0.0]), to_pos([0.0, 60.0])],
            Stroke::new(HAIRLINE_PX as f32, pal.axis_y.to_color32()),
        ));

        let vis = cam.visible_world_rect();
        let lod_active = scene.is_lod_active();

        // Raster engraving parts
        for part in &scene.parts {
            let Some(raster) = &part.raster else {
                continue;
            };
            if raster.width == 0 || raster.height == 0 {
                continue;
            }
            if !bbox_intersects(vis, raster.world_bbox()) {
                continue;
            }
            let base = theme.layer_color(part.layer);
            let col = if part.selected {
                base.lighter(160.0)
            } else {
                base
            };
            let smooth = raster.should_smooth(cam.scale);
            let key = (part.id, col.to_u32_rgb_key(), smooth);
            let tex = self.raster_textures.entry(key).or_insert_with(|| {
                let mut rgba = vec![0_u8; raster.width * raster.height * 4];
                for (i, &m) in raster.mask.iter().enumerate() {
                    if m > 0 {
                        let o = i * 4;
                        rgba[o] = col.r;
                        rgba[o + 1] = col.g;
                        rgba[o + 2] = col.b;
                        rgba[o + 3] = 255;
                    }
                }
                let img = ColorImage::from_rgba_unmultiplied([raster.width, raster.height], &rgba);
                let opts = if smooth {
                    TextureOptions::LINEAR
                } else {
                    TextureOptions::NEAREST
                };
                ctx.load_texture(format!("rslaser_raster_{}_{}", part.id, smooth), img, opts)
            });
            let [rx, ry, rw, rh] = raster.rect_mm;
            let p_min = to_pos([rx, ry + rh]);
            let p_max = to_pos([rx + rw, ry]);
            let dst = Rect::from_two_pos(p_min, p_max);
            shapes.push(Shape::image(
                tex.id(),
                dst,
                Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                Color32::WHITE,
            ));
        }

        // Static CAD contours
        for part in &scene.parts {
            if !bbox_intersects(vis, part.bbox) {
                continue;
            }
            for contour in &part.contours {
                if contour.segments.is_empty() || !bbox_intersects(vis, contour.bbox) {
                    continue;
                }
                let (color, width, pattern) = if part.selected {
                    (pal.selected, 1.5_f32, LinePattern::Dash)
                } else if scene.options.unclosed_red && !contour.closed {
                    (pal.unclosed, HAIRLINE_PX as f32, LinePattern::Solid)
                } else {
                    (
                        theme.layer_color(part.layer),
                        HAIRLINE_PX as f32,
                        LinePattern::Solid,
                    )
                };
                if is_tiny_contour(contour.bbox, cam.scale, lod_active) {
                    let mid = [
                        0.5 * (contour.bbox[0] + contour.bbox[2]),
                        0.5 * (contour.bbox[1] + contour.bbox[3]),
                    ];
                    let sp = to_pos(mid);
                    shapes.push(Shape::rect_filled(
                        Rect::from_center_size(sp, Vec2::splat(1.0)),
                        0.0,
                        color.to_color32(),
                    ));
                    dots_lod += 1;
                    continue;
                }
                let stroke = Stroke::new(width, color.to_color32());
                let pts = contour.flatten(0.05);
                if pts.len() >= 2 {
                    let spts: Vec<Pos2> = pts.into_iter().map(to_pos).collect();
                    segments_drawn += spts.len() - 1;
                    push_polyline(
                        &mut shapes,
                        &spts,
                        contour.closed && pattern == LinePattern::Solid,
                        stroke,
                        pattern,
                    );
                } else if let Some(&p0) = pts.first() {
                    let sp = to_pos(p0);
                    shapes.push(Shape::circle_filled(sp, 1.5, color.to_color32()));
                    segments_drawn += 1;
                }
            }
        }

        // Bounding boxes (omitted above LOD_CONTOURS)
        if !lod_active && scene.options.show_bbox {
            let stroke = Stroke::new(HAIRLINE_PX as f32, pal.bbox.to_color32());
            for part in &scene.parts {
                if part.contours.is_empty() || !bbox_intersects(vis, part.bbox) {
                    continue;
                }
                let bb = part.bbox;
                let pts = [
                    to_pos([bb[0], bb[1]]),
                    to_pos([bb[2], bb[1]]),
                    to_pos([bb[2], bb[3]]),
                    to_pos([bb[0], bb[3]]),
                ];
                for i in 0..4 {
                    push_dashed_segment(
                        &mut shapes,
                        pts[i],
                        pts[(i + 1) % 4],
                        stroke,
                        LinePattern::Dot,
                    );
                }
            }
        }

        // Planned toolpath overlay (7 roles)
        if !scene.toolpath.segments.is_empty() {
            let show_tp = scene.options.show_toolpath;
            let show_rapid = show_tp && scene.options.show_move_path;
            for role in ToolpathRole::ALL_ORDERED {
                let visible = match role {
                    ToolpathRole::Rapid => show_rapid,
                    ToolpathRole::Cut => true,
                    ToolpathRole::BadLead => scene.options.show_leads,
                    ToolpathRole::Kerf => show_tp && scene.options.show_kerf,
                    ToolpathRole::Gap => show_tp && scene.options.show_microjoints,
                    ToolpathRole::LeadOut | ToolpathRole::LeadIn => {
                        show_tp && scene.options.show_leads
                    }
                };
                if !visible {
                    continue;
                }
                let color = role.color(pal);
                let stroke = Stroke::new(role.width_px(), color.to_color32());
                let pattern = role.pattern();
                for ts in &scene.toolpath.segments {
                    if ts.role != role {
                        continue;
                    }
                    if !bbox_intersects(vis, ts.seg.bbox()) {
                        continue;
                    }
                    let mut pts = Vec::with_capacity(8);
                    ts.seg.flatten_into(0.05, &mut pts);
                    if pts.len() < 2 {
                        continue;
                    }
                    let spts: Vec<Pos2> = pts.into_iter().map(to_pos).collect();
                    if role == ToolpathRole::Kerf && should_draw_kerf_band(ts.kerf_mm, cam.scale) {
                        let band_w = (2.0 * ts.kerf_mm * cam.scale) as f32;
                        let band_stroke = Stroke::new(band_w, color.with_alpha(80).to_color32());
                        push_polyline(&mut shapes, &spts, false, band_stroke, LinePattern::Solid);
                    }
                    segments_drawn += spts.len() - 1;
                    push_polyline(&mut shapes, &spts, false, stroke, pattern);
                }
            }
        }

        // Per-contour markers (omitted above LOD_CONTOURS)
        if !lod_active {
            if !scene.toolpath.marks.is_empty() && scene.options.show_toolpath {
                for mk in &scene.toolpath.marks {
                    let s_start = cam.world_to_screen(mk.start);
                    let sp = pos2(origin.x + s_start[0] as f32, origin.y + s_start[1] as f32);
                    if !rect.expand(30.0).contains(sp) {
                        continue;
                    }
                    if mk.lead_length_mm > 0.0 {
                        if scene.options.show_pierce_points {
                            let pp = to_pos(mk.pierce);
                            shapes.push(Shape::circle_stroke(
                                pp,
                                PIERCE_RING_RADIUS_PX as f32,
                                Stroke::new(PIERCE_RING_WIDTH_PX as f32, pal.pierce.to_color32()),
                            ));
                        }
                        if scene.options.show_leads
                            && mk.lead_length_mm * cam.scale < LEAD_GLYPH_MIN_PX
                        {
                            let [dx, dy] = mk.lead_direction.unwrap_or([1.0, 0.0]);
                            let g_end = pos2(
                                sp.x - (dx * LEAD_GLYPH_MIN_PX) as f32,
                                sp.y + (dy * LEAD_GLYPH_MIN_PX) as f32,
                            );
                            shapes.push(Shape::line_segment(
                                [sp, g_end],
                                Stroke::new(2.0, pal.lead_in.to_color32()),
                            ));
                        }
                    }
                    if scene.options.show_start {
                        shapes.push(Shape::circle_filled(
                            sp,
                            START_DOT_RADIUS_PX as f32,
                            pal.start.to_color32(),
                        ));
                    }
                    if scene.options.show_direction {
                        for seg in arrow_chevron_segments(
                            [sp.x as f64, sp.y as f64],
                            mk.direction,
                            ARROW_CHEVRON_PX,
                            16.0,
                            true,
                        ) {
                            shapes.push(Shape::line_segment(
                                [
                                    pos2(seg[0][0] as f32, seg[0][1] as f32),
                                    pos2(seg[1][0] as f32, seg[1][1] as f32),
                                ],
                                Stroke::new(1.2, pal.arrow.to_color32()),
                            ));
                        }
                    }
                    if scene.options.show_index {
                        let txt = mk.cut_order.to_string();
                        shapes.push(painter.ctx().fonts_mut(|f| {
                            Shape::text(
                                f,
                                sp + Vec2::new(4.0, -4.0),
                                Align2::LEFT_BOTTOM,
                                txt,
                                FontId::proportional(11.0),
                                pal.index.to_color32(),
                            )
                        }));
                    }
                }
            } else {
                let mut order = 0_usize;
                for part in &scene.parts {
                    for contour in &part.contours {
                        let Some(start) = contour.start_point() else {
                            continue;
                        };
                        order += 1;
                        let sp = to_pos(start);
                        if !rect.expand(30.0).contains(sp) {
                            continue;
                        }
                        if scene.options.show_start {
                            shapes.push(Shape::circle_filled(
                                sp,
                                START_DOT_RADIUS_PX as f32,
                                pal.start.to_color32(),
                            ));
                        }
                        if scene.options.show_direction {
                            for seg in arrow_chevron_segments(
                                [sp.x as f64, sp.y as f64],
                                contour.start_direction(),
                                ARROW_CHEVRON_PX,
                                12.0,
                                false,
                            ) {
                                shapes.push(Shape::line_segment(
                                    [
                                        pos2(seg[0][0] as f32, seg[0][1] as f32),
                                        pos2(seg[1][0] as f32, seg[1][1] as f32),
                                    ],
                                    Stroke::new(1.0, pal.arrow.to_color32()),
                                ));
                            }
                        }
                        if scene.options.show_index {
                            let txt = order.to_string();
                            shapes.push(painter.ctx().fonts_mut(|f| {
                                Shape::text(
                                    f,
                                    sp + Vec2::new(4.0, -4.0),
                                    Align2::LEFT_BOTTOM,
                                    txt,
                                    FontId::proportional(11.0),
                                    pal.index.to_color32(),
                                )
                            }));
                        }
                    }
                }
            }
        }

        // Live overlays: cut track, sim trails, preview overlay, tool preview, snap markers, head
        let draw_trail =
            |shapes: &mut Vec<Shape>, trail: &crate::scene::ChunkedTrail, segs: &mut usize| {
                let stroke = Stroke::new(trail.width_px, trail.color.to_color32());
                for chunk in &trail.chunks {
                    for &[a, b] in &chunk.segments {
                        shapes.push(Shape::line_segment([to_pos(a), to_pos(b)], stroke));
                        *segs += 1;
                    }
                }
            };
        draw_trail(&mut shapes, &scene.live.cut_track, &mut segments_drawn);
        for st in &scene.live.sim_trails {
            draw_trail(&mut shapes, st, &mut segments_drawn);
        }
        if let Some(prev) = &scene.live.preview_overlay {
            let rs = Stroke::new(1.0, pal.preview_rapid.to_color32());
            for &[a, b] in &prev.rapid_segments {
                push_dashed_segment(&mut shapes, to_pos(a), to_pos(b), rs, LinePattern::Dash);
                segments_drawn += 1;
            }
            let cs = Stroke::new(2.0, pal.preview_cut.to_color32());
            for &[a, b] in &prev.cut_segments {
                shapes.push(Shape::line_segment([to_pos(a), to_pos(b)], cs));
                segments_drawn += 1;
            }
            let ps = Stroke::new(1.2, pal.preview_head.to_color32());
            for &p in &prev.pierces {
                shapes.push(Shape::circle_stroke(to_pos(p), 2.5, ps));
            }
            let hp = to_pos(prev.head_mm);
            if prev.laser_on {
                shapes.push(Shape::circle_filled(hp, 6.0, pal.preview_head.to_color32()));
            } else {
                shapes.push(Shape::circle_stroke(
                    hp,
                    6.0,
                    Stroke::new(2.0, pal.preview_head_off.to_color32()),
                ));
            }
        }
        let preview_col = scene
            .live
            .tool_preview_color
            .unwrap_or(pal.preview)
            .to_color32();
        let preview_stroke = Stroke::new(1.0, preview_col);
        for pl in &scene.live.tool_preview_polylines {
            if pl.len() >= 2 {
                let spts: Vec<Pos2> = pl.iter().copied().map(to_pos).collect();
                push_polyline(&mut shapes, &spts, false, preview_stroke, LinePattern::Dash);
                segments_drawn += spts.len() - 1;
            }
        }
        if draw_snap {
            let m_stroke = Stroke::new(1.5, pal.marker.to_color32());
            let m_color = pal.marker.to_color32();
            for (i, &mp) in scene.live.snap_markers.iter().enumerate() {
                let kind = scene
                    .live
                    .snap_marker_kinds
                    .get(i)
                    .copied()
                    .unwrap_or(SnapKind::End);
                push_snap_marker(&mut shapes, to_pos(mp), kind, m_stroke, m_color);
            }
        }
        if let Some(head) = scene.live.head_mm {
            let hp = to_pos(head);
            let hs = Stroke::new(1.5, pal.head.to_color32());
            shapes.push(Shape::circle_stroke(hp, 6.0, hs));
            shapes.push(Shape::line_segment(
                [hp - Vec2::new(10.0, 0.0), hp + Vec2::new(10.0, 0.0)],
                hs,
            ));
            shapes.push(Shape::line_segment(
                [hp - Vec2::new(0.0, 10.0), hp + Vec2::new(0.0, 10.0)],
                hs,
            ));
        }

        let count = shapes.len();
        painter.with_clip_rect(rect).extend(shapes);

        self.stats.full_renders += 1;
        self.stats.shapes_emitted = count;
        self.stats.segments_drawn = segments_drawn;
        self.stats.dots_lod_degraded = dots_lod;
        self.stats.last_frame_ms = t0.elapsed().as_secs_f64() * 1000.0;
    }

    /// Headless benchmark helper: runs one `egui::Context::run` pass including full tessellation.
    pub fn render_headless_tessellate(
        &mut self,
        ctx: &egui::Context,
        cam: &Camera2D,
        scene: &CanvasScene,
        theme: &ResolvedTheme,
    ) -> RenderStats {
        let t0 = Instant::now();
        let size = Vec2::new(
            cam.viewport_logical[0] as f32,
            cam.viewport_logical[1] as f32,
        );
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
            ..Default::default()
        };
        let mut output = ctx.run_ui(raw, |ui| {
            let rect = Rect::from_min_size(Pos2::ZERO, size);
            let painter = ui.painter();
            self.paint(ctx, painter, rect, cam, scene, theme);
        });
        output.textures_delta.clear();
        let _meshes = ctx.tessellate(output.shapes, cam.dpr as f32);
        self.stats.last_frame_ms = t0.elapsed().as_secs_f64() * 1000.0;
        self.stats
    }
}

fn push_polyline(
    shapes: &mut Vec<Shape>,
    pts: &[Pos2],
    closed: bool,
    stroke: Stroke,
    pattern: LinePattern,
) {
    if pts.len() < 2 {
        return;
    }
    match pattern {
        LinePattern::Solid => {
            if closed {
                shapes.push(Shape::closed_line(pts.to_vec(), stroke));
            } else {
                shapes.push(Shape::line(pts.to_vec(), stroke));
            }
        }
        _ => {
            for win in pts.windows(2) {
                push_dashed_segment(shapes, win[0], win[1], stroke, pattern);
            }
            if closed {
                push_dashed_segment(shapes, *pts.last().unwrap(), pts[0], stroke, pattern);
            }
        }
    }
}

fn push_dashed_segment(
    shapes: &mut Vec<Shape>,
    a: Pos2,
    b: Pos2,
    stroke: Stroke,
    pattern: LinePattern,
) {
    let arr = pattern.dash_array(stroke.width);
    if arr.is_empty() {
        shapes.push(Shape::line_segment([a, b], stroke));
        return;
    }
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len = (dx * dx + dy * dy).sqrt();
    if len <= 1e-4 {
        return;
    }
    let ux = dx / len;
    let uy = dy / len;
    let mut dist = 0.0_f32;
    let mut idx = 0_usize;
    let max_dashes = 512_usize;
    let mut emitted = 0_usize;
    while dist < len && emitted < max_dashes {
        let seg_len = arr[idx % arr.len()];
        let end = (dist + seg_len).min(len);
        if (idx & 1) == 0 {
            let p0 = pos2(a.x + ux * dist, a.y + uy * dist);
            let p1 = pos2(a.x + ux * end, a.y + uy * end);
            shapes.push(Shape::line_segment([p0, p1], stroke));
            emitted += 1;
        }
        dist = end;
        idx += 1;
    }
}

#[allow(dead_code)]
fn _unused_color_helper(c: Rgba) -> Color32 {
    c.to_color32()
}

/// Emit a visually distinct geometric marker shape for each [`SnapKind`].
pub fn push_snap_marker(
    shapes: &mut Vec<Shape>,
    center: Pos2,
    kind: SnapKind,
    stroke: Stroke,
    fill_color: Color32,
) {
    let r = 5.5_f32;
    match kind {
        SnapKind::End => {
            shapes.push(Shape::rect_stroke(
                Rect::from_center_size(center, Vec2::splat(10.0)),
                0.0,
                stroke,
                egui::StrokeKind::Middle,
            ));
        }
        SnapKind::Mid => {
            let pts = vec![
                pos2(center.x, center.y - r),
                pos2(center.x + r, center.y + r * 0.78),
                pos2(center.x - r, center.y + r * 0.78),
            ];
            shapes.push(Shape::closed_line(pts, stroke));
        }
        SnapKind::Center => {
            shapes.push(Shape::circle_stroke(center, r, stroke));
        }
        SnapKind::Quadrant => {
            let pts = vec![
                pos2(center.x, center.y - r),
                pos2(center.x + r, center.y),
                pos2(center.x, center.y + r),
                pos2(center.x - r, center.y),
            ];
            shapes.push(Shape::closed_line(pts, stroke));
        }
        SnapKind::Intersection => {
            let d = r * 0.9;
            shapes.push(Shape::line_segment(
                [
                    pos2(center.x - d, center.y - d),
                    pos2(center.x + d, center.y + d),
                ],
                stroke,
            ));
            shapes.push(Shape::line_segment(
                [
                    pos2(center.x - d, center.y + d),
                    pos2(center.x + d, center.y - d),
                ],
                stroke,
            ));
        }
        SnapKind::Grid => {
            let d = r * 0.85;
            shapes.push(Shape::circle_filled(center, 1.8, fill_color));
            shapes.push(Shape::line_segment(
                [pos2(center.x - d, center.y), pos2(center.x + d, center.y)],
                stroke,
            ));
            shapes.push(Shape::line_segment(
                [pos2(center.x, center.y - d), pos2(center.x, center.y + d)],
                stroke,
            ));
        }
    }
}

/// Convert a `CanvasSegment` straight to logical points helper (available to callers).
pub fn segment_to_points(seg: CanvasSegment, tol_mm: f64) -> Vec<[f64; 2]> {
    let mut out = Vec::with_capacity(4);
    seg.flatten_into(tol_mm, &mut out);
    out
}
