//! Pure-Rust headless `egui` PNG screenshot renderer & BEFORE/AFTER visual dump suite.
//!
//! Run with:
//! `RSLASER_DUMP_SCREENSHOTS=1 cargo test -p rslaser-ui --test ui_visual_screenshot_dump -- --nocapture`
//!
//! Normal `cargo test` runs skip PNG dumping when `RSLASER_DUMP_SCREENSHOTS` is unset.

use egui::epaint::{ClippedPrimitive, ImageData, Mesh, Primitive, Vertex};
use egui::{
    Color32, Context, Pos2, RawInput, Rect, TextureFilter, TextureId, TextureOptions,
    TextureWrapMode, ViewportInfo, vec2,
};
use image::{Rgba, RgbaImage};
use rslaser_diag_report::{CostRates, Ledger, ProductionRecord, RunSource, job_cost};
use rslaser_model::{
    Arc as GeomArc, Contour, Craft, Document, LayerParams, Line, Part, Point, Segment,
};
use rslaser_nest::{NestJob, NestPart, NestSheet};
use rslaser_services::plugin_manager::current_host_platform;
use rslaser_services::usermodes::UserMode;
use rslaser_ui::{AppConfig, AppTheme, RslaserApp, WorkspaceId};
use serde_json::json;
use std::collections::HashMap;
use std::f64::consts::PI;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tempfile::tempdir;

const DEFAULT_OUT_DIR: &str = "/home/dev/.gemini/antigravity-cli/brain/d1e5e69c-8f4b-4ee9-aae7-6789ca9cb14a/scratch/screenshots_after";

#[derive(Clone)]
struct SoftwareTexture {
    width: usize,
    height: usize,
    /// Premultiplied sRGBA pixels, row-major top-to-bottom.
    pixels: Vec<[u8; 4]>,
    options: TextureOptions,
}

impl SoftwareTexture {
    fn from_color_image(image: &egui::ColorImage, options: TextureOptions) -> Self {
        let width = image.width();
        let height = image.height();
        let pixels = image.pixels().iter().map(Color32::to_array).collect();
        Self {
            width,
            height,
            pixels,
            options,
        }
    }

    fn patch(&mut self, ox: usize, oy: usize, sub: &egui::ColorImage, options: TextureOptions) {
        self.options = options;
        let sw = sub.width();
        let sh = sub.height();
        let spx = sub.pixels();
        for y in 0..sh {
            let dy = oy + y;
            if dy >= self.height {
                break;
            }
            for x in 0..sw {
                let dx = ox + x;
                if dx >= self.width {
                    break;
                }
                self.pixels[dy * self.width + dx] = spx[y * sw + x].to_array();
            }
        }
    }

    #[inline]
    fn wrap_coord(coord: f32, size: usize, wrap: TextureWrapMode) -> f32 {
        if size == 0 {
            return 0.0;
        }
        let max_c = (size - 1) as f32;
        match wrap {
            TextureWrapMode::ClampToEdge => coord.clamp(0.0, max_c),
            TextureWrapMode::Repeat => coord.rem_euclid(size as f32),
            TextureWrapMode::MirroredRepeat => {
                let period = 2.0 * size as f32;
                let t = coord.rem_euclid(period);
                if t <= size as f32 {
                    t.clamp(0.0, max_c)
                } else {
                    (period - t).clamp(0.0, max_c)
                }
            }
        }
    }

    #[inline]
    fn texel(&self, ix: usize, iy: usize) -> [f32; 4] {
        let p = self.pixels[iy.min(self.height - 1) * self.width + ix.min(self.width - 1)];
        [
            p[0] as f32 * (1.0 / 255.0),
            p[1] as f32 * (1.0 / 255.0),
            p[2] as f32 * (1.0 / 255.0),
            p[3] as f32 * (1.0 / 255.0),
        ]
    }

    #[inline]
    fn sample(&self, u: f32, v: f32) -> [f32; 4] {
        if self.width == 0 || self.height == 0 {
            return [1.0, 1.0, 1.0, 1.0];
        }
        let filter = self.options.magnification;
        match filter {
            TextureFilter::Nearest => {
                let fx = Self::wrap_coord(
                    u * self.width as f32 - 0.5,
                    self.width,
                    self.options.wrap_mode,
                );
                let fy = Self::wrap_coord(
                    v * self.height as f32 - 0.5,
                    self.height,
                    self.options.wrap_mode,
                );
                let ix = fx.round().clamp(0.0, (self.width - 1) as f32) as usize;
                let iy = fy.round().clamp(0.0, (self.height - 1) as f32) as usize;
                self.texel(ix, iy)
            }
            TextureFilter::Linear => {
                let fx = Self::wrap_coord(
                    u * self.width as f32 - 0.5,
                    self.width,
                    self.options.wrap_mode,
                );
                let fy = Self::wrap_coord(
                    v * self.height as f32 - 0.5,
                    self.height,
                    self.options.wrap_mode,
                );
                let x0 = fx.floor().max(0.0) as usize;
                let y0 = fy.floor().max(0.0) as usize;
                let x1 = (x0 + 1).min(self.width - 1);
                let y1 = (y0 + 1).min(self.height - 1);
                let tx = (fx - x0 as f32).clamp(0.0, 1.0);
                let ty = (fy - y0 as f32).clamp(0.0, 1.0);
                let c00 = self.texel(x0, y0);
                let c10 = self.texel(x1, y0);
                let c01 = self.texel(x0, y1);
                let c11 = self.texel(x1, y1);
                let mut out = [0.0f32; 4];
                for ch in 0..4 {
                    let top = c00[ch] + (c10[ch] - c00[ch]) * tx;
                    let bot = c01[ch] + (c11[ch] - c01[ch]) * tx;
                    out[ch] = top + (bot - top) * ty;
                }
                out
            }
        }
    }
}

struct SoftwareRenderer {
    textures: HashMap<TextureId, SoftwareTexture>,
    callbacks_seen: usize,
}

impl SoftwareRenderer {
    fn new() -> Self {
        Self {
            textures: HashMap::new(),
            callbacks_seen: 0,
        }
    }

