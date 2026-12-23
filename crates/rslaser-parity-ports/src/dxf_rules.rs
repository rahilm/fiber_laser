//! Faithful `DxfParse` + `CADModule` DXF entity-to-glyph and chaining rules.
//!
//! Ported from `rebuild/rslaser/parity_ports/dxfparse/rules.py`.

use crate::cpython_math::py_vector_norm;
use crate::curvetable::{libm_cos, libm_sin};
use rslaser_geom::curves::{glyph_endpoints, glyph_segments, translate_glyph};
use rslaser_model::{Arc, Contour, Document, Glyph, GlyphData, GlyphKind, Line, Point, Segment};
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

pub const CHAIN_TOL: f64 = 0.1;
pub const PLACEMENT: (f64, f64) = (20.0, 0.0);
pub const ARC_MIN_SWEEP: f64 = 30.0 * PI / 180.0;
pub const ARC_MIN_SAGITTA: f64 = 0.01;
pub const QUAD_TO_CUBIC: f64 = 1.882;
pub const STRAIGHT_TOL: f64 = 1e-5;
pub const UNIFORM_TOL: f64 = 1e-3;
pub const MIRROR_TOL: f64 = -1e-4;

const SKIP_TYPES: &[&str] = &[
    "XLINE",
    "RAY",
    "HATCH",
    "DIMENSION",
    "LEADER",
    "MLEADER",
    "IMAGE",
    "WIPEOUT",
    "MLINE",
    "ATTRIB",
    "ATTDEF",
    "VIEWPORT",
    "TOLERANCE",
    "MESH",
    "3DSOLID",
    "BODY",
    "3DFACE",
    "SOLID",
    "TRACE",
    "REGION",
];

/// Generic DXF entity payload handed to [`entity_glyphs`] / [`collect`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DxfEntity {
    pub dxftype: String,
    pub layer: String,
    pub color: Option<i32>,
    /// Raw DXF `(group_code, value)` pairs preserved in file order.
    pub tags: Vec<(i32, String)>,
}

/// Options controlling [`collect`] and [`chain_glyphs`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct DxfCollectOptions {
    pub scale: f64,
    pub close_tol: f64,
    pub join_tol: f64,
}

impl Default for DxfCollectOptions {
    fn default() -> Self {
        Self {
            scale: 1.0,
            close_tol: 0.01,
            join_tol: 0.01,
        }
    }
}

#[inline]
fn tag_f64(tags: &[(i32, String)], code: i32) -> Option<f64> {
    tags.iter()
        .find(|(c, _)| *c == code)
        .and_then(|(_, v)| v.trim().parse::<f64>().ok())
}

#[inline]
fn tag_i32(tags: &[(i32, String)], code: i32) -> Option<i32> {
    tags.iter()
        .find(|(c, _)| *c == code)
        .and_then(|(_, v)| v.trim().parse::<i32>().ok())
}

#[inline]
fn polar(c: Point, r: f64, a: f64) -> Point {
    Point::new(c.x + r * libm_cos(a), c.y + r * libm_sin(a))
}

#[inline]
fn norm_pi(a: f64) -> f64 {
    let two_pi = 2.0 * PI;
    let mut r = a % two_pi;
    if r <= -PI {
        r += two_pi;
    } else if r > PI {
        r -= two_pi;
    }
    r
}

