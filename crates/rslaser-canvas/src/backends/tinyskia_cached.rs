//! Backend C: Pure-Rust `tiny-skia` SIMD two-layer cached software rasterizer.
//!
//! Architecture (direct port of `canvas.py`'s live layer + `_under` sealed trail cache):
//! 1. `static_pixmap`: exact device-pixel buffer containing background, grid, table, axes,
//!    raster layers, CAD contours (with LOD), toolpath overlay (all 7 roles + world-space
//!    kerf bands), and zoom-invariant markers.
//! 2. `under_pixmap`: clone of `static_pixmap` with the leading sealed trail chunks drawn
//!    once as chunks close (`CHUNK=250..2000`).
//! 3. `frame_pixmap`: `memcpy` clone of `under_pixmap` + open trail chunk + preview overlay
//!    + tool preview + snap markers + head crosshair.
//!
//! Guarantees pixel-for-pixel equality (`diff == 0`) with `render_uncached` at DPR
//! `1.0`, `1.25`, `1.5`, and `2.0`, including fractional viewport offsets inside a window.

use crate::backends::{
    BackendKind, CanvasBackend, RenderStats, RenderTargetRgba, arrow_chevron_segments,
    is_tiny_contour, should_draw_kerf_band,
};
use crate::camera::{Camera2D, compute_ruler_ticks};
use crate::colors::{ResolvedTheme, Rgba};
use crate::scene::{
    ARROW_CHEVRON_PX, CanvasScene, CanvasSegment, HAIRLINE_PX, LEAD_GLYPH_MIN_PX, LinePattern,
    PIERCE_RING_RADIUS_PX, PIERCE_RING_WIDTH_PX, RasterLayer, START_DOT_RADIUS_PX, ToolpathRole,
    bbox_intersects,
};
use crate::spatial::SnapKind;
use egui::ColorImage;
use indexmap::IndexMap;
use std::time::Instant;
use tiny_skia::{
    FilterQuality, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, PixmapPaint, Rect, Stroke,
    StrokeDash, Transform,
};

#[derive(Debug, Clone, PartialEq, Eq)]
struct StaticKey {
    view: [u64; 7],
    scene_static_gen: u64,
    theme_mode: crate::colors::ThemeMode,
    colorblind: bool,
    show_grid: bool,
    show_leads: bool,
    show_kerf: bool,
    show_microjoints: bool,
    show_pierce_points: bool,
    show_move_path: bool,
    show_index: bool,
    show_start: bool,
    show_direction: bool,
    show_bbox: bool,
    show_toolpath: bool,
    unclosed_red: bool,
    unit: crate::camera::LengthUnit,
    table_bits: [u64; 2],
    pm_size: [u32; 2],
}