    fn apply_textures_set(&mut self, delta: &egui::TexturesDelta) {
        for (id, deltas) in &delta.set {
            for image_delta in deltas {
                let ImageData::Color(color_img) = &image_delta.image;
                match image_delta.pos {
                    Some([ox, oy]) => {
                        if let Some(tex) = self.textures.get_mut(id) {
                            tex.patch(ox, oy, color_img.as_ref(), image_delta.options);
                        } else {
                            let tex = SoftwareTexture::from_color_image(
                                color_img.as_ref(),
                                image_delta.options,
                            );
                            self.textures.insert(*id, tex);
                        }
                    }
                    None => {
                        let tex = SoftwareTexture::from_color_image(
                            color_img.as_ref(),
                            image_delta.options,
                        );
                        self.textures.insert(*id, tex);
                    }
                }
            }
        }
    }

    fn apply_textures_free(&mut self, delta: &egui::TexturesDelta) {
        for id in &delta.free {
            self.textures.remove(id);
        }
    }

    fn render_primitives(
        &mut self,
        width_px: u32,
        height_px: u32,
        pixels_per_point: f32,
        primitives: &[ClippedPrimitive],
        clear_rgba: [u8; 4],
    ) -> RgbaImage {
        let w = width_px as usize;
        let h = height_px as usize;
        // Premultiplied sRGBA framebuffer initialized opaque.
        let mut fb = vec![
            [
                clear_rgba[0] as f32 * (1.0 / 255.0),
                clear_rgba[1] as f32 * (1.0 / 255.0),
                clear_rgba[2] as f32 * (1.0 / 255.0),
                clear_rgba[3] as f32 * (1.0 / 255.0),
            ];
            w * h
        ];

        for cp in primitives {
            let clip_min_x = (cp.clip_rect.min.x * pixels_per_point).floor().max(0.0) as i32;
            let clip_min_y = (cp.clip_rect.min.y * pixels_per_point).floor().max(0.0) as i32;
            let clip_max_x = (cp.clip_rect.max.x * pixels_per_point).ceil().min(w as f32) as i32;
            let clip_max_y = (cp.clip_rect.max.y * pixels_per_point).ceil().min(h as f32) as i32;
            if clip_min_x >= clip_max_x || clip_min_y >= clip_max_y {
                continue;
            }
            match &cp.primitive {
                Primitive::Mesh(mesh) => {
                    self.rasterize_mesh(
                        mesh,
                        pixels_per_point,
                        [clip_min_x, clip_min_y, clip_max_x, clip_max_y],
                        w,
                        &mut fb,
                    );
                }
                Primitive::Callback(_) => {
                    self.callbacks_seen += 1;
                }
                Primitive::Clear(rect) => {
                    let x0 = (rect.min.x * pixels_per_point)
                        .floor()
                        .max(clip_min_x as f32) as i32;
                    let y0 = (rect.min.y * pixels_per_point)
                        .floor()
                        .max(clip_min_y as f32) as i32;
                    let x1 = (rect.max.x * pixels_per_point)
                        .ceil()
                        .min(clip_max_x as f32) as i32;
                    let y1 = (rect.max.y * pixels_per_point)
                        .ceil()
                        .min(clip_max_y as f32) as i32;
                    for py in y0..y1 {
                        let row = py as usize * w;
                        for px in x0..x1 {
                            fb[row + px as usize] = [0.0, 0.0, 0.0, 0.0];
                        }
                    }
                }
            }
        }

        let mut img = RgbaImage::new(width_px, height_px);
        for y in 0..h {
            for x in 0..w {
                let p = fb[y * w + x];
                let a = p[3].clamp(0.0, 1.0);
                // Convert premultiplied sRGBA to straight sRGBA PNG pixel (opaque backdrop keeps a=1).
                let (r, g, b) = if a > 1e-4 && a < 0.9999 {
                    (
                        (p[0] / a).clamp(0.0, 1.0),
                        (p[1] / a).clamp(0.0, 1.0),
                        (p[2] / a).clamp(0.0, 1.0),
                    )
                } else {
                    (
                        p[0].clamp(0.0, 1.0),
                        p[1].clamp(0.0, 1.0),
                        p[2].clamp(0.0, 1.0),
                    )
                };
                img.put_pixel(
                    x as u32,
                    y as u32,
                    Rgba([
                        (r * 255.0 + 0.5) as u8,
                        (g * 255.0 + 0.5) as u8,
                        (b * 255.0 + 0.5) as u8,
                        (a * 255.0 + 0.5) as u8,
                    ]),
                );
            }
        }
        img
    }

    fn rasterize_mesh(
        &self,
        mesh: &Mesh,
        ppp: f32,
        clip: [i32; 4],
        fb_w: usize,
        fb: &mut [[f32; 4]],
    ) {
        if mesh.indices.len() < 3 || mesh.vertices.is_empty() {
            return;
        }
        let tex = self.textures.get(&mesh.texture_id);
        let [cmin_x, cmin_y, cmax_x, cmax_y] = clip;

        for tri in mesh.indices.chunks_exact(3) {
            let v0 = &mesh.vertices[tri[0] as usize];
            let v1 = &mesh.vertices[tri[1] as usize];
            let v2 = &mesh.vertices[tri[2] as usize];
            rasterize_triangle(
                v0, v1, v2, ppp, tex, cmin_x, cmin_y, cmax_x, cmax_y, fb_w, fb,
            );
        }
    }
}

#[inline]
fn edge_fn(a: Pos2, b: Pos2, c: Pos2) -> f32 {
    (c.x - a.x) * (b.y - a.y) - (c.y - a.y) * (b.x - a.x)
}

#[inline]
fn is_top_left(a: Pos2, b: Pos2) -> bool {
    let dy = b.y - a.y;
    let dx = b.x - a.x;
    // Standard Y-down screen-space top-left rule for positive signed area:
    // edge goes left-to-right horizontally (top edge) or upward (left edge).
    (dy == 0.0 && dx > 0.0) || dy < 0.0
}

#[inline]
fn color_to_f32(c: Color32) -> [f32; 4] {
    let a = c.to_array();
    [
        a[0] as f32 * (1.0 / 255.0),
        a[1] as f32 * (1.0 / 255.0),
        a[2] as f32 * (1.0 / 255.0),
        a[3] as f32 * (1.0 / 255.0),
    ]
}

