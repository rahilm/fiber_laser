//! Backend B: Custom WGSL GPU-instanced CAD rendering pipeline (`egui_wgpu::wgpu`).
//!
//! Features:
//! - Uploads model-space `SegmentInstance` structs (48 bytes each) once per scene edit.
//! - Subtracts scene origin in `f64` before casting to `f32` so coordinates remain
//!   sub-micrometer accurate across `[-1e6, 1e6]` mm.
//! - Evaluates straight segments, DXF-bulge circular arcs analytically, screen-space
//!   dash/dot/dash-dot patterns, world-space kerf bands, zoom-invariant rings/dots/markers,
//!   and `LOD_CONTOURS` / `LOD_TINY_PX` culling directly in WGSL.
//! - Two-layer offscreen `wgpu::Texture` cache:
//!   `static_tex` -> `under_tex` (sealed trail chunks) -> `frame_tex` (live overlay blit).
//! - Exposes both standalone headless GPU rendering (benchmarks & readback tests) and
//!   `egui_wgpu::CallbackTrait` (`WgpuCanvasCallback`) for live `egui-wgpu` integration.

use crate::backends::{
    BackendKind, CanvasBackend, RenderStats, RenderTargetRgba, arrow_chevron_segments,
};
use crate::camera::{Camera2D, compute_ruler_ticks};
use crate::colors::{ResolvedTheme, Rgba};
use crate::scene::{
    ARROW_CHEVRON_PX, CanvasScene, CanvasSegment, HAIRLINE_PX, KERF_BAND_MIN_PX, LEAD_GLYPH_MIN_PX,
    LinePattern, PIERCE_RING_RADIUS_PX, PIERCE_RING_WIDTH_PX, START_DOT_RADIUS_PX, ToolpathRole,
};
use crate::spatial::SnapKind;
use bytemuck::{Pod, Zeroable};
use egui_wgpu::wgpu;
use std::borrow::Cow;
use std::sync::Arc;
use std::time::Instant;

const FLAG_WORLD_WIDTH: u32 = 1 << 2;
const FLAG_LOD_REP: u32 = 1 << 3;
const FLAG_LOD_CHILD: u32 = 1 << 4;
const FLAG_SHAPE_SHIFT: u32 = 5;
const FLAG_FLAT_CAP: u32 = 1 << 8;

const SHAPE_RING: u32 = 1;
const SHAPE_DOT: u32 = 2;
const SHAPE_RECT_OUTLINE: u32 = 3;

/// Packed 48-byte GPU instance uploaded once per static scene edit.
#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub struct SegmentInstance {
    pub p0: [f32; 2],
    pub p1: [f32; 2],
    pub bulge: f32,
    pub width_px: f32,
    pub rgba: u32,
    pub flags: u32,
    pub extra0: f32,
    pub extra1: f32,
    pub anchor: [f32; 2],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
struct Uniforms {
    cam_offset_mm: [f32; 2],
    viewport_px: [f32; 2],
    scale_dev: f32,
    dpr: f32,
    lod_enabled: u32,
    _pad0: u32,
    sub_offset_px: [f32; 2],
    _pad1: [f32; 2],
}

const WGSL_SHADER: &str = r#"
const PI: f32 = 3.141592653589793;
const TAU: f32 = 6.283185307179586;

const FLAG_WORLD_WIDTH: u32 = 4u;
const FLAG_LOD_REP: u32 = 8u;
const FLAG_LOD_CHILD: u32 = 16u;
const FLAG_FLAT_CAP: u32 = 256u;

struct Uniforms {
    cam_offset_mm: vec2<f32>,
    viewport_px: vec2<f32>,
    scale_dev: f32,
    dpr: f32,
    lod_enabled: u32,
    _pad0: u32,
    sub_offset_px: vec2<f32>,
    _pad1: vec2<f32>,
};

@group(0) @binding(0)
var<uniform> u: Uniforms;

struct InstanceIn {
    @location(0) p0: vec2<f32>,
    @location(1) p1: vec2<f32>,
    @location(2) bulge: f32,
    @location(3) width_px: f32,
    @location(4) rgba: u32,
    @location(5) flags: u32,
    @location(6) extra0: f32,
    @location(7) extra1: f32,
    @location(8) anchor: vec2<f32>,
};

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) world_pos: vec2<f32>,
    @location(1) p0: vec2<f32>,
    @location(2) p1: vec2<f32>,
    @location(3) bulge: f32,
    @location(4) width_px: f32,
    @location(5) color: vec4<f32>,
    @location(6) @interpolate(flat) flags: u32,
    @location(7) @interpolate(flat) extra0: f32,
    @location(8) @interpolate(flat) extra1: f32,
    @location(9) local_px: vec2<f32>,
};

fn unpack_rgba(c: u32) -> vec4<f32> {
    let r = f32(c & 0xffu) / 255.0;
    let g = f32((c >> 8u) & 0xffu) / 255.0;
    let b = f32((c >> 16u) & 0xffu) / 255.0;
    let a = f32((c >> 24u) & 0xffu) / 255.0;
    return vec4<f32>(r, g, b, a);
}

fn world_to_px(w: vec2<f32>) -> vec2<f32> {
    let sx = (w.x - u.cam_offset_mm.x) * u.scale_dev + u.viewport_px.x * 0.5 + u.sub_offset_px.x;
    let sy = (u.cam_offset_mm.y - w.y) * u.scale_dev + u.viewport_px.y * 0.5 + u.sub_offset_px.y;
    return vec2<f32>(sx, sy);
}

fn px_to_clip(p: vec2<f32>) -> vec4<f32> {
    let nx = (p.x / max(u.viewport_px.x, 1.0)) * 2.0 - 1.0;
    let ny = 1.0 - (p.y / max(u.viewport_px.y, 1.0)) * 2.0;
    return vec4<f32>(nx, ny, 0.0, 1.0);
}

fn quad_corner(vid: u32) -> vec2<f32> {
    switch vid {
        case 0u: { return vec2<f32>(-1.0, -1.0); }
        case 1u: { return vec2<f32>( 1.0, -1.0); }
        case 2u: { return vec2<f32>( 1.0,  1.0); }
        case 3u: { return vec2<f32>(-1.0, -1.0); }
        case 4u: { return vec2<f32>( 1.0,  1.0); }
        default: { return vec2<f32>(-1.0,  1.0); }
    }
}

