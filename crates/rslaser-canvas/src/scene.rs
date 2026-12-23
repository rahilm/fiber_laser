//! Self-contained CAD/CAM scene representation, toolpath overlay, raster layer, and live trails.

use crate::camera::LengthUnit;
use crate::colors::{CanvasPalette, Rgba};
use crate::spatial::SnapKind;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::f64::consts::{PI, TAU};

const fn default_true() -> bool {
    true
}

/// Above this contour count, omit per-contour markers and degrade tiny contours to a 1px dot.
pub const LOD_CONTOURS: usize = 3000;
/// Contours whose max screen dimension is strictly below this threshold render as a 1px point.
pub const LOD_TINY_PX: f64 = 3.0;
/// Default hairline stroke width in logical pixels.
pub const HAIRLINE_PX: f64 = 1.0;
/// Smallest on-screen kerf width (px) at which the translucent kerf band is drawn.
pub const KERF_BAND_MIN_PX: f64 = 2.0;
/// Pierce ring radius and stroke width (logical px).
pub const PIERCE_RING_RADIUS_PX: f64 = 3.5;
pub const PIERCE_RING_WIDTH_PX: f64 = 1.6;
/// Start dot radius (logical px).
pub const START_DOT_RADIUS_PX: f64 = 2.5;
/// Minimum screen length of a lead-in glyph (logical px).
pub const LEAD_GLYPH_MIN_PX: f64 = 12.0;
/// Direction arrow chevron arm length (logical px).
pub const ARROW_CHEVRON_PX: f64 = 9.0;
/// Live cut track stroke width (logical px).
pub const TRACK_PX: f64 = 2.5;
/// Hard pixel budget for raster engraving bitmaps.
pub const RASTER_MAX_PIXELS: usize = 16_000_000;
/// Default chunk thresholds for `ChunkedTrail` (matching `_Trail` in `canvas.py`).
pub const TRAIL_CHUNK: usize = 250;
pub const TRAIL_CHUNK_MAX: usize = 2000;

/// Compute bounding box union.
#[inline]
pub fn union_bbox(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

#[inline]
pub fn bbox_intersects(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] <= b[2] && a[2] >= b[0] && a[1] <= b[3] && a[3] >= b[1]
}

#[inline]
pub fn bbox_contains(outer: [f64; 4], inner: [f64; 4]) -> bool {
    outer[0] <= inner[0] && outer[2] >= inner[2] && outer[1] <= inner[1] && outer[3] >= inner[3]
}

#[inline]
pub fn dist2d(a: [f64; 2], b: [f64; 2]) -> f64 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    dx.hypot(dy)
}

/// Normalize angle into `[0, 2*PI)`.
#[inline]
fn wrap_pos_angle(mut d: f64) -> f64 {
    while d <= 1e-12 {
        d += TAU;
    }
    while d > TAU + 1e-12 {
        d -= TAU;
    }
    d
}

/// Normalize angle into `[-2*PI, 0)`.
#[inline]
fn wrap_neg_angle(mut d: f64) -> f64 {
    while d >= -1e-12 {
        d -= TAU;
    }
    while d < -TAU - 1e-12 {
        d += TAU;
    }
    d
}

/// Geometric segment primitive: line or true circular arc (world mm, Y-up).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum CanvasSegment {
    Line {
        p0: [f64; 2],
        p1: [f64; 2],
    },
    Arc {
        p0: [f64; 2],
        p1: [f64; 2],
        center: [f64; 2],
        ccw: bool,
    },
}

impl CanvasSegment {
    pub fn line(p0: [f64; 2], p1: [f64; 2]) -> Self {
        Self::Line { p0, p1 }
    }

    pub fn arc(p0: [f64; 2], p1: [f64; 2], center: [f64; 2], ccw: bool) -> Self {
        Self::Arc {
            p0,
            p1,
            center,
            ccw,
        }
    }

    /// DXF-style bulge (`tan(sweep / 4)`, positive = CCW).
    pub fn from_bulge(p0: [f64; 2], p1: [f64; 2], bulge: f64) -> Self {
        let chord = dist2d(p0, p1);
        if bulge.abs() < 1e-12 || chord < 1e-12 {
            return Self::Line { p0, p1 };
        }
        let sweep = 4.0 * bulge.atan();
        let half = (sweep.abs() * 0.5).sin();
        if half.abs() < 1e-12 {
            return Self::Line { p0, p1 };
        }
        let r = chord / (2.0 * half);
        let mx = 0.5 * (p0[0] + p1[0]);
        let my = 0.5 * (p0[1] + p1[1]);
        let ux = (p1[0] - p0[0]) / chord;
        let uy = (p1[1] - p0[1]) / chord;
        let h = r * (sweep * 0.5).cos() * if sweep > 0.0 { 1.0 } else { -1.0 };
        let center = [mx - uy * h, my + ux * h];
        Self::Arc {
            p0,
            p1,
            center,
            ccw: sweep > 0.0,
        }
    }

    pub fn start(&self) -> [f64; 2] {
        match *self {
            Self::Line { p0, .. } | Self::Arc { p0, .. } => p0,
        }
    }

    pub fn end(&self) -> [f64; 2] {
        match *self {
            Self::Line { p1, .. } | Self::Arc { p1, .. } => p1,
        }
    }

    pub fn is_full_circle(&self) -> bool {
        match *self {
            Self::Line { .. } => false,
            Self::Arc { p0, p1, center, .. } => dist2d(p0, center) > 1e-9 && dist2d(p0, p1) <= 1e-9,
        }
    }