#[allow(clippy::too_many_arguments)]
fn rasterize_triangle(
    va: &Vertex,
    vb: &Vertex,
    vc: &Vertex,
    ppp: f32,
    tex: Option<&SoftwareTexture>,
    cmin_x: i32,
    cmin_y: i32,
    cmax_x: i32,
    cmax_y: i32,
    fb_w: usize,
    fb: &mut [[f32; 4]],
) {
    let p0 = Pos2::new(va.pos.x * ppp, va.pos.y * ppp);
    let mut p1 = Pos2::new(vb.pos.x * ppp, vb.pos.y * ppp);
    let mut p2 = Pos2::new(vc.pos.x * ppp, vc.pos.y * ppp);
    let v0 = *va;
    let mut v1 = *vb;
    let mut v2 = *vc;

    let mut area = edge_fn(p0, p1, p2);
    if area.abs() < 1e-6 {
        return;
    }
    if area < 0.0 {
        std::mem::swap(&mut p1, &mut p2);
        std::mem::swap(&mut v1, &mut v2);
        area = -area;
    }
    let inv_area = 1.0 / area;

    let min_x = p0.x.min(p1.x).min(p2.x).floor().max(cmin_x as f32) as i32;
    let min_y = p0.y.min(p1.y).min(p2.y).floor().max(cmin_y as f32) as i32;
    let max_x = p0.x.max(p1.x).max(p2.x).ceil().min(cmax_x as f32) as i32;
    let max_y = p0.y.max(p1.y).max(p2.y).ceil().min(cmax_y as f32) as i32;
    if min_x >= max_x || min_y >= max_y {
        return;
    }

    let c0 = color_to_f32(v0.color);
    let c1 = color_to_f32(v1.color);
    let c2 = color_to_f32(v2.color);

    // Fast path for flat-colored, uniform-UV triangles (solid panels, rects, lines).
    let flat_color = v0.color == v1.color && v1.color == v2.color;
    let uniform_uv = (v0.uv.x - v1.uv.x).abs() < 1e-6
        && (v0.uv.y - v1.uv.y).abs() < 1e-6
        && (v1.uv.x - v2.uv.x).abs() < 1e-6
        && (v1.uv.y - v2.uv.y).abs() < 1e-6;
    let const_texel = if uniform_uv {
        Some(tex.map_or([1.0, 1.0, 1.0, 1.0], |t| t.sample(v0.uv.x, v0.uv.y)))
    } else {
        None
    };

    let tl0 = is_top_left(p1, p2);
    let tl1 = is_top_left(p2, p0);
    let tl2 = is_top_left(p0, p1);
    let eps0 = if tl0 { 0.0 } else { -1e-4 };
    let eps1 = if tl1 { 0.0 } else { -1e-4 };
    let eps2 = if tl2 { 0.0 } else { -1e-4 };

    // Use top-left rule for solid opaque/translucent edge seams.
    let e0_dx = p2.y - p1.y;
    let e1_dx = p0.y - p2.y;
    let e2_dx = p1.y - p0.y;
    let _ = (e0_dx, e1_dx, e2_dx);

    for py in min_y..max_y {
        let sy = py as f32 + 0.5;
        let row_off = py as usize * fb_w;
        for px in min_x..max_x {
            let p = Pos2::new(px as f32 + 0.5, sy);
            // Positive area when (p1-p0)x(p2-p0) > 0:
            let w0 = edge_fn(p1, p2, p);
            let w1 = edge_fn(p2, p0, p);
            let w2 = edge_fn(p0, p1, p);
            if w0 < eps0 || w1 < eps1 || w2 < eps2 {
                continue;
            }
            // Also avoid double-blending exact shared non-top-left edges.
            if (w0 == 0.0 && !tl0) || (w1 == 0.0 && !tl1) || (w2 == 0.0 && !tl2) {
                continue;
            }

            let b0 = w0 * inv_area;
            let b1 = w1 * inv_area;
            let b2 = w2 * inv_area;

            let (vc_rgba, t_rgba) = if flat_color && let Some(ct) = const_texel {
                (c0, ct)
            } else {
                let vr = if flat_color {
                    c0
                } else {
                    [
                        c0[0] * b0 + c1[0] * b1 + c2[0] * b2,
                        c0[1] * b0 + c1[1] * b1 + c2[1] * b2,
                        c0[2] * b0 + c1[2] * b1 + c2[2] * b2,
                        c0[3] * b0 + c1[3] * b1 + c2[3] * b2,
                    ]
                };
                let tr = if let Some(ct) = const_texel {
                    ct
                } else if let Some(t) = tex {
                    let u = v0.uv.x * b0 + v1.uv.x * b1 + v2.uv.x * b2;
                    let v = v0.uv.y * b0 + v1.uv.y * b1 + v2.uv.y * b2;
                    t.sample(u, v)
                } else {
                    [1.0, 1.0, 1.0, 1.0]
                };
                (vr, tr)
            };

            let src_r = vc_rgba[0] * t_rgba[0];
            let src_g = vc_rgba[1] * t_rgba[1];
            let src_b = vc_rgba[2] * t_rgba[2];
            let src_a = vc_rgba[3] * t_rgba[3];
            if src_a <= 0.0 && src_r <= 0.0 && src_g <= 0.0 && src_b <= 0.0 {
                continue;
            }

            let dst = &mut fb[row_off + px as usize];
            if src_a >= 0.9999 {
                *dst = [src_r, src_g, src_b, 1.0];
            } else {
                let inv_a = 1.0 - src_a;
                dst[0] = src_r + dst[0] * inv_a;
                dst[1] = src_g + dst[1] * inv_a;
                dst[2] = src_b + dst[2] * inv_a;
                dst[3] = src_a + dst[3] * inv_a;
            }
        }
    }
}

struct HeadlessSession {
    ctx: Context,
    renderer: SoftwareRenderer,
    width: u32,
    height: u32,
    ppp: f32,
    frame_idx: u64,
}

impl HeadlessSession {
    fn new(width: u32, height: u32) -> Self {
        let ctx = Context::default();
        let ppp = 1.0;
        ctx.set_pixels_per_point(ppp);
        Self {
            ctx,
            renderer: SoftwareRenderer::new(),
            width,
            height,
            ppp,
            frame_idx: 0,
        }
    }