impl StaticKey {
    fn from(cam: &Camera2D, scene: &CanvasScene, theme: &ResolvedTheme, pm_size: [u32; 2]) -> Self {
        Self {
            view: cam.view_cache_key(),
            scene_static_gen: scene.static_gen,
            theme_mode: theme.mode,
            colorblind: theme.colorblind_palette,
            show_grid: scene.options.show_grid,
            show_leads: scene.options.show_leads,
            show_kerf: scene.options.show_kerf,
            show_microjoints: scene.options.show_microjoints,
            show_pierce_points: scene.options.show_pierce_points,
            show_move_path: scene.options.show_move_path,
            show_index: scene.options.show_index,
            show_start: scene.options.show_start,
            show_direction: scene.options.show_direction,
            show_bbox: scene.options.show_bbox,
            show_toolpath: scene.options.show_toolpath,
            unclosed_red: scene.options.unclosed_red,
            unit: scene.options.length_unit,
            table_bits: [
                scene.options.table_size_mm[0].to_bits(),
                scene.options.table_size_mm[1].to_bits(),
            ],
            pm_size,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UnderKey {
    static_serial: u64,
    cut_color: u32,
    cut_width_bits: u32,
    sim_count: usize,
    sim_colors: Vec<u32>,
}

/// Pure-Rust SIMD two-layer cached software rasterizer.
pub struct TinySkiaCachedBackend {
    pub layer_cache: bool,
    static_key: Option<StaticKey>,
    static_pixmap: Option<Pixmap>,
    static_serial: u64,
    under_key: Option<UnderKey>,
    under_pixmap: Option<Pixmap>,
    under_cut_sealed: usize,
    under_sim_sealed: Vec<usize>,
    last_frame: Option<Pixmap>,
    raster_cache: IndexMap<(u64, u32), Pixmap>,
    stats: RenderStats,
}

impl Default for TinySkiaCachedBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl TinySkiaCachedBackend {
    pub fn new() -> Self {
        Self {
            layer_cache: true,
            static_key: None,
            static_pixmap: None,
            static_serial: 0,
            under_key: None,
            under_pixmap: None,
            under_cut_sealed: 0,
            under_sim_sealed: Vec::new(),
            last_frame: None,
            raster_cache: IndexMap::new(),
            stats: RenderStats::default(),
        }
    }

    pub fn last_pixmap(&self) -> Option<&Pixmap> {
        self.last_frame.as_ref()
    }

    pub fn last_color_image(&self) -> Option<ColorImage> {
        let pm = self.last_frame.as_ref()?;
        Some(ColorImage::from_rgba_premultiplied(
            [pm.width() as usize, pm.height() as usize],
            pm.data(),
        ))
    }

    pub fn has_static_cache(&self) -> bool {
        self.static_pixmap.is_some() && self.last_frame.is_some()
    }

    pub fn record_cache_hit(&mut self) {
        self.stats.cached_composites += 1;
    }

    /// Render bypassing the static & `_under` caches (reference ground truth for equality tests).
    pub fn render_uncached(
        &mut self,
        cam: &Camera2D,
        scene: &CanvasScene,
        theme: &ResolvedTheme,
    ) -> Result<RenderTargetRgba, String> {
        let t0 = Instant::now();
        let (_origin, [w, h]) = cam.cache_device_rect();
        let mut pm =
            Pixmap::new(w, h).ok_or_else(|| "failed to allocate tiny-skia pixmap".to_string())?;
        let mut drawn = 0_usize;
        let mut dots = 0_usize;
        self.draw_static(&mut pm, cam, scene, theme, &mut drawn, &mut dots);
        self.draw_live_all(&mut pm, cam, scene, theme, &mut drawn, true);
        let out = pixmap_to_target(&pm);
        self.last_frame = Some(pm);
        self.stats.full_renders += 1;
        self.stats.segments_drawn = drawn;
        self.stats.dots_lod_degraded = dots;
        self.stats.last_frame_ms = t0.elapsed().as_secs_f64() * 1000.0;
        Ok(out)
    }

    /// Render with two-layer static cache + incremental `_under` sealed-trail cache.
    pub fn render_cached(
        &mut self,
        cam: &Camera2D,
        scene: &CanvasScene,
        theme: &ResolvedTheme,
    ) -> Result<RenderTargetRgba, String> {
        self.render_cached_inner(cam, scene, theme, true, true)?
            .ok_or_else(|| "tiny-skia render_cached returned no target".to_string())
    }

    /// Fast widget render path: updates `self.last_frame` in place without allocating an unused
    /// `RenderTargetRgba` copy, and lets the caller skip baking snap markers into the pixmap when
    /// `egui` paints them crisp on the foreground overlay.
    pub(crate) fn render_cached_widget(
        &mut self,
        cam: &Camera2D,
        scene: &CanvasScene,
        theme: &ResolvedTheme,
        draw_snap: bool,
    ) -> Result<(), String> {
        self.render_cached_inner(cam, scene, theme, false, draw_snap)?;
        Ok(())
    }

    fn render_cached_inner(
        &mut self,
        cam: &Camera2D,
        scene: &CanvasScene,
        theme: &ResolvedTheme,
        copy_target: bool,
        draw_snap: bool,
    ) -> Result<Option<RenderTargetRgba>, String> {
        let t0 = Instant::now();
        let (_origin, [w, h]) = cam.cache_device_rect();
        let key = StaticKey::from(cam, scene, theme, [w, h]);
        let mut drawn = 0_usize;
        let mut dots = 0_usize;

        let need_static = self.static_pixmap.is_none() || self.static_key.as_ref() != Some(&key);
        if need_static {
            let mut spm = Pixmap::new(w, h)
                .ok_or_else(|| "failed to allocate tiny-skia static pixmap".to_string())?;
            self.draw_static(&mut spm, cam, scene, theme, &mut drawn, &mut dots);
            self.static_pixmap = Some(spm);
            self.static_key = Some(key);
            self.static_serial = self.static_serial.wrapping_add(1);
            self.under_pixmap = None;
            self.under_key = None;
            self.under_cut_sealed = 0;
            self.under_sim_sealed.clear();
            self.stats.static_rebuilds += 1;
        }

        // Compute leading sealed chunk prefix matching canvas.py::_live_base draw order.
        let cut_sealed = scene.live.cut_track.sealed_chunk_count();
        let cut_all_sealed = cut_sealed == scene.live.cut_track.chunks.len();
        let mut sim_sealed = vec![0_usize; scene.live.sim_trails.len()];
        if cut_all_sealed {
            for (i, tr) in scene.live.sim_trails.iter().enumerate() {
                let sc = tr.sealed_chunk_count();
                sim_sealed[i] = sc;
                if sc < tr.chunks.len() {
                    break;
                }
            }
        }
        let any_sealed = cut_sealed > 0 || sim_sealed.iter().any(|&c| c > 0);

        let mut frame = if any_sealed {
            let ukey = UnderKey {
                static_serial: self.static_serial,
                cut_color: scene.live.cut_track.color.to_u32_rgb_key(),
                cut_width_bits: scene.live.cut_track.width_px.to_bits(),
                sim_count: scene.live.sim_trails.len(),
                sim_colors: scene
                    .live
                    .sim_trails
                    .iter()
                    .map(|t| t.color.to_u32_rgb_key())
                    .collect(),
            };
            let reset_under = self.under_pixmap.is_none()
                || self.under_key.as_ref() != Some(&ukey)
                || self.under_cut_sealed > cut_sealed
                || self.under_sim_sealed.len() != sim_sealed.len()
                || self
                    .under_sim_sealed
                    .iter()
                    .zip(sim_sealed.iter())
                    .any(|(a, b)| a > b);
            if reset_under {
                let base = self.static_pixmap.as_ref().unwrap().clone();
                self.under_pixmap = Some(base);
                self.under_key = Some(ukey);
                self.under_cut_sealed = 0;
                self.under_sim_sealed = vec![0; sim_sealed.len()];
            }
            let mut drew_sealed = false;
            let upm = self.under_pixmap.as_mut().unwrap();
            let mapper = DeviceMapper::new(cam);
            if self.under_cut_sealed < cut_sealed {
                draw_trail_chunks(
                    upm,
                    &mapper,
                    &scene.live.cut_track,
                    self.under_cut_sealed..cut_sealed,
                    &mut drawn,
                );
                self.under_cut_sealed = cut_sealed;
                drew_sealed = true;
            }
            for (i, tr) in scene.live.sim_trails.iter().enumerate() {
                if self.under_sim_sealed[i] < sim_sealed[i] {
                    draw_trail_chunks(
                        upm,
                        &mapper,
                        tr,
                        self.under_sim_sealed[i]..sim_sealed[i],
                        &mut drawn,
                    );
                    self.under_sim_sealed[i] = sim_sealed[i];
                    drew_sealed = true;
                }
            }
            if drew_sealed {
                self.stats.under_rebuilds += 1;
            }
            self.under_pixmap.as_ref().unwrap().clone()
        } else {
            self.static_pixmap.as_ref().unwrap().clone()
        };

        // Draw remaining unsealed live overlays onto cloned frame pixmap.
        let mapper = DeviceMapper::new(cam);
        if cut_sealed < scene.live.cut_track.chunks.len() {
            draw_trail_chunks(
                &mut frame,
                &mapper,
                &scene.live.cut_track,
                cut_sealed..scene.live.cut_track.chunks.len(),
                &mut drawn,
            );
        }
        for (i, tr) in scene.live.sim_trails.iter().enumerate() {
            let start = sim_sealed.get(i).copied().unwrap_or(0);
            if start < tr.chunks.len() {
                draw_trail_chunks(&mut frame, &mapper, tr, start..tr.chunks.len(), &mut drawn);
            }
        }
        draw_live_non_trails(&mut frame, &mapper, scene, theme, &mut drawn, draw_snap);

        let out = copy_target.then(|| pixmap_to_target(&frame));
        self.last_frame = Some(frame);
        if need_static {
            self.stats.full_renders += 1;
        } else {
            self.stats.cached_composites += 1;
        }
        self.stats.segments_drawn = drawn;
        self.stats.dots_lod_degraded = dots;
        self.stats.last_frame_ms = t0.elapsed().as_secs_f64() * 1000.0;
        Ok(out)
    }

    fn draw_static(
        &mut self,
        pm: &mut Pixmap,
        cam: &Camera2D,
        scene: &CanvasScene,
        theme: &ResolvedTheme,
        drawn: &mut usize,
        dots: &mut usize,
    ) {
        let pal = &theme.palette;
        pm.fill(pal.background.to_tiny_skia());
        let mapper = DeviceMapper::new(cam);
        let dpr = cam.dpr as f32;
        let vis = cam.visible_world_rect();
        let lod_active = scene.is_lod_active();

        // Dotted grid
        if scene.options.show_grid {
            let ticks = compute_ruler_ticks(cam, scene.options.length_unit, 56.0);
            let paint = solid_paint(pal.table);
            let stroke = make_stroke(HAIRLINE_PX as f32 * dpr, LinePattern::Dot, dpr);
            let mut pb = PathBuilder::new();
            let pm_w = pm.width() as f32;
            let pm_h = pm.height() as f32;
            for (sx, _) in &ticks.x_ticks {
                let x = mapper.screen_to_pm_x(*sx);
                if x >= -2.0 && x <= pm_w + 2.0 {
                    pb.move_to(x, 0.0);
                    pb.line_to(x, pm_h);
                }
            }
            for (sy, _) in &ticks.y_ticks {
                let y = mapper.screen_to_pm_y(*sy);
                if y >= -2.0 && y <= pm_h + 2.0 {
                    pb.move_to(0.0, y);
                    pb.line_to(pm_w, y);
                }
            }
            if let Some(path) = pb.finish() {
                pm.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
            }
        }

        // Table boundary (dashed)
        let [tw, th] = scene.options.table_size_mm;
        {
            let mut pb = PathBuilder::new();
            let p0 = mapper.world_to_pm([0.0, 0.0]);
            let p1 = mapper.world_to_pm([tw, 0.0]);
            let p2 = mapper.world_to_pm([tw, th]);
            let p3 = mapper.world_to_pm([0.0, th]);
            pb.move_to(p0[0], p0[1]);
            pb.line_to(p1[0], p1[1]);
            pb.line_to(p2[0], p2[1]);
            pb.line_to(p3[0], p3[1]);
            pb.close();
            if let Some(path) = pb.finish() {
                let stroke = make_stroke(HAIRLINE_PX as f32 * dpr, LinePattern::Dash, dpr);
                pm.stroke_path(
                    &path,
                    &solid_paint(pal.table),
                    &stroke,
                    Transform::identity(),
                    None,
                );
            }
        }

        // Origin XY axes (60 mm)
        {
            let o = mapper.world_to_pm([0.0, 0.0]);
            let ax = mapper.world_to_pm([60.0, 0.0]);
            let ay = mapper.world_to_pm([0.0, 60.0]);
            let stroke = make_stroke(HAIRLINE_PX as f32 * dpr, LinePattern::Solid, dpr);
            stroke_line(pm, o, ax, pal.axis_x, &stroke);
            stroke_line(pm, o, ay, pal.axis_y, &stroke);
        }

        // Raster layers
        for part in &scene.parts {
            let Some(raster) = &part.raster else {
                continue;
            };
            if raster.width == 0 || raster.height == 0 || !bbox_intersects(vis, raster.world_bbox())
            {
                continue;
            }
            let base = theme.layer_color(part.layer);
            let col = if part.selected {
                base.lighter(160.0)
            } else {
                base
            };
            let key = (part.id, col.to_u32_rgb_key());
            let r_pm = self
                .raster_cache
                .entry(key)
                .or_insert_with(|| build_raster_pixmap(raster, col));
            let [rx, ry, rw, rh] = raster.rect_mm;
            let tl = mapper.world_to_pm([rx, ry + rh]);
            let br = mapper.world_to_pm([rx + rw, ry]);
            let sx = (br[0] - tl[0]) / (r_pm.width().max(1) as f32);
            let sy = (br[1] - tl[1]) / (r_pm.height().max(1) as f32);
            let quality = if raster.should_smooth(cam.scale) {
                FilterQuality::Bilinear
            } else {
                FilterQuality::Nearest
            };
            let paint = PixmapPaint {
                opacity: 1.0,
                blend_mode: tiny_skia::BlendMode::SourceOver,
                quality,
            };
            let ts = Transform::from_row(sx, 0.0, 0.0, sy, tl[0], tl[1]);
            pm.draw_pixmap(0, 0, r_pm.as_ref(), &paint, ts, None);
        }

        // Static CAD contours (batched by (color, width, pattern) for SIMD speed)
        let mut batches: IndexMap<(u32, u32, LinePattern), PathBuilder> = IndexMap::new();
        let mut dot_batches: IndexMap<u32, Vec<[f32; 2]>> = IndexMap::new();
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
                    let mid = mapper.world_to_pm([
                        0.5 * (contour.bbox[0] + contour.bbox[2]),
                        0.5 * (contour.bbox[1] + contour.bbox[3]),
                    ]);
                    dot_batches
                        .entry(color.to_u32_rgb_key())
                        .or_default()
                        .push(mid);
                    *dots += 1;
                    continue;
                }
                let key = (color.to_u32_rgb_key(), width.to_bits(), pattern);
                let pb = batches.entry(key).or_default();
                let added = append_contour_path(pb, &mapper, &contour.segments, contour.closed);
                *drawn += added;
            }
        }
        for ((rgb_key, width_bits, pattern), pb) in batches {
            if let Some(path) = pb.finish() {
                let col = rgba_from_rgb_key(rgb_key);
                let stroke = make_stroke(f32::from_bits(width_bits) * dpr, pattern, dpr);
                pm.stroke_path(
                    &path,
                    &solid_paint(col),
                    &stroke,
                    Transform::identity(),
                    None,
                );
            }
        }
        for (rgb_key, centers) in dot_batches {
            let paint = solid_paint(rgba_from_rgb_key(rgb_key));
            let half = 0.5 * dpr;
            let mut pb = PathBuilder::new();
            for [cx, cy] in centers {
                if let Some(r) = Rect::from_xywh(cx - half, cy - half, dpr, dpr) {
                    pb.push_rect(r);
                }
            }
            if let Some(path) = pb.finish() {
                pm.fill_path(
                    &path,
                    &paint,
                    tiny_skia::FillRule::Winding,
                    Transform::identity(),
                    None,
                );
            }
        }

        // Bounding boxes
        if !lod_active && scene.options.show_bbox {
            let mut pb = PathBuilder::new();
            for part in &scene.parts {
                if part.contours.is_empty() || !bbox_intersects(vis, part.bbox) {
                    continue;
                }
                let bb = part.bbox;
                let p0 = mapper.world_to_pm([bb[0], bb[1]]);
                let p1 = mapper.world_to_pm([bb[2], bb[1]]);
                let p2 = mapper.world_to_pm([bb[2], bb[3]]);
                let p3 = mapper.world_to_pm([bb[0], bb[3]]);
                pb.move_to(p0[0], p0[1]);
                pb.line_to(p1[0], p1[1]);
                pb.line_to(p2[0], p2[1]);
                pb.line_to(p3[0], p3[1]);
                pb.close();
            }
            if let Some(path) = pb.finish() {
                let stroke = make_stroke(HAIRLINE_PX as f32 * dpr, LinePattern::Dot, dpr);
                pm.stroke_path(
                    &path,
                    &solid_paint(pal.bbox),
                    &stroke,
                    Transform::identity(),
                    None,
                );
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
                let mut pb = PathBuilder::new();
                let mut band_batches: IndexMap<u32, PathBuilder> = IndexMap::new();
                for ts in &scene.toolpath.segments {
                    if ts.role != role || !bbox_intersects(vis, ts.seg.bbox()) {
                        continue;
                    }
                    append_segment_path(&mut pb, &mapper, ts.seg);
                    *drawn += 1;
                    if role == ToolpathRole::Kerf && should_draw_kerf_band(ts.kerf_mm, cam.scale) {
                        let w_px = (2.0 * ts.kerf_mm * cam.scale) as f32;
                        let bpb = band_batches.entry(w_px.to_bits()).or_default();
                        append_segment_path(bpb, &mapper, ts.seg);
                    }
                }
                if role == ToolpathRole::Kerf {
                    let band_paint = solid_paint(color.with_alpha(80));
                    for (wb, bpb) in band_batches {
                        if let Some(bp) = bpb.finish() {
                            let mut st = Stroke {
                                width: f32::from_bits(wb) * dpr,
                                line_cap: LineCap::Butt,
                                line_join: LineJoin::Round,
                                ..Stroke::default()
                            };
                            st.miter_limit = 4.0;
                            pm.stroke_path(&bp, &band_paint, &st, Transform::identity(), None);
                        }
                    }
                }
                if let Some(path) = pb.finish() {
                    let stroke = make_stroke(role.width_px() * dpr, role.pattern(), dpr);
                    pm.stroke_path(
                        &path,
                        &solid_paint(color),
                        &stroke,
                        Transform::identity(),
                        None,
                    );
                }
            }
        }

        // Per-contour markers (omitted above LOD_CONTOURS)
        if !lod_active {
            if !scene.toolpath.marks.is_empty() && scene.options.show_toolpath {
                let mut start_pb = PathBuilder::new();
                let mut pierce_pb = PathBuilder::new();
                let mut glyph_pb = PathBuilder::new();
                let mut arrow_pb = PathBuilder::new();
                let pm_w = pm.width() as f32;
                let pm_h = pm.height() as f32;

                for mk in &scene.toolpath.marks {
                    let sp = mapper.world_to_pm(mk.start);
                    if sp[0] < -40.0 || sp[0] > pm_w + 40.0 || sp[1] < -40.0 || sp[1] > pm_h + 40.0
                    {
                        continue;
                    }
                    if mk.lead_length_mm > 0.0 {
                        if scene.options.show_pierce_points {
                            let pp = mapper.world_to_pm(mk.pierce);
                            push_circle(
                                &mut pierce_pb,
                                pp[0],
                                pp[1],
                                PIERCE_RING_RADIUS_PX as f32 * dpr,
                            );
                        }
                        if scene.options.show_leads
                            && mk.lead_length_mm * cam.scale < LEAD_GLYPH_MIN_PX
                        {
                            let [dx, dy] = mk.lead_direction.unwrap_or([1.0, 0.0]);
                            let g = LEAD_GLYPH_MIN_PX as f32 * dpr;
                            glyph_pb.move_to(sp[0], sp[1]);
                            glyph_pb.line_to(sp[0] - dx as f32 * g, sp[1] + dy as f32 * g);
                        }
                    }
                    if scene.options.show_start {
                        push_circle(
                            &mut start_pb,
                            sp[0],
                            sp[1],
                            START_DOT_RADIUS_PX as f32 * dpr,
                        );
                    }
                    if scene.options.show_direction {
                        for seg in arrow_chevron_segments(
                            [sp[0] as f64, sp[1] as f64],
                            mk.direction,
                            ARROW_CHEVRON_PX * cam.dpr,
                            16.0 * cam.dpr,
                            true,
                        ) {
                            arrow_pb.move_to(seg[0][0] as f32, seg[0][1] as f32);
                            arrow_pb.line_to(seg[1][0] as f32, seg[1][1] as f32);
                        }
                    }
                    if scene.options.show_index {
                        draw_bitmap_number(
                            pm,
                            mk.cut_order,
                            sp[0] + 4.0 * dpr,
                            sp[1] - 10.0 * dpr,
                            pal.index,
                            dpr.round_ties_even().max(1.0) as i32,
                        );
                    }
                }
                if let Some(p) = pierce_pb.finish() {
                    let st =
                        make_stroke(PIERCE_RING_WIDTH_PX as f32 * dpr, LinePattern::Solid, dpr);
                    pm.stroke_path(
                        &p,
                        &solid_paint(pal.pierce),
                        &st,
                        Transform::identity(),
                        None,
                    );
                }
                if let Some(p) = glyph_pb.finish() {
                    let st = make_stroke(2.0 * dpr, LinePattern::Solid, dpr);
                    pm.stroke_path(
                        &p,
                        &solid_paint(pal.lead_in),
                        &st,
                        Transform::identity(),
                        None,
                    );
                }
                if let Some(p) = start_pb.finish() {
                    pm.fill_path(
                        &p,
                        &solid_paint(pal.start),
                        tiny_skia::FillRule::Winding,
                        Transform::identity(),
                        None,
                    );
                }
                if let Some(p) = arrow_pb.finish() {
                    let st = make_stroke(1.2 * dpr, LinePattern::Solid, dpr);
                    pm.stroke_path(
                        &p,
                        &solid_paint(pal.arrow),
                        &st,
                        Transform::identity(),
                        None,
                    );
                }
            } else {
                let mut start_pb = PathBuilder::new();
                let mut arrow_pb = PathBuilder::new();
                let pm_w = pm.width() as f32;
                let pm_h = pm.height() as f32;
                let mut order = 0_usize;
                for part in &scene.parts {
                    for contour in &part.contours {
                        let Some(start) = contour.start_point() else {
                            continue;
                        };
                        order += 1;
                        let sp = mapper.world_to_pm(start);
                        if sp[0] < -40.0
                            || sp[0] > pm_w + 40.0
                            || sp[1] < -40.0
                            || sp[1] > pm_h + 40.0
                        {
                            continue;
                        }
                        if scene.options.show_start {
                            push_circle(
                                &mut start_pb,
                                sp[0],
                                sp[1],
                                START_DOT_RADIUS_PX as f32 * dpr,
                            );
                        }
                        if scene.options.show_direction {
                            for seg in arrow_chevron_segments(
                                [sp[0] as f64, sp[1] as f64],
                                contour.start_direction(),
                                ARROW_CHEVRON_PX * cam.dpr,
                                12.0 * cam.dpr,
                                false,
                            ) {
                                arrow_pb.move_to(seg[0][0] as f32, seg[0][1] as f32);
                                arrow_pb.line_to(seg[1][0] as f32, seg[1][1] as f32);
                            }
                        }
                        if scene.options.show_index {
                            draw_bitmap_number(
                                pm,
                                order,
                                sp[0] + 4.0 * dpr,
                                sp[1] - 10.0 * dpr,
                                pal.index,
                                dpr.round_ties_even().max(1.0) as i32,
                            );
                        }
                    }
                }
                if let Some(p) = start_pb.finish() {
                    pm.fill_path(
                        &p,
                        &solid_paint(pal.start),
                        tiny_skia::FillRule::Winding,
                        Transform::identity(),
                        None,
                    );
                }
                if let Some(p) = arrow_pb.finish() {
                    let st = make_stroke(1.0 * dpr, LinePattern::Solid, dpr);
                    pm.stroke_path(
                        &p,
                        &solid_paint(pal.arrow),
                        &st,
                        Transform::identity(),
                        None,
                    );
                }
            }
        }
    }