    /// Signed sweep angle in radians (`+` CCW, `-` CW).
    pub fn arc_sweep(&self) -> Option<(f64, f64, f64)> {
        match *self {
            Self::Line { .. } => None,
            Self::Arc {
                p0,
                p1,
                center,
                ccw,
            } => {
                let r = dist2d(p0, center);
                if r <= 1e-12 {
                    return None;
                }
                let a0 = (p0[1] - center[1]).atan2(p0[0] - center[0]);
                let a1 = (p1[1] - center[1]).atan2(p1[0] - center[0]);
                let d = a1 - a0;
                let sweep = if ccw {
                    wrap_pos_angle(d)
                } else {
                    wrap_neg_angle(d)
                };
                Some((r, a0, sweep))
            }
        }
    }

    /// DXF bulge value for this segment (`0.0` for lines; `0.0` for full circle sentinel).
    pub fn bulge(&self) -> f64 {
        match self.arc_sweep() {
            None => 0.0,
            Some((_, _, sweep)) => {
                if sweep.abs() >= TAU - 1e-7 {
                    // Caller should split full circles into two semicircles for bulge encoding.
                    0.0
                } else {
                    (sweep * 0.25).tan()
                }
            }
        }
    }

    pub fn length(&self) -> f64 {
        match *self {
            Self::Line { p0, p1 } => dist2d(p0, p1),
            Self::Arc { .. } => self
                .arc_sweep()
                .map(|(r, _, sweep)| r * sweep.abs())
                .unwrap_or(0.0),
        }
    }

    pub fn point_at(&self, t: f64) -> [f64; 2] {
        match *self {
            Self::Line { p0, p1 } => [p0[0] + (p1[0] - p0[0]) * t, p0[1] + (p1[1] - p0[1]) * t],
            Self::Arc { center, p0, .. } => match self.arc_sweep() {
                None => p0,
                Some((r, a0, sweep)) => {
                    let a = a0 + sweep * t;
                    [center[0] + r * a.cos(), center[1] + r * a.sin()]
                }
            },
        }
    }

    pub fn tangent_at(&self, t: f64) -> [f64; 2] {
        match *self {
            Self::Line { p0, p1 } => {
                let dx = p1[0] - p0[0];
                let dy = p1[1] - p0[1];
                let n = dx.hypot(dy);
                if n > 1e-12 {
                    [dx / n, dy / n]
                } else {
                    [1.0, 0.0]
                }
            }
            Self::Arc { ccw, .. } => match self.arc_sweep() {
                None => [1.0, 0.0],
                Some((_, a0, sweep)) => {
                    let a = a0 + sweep * t;
                    if ccw {
                        [-a.sin(), a.cos()]
                    } else {
                        [a.sin(), -a.cos()]
                    }
                }
            },
        }
    }

    pub fn bbox(&self) -> [f64; 4] {
        match *self {
            Self::Line { p0, p1 } => [
                p0[0].min(p1[0]),
                p0[1].min(p1[1]),
                p0[0].max(p1[0]),
                p0[1].max(p1[1]),
            ],
            Self::Arc { p0, p1, center, .. } => {
                let mut bb = [
                    p0[0].min(p1[0]),
                    p0[1].min(p1[1]),
                    p0[0].max(p1[0]),
                    p0[1].max(p1[1]),
                ];
                if let Some((r, a0, sweep)) = self.arc_sweep() {
                    let lo = if sweep >= 0.0 { a0 } else { a0 + sweep };
                    let hi = if sweep >= 0.0 { a0 + sweep } else { a0 };
                    for k in -4..=8 {
                        let qa = (k as f64) * (PI * 0.5);
                        if qa >= lo - 1e-9 && qa <= hi + 1e-9 {
                            let px = center[0] + r * qa.cos();
                            let py = center[1] + r * qa.sin();
                            bb = union_bbox(bb, [px, py, px, py]);
                        }
                    }
                }
                bb
            }
        }
    }

    /// Exact Euclidean distance from point `p` to this line or circular arc.
    pub fn distance_to_point(&self, p: [f64; 2]) -> f64 {
        match *self {
            Self::Line { p0, p1 } => {
                let dx = p1[0] - p0[0];
                let dy = p1[1] - p0[1];
                let l2 = dx * dx + dy * dy;
                let t = if l2 <= 1e-24 {
                    0.0
                } else {
                    (((p[0] - p0[0]) * dx + (p[1] - p0[1]) * dy) / l2).clamp(0.0, 1.0)
                };
                dist2d(p, [p0[0] + t * dx, p0[1] + t * dy])
            }
            Self::Arc {
                p0,
                p1,
                center,
                ccw,
            } => {
                let Some((r, a0, sweep)) = self.arc_sweep() else {
                    return dist2d(p, p0);
                };
                let dp = dist2d(p, center);
                if dp <= 1e-12 {
                    return r;
                }
                let ap = (p[1] - center[1]).atan2(p[0] - center[0]);
                let inside = if ccw {
                    let mut d = ap - a0;
                    while d < 0.0 {
                        d += TAU;
                    }
                    d <= sweep + 1e-9
                } else {
                    let mut d = a0 - ap;
                    while d < 0.0 {
                        d += TAU;
                    }
                    d <= (-sweep) + 1e-9
                };
                if inside {
                    (dp - r).abs()
                } else {
                    dist2d(p, p0).min(dist2d(p, p1))
                }
            }
        }
    }