@vertex
fn vs_main(@builtin(vertex_index) vid: u32, inst: InstanceIn) -> VsOut {
    var out: VsOut;
    out.p0 = inst.p0;
    out.p1 = inst.p1;
    out.bulge = inst.bulge;
    out.width_px = inst.width_px;
    out.color = unpack_rgba(inst.rgba);
    out.flags = inst.flags;
    out.extra0 = inst.extra0;
    out.extra1 = inst.extra1;
    out.world_pos = vec2<f32>(0.0, 0.0);
    out.local_px = vec2<f32>(0.0, 0.0);

    let shape = (inst.flags >> 5u) & 7u;
    let corner = quad_corner(vid);

    if (shape != 0u) {
        // Screen-space zoom-invariant marker (ring, filled dot, square outline)
        let center_px = world_to_px(inst.p0);
        let r_dev = inst.extra0 * u.dpr;
        let stroke_dev = max(inst.extra1 * u.dpr, 0.0);
        let pad = r_dev + stroke_dev * 0.5 + 1.5;
        let lp = corner * pad;
        out.local_px = lp;
        out.clip_pos = px_to_clip(center_px + lp);
        return out;
    }

    // GPU-side LOD_TINY_PX culling/degradation
    if (u.lod_enabled != 0u && inst.extra0 > 0.0) {
        let screen_dim_logical = inst.extra0 * (u.scale_dev / max(u.dpr, 0.25));
        if (screen_dim_logical < 3.0) {
            if ((inst.flags & FLAG_LOD_CHILD) != 0u) {
                out.clip_pos = vec4<f32>(2.0, 2.0, 0.0, 1.0);
                return out;
            }
            if ((inst.flags & FLAG_LOD_REP) != 0u) {
                let c_px = world_to_px(inst.anchor);
                let half_px = max(0.5 * u.dpr, 0.5);
                out.local_px = corner * half_px;
                out.flags = (inst.flags & 0xffffff1fu) | (2u << 5u);
                out.extra0 = half_px / max(u.dpr, 0.25);
                out.extra1 = 0.0;
                out.clip_pos = px_to_clip(c_px + out.local_px);
                return out;
            }
        }
    }

    let is_world_w = (inst.flags & FLAG_WORLD_WIDTH) != 0u;
    let half_w_dev = select(inst.width_px * u.dpr * 0.5, inst.width_px * u.scale_dev * 0.5, is_world_w);
    let pad_dev = half_w_dev + 1.5;
    let pad_mm = pad_dev / max(u.scale_dev, 1e-8);

    let d = inst.p1 - inst.p0;
    let chord = length(d);
    if (chord < 1e-7) {
        // Point marker fallback
        let c_px = world_to_px(inst.p0);
        let lp = corner * pad_dev;
        out.local_px = lp;
        out.world_pos = inst.p0;
        out.clip_pos = px_to_clip(c_px + lp);
        return out;
    }

    let dir = d / chord;
    let n_left = vec2<f32>(-dir.y, dir.x);
    let mid = 0.5 * (inst.p0 + inst.p1);

    var along_min = -chord * 0.5 - pad_mm;
    var along_max = chord * 0.5 + pad_mm;
    var perp_min = -pad_mm;
    var perp_max = pad_mm;

    if (abs(inst.bulge) > 1e-5) {
        let sweep = 4.0 * atan(inst.bulge);
        let half_s = abs(sweep) * 0.5;
        let sin_h = max(sin(half_s), 1e-5);
        let r = chord / (2.0 * sin_h);
        let sag = abs(inst.bulge) * chord * 0.5;
        // Belly lies on the right normal for CCW (+sweep), left normal for CW (-sweep)
        if (sweep > 0.0) {
            perp_min = -sag - pad_mm;
            perp_max = pad_mm;
        } else {
            perp_min = -pad_mm;
            perp_max = sag + pad_mm;
        }
        if (abs(inst.bulge) > 1.0) {
            let extra_along = max(0.0, r - chord * 0.5);
            along_min -= extra_along;
            along_max += extra_along;
        }
    }

    let along = mix(along_min, along_max, corner.x * 0.5 + 0.5);
    let perp = mix(perp_min, perp_max, corner.y * 0.5 + 0.5);
    let wpos = mid + dir * along + n_left * perp;
    out.world_pos = wpos;
    out.clip_pos = px_to_clip(world_to_px(wpos));
    return out;
}

fn dash_coverage(s_log: f32, pat: u32, width_log: f32) -> f32 {
    if (pat == 0u) {
        return 1.0;
    }
    if (pat == 1u) {
        // Dash: [4,2] hairline or [6,3] wider
        let on_len = select(4.0, 6.0, width_log >= 1.4);
        let off_len = select(2.0, 3.0, width_log >= 1.4);
        let period = on_len + off_len;
        let m = s_log - floor(s_log / period) * period;
        return select(0.0, 1.0, m < on_len);
    }
    if (pat == 2u) {
        // Dot: [1.5, 3.0]
        let period = 4.5;
        let m = s_log - floor(s_log / period) * period;
        return select(0.0, 1.0, m < 1.5);
    }
    // DashDot: [8.0, 3.0, 1.5, 3.0]
    let period = 15.5;
    let m = s_log - floor(s_log / period) * period;
    return select(0.0, 1.0, m < 8.0 || (m >= 11.0 && m < 12.5));
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let shape = (in.flags >> 5u) & 7u;
    let pat = in.flags & 3u;
    let is_world_w = (in.flags & FLAG_WORLD_WIDTH) != 0u;
    let flat_cap = (in.flags & FLAG_FLAT_CAP) != 0u;

    if (shape == 1u) {
        // Ring (pierce / head)
        let r_dev = in.extra0 * u.dpr;
        let sw_dev = max(in.extra1 * u.dpr, 1.0);
        let d = abs(length(in.local_px) - r_dev);
        let cov = clamp(sw_dev * 0.5 + 0.5 - d, 0.0, 1.0);
        if (cov <= 0.001) { discard; }
        return vec4<f32>(in.color.rgb, in.color.a * cov);
    }
    if (shape == 2u) {
        // Filled circle (start dot / laser-on head / LOD dot)
        let r_dev = max(in.extra0 * u.dpr, 0.5);
        let d = length(in.local_px);
        let cov = clamp(r_dev + 0.5 - d, 0.0, 1.0);
        if (cov <= 0.001) { discard; }
        return vec4<f32>(in.color.rgb, in.color.a * cov);
    }
    if (shape == 3u) {
        // Square outline (snap marker)
        let r_dev = in.extra0 * u.dpr;
        let sw_dev = max(in.extra1 * u.dpr, 1.0);
        let q = abs(in.local_px);
        let d_box = max(q.x, q.y) - r_dev;
        let cov = clamp(sw_dev * 0.5 + 0.5 - abs(d_box), 0.0, 1.0);
        if (cov <= 0.001) { discard; }
        return vec4<f32>(in.color.rgb, in.color.a * cov);
    }

    let half_w_dev = select(in.width_px * u.dpr * 0.5, in.width_px * u.scale_dev * 0.5, is_world_w);
    let d_seg = in.p1 - in.p0;
    let chord = length(d_seg);
    var sd_mm = 0.0;
    var s_mm = 0.0;

    if (chord < 1e-7) {
        sd_mm = length(in.world_pos - in.p0);
    } else if (abs(in.bulge) <= 1e-5) {
        let dir = d_seg / chord;
        let rel = in.world_pos - in.p0;
        let proj = dot(rel, dir);
        if (flat_cap && (proj < 0.0 || proj > chord)) {
            discard;
        }
        let t_clamped = clamp(proj, 0.0, chord);
        let closest = in.p0 + dir * t_clamped;
        sd_mm = length(in.world_pos - closest);
        s_mm = t_clamped;
    } else {
        let sweep = 4.0 * atan(in.bulge);
        let half_s = abs(sweep) * 0.5;
        let sin_h = max(sin(half_s), 1e-5);
        let r = chord / (2.0 * sin_h);
        let dir = d_seg / chord;
        let mid = 0.5 * (in.p0 + in.p1);
        let sign_s = select(-1.0, 1.0, sweep > 0.0);
        let h = r * cos(half_s) * sign_s;
        let center = mid + vec2<f32>(-dir.y, dir.x) * h;

        let rel = in.world_pos - center;
        let a0 = atan2(in.p0.y - center.y, in.p0.x - center.x);
        let ap = atan2(rel.y, rel.x);
        var ang = select(a0 - ap, ap - a0, sweep > 0.0);
        if (ang < 0.0) { ang += TAU; }
        let abs_sweep = abs(sweep);
        if (ang <= abs_sweep) {
            sd_mm = abs(length(rel) - r);
            s_mm = r * ang;
        } else {
            if (flat_cap) { discard; }
            let d0 = length(in.world_pos - in.p0);
            let d1 = length(in.world_pos - in.p1);
            sd_mm = min(d0, d1);
            s_mm = select(r * abs_sweep, 0.0, d0 <= d1);
        }
    }

    let sd_dev = sd_mm * u.scale_dev;
    let cov = clamp(half_w_dev + 0.5 - sd_dev, 0.0, 1.0);
    if (cov <= 0.001) { discard; }

    let s_log = s_mm * (u.scale_dev / max(u.dpr, 0.25)) + in.extra1;
    let dmask = dash_coverage(s_log, pat, in.width_px);
    if (dmask <= 0.001) { discard; }

    return vec4<f32>(in.color.rgb, in.color.a * cov * dmask);
}
"#;

