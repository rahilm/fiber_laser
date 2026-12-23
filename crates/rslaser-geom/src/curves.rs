//! Segments, glyphs, Bézier/elliptical-arc flatteners, B-splines (`FUN_100953d0`), chaining,
//! and exact bounding boxes (mirrors `rebuild/rslaser/geom/curves.py`).

use kurbo::{CubicBez, ParamCurve, QuadBez, Shape};
use rslaser_model::{Arc, BBox, Contour, Glyph, GlyphData, Line, Point, Segment, py312_fsum};
use std::collections::BTreeMap;
use std::f64::consts::PI;

pub const SPLINE_MAX_CHORD: f64 = 0.632_455_532_033_675_9; // (2 * 2.0 * 0.1).sqrt(), checked in init helper below
pub const SPLINE_TOL: f64 = 0.01;

// Exact runtime constants matching Python `math.sqrt(2 * 2.0 * 0.1)`, `math.acos(1 - 0.1 / 2.0)`,
// and `math.radians(15.0)`.
pub const SPLINE_MAX_ANGLE: f64 = 0.317_560_429_291_521_5;
pub const SPLINE_SPLIT_ANGLE: f64 = 0.261_799_387_799_149_4;

/// DXF polyline bulge (`tan(sweep / 4)`, `+` = CCW) -> `Arc` (or `Line` for degenerate bulge/chord).
pub fn bulge_to_arc(p0: Point, p1: Point, bulge: f64) -> Segment {
    match Arc::from_bulge(p0, p1, bulge) {
        Some(a) => Segment::Arc(a),
        None => Segment::Line(Line::new(p0, p1)),
    }
}

/// Convert an [`Arc`] back to DXF polyline bulge (`tan(sweep / 4)`).
#[inline]
pub fn arc_to_bulge(arc: &Arc) -> f64 {
    arc.bulge()
}

#[inline]
pub const fn seg_reversed(s: Segment) -> Segment {
    s.reversed()
}

/// Flatten a contour to a polyline (`curves.flatten_points`).
pub fn flatten_points(c: &Contour, tol: f64) -> Vec<Point> {
    c.points(tol)
}

/// Adaptive quadratic Bézier flattener backed by pure-Rust `kurbo`.
pub fn flatten_quad_bezier(p0: Point, p1: Point, p2: Point, tol: f64) -> Vec<Point> {
    let q = QuadBez::new((p0.x, p0.y), (p1.x, p1.y), (p2.x, p2.y));
    let mut out = vec![p0];
    let t = tol.max(1e-6);
    kurbo::flatten(q.path_elements(t), t, |el| match el {
        kurbo::PathEl::MoveTo(pt) | kurbo::PathEl::LineTo(pt) => {
            let p = Point::new(pt.x, pt.y);
            if out.last().copied() != Some(p) {
                out.push(p);
            }
        }
        _ => {}
    });
    if out.last().copied() != Some(p2) {
        out.push(p2);
    }
    out
}

/// Adaptive cubic Bézier flattener backed by pure-Rust `kurbo`.
pub fn flatten_cubic_bezier(p0: Point, p1: Point, p2: Point, p3: Point, tol: f64) -> Vec<Point> {
    let cb = CubicBez::new((p0.x, p0.y), (p1.x, p1.y), (p2.x, p2.y), (p3.x, p3.y));
    let mut out = vec![p0];
    let t = tol.max(1e-6);
    kurbo::flatten(cb.path_elements(t), t, |el| match el {
        kurbo::PathEl::MoveTo(pt) | kurbo::PathEl::LineTo(pt) => {
            let p = Point::new(pt.x, pt.y);
            if out.last().copied() != Some(p) {
                out.push(p);
            }
        }
        _ => {}
    });
    if out.last().copied() != Some(p3) {
        out.push(p3);
    }
    out
}

