//! Analytic kerf offsetting, Bézier corner joins, and pure-Rust `cavalier_contours`/`i_overlay` fallback.

use cavalier_contours::polyline::{PlineOffsetOptions, PlineSource, PlineSourceMut, Polyline};
use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::float::single::SingleFloatOverlay;
use rslaser_geom::{is_ccw, polyline, seg_tangent, turn};
use rslaser_model::{Arc, Contour, Line, Point, Segment, py312_fsum};
use rslaser_parity_ports::circlefit::fit_arcs;
use std::f64::consts::PI;

const COS3: f64 = 0.9986295347545738; // cos(3 deg)
const MITER_LIMIT: f64 = 95.0 * PI / 180.0;
const BEZIER_ASYM: f64 = 0.01;
const MIN_ARC_RADIUS: f64 = 1e-6;
const CLIPPER_TOL: f64 = 0.002;

#[inline]
fn cross(a: Point, b: Point) -> f64 {
    a.x * b.y - a.y * b.x
}

#[inline]
fn dot(a: Point, b: Point) -> f64 {
    a.x * b.x + a.y * b.y
}

#[inline]
fn add_scaled(p: Point, v: Point, k: f64) -> Point {
    Point::new(p.x + v.x * k, p.y + v.y * k)
}

#[inline]
pub(crate) fn kerf_sign(mode: i32, depth: usize, ccw: bool) -> i32 {
    let odd = (depth & 1) != 0;
    let s = match mode {
        0 => {
            if odd {
                -1
            } else {
                1
            }
        }
        1 => {
            if odd {
                1
            } else {
                -1
            }
        }
        2 => -1,
        3 => 1,
        _ => return 0,
    };
    if ccw { s } else { -s }
}

fn off_seg(s: &Segment, d: f64) -> Option<Segment> {
    match s {
        Segment::Line(l) => {
            let dx = l.end.x - l.start.x;
            let dy = l.end.y - l.start.y;
            let len = dx.hypot(dy);
            if len < 1e-12 {
                return None;
            }
            let nx = dy / len * d;
            let ny = -dx / len * d;
            Some(Segment::Line(Line::new(
                Point::new(l.start.x + nx, l.start.y + ny),
                Point::new(l.end.x + nx, l.end.y + ny),
            )))
        }
        Segment::Arc(a) => {
            let r = a.radius();
            let r2 = if a.ccw { r + d } else { r - d };
            if r2 <= MIN_ARC_RADIUS {
                return None;
            }
            let k = r2 / r;
            let c = a.center;
            let p0 = Point::new(c.x + (a.start.x - c.x) * k, c.y + (a.start.y - c.y) * k);
            let p1 = Point::new(c.x + (a.end.x - c.x) * k, c.y + (a.end.y - c.y) * k);
            Some(Segment::Arc(Arc::new(p0, p1, c, a.ccw)))
        }
    }
}

fn line_circle(p: Point, v: Point, c: Point, r: f64) -> Vec<f64> {
    let fx = p.x - c.x;
    let fy = p.y - c.y;
    let a = v.x * v.x + v.y * v.y;
    if a == 0.0 {
        return Vec::new();
    }
    let b = 2.0 * (fx * v.x + fy * v.y);
    let cc = fx * fx + fy * fy - r * r;
    let disc = b * b - 4.0 * a * cc;
    if disc < 0.0 {
        return Vec::new();
    }
    let sq = disc.sqrt();
    vec![(-b - sq) / (2.0 * a), (-b + sq) / (2.0 * a)]
}

