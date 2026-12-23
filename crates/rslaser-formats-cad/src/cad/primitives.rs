//! Fifteen parametric 2D CAD primitives returning [`Contour`]s.

use rslaser_model::{Arc, Contour, Line, Point, Segment};
use serde_json::Value;
use std::f64::consts::{PI, TAU};

const MIN_RADIUS: f64 = 0.02;

fn rot_point(p: Point, c: Point, angle: f64) -> Point {
    let ca = angle.cos();
    let sa = angle.sin();
    let dx = p.x - c.x;
    let dy = p.y - c.y;
    Point::new(c.x + dx * ca - dy * sa, c.y + dx * sa + dy * ca)
}

fn closed_poly(pts: &[Point]) -> Contour {
    let n = pts.len();
    let segs = (0..n)
        .map(|i| Segment::Line(Line::new(pts[i], pts[(i + 1) % n])))
        .collect();
    Contour::new(segs, true)
}

fn circumcircle(a: Point, b: Point, c: Point) -> Option<(Point, f64)> {
    let d = 2.0 * (a.x * (b.y - c.y) + b.x * (c.y - a.y) + c.x * (a.y - b.y));
    if d.abs() < 1e-12 {
        return None;
    }
    let a2 = a.x * a.x + a.y * a.y;
    let b2 = b.x * b.x + b.y * b.y;
    let c2 = c.x * c.x + c.y * c.y;
    let ux = (a2 * (b.y - c.y) + b2 * (c.y - a.y) + c2 * (a.y - b.y)) / d;
    let uy = (a2 * (c.x - b.x) + b2 * (a.x - c.x) + c2 * (b.x - a.x)) / d;
    let center = Point::new(ux, uy);
    Some((center, center.dist_to(a)))
}

pub fn rect(x: f64, y: f64, w: f64, h: f64) -> Contour {
    closed_poly(&[
        Point::new(x, y),
        Point::new(x + w, y),
        Point::new(x + w, y + h),
        Point::new(x, y + h),
    ])
}

pub fn rounded_rect(x: f64, y: f64, w: f64, h: f64, r: f64) -> Contour {
    let (x0, x1) = if w >= 0.0 { (x, x + w) } else { (x + w, x) };
    let (y0, y1) = if h >= 0.0 { (y, y + h) } else { (y + h, y) };
    let rr = r.clamp(0.0, 0.5 * (x1 - x0).min(y1 - y0));
    if rr < 1e-9 {
        return closed_poly(&[
            Point::new(x0, y0),
            Point::new(x1, y0),
            Point::new(x1, y1),
            Point::new(x0, y1),
        ]);
    }
    let segs = vec![
        Segment::Line(Line::new(Point::new(x0 + rr, y0), Point::new(x1 - rr, y0))),
        Segment::Arc(Arc::new(
            Point::new(x1 - rr, y0),
            Point::new(x1, y0 + rr),
            Point::new(x1 - rr, y0 + rr),
            true,
        )),
        Segment::Line(Line::new(Point::new(x1, y0 + rr), Point::new(x1, y1 - rr))),
        Segment::Arc(Arc::new(
            Point::new(x1, y1 - rr),
            Point::new(x1 - rr, y1),
            Point::new(x1 - rr, y1 - rr),
            true,
        )),
        Segment::Line(Line::new(Point::new(x1 - rr, y1), Point::new(x0 + rr, y1))),
        Segment::Arc(Arc::new(
            Point::new(x0 + rr, y1),
            Point::new(x0, y1 - rr),
            Point::new(x0 + rr, y1 - rr),
            true,
        )),
        Segment::Line(Line::new(Point::new(x0, y1 - rr), Point::new(x0, y0 + rr))),
        Segment::Arc(Arc::new(
            Point::new(x0, y0 + rr),
            Point::new(x0 + rr, y0),
            Point::new(x0 + rr, y0 + rr),
            true,
        )),
    ];
    Contour::new(
        segs.into_iter().filter(|s| s.length() > 1e-12).collect(),
        true,
    )
}

pub fn circle(cx: f64, cy: f64, r: f64) -> Contour {
    let start = Point::new(cx + r, cy);
    Contour::new(
        vec![Segment::Arc(Arc::new(
            start,
            start,
            Point::new(cx, cy),
            true,
        ))],
        true,
    )
}