    fn make_raw_input(&mut self) -> RawInput {
        self.frame_idx += 1;
        let mut raw = RawInput::default();
        raw.screen_rect = Some(Rect::from_min_size(
            Pos2::ZERO,
            vec2(self.width as f32 / self.ppp, self.height as f32 / self.ppp),
        ));
        raw.time = Some(self.frame_idx as f64 * (1.0 / 60.0));
        raw.predicted_dt = 1.0 / 60.0;
        let mut vp = ViewportInfo::default();
        vp.native_pixels_per_point = Some(self.ppp);
        raw.viewports.insert(raw.viewport_id, vp);
        raw
    }

    fn step(&mut self, app: &mut RslaserApp, rasterize: bool) -> Option<RgbaImage> {
        let raw = self.make_raw_input();
        let mut full_output = self.ctx.run_ui(raw, |ui| {
            app.render_frame(ui);
        });
        self.renderer
            .apply_textures_set(&full_output.textures_delta);
        let img = if rasterize {
            let primitives = self
                .ctx
                .tessellate(full_output.shapes, full_output.pixels_per_point);
            Some(self.renderer.render_primitives(
                self.width,
                self.height,
                full_output.pixels_per_point,
                &primitives,
                [18, 20, 24, 255],
            ))
        } else {
            None
        };
        self.renderer
            .apply_textures_free(&full_output.textures_delta);
        full_output.textures_delta.clear();
        img
    }

    fn run_and_save(&mut self, app: &mut RslaserApp, frames: usize, out_path: &Path) {
        let mut last = None;
        for i in 0..frames {
            let is_last = i + 1 == frames;
            let img = self.step(app, is_last);
            if is_last {
                last = img;
            }
        }
        let img = last.expect("expected rendered image");
        img.save(out_path)
            .unwrap_or_else(|e| panic!("failed to save {}: {e}", out_path.display()));
        eprintln!(
            "saved {} ({}x{}, callbacks_seen={})",
            out_path.display(),
            img.width(),
            img.height(),
            self.renderer.callbacks_seen
        );
    }
}