#[inline]
fn pack_rgba(c: Rgba) -> u32 {
    u32::from(c.r) | (u32::from(c.g) << 8) | (u32::from(c.b) << 16) | (u32::from(c.a) << 24)
}

fn instance_buffer_layout() -> wgpu::VertexBufferLayout<'static> {
    const ATTRS: [wgpu::VertexAttribute; 9] = wgpu::vertex_attr_array![
        0 => Float32x2,
        1 => Float32x2,
        2 => Float32,
        3 => Float32,
        4 => Uint32,
        5 => Uint32,
        6 => Float32,
        7 => Float32,
        8 => Float32x2,
    ];
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<SegmentInstance>() as wgpu::BufferAddress,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &ATTRS,
    }
}

struct GpuPipelineState {
    pipeline: wgpu::RenderPipeline,
    uniform_buf: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    format: wgpu::TextureFormat,
}

impl GpuPipelineState {
    fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("rslaser_canvas_instanced_wgsl"),
            source: wgpu::ShaderSource::Wgsl(Cow::Borrowed(WGSL_SHADER)),
        });
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("rslaser_canvas_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("rslaser_canvas_pl"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("rslaser_canvas_pipeline"),
            layout: Some(&pl),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[Some(instance_buffer_layout())],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rslaser_canvas_uniforms"),
            size: std::mem::size_of::<Uniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("rslaser_canvas_bg"),
            layout: &bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniform_buf.as_entire_binding(),
            }],
        });
        Self {
            pipeline,
            uniform_buf,
            bind_group,
            format,
        }
    }
}