    /// Project point `p` onto the closest point on this line or circular arc.
    pub fn project_point(&self, p: [f64; 2]) -> [f64; 2] {
        match *self {
            Self::Line { p0, p1 } => {
                let dx = p1[0] - p0[0];
                let dy = p1[1] - p0[1];
                let l2 = dx * dx + dy * dy;
                let t = if l2 <= 1e-24 {
                    0.0
                } else {
                    (((p[0] - p0[0]) * dx + (p[1] - p0[1]) * dy) / l2).clamp(0.0, 1.0)
                };
                [p0[0] + t * dx, p0[1] + t * dy]
            }
            Self::Arc {
                p0,
                p1,
                center,
                ccw,
            } => {
                let Some((r, a0, sweep)) = self.arc_sweep() else {
                    return p0;
                };
                let vx = p[0] - center[0];
                let vy = p[1] - center[1];
                let dp = vx.hypot(vy);
                if dp <= 1e-12 {
                    return p0;
                }
                let ap = vy.atan2(vx);
                let inside = if ccw {
                    let mut d = ap - a0;
                    while d < 0.0 {
                        d += TAU;
                    }
                    d <= sweep + 1e-9
                } else {
                    let mut d = a0 - ap;
                    while d < 0.0 {
                        d += TAU;
                    }
                    d <= (-sweep) + 1e-9
                };
                if inside {
                    [center[0] + r * (vx / dp), center[1] + r * (vy / dp)]
                } else if dist2d(p, p0) <= dist2d(p, p1) {
                    p0
                } else {
                    p1
                }
            }
        }
    }

    /// Return a translated copy of this segment.
    #[inline]
    pub fn translated(self, dx: f64, dy: f64) -> Self {
        match self {
            Self::Line { p0, p1 } => Self::Line {
                p0: [p0[0] + dx, p0[1] + dy],
                p1: [p1[0] + dx, p1[1] + dy],
            },
            Self::Arc {
                p0,
                p1,
                center,
                ccw,
            } => Self::Arc {
                p0: [p0[0] + dx, p0[1] + dy],
                p1: [p1[0] + dx, p1[1] + dy],
                center: [center[0] + dx, center[1] + dy],
                ccw,
            },
        }
    }

    /// Return a rotated copy of this segment (CCW around `center` by `angle_rad`).
    #[inline]
    pub fn rotated(self, center: [f64; 2], angle_rad: f64) -> Self {
        let (s, c) = angle_rad.sin_cos();
        let rot = |p: [f64; 2]| -> [f64; 2] {
            let dx = p[0] - center[0];
            let dy = p[1] - center[1];
            [center[0] + dx * c - dy * s, center[1] + dx * s + dy * c]
        };
        match self {
            Self::Line { p0, p1 } => Self::Line {
                p0: rot(p0),
                p1: rot(p1),
            },
            Self::Arc {
                p0,
                p1,
                center: ac,
                ccw,
            } => Self::Arc {
                p0: rot(p0),
                p1: rot(p1),
                center: rot(ac),
                ccw,
            },
        }
    }

    /// Translate in place.
    #[inline]
    pub fn translate(&mut self, dx: f64, dy: f64) {
        *self = self.translated(dx, dy);
    }

    /// Rotate CCW in place around `center` by `angle_rad`.
    #[inline]
    pub fn rotate_about(&mut self, center: [f64; 2], angle_rad: f64) {
        *self = self.rotated(center, angle_rad);
    }

    /// Scale in place around `anchor` by `(sx, sy)`. For circular arcs under uniform scaling
    /// or axis reflections this stays exact; flips `ccw` when `sx * sy < 0.0`.
    #[inline]
    pub fn scale_about(&mut self, anchor: [f64; 2], sx: f64, sy: f64) {
        let sc = |p: [f64; 2]| -> [f64; 2] {
            [
                anchor[0] + (p[0] - anchor[0]) * sx,
                anchor[1] + (p[1] - anchor[1]) * sy,
            ]
        };
        match self {
            Self::Line { p0, p1 } => {
                *p0 = sc(*p0);
                *p1 = sc(*p1);
            }
            Self::Arc {
                p0,
                p1,
                center,
                ccw,
            } => {
                *p0 = sc(*p0);
                *p1 = sc(*p1);
                *center = sc(*center);
                if sx * sy < 0.0 {
                    *ccw = !*ccw;
                }
            }
        }
    }

    /// Flatten into polyline points with max chord error `tol_mm`.
    pub fn flatten_into(&self, tol_mm: f64, out: &mut Vec<[f64; 2]>) {
        match *self {
            Self::Line { p0, p1 } => {
                if out.is_empty() || dist2d(*out.last().unwrap(), p0) > 1e-9 {
                    out.push(p0);
                }
                out.push(p1);
            }
            Self::Arc { p0, center, .. } => {
                let Some((r, a0, sweep)) = self.arc_sweep() else {
                    if out.is_empty() || dist2d(*out.last().unwrap(), p0) > 1e-9 {
                        out.push(p0);
                    }
                    return;
                };
                let tol = tol_mm.max(1e-4);
                let ratio = (1.0 - tol / r.max(tol)).clamp(-1.0, 1.0);
                let max_step = 2.0 * ratio.acos();
                let n = if max_step > 1e-6 {
                    ((sweep.abs() / max_step).ceil() as usize).clamp(4, 512)
                } else {
                    64
                };
                if out.is_empty() || dist2d(*out.last().unwrap(), p0) > 1e-9 {
                    out.push(p0);
                }
                for i in 1..=n {
                    let a = a0 + sweep * (i as f64 / n as f64);
                    out.push([center[0] + r * a.cos(), center[1] + r * a.sin()]);
                }
            }
        }
    }