pub fn ellipse(cx: f64, cy: f64, rx: f64, ry: f64, angle_deg: f64) -> Contour {
    let tol = 0.01_f64;
    let a = rx.abs().max(MIN_RADIUS);
    let b = ry.abs().max(1e-6);
    let big_r = a.max(b);
    let arg = (1.0 - tol / big_r).clamp(-1.0, 1.0);
    let n = (TAU / (2.0 * arg.acos())).ceil().clamp(16.0, 4096.0) as usize;
    let rot = angle_deg.to_radians();
    let cr = rot.cos();
    let sr = rot.sin();
    let pts: Vec<Point> = (0..n)
        .map(|k| {
            let t = TAU * (k as f64) / (n as f64);
            let px = a * t.cos();
            let py = b * t.sin();
            Point::new(cx + px * cr - py * sr, cy + px * sr + py * cr)
        })
        .collect();
    closed_poly(&pts)
}

pub fn regular_polygon(cx: f64, cy: f64, r: f64, sides: usize, angle_deg: f64) -> Contour {
    let n = sides.clamp(3, 360);
    let c = Point::new(cx, cy);
    let a0 = angle_deg.to_radians();
    let v0 = Point::new(cx + r * a0.cos(), cy + r * a0.sin());
    let pts: Vec<Point> = (0..n)
        .map(|k| rot_point(v0, c, TAU * (k as f64) / (n as f64)))
        .collect();
    closed_poly(&pts)
}

pub fn star(cx: f64, cy: f64, r_outer: f64, r_inner: f64, points: usize) -> Contour {
    let n = points.clamp(3, 360);
    let c = Point::new(cx, cy);
    let outer0 = Point::new(cx + r_outer, cy);
    let inner0 = Point::new(cx + r_inner, cy);
    let step = TAU / (n as f64);
    let mut pts = Vec::with_capacity(2 * n);
    for k in 0..n {
        let a = (k as f64) * step;
        pts.push(rot_point(outer0, c, a));
        pts.push(rot_point(inner0, c, a + step * 0.5));
    }
    closed_poly(&pts)
}

pub fn slot(cx: f64, cy: f64, length: f64, width: f64, angle_deg: f64) -> Contour {
    let c = Point::new(cx, cy);
    let r = (width.abs() * 0.5).max(1e-6);
    let half_straight = ((length.abs() - 2.0 * r) * 0.5).max(0.0);
    if half_straight < 1e-9 {
        return circle(cx, cy, r);
    }
    let rot = angle_deg.to_radians();
    let xf = |x: f64, y: f64| rot_point(Point::new(cx + x, cy + y), c, rot);

    let p0 = xf(-half_straight, -r);
    let p1 = xf(half_straight, -r);
    let p2 = xf(half_straight, r);
    let p3 = xf(-half_straight, r);
    let cr = xf(half_straight, 0.0);
    let cl = xf(-half_straight, 0.0);

    Contour::new(
        vec![
            Segment::Line(Line::new(p0, p1)),
            Segment::Arc(Arc::new(p1, p2, cr, true)),
            Segment::Line(Line::new(p2, p3)),
            Segment::Arc(Arc::new(p3, p0, cl, true)),
        ],
        true,
    )
}

pub fn line(a: Point, b: Point) -> Contour {
    Contour::new(vec![Segment::Line(Line::new(a, b))], false)
}

pub fn arc_3pt(p0: Point, mid: Point, p1: Point) -> Option<Contour> {
    let (center, _r) = circumcircle(p0, mid, p1)?;
    let ccw = ((mid.x - p0.x) * (p1.y - p0.y) - (mid.y - p0.y) * (p1.x - p0.x)) > 0.0;
    Some(Contour::new(
        vec![Segment::Arc(Arc::new(p0, p1, center, ccw))],
        false,
    ))
}

pub fn polyline(pts: &[Point], closed: bool) -> Contour {
    if pts.len() < 2 {
        return Contour::new(Vec::new(), false);
    }
    let n = pts.len();
    let last = if closed { n } else { n - 1 };
    let mut segs = Vec::with_capacity(last);
    for i in 0..last {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        if a.dist_to(b) >= 1e-12 {
            segs.push(Segment::Line(Line::new(a, b)));
        }
    }
    let is_closed = closed && segs.len() > 1;
    Contour::new(segs, is_closed)
}

