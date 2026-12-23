//! Exact Line/Arc intersection helpers.

use rslaser_model::{Arc, Contour, Line, Point, Segment};
use std::f64::consts::TAU;

pub(crate) const EPS: f64 = 1e-9;

#[inline]
fn angle_from(c: Point, p: Point) -> f64 {
    (p.y - c.y).atan2(p.x - c.x)
}

#[inline]
pub(crate) fn is_full_circle(a: &Arc) -> bool {
    a.start.dist_to(a.end) < EPS
}

pub(crate) fn seg_param(s: &Segment, p: Point) -> f64 {
    match s {
        Segment::Line(l) => {
            let dx = l.end.x - l.start.x;
            let dy = l.end.y - l.start.y;
            let l2 = dx * dx + dy * dy;
            if l2 < EPS {
                return 0.0;
            }
            let t = ((p.x - l.start.x) * dx + (p.y - l.start.y) * dy) / l2;
            t.clamp(0.0, 1.0)
        }
        Segment::Arc(a) => {
            let sw = a.sweep();
            let mut ang = angle_from(a.center, p) - angle_from(a.center, a.start);
            if sw > 0.0 {
                ang = ang.rem_euclid(TAU);
            } else {
                ang = -((-ang).rem_euclid(TAU));
            }
            let mut t = if sw.abs() > EPS { ang / sw } else { 0.0 };
            if t > 1.0 {
                let over = (t - 1.0) * sw.abs();
                let under = TAU - t * sw.abs();
                t = if over < under { 1.0 } else { 0.0 };
            }
            t.clamp(0.0, 1.0)
        }
    }
}

pub(crate) fn seg_distance(s: &Segment, p: Point) -> f64 {
    p.dist_to(s.point_at(seg_param(s, p)))
}

pub(crate) fn sub_segment(s: &Segment, t0: f64, t1: f64) -> Segment {
    let a = s.point_at(t0);
    let b = s.point_at(t1);
    match s {
        Segment::Line(_) => Segment::Line(Line::new(a, b)),
        Segment::Arc(arc) => Segment::Arc(Arc::new(a, b, arc.center, arc.ccw)),
    }
}

fn on_seg(s: &Segment, p: Point, tol: f64) -> Option<f64> {
    let t = seg_param(s, p);
    let d = s.point_at(t).dist_to(p);
    if d <= tol * s.length().max(1.0) + 1e-7 {
        Some(t)
    } else {
        None
    }
}

fn carrier_line_line(a: &Line, b: &Line) -> Vec<Point> {
    let d = (a.start.x - a.end.x) * (b.start.y - b.end.y)
        - (a.start.y - a.end.y) * (b.start.x - b.end.x);
    if d.abs() < 1e-12 {
        return Vec::new();
    }
    let t = ((a.start.x - b.start.x) * (b.start.y - b.end.y)
        - (a.start.y - b.start.y) * (b.start.x - b.end.x))
        / d;
    vec![Point::new(
        a.start.x + t * (a.end.x - a.start.x),
        a.start.y + t * (a.end.y - a.start.y),
    )]
}

fn carrier_line_circle(l: &Line, c: Point, r: f64) -> Vec<Point> {
    let dx = l.end.x - l.start.x;
    let dy = l.end.y - l.start.y;
    let fx = l.start.x - c.x;
    let fy = l.start.y - c.y;
    let a = dx * dx + dy * dy;
    if a < EPS {
        return Vec::new();
    }
    let b = 2.0 * (fx * dx + fy * dy);
    let cc = fx * fx + fy * fy - r * r;
    let disc = b * b - 4.0 * a * cc;
    if disc < -1e-9 * a {
        return Vec::new();
    }
    let root = disc.max(0.0).sqrt();
    let t1 = (-b - root) / (2.0 * a);
    let t2 = (-b + root) / (2.0 * a);
    let p1 = Point::new(l.start.x + t1 * dx, l.start.y + t1 * dy);
    if (t2 - t1).abs() < 1e-12 {
        vec![p1]
    } else {
        let p2 = Point::new(l.start.x + t2 * dx, l.start.y + t2 * dy);
        vec![p1, p2]
    }
}

fn carrier_circle_circle(c1: Point, r1: f64, c2: Point, r2: f64) -> Vec<Point> {
    let d = c1.dist_to(c2);
    if d < EPS || d > r1 + r2 + 1e-9 || d < (r1 - r2).abs() - 1e-9 {
        return Vec::new();
    }
    let a = (r1 * r1 - r2 * r2 + d * d) / (2.0 * d);
    let h = (r1 * r1 - a * a).max(0.0).sqrt();
    let mx = c1.x + a * (c2.x - c1.x) / d;
    let my = c1.y + a * (c2.y - c1.y) / d;
    if h < 1e-9 {
        return vec![Point::new(mx, my)];
    }
    let ox = -h * (c2.y - c1.y) / d;
    let oy = h * (c2.x - c1.x) / d;
    vec![Point::new(mx + ox, my + oy), Point::new(mx - ox, my - oy)]
}

