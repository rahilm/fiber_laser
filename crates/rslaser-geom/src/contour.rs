//! Arc-length parametrisation, slicing, rotation, orientation, and polygon containment
//! (mirrors `rebuild/rslaser/geom/contour.py`).

use crate::curves::{flatten_points, reverse_contour, signed_area};
use rslaser_model::{Arc, BBox, Contour, Line, Point, Segment};

#[inline]
pub fn rot(v: Point, a: f64) -> Point {
    let c = a.cos();
    let s = a.sin();
    Point::new(v.x * c - v.y * s, v.x * s + v.y * c)
}

#[inline]
fn norm(v: Point) -> Point {
    let n = v.x.hypot(v.y);
    let d = if n == 0.0 { 1.0 } else { n };
    Point::new(v.x / d, v.y / d)
}

#[inline]
pub fn seg_point(s: &Segment, u: f64) -> Point {
    s.point_at(u)
}

/// Unit direction of travel at parameter `u`.
pub fn seg_tangent(s: &Segment, u: f64) -> Point {
    match s {
        Segment::Line(l) => norm(Point::new(l.end.x - l.start.x, l.end.y - l.start.y)),
        Segment::Arc(a) => {
            let p = a.point_at(u);
            let rx = p.x - a.center.x;
            let ry = p.y - a.center.y;
            if a.ccw {
                norm(Point::new(-ry, rx))
            } else {
                norm(Point::new(ry, -rx))
            }
        }
    }
}

pub fn sub_seg(s: &Segment, u0: f64, u1: f64) -> Segment {
    let p0 = seg_point(s, u0);
    let p1 = seg_point(s, u1);
    match s {
        Segment::Line(_) => Segment::Line(Line::new(p0, p1)),
        Segment::Arc(a) => {
            if u0 <= 1e-12 && u1 >= 1.0 - 1e-12 {
                Segment::Arc(*a)
            } else {
                Segment::Arc(Arc::new(p0, p1, a.center, a.ccw))
            }
        }
    }
}

pub fn split_seg(s: &Segment, u: f64) -> (Segment, Segment) {
    (sub_seg(s, 0.0, u), sub_seg(s, u, 1.0))
}

/// `(segment_index, local_u)` at arc length `dist` from contour start.
pub fn locate(c: &Contour, dist: f64) -> (usize, f64) {
    let mut acc = 0.0;
    let last_idx = c.segments.len().saturating_sub(1);
    for (i, s) in c.segments.iter().enumerate() {
        let len = s.length();
        if dist <= acc + len + 1e-12 || i == last_idx {
            let u = if len <= 0.0 {
                0.0
            } else {
                ((dist - acc) / len).clamp(0.0, 1.0)
            };
            return (i, u);
        }
        acc += len;
    }
    (last_idx, 1.0)
}

pub fn point_at(c: &Contour, dist: f64) -> Point {
    if c.segments.is_empty() {
        return Point::new(0.0, 0.0);
    }
    let (i, u) = locate(c, dist);
    seg_point(&c.segments[i], u)
}

pub fn tangent_at(c: &Contour, dist: f64) -> Point {
    if c.segments.is_empty() {
        return Point::new(1.0, 0.0);
    }
    let (i, u) = locate(c, dist);
    seg_tangent(&c.segments[i], u)
}

/// Closed contour re-started at arc length `dist` (splits a segment if needed).
pub fn rotate_start(c: &Contour, dist: f64) -> Contour {
    if !c.closed || c.segments.is_empty() {
        return c.clone();
    }
    let len = c.length();
    let d = dist.rem_euclid(if len > 0.0 { len } else { 1.0 });
    if d < 1e-9 || (d - len).abs() < 1e-9 {
        return Contour::new(c.segments.clone(), true);
    }
    let (i, u) = locate(c, d);
    let s = c.segments[i];
    let mut segs = Vec::with_capacity(c.segments.len() + 1);
    if u >= 1.0 - 1e-9 {
        segs.extend_from_slice(&c.segments[i + 1..]);
        segs.extend_from_slice(&c.segments[..=i]);
    } else if u <= 1e-9 {
        segs.extend_from_slice(&c.segments[i..]);
        segs.extend_from_slice(&c.segments[..i]);
    } else {
        let (a, b) = split_seg(&s, u);
        segs.push(b);
        segs.extend_from_slice(&c.segments[i + 1..]);
        segs.extend_from_slice(&c.segments[..i]);
        segs.push(a);
    }
    Contour::new(segs, true)
}

/// Segments between arc lengths `d0 < d1` (`d1` may exceed length on closed contours for overcut).
pub fn sub_path(c: &Contour, d0: f64, d1: f64) -> Vec<Segment> {
    let len = c.length();
    let mut out = Vec::new();
    if len <= 0.0 || d1 <= d0 {
        return out;
    }
    let mut base = 0.0;
    while base < d1 - 1e-12 {
        let mut acc = base;
        for s in &c.segments {
            let sl = s.length();
            let a = acc;
            let b = acc + sl;
            let lo = a.max(d0);
            let hi = b.min(d1);
            if hi - lo > 1e-9 && sl > 0.0 {
                let eps = 1e-12 * 1.0_f64.max(b.abs());
                let u0 = if (lo - a).abs() <= eps {
                    0.0
                } else {
                    (lo - a) / sl
                };
                let u1 = if (hi - b).abs() <= eps {
                    1.0
                } else {
                    (hi - a) / sl
                };
                out.push(sub_seg(s, u0, u1));
            }
            acc = b;
        }
        if !c.closed {
            break;
        }
        base += len;
    }
    out
}