    fn draw_live_all(
        &self,
        pm: &mut Pixmap,
        cam: &Camera2D,
        scene: &CanvasScene,
        theme: &ResolvedTheme,
        drawn: &mut usize,
        draw_snap: bool,
    ) {
        let mapper = DeviceMapper::new(cam);
        draw_trail_chunks(
            pm,
            &mapper,
            &scene.live.cut_track,
            0..scene.live.cut_track.chunks.len(),
            drawn,
        );
        for tr in &scene.live.sim_trails {
            draw_trail_chunks(pm, &mapper, tr, 0..tr.chunks.len(), drawn);
        }
        draw_live_non_trails(pm, &mapper, scene, theme, drawn, draw_snap);
    }
}

impl CanvasBackend for TinySkiaCachedBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::TinySkiaCached
    }

    fn stats(&self) -> RenderStats {
        self.stats
    }

    fn reset_stats(&mut self) {
        self.stats = RenderStats::default();
    }

    fn invalidate_static(&mut self) {
        self.static_key = None;
        self.static_pixmap = None;
        self.under_key = None;
        self.under_pixmap = None;
        self.under_cut_sealed = 0;
        self.under_sim_sealed.clear();
    }

    fn render_frame(
        &mut self,
        cam: &Camera2D,
        scene: &CanvasScene,
        theme: &ResolvedTheme,
    ) -> Result<RenderTargetRgba, String> {
        if self.layer_cache {
            self.render_cached(cam, scene, theme)
        } else {
            self.render_uncached(cam, scene, theme)
        }
    }
}