fn intersections(a: &Segment, b: &Segment) -> Vec<Point> {
    match (a, b) {
        (Segment::Line(la), Segment::Line(lb)) => {
            let r = Point::new(la.end.x - la.start.x, la.end.y - la.start.y);
            let s = Point::new(lb.end.x - lb.start.x, lb.end.y - lb.start.y);
            let den = r.x * s.y - r.y * s.x;
            if den.abs() < 1e-14 {
                return Vec::new();
            }
            let t = ((lb.start.x - la.start.x) * s.y - (lb.start.y - la.start.y) * s.x) / den;
            vec![Point::new(la.start.x + r.x * t, la.start.y + r.y * t)]
        }
        (Segment::Line(l), Segment::Arc(arc)) | (Segment::Arc(arc), Segment::Line(l)) => {
            let v = Point::new(l.end.x - l.start.x, l.end.y - l.start.y);
            line_circle(l.start, v, arc.center, arc.radius())
                .into_iter()
                .map(|t| Point::new(l.start.x + v.x * t, l.start.y + v.y * t))
                .collect()
        }
        (Segment::Arc(a0), Segment::Arc(a1)) => {
            let c0 = a0.center;
            let c1 = a1.center;
            let r0 = a0.radius();
            let r1 = a1.radius();
            let dd = c0.dist_to(c1);
            if dd < 1e-12 || dd > r0 + r1 || dd < (r0 - r1).abs() {
                return Vec::new();
            }
            let x = (dd * dd + r0 * r0 - r1 * r1) / (2.0 * dd);
            let h = (r0 * r0 - x * x).max(0.0).sqrt();
            let ux = (c1.x - c0.x) / dd;
            let uy = (c1.y - c0.y) / dd;
            let mx = c0.x + ux * x;
            let my = c0.y + uy * x;
            vec![
                Point::new(mx - uy * h, my + ux * h),
                Point::new(mx + uy * h, my - ux * h),
            ]
        }
    }
}

#[inline]
fn with_end(s: &Segment, p: Point) -> Segment {
    match s {
        Segment::Line(l) => Segment::Line(Line::new(l.start, p)),
        Segment::Arc(a) => Segment::Arc(Arc::new(a.start, p, a.center, a.ccw)),
    }
}

#[inline]
fn with_start(s: &Segment, p: Point) -> Segment {
    match s {
        Segment::Line(l) => Segment::Line(Line::new(p, l.end)),
        Segment::Arc(a) => Segment::Arc(Arc::new(p, a.end, a.center, a.ccw)),
    }
}

fn cubic_bezier_points(p0: Point, p1: Point, p2: Point, p3: Point, n: usize) -> Vec<Point> {
    let mut pts = Vec::with_capacity(n + 1);
    for k in 0..=n {
        let t = (k as f64) / (n as f64);
        let u = 1.0 - t;
        let b0 = u * u * u;
        let b1 = 3.0 * u * u * t;
        let b2 = 3.0 * u * t * t;
        let b3 = t * t * t;
        pts.push(Point::new(
            b0 * p0.x + b1 * p1.x + b2 * p2.x + b3 * p3.x,
            b0 * p0.y + b1 * p1.y + b2 * p2.y + b3 * p3.y,
        ));
    }
    pts
}

fn bezier_corner_join(a: Point, ta: Point, b: Point, tb: Point, n: usize) -> Vec<Segment> {
    let h = a.dist_to(b);
    let mut pts = cubic_bezier_points(a, add_scaled(a, ta, h), add_scaled(b, tb, -h), b, n);
    if let Some(first) = pts.first_mut() {
        *first = a;
    }
    if let Some(last) = pts.last_mut() {
        *last = b;
    }
    pts.windows(2)
        .map(|w| Segment::Line(Line::new(w[0], w[1])))
        .collect()
}

fn tangent_arc(a: Point, ta: Point, b: Point) -> Option<Arc> {
    let c = Point::new(b.x - a.x, b.y - a.y);
    let cr = cross(ta, c);
    if cr.abs() < 1e-12 {
        return None;
    }
    let r = dot(c, c) / (2.0 * cr);
    let center = Point::new(a.x - ta.y * r, a.y + ta.x * r);
    Some(Arc::new(a, b, center, r > 0.0))
}