/// AutoCAD Arbitrary Axis Algorithm: extrusion vector -> OCS basis `(ex, ey, ez)`.
fn ocs_basis(nx: f64, ny: f64, nz: f64) -> ([f64; 3], [f64; 3], [f64; 3]) {
    let n_len = (nx * nx + ny * ny + nz * nz).sqrt();
    let ez = if n_len > 1e-12 {
        [nx / n_len, ny / n_len, nz / n_len]
    } else {
        [0.0, 0.0, 1.0]
    };
    let ref_v = if ez[0].abs() < 1.0 / 64.0 && ez[1].abs() < 1.0 / 64.0 {
        [0.0, 1.0, 0.0]
    } else {
        [0.0, 0.0, 1.0]
    };
    let ax = [
        ref_v[1] * ez[2] - ref_v[2] * ez[1],
        ref_v[2] * ez[0] - ref_v[0] * ez[2],
        ref_v[0] * ez[1] - ref_v[1] * ez[0],
    ];
    let ax_len = (ax[0] * ax[0] + ax[1] * ax[1] + ax[2] * ax[2]).sqrt();
    let ex = if ax_len > 1e-12 {
        [ax[0] / ax_len, ax[1] / ax_len, ax[2] / ax_len]
    } else {
        [1.0, 0.0, 0.0]
    };
    let ey = [
        ez[1] * ex[2] - ez[2] * ex[1],
        ez[2] * ex[0] - ez[0] * ex[2],
        ez[0] * ex[1] - ez[1] * ex[0],
    ];
    (ex, ey, ez)
}

#[inline]
fn ocs_to_wcs(ex: [f64; 3], ey: [f64; 3], ez: [f64; 3], x: f64, y: f64, z: f64) -> Point {
    Point::new(
        x * ex[0] + y * ey[0] + z * ez[0],
        x * ex[1] + y * ey[1] + z * ez[1],
    )
}

fn entity_ocs(tags: &[(i32, String)]) -> ([f64; 3], [f64; 3], [f64; 3], [f64; 4]) {
    let nx = tag_f64(tags, 210).unwrap_or(0.0);
    let ny = tag_f64(tags, 220).unwrap_or(0.0);
    let nz = tag_f64(tags, 230).unwrap_or(1.0);
    let (ex, ey, ez) = ocs_basis(nx, ny, nz);
    (ex, ey, ez, [ex[0], ey[0], ex[1], ey[1]])
}

fn arc_glyph(center: Point, r: f64, a0: f64, a1: f64) -> Option<Glyph> {
    let sw = a1 - a0;
    if sw < 1e-8 || r <= 0.0 {
        return None;
    }
    let a0 = norm_pi(a0);
    let a1 = a0 + sw;
    let p0 = polar(center, r, a0);
    let p1 = polar(center, r, a1);
    if sw < ARC_MIN_SWEEP && r - r * libm_cos(sw * 0.5) < ARC_MIN_SAGITTA {
        return Some(Glyph::new(GlyphData::Line { start: p0, end: p1 }, 1));
    }
    Some(Glyph::new(
        GlyphData::Arc {
            center,
            radius: r,
            a0,
            a1,
        },
        1,
    ))
}

fn is_straight(ctrl: &[Point]) -> bool {
    if ctrl.is_empty() {
        return false;
    }
    let a = ctrl[0];
    let b = *ctrl.last().unwrap();
    let len = py_vector_norm(b.x - a.x, b.y - a.y);
    if len < 1e-12 {
        return ctrl
            .iter()
            .all(|q| py_vector_norm(q.x - a.x, q.y - a.y) < STRAIGHT_TOL);
    }
    ctrl.iter()
        .all(|q| ((b.x - a.x) * (a.y - q.y) - (a.x - q.x) * (b.y - a.y)).abs() / len < STRAIGHT_TOL)
}

fn norm_knots(knots: &[f64]) -> Vec<f64> {
    if knots.is_empty() {
        return Vec::new();
    }
    let k0 = knots[0];
    let mut ks: Vec<f64> = knots.iter().map(|&k| k - k0).collect();
    let last = *ks.last().unwrap();
    if last > 1e-9 && last < 0.5 {
        let scale = 2.0 / last;
        for k in &mut ks {
            *k *= scale;
        }
    }
    ks
}