pub(crate) fn curve_intersections(a: &Segment, b: &Segment) -> Vec<Point> {
    match (a, b) {
        (Segment::Line(la), Segment::Line(lb)) => carrier_line_line(la, lb),
        (Segment::Line(la), Segment::Arc(ab)) => carrier_line_circle(la, ab.center, ab.radius()),
        (Segment::Arc(aa), Segment::Line(lb)) => carrier_line_circle(lb, aa.center, aa.radius()),
        (Segment::Arc(aa), Segment::Arc(ab)) => {
            carrier_circle_circle(aa.center, aa.radius(), ab.center, ab.radius())
        }
    }
}

fn dedup_points(pts: Vec<Point>, tol: f64) -> Vec<Point> {
    let mut out: Vec<Point> = Vec::new();
    for p in pts {
        if !out.iter().any(|q| q.dist_to(p) <= tol) {
            out.push(p);
        }
    }
    out
}

pub fn line_line(a: &Line, b: &Line) -> Vec<Point> {
    let sa = Segment::Line(*a);
    let sb = Segment::Line(*b);
    let mut out = Vec::new();
    for p in carrier_line_line(a, b) {
        if on_seg(&sa, p, 1e-6).is_some() && on_seg(&sb, p, 1e-6).is_some() {
            out.push(p);
        }
    }
    dedup_points(out, 1e-7)
}

pub fn line_arc(l: &Line, a: &Arc) -> Vec<Point> {
    let sl = Segment::Line(*l);
    let sa = Segment::Arc(*a);
    let mut out = Vec::new();
    for p in carrier_line_circle(l, a.center, a.radius()) {
        if on_seg(&sl, p, 1e-6).is_some() && on_seg(&sa, p, 1e-6).is_some() {
            out.push(p);
        }
    }
    dedup_points(out, 1e-7)
}

pub fn arc_arc(a: &Arc, b: &Arc) -> Vec<Point> {
    let sa = Segment::Arc(*a);
    let sb = Segment::Arc(*b);
    let mut out = Vec::new();
    for p in carrier_circle_circle(a.center, a.radius(), b.center, b.radius()) {
        if on_seg(&sa, p, 1e-6).is_some() && on_seg(&sb, p, 1e-6).is_some() {
            out.push(p);
        }
    }
    dedup_points(out, 1e-7)
}

pub fn segment_segment(a: &Segment, b: &Segment) -> Vec<Point> {
    match (a, b) {
        (Segment::Line(la), Segment::Line(lb)) => line_line(la, lb),
        (Segment::Line(la), Segment::Arc(ab)) => line_arc(la, ab),
        (Segment::Arc(aa), Segment::Line(lb)) => line_arc(lb, aa),
        (Segment::Arc(aa), Segment::Arc(ab)) => arc_arc(aa, ab),
    }
}

pub fn contour_intersections(a: &Contour, b: &Contour) -> Vec<Point> {
    let mut pts = Vec::new();
    for sa in &a.segments {
        for sb in &b.segments {
            pts.extend(segment_segment(sa, sb));
        }
    }
    dedup_points(pts, 1e-7)
}

pub(crate) fn seg_offsets(c: &Contour) -> Vec<f64> {
    let mut acc = 0.0;
    let mut out = Vec::with_capacity(c.segments.len() + 1);
    out.push(0.0);
    for s in &c.segments {
        acc += s.length();
        out.push(acc);
    }
    out
}

pub(crate) fn locate_point(c: &Contour, p: Point) -> (usize, f64, f64, f64) {
    let offs = seg_offsets(c);
    let mut best = (0usize, 0.0_f64, 0.0_f64, f64::INFINITY);
    for (i, s) in c.segments.iter().enumerate() {
        let t = seg_param(s, p);
        let d = s.point_at(t).dist_to(p);
        if d < best.3 {
            best = (i, t, offs[i] + t * s.length(), d);
        }
    }
    best
}

pub(crate) fn sub_contour(c: &Contour, p0: f64, p1: f64) -> Vec<Segment> {
    let mut out = Vec::new();
    let offs = seg_offsets(c);
    for (i, s) in c.segments.iter().enumerate() {
        let a = offs[i];
        let b = offs[i + 1];
        if b <= p0 + 1e-9 || a >= p1 - 1e-9 {
            continue;
        }
        let len = s.length();
        let t0 = if p0 <= a || len < EPS {
            0.0
        } else {
            (p0 - a) / len
        };
        let t1 = if p1 >= b || len < EPS {
            1.0
        } else {
            (p1 - a) / len
        };
        if t1 - t0 > 1e-12 {
            if t0 == 0.0 && t1 == 1.0 {
                out.push(*s);
            } else {
                out.push(sub_segment(s, t0, t1));
            }
        }
    }
    out
}