/// Join two offset pieces across a convex gap matching `CADModule 0x10038130` (`corners.py`):
/// tangent arc for symmetric corners, 16-segment cubic Bézier when `||ta x ab| - |tb x ab|| >= 0.01`.
pub fn kerf_corner_join(p0: Point, t0: Point, p1: Point, t1: Point) -> Vec<Segment> {
    let ab = Point::new(p1.x - p0.x, p1.y - p0.y);
    if ab.x.hypot(ab.y) < 1e-9 {
        return Vec::new();
    }
    if (cross(t0, ab).abs() - cross(t1, ab).abs()).abs() >= BEZIER_ASYM {
        return bezier_corner_join(p0, t0, p1, t1, 16);
    }
    match tangent_arc(p0, t0, p1) {
        Some(arc) => vec![Segment::Arc(arc)],
        None => vec![Segment::Line(Line::new(p0, p1))],
    }
}

fn offset_contour_analytic(contour: &Contour, offset: f64) -> Option<Contour> {
    let segs: Vec<Segment> = contour
        .segments
        .iter()
        .copied()
        .filter(|s| s.length() > 1e-9)
        .collect();
    let n = segs.len();
    if n == 0 {
        return None;
    }
    if n == 1 && matches!(segs[0], Segment::Arc(_)) {
        return off_seg(&segs[0], offset).map(|o| Contour::new(vec![o], true));
    }
    let mut pieces = Vec::with_capacity(n);
    for s in &segs {
        pieces.push(off_seg(s, offset)?);
    }
    let mut starts: Vec<Point> = pieces.iter().map(Segment::start).collect();
    let mut ends: Vec<Point> = pieces.iter().map(Segment::end).collect();
    let mut joins: Vec<Vec<Segment>> = vec![Vec::new(); n];

    for i in 0..n {
        let j = (i + 1) % n;
        let t0 = seg_tangent(&segs[i], 1.0);
        let t1 = seg_tangent(&segs[j], 0.0);
        let dp = dot(t0, t1);
        let v = segs[i].end();
        if dp > COS3 && ends[i].dist_to(starts[j]) < (offset.abs() * 0.06).max(1e-6) {
            continue;
        }
        let tr = turn(t0, t1);
        let convex = (tr > 0.0) == (offset > 0.0);
        if !convex {
            let pts = intersections(&pieces[i], &pieces[j]);
            if pts.is_empty() {
                return None;
            }
            let p = pts
                .into_iter()
                .min_by(|a, b| a.dist_to(v).total_cmp(&b.dist_to(v)))?;
            ends[i] = p;
            starts[j] = p;
        } else if tr.abs() < MITER_LIMIT
            && matches!(pieces[i], Segment::Line(_))
            && matches!(pieces[j], Segment::Line(_))
        {
            let pts = intersections(&pieces[i], &pieces[j]);
            if let Some(&p) = pts.first() {
                ends[i] = p;
                starts[j] = p;
            } else {
                joins[i] = vec![Segment::Line(Line::new(ends[i], starts[j]))];
            }
        } else {
            let jn = kerf_corner_join(ends[i], t0, starts[j], t1);
            if jn.is_empty() {
                joins[i] = vec![Segment::Arc(Arc::new(ends[i], starts[j], v, tr > 0.0))];
            } else {
                joins[i] = jn;
            }
        }
    }

    let mut out = Vec::with_capacity(n * 2);
    for i in 0..n {
        let p = &pieces[i];
        let trimmed = with_end(p, ends[i]);
        let q = with_start(&trimmed, starts[i]);
        match (&q, p) {
            (Segment::Line(ql), Segment::Line(_)) => {
                let t_orig = seg_tangent(p, 0.0);
                let v = Point::new(ql.end.x - ql.start.x, ql.end.y - ql.start.y);
                if dot(v, t_orig) < -1e-9 {
                    return None;
                }
            }
            (Segment::Arc(qa), Segment::Arc(pa)) => {
                if pa.start.dist_to(pa.end) > 1e-9 {
                    let sw0 = pa.sweep().abs();
                    let sw1 = qa.sweep().abs();
                    if sw1 > sw0 + PI {
                        return None;
                    }
                }
            }
            _ => {}
        }
        if q.length() > 1e-9 {
            out.push(q);
        }
        out.extend(joins[i].iter().copied());
    }
    if out.is_empty() {
        None
    } else {
        Some(Contour::new(out, true))
    }
}