pub fn cross(cx: f64, cy: f64, arm_len: f64, arm_w: f64) -> Contour {
    let hl = arm_len.abs() * 0.5;
    let hw = (arm_w.abs() * 0.5).min(hl);
    closed_poly(&[
        Point::new(cx - hw, cy - hl),
        Point::new(cx + hw, cy - hl),
        Point::new(cx + hw, cy - hw),
        Point::new(cx + hl, cy - hw),
        Point::new(cx + hl, cy + hw),
        Point::new(cx + hw, cy + hw),
        Point::new(cx + hw, cy + hl),
        Point::new(cx - hw, cy + hl),
        Point::new(cx - hw, cy + hw),
        Point::new(cx - hl, cy + hw),
        Point::new(cx - hl, cy - hw),
        Point::new(cx - hw, cy - hw),
    ])
}

pub fn keyhole(cx: f64, cy: f64, r_head: f64, slot_len: f64, slot_w: f64) -> Contour {
    let rh = r_head.abs().max(MIN_RADIUS);
    let sw = slot_w.abs().min(rh * 1.99).max(1e-6);
    let hw = sw * 0.5;
    let y_join = cy - (rh * rh - hw * hw).max(0.0).sqrt();
    let y_bot = cy - slot_len.abs().max(rh);

    let p_right_join = Point::new(cx + hw, y_join);
    let p_left_join = Point::new(cx - hw, y_join);
    let p_left_bot = Point::new(cx - hw, y_bot);
    let p_right_bot = Point::new(cx + hw, y_bot);
    let c_head = Point::new(cx, cy);
    let c_bot = Point::new(cx, y_bot);

    Contour::new(
        vec![
            Segment::Arc(Arc::new(p_right_join, p_left_join, c_head, true)),
            Segment::Line(Line::new(p_left_join, p_left_bot)),
            Segment::Arc(Arc::new(p_left_bot, p_right_bot, c_bot, true)),
            Segment::Line(Line::new(p_right_bot, p_right_join)),
        ],
        true,
    )
}

pub fn washer(cx: f64, cy: f64, r_outer: f64, r_inner: f64) -> Vec<Contour> {
    let outer = circle(cx, cy, r_outer);
    let start_in = Point::new(cx + r_inner, cy);
    let inner = Contour::new(
        vec![Segment::Arc(Arc::new(
            start_in,
            start_in,
            Point::new(cx, cy),
            false,
        ))],
        true,
    );
    vec![outer, inner]
}

pub fn bevel_rect(x: f64, y: f64, w: f64, h: f64, bevel: f64) -> Contour {
    let (x0, x1) = if w >= 0.0 { (x, x + w) } else { (x + w, x) };
    let (y0, y1) = if h >= 0.0 { (y, y + h) } else { (y + h, y) };
    let b = bevel.clamp(0.0, 0.5 * (x1 - x0).min(y1 - y0));
    if b < 1e-9 {
        return rect(x0, y0, x1 - x0, y1 - y0);
    }
    closed_poly(&[
        Point::new(x0 + b, y0),
        Point::new(x1 - b, y0),
        Point::new(x1, y0 + b),
        Point::new(x1, y1 - b),
        Point::new(x1 - b, y1),
        Point::new(x0 + b, y1),
        Point::new(x0, y1 - b),
        Point::new(x0, y0 + b),
    ])
}

pub fn point(p: Point) -> Contour {
    let mut c = Contour::new(vec![Segment::Line(Line::new(p, p))], false);
    c.extra.insert("point".to_string(), Value::Bool(true));
    c
}

/// Optional scan arc helper matching `primitives.arc_center` (centre, start, end_dir).
pub fn scan_arc(center: Point, start: Point, end_dir: Point) -> Option<Contour> {
    let r = center.dist_to(start);
    if r < MIN_RADIUS {
        return None;
    }
    let a1 = (end_dir.y - center.y).atan2(end_dir.x - center.x);
    let end = Point::new(center.x + r * a1.cos(), center.y + r * a1.sin());
    if end.dist_to(start) < 1e-9 {
        return Some(circle(center.x, center.y, r));
    }
    Some(Contour::new(
        vec![Segment::Arc(Arc::new(start, end, center, true))],
        false,
    ))
}

/// Ensure PI is referenced cleanly if needed across CAD primitives.
#[allow(dead_code)]
const _HALF_TAU: f64 = PI;