/// Adaptive elliptical-arc flattener backed by pure-Rust `kurbo::Arc`.
pub fn flatten_elliptical_arc(
    center: Point,
    axis: Point,
    ratio: f64,
    t0: f64,
    t1: f64,
    tol: f64,
) -> Vec<Point> {
    let a = axis.x.hypot(axis.y);
    let b = a * ratio;
    let rot = axis.y.atan2(axis.x);
    let sweep = t1 - t0;
    let arc = kurbo::Arc::new((center.x, center.y), (a, b), t0, sweep, rot);
    let t = tol.max(1e-6);
    let mut out = Vec::new();
    let start_k = arc.eval(0.0);
    out.push(Point::new(start_k.x, start_k.y));
    kurbo::flatten(arc.path_elements(t), t, |el| match el {
        kurbo::PathEl::MoveTo(pt) | kurbo::PathEl::LineTo(pt) => {
            let p = Point::new(pt.x, pt.y);
            if out.last().copied() != Some(p) {
                out.push(p);
            }
        }
        _ => {}
    });
    let end_k = arc.eval(1.0);
    let end_pt = Point::new(end_k.x, end_k.y);
    if out.last().copied() != Some(end_pt) {
        out.push(end_pt);
    }
    out
}

/// Points of an ellipse-arc glyph matching `curves.ellipse_points` (DXF convention).
pub fn ellipse_points(center: Point, axis: Point, ratio: f64, t0: f64, t1: f64) -> Vec<Point> {
    let max_chord = (2.0 * 2.0 * 0.1_f64).sqrt();
    let a = axis.x.hypot(axis.y);
    let span = (t1 - t0).abs();
    let n1 = (span * a / max_chord).ceil() as usize;
    let n2 = (span / (PI / 32.0)).ceil() as usize;
    let n = 8usize.max(n1).max(n2);
    let bx = -axis.y * ratio;
    let by = axis.x * ratio;
    (0..=n)
        .map(|i| {
            let t = t0 + (t1 - t0) * i as f64 / n as f64;
            Point::new(
                center.x + axis.x * t.cos() + bx * t.sin(),
                center.y + axis.y * t.cos() + by * t.sin(),
            )
        })
        .collect()
}

/// Shoelace signed area of the flattened contour (`+` = CCW).
pub fn signed_area(c: &Contour, tol: f64) -> f64 {
    let pts = flatten_points(c, tol);
    if pts.is_empty() {
        return 0.0;
    }
    let n = pts.len();
    let a = py312_fsum((0..n).map(|i| {
        let p0 = pts[i];
        let p1 = pts[(i + 1) % n];
        p0.x * p1.y - p1.x * p0.y
    }));
    a / 2.0
}

pub fn reverse_contour(c: &Contour) -> Contour {
    let segs = c.segments.iter().rev().map(|s| s.reversed()).collect();
    Contour::new(segs, c.closed)
}

fn snap_start(s: Segment, p: Point) -> Segment {
    match s {
        Segment::Line(l) => Segment::Line(Line::new(p, l.end)),
        Segment::Arc(a) => Segment::Arc(Arc::new(p, a.end, a.center, a.ccw)),
    }
}

fn snap_end(s: Segment, p: Point) -> Segment {
    match s {
        Segment::Line(l) => Segment::Line(Line::new(l.start, p)),
        Segment::Arc(a) => Segment::Arc(Arc::new(a.start, p, a.center, a.ccw)),
    }
}

/// Chain loose segments into contours using a deterministic `IndexMap` grid hash.
pub fn join_segments(segs: &[Segment], tol: f64) -> Vec<Contour> {
    let pool: Vec<Segment> = segs
        .iter()
        .copied()
        .filter(|s| s.length() > 1e-9 || s.is_arc())
        .collect();
    let mut contours = Vec::new();
    let cell = tol.max(1e-6) * 2.0;
    let key =
        |p: Point| -> (i64, i64) { ((p.x / cell).floor() as i64, (p.y / cell).floor() as i64) };

    let mut index: BTreeMap<(i64, i64), Vec<(usize, u8)>> = BTreeMap::new();
    for (i, s) in pool.iter().enumerate() {
        index.entry(key(s.start())).or_default().push((i, 0));
        index.entry(key(s.end())).or_default().push((i, 1));
    }

    let mut used = vec![false; pool.len()];
    let find = |p: Point, used: &[bool]| -> Option<(usize, u8)> {
        let (kx, ky) = key(p);
        let mut best: Option<(usize, u8)> = None;
        let mut bd = tol;
        for dx in -1..=1 {
            for dy in -1..=1 {
                if let Some(bucket) = index.get(&(kx + dx, ky + dy)) {
                    for &(i, end) in bucket {
                        if used[i] {
                            continue;
                        }
                        let q = if end == 0 {
                            pool[i].start()
                        } else {
                            pool[i].end()
                        };
                        let d = p.dist_to(q);
                        if d <= bd {
                            best = Some((i, end));
                            bd = d;
                        }
                    }
                }
            }
        }
        best
    };

    for i in 0..pool.len() {
        if used[i] {
            continue;
        }
        used[i] = true;
        let s = pool[i];
        let mut chain = vec![s];
        if s.is_arc() && s.start().dist_to(s.end()) < 1e-9 {
            contours.push(Contour::new(chain, true));
            continue;
        }
        // extend forward
        while let Some((j, end)) = find(chain.last().unwrap().end(), &used) {
            used[j] = true;
            let t = if end == 0 {
                pool[j]
            } else {
                pool[j].reversed()
            };
            let prev_end = chain.last().unwrap().end();
            chain.push(snap_start(t, prev_end));
        }
        // extend backward
        while let Some((j, end)) = find(chain[0].start(), &used) {
            used[j] = true;
            let t = if end == 1 {
                pool[j]
            } else {
                pool[j].reversed()
            };
            let head_start = chain[0].start();
            chain.insert(0, snap_end(t, head_start));
        }
        let first_start = chain[0].start();
        let last_end = chain.last().unwrap().end();
        let closed = first_start.dist_to(last_end) <= tol && (chain.len() > 1 || chain[0].is_arc());
        if closed && let Some(last) = chain.last_mut() {
            *last = snap_end(*last, first_start);
        }
        contours.push(Contour::new(chain, closed));
    }
    contours
}