fn new_app(data_dir: &Path, plugins_dir: Option<PathBuf>) -> RslaserApp {
    RslaserApp::new(AppConfig {
        theme: AppTheme::Dark,
        user_mode: UserMode::Engineer,
        demo_mode: false,
        simulator_mode: true,
        data_dir: Some(data_dir.to_path_buf()),
        plugins_dir,
        restore_enabled_plugins: false,
        ..AppConfig::default()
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

fn make_two_parts_with_holes_doc(with_third_layer: bool) -> Document {
    let mut doc = Document::default();

    let mut l0 = LayerParams::new(0);
    l0.speed = 35.0;
    l0.power_pct = 100.0;
    l0.gas = 1;
    doc.layers.insert(0, l0);

    let mut l1 = LayerParams::new(1);
    l1.speed = 65.0;
    l1.power_pct = 85.0;
    l1.gas = 2;
    doc.layers.insert(1, l1);

    if with_third_layer {
        let mut l2 = LayerParams::new(2);
        l2.speed = 110.0;
        l2.power_pct = 55.0;
        l2.gas = 0;
        doc.layers.insert(2, l2);
    }

    // Part 1: Mounting bracket plate (240x150) with 4 bolt holes, Arc lead-in + Line+Arc lead-out.
    let mut c0 = Craft::default();
    c0.layer = 0;
    c0.lead_in.kind = 2;
    c0.lead_in.length = 6.0;
    c0.lead_in.angle_deg = 90.0;
    c0.lead_in.radius = 6.0;
    c0.lead_out.kind = 3;
    c0.lead_out.length = 5.0;
    c0.lead_out.angle_deg = 90.0;
    c0.lead_out.radius = 2.0;
    let mut p1 = Part::new(
        "Mounting_Bracket_SS304",
        vec![
            rect_contour(40.0, 40.0, 240.0, 150.0),
            circle_contour(75.0, 75.0, 14.0),
            circle_contour(245.0, 75.0, 14.0),
            circle_contour(245.0, 155.0, 14.0),
            circle_contour(75.0, 155.0, 14.0),
            circle_contour(160.0, 115.0, 24.0),
        ],
        c0,
    );
    p1.uid = 1;
    p1.layer = Some(0);
    doc.parts.push(p1);

    // Part 2: Flange ring (OD 170, ID 84) with 2 mounting holes on layer 1, Arc lead-in + Line+Arc lead-out.
    let mut c1 = Craft::default();
    c1.layer = 1;
    c1.lead_in.kind = 2;
    c1.lead_in.length = 6.0;
    c1.lead_in.angle_deg = 90.0;
    c1.lead_in.radius = 6.0;
    c1.lead_out.kind = 3;
    c1.lead_out.length = 5.0;
    c1.lead_out.angle_deg = 90.0;
    c1.lead_out.radius = 2.0;
    let mut p2 = Part::new(
        "Flange_Ring_170mm",
        vec![
            circle_contour(420.0, 115.0, 85.0),
            circle_contour(420.0, 115.0, 42.0),
            circle_contour(358.0, 115.0, 9.0),
            circle_contour(482.0, 115.0, 9.0),
        ],
        c1,
    );
    p2.uid = 2;
    p2.layer = Some(1);
    doc.parts.push(p2);

    if with_third_layer {
        let mut c2 = Craft::default();
        c2.layer = 2;
        let mut p3 = Part::new(
            "Gusset_Al5052_2mm",
            vec![rect_contour(60.0, 230.0, 180.0, 100.0)],
            c2,
        );
        p3.uid = 3;
        p3.layer = Some(2);
        doc.parts.push(p3);
    }

    doc
}

fn load_populated_design(app: &mut RslaserApp, with_third_layer: bool) {
    *app.document_mut() = make_two_parts_with_holes_doc(with_third_layer);
    app.canvas_mut().scene.options.show_toolpath = true;
    app.canvas_mut().scene.options.show_leads = true;
    app.canvas_mut().scene.options.show_start = true;
    app.canvas_mut().scene.options.show_direction = true;
    app.canvas_mut().scene.options.show_move_path = true;
    app.sync_document_to_scene();
    app.canvas_mut().select_parts(&[0], false);
    if let Some(p) = app.document_mut().parts.get_mut(0) {
        p.selected = true;
    }
}

fn populate_nest_job(app: &mut RslaserApp) {
    let mut nest_craft = Craft::default();
    nest_craft.layer = 0;
    nest_craft.lead_in.kind = 2; // Arc lead-in
    nest_craft.lead_in.length = 10.0;
    nest_craft.lead_in.angle_deg = 90.0;
    nest_craft.lead_in.radius = 10.0;
    nest_craft.lead_out.kind = 3; // Line+Arc lead-out
    nest_craft.lead_out.length = 8.0;
    nest_craft.lead_out.angle_deg = 90.0;
    nest_craft.lead_out.radius = 3.5;

    let mut l0 = LayerParams::new(0);
    l0.speed = 35.0;
    l0.power_pct = 100.0;
    l0.gas = 2; // N2
    app.document_mut().layers.insert(0, l0);

    let bracket = Part::new(
        "Bracket_SS304",
        vec![
            rect_contour(0.0, 0.0, 240.0, 150.0),
            circle_contour(40.0, 40.0, 12.0),
            circle_contour(200.0, 40.0, 12.0),
            circle_contour(200.0, 110.0, 12.0),
            circle_contour(40.0, 110.0, 12.0),
        ],
        nest_craft.clone(),
    );
    let flange = Part::new(
        "Flange_Ring",
        vec![
            circle_contour(85.0, 85.0, 85.0),
            circle_contour(85.0, 85.0, 42.0),
        ],
        nest_craft.clone(),
    );
    let gusset = Part::new(
        "Gusset_Plate",
        vec![rect_contour(0.0, 0.0, 180.0, 100.0)],
        nest_craft,
    );

    *app.nest_job_mut() = NestJob {
        parts: vec![
            NestPart {
                id: 1,
                name: "Bracket_SS304".to_string(),
                parts: vec![bracket],
                quantity: 6,
                allow_mirror: false,
                rotations_deg: vec![0.0, 90.0, 180.0, 270.0],
                allow_in_hole: false,
            },
            NestPart {
                id: 2,
                name: "Flange_Ring".to_string(),
                parts: vec![flange],
                quantity: 4,
                allow_mirror: false,
                rotations_deg: vec![0.0],
                allow_in_hole: false,
            },
            NestPart {
                id: 3,
                name: "Gusset_Plate".to_string(),
                parts: vec![gusset],
                quantity: 5,
                allow_mirror: false,
                rotations_deg: vec![0.0, 90.0],
                allow_in_hole: true,
            },
        ],
        sheets: vec![NestSheet {
            id: 1,
            name: "SS304_3mm_1500x1000".to_string(),
            width: 1500.0,
            height: 1000.0,
            quantity: 2,
            boundary: None,
            holes: vec![],
        }],
        result: Default::default(),
    };
    app.run_nesting();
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

fn seed_orders_via_csv(app: &mut RslaserApp, dir: &Path) {
    let dxf_a = dir.join("bracket_ss304.dxf");
    let dxf_b = dir.join("flange_al5052.dxf");
    let dxf_c = dir.join("gusset_s235.dxf");
    write_simple_dxf(&dxf_a, 240.0, 150.0);
    write_simple_dxf(&dxf_b, 170.0, 170.0);
    write_simple_dxf(&dxf_c, 180.0, 100.0);

    let csv_path = dir.join("orders_sample.csv");
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    let body = format!(
        "Datei;Menge;Werkstoff;Stärke;Kunde;Auftrag;Termin;Prio\n\
{};12;SS304;3,0;Acme Robotics;AUF-900;31.12.2026;urgent\n\
{};8;Al5052;2,0;Nordic Aero;AUF-901;15.01.2027;high\n\
{};20;S235;5,0;Helios GmbH;AUF-902;28.01.2027;normal\n",
        dxf_a.display(),
        dxf_b.display(),
        dxf_c.display(),
    );
    bytes.extend_from_slice(body.as_bytes());
    std::fs::write(&csv_path, &bytes).expect("write orders CSV");

    app.set_workspace(WorkspaceId::Nest);
    app.workspaces.nest.sub_tab = 1;
    app.enqueue_file_dialog_paths([csv_path]);
    assert!(app.dispatch_command("orders.import_csv"));
}

fn seed_report_ledger(data_dir: &Path) {
    let report_dir = data_dir.join("Report");
    let ledger = Ledger::open(&report_dir).expect("open Report ledger");
    let rates = CostRates::default();
    let now_s = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("unix epoch")
        .as_secs_f64();
    let base = (now_s / 86_400.0).floor() * 86_400.0 + 36_000.0;

    let samples = [
        (
            "Bracket_Batch_01",
            0.0,
            420.0,
            18.4,
            24,
            "SS304",
            3.0,
            0.72,
            0,
        ),
        (
            "Flange_Batch_02",
            86_400.0,
            310.0,
            14.2,
            16,
            "Al5052",
            2.0,
            0.65,
            1,
        ),
        (
            "Frame_Plate_03",
            172_800.0,
            610.0,
            29.8,
            38,
            "S235",
            5.0,
            0.78,
            0,
        ),
        (
            "Cover_Sheet_04",
            259_200.0,
            280.0,
            11.7,
            12,
            "SS304",
            1.5,
            0.61,
            0,
        ),
        (
            "Gusset_Run_05",
            345_600.0,
            505.0,
            22.1,
            30,
            "SS304",
            3.0,
            0.69,
            0,
        ),
    ];
    for (name, offset_s, dur, cut_m, pierces, mat, thk, util, alarms) in samples {
        let start = base - offset_s;
        let mut r = ProductionRecord {
            start,
            end: start + dur,
            name: name.to_string(),
            path: format!("/jobs/{name}.dxf"),
            mode: "process".to_string(),
            ok: true,
            reason: "done".to_string(),
            duration_s: dur,
            est_s: dur * 0.96,
            cut_m,
            move_m: 4.2,
            pierces,
            width_mm: 1500.0,
            height_mm: 1000.0,
            material: mat.to_string(),
            thickness_mm: thk,
            utilisation: util,
            alarms,
            source: RunSource::Real,
            ..ProductionRecord::default()
        };
        r.cost = Some(job_cost(&r, &rates));
        ledger.append_job(&r).expect("append job");
    }
}

fn build_mock_onshape_rsplugin(tmp: &Path) -> PathBuf {
    let manifest_path = tmp.join("rslaser-plugin.toml");
    let script_path = tmp.join("onshape_mock.sh");
    let bundle_path = tmp.join("onshape-mock-0.1.0.rsplugin");
    let platform = current_host_platform();

    let manifest = format!(
        r#"[plugin]
id = "onshape_mock"
name = "Onshape CAD Importer"
version = "0.2.0"
entry = "onshape_mock.sh"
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
                    ]},
                    {"closed": true, "segments": [
                        {"arc": {"start": {"x": 214.0, "y": 40.0}, "end": {"x": 186.0, "y": 40.0}, "center": {"x": 200.0, "y": 40.0}, "cw": false}},
                        {"arc": {"start": {"x": 186.0, "y": 40.0}, "end": {"x": 214.0, "y": 40.0}, "center": {"x": 200.0, "y": 40.0}, "cw": false}}
                    ]},
                    {"closed": true, "segments": [
                        {"arc": {"start": {"x": 144.0, "y": 75.0}, "end": {"x": 96.0, "y": 75.0}, "center": {"x": 120.0, "y": 75.0}, "cw": false}},
                        {"arc": {"start": {"x": 96.0, "y": 75.0}, "end": {"x": 144.0, "y": 75.0}, "center": {"x": 120.0, "y": 75.0}, "cw": false}}
                    ]}
                ],
                "width_mm": 240.0,
                "height_mm": 150.0,
                "hole_count": 3,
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
    let esc_single = |s: &str| s.replace('\'', "'\\''");
    let meta_str = esc_single(&serde_json::to_string(&metadata).unwrap());
    let panel_res_str = esc_single(&serde_json::to_string(&panel_json_str).unwrap());

    let script = format!(
        r#"#!/bin/sh
while IFS= read -r line; do
  req_id=$(printf '%s\n' "$line" | sed -n 's/.*"req_id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"op":"describe"'*)
      printf '{{"op":"response","req_id":%s,"ok":true,"metadata":%s}}\n' "$req_id" '{meta_str}'
      ;;
    *'"op":"activate"'*)
      printf '{{"op":"response","req_id":%s,"ok":true}}\n' "$req_id"
      ;;
    *'"op":"render_workspace"'*|*'"op":"ui_event"'*)
      printf '{{"op":"response","req_id":%s,"ok":true,"result_json":%s}}\n' "$req_id" '{panel_res_str}'
      ;;
    *'"op":"shutdown"'*)
      exit 0
      ;;
  esac
done
"#
    );
    std::fs::write(&script_path, script).expect("write mock plugin script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&script_path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script_path, perms).unwrap();
    }

    let packer = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../sdk/rsplugin-packer/target/release/rsplugin-packer");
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
            script_path.to_str().unwrap(),
            "--entry-name",
            "onshape_mock.sh",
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