    /// Split full circles into two semicircles so a single bulge `tan(sweep/4)` represents them exactly.
    pub fn split_for_gpu(self) -> [Option<Self>; 2] {
        if self.is_full_circle() {
            if let Self::Arc {
                p0, center, ccw, ..
            } = self
            {
                let mid = [2.0 * center[0] - p0[0], 2.0 * center[1] - p0[1]];
                return [
                    Some(Self::Arc {
                        p0,
                        p1: mid,
                        center,
                        ccw,
                    }),
                    Some(Self::Arc {
                        p0: mid,
                        p1: p0,
                        center,
                        ccw,
                    }),
                ];
            }
        }
        [Some(self), None]
    }
}

/// A single contour on a part.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanvasContour {
    pub segments: Vec<CanvasSegment>,
    pub closed: bool,
    pub is_point: bool,
    pub bbox: [f64; 4],
}

impl CanvasContour {
    pub fn new(segments: Vec<CanvasSegment>, closed: bool) -> Self {
        let is_point = segments.len() == 1
            && matches!(segments[0], CanvasSegment::Line { p0, p1 } if dist2d(p0, p1) <= 1e-9);
        let bbox = compute_segments_bbox(&segments);
        Self {
            segments,
            closed,
            is_point,
            bbox,
        }
    }

    pub fn recompute_bbox(&mut self) {
        self.bbox = compute_segments_bbox(&self.segments);
    }

    pub fn length(&self) -> f64 {
        self.segments.iter().map(CanvasSegment::length).sum()
    }

    pub fn flatten(&self, tol_mm: f64) -> Vec<[f64; 2]> {
        let mut pts = Vec::with_capacity(self.segments.len() + 1);
        for seg in &self.segments {
            seg.flatten_into(tol_mm, &mut pts);
        }
        pts
    }

    pub fn start_point(&self) -> Option<[f64; 2]> {
        self.segments.first().map(CanvasSegment::start)
    }

    pub fn end_point(&self) -> Option<[f64; 2]> {
        self.segments.last().map(CanvasSegment::end)
    }

    pub fn start_direction(&self) -> [f64; 2] {
        self.segments
            .first()
            .map(|s| s.tangent_at(0.0))
            .unwrap_or([1.0, 0.0])
    }
}

fn compute_segments_bbox(segments: &[CanvasSegment]) -> [f64; 4] {
    let Some(first) = segments.first() else {
        return [0.0, 0.0, 0.0, 0.0];
    };
    let mut bb = first.bbox();
    for seg in &segments[1..] {
        bb = union_bbox(bb, seg.bbox());
    }
    bb
}

/// Run-length encoded raster engraving row span `(y, x0, x1)` in part-local mm.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RasterRun {
    pub y: f64,
    pub x0: f64,
    pub x1: f64,
}

/// Raster engraving bitmap capped at `RASTER_MAX_PIXELS` via integer stride `k`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RasterLayer {
    pub frame: [f64; 4],
    pub rho: f64,
    pub stride_k: usize,
    pub width: usize,
    pub height: usize,
    /// Local world rect `[x, y, w, h]` corresponding to the decoded bitmap.
    pub rect_mm: [f64; 4],
    /// Alpha mask bytes (`0` empty, `255` burn) in row-major order, length `width * height`.
    pub mask: Vec<u8>,
}

impl RasterLayer {
    /// Decode burn runs into a pixel mask capped at `RASTER_MAX_PIXELS` (`16,000,000`).
    pub fn from_runs(runs: &[RasterRun], frame: [f64; 4], rho: f64) -> Self {
        if runs.is_empty() || rho <= 0.0 {
            return Self {
                frame,
                rho,
                stride_k: 1,
                width: 0,
                height: 0,
                rect_mm: [frame[0], frame[1], 0.0, 0.0],
                mask: Vec::new(),
            };
        }
        let [xa, ya, xb, _yb] = frame;
        let max_y = runs.iter().map(|r| r.y).fold(f64::NEG_INFINITY, f64::max);
        let ncol = (((xb - xa) * rho).round_ties_even() as i64).max(1) as usize;
        let nrow = ((((max_y - ya) * rho).round_ties_even() as i64).max(0) as usize) + 1;
        let mut k = 1_usize;
        while (ncol / k + 1).saturating_mul((nrow.saturating_sub(1)) / k + 1) > RASTER_MAX_PIXELS {
            k += 1;
        }
        let w = ncol / k + 1;
        let h = (nrow - 1) / k + 1;
        let mut diff = vec![0_i32; h * (w + 1)];
        let ki = k as i64;
        for run in runs {
            let lo = run.x0.min(run.x1);
            let hi = run.x0.max(run.x1);
            let c0_raw = ((lo - xa) * rho).round_ties_even() as i64;
            let c1_raw = ((hi - xa) * rho).round_ties_even() as i64;
            let c0 = c0_raw.div_euclid(ki).clamp(0, (ncol / k) as i64) as usize;
            let c1 = (-((-c1_raw).div_euclid(ki))).clamp(0, (ncol / k + 1) as i64) as usize;
            let c1 = c1.max(c0 + 1).min(w);
            let pr_raw = ((run.y - ya) * rho).round_ties_even() as i64;
            let pr = pr_raw.div_euclid(ki).clamp(0, (h - 1) as i64) as usize;
            diff[pr * (w + 1) + c0] += 1;
            diff[pr * (w + 1) + c1] -= 1;
        }
        let mut mask = vec![0_u8; w * h];
        for row in 0..h {
            let mut acc = 0_i32;
            let base_d = row * (w + 1);
            let base_m = row * w;
            for col in 0..w {
                acc += diff[base_d + col];
                if acc > 0 {
                    mask[base_m + col] = 255;
                }
            }
        }
        let px = (k as f64) / rho;
        Self {
            frame,
            rho,
            stride_k: k,
            width: w,
            height: h,
            rect_mm: [xa, ya - 0.5 / rho, (w as f64) * px, (h as f64) * px],
            mask,
        }
    }