/// CPU-side builder converting `CanvasScene` static geometry & overlays into `SegmentInstance`s.
pub fn build_static_instances(
    scene: &CanvasScene,
    theme: &ResolvedTheme,
    origin_mm: [f64; 2],
    cam: Option<&Camera2D>,
) -> Vec<SegmentInstance> {
    let pal = &theme.palette;
    let ox = origin_mm[0];
    let oy = origin_mm[1];
    let rel = |p: [f64; 2]| -> [f32; 2] { [(p[0] - ox) as f32, (p[1] - oy) as f32] };

    let est = scene.segment_count() + scene.toolpath.segments.len() + 64;
    let mut out = Vec::with_capacity(est);

    // Optional dotted grid
    if scene.options.show_grid {
        if let Some(c) = cam {
            let ticks = compute_ruler_ticks(c, scene.options.length_unit, 56.0);
            let vis = c.visible_world_rect();
            let col = pack_rgba(pal.table.with_alpha(130));
            let flags = LinePattern::Dot.shader_code();
            for (sx, _) in &ticks.x_ticks {
                let wx = c.screen_to_world([*sx, 0.0])[0];
                out.push(SegmentInstance {
                    p0: rel([wx, vis[1]]),
                    p1: rel([wx, vis[3]]),
                    bulge: 0.0,
                    width_px: HAIRLINE_PX as f32,
                    rgba: col,
                    flags,
                    extra0: 0.0,
                    extra1: 0.0,
                    anchor: [0.0, 0.0],
                });
            }
            for (sy, _) in &ticks.y_ticks {
                let wy = c.screen_to_world([0.0, *sy])[1];
                out.push(SegmentInstance {
                    p0: rel([vis[0], wy]),
                    p1: rel([vis[2], wy]),
                    bulge: 0.0,
                    width_px: HAIRLINE_PX as f32,
                    rgba: col,
                    flags,
                    extra0: 0.0,
                    extra1: 0.0,
                    anchor: [0.0, 0.0],
                });
            }
        }
    }

    // Table boundary (dashed)
    let [tw, th] = scene.options.table_size_mm;
    let tb_col = pack_rgba(pal.table);
    let tb_flags = LinePattern::Dash.shader_code();
    let corners = [[0.0, 0.0], [tw, 0.0], [tw, th], [0.0, th]];
    for i in 0..4 {
        out.push(SegmentInstance {
            p0: rel(corners[i]),
            p1: rel(corners[(i + 1) % 4]),
            bulge: 0.0,
            width_px: HAIRLINE_PX as f32,
            rgba: tb_col,
            flags: tb_flags,
            extra0: 0.0,
            extra1: 0.0,
            anchor: [0.0, 0.0],
        });
    }

    // Origin axes (60 mm)
    out.push(SegmentInstance {
        p0: rel([0.0, 0.0]),
        p1: rel([60.0, 0.0]),
        bulge: 0.0,
        width_px: HAIRLINE_PX as f32,
        rgba: pack_rgba(pal.axis_x),
        flags: 0,
        extra0: 0.0,
        extra1: 0.0,
        anchor: [0.0, 0.0],
    });
    out.push(SegmentInstance {
        p0: rel([0.0, 0.0]),
        p1: rel([0.0, 60.0]),
        bulge: 0.0,
        width_px: HAIRLINE_PX as f32,
        rgba: pack_rgba(pal.axis_y),
        flags: 0,
        extra0: 0.0,
        extra1: 0.0,
        anchor: [0.0, 0.0],
    });

    // Static CAD contours
    for part in &scene.parts {
        for contour in &part.contours {
            if contour.segments.is_empty() {
                continue;
            }
            let (color, width_px, pattern) = if part.selected {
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
            let rgba = pack_rgba(color);
            let max_dim = (contour.bbox[2] - contour.bbox[0])
                .abs()
                .max((contour.bbox[3] - contour.bbox[1]).abs()) as f32;
            let anchor = rel([
                0.5 * (contour.bbox[0] + contour.bbox[2]),
                0.5 * (contour.bbox[1] + contour.bbox[3]),
            ]);
            let mut first = true;
            for seg in &contour.segments {
                for piece in seg.split_for_gpu().into_iter().flatten() {
                    let lod_flag = if first { FLAG_LOD_REP } else { FLAG_LOD_CHILD };
                    first = false;
                    out.push(SegmentInstance {
                        p0: rel(piece.start()),
                        p1: rel(piece.end()),
                        bulge: piece.bulge() as f32,
                        width_px,
                        rgba,
                        flags: pattern.shader_code() | lod_flag,
                        extra0: max_dim,
                        extra1: 0.0,
                        anchor,
                    });
                }
            }
        }
    }

    // Bounding boxes (omitted above LOD_CONTOURS)
    if !scene.is_lod_active() && scene.options.show_bbox {
        let col = pack_rgba(pal.bbox);
        let flags = LinePattern::Dot.shader_code();
        for part in &scene.parts {
            if part.contours.is_empty() {
                continue;
            }
            let [x0, y0, x1, y1] = part.bbox;
            let cs = [[x0, y0], [x1, y0], [x1, y1], [x0, y1]];
            for i in 0..4 {
                out.push(SegmentInstance {
                    p0: rel(cs[i]),
                    p1: rel(cs[(i + 1) % 4]),
                    bulge: 0.0,
                    width_px: HAIRLINE_PX as f32,
                    rgba: col,
                    flags,
                    extra0: 0.0,
                    extra1: 0.0,
                    anchor: [0.0, 0.0],
                });
            }
        }
    }

    // Toolpath overlay (7 roles + world-space kerf band)
    let show_tp = scene.options.show_toolpath;
    let show_rapid = show_tp && scene.options.show_move_path;
    for role in ToolpathRole::ALL_ORDERED {
        let visible = match role {
            ToolpathRole::Rapid => show_rapid,
            ToolpathRole::Cut => true,
            ToolpathRole::BadLead => scene.options.show_leads,
            ToolpathRole::Kerf => show_tp && scene.options.show_kerf,
            ToolpathRole::Gap => show_tp && scene.options.show_microjoints,
            ToolpathRole::LeadOut | ToolpathRole::LeadIn => show_tp && scene.options.show_leads,
        };
        if !visible {
            continue;
        }
        let col = role.color(pal);
        let rgba = pack_rgba(col);
        let band_rgba = pack_rgba(col.with_alpha(80));
        let width_px = role.width_px();
        let pat_flag = role.pattern().shader_code();
        for ts in &scene.toolpath.segments {
            if ts.role != role {
                continue;
            }
            for piece in ts.seg.split_for_gpu().into_iter().flatten() {
                if role == ToolpathRole::Kerf
                    && ts.kerf_mm > 0.0
                    && cam.is_none_or(|c| ts.kerf_mm * c.scale >= KERF_BAND_MIN_PX)
                {
                    out.push(SegmentInstance {
                        p0: rel(piece.start()),
                        p1: rel(piece.end()),
                        bulge: piece.bulge() as f32,
                        width_px: (2.0 * ts.kerf_mm) as f32,
                        rgba: band_rgba,
                        flags: FLAG_WORLD_WIDTH | FLAG_FLAT_CAP,
                        extra0: 0.0,
                        extra1: 0.0,
                        anchor: [0.0, 0.0],
                    });
                }
                out.push(SegmentInstance {
                    p0: rel(piece.start()),
                    p1: rel(piece.end()),
                    bulge: piece.bulge() as f32,
                    width_px,
                    rgba,
                    flags: pat_flag,
                    extra0: 0.0,
                    extra1: 0.0,
                    anchor: [0.0, 0.0],
                });
            }
        }
    }

    // Zoom-invariant markers (omitted above LOD_CONTOURS)
    if !scene.is_lod_active() && scene.options.show_toolpath {
        let scale = cam.map(|c| c.scale).unwrap_or(1.0);
        for mk in &scene.toolpath.marks {
            if mk.lead_length_mm > 0.0 {
                if scene.options.show_pierce_points {
                    out.push(SegmentInstance {
                        p0: rel(mk.pierce),
                        p1: [0.0, 0.0],
                        bulge: 0.0,
                        width_px: 0.0,
                        rgba: pack_rgba(pal.pierce),
                        flags: SHAPE_RING << FLAG_SHAPE_SHIFT,
                        extra0: PIERCE_RING_RADIUS_PX as f32,
                        extra1: PIERCE_RING_WIDTH_PX as f32,
                        anchor: [0.0, 0.0],
                    });
                }
                if scene.options.show_leads && mk.lead_length_mm * scale < LEAD_GLYPH_MIN_PX {
                    let [dx, dy] = mk.lead_direction.unwrap_or([1.0, 0.0]);
                    let len_mm = LEAD_GLYPH_MIN_PX / scale.max(1e-9);
                    let end = [mk.start[0] - dx * len_mm, mk.start[1] - dy * len_mm];
                    out.push(SegmentInstance {
                        p0: rel(mk.start),
                        p1: rel(end),
                        bulge: 0.0,
                        width_px: 2.0,
                        rgba: pack_rgba(pal.lead_in),
                        flags: 0,
                        extra0: 0.0,
                        extra1: 0.0,
                        anchor: [0.0, 0.0],
                    });
                }
            }
            if scene.options.show_start {
                out.push(SegmentInstance {
                    p0: rel(mk.start),
                    p1: [0.0, 0.0],
                    bulge: 0.0,
                    width_px: 0.0,
                    rgba: pack_rgba(pal.start),
                    flags: SHAPE_DOT << FLAG_SHAPE_SHIFT,
                    extra0: START_DOT_RADIUS_PX as f32,
                    extra1: 0.0,
                    anchor: [0.0, 0.0],
                });
            }
            if scene.options.show_direction {
                let s_mm = 1.0 / scale.max(1e-9);
                for seg in
                    arrow_chevron_segments([0.0, 0.0], mk.direction, ARROW_CHEVRON_PX, 16.0, true)
                {
                    let a = [
                        mk.start[0] + seg[0][0] * s_mm,
                        mk.start[1] - seg[0][1] * s_mm,
                    ];
                    let b = [
                        mk.start[0] + seg[1][0] * s_mm,
                        mk.start[1] - seg[1][1] * s_mm,
                    ];
                    out.push(SegmentInstance {
                        p0: rel(a),
                        p1: rel(b),
                        bulge: 0.0,
                        width_px: 1.2,
                        rgba: pack_rgba(pal.arrow),
                        flags: 0,
                        extra0: 0.0,
                        extra1: 0.0,
                        anchor: [0.0, 0.0],
                    });
                }
            }
        }
    }

    out
}

fn build_trail_instances(
    trail: &crate::scene::ChunkedTrail,
    range: std::ops::Range<usize>,
    origin_mm: [f64; 2],
    out: &mut Vec<SegmentInstance>,
) {
    let col = pack_rgba(trail.color);
    let ox = origin_mm[0];
    let oy = origin_mm[1];
    for idx in range {
        for &[a, b] in &trail.chunks[idx].segments {
            out.push(SegmentInstance {
                p0: [(a[0] - ox) as f32, (a[1] - oy) as f32],
                p1: [(b[0] - ox) as f32, (b[1] - oy) as f32],
                bulge: 0.0,
                width_px: trail.width_px,
                rgba: col,
                flags: 0,
                extra0: 0.0,
                extra1: 0.0,
                anchor: [0.0, 0.0],
            });
        }
    }
}

/// Build all live-layer GPU instances (cut trail, sim trails, preview overlay, tool preview,
/// distinct snap indicators, and laser head crosshair).
pub fn build_live_instances(
    scene: &CanvasScene,
    theme: &ResolvedTheme,
    origin_mm: [f64; 2],
    cam: &Camera2D,
) -> Vec<SegmentInstance> {
    let mut out = Vec::new();
    build_trail_instances(
        &scene.live.cut_track,
        0..scene.live.cut_track.chunks.len(),
        origin_mm,
        &mut out,
    );
    for tr in &scene.live.sim_trails {
        build_trail_instances(tr, 0..tr.chunks.len(), origin_mm, &mut out);
    }
    build_live_non_trail_instances(scene, theme, origin_mm, cam, &mut out);
    out
}

fn build_live_non_trail_instances(
    scene: &CanvasScene,
    theme: &ResolvedTheme,
    origin_mm: [f64; 2],
    cam: &Camera2D,
    out: &mut Vec<SegmentInstance>,
) {
    let pal = &theme.palette;
    let ox = origin_mm[0];
    let oy = origin_mm[1];
    let rel = |p: [f64; 2]| -> [f32; 2] { [(p[0] - ox) as f32, (p[1] - oy) as f32] };

    if let Some(prev) = &scene.live.preview_overlay {
        let rc = pack_rgba(pal.preview_rapid);
        let rf = LinePattern::Dash.shader_code();
        for &[a, b] in &prev.rapid_segments {
            out.push(SegmentInstance {
                p0: rel(a),
                p1: rel(b),
                bulge: 0.0,
                width_px: 1.0,
                rgba: rc,
                flags: rf,
                extra0: 0.0,
                extra1: 0.0,
                anchor: [0.0, 0.0],
            });
        }
        let cc = pack_rgba(pal.preview_cut);
        for &[a, b] in &prev.cut_segments {
            out.push(SegmentInstance {
                p0: rel(a),
                p1: rel(b),
                bulge: 0.0,
                width_px: 2.0,
                rgba: cc,
                flags: 0,
                extra0: 0.0,
                extra1: 0.0,
                anchor: [0.0, 0.0],
            });
        }
        let pc = pack_rgba(pal.preview_head);
        for &p in &prev.pierces {
            out.push(SegmentInstance {
                p0: rel(p),
                p1: [0.0, 0.0],
                bulge: 0.0,
                width_px: 0.0,
                rgba: pc,
                flags: SHAPE_RING << FLAG_SHAPE_SHIFT,
                extra0: 2.5,
                extra1: 1.2,
                anchor: [0.0, 0.0],
            });
        }
        out.push(SegmentInstance {
            p0: rel(prev.head_mm),
            p1: [0.0, 0.0],
            bulge: 0.0,
            width_px: 0.0,
            rgba: pack_rgba(if prev.laser_on {
                pal.preview_head
            } else {
                pal.preview_head_off
            }),
            flags: (if prev.laser_on { SHAPE_DOT } else { SHAPE_RING }) << FLAG_SHAPE_SHIFT,
            extra0: 6.0,
            extra1: 2.0,
            anchor: [0.0, 0.0],
        });
    }

    let pcol = pack_rgba(scene.live.tool_preview_color.unwrap_or(pal.preview));
    let pflags = LinePattern::Dash.shader_code();
    for pl in &scene.live.tool_preview_polylines {
        for win in pl.windows(2) {
            out.push(SegmentInstance {
                p0: rel(win[0]),
                p1: rel(win[1]),
                bulge: 0.0,
                width_px: 1.0,
                rgba: pcol,
                flags: pflags,
                extra0: 0.0,
                extra1: 0.0,
                anchor: [0.0, 0.0],
            });
        }
    }

    let mc = pack_rgba(pal.marker);
    let r_mm = 5.5 / cam.scale.max(1e-9);
    let line_inst = |a: [f64; 2], b: [f64; 2]| SegmentInstance {
        p0: rel(a),
        p1: rel(b),
        bulge: 0.0,
        width_px: 1.5,
        rgba: mc,
        flags: 0,
        extra0: 0.0,
        extra1: 0.0,
        anchor: [0.0, 0.0],
    };
    for (i, &mp) in scene.live.snap_markers.iter().enumerate() {
        let kind = scene
            .live
            .snap_marker_kinds
            .get(i)
            .copied()
            .unwrap_or(SnapKind::End);
        match kind {
            SnapKind::End => {
                out.push(SegmentInstance {
                    p0: rel(mp),
                    p1: [0.0, 0.0],
                    bulge: 0.0,
                    width_px: 0.0,
                    rgba: mc,
                    flags: SHAPE_RECT_OUTLINE << FLAG_SHAPE_SHIFT,
                    extra0: 5.0,
                    extra1: 1.5,
                    anchor: [0.0, 0.0],
                });
            }
            SnapKind::Mid => {
                let top = [mp[0], mp[1] + r_mm];
                let br = [mp[0] + r_mm, mp[1] - r_mm * 0.78];
                let bl = [mp[0] - r_mm, mp[1] - r_mm * 0.78];
                out.push(line_inst(top, br));
                out.push(line_inst(br, bl));
                out.push(line_inst(bl, top));
            }
            SnapKind::Center => {
                out.push(SegmentInstance {
                    p0: rel(mp),
                    p1: [0.0, 0.0],
                    bulge: 0.0,
                    width_px: 0.0,
                    rgba: mc,
                    flags: SHAPE_RING << FLAG_SHAPE_SHIFT,
                    extra0: 5.5,
                    extra1: 1.5,
                    anchor: [0.0, 0.0],
                });
            }
            SnapKind::Quadrant => {
                let t = [mp[0], mp[1] + r_mm];
                let r = [mp[0] + r_mm, mp[1]];
                let b = [mp[0], mp[1] - r_mm];
                let l = [mp[0] - r_mm, mp[1]];
                out.push(line_inst(t, r));
                out.push(line_inst(r, b));
                out.push(line_inst(b, l));
                out.push(line_inst(l, t));
            }
            SnapKind::Intersection => {
                let d = r_mm * 0.9;
                out.push(line_inst([mp[0] - d, mp[1] - d], [mp[0] + d, mp[1] + d]));
                out.push(line_inst([mp[0] - d, mp[1] + d], [mp[0] + d, mp[1] - d]));
            }
            SnapKind::Grid => {
                let d = r_mm * 0.85;
                out.push(SegmentInstance {
                    p0: rel(mp),
                    p1: [0.0, 0.0],
                    bulge: 0.0,
                    width_px: 0.0,
                    rgba: mc,
                    flags: SHAPE_DOT << FLAG_SHAPE_SHIFT,
                    extra0: 1.8,
                    extra1: 0.0,
                    anchor: [0.0, 0.0],
                });
                out.push(line_inst([mp[0] - d, mp[1]], [mp[0] + d, mp[1]]));
                out.push(line_inst([mp[0], mp[1] - d], [mp[0], mp[1] + d]));
            }
        }
    }

    if let Some(head) = scene.live.head_mm {
        let hc = pack_rgba(pal.head);
        let arm_mm = 10.0 / cam.scale.max(1e-9);
        out.push(SegmentInstance {
            p0: rel(head),
            p1: [0.0, 0.0],
            bulge: 0.0,
            width_px: 0.0,
            rgba: hc,
            flags: SHAPE_RING << FLAG_SHAPE_SHIFT,
            extra0: 6.0,
            extra1: 1.5,
            anchor: [0.0, 0.0],
        });
        out.push(SegmentInstance {
            p0: rel([head[0] - arm_mm, head[1]]),
            p1: rel([head[0] + arm_mm, head[1]]),
            bulge: 0.0,
            width_px: 1.5,
            rgba: hc,
            flags: 0,
            extra0: 0.0,
            extra1: 0.0,
            anchor: [0.0, 0.0],
        });
        out.push(SegmentInstance {
            p0: rel([head[0], head[1] - arm_mm]),
            p1: rel([head[0], head[1] + arm_mm]),
            bulge: 0.0,
            width_px: 1.5,
            rgba: hc,
            flags: 0,
            extra0: 0.0,
            extra1: 0.0,
            anchor: [0.0, 0.0],
        });
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct UploadKey {
    scene_static_gen: u64,
    theme_mode: crate::colors::ThemeMode,
    colorblind: bool,
    show_grid: bool,
    opts_bits: u16,
}

fn view_opts_bits(opts: &crate::scene::ViewOptions) -> u16 {
    u16::from(opts.show_grid)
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
        | (u16::from(opts.unclosed_red) << 11)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StaticTexKey {
    upload_serial: u64,
    view: [u64; 7],
    tex_size: [u32; 2],
}

/// Standalone headless + two-layer cached `wgpu` instanced CAD backend.
pub struct WgpuInstancedBackend {
    pub adapter_name: String,
    pub backend_name: String,
    pub layer_cache: bool,
    device: wgpu::Device,
    queue: wgpu::Queue,
    state: GpuPipelineState,
    origin_mm: [f64; 2],
    upload_key: Option<UploadKey>,
    upload_serial: u64,
    static_buf: Option<wgpu::Buffer>,
    static_count: u32,
    static_tex_key: Option<StaticTexKey>,
    static_tex: Option<wgpu::Texture>,
    static_view: Option<wgpu::TextureView>,
    under_tex: Option<wgpu::Texture>,
    under_view: Option<wgpu::TextureView>,
    under_serial: u64,
    under_cut_sealed: usize,
    frame_tex: Option<wgpu::Texture>,
    frame_view: Option<wgpu::TextureView>,
    readback_buf: Option<wgpu::Buffer>,
    readback_cap: u64,
    live_buf: Option<wgpu::Buffer>,
    live_cap: u64,
    sealed_buf: Option<wgpu::Buffer>,
    sealed_cap: u64,
    stats: RenderStats,
}

impl WgpuInstancedBackend {
    /// Initialize a headless GPU device (prefers discrete Vulkan GPU, falls back cleanly).
    pub fn new_headless() -> Result<Self, String> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN
                | wgpu::Backends::DX12
                | wgpu::Backends::METAL
                | wgpu::Backends::GL,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
            apply_limit_buckets: false,
        }))
        .map_err(|e| format!("no wgpu adapter available: {e}"))?;
        let info = adapter.get_info();
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("rslaser_canvas_headless_device"),
            required_features: wgpu::Features::empty(),
            required_limits: wgpu::Limits::default(),
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            memory_hints: Default::default(),
            trace: wgpu::Trace::Off,
        }))
        .map_err(|e| format!("request_device failed: {e}"))?;
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let state = GpuPipelineState::new(&device, format);
        Ok(Self {
            adapter_name: info.name,
            backend_name: format!("{:?}", info.backend),
            layer_cache: true,
            device,
            queue,
            state,
            origin_mm: [0.0, 0.0],
            upload_key: None,
            upload_serial: 0,
            static_buf: None,
            static_count: 0,
            static_tex_key: None,
            static_tex: None,
            static_view: None,
            under_tex: None,
            under_view: None,
            under_serial: 0,
            under_cut_sealed: 0,
            frame_tex: None,
            frame_view: None,
            readback_buf: None,
            readback_cap: 0,
            live_buf: None,
            live_cap: 0,
            sealed_buf: None,
            sealed_cap: 0,
            stats: RenderStats::default(),
        })
    }

    fn ensure_textures(&mut self, w: u32, h: u32) {
        let need = self
            .static_tex
            .as_ref()
            .is_none_or(|t| t.width() != w || t.height() != h);
        if !need {
            return;
        }
        let make = |label: &str| {
            let tex = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.state.format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::COPY_SRC
                    | wgpu::TextureUsages::COPY_DST
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
            (tex, view)
        };
        let (st, sv) = make("rslaser_static_tex");
        let (ut, uv) = make("rslaser_under_tex");
        let (ft, fv) = make("rslaser_frame_tex");
        self.static_tex = Some(st);
        self.static_view = Some(sv);
        self.under_tex = Some(ut);
        self.under_view = Some(uv);
        self.frame_tex = Some(ft);
        self.frame_view = Some(fv);
        self.static_tex_key = None;
        self.under_cut_sealed = 0;
    }

    fn ensure_uploaded(&mut self, scene: &CanvasScene, theme: &ResolvedTheme, cam: &Camera2D) {
        let ukey = UploadKey {
            scene_static_gen: scene.static_gen,
            theme_mode: theme.mode,
            colorblind: theme.colorblind_palette,
            show_grid: scene.options.show_grid,
            opts_bits: view_opts_bits(&scene.options),
        };
        if self.static_buf.is_some()
            && self.upload_key.as_ref() == Some(&ukey)
            && !scene.options.show_grid
        {
            return;
        }
        if let Some(bb) = scene.drawing_bbox() {
            self.origin_mm = [0.5 * (bb[0] + bb[2]), 0.5 * (bb[1] + bb[3])];
        } else {
            self.origin_mm = [0.0, 0.0];
        }
        let instances = build_static_instances(scene, theme, self.origin_mm, Some(cam));
        let byte_len = (instances.len().max(1) * std::mem::size_of::<SegmentInstance>()) as u64;
        let buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("rslaser_static_instances"),
            size: byte_len,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        if !instances.is_empty() {
            self.queue
                .write_buffer(&buf, 0, bytemuck::cast_slice(&instances));
        }
        self.static_count = instances.len() as u32;
        self.static_buf = Some(buf);
        self.upload_key = Some(ukey);
        self.upload_serial = self.upload_serial.wrapping_add(1);
        self.stats.instances_uploaded = instances.len();
    }

    fn upload_dynamic_buf(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        slot: &mut Option<wgpu::Buffer>,
        cap: &mut u64,
        label: &str,
        data: &[SegmentInstance],
    ) {
        if data.is_empty() {
            return;
        }
        let bytes = bytemuck::cast_slice(data);
        let need = bytes.len() as u64;
        if slot.is_none() || *cap < need {
            let new_cap = need.next_power_of_two().max(4096);
            *slot = Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: new_cap,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }));
            *cap = new_cap;
        }
        queue.write_buffer(slot.as_ref().unwrap(), 0, bytes);
    }

    fn make_uniforms(&self, cam: &Camera2D, tex_w: u32, tex_h: u32, lod_enabled: bool) -> Uniforms {
        let (dev_origin, _) = cam.cache_device_rect();
        let sub_x = cam.viewport_offset_logical[0] * cam.dpr - (dev_origin[0] as f64);
        let sub_y = cam.viewport_offset_logical[1] * cam.dpr - (dev_origin[1] as f64);
        Uniforms {
            cam_offset_mm: [
                (cam.center_mm[0] - self.origin_mm[0]) as f32,
                (cam.center_mm[1] - self.origin_mm[1]) as f32,
            ],
            viewport_px: [tex_w as f32, tex_h as f32],
            scale_dev: (cam.scale * cam.dpr) as f32,
            dpr: cam.dpr as f32,
            lod_enabled: u32::from(lod_enabled),
            _pad0: 0,
            sub_offset_px: [sub_x as f32, sub_y as f32],
            _pad1: [0.0, 0.0],
        }
    }

    fn render_internal(
        &mut self,
        cam: &Camera2D,
        scene: &CanvasScene,
        theme: &ResolvedTheme,
        readback: bool,
    ) -> Result<Option<RenderTargetRgba>, String> {
        let t0 = Instant::now();
        let (_origin, [w, h]) = cam.cache_device_rect();
        self.ensure_textures(w, h);
        self.ensure_uploaded(scene, theme, cam);

        let uniforms = self.make_uniforms(cam, w, h, scene.is_lod_active());
        self.queue
            .write_buffer(&self.state.uniform_buf, 0, bytemuck::bytes_of(&uniforms));

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("rslaser_canvas_encoder"),
            });
        let bg = theme.palette.background.to_rgba_f32();
        let clear = wgpu::Color {
            r: f64::from(bg[0]),
            g: f64::from(bg[1]),
            b: f64::from(bg[2]),
            a: 1.0,
        };

        let stkey = StaticTexKey {
            upload_serial: self.upload_serial,
            view: cam.view_cache_key(),
            tex_size: [w, h],
        };
        let need_static = !self.layer_cache || self.static_tex_key.as_ref() != Some(&stkey);

        if need_static {
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("rslaser_static_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: self.static_view.as_ref().unwrap(),
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(clear),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if self.static_count > 0 {
                rpass.set_pipeline(&self.state.pipeline);
                rpass.set_bind_group(0, &self.state.bind_group, &[]);
                rpass.set_vertex_buffer(0, self.static_buf.as_ref().unwrap().slice(..));
                rpass.draw(0..6, 0..self.static_count);
            }
            drop(rpass);
            self.static_tex_key = Some(stkey);
            self.under_serial = 0;
            self.under_cut_sealed = 0;
            self.stats.static_rebuilds += 1;
            self.stats.full_renders += 1;
        } else {
            self.stats.cached_composites += 1;
        }

        let extent = wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        };

        let sealed_cut = if self.layer_cache {
            scene.live.cut_track.sealed_chunk_count()
        } else {
            0
        };

        let src_tex = if self.layer_cache && sealed_cut > 0 {
            if self.under_serial != self.upload_serial || self.under_cut_sealed > sealed_cut {
                encoder.copy_texture_to_texture(
                    self.static_tex.as_ref().unwrap().as_image_copy(),
                    self.under_tex.as_ref().unwrap().as_image_copy(),
                    extent,
                );
                self.under_serial = self.upload_serial;
                self.under_cut_sealed = 0;
            }
            if self.under_cut_sealed < sealed_cut {
                let mut sealed_inst = Vec::new();
                build_trail_instances(
                    &scene.live.cut_track,
                    self.under_cut_sealed..sealed_cut,
                    self.origin_mm,
                    &mut sealed_inst,
                );
                if !sealed_inst.is_empty() {
                    Self::upload_dynamic_buf(
                        &self.device,
                        &self.queue,
                        &mut self.sealed_buf,
                        &mut self.sealed_cap,
                        "rslaser_sealed_instances",
                        &sealed_inst,
                    );
                    let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("rslaser_under_pass"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: self.under_view.as_ref().unwrap(),
                            depth_slice: None,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Load,
                                store: wgpu::StoreOp::Store,
                            },
                        })],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                    rpass.set_pipeline(&self.state.pipeline);
                    rpass.set_bind_group(0, &self.state.bind_group, &[]);
                    rpass.set_vertex_buffer(0, self.sealed_buf.as_ref().unwrap().slice(..));
                    rpass.draw(0..6, 0..(sealed_inst.len() as u32));
                }
                self.under_cut_sealed = sealed_cut;
                self.stats.under_rebuilds += 1;
            }
            self.under_tex.as_ref().unwrap()
        } else {
            self.static_tex.as_ref().unwrap()
        };

        // Composite base -> frame_tex via hardware texture copy.
        encoder.copy_texture_to_texture(
            src_tex.as_image_copy(),
            self.frame_tex.as_ref().unwrap().as_image_copy(),
            extent,
        );

        // Build remaining live overlay instances.
        let mut live_inst = Vec::new();
        if sealed_cut < scene.live.cut_track.chunks.len() {
            build_trail_instances(
                &scene.live.cut_track,
                sealed_cut..scene.live.cut_track.chunks.len(),
                self.origin_mm,
                &mut live_inst,
            );
        }
        for tr in &scene.live.sim_trails {
            build_trail_instances(tr, 0..tr.chunks.len(), self.origin_mm, &mut live_inst);
        }
        build_live_non_trail_instances(scene, theme, self.origin_mm, cam, &mut live_inst);

        if !live_inst.is_empty() {
            Self::upload_dynamic_buf(
                &self.device,
                &self.queue,
                &mut self.live_buf,
                &mut self.live_cap,
                "rslaser_live_instances",
                &live_inst,
            );
            let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("rslaser_live_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: self.frame_view.as_ref().unwrap(),
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            rpass.set_pipeline(&self.state.pipeline);
            rpass.set_bind_group(0, &self.state.bind_group, &[]);
            rpass.set_vertex_buffer(0, self.live_buf.as_ref().unwrap().slice(..));
            rpass.draw(0..6, 0..(live_inst.len() as u32));
        }

        let target = if readback {
            let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
            let row_bytes = w * 4;
            let padded_row = row_bytes.div_ceil(align) * align;
            let total = (padded_row * h) as u64;
            if self.readback_buf.is_none() || self.readback_cap < total {
                self.readback_buf = Some(self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("rslaser_readback"),
                    size: total,
                    usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                    mapped_at_creation: false,
                }));
                self.readback_cap = total;
            }
            encoder.copy_texture_to_buffer(
                self.frame_tex.as_ref().unwrap().as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: self.readback_buf.as_ref().unwrap(),
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(padded_row),
                        rows_per_image: Some(h),
                    },
                },
                extent,
            );
            self.queue.submit(Some(encoder.finish()));
            let slice = self.readback_buf.as_ref().unwrap().slice(..total);
            let (tx, rx) = std::sync::mpsc::channel();
            slice.map_async(wgpu::MapMode::Read, move |res| {
                let _ = tx.send(res);
            });
            let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
            rx.recv()
                .map_err(|e| format!("readback channel error: {e}"))?
                .map_err(|e| format!("map_async failed: {e}"))?;
            let mapped = slice
                .get_mapped_range()
                .map_err(|e| format!("get_mapped_range failed: {e}"))?;
            let mut pixels = vec![0_u8; (w * h * 4) as usize];
            for row in 0..h {
                let src_off = (row * padded_row) as usize;
                let dst_off = (row * row_bytes) as usize;
                pixels[dst_off..dst_off + row_bytes as usize]
                    .copy_from_slice(&mapped[src_off..src_off + row_bytes as usize]);
            }
            drop(mapped);
            self.readback_buf.as_ref().unwrap().unmap();
            Some(RenderTargetRgba {
                width: w,
                height: h,
                pixels,
            })
        } else {
            self.queue.submit(Some(encoder.finish()));
            let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
            None
        };

        self.stats.segments_drawn = self.static_count as usize + live_inst.len();
        self.stats.last_frame_ms = t0.elapsed().as_secs_f64() * 1000.0;
        Ok(target)
    }

    /// Submit and synchronize on the GPU without CPU pixel readback (true GPU frame-time bench).
    pub fn render_gpu_only(
        &mut self,
        cam: &Camera2D,
        scene: &CanvasScene,
        theme: &ResolvedTheme,
    ) -> Result<f64, String> {
        self.render_internal(cam, scene, theme, false)?;
        Ok(self.stats.last_frame_ms)
    }

    /// Bypass static & `_under` caches and read back pixels (equality verification).
    pub fn render_uncached(
        &mut self,
        cam: &Camera2D,
        scene: &CanvasScene,
        theme: &ResolvedTheme,
    ) -> Result<RenderTargetRgba, String> {
        let prev = self.layer_cache;
        self.layer_cache = false;
        let res = self.render_internal(cam, scene, theme, true);
        self.layer_cache = prev;
        Ok(res?.expect("readback buffer"))
    }
}