fn spline_piece(ctrl: Vec<Point>, knots: Vec<f64>, u1: i64) -> Glyph {
    if is_straight(&ctrl) {
        Glyph::new(
            GlyphData::Line {
                start: ctrl[0],
                end: *ctrl.last().unwrap(),
            },
            1,
        )
    } else {
        Glyph::new(
            GlyphData::Spline {
                ctrl,
                knots,
                u0: 0,
                u1,
            },
            1,
        )
    }
}

fn ellipse_glyphs(center: Point, major: Point, ratio: f64, mut t0: f64, mut t1: f64) -> Vec<Glyph> {
    if t0 < -PI {
        t0 += 2.0 * PI;
        t1 += 2.0 * PI;
    }
    if t0 > PI {
        t0 -= 2.0 * PI;
        t1 -= 2.0 * PI;
    }
    if t1 < t0 {
        t1 += 2.0 * PI;
    }
    let a = major;
    let b = Point::new(-a.y * ratio, a.x * ratio);
    let p_at = |t: f64| {
        let ct = libm_cos(t);
        let st = libm_sin(t);
        Point::new(
            center.x + a.x * ct + b.x * st,
            center.y + a.y * ct + b.y * st,
        )
    };
    let d_at = |t: f64| {
        let ct = libm_cos(t);
        let st = libm_sin(t);
        Point::new(-a.x * st + b.x * ct, -a.y * st + b.y * ct)
    };
    let q = PI / 2.0;
    let mut cuts = vec![t0];
    let mut t = t0;
    while t1 - t > 1e-8 {
        let mut nxt = ((t / q) as i64 as f64) * q + q;
        if nxt - t < 0.01 {
            nxt += q;
        }
        t = nxt.min(t1);
        cuts.push(t);
    }
    let count = cuts.len().saturating_sub(1);
    let mut k_val = if count > 0 { 1.0 / (count as f64) } else { 1.0 };
    if k_val < 0.5 {
        k_val = 2.0;
    }
    let knots = vec![0.0, 0.0, 0.0, 0.0, k_val, k_val, k_val, k_val];
    let mut out = Vec::with_capacity(count);
    for w in cuts.windows(2) {
        let (u, v) = (w[0], w[1]);
        let k = (4.0 / 3.0) * ((v - u) / 4.0).tan();
        let p0 = p_at(u);
        let p3 = p_at(v);
        let d0 = d_at(u);
        let d3 = d_at(v);
        let ctrl = vec![
            p0,
            Point::new(p0.x + k * d0.x, p0.y + k * d0.y),
            Point::new(p3.x - k * d3.x, p3.y - k * d3.y),
            p3,
        ];
        out.push(Glyph::new(
            GlyphData::Spline {
                ctrl,
                knots: knots.clone(),
                u0: 0,
                u1: 4,
            },
            1,
        ));
    }
    out
}