/// Contour length matching the original `.chf` loader (`parity JC-11`): uses stored `chf_length`
/// while source glyphs are current and the stored value agrees within `1e-4 * max(1, L)`.
pub fn stored_length(c: &Contour) -> f64 {
    let len = c.length();
    let stored = c
        .extra
        .get("chf_length")
        .and_then(|v| v.as_f64())
        .or_else(|| {
            c.extra
                .get("chf")
                .and_then(|v| v.get("length"))
                .and_then(|v| v.as_f64())
        });
    if let Some(v) = stored
        && v != 0.0
        && c.source_glyphs().is_some()
        && (v - len).abs() <= 1e-4 * 1.0_f64.max(len)
    {
        return v;
    }
    len
}

#[inline]
pub fn is_ccw(c: &Contour, tol: f64) -> bool {
    signed_area(c, tol) > 0.0
}

pub fn ensure_ccw(c: &Contour, tol: f64) -> Contour {
    if is_ccw(c, tol) {
        c.clone()
    } else {
        reverse_contour(c)
    }
}

pub fn ensure_cw(c: &Contour, tol: f64) -> Contour {
    if is_ccw(c, tol) {
        reverse_contour(c)
    } else {
        c.clone()
    }
}

/// Flatten contour to a polyline with default `0.02 mm` tolerance (`contour.polyline`).
pub fn polyline(c: &Contour, tol: f64) -> Vec<Point> {
    flatten_points(c, tol)
}

pub fn contour_bbox(c: &Contour) -> BBox {
    BBox::from_points(polyline(c, 0.02))
}

/// Ray-casting point-in-polygon check matching `contour.point_in_contour`.
pub fn point_in_polygon(p: Point, poly: &[Point]) -> bool {
    let n = poly.len();
    if n == 0 {
        return false;
    }
    let mut inside = false;
    for i in 0..n {
        let p0 = poly[i];
        let p1 = poly[(i + 1) % n];
        if (p0.y > p.y) != (p1.y > p.y) {
            let xi = p0.x + (p.y - p0.y) * (p1.x - p0.x) / (p1.y - p0.y);
            if xi > p.x {
                inside = !inside;
            }
        }
    }
    inside
}

pub fn point_in_contour(p: Point, c: &Contour, poly: Option<&[Point]>) -> bool {
    match poly {
        Some(pl) => point_in_polygon(p, pl),
        None => {
            let pl = polyline(c, 0.02);
            point_in_polygon(p, &pl)
        }
    }
}

fn orient(a: Point, b: Point, c: Point) -> f64 {
    (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
}

fn segments_properly_intersect(a1: Point, a2: Point, b1: Point, b2: Point) -> bool {
    let o1 = orient(a1, a2, b1);
    let o2 = orient(a1, a2, b2);
    let o3 = orient(b1, b2, a1);
    let o4 = orient(b1, b2, a2);
    ((o1 > 1e-12 && o2 < -1e-12) || (o1 < -1e-12 && o2 > 1e-12))
        && ((o3 > 1e-12 && o4 < -1e-12) || (o3 < -1e-12 && o4 > 1e-12))
}

/// True if every vertex of `inner` lies strictly inside `outer` and no edges properly cross.
pub fn polygon_contains_polygon(outer: &[Point], inner: &[Point]) -> bool {
    if outer.len() < 3 || inner.is_empty() {
        return false;
    }
    let ob = BBox::from_points(outer.iter().copied());
    let ib = BBox::from_points(inner.iter().copied());
    if !ob.contains_bbox(ib) {
        return false;
    }
    if !inner.iter().all(|&p| point_in_polygon(p, outer)) {
        return false;
    }
    let on = outer.len();
    let inn = inner.len();
    for i in 0..on {
        let a1 = outer[i];
        let a2 = outer[(i + 1) % on];
        for j in 0..inn {
            let b1 = inner[j];
            let b2 = inner[(j + 1) % inn];
            if segments_properly_intersect(a1, a2, b1, b2) {
                return false;
            }
        }
    }
    true
}

pub fn contour_contains_contour(outer: &Contour, inner: &Contour, tol: f64) -> bool {
    let op = polyline(outer, tol);
    let ip = polyline(inner, tol);
    polygon_contains_polygon(&op, &ip)
}

/// Signed turning angle from `t_in` to `t_out` (`+` = left).
#[inline]
pub fn turn(t_in: Point, t_out: Point) -> f64 {
    (t_in.x * t_out.y - t_in.y * t_out.x).atan2(t_in.x * t_out.x + t_in.y * t_out.y)
}