impl CanvasBackend for WgpuInstancedBackend {
    fn kind(&self) -> BackendKind {
        BackendKind::WgpuInstanced
    }

    fn stats(&self) -> RenderStats {
        self.stats
    }

    fn reset_stats(&mut self) {
        self.stats = RenderStats::default();
    }

    fn invalidate_static(&mut self) {
        self.upload_key = None;
        self.static_tex_key = None;
        self.under_serial = 0;
        self.under_cut_sealed = 0;
    }

    fn render_frame(
        &mut self,
        cam: &Camera2D,
        scene: &CanvasScene,
        theme: &ResolvedTheme,
    ) -> Result<RenderTargetRgba, String> {
        Ok(self
            .render_internal(cam, scene, theme, true)?
            .expect("readback buffer"))
    }
}

// --------------------------------------------------------------------------- egui_wgpu Callback

struct EguiWgpuResources {
    pipeline: GpuPipelineState,
    static_buf: Option<wgpu::Buffer>,
    static_count: u32,
    upload_key: u64,
    live_buf: Option<wgpu::Buffer>,
    live_count: u32,
}

/// Live `egui_wgpu::CallbackTrait` rendering directly into an `egui-wgpu` render pass.
pub struct WgpuCanvasCallback {
    pub upload_key: u64,
    pub static_instances: Option<Arc<Vec<SegmentInstance>>>,
    pub live_instances: Vec<SegmentInstance>,
    pub cam_offset_mm: [f32; 2],
    pub viewport_px: [f32; 2],
    pub scale_dev: f32,
    pub dpr: f32,
    pub lod_enabled: bool,
}