#[test]
fn dump_before_screenshots() {
    if std::env::var_os("RSLASER_DUMP_SCREENSHOTS").is_none() {
        eprintln!("Skipping screenshot dump (set RSLASER_DUMP_SCREENSHOTS=1 to run).");
        return;
    }

    let out_dir = PathBuf::from(
        std::env::var("RSLASER_SCREENSHOT_OUT_DIR")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_OUT_DIR.to_string()),
    );
    std::fs::create_dir_all(&out_dir).expect("create screenshot output directory");

    // 1. Design empty (1280x800)
    {
        let dir = tempdir().unwrap();
        let mut app = new_app(dir.path(), None);
        app.set_workspace(WorkspaceId::Design);
        let mut sess = HeadlessSession::new(1280, 800);
        sess.run_and_save(&mut app, 3, &out_dir.join("01_design_empty.png"));
    }

    // 2. Design populated (1280x800, 2 parts with holes, 1 selected, toolpath + lead-in enabled)
    {
        let dir = tempdir().unwrap();
        let mut app = new_app(dir.path(), None);
        load_populated_design(&mut app, false);
        app.set_workspace(WorkspaceId::Design);
        let mut sess = HeadlessSession::new(1280, 800);
        sess.run_and_save(&mut app, 3, &out_dir.join("02_design_populated.png"));
    }

    // 3. Design narrow (1024x720, populated)
    {
        let dir = tempdir().unwrap();
        let mut app = new_app(dir.path(), None);
        load_populated_design(&mut app, false);
        app.set_workspace(WorkspaceId::Design);
        let mut sess = HeadlessSession::new(1024, 720);
        sess.run_and_save(&mut app, 3, &out_dir.join("03_design_narrow_1024.png"));
    }

    // 4. Process (1280x800, 3 layers & material library visible)
    {
        let dir = tempdir().unwrap();
        let mut app = new_app(dir.path(), None);
        load_populated_design(&mut app, true);
        app.set_workspace(WorkspaceId::Process);
        app.workspaces.process.sub_tab = 0;
        let mut sess = HeadlessSession::new(1280, 800);
        sess.run_and_save(&mut app, 3, &out_dir.join("04_process.png"));
    }

    // 5. Nest empty (1280x800)
    {
        let dir = tempdir().unwrap();
        let mut app = new_app(dir.path(), None);
        app.set_workspace(WorkspaceId::Nest);
        app.workspaces.nest.sub_tab = 0;
        let mut sess = HeadlessSession::new(1280, 800);
        sess.run_and_save(&mut app, 3, &out_dir.join("05_nest_empty.png"));
    }

    // 6. Nest populated (1280x800, parts + nested sheet result)
    {
        let dir = tempdir().unwrap();
        let mut app = new_app(dir.path(), None);
        populate_nest_job(&mut app);
        app.set_workspace(WorkspaceId::Nest);
        app.workspaces.nest.sub_tab = 0;
        let mut sess = HeadlessSession::new(1280, 800);
        sess.run_and_save(&mut app, 3, &out_dir.join("06_nest_populated.png"));
    }

    // 7. Nest -> Orders sub-tab (1280x800)
    {
        let dir = tempdir().unwrap();
        let mut app = new_app(dir.path(), None);
        seed_orders_via_csv(&mut app, dir.path());
        let mut sess = HeadlessSession::new(1280, 800);
        sess.run_and_save(&mut app, 3, &out_dir.join("07_nest_orders.png"));
    }

    // 8. Run populated (1280x800)
    {
        let dir = tempdir().unwrap();
        let mut app = new_app(dir.path(), None);
        load_populated_design(&mut app, true);
        app.set_workspace(WorkspaceId::Run);
        let mut sess = HeadlessSession::new(1280, 800);
        sess.run_and_save(&mut app, 3, &out_dir.join("08_run_populated.png"));
    }

    // 9. Machine (1280x800)
    {
        let dir = tempdir().unwrap();
        let mut app = new_app(dir.path(), None);
        app.set_workspace(WorkspaceId::Machine);
        let mut sess = HeadlessSession::new(1280, 800);
        sess.run_and_save(&mut app, 3, &out_dir.join("09_machine.png"));
    }

    // 10. Report (1280x800)
    {
        let dir = tempdir().unwrap();
        seed_report_ledger(dir.path());
        let mut app = new_app(dir.path(), None);
        app.set_workspace(WorkspaceId::Report);
        let mut sess = HeadlessSession::new(1280, 800);
        sess.run_and_save(&mut app, 3, &out_dir.join("10_report.png"));
    }

    // 11 & 12. Two-column RichUiPanelSpec Onshape-style modal at Frame 2 and Frame 40
    {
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

        // Wait for the background native-ipc worker to deliver its initial panel before Frame 1.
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

        // Open the modal on a fresh context so Frame 1 is the very first rendered modal frame.
        app.open_plugin_workspace("onshape_mock".to_string(), "ws_onshape".to_string());
        let modal_id = egui::Id::unique(("plugin_workspace_modal", "onshape_mock", "ws_onshape"));
        let mut sess = HeadlessSession::new(1280, 800);

        let mut width_f02 = None;
        let mut width_f40 = None;
        for frame in 1..=40 {
            let save_path = match frame {
                2 => Some(out_dir.join("11_onshape_modal_frame02.png")),
                40 => Some(out_dir.join("12_onshape_modal_frame40.png")),
                _ => None,
            };
            let img = sess.step(&mut app, save_path.is_some());
            let rect = sess.ctx.memory(|m| m.area_rect(modal_id));
            if matches!(frame, 1 | 2 | 3 | 5 | 10 | 20 | 30 | 40) {
                eprintln!(
                    "onshape modal frame {frame:02}: area_rect={rect:?} width={:?} height={:?}",
                    rect.map(|r| r.width()),
                    rect.map(|r| r.height())
                );
            }
            if frame == 2 {
                width_f02 = rect.map(|r| r.width());
            } else if frame == 40 {
                width_f40 = rect.map(|r| r.height()).map(|_| rect.unwrap().width());
            }
            if let Some(p) = save_path {
                let img = img.expect("expected modal image");
                img.save(&p)
                    .unwrap_or_else(|e| panic!("failed to save {}: {e}", p.display()));
                eprintln!("saved {} ({}x{})", p.display(), img.width(), img.height());
            }
        }
        eprintln!(
            "ONSHAPE MODAL WIDTH SUMMARY: frame_02={width_f02:?} px, frame_40={width_f40:?} px, delta={:?} px",
            width_f02.zip(width_f40).map(|(a, b)| b - a)
        );
    }

    // 13. Lead-In / Lead-Out Settings modal (1280x800, opened via craft.lead)
    {
        let dir = tempdir().unwrap();
        let mut app = new_app(dir.path(), None);
        load_populated_design(&mut app, false);
        app.set_workspace(WorkspaceId::Design);
        assert!(app.dispatch_command("craft.lead"));
        let mut sess = HeadlessSession::new(1280, 800);
        sess.run_and_save(&mut app, 25, &out_dir.join("13_lead_lines_modal.png"));
    }

    // 14. Nest in Imperial units (in / in/min / psi) with Process & Arc Leads visible on 48x36 in sheet
    {
        let dir = tempdir().unwrap();
        let mut app = new_app(dir.path(), None);
        populate_nest_job(&mut app);
        app.nest_job_mut().sheets[0].name = "SS304_48x36in".to_string();
        app.nest_job_mut().sheets[0].width = 1219.2; // exact 48 in
        app.nest_job_mut().sheets[0].height = 914.4; // exact 36 in
        app.workspaces.nest.sheet_width_mm = 1219.2;
        app.workspaces.nest.sheet_height_mm = 914.4;
        app.run_nesting();
        app.set_units_config(rslaser_services::config::UnitsConfig {
            length: "in".to_string(),
            speed: "in/min".to_string(),
            pressure: "psi".to_string(),
        });
        app.set_workspace(WorkspaceId::Nest);
        app.workspaces.nest.sub_tab = 0;
        let mut sess = HeadlessSession::new(1280, 800);
        sess.run_and_save(
            &mut app,
            4,
            &out_dir.join("14_nest_imperial_and_process_leads.png"),
        );
    }
}