pub fn polyline_segments(pts: &[Point], closed: bool) -> Vec<Segment> {
    let mut segs = Vec::new();
    for w in pts.windows(2) {
        if w[0].dist_to(w[1]) > 1e-12 {
            segs.push(Segment::Line(Line::new(w[0], w[1])));
        }
    }
    if closed && pts.len() > 2 && pts.last().unwrap().dist_to(pts[0]) > 1e-12 {
        segs.push(Segment::Line(Line::new(*pts.last().unwrap(), pts[0])));
    }
    segs
}

// --------------------------------------------------------------------------- B-splines (FUN_100953d0)

/// De Boor evaluation of a non-rational B-spline of degree `knots.len() - ctrl.len() - 1`.
pub fn bspline_point(ctrl: &[Point], knots: &[f64], u: f64) -> Point {
    let n = ctrl.len();
    if n == 0 {
        return Point::origin();
    }
    let p_signed = knots.len() as isize - n as isize - 1;
    if p_signed < 1 || (p_signed as usize) >= n {
        return ctrl[0];
    }
    let p = p_signed as usize;
    let mut s = p;
    while s < n - 1 && u >= knots[s + 1] {
        s += 1;
    }
    let mut d: Vec<Point> = (0..=p).map(|j| ctrl[j + s - p]).collect();
    for r in 1..=p {
        for j in (r..=p).rev() {
            let den = knots[j + 1 + s - r] - knots[j + s - p];
            let a = if den == 0.0 {
                0.0
            } else {
                (u - knots[j + s - p]) / den
            };
            d[j] = Point::new(
                (1.0 - a) * d[j - 1].x + a * d[j].x,
                (1.0 - a) * d[j - 1].y + a * d[j].y,
            );
        }
    }
    d[p]
}

fn spans(ctrl: &[Point], knots: &[f64]) -> Vec<(f64, f64)> {
    let n = ctrl.len();
    let p_signed = knots.len() as isize - n as isize - 1;
    if n == 0 || p_signed < 1 || (p_signed as usize) >= n {
        return Vec::new();
    }
    let p = p_signed as usize;
    (p..n)
        .filter_map(|i| {
            let a = knots[i];
            let b = knots[i + 1];
            (b - a > 1e-12).then_some((a, b))
        })
        .collect()
}

fn bs_end(ctrl: &[Point], knots: &[f64], u: f64) -> Point {
    let n = ctrl.len();
    if n == 0 {
        return Point::origin();
    }
    let Some(&last) = knots.last() else {
        return ctrl[n - 1];
    };
    if n < knots.len() && knots[n..].iter().all(|&k| (k - last).abs() < 1e-12) {
        return ctrl[n - 1];
    }
    bspline_point(ctrl, knots, u - 1e-12 * 1.0_f64.max(u.abs()))
}

fn bs_eval(ctrl: &[Point], knots: &[f64], u: f64) -> Point {
    let Some(&last) = knots.last() else {
        return ctrl.first().copied().unwrap_or_default();
    };
    if u >= last - 1e-15 {
        bs_end(ctrl, knots, last)
    } else {
        bspline_point(ctrl, knots, u)
    }
}