/// Exact world -> cache-pixmap device coordinate mapper (handles fractional DPR + odd offset).
struct DeviceMapper {
    cx: f64,
    cy: f64,
    scale: f64,
    half_w: f64,
    half_h: f64,
    dpr: f64,
    off_x: f64,
    off_y: f64,
}

impl DeviceMapper {
    fn new(cam: &Camera2D) -> Self {
        let (dev_origin, _) = cam.cache_device_rect();
        Self {
            cx: cam.center_mm[0],
            cy: cam.center_mm[1],
            scale: cam.scale,
            half_w: cam.viewport_logical[0] * 0.5,
            half_h: cam.viewport_logical[1] * 0.5,
            dpr: cam.dpr,
            off_x: cam.viewport_offset_logical[0] * cam.dpr - (dev_origin[0] as f64),
            off_y: cam.viewport_offset_logical[1] * cam.dpr - (dev_origin[1] as f64),
        }
    }

    #[inline]
    fn screen_to_pm_x(&self, sx: f64) -> f32 {
        (sx * self.dpr + self.off_x) as f32
    }

    #[inline]
    fn screen_to_pm_y(&self, sy: f64) -> f32 {
        (sy * self.dpr + self.off_y) as f32
    }

    #[inline]
    fn world_to_pm(&self, p: [f64; 2]) -> [f32; 2] {
        let sx = (p[0] - self.cx) * self.scale + self.half_w;
        let sy = (self.cy - p[1]) * self.scale + self.half_h;
        [self.screen_to_pm_x(sx), self.screen_to_pm_y(sy)]
    }
}