#[test]
fn dump_polished_nest_screenshots() {
    if std::env::var_os("RSLASER_DUMP_NEST_SCREENSHOTS").is_none() {
        return;
    }
    let out_dir = PathBuf::from(
        std::env::var("RSLASER_SCREENSHOT_OUT_DIR")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_OUT_DIR.to_string()),
    );
    std::fs::create_dir_all(&out_dir).expect("create screenshot output directory");

    let dir = tempdir().unwrap();
    let mut app = new_app(dir.path(), None);
    populate_nest_job(&mut app);
    app.set_workspace(WorkspaceId::Nest);
    app.workspaces.nest.sub_tab = 0;
    let mut sess = HeadlessSession::new(1280, 800);
    sess.run_and_save(&mut app, 4, &out_dir.join("06_nest_populated.png"));

    app.nest_job_mut().sheets[0].name = "SS304_48x36in".to_string();
    app.nest_job_mut().sheets[0].width = 1219.2;
    app.nest_job_mut().sheets[0].height = 914.4;
    app.workspaces.nest.sheet_width_mm = 1219.2;
    app.workspaces.nest.sheet_height_mm = 914.4;
    app.run_nesting();
    app.set_units_config(rslaser_services::config::UnitsConfig {
        length: "in".to_string(),
        speed: "in/min".to_string(),
        pressure: "psi".to_string(),
    });
    sess.run_and_save(
        &mut app,
        4,
        &out_dir.join("14_nest_imperial_and_process_leads.png"),
    );
}