fn bs_tangent(ctrl: &[Point], knots: &[f64], u: f64) -> f64 {
    let n = ctrl.len();
    let p_signed = knots.len() as isize - n as isize - 1;
    if n == 0 || p_signed < 1 || (p_signed as usize) >= n {
        return 0.0;
    }
    let p = p_signed as usize;
    let lo = knots[p];
    let hi = knots[n];
    let h = 1e-6 * 1.0_f64.max((hi - lo).abs());
    let a = lo.max(u - h);
    let b = hi.min(u + h);
    let pt = bs_eval(ctrl, knots, a);
    let qt = bs_eval(ctrl, knots, b);
    (qt.y - pt.y).atan2(qt.x - pt.x)
}

#[inline]
fn ang_diff(a: f64, b: f64) -> f64 {
    let two_pi = 2.0 * PI;
    let d = (a - b).abs().rem_euclid(two_pi);
    d.min(two_pi - d)
}

fn span_params(ctrl: &[Point], knots: &[f64], u0: f64, u1: f64, out: &mut Vec<f64>) {
    let len = u1 - u0;
    if len < 1e-4 {
        return;
    }
    let max_chord = (2.0 * 2.0 * 0.1_f64).sqrt();
    let max_angle = (1.0 - 0.1_f64 / 2.0).acos();
    let split_angle = 15.0_f64.to_radians();

    let um = 0.5 * (u0 + u1);
    let t0 = bs_tangent(ctrl, knots, u0);
    let tm = bs_tangent(ctrl, knots, um);
    let t1 = bs_tangent(ctrl, knots, u1);
    let p0 = bs_eval(ctrl, knots, u0);
    let pm = bs_eval(ctrl, knots, um);
    let p1 = bs_eval(ctrl, knots, u1);
    let a = ang_diff(t0, tm) + ang_diff(tm, t1);
    let d = (pm.y - p0.y).abs() + (pm.x - p0.x).abs() + (pm.x - p1.x).abs() + (pm.y - p1.y).abs();
    if a < split_angle || d < max_chord {
        let n1 = (a / max_angle + 0.5) as i64;
        let n2 = (d / max_chord + 0.5) as i64;
        let n = n1.max(n2).max(1);
        let n = (n + 1).div_euclid(2) * 2;
        for i in 1..n {
            out.push(u0 + (i as f64) * len / (n as f64));
        }
    } else {
        let m = (2 - ((-1.5 * a / split_angle) as i64)).div_euclid(2) * 2;
        for i in 1..=m {
            span_params(
                ctrl,
                knots,
                u0 + ((i - 1) as f64) * len / (m as f64),
                u0 + (i as f64) * len / (m as f64),
                out,
            );
        }
    }
}

/// Exact port of `splineAnalyer` sample table (`FUN_100953d0`, `curves.flatten_bspline_params`).
pub fn flatten_bspline_params(ctrl: &[Point], knots: &[f64]) -> Vec<(f64, Point)> {
    let sp = spans(ctrl, knots);
    if sp.is_empty() {
        let Some(&first) = ctrl.first() else {
            return Vec::new();
        };
        let last = *ctrl.last().unwrap();
        return vec![
            (knots.first().copied().unwrap_or(0.0), first),
            (knots.last().copied().unwrap_or(1.0), last),
        ];
    }
    let mut params = Vec::new();
    for (j, &(a, b)) in sp.iter().enumerate() {
        span_params(ctrl, knots, a, b, &mut params);
        if j < sp.len() - 1 {
            params.push(b);
        }
    }
    let mut out = vec![(sp[0].0, bs_eval(ctrl, knots, sp[0].0))];
    for u in params {
        let p = bs_eval(ctrl, knots, u);
        let q = out.last().unwrap().1;
        if (p.x - q.x).abs() > 0.01 || (p.y - q.y).abs() > 0.01 {
            out.push((u, p));
        }
    }
    let last_u = sp.last().unwrap().1;
    let e = bs_end(ctrl, knots, last_u);
    let q = out.last().unwrap().1;
    if (q.x - e.x).abs() > 1e-6 || (q.y - e.y).abs() > 1e-6 {
        out.push((last_u, e));
    }
    out
}

/// Polyline points of a cubic B-spline matching `FUN_100953d0`.
pub fn flatten_bspline(ctrl: &[Point], knots: &[f64]) -> Vec<Point> {
    if spans(ctrl, knots).is_empty() {
        return match (ctrl.first(), ctrl.last()) {
            (Some(&a), Some(&b)) => vec![a, b],
            _ => Vec::new(),
        };
    }
    flatten_bspline_params(ctrl, knots)
        .into_iter()
        .map(|(_, p)| p)
        .collect()
}