fn draw_trail_chunks(
    pm: &mut Pixmap,
    mapper: &DeviceMapper,
    trail: &crate::scene::ChunkedTrail,
    range: std::ops::Range<usize>,
    drawn: &mut usize,
) {
    if range.is_empty() {
        return;
    }
    let paint = solid_paint(trail.color);
    let stroke = make_stroke(
        trail.width_px * mapper.dpr as f32,
        LinePattern::Solid,
        mapper.dpr as f32,
    );
    for idx in range {
        let chunk = &trail.chunks[idx];
        if chunk.segments.is_empty() {
            continue;
        }
        let mut pb = PathBuilder::new();
        let mut prev_end: Option<[f32; 2]> = None;
        for &[a, b] in &chunk.segments {
            let pa = mapper.world_to_pm(a);
            let pb_pt = mapper.world_to_pm(b);
            if prev_end != Some(pa) {
                pb.move_to(pa[0], pa[1]);
            }
            pb.line_to(pb_pt[0], pb_pt[1]);
            prev_end = Some(pb_pt);
            *drawn += 1;
        }
        if let Some(path) = pb.finish() {
            pm.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
        }
    }
}

fn draw_live_non_trails(
    pm: &mut Pixmap,
    mapper: &DeviceMapper,
    scene: &CanvasScene,
    theme: &ResolvedTheme,
    drawn: &mut usize,
    draw_snap: bool,
) {
    let pal = &theme.palette;
    let dpr = mapper.dpr as f32;

    if let Some(prev) = &scene.live.preview_overlay {
        if !prev.rapid_segments.is_empty() {
            let mut pb = PathBuilder::new();
            for &[a, b] in &prev.rapid_segments {
                let pa = mapper.world_to_pm(a);
                let pb_pt = mapper.world_to_pm(b);
                pb.move_to(pa[0], pa[1]);
                pb.line_to(pb_pt[0], pb_pt[1]);
                *drawn += 1;
            }
            if let Some(p) = pb.finish() {
                let st = make_stroke(1.0 * dpr, LinePattern::Dash, dpr);
                pm.stroke_path(
                    &p,
                    &solid_paint(pal.preview_rapid),
                    &st,
                    Transform::identity(),
                    None,
                );
            }
        }
        if !prev.cut_segments.is_empty() {
            let mut pb = PathBuilder::new();
            for &[a, b] in &prev.cut_segments {
                let pa = mapper.world_to_pm(a);
                let pb_pt = mapper.world_to_pm(b);
                pb.move_to(pa[0], pa[1]);
                pb.line_to(pb_pt[0], pb_pt[1]);
                *drawn += 1;
            }
            if let Some(p) = pb.finish() {
                let st = make_stroke(2.0 * dpr, LinePattern::Solid, dpr);
                pm.stroke_path(
                    &p,
                    &solid_paint(pal.preview_cut),
                    &st,
                    Transform::identity(),
                    None,
                );
            }
        }
        if !prev.pierces.is_empty() {
            let mut pb = PathBuilder::new();
            for &pt in &prev.pierces {
                let p = mapper.world_to_pm(pt);
                push_circle(&mut pb, p[0], p[1], 2.5 * dpr);
            }
            if let Some(p) = pb.finish() {
                let st = make_stroke(1.2 * dpr, LinePattern::Solid, dpr);
                pm.stroke_path(
                    &p,
                    &solid_paint(pal.preview_head),
                    &st,
                    Transform::identity(),
                    None,
                );
            }
        }
        let hp = mapper.world_to_pm(prev.head_mm);
        let mut hpb = PathBuilder::new();
        push_circle(&mut hpb, hp[0], hp[1], 6.0 * dpr);
        if let Some(p) = hpb.finish() {
            if prev.laser_on {
                pm.fill_path(
                    &p,
                    &solid_paint(pal.preview_head),
                    tiny_skia::FillRule::Winding,
                    Transform::identity(),
                    None,
                );
            } else {
                let st = make_stroke(2.0 * dpr, LinePattern::Solid, dpr);
                pm.stroke_path(
                    &p,
                    &solid_paint(pal.preview_head_off),
                    &st,
                    Transform::identity(),
                    None,
                );
            }
        }
    }

    if !scene.live.tool_preview_polylines.is_empty() {
        let col = scene.live.tool_preview_color.unwrap_or(pal.preview);
        let mut pb = PathBuilder::new();
        for pl in &scene.live.tool_preview_polylines {
            if pl.len() < 2 {
                continue;
            }
            let p0 = mapper.world_to_pm(pl[0]);
            pb.move_to(p0[0], p0[1]);
            for &pt in &pl[1..] {
                let pn = mapper.world_to_pm(pt);
                pb.line_to(pn[0], pn[1]);
                *drawn += 1;
            }
        }
        if let Some(p) = pb.finish() {
            let st = make_stroke(1.0 * dpr, LinePattern::Dash, dpr);
            pm.stroke_path(&p, &solid_paint(col), &st, Transform::identity(), None);
        }
    }

    if draw_snap && !scene.live.snap_markers.is_empty() {
        let mut pb = PathBuilder::new();
        let mut fill_pb = PathBuilder::new();
        let r = 5.5 * dpr;
        let half = 5.0 * dpr;
        for (i, &mp) in scene.live.snap_markers.iter().enumerate() {
            let p = mapper.world_to_pm(mp);
            let kind = scene
                .live
                .snap_marker_kinds
                .get(i)
                .copied()
                .unwrap_or(SnapKind::End);
            match kind {
                SnapKind::End => {
                    if let Some(rect) =
                        Rect::from_xywh(p[0] - half, p[1] - half, 2.0 * half, 2.0 * half)
                    {
                        pb.push_rect(rect);
                    }
                }
                SnapKind::Mid => {
                    pb.move_to(p[0], p[1] - r);
                    pb.line_to(p[0] + r, p[1] + r * 0.78);
                    pb.line_to(p[0] - r, p[1] + r * 0.78);
                    pb.close();
                }
                SnapKind::Center => {
                    push_circle(&mut pb, p[0], p[1], r);
                }
                SnapKind::Quadrant => {
                    pb.move_to(p[0], p[1] - r);
                    pb.line_to(p[0] + r, p[1]);
                    pb.line_to(p[0], p[1] + r);
                    pb.line_to(p[0] - r, p[1]);
                    pb.close();
                }
                SnapKind::Intersection => {
                    let d = r * 0.9;
                    pb.move_to(p[0] - d, p[1] - d);
                    pb.line_to(p[0] + d, p[1] + d);
                    pb.move_to(p[0] - d, p[1] + d);
                    pb.line_to(p[0] + d, p[1] - d);
                }
                SnapKind::Grid => {
                    let d = r * 0.85;
                    push_circle(&mut fill_pb, p[0], p[1], 1.8 * dpr);
                    pb.move_to(p[0] - d, p[1]);
                    pb.line_to(p[0] + d, p[1]);
                    pb.move_to(p[0], p[1] - d);
                    pb.line_to(p[0], p[1] + d);
                }
            }
        }
        if let Some(fp) = fill_pb.finish() {
            pm.fill_path(
                &fp,
                &solid_paint(pal.marker),
                tiny_skia::FillRule::Winding,
                Transform::identity(),
                None,
            );
        }
        if let Some(p) = pb.finish() {
            let st = make_stroke(1.5 * dpr, LinePattern::Solid, dpr);
            pm.stroke_path(
                &p,
                &solid_paint(pal.marker),
                &st,
                Transform::identity(),
                None,
            );
        }
    }

    if let Some(head) = scene.live.head_mm {
        let hp = mapper.world_to_pm(head);
        let mut pb = PathBuilder::new();
        push_circle(&mut pb, hp[0], hp[1], 6.0 * dpr);
        let arm = 10.0 * dpr;
        pb.move_to(hp[0] - arm, hp[1]);
        pb.line_to(hp[0] + arm, hp[1]);
        pb.move_to(hp[0], hp[1] - arm);
        pb.line_to(hp[0], hp[1] + arm);
        if let Some(p) = pb.finish() {
            let st = make_stroke(1.5 * dpr, LinePattern::Solid, dpr);
            pm.stroke_path(&p, &solid_paint(pal.head), &st, Transform::identity(), None);
        }
    }
}