/// Convert one DXF entity into source [`Glyph`]s under faithful `DxfParse` rules.
pub fn entity_glyphs(entity: &DxfEntity, opts: &DxfCollectOptions) -> Vec<Glyph> {
    if tag_i32(&entity.tags, 60).unwrap_or(0) != 0 {
        return Vec::new();
    }
    let ty = entity.dxftype.to_ascii_uppercase();
    if SKIP_TYPES.contains(&ty.as_str()) {
        return Vec::new();
    }
    let scale = opts.scale;
    let sc = |p: Point| Point::new(p.x * scale, p.y * scale);
    match ty.as_str() {
        "LINE" => {
            let x0 = tag_f64(&entity.tags, 10).unwrap_or(0.0);
            let y0 = tag_f64(&entity.tags, 20).unwrap_or(0.0);
            let x1 = tag_f64(&entity.tags, 11).unwrap_or(0.0);
            let y1 = tag_f64(&entity.tags, 21).unwrap_or(0.0);
            let a = sc(Point::new(x0, y0));
            let b = sc(Point::new(x1, y1));
            if py_vector_norm(a.x - b.x, a.y - b.y) > 1e-9 {
                vec![Glyph::new(GlyphData::Line { start: a, end: b }, 1)]
            } else {
                Vec::new()
            }
        }
        "CIRCLE" | "ARC" => {
            let (ex, ey, ez, lin) = entity_ocs(&entity.tags);
            let cx = tag_f64(&entity.tags, 10).unwrap_or(0.0);
            let cy = tag_f64(&entity.tags, 20).unwrap_or(0.0);
            let cz = tag_f64(&entity.tags, 30).unwrap_or(0.0);
            let c = sc(ocs_to_wcs(ex, ey, ez, cx, cy, cz));
            let r = tag_f64(&entity.tags, 40).unwrap_or(0.0) * scale;
            if ty == "CIRCLE" {
                return if r > 0.0 {
                    vec![Glyph::new(
                        GlyphData::Circle {
                            center: c,
                            radius: r,
                        },
                        1,
                    )]
                } else {
                    Vec::new()
                };
            }
            let mut a0 = tag_f64(&entity.tags, 50).unwrap_or(0.0).to_radians();
            let mut a1 = tag_f64(&entity.tags, 51).unwrap_or(360.0).to_radians();
            if a1 < a0 {
                a1 += 2.0 * PI;
            }
            if lin[0] * lin[3] - lin[1] * lin[2] < 0.0 {
                let ang_m = |x: f64| {
                    let cx_a = libm_cos(x);
                    let sx_a = libm_sin(x);
                    (lin[2] * cx_a + lin[3] * sx_a).atan2(lin[0] * cx_a + lin[1] * sx_a)
                };
                let sw = a1 - a0;
                a0 = ang_m(a1);
                a1 = a0 + sw;
            }
            arc_glyph(c, r, a0, a1).into_iter().collect()
        }
        "LWPOLYLINE" => {
            let (ex, ey, ez, lin) = entity_ocs(&entity.tags);
            let elev = tag_f64(&entity.tags, 38).unwrap_or(0.0);
            let flag = tag_i32(&entity.tags, 70).unwrap_or(0);
            let closed = (flag & 1) != 0;
            let mirrored = lin[0] * lin[3] - lin[1] * lin[2] < 0.0;
            let mut verts: Vec<(Point, f64)> = Vec::new();
            let mut cur_x: Option<f64> = None;
            let mut cur_y: Option<f64> = None;
            let mut cur_b = 0.0;
            for &(code, ref val) in &entity.tags {
                match code {
                    10 => {
                        if let (Some(x), Some(y)) = (cur_x.take(), cur_y.take()) {
                            let p = sc(ocs_to_wcs(ex, ey, ez, x, y, elev));
                            verts.push((p, if mirrored { -cur_b } else { cur_b }));
                            cur_b = 0.0;
                        }
                        cur_x = val.trim().parse::<f64>().ok();
                    }
                    20 => {
                        cur_y = val.trim().parse::<f64>().ok();
                    }
                    42 => {
                        cur_b = val.trim().parse::<f64>().ok().unwrap_or(0.0);
                    }
                    _ => {}
                }
            }
            if let (Some(x), Some(y)) = (cur_x, cur_y) {
                let p = sc(ocs_to_wcs(ex, ey, ez, x, y, elev));
                verts.push((p, if mirrored { -cur_b } else { cur_b }));
            }
            if verts.len() < 2 {
                return Vec::new();
            }
            vec![Glyph::new(
                GlyphData::LwPoly {
                    flag: if closed { 1 } else { 0 },
                    verts,
                },
                1,
            )]
        }
        "SPLINE" => {
            let deg = tag_i32(&entity.tags, 71).unwrap_or(3) as usize;
            let mut knots = Vec::new();
            let mut ctrl = Vec::new();
            let mut weights = Vec::new();
            let mut cx: Option<f64> = None;
            let mut cy: Option<f64>;
            let mut i = 0usize;
            while i < entity.tags.len() {
                let (code, ref val) = entity.tags[i];
                match code {
                    40 => {
                        if let Ok(kv) = val.trim().parse::<f64>() {
                            knots.push(kv);
                        }
                    }
                    10 => {
                        cx = val.trim().parse::<f64>().ok();
                    }
                    20 => {
                        cy = val.trim().parse::<f64>().ok();
                        if let (Some(x), Some(y)) = (cx.take(), cy.take()) {
                            ctrl.push(sc(Point::new(x, y)));
                            // DxfParse weight rule: 41 counts only immediately after 10/20/30.
                            let mut w = 1.0;
                            let mut next = i + 1;
                            if next < entity.tags.len() && entity.tags[next].0 == 30 {
                                next += 1;
                            }
                            if next < entity.tags.len() && entity.tags[next].0 == 41 {
                                if let Ok(wv) = entity.tags[next].1.trim().parse::<f64>() {
                                    w = wv;
                                }
                                i = next;
                            }
                            weights.push(w);
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            let n = ctrl.len();
            if n < 2 {
                return Vec::new();
            }
            if n == 2 {
                return vec![Glyph::new(
                    GlyphData::Line {
                        start: ctrl[0],
                        end: ctrl[1],
                    },
                    1,
                )];
            }
            if deg == 2 && (n - 3).is_multiple_of(2) && knots.len() == n + 3 {
                let mut out = Vec::new();
                for idx in (0..n - 2).step_by(2) {
                    let wm = weights.get(idx + 1).copied().unwrap_or(1.0);
                    let k = wm * QUAD_TO_CUBIC / (wm + wm + 1.0);
                    let (p0, p1, p2) = (ctrl[idx], ctrl[idx + 1], ctrl[idx + 2]);
                    let q1 = Point::new(p0.x + (p1.x - p0.x) * k, p0.y + (p1.y - p0.y) * k);
                    let q2 = Point::new(p2.x + (p1.x - p2.x) * k, p2.y + (p1.y - p2.y) * k);
                    out.push(spline_piece(
                        vec![p0, q1, q2, p2],
                        vec![0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0],
                        n as i64,
                    ));
                }
                return out;
            }
            vec![spline_piece(ctrl, norm_knots(&knots), 3)]
        }
        "ELLIPSE" => {
            let cx = tag_f64(&entity.tags, 10).unwrap_or(0.0);
            let cy = tag_f64(&entity.tags, 20).unwrap_or(0.0);
            let mx = tag_f64(&entity.tags, 11).unwrap_or(1.0);
            let my = tag_f64(&entity.tags, 21).unwrap_or(0.0);
            let ratio = tag_f64(&entity.tags, 40).unwrap_or(1.0);
            let mut t0 = tag_f64(&entity.tags, 41).unwrap_or(0.0);
            let mut t1 = tag_f64(&entity.tags, 42).unwrap_or(2.0 * PI);
            let nz = tag_f64(&entity.tags, 230).unwrap_or(1.0);
            if nz < 0.0 {
                let (nt0, nt1) = (-t1, -t0);
                t0 = nt0;
                t1 = nt1;
            }
            if (t1 - t0).rem_euclid(2.0 * PI).abs() < 1e-9 && (t1 - t0).abs() > 1e-9 {
                t1 = t0 + 2.0 * PI;
            }
            ellipse_glyphs(
                sc(Point::new(cx, cy)),
                sc(Point::new(mx, my)),
                ratio,
                t0,
                t1,
            )
        }
        "POINT" => {
            let x = tag_f64(&entity.tags, 10).unwrap_or(0.0);
            let y = tag_f64(&entity.tags, 20).unwrap_or(0.0);
            vec![Glyph::new(
                GlyphData::Point {
                    p: sc(Point::new(x, y)),
                },
                1,
            )]
        }
        _ => Vec::new(),
    }
}

/// Recursively collect glyphs from a batch of DXF entities.
pub fn collect(entities: &[DxfEntity], opts: &DxfCollectOptions, out: &mut Vec<Glyph>) {
    for ent in entities {
        out.extend(entity_glyphs(ent, opts));
    }
}

#[inline]
fn near(p: Point, q: Point, tol: f64) -> bool {
    (p.x - q.x).abs() < tol && (p.y - q.y).abs() < tol
}

#[inline]
fn is_closed_glyph(g: &Glyph) -> bool {
    match &g.data {
        GlyphData::Circle { .. } => true,
        GlyphData::LwPoly { flag, .. } => *flag != 0,
        _ => false,
    }
}

struct Chain {
    glyphs: Vec<Glyph>,
    start: Point,
    end: Point,
    closed: bool,
}

impl Chain {
    fn update_closed(&mut self, tol: f64) {
        if self.glyphs.len() == 1 {
            let g = &self.glyphs[0];
            self.closed = is_closed_glyph(g)
                || (!matches!(g.kind, GlyphKind::Point | GlyphKind::Line | GlyphKind::Arc)
                    && near(self.start, self.end, tol));
        } else {
            self.closed = near(self.start, self.end, tol);
        }
    }

    fn try_append(&mut self, g: &Glyph, tol: f64) -> bool {
        if self.closed {
            return false;
        }
        let (s, e) = glyph_endpoints(g);
        if self.glyphs.is_empty() {
            self.glyphs.push(Glyph::new(g.data.clone(), 1));
            self.start = s;
            self.end = e;
        } else if g.kind == GlyphKind::Point
            || self.glyphs[0].kind == GlyphKind::Point
            || is_closed_glyph(g)
        {
            return false;
        } else if near(s, self.end, tol) {
            self.glyphs.push(Glyph::new(g.data.clone(), 1));
            self.end = e;
        } else if near(e, self.end, tol) {
            self.glyphs.push(Glyph::new(g.data.clone(), -1));
            self.end = s;
        } else if near(s, self.start, tol) {
            self.glyphs.insert(0, Glyph::new(g.data.clone(), -1));
            self.start = e;
        } else if near(e, self.start, tol) {
            self.glyphs.insert(0, Glyph::new(g.data.clone(), 1));
            self.start = s;
        } else {
            return false;
        }
        self.update_closed(tol);
        true
    }

    fn merge(&mut self, other: &Chain, tol: f64) -> bool {
        if self.closed || other.closed || self.glyphs.is_empty() || other.glyphs.is_empty() {
            return false;
        }
        if self.glyphs[0].kind == GlyphKind::Point || other.glyphs[0].kind == GlyphKind::Point {
            return false;
        }
        let rev = || -> Vec<Glyph> {
            other
                .glyphs
                .iter()
                .rev()
                .map(|g| Glyph::new(g.data.clone(), -g.dir))
                .collect()
        };
        if near(self.end, other.start, tol) {
            self.glyphs.extend(other.glyphs.iter().cloned());
            self.end = other.end;
        } else if near(self.end, other.end, tol) {
            self.glyphs.extend(rev());
            self.end = other.start;
        } else if near(self.start, other.end, tol) {
            let mut next = other.glyphs.clone();
            next.append(&mut self.glyphs);
            self.glyphs = next;
            self.start = other.start;
        } else if near(self.start, other.start, tol) {
            let mut next = rev();
            next.append(&mut self.glyphs);
            self.glyphs = next;
            self.start = other.end;
        } else {
            return false;
        }
        self.update_closed(tol);
        true
    }
}

/// Chain loose source glyphs into ordered glyph loops/chains (`FUN_10061c90`).
pub fn chain_glyphs(glyphs: &[Glyph], tol: f64) -> Vec<Vec<Glyph>> {
    let mut chains: Vec<Chain> = Vec::new();
    for g in glyphs {
        let appended = chains.last_mut().is_some_and(|ch| ch.try_append(g, tol));
        if !appended {
            let mut ch = Chain {
                glyphs: Vec::new(),
                start: Point::origin(),
                end: Point::origin(),
                closed: false,
            };
            ch.try_append(g, tol);
            ch.update_closed(tol);
            chains.push(ch);
        }
    }
    let mut k = chains.len();
    while k > 1 {
        k -= 1;
        if !chains[k].closed {
            let mut merged = false;
            let b = Chain {
                glyphs: chains[k].glyphs.clone(),
                start: chains[k].start,
                end: chains[k].end,
                closed: chains[k].closed,
            };
            for j in (0..k).rev() {
                if chains[j].merge(&b, tol) {
                    merged = true;
                    break;
                }
            }
            if merged {
                chains.remove(k);
            }
        }
    }
    chains.into_iter().map(|c| c.glyphs).collect()
}

fn snap_segs(segs: Vec<Segment>, closed: bool) -> Vec<Segment> {
    let mut out: Vec<Segment> = Vec::with_capacity(segs.len());
    for mut s in segs {
        if let Some(prev) = out.last() {
            let pe = prev.end();
            if pe != s.start() {
                s = match s {
                    Segment::Line(l) => Segment::Line(Line::new(pe, l.end)),
                    Segment::Arc(a) => Segment::Arc(Arc::new(pe, a.end, a.center, a.ccw)),
                };
            }
        }
        out.push(s);
    }
    if closed && out.len() > 1 {
        let first_s = out[0].start();
        let last = out.last_mut().unwrap();
        if last.end() != first_s {
            *last = match *last {
                Segment::Line(l) => Segment::Line(Line::new(l.start, first_s)),
                Segment::Arc(a) => Segment::Arc(Arc::new(a.start, first_s, a.center, a.ccw)),
            };
        }
    }
    out
}

/// Build a [`Contour`] from one chained glyph sequence.
pub fn contour_of_chain(chain: &[Glyph], close_tol: f64) -> Contour {
    let mut segs: Vec<Segment> = Vec::new();
    for g in chain {
        segs.extend(glyph_segments(g));
    }
    let lone_point = chain.len() == 1 && chain[0].kind == GlyphKind::Point;
    if !lone_point {
        segs.retain(|s| s.length() > 1e-12 || matches!(s, Segment::Arc(_)));
    }
    let closed = !lone_point
        && !segs.is_empty()
        && near(segs[0].start(), segs.last().unwrap().end(), close_tol);
    let snapped = snap_segs(segs, closed);
    let mut c = Contour::new(snapped, closed);
    c.set_source_glyphs(chain.to_vec());
    c
}

/// Move every part in `doc` so the drawing's bounding box lower-left lands at `corner` (`(20, 0)`).
pub fn place_document(doc: &mut Document, corner: (f64, f64)) {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut any = false;
    for p in &doc.parts {
        for c in &p.contours {
            if !c.segments.is_empty() {
                let bb = c.bbox(0.05);
                min_x = min_x.min(bb.min.x);
                min_y = min_y.min(bb.min.y);
                any = true;
            }
        }
    }
    if !any {
        return;
    }
    let dx = corner.0 - min_x;
    let dy = corner.1 - min_y;
    if dx.abs() < 1e-12 && dy.abs() < 1e-12 {
        return;
    }
    for p in &mut doc.parts {
        for c in &mut p.contours {
            for s in &mut c.segments {
                *s = match *s {
                    Segment::Line(l) => Segment::Line(Line::new(
                        l.start.translate(dx, dy),
                        l.end.translate(dx, dy),
                    )),
                    Segment::Arc(a) => Segment::Arc(Arc::new(
                        a.start.translate(dx, dy),
                        a.end.translate(dx, dy),
                        a.center.translate(dx, dy),
                        a.ccw,
                    )),
                };
            }
            if let Some(src) = c.source_glyphs().map(|s| s.to_vec()) {
                c.set_source_glyphs(src.iter().map(|g| translate_glyph(g, dx, dy)).collect());
            }
        }
    }
}