/// `d^order / du^order` of a B-spline at parameter `u`.
pub fn bspline_derivative(ctrl: &[Point], knots: &[f64], u: f64, order: usize) -> Point {
    let mut c: Vec<Point> = ctrl.to_vec();
    let mut k: Vec<f64> = knots.to_vec();
    for _ in 0..order {
        let n = c.len();
        let p_signed = k.len() as isize - n as isize - 1;
        if p_signed < 1 || n < 2 {
            return Point::origin();
        }
        let p = p_signed as usize;
        let mut q = Vec::with_capacity(n - 1);
        for i in 0..(n - 1) {
            let den = k[i + p + 1] - k[i + 1];
            let f = if den != 0.0 { p as f64 / den } else { 0.0 };
            q.push(Point::new(
                (c[i + 1].x - c[i].x) * f,
                (c[i + 1].y - c[i].y) * f,
            ));
        }
        c = q;
        k = k[1..(k.len() - 1)].to_vec();
    }
    if c.is_empty() {
        return Point::origin();
    }
    let p_signed = k.len() as isize - c.len() as isize - 1;
    if p_signed < 1 || (p_signed as usize) >= c.len() {
        let mut idx = 0;
        while idx < c.len() - 1 && idx + 1 < k.len() && u >= k[idx + 1] {
            idx += 1;
        }
        return c[idx];
    }
    let p = p_signed as usize;
    let lo = k[p];
    let hi = k[c.len()];
    let uu = u.max(lo).min(hi - 1e-12 * 1.0_f64.max(hi.abs()));
    bspline_point(&c, &k, uu)
}

const GL8: [(f64, f64); 8] = [
    (-0.960_289_856_497_536_3, 0.101_228_536_290_376_3),
    (-0.796_666_477_413_626_7, 0.222_381_034_453_374_5),
    (-0.525_532_409_916_329_0, 0.313_706_645_877_887_3),
    (-0.183_434_642_495_649_8, 0.362_683_783_378_362_0),
    (0.183_434_642_495_649_8, 0.362_683_783_378_362_0),
    (0.525_532_409_916_329_0, 0.313_706_645_877_887_3),
    (0.796_666_477_413_626_7, 0.222_381_034_453_374_5),
    (0.960_289_856_497_536_3, 0.101_228_536_290_376_3),
];

/// Arc length via 8-point Gauss-Legendre quadrature on `sub` pieces per knot span.
pub fn bspline_length(ctrl: &[Point], knots: &[f64], sub: usize) -> f64 {
    let mut total = 0.0;
    for (a, b) in spans(ctrl, knots) {
        let h = (b - a) / sub as f64;
        for i in 0..sub {
            let u0 = a + i as f64 * h;
            let u1 = a + (i + 1) as f64 * h;
            let hh = 1e-7 * 1.0_f64.max((u1 - u0).abs());
            for &(x, w) in &GL8 {
                let u = 0.5 * (u0 + u1) + 0.5 * (u1 - u0) * x;
                let p = bspline_point(ctrl, knots, u - hh);
                let q = bspline_point(ctrl, knots, u + hh);
                total += w * 0.5 * (u1 - u0) * p.dist_to(q) / (2.0 * hh);
            }
        }
    }
    total
}

// --------------------------------------------------------------------------- glyphs

#[inline]
fn polar(c: Point, r: f64, a: f64) -> Point {
    Point::new(c.x + r * a.cos(), c.y + r * a.sin())
}

pub fn lwpoly_segments(verts: &[(Point, f64)], closed: bool) -> Vec<Segment> {
    let n = verts.len();
    if n < 2 {
        return Vec::new();
    }
    let count = if closed { n } else { n - 1 };
    let mut segs = Vec::with_capacity(count);
    for i in 0..count {
        let (p, b) = verts[i];
        let (q, _) = verts[(i + 1) % n];
        if p.dist_to(q) < 1e-12 {
            continue;
        }
        segs.push(bulge_to_arc(p, q, b));
    }
    segs
}