fn orient_2d(a: Point, b: Point, c: Point) -> f64 {
    (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
}

fn segs_cross(a1: Point, a2: Point, b1: Point, b2: Point) -> bool {
    let o1 = orient_2d(a1, a2, b1);
    let o2 = orient_2d(a1, a2, b2);
    let o3 = orient_2d(b1, b2, a1);
    let o4 = orient_2d(b1, b2, a2);
    ((o1 > 1e-10 && o2 < -1e-10) || (o1 < -1e-10 && o2 > 1e-10))
        && ((o3 > 1e-10 && o4 < -1e-10) || (o3 < -1e-10 && o4 > 1e-10))
}

fn self_intersects(contour: &Contour) -> bool {
    let pts = polyline(contour, 0.01);
    let n = pts.len();
    if n < 4 {
        return false;
    }
    for i in 0..n {
        let a1 = pts[i];
        let a2 = pts[(i + 1) % n];
        for j in (i + 2)..n {
            if i == 0 && j + 1 == n {
                continue;
            }
            let b1 = pts[j];
            let b2 = pts[(j + 1) % n];
            if segs_cross(a1, a2, b1, b2) {
                return true;
            }
        }
    }
    false
}

fn ring_area(pts: &[Point]) -> f64 {
    let n = pts.len();
    if n < 3 {
        return 0.0;
    }
    0.5 * py312_fsum((0..n).map(|i| {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        a.x * b.y - b.x * a.y
    }))
}

/// Pure-Rust offset fallback using `cavalier_contours` (exact bulge arcs) and `i_overlay`
/// simplification, re-fitted via `rslaser_parity_ports::circlefit::fit_arcs` when helpful.
fn fallback_offset(contour: &Contour, offset: f64) -> Option<Contour> {
    let orig_ccw = is_ccw(contour, 0.02);
    // Clean self-intersections first via i_overlay non-zero union
    let flat = polyline(contour, CLIPPER_TOL);
    if flat.len() < 3 || ring_area(&flat).abs() < 1e-12 {
        return None;
    }
    let subj: Vec<[f64; 2]> = flat.iter().map(|p| [p.x, p.y]).collect();
    let simplified = subj.overlay(
        &Vec::<[f64; 2]>::new(),
        OverlayRule::Subject,
        FillRule::NonZero,
    );
    let mut best_ring: Option<Vec<[f64; 2]>> = None;
    let mut best_area = 0.0_f64;
    for shape in &simplified {
        if let Some(outer) = shape.first() {
            let pts: Vec<Point> = outer.iter().map(|p| Point::new(p[0], p[1])).collect();
            let area = ring_area(&pts).abs();
            if pts.len() >= 3 && area > best_area {
                best_area = area;
                best_ring = Some(outer.clone());
            }
        }
    }
    let ring = best_ring.unwrap_or(subj);

    // Build cavalier_contours polyline (positive offset = right of travel on CCW? In cavc:
    // parallel_offset(+d) offsets to the RIGHT of segment direction for CCW = inward, wait:
    // cavalier_contours convention: positive offset shrinks CCW loop (offsets left? No: right).
    // Verify with sign flip if area moves the wrong way!
    let mut pl: Polyline<f64> = Polyline::new();
    let mut pts_ccw: Vec<Point> = ring.iter().map(|p| Point::new(p[0], p[1])).collect();
    let cur_ccw = ring_area(&pts_ccw) > 0.0;
    if cur_ccw != orig_ccw {
        pts_ccw.reverse();
    }
    // Fixed-point cleanup of micro-edges (< 0.01 mm) and near-collinear/hairpin vertices
    // before cavalier_contours::parallel_offset (avoids Overlapping join debug_assert! on
    // arc-intersection slivers from i_overlay while staying well below laser kerf width).
    let mut clean: Vec<Point> = pts_ccw.clone();
    let min_edge = 0.01_f64;
    let mut changed = true;
    while changed && clean.len() >= 3 {
        changed = false;
        let mut dedup: Vec<Point> = Vec::with_capacity(clean.len());
        for &p in &clean {
            if dedup
                .last()
                .is_none_or(|&prev| (prev.x - p.x).hypot(prev.y - p.y) > min_edge)
            {
                dedup.push(p);
            } else {
                changed = true;
            }
        }
        while dedup.len() >= 2 {
            let first = dedup[0];
            let last = *dedup.last().unwrap();
            if (first.x - last.x).hypot(first.y - last.y) <= min_edge {
                dedup.pop();
                changed = true;
            } else {
                break;
            }
        }
        if dedup.len() < 3 {
            return None;
        }
        let cn = dedup.len();
        let mut pruned: Vec<Point> = Vec::with_capacity(cn);
        for i in 0..cn {
            let a = dedup[(i + cn - 1) % cn];
            let b = dedup[i];
            let c = dedup[(i + 1) % cn];
            let v1x = b.x - a.x;
            let v1y = b.y - a.y;
            let v2x = c.x - b.x;
            let v2y = c.y - b.y;
            let l1 = v1x.hypot(v1y);
            let l2 = v2x.hypot(v2y);
            if l1 <= min_edge || l2 <= min_edge {
                changed = true;
                continue;
            }
            let sin_ang = (v1x * v2y - v1y * v2x).abs() / (l1 * l2);
            if sin_ang < 1e-3 {
                changed = true;
                continue;
            }
            pruned.push(b);
        }
        if pruned.len() >= 3 && pruned.len() < dedup.len() {
            clean = pruned;
        } else {
            clean = dedup;
            changed = false;
        }
    }
    if clean.len() < 3 {
        return None;
    }
    for p in &clean {
        pl.add(p.x, p.y, 0.0);
    }
    pl.set_is_closed(true);

    // In cavalier_contours, positive offset shifts to the right side of travel (+d right normal).
    // Self-intersections are already cleaned above by i_overlay NonZero union.
    let offset_opts = PlineOffsetOptions {
        handle_self_intersects: false,
        ..Default::default()
    };
    let candidates = pl.parallel_offset_opt(offset, &offset_opts);
    let want_grow = (offset > 0.0) == orig_ccw;
    let chosen = candidates
        .into_iter()
        .filter(|c| c.vertex_count() >= 2)
        .max_by(|a, b| a.area().abs().total_cmp(&b.area().abs()));
    let cav_pl = chosen?;
    let mut out_segs = Vec::with_capacity(cav_pl.vertex_count());
    let vn = cav_pl.vertex_count();
    for i in 0..vn {
        let v0 = cav_pl.at(i);
        let v1 = cav_pl.at((i + 1) % vn);
        let p0 = Point::new(v0.x, v0.y);
        let p1 = Point::new(v1.x, v1.y);
        if p0.dist_to(p1) <= 1e-9 && v0.bulge.abs() <= 1e-12 {
            continue;
        }
        if v0.bulge.abs() > 1e-12 {
            if let Some(arc) = Arc::from_bulge(p0, p1, v0.bulge) {
                out_segs.push(Segment::Arc(arc));
                continue;
            }
        }
        out_segs.push(Segment::Line(Line::new(p0, p1)));
    }
    if out_segs.is_empty() {
        return None;
    }
    let mut out = Contour::new(out_segs, true);
    let out_area = ring_area(&polyline(&out, 0.01)).abs();
    let in_area = ring_area(&pts_ccw).abs();
    // If cavalier_contours convention shifted opposite to expected grow/shrink, retry negated.
    if (want_grow && out_area < in_area - 1e-6) || (!want_grow && out_area > in_area + 1e-6) {
        let alt = pl.parallel_offset_opt(-offset, &offset_opts);
        if let Some(alt_pl) = alt
            .into_iter()
            .filter(|c| c.vertex_count() >= 2)
            .max_by(|a, b| a.area().abs().total_cmp(&b.area().abs()))
        {
            let mut segs = Vec::with_capacity(alt_pl.vertex_count());
            let avn = alt_pl.vertex_count();
            for i in 0..avn {
                let v0 = alt_pl.at(i);
                let v1 = alt_pl.at((i + 1) % avn);
                let p0 = Point::new(v0.x, v0.y);
                let p1 = Point::new(v1.x, v1.y);
                if p0.dist_to(p1) <= 1e-9 && v0.bulge.abs() <= 1e-12 {
                    continue;
                }
                if v0.bulge.abs() > 1e-12 {
                    if let Some(arc) = Arc::from_bulge(p0, p1, v0.bulge) {
                        segs.push(Segment::Arc(arc));
                        continue;
                    }
                }
                segs.push(Segment::Line(Line::new(p0, p1)));
            }
            if !segs.is_empty() {
                out = Contour::new(segs, true);
            }
        }
    }
    if is_ccw(&out, 0.02) != orig_ccw {
        out = rslaser_geom::reverse_contour(&out);
    }
    // Optional arc re-fit only when all segments are straight lines (pure polyline fallback).
    if out.segments.len() >= 8 && out.segments.iter().all(Segment::is_line) {
        let pts: Vec<Point> = out.segments.iter().map(Segment::start).collect();
        let fitted = std::panic::catch_unwind(|| fit_arcs(&pts, true));
        if let Ok(segs) = fitted
            && !segs.is_empty()
        {
            out = Contour::new(segs, true);
        }
    }
    Some(out)
}

/// Analytic offset of a closed contour by signed distance `offset` (`+` = right of travel).
/// Falls back to pure-Rust `cavalier_contours` + `i_overlay` when analytic offset collapses or
/// self-intersects.
pub fn offset_contour(contour: &Contour, offset: f64) -> Contour {
    if offset.abs() <= 1e-12 || contour.segments.is_empty() {
        return contour.clone();
    }
    if let Some(res) = offset_contour_analytic(contour, offset) {
        if !self_intersects(&res) {
            return res;
        }
    }
    fallback_offset(contour, offset).unwrap_or_else(|| contour.clone())
}

pub(crate) fn compensate(
    contour: &Contour,
    mode: i32,
    width: f64,
    depth: usize,
) -> Option<Contour> {
    if !matches!(mode, 0..=3) || !contour.closed || contour.segments.is_empty() {
        return None;
    }
    let w = width.abs();
    if !(0.01..=200.0).contains(&w) {
        return None;
    }
    let bb = rslaser_geom::contour_bbox(contour);
    if bb.width().max(bb.height()) < 3.0 * w {
        return None;
    }
    let ccw = is_ccw(contour, 0.02);
    let d = (kerf_sign(mode, depth, ccw) as f64) * width;
    if d.abs() <= 1e-12 {
        return None;
    }
    if let Some(res) = offset_contour_analytic(contour, d) {
        if !self_intersects(&res) {
            return Some(res);
        }
    }
    fallback_offset(contour, d)
}

/// Apply kerf compensation (`comp_mode`: `-1` none, `0..=3` per `CADModule FUN_100738b0`).
pub fn apply_kerf(contour: &Contour, width: f64, comp_mode: i32) -> Contour {
    compensate(contour, comp_mode, width, 1).unwrap_or_else(|| contour.clone())
}