fn solid_paint(c: Rgba) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color(c.to_tiny_skia());
    p.anti_alias = true;
    p
}

fn make_stroke(width_dev_px: f32, pattern: LinePattern, dpr: f32) -> Stroke {
    let arr = pattern.dash_array(width_dev_px / dpr.max(0.25));
    let dash = if arr.is_empty() {
        None
    } else {
        let scaled: Vec<f32> = arr.iter().map(|&v| v * dpr).collect();
        StrokeDash::new(scaled, 0.0)
    };
    Stroke {
        width: width_dev_px.max(0.5),
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        dash,
        ..Stroke::default()
    }
}

fn stroke_line(pm: &mut Pixmap, a: [f32; 2], b: [f32; 2], color: Rgba, stroke: &Stroke) {
    let mut pb = PathBuilder::new();
    pb.move_to(a[0], a[1]);
    pb.line_to(b[0], b[1]);
    if let Some(path) = pb.finish() {
        pm.stroke_path(
            &path,
            &solid_paint(color),
            stroke,
            Transform::identity(),
            None,
        );
    }
}

fn append_segment_path(pb: &mut PathBuilder, mapper: &DeviceMapper, seg: CanvasSegment) {
    match seg {
        CanvasSegment::Line { p0, p1 } => {
            let a = mapper.world_to_pm(p0);
            let b = mapper.world_to_pm(p1);
            pb.move_to(a[0], a[1]);
            pb.line_to(b[0], b[1]);
        }
        CanvasSegment::Arc { .. } => {
            let mut pts = Vec::with_capacity(16);
            seg.flatten_into(0.05, &mut pts);
            if pts.len() >= 2 {
                let p0 = mapper.world_to_pm(pts[0]);
                pb.move_to(p0[0], p0[1]);
                for &pt in &pts[1..] {
                    let pn = mapper.world_to_pm(pt);
                    pb.line_to(pn[0], pn[1]);
                }
            }
        }
    }
}