/// Expand a [`Glyph`] into [`Segment`]s in traversal order (respecting `dir == -1`).
pub fn glyph_segments(g: &Glyph) -> Vec<Segment> {
    let mut segs = match &g.data {
        GlyphData::Point { p } => vec![Segment::Line(Line::new(*p, *p))],
        GlyphData::Line { start, end } => vec![Segment::Line(Line::new(*start, *end))],
        GlyphData::Arc {
            center,
            radius,
            a0,
            a1,
        } => vec![Segment::Arc(Arc::new(
            polar(*center, *radius, *a0),
            polar(*center, *radius, *a1),
            *center,
            *a1 >= *a0,
        ))],
        GlyphData::Circle { center, radius } => {
            let s = Point::new(center.x + radius, center.y);
            vec![Segment::Arc(Arc::new(s, s, *center, true))]
        }
        GlyphData::Ellipse {
            center,
            axis,
            ratio,
            t0,
            t1,
        } => polyline_segments(&ellipse_points(*center, *axis, *ratio, *t0, *t1), false),
        GlyphData::LwPoly { flag, verts } => lwpoly_segments(verts, *flag != 0),
        GlyphData::Spline { ctrl, knots, .. } => {
            polyline_segments(&flatten_bspline(ctrl, knots), false)
        }
    };
    if g.dir == -1 {
        segs.reverse();
        for s in &mut segs {
            *s = s.reversed();
        }
    }
    segs
}

pub fn glyph_length(g: &Glyph) -> f64 {
    if let GlyphData::Spline { ctrl, knots, .. } = &g.data {
        let pts = flatten_bspline(ctrl, knots);
        return py312_fsum(pts.windows(2).map(|w| w[0].dist_to(w[1])));
    }
    py312_fsum(glyph_segments(g).iter().map(Segment::length))
}

/// `(start, end)` of the glyph in its own direction (ignoring `dir`).
pub fn glyph_endpoints(g: &Glyph) -> (Point, Point) {
    match &g.data {
        GlyphData::Point { p } => (*p, *p),
        GlyphData::Line { start, end } => (*start, *end),
        GlyphData::Arc {
            center,
            radius,
            a0,
            a1,
        } => (polar(*center, *radius, *a0), polar(*center, *radius, *a1)),
        GlyphData::Circle { center, radius } => {
            let s = Point::new(center.x + radius, center.y);
            (s, s)
        }
        GlyphData::LwPoly { flag, verts } => {
            if verts.is_empty() {
                return (Point::origin(), Point::origin());
            }
            let start = verts[0].0;
            let end = if *flag != 0 {
                verts[0].0
            } else {
                verts.last().unwrap().0
            };
            (start, end)
        }
        GlyphData::Spline { ctrl, knots, .. } => {
            if ctrl.is_empty() || knots.is_empty() {
                return (Point::origin(), Point::origin());
            }
            (ctrl[0], bs_end(ctrl, knots, *knots.last().unwrap()))
        }
        GlyphData::Ellipse { .. } => {
            let fwd = Glyph::new(g.data.clone(), 1);
            let segs = glyph_segments(&fwd);
            if segs.is_empty() {
                return (Point::origin(), Point::origin());
            }
            (segs[0].start(), segs.last().unwrap().end())
        }
    }
}

pub fn translate_glyph(g: &Glyph, dx: f64, dy: f64) -> Glyph {
    g.translate(dx, dy)
}

/// Exact axis-aligned bounding box of `Line`/`Arc` segments (including arc cardinal extrema).
pub fn segments_bbox(segs: &[Segment]) -> BBox {
    if segs.is_empty() {
        return BBox::empty();
    }
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut include = |p: Point| {
        if p.x < min_x {
            min_x = p.x;
        }
        if p.y < min_y {
            min_y = p.y;
        }
        if p.x > max_x {
            max_x = p.x;
        }
        if p.y > max_y {
            max_y = p.y;
        }
    };
    let half_pi = PI / 2.0;
    for s in segs {
        include(s.start());
        include(s.end());
        if let Segment::Arc(a) = s {
            let c = a.center;
            let r = a.radius();
            let a0 = a.start_angle();
            let sw = a.sweep();
            let (lo, hi) = if sw >= 0.0 {
                (a0, a0 + sw)
            } else {
                (a0 + sw, a0)
            };
            let mut k = (lo / half_pi - 1e-12).ceil() as i64;
            while (k as f64) * half_pi <= hi + 1e-12 {
                include(polar(c, r, (k as f64) * half_pi));
                k += 1;
            }
        }
    }
    BBox::from_coords(min_x, min_y, max_x, max_y)
}