#[test]
fn dump_run_and_settings_audit_screenshots() {
    if std::env::var_os("RSLASER_DUMP_RUN_AUDIT").is_none() {
        return;
    }
    let out_dir = PathBuf::from(
        std::env::var("RSLASER_SCREENSHOT_OUT_DIR")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_OUT_DIR.to_string()),
    );
    std::fs::create_dir_all(&out_dir).expect("create screenshot output directory");

    // A: Fresh app (starts on Design, then switches to Run) at 1440x900 empty
    {
        let dir = tempdir().unwrap();
        let mut app = new_app(dir.path(), None);
        let mut sess = HeadlessSession::new(1440, 900);
        let _ = sess.step(&mut app, false);
        app.set_workspace(WorkspaceId::Run);
        sess.run_and_save(&mut app, 4, &out_dir.join("15_run_empty_no_clipping.png"));
    }

    // B: Populated Run at 1280x800, 920x660 (compact side-by-side) & 1024x600 (short height)
    for (name, w, h) in [
        ("08_run_populated.png", 1280, 800),
        ("16_run_compact_920x660.png", 920, 660),
        ("run_D_1024x600.png", 1024, 600),
    ] {
        let dir = tempdir().unwrap();
        let mut app = new_app(dir.path(), None);
        load_populated_design(&mut app, true);
        app.set_workspace(WorkspaceId::Run);
        let mut sess = HeadlessSession::new(w, h);
        sess.run_and_save(&mut app, 4, &out_dir.join(name));
    }

    // E: Settings dialog across previously empty sections (25 steps so modal fade-in is 100% opaque)
    {
        let dir = tempdir().unwrap();
        let mut app = new_app(dir.path(), None);
        assert!(app.dispatch_command("app.settings"));
        let mut sess = HeadlessSession::new(1280, 800);
        app.dialogs.settings.active_page = 3; // Import / Export
        sess.run_and_save(&mut app, 25, &out_dir.join("17_settings_import_export.png"));
        app.dialogs.settings.active_page = 5; // Nesting
        sess.run_and_save(&mut app, 4, &out_dir.join("18_settings_nesting.png"));
        app.dialogs.settings.active_page = 10; // Automation API
        sess.run_and_save(&mut app, 4, &out_dir.join("19_settings_automation_api.png"));
        app.dialogs.settings.active_page = 12; // Advanced
        sess.run_and_save(&mut app, 4, &out_dir.join("20_settings_advanced.png"));
    }
}

#[test]
fn dump_machine_abstraction_ux_screenshots() {
    if std::env::var_os("RSLASER_DUMP_MACHINE_UX").is_none() {
        return;
    }
    let out_dir = PathBuf::from(
        std::env::var("RSLASER_SCREENSHOT_OUT_DIR")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_OUT_DIR.to_string()),
    );
    std::fs::create_dir_all(&out_dir).expect("create screenshot output directory");

    // 21: FSCUT Machine -> Connection & Specs
    {
        let dir = tempdir().unwrap();
        let mut app = new_app(dir.path(), None);
        app.set_workspace(WorkspaceId::Machine);
        app.workspaces.machine.selected_tab = 0;
        let mut sess = HeadlessSession::new(1360, 860);
        sess.run_and_save(
            &mut app,
            4,
            &out_dir.join("21_machine_fscut_connection.png"),
        );

        // 22: Switch to Bench G-Code Laser (grblHAL) -> Connection & Specs
        assert!(app.switch_machine_profile("grbl-bench"));
        app.workspaces.machine.selected_tab = 0;
        sess.run_and_save(&mut app, 4, &out_dir.join("22_machine_grbl_connection.png"));

        // 23: Bench G-Code Laser -> Guided Setup (capability-disabled Follower/EdgeSeek/FocusHome)
        app.workspaces.machine.selected_tab = 2;
        sess.run_and_save(
            &mut app,
            4,
            &out_dir.join("23_machine_grbl_guided_setup.png"),
        );

        // 24: Bench G-Code Laser -> Parameters (GRBL $$)
        app.workspaces.machine.selected_tab = 4;
        sess.run_and_save(&mut app, 4, &out_dir.join("24_machine_grbl_parameters.png"));

        // 25: Bench G-Code Laser -> Commissioning Wizard (Target Machine Banner + GRBL steps)
        assert!(app.dispatch_command("wizard.commissioning"));
        sess.run_and_save(
            &mut app,
            25,
            &out_dir.join("25_wizard_grbl_commissioning.png"),
        );
    }

    // 26: Bench G-Code Laser -> Run Cockpit with oversize 1200x800 drawing exceeding 600x400 bed
    {
        let dir = tempdir().unwrap();
        let mut app = new_app(dir.path(), None);
        assert!(app.switch_machine_profile("grbl-bench"));
        let rect = rslaser_model::Contour::new(
            vec![
                rslaser_model::Segment::Line(rslaser_model::Line::new(
                    rslaser_model::Point::new(0.0, 0.0),
                    rslaser_model::Point::new(1200.0, 0.0),
                )),
                rslaser_model::Segment::Line(rslaser_model::Line::new(
                    rslaser_model::Point::new(1200.0, 0.0),
                    rslaser_model::Point::new(1200.0, 800.0),
                )),
                rslaser_model::Segment::Line(rslaser_model::Line::new(
                    rslaser_model::Point::new(1200.0, 800.0),
                    rslaser_model::Point::new(0.0, 800.0),
                )),
                rslaser_model::Segment::Line(rslaser_model::Line::new(
                    rslaser_model::Point::new(0.0, 800.0),
                    rslaser_model::Point::new(0.0, 0.0),
                )),
            ],
            true,
        );
        app.document_mut().parts.push(rslaser_model::Part::new(
            "Oversize_Sheet_1200x800",
            vec![rect],
            rslaser_model::Craft::default(),
        ));
        app.sync_document_to_scene();
        app.set_workspace(WorkspaceId::Run);
        let mut sess = HeadlessSession::new(1360, 860);
        sess.run_and_save(
            &mut app,
            4,
            &out_dir.join("26_run_grbl_oversize_warning.png"),
        );
    }

    // 27: Settings -> Machine connection (Page 7) with profile selector & summary card
    {
        let dir = tempdir().unwrap();
        let mut app = new_app(dir.path(), None);
        assert!(app.switch_machine_profile("grbl-bench"));
        assert!(app.dispatch_command("app.settings"));
        app.dialogs.settings.active_page = 7;
        let mut sess = HeadlessSession::new(1360, 860);
        sess.run_and_save(
            &mut app,
            25,
            &out_dir.join("27_settings_machine_connection.png"),
        );
    }
}