    pub fn px_mm(&self) -> f64 {
        self.rect_mm[2] / (self.width.max(1) as f64)
    }

    /// Dynamic smooth-vs-nearest LOD: smooth when zoomed out (`px_mm * scale < 1.0`).
    #[inline]
    pub fn should_smooth(&self, scale_px_per_mm: f64) -> bool {
        self.px_mm() * scale_px_per_mm < 1.0
    }

    pub fn world_bbox(&self) -> [f64; 4] {
        [
            self.rect_mm[0],
            self.rect_mm[1],
            self.rect_mm[0] + self.rect_mm[2],
            self.rect_mm[1] + self.rect_mm[3],
        ]
    }
}

/// CAD part containing one or more contours and an optional raster engraving layer.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanvasPart {
    pub id: u64,
    pub name: String,
    pub layer: u8,
    pub selected: bool,
    pub contours: Vec<CanvasContour>,
    pub raster: Option<RasterLayer>,
    pub kerf_width_mm: f64,
    pub lead_error: bool,
    pub bbox: [f64; 4],
}

impl CanvasPart {
    pub fn new(id: u64, name: impl Into<String>, layer: u8, contours: Vec<CanvasContour>) -> Self {
        let bbox = compute_part_bbox(&contours, None);
        Self {
            id,
            name: name.into(),
            layer,
            selected: false,
            contours,
            raster: None,
            kerf_width_mm: 0.0,
            lead_error: false,
            bbox,
        }
    }

    pub fn with_raster(mut self, raster: RasterLayer) -> Self {
        self.bbox = compute_part_bbox(&self.contours, Some(&raster));
        self.raster = Some(raster);
        self
    }

    pub fn recompute_bbox(&mut self) {
        self.bbox = compute_part_bbox(&self.contours, self.raster.as_ref());
    }
}

fn compute_part_bbox(contours: &[CanvasContour], raster: Option<&RasterLayer>) -> [f64; 4] {
    let mut bb: Option<[f64; 4]> = None;
    for c in contours {
        if !c.segments.is_empty() {
            bb = Some(match bb {
                None => c.bbox,
                Some(prev) => union_bbox(prev, c.bbox),
            });
        }
    }
    if let Some(r) = raster {
        if r.width > 0 && r.height > 0 {
            let rb = r.world_bbox();
            bb = Some(match bb {
                None => rb,
                Some(prev) => union_bbox(prev, rb),
            });
        }
    }
    bb.unwrap_or([0.0, 0.0, 0.0, 0.0])
}

/// Line dash pattern (matching Qt pen styles in `canvas.py`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LinePattern {
    Solid,
    Dash,
    Dot,
    DashDot,
}

impl LinePattern {
    /// Pattern code for WGSL shaders: `0=solid, 1=dash, 2=dot, 3=dash_dot`.
    pub const fn shader_code(self) -> u32 {
        match self {
            LinePattern::Solid => 0,
            LinePattern::Dash => 1,
            LinePattern::Dot => 2,
            LinePattern::DashDot => 3,
        }
    }

    /// Logical-pixel dash/gap sequence for CPU rasterizers (`tiny-skia` / `egui`).
    pub const fn dash_array(self, width_px: f32) -> &'static [f32] {
        match self {
            LinePattern::Solid => &[],
            LinePattern::Dash => {
                if width_px >= 1.4 {
                    &[6.0, 3.0]
                } else {
                    &[4.0, 2.0]
                }
            }
            LinePattern::Dot => &[1.5, 3.0],
            LinePattern::DashDot => &[8.0, 3.0, 1.5, 3.0],
        }
    }
}

/// The 7 planned-toolpath roles from `canvas.py::TOOLPATH_STYLE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ToolpathRole {
    Rapid,
    Cut,
    Kerf,
    Gap,
    LeadOut,
    LeadIn,
    BadLead,
}

impl ToolpathRole {
    pub const ALL_ORDERED: [ToolpathRole; 7] = [
        ToolpathRole::Rapid,
        ToolpathRole::Cut,
        ToolpathRole::Kerf,
        ToolpathRole::Gap,
        ToolpathRole::LeadOut,
        ToolpathRole::LeadIn,
        ToolpathRole::BadLead,
    ];