fn append_contour_path(
    pb: &mut PathBuilder,
    mapper: &DeviceMapper,
    segments: &[CanvasSegment],
    closed: bool,
) -> usize {
    let mut pts = Vec::with_capacity(segments.len() + 1);
    for seg in segments {
        seg.flatten_into(0.05, &mut pts);
    }
    if pts.len() < 2 {
        return 0;
    }
    let p0 = mapper.world_to_pm(pts[0]);
    pb.move_to(p0[0], p0[1]);
    for &pt in &pts[1..] {
        let pn = mapper.world_to_pm(pt);
        pb.line_to(pn[0], pn[1]);
    }
    if closed {
        pb.close();
    }
    pts.len() - 1
}

fn push_circle(pb: &mut PathBuilder, cx: f32, cy: f32, r: f32) {
    if let Some(p) = PathBuilder::from_circle(cx, cy, r) {
        pb.push_path(&p);
    }
}

fn build_raster_pixmap(raster: &RasterLayer, color: Rgba) -> Pixmap {
    let mut pm =
        Pixmap::new(raster.width as u32, raster.height as u32).expect("raster pixmap allocation");
    let data = pm.data_mut();
    for (i, &m) in raster.mask.iter().enumerate() {
        if m > 0 {
            let o = i * 4;
            data[o] = color.r;
            data[o + 1] = color.g;
            data[o + 2] = color.b;
            data[o + 3] = 255;
        }
    }
    pm
}