impl egui_wgpu::CallbackTrait for WgpuCanvasCallback {
    fn prepare(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        _screen_descriptor: &egui_wgpu::ScreenDescriptor,
        _egui_encoder: &mut wgpu::CommandEncoder,
        callback_resources: &mut egui_wgpu::CallbackResources,
    ) -> Vec<wgpu::CommandBuffer> {
        let res = callback_resources
            .entry::<EguiWgpuResources>()
            .or_insert_with(|| EguiWgpuResources {
                pipeline: GpuPipelineState::new(device, wgpu::TextureFormat::Rgba8UnormSrgb),
                static_buf: None,
                static_count: 0,
                upload_key: 0,
                live_buf: None,
                live_count: 0,
            });
        let u = Uniforms {
            cam_offset_mm: self.cam_offset_mm,
            viewport_px: self.viewport_px,
            scale_dev: self.scale_dev,
            dpr: self.dpr,
            lod_enabled: u32::from(self.lod_enabled),
            _pad0: 0,
            sub_offset_px: [0.0, 0.0],
            _pad1: [0.0, 0.0],
        };
        queue.write_buffer(&res.pipeline.uniform_buf, 0, bytemuck::bytes_of(&u));

        if let Some(inst) = &self.static_instances {
            if res.static_buf.is_none() || res.upload_key != self.upload_key {
                let bytes = bytemuck::cast_slice(inst.as_slice());
                let buf = device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("egui_rslaser_static"),
                    size: (bytes.len() as u64).max(64),
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                if !bytes.is_empty() {
                    queue.write_buffer(&buf, 0, bytes);
                }
                res.static_buf = Some(buf);
                res.static_count = inst.len() as u32;
                res.upload_key = self.upload_key;
            }
        }

        if !self.live_instances.is_empty() {
            let bytes = bytemuck::cast_slice(&self.live_instances);
            let buf = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("egui_rslaser_live"),
                size: bytes.len() as u64,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            queue.write_buffer(&buf, 0, bytes);
            res.live_buf = Some(buf);
            res.live_count = self.live_instances.len() as u32;
        } else {
            res.live_count = 0;
        }
        Vec::new()
    }