    pub const fn z_order(self) -> f32 {
        match self {
            ToolpathRole::Rapid => 0.4,
            ToolpathRole::Cut => 0.5,
            ToolpathRole::Kerf => 1.5,
            ToolpathRole::Gap => 1.6,
            ToolpathRole::LeadOut => 2.0,
            ToolpathRole::LeadIn => 2.1,
            ToolpathRole::BadLead => 2.2,
        }
    }

    pub const fn width_px(self) -> f32 {
        match self {
            ToolpathRole::Rapid | ToolpathRole::Cut => HAIRLINE_PX as f32,
            ToolpathRole::Kerf => 1.5,
            ToolpathRole::Gap
            | ToolpathRole::LeadOut
            | ToolpathRole::LeadIn
            | ToolpathRole::BadLead => 2.0,
        }
    }

    pub const fn pattern(self) -> LinePattern {
        match self {
            ToolpathRole::Rapid => LinePattern::Dash,
            ToolpathRole::Cut
            | ToolpathRole::Kerf
            | ToolpathRole::LeadIn
            | ToolpathRole::BadLead => LinePattern::Solid,
            ToolpathRole::Gap => LinePattern::Dot,
            ToolpathRole::LeadOut => LinePattern::DashDot,
        }
    }

    pub fn color(self, palette: &CanvasPalette) -> Rgba {
        match self {
            ToolpathRole::Rapid => palette.rapid,
            ToolpathRole::Cut => palette.cut,
            ToolpathRole::Kerf => palette.kerf,
            ToolpathRole::Gap => palette.gap,
            ToolpathRole::LeadOut => palette.lead_out,
            ToolpathRole::LeadIn => palette.lead_in,
            ToolpathRole::BadLead => palette.unclosed,
        }
    }
}

/// One toolpath motion segment tagged with its role and optional kerf width.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ToolpathSegment {
    pub role: ToolpathRole,
    pub seg: CanvasSegment,
    pub kerf_mm: f64,
}

/// Per-contour toolpath marker metadata (pierce point, contour start, direction, lead info).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ToolpathMark {
    pub part_index: usize,
    pub contour_index: usize,
    pub pierce: [f64; 2],
    pub start: [f64; 2],
    pub direction: [f64; 2],
    pub lead_length_mm: f64,
    pub lead_direction: Option<[f64; 2]>,
    pub cut_order: usize,
}

/// Planned toolpath overlay.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ToolpathOverlay {
    pub segments: Vec<ToolpathSegment>,
    pub marks: Vec<ToolpathMark>,
    pub max_kerf_mm: f64,
}

/// One polyline chunk of a growing cut or simulation trail.
#[derive(Debug, Clone, PartialEq)]
pub struct TrailChunk {
    /// Pairs of connected world segments `[p0, p1]`.
    pub segments: Vec<[[f64; 2]; 2]>,
    pub sealed: bool,
}

/// Chunked cut/simulation trail matching `canvas.py::_Trail` (`CHUNK=250`, `CHUNK_MAX=2000`).
#[derive(Debug, Clone)]
pub struct ChunkedTrail {
    pub chunk_min: usize,
    pub chunk_max: usize,
    pub color: Rgba,
    pub width_px: f32,
    pub chunks: Vec<TrailChunk>,
    pub last_pt: Option<[f64; 2]>,
    pub version: u64,
    element_count: usize,
}

impl ChunkedTrail {
    pub fn new(color: Rgba, width_px: f32) -> Self {
        Self::with_limits(color, width_px, TRAIL_CHUNK, TRAIL_CHUNK_MAX)
    }

    pub fn with_limits(color: Rgba, width_px: f32, chunk_min: usize, chunk_max: usize) -> Self {
        Self {
            chunk_min,
            chunk_max,
            color,
            width_px,
            chunks: Vec::new(),
            last_pt: None,
            version: 0,
            element_count: 0,
        }
    }

    /// Add a point `(x, y)`; draws a line from the previous point when `draw` is true.
    pub fn add(&mut self, x: f64, y: f64, draw: bool) {
        let p = [x, y];
        let line = draw && self.last_pt.is_some();
        let need_close = self.chunks.last().is_some_and(|c| {
            !c.sealed
                && (c.segments.len() >= self.chunk_max
                    || (c.segments.len() >= self.chunk_min && !line))
        });
        if need_close {
            self.close();
        }
        if self.chunks.last().is_none_or(|c| c.sealed) {
            self.chunks.push(TrailChunk {
                segments: Vec::with_capacity(self.chunk_min.min(256)),
                sealed: false,
            });
        }
        if line {
            let prev = self.last_pt.unwrap();
            self.chunks.last_mut().unwrap().segments.push([prev, p]);
            self.element_count += 1;
        }
        self.last_pt = Some(p);
        self.version += 1;
    }

    pub fn close(&mut self) {
        if let Some(last) = self.chunks.last_mut() {
            if !last.sealed {
                last.sealed = true;
                self.version += 1;
            }
        }
    }

    pub fn clear(&mut self) {
        self.chunks.clear();
        self.last_pt = None;
        self.element_count = 0;
        self.version += 1;
    }

    pub fn sealed_chunk_count(&self) -> usize {
        self.chunks.iter().take_while(|c| c.sealed).count()
    }

    pub fn total_segments(&self) -> usize {
        self.element_count
    }
}

/// Preview scrubber overlay state (port of `preview_scrubber.py::PreviewOverlay`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PreviewOverlay {
    pub time_s: f64,
    pub total_s: f64,
    pub head_mm: [f64; 2],
    pub laser_on: bool,
    pub cut_segments: Vec<[[f64; 2]; 2]>,
    pub rapid_segments: Vec<[[f64; 2]; 2]>,
    pub pierces: Vec<[f64; 2]>,
}