fn rgba_from_rgb_key(key: u32) -> Rgba {
    Rgba::rgb(
        ((key >> 16) & 0xff) as u8,
        ((key >> 8) & 0xff) as u8,
        (key & 0xff) as u8,
    )
}

fn pixmap_to_target(pm: &Pixmap) -> RenderTargetRgba {
    RenderTargetRgba {
        width: pm.width(),
        height: pm.height(),
        pixels: pm.data().to_vec(),
    }
}

/// Tiny built-in 3x5 bitmap digits for cut-order indices (zero external font dependency).
const DIGITS_3X5: [[u8; 5]; 10] = [
    [0b111, 0b101, 0b101, 0b101, 0b111], // 0
    [0b010, 0b110, 0b010, 0b010, 0b111], // 1
    [0b111, 0b001, 0b111, 0b100, 0b111], // 2
    [0b111, 0b001, 0b111, 0b001, 0b111], // 3
    [0b101, 0b101, 0b111, 0b001, 0b001], // 4
    [0b111, 0b100, 0b111, 0b001, 0b111], // 5
    [0b111, 0b100, 0b111, 0b101, 0b111], // 6
    [0b111, 0b001, 0b010, 0b010, 0b010], // 7
    [0b111, 0b101, 0b111, 0b101, 0b111], // 8
    [0b111, 0b101, 0b111, 0b001, 0b111], // 9
];

fn draw_bitmap_number(pm: &mut Pixmap, n: usize, x: f32, y: f32, color: Rgba, scale: i32) {
    let s = scale.max(1) as f32;
    let text = n.to_string();
    let mut cx = x;
    let mut pb = PathBuilder::new();
    for ch in text.bytes() {
        if !(b'0'..=b'9').contains(&ch) {
            continue;
        }
        let glyph = DIGITS_3X5[(ch - b'0') as usize];
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..3 {
                if (bits & (1 << (2 - col))) != 0 {
                    if let Some(r) =
                        Rect::from_xywh(cx + (col as f32) * s, y + (row as f32) * s, s, s)
                    {
                        pb.push_rect(r);
                    }
                }
            }
        }
        cx += 4.0 * s;
    }
    if let Some(path) = pb.finish() {
        pm.fill_path(
            &path,
            &solid_paint(color),
            tiny_skia::FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
}

#[allow(dead_code)]
fn _keep_path_import(_: Path) {}