    fn paint(
        &self,
        _info: egui::PaintCallbackInfo,
        render_pass: &mut wgpu::RenderPass<'static>,
        callback_resources: &egui_wgpu::CallbackResources,
    ) {
        let Some(res) = callback_resources.get::<EguiWgpuResources>() else {
            return;
        };
        render_pass.set_pipeline(&res.pipeline.pipeline);
        render_pass.set_bind_group(0, &res.pipeline.bind_group, &[]);
        if res.static_count > 0 {
            if let Some(sb) = &res.static_buf {
                render_pass.set_vertex_buffer(0, sb.slice(..));
                render_pass.draw(0..6, 0..res.static_count);
            }
        }
        if res.live_count > 0 {
            if let Some(lb) = &res.live_buf {
                render_pass.set_vertex_buffer(0, lb.slice(..));
                render_pass.draw(0..6, 0..res.live_count);
            }
        }
    }
}

/// Expose whether a `CanvasSegment` converts cleanly to GPU bulge representation.
pub fn segment_to_gpu_bulges(seg: CanvasSegment) -> Vec<([f64; 2], [f64; 2], f64)> {
    seg.split_for_gpu()
        .into_iter()
        .flatten()
        .map(|s| (s.start(), s.end(), s.bulge()))
        .collect()
}