/// Dynamic live layer drawn on top of the cached static scene.
#[derive(Debug, Clone)]
pub struct LiveOverlay {
    pub head_mm: Option<[f64; 2]>,
    pub head_laser_on: bool,
    pub cut_track: ChunkedTrail,
    pub sim_trails: Vec<ChunkedTrail>,
    pub preview_overlay: Option<PreviewOverlay>,
    pub tool_preview_polylines: Vec<Vec<[f64; 2]>>,
    pub tool_preview_color: Option<Rgba>,
    pub snap_markers: Vec<[f64; 2]>,
    pub snap_marker_kinds: Vec<SnapKind>,
}

impl LiveOverlay {
    pub fn new(palette: &CanvasPalette) -> Self {
        Self {
            head_mm: None,
            head_laser_on: false,
            cut_track: ChunkedTrail::new(palette.track, TRACK_PX as f32),
            sim_trails: Vec::new(),
            preview_overlay: None,
            tool_preview_polylines: Vec::new(),
            tool_preview_color: None,
            snap_markers: Vec::new(),
            snap_marker_kinds: Vec::new(),
        }
    }

    pub fn has_any(&self) -> bool {
        self.head_mm.is_some()
            || self.cut_track.total_segments() > 0
            || self.sim_trails.iter().any(|t| t.total_segments() > 0)
            || self.preview_overlay.is_some()
            || !self.tool_preview_polylines.is_empty()
            || !self.snap_markers.is_empty()
    }

    pub fn apply_palette(&mut self, palette: &CanvasPalette) {
        self.cut_track.color = palette.track;
        for t in &mut self.sim_trails {
            t.color = palette.sim;
        }
    }
}

/// Canvas display options matching `canvas.py::ViewOptions`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ViewOptions {
    pub show_bbox: bool,
    pub unclosed_red: bool,
    pub show_index: bool,
    pub show_start: bool,
    pub show_direction: bool,
    pub show_move_path: bool,
    pub show_toolpath: bool,
    #[serde(default = "default_true")]
    pub show_leads: bool,
    #[serde(default = "default_true")]
    pub show_kerf: bool,
    #[serde(default = "default_true")]
    pub show_microjoints: bool,
    #[serde(default = "default_true")]
    pub show_pierce_points: bool,
    pub show_rulers: bool,
    pub show_grid: bool,
    pub table_size_mm: [f64; 2],
    pub length_unit: LengthUnit,
}

impl Default for ViewOptions {
    fn default() -> Self {
        Self {
            show_bbox: false,
            unclosed_red: true,
            show_index: true,
            show_start: true,
            show_direction: true,
            show_move_path: true,
            show_toolpath: true,
            show_leads: true,
            show_kerf: true,
            show_microjoints: true,
            show_pierce_points: true,
            show_rulers: true,
            show_grid: false,
            table_size_mm: [3000.0, 1500.0],
            length_unit: LengthUnit::Millimeter,
        }
    }
}

/// Complete scene passed to every rendering backend.
#[derive(Debug, Clone)]
pub struct CanvasScene {
    pub parts: Vec<CanvasPart>,
    pub toolpath: ToolpathOverlay,
    pub options: ViewOptions,
    pub live: LiveOverlay,
    pub static_gen: u64,
    pub live_gen: u64,
}

impl CanvasScene {
    pub fn new(palette: &CanvasPalette) -> Self {
        Self {
            parts: Vec::new(),
            toolpath: ToolpathOverlay::default(),
            options: ViewOptions::default(),
            live: LiveOverlay::new(palette),
            static_gen: 1,
            live_gen: 1,
        }
    }

    pub fn contour_count(&self) -> usize {
        self.parts.iter().map(|p| p.contours.len()).sum()
    }

    pub fn segment_count(&self) -> usize {
        self.parts
            .iter()
            .flat_map(|p| p.contours.iter())
            .map(|c| c.segments.len())
            .sum()
    }

    pub fn is_lod_active(&self) -> bool {
        self.contour_count() > LOD_CONTOURS
    }

    pub fn drawing_bbox(&self) -> Option<[f64; 4]> {
        let mut bb: Option<[f64; 4]> = None;
        for part in &self.parts {
            if part.contours.is_empty() && part.raster.is_none() {
                continue;
            }
            bb = Some(match bb {
                None => part.bbox,
                Some(prev) => union_bbox(prev, part.bbox),
            });
        }
        bb
    }

    /// Union world bounding box of all currently selected parts.
    pub fn selection_bbox(&self) -> Option<[f64; 4]> {
        let mut bb: Option<[f64; 4]> = None;
        for part in &self.parts {
            if !part.selected || (part.contours.is_empty() && part.raster.is_none()) {
                continue;
            }
            bb = Some(match bb {
                None => part.bbox,
                Some(prev) => union_bbox(prev, part.bbox),
            });
        }
        bb
    }

    pub fn mark_static_dirty(&mut self) {
        self.static_gen = self.static_gen.wrapping_add(1);
    }

    pub fn mark_live_dirty(&mut self) {
        self.live_gen = self.live_gen.wrapping_add(1);
    }

    /// Replace geometry parts while preserving `selected` flags (by `id`), attached `raster`
    /// layers (by `id`), `options`, `toolpath`, and `live` overlays without resetting the camera.
    pub fn sync_parts_preserving_view(&mut self, mut parts: Vec<CanvasPart>) {
        let mut prev_by_id: IndexMap<u64, (bool, Option<RasterLayer>)> = IndexMap::new();
        for p in self.parts.drain(..) {
            prev_by_id.insert(p.id, (p.selected, p.raster));
        }
        for part in &mut parts {
            if let Some((prev_selected, prev_raster)) = prev_by_id.shift_remove(&part.id) {
                if !part.selected && prev_selected {
                    part.selected = true;
                }
                if part.raster.is_none() {
                    if let Some(raster) = prev_raster {
                        part.raster = Some(raster);
                        part.recompute_bbox();
                    }
                }
            }
        }
        self.parts = parts;
        self.mark_static_dirty();
    }

    /// Generate a synthetic multi-part benchmark/test document matching `test_large_drawing.py::big_document`.
    pub fn synthetic_grid(n: usize, segs: usize, palette: &CanvasPalette) -> Self {
        let mut scene = Self::new(palette);
        let side = (n as f64).sqrt().ceil() as usize;
        let segs = segs.max(3);
        let mut parts = Vec::with_capacity(n);
        for k in 0..n {
            let x0 = ((k % side) as f64) * 12.0;
            let y0 = ((k / side) as f64) * 12.0;
            let cx = x0 + 5.0;
            let cy = y0 + 5.0;
            let mut pts = Vec::with_capacity(segs);
            for i in 0..segs {
                let a = TAU * (i as f64) / (segs as f64);
                pts.push([cx + 4.0 * a.cos(), cy + 4.0 * a.sin()]);
            }
            let mut csegs = Vec::with_capacity(segs);
            for i in 0..(segs - 1) {
                csegs.push(CanvasSegment::line(pts[i], pts[i + 1]));
            }
            csegs.push(CanvasSegment::arc(pts[segs - 1], pts[0], [cx, cy], true));
            let layer = (1 + (k % 3)) as u8;
            let mut part = CanvasPart::new(
                k as u64,
                format!("p{k}"),
                layer,
                vec![CanvasContour::new(csegs, true)],
            );
            if k % 5 == 0 {
                part.kerf_width_mm = 0.2;
            }
            parts.push(part);
        }
        scene.parts = parts;
        scene.mark_static_dirty();
        scene
    }

    /// Populate a realistic toolpath overlay (rapids, cuts, kerf, lead-in/out, gap, bad lead, marks).
    pub fn build_demo_toolpath(&mut self) {
        let mut segments = Vec::new();
        let mut marks = Vec::new();
        let mut max_kerf = 0.0_f64;
        let mut prev_end: Option<[f64; 2]> = None;

        for (pi, part) in self.parts.iter().enumerate() {
            for (ci, contour) in part.contours.iter().enumerate() {
                let Some(start) = contour.start_point() else {
                    continue;
                };
                let dir = contour.start_direction();
                let nx = -dir[1];
                let ny = dir[0];
                let has_lead = pi % 3 == 0;
                let lead_len = if has_lead { 2.0 } else { 0.0 };
                let pierce = if has_lead {
                    [start[0] - nx * lead_len, start[1] - ny * lead_len]
                } else {
                    start
                };
                if let Some(pe) = prev_end {
                    segments.push(ToolpathSegment {
                        role: ToolpathRole::Rapid,
                        seg: CanvasSegment::line(pe, pierce),
                        kerf_mm: 0.0,
                    });
                }
                if has_lead {
                    let role = if part.lead_error || pi % 11 == 0 {
                        ToolpathRole::BadLead
                    } else {
                        ToolpathRole::LeadIn
                    };
                    segments.push(ToolpathSegment {
                        role,
                        seg: CanvasSegment::line(pierce, start),
                        kerf_mm: 0.0,
                    });
                }
                let is_kerf = part.kerf_width_mm > 0.0;
                if is_kerf {
                    max_kerf = max_kerf.max(part.kerf_width_mm);
                }
                for (si, &seg) in contour.segments.iter().enumerate() {
                    let role = if si == 1 && pi % 7 == 0 {
                        ToolpathRole::Gap
                    } else if is_kerf {
                        ToolpathRole::Kerf
                    } else {
                        ToolpathRole::Cut
                    };
                    segments.push(ToolpathSegment {
                        role,
                        seg,
                        kerf_mm: if is_kerf { part.kerf_width_mm } else { 0.0 },
                    });
                }
                if has_lead && contour.closed {
                    let out_end = [start[0] + nx * 1.2, start[1] + ny * 1.2];
                    segments.push(ToolpathSegment {
                        role: ToolpathRole::LeadOut,
                        seg: CanvasSegment::line(start, out_end),
                        kerf_mm: 0.0,
                    });
                    prev_end = Some(out_end);
                } else {
                    prev_end = if contour.closed {
                        Some(start)
                    } else {
                        contour.end_point()
                    };
                }
                marks.push(ToolpathMark {
                    part_index: pi,
                    contour_index: ci,
                    pierce,
                    start,
                    direction: dir,
                    lead_length_mm: lead_len,
                    lead_direction: if has_lead { Some([nx, ny]) } else { None },
                    cut_order: marks.len() + 1,
                });
            }
        }
        self.toolpath = ToolpathOverlay {
            segments,
            marks,
            max_kerf_mm: max_kerf,
        };
        self.mark_static_dirty();
    }
}
