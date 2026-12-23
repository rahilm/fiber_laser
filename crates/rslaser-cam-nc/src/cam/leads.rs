//! Lead-in and lead-out geometry generation (`kind 0..3`).

use rslaser_geom::{point_at, rot, seg_tangent};
use rslaser_model::{Arc, Contour, LeadParams, Line, Point, Segment, py312_fsum};

const MIN_LEN: f64 = 0.01;

#[inline]
pub(crate) fn side_flag(depth: usize, ccw: bool, invert: bool) -> bool {
    ((depth & 1) == 0) ^ (!ccw) ^ invert
}

fn arc_tangent_at_end(s: Point, p: Point, d: Point, r: f64, cw: bool) -> Arc {
    let n = if cw {
        Point::new(d.y, -d.x)
    } else {
        Point::new(-d.y, d.x)
    };
    let c = Point::new(p.x + n.x * r, p.y + n.y * r);
    Arc::new(s, p, c, !cw)
}

fn arc_tangent_at_start(p: Point, e: Point, d: Point, r: f64, cw: bool) -> Arc {
    let n = if cw {
        Point::new(d.y, -d.x)
    } else {
        Point::new(-d.y, d.x)
    };
    let c = Point::new(p.x + n.x * r, p.y + n.y * r);
    Arc::new(p, e, c, !cw)
}

/// Lead-in segments ending at `start` (travel order).
pub fn lead_in(start: Point, tangent: Point, params: &LeadParams, inside: bool) -> Vec<Segment> {
    if params.kind == 0 || params.length < MIN_LEN {
        return Vec::new();
    }
    let a = params.angle_deg.to_radians();
    let v = rot(tangent, if inside { -a } else { a });
    let mut kind = params.kind;
    let len = params.length;
    let mut t = 0.0;
    let deg = a.to_degrees();
    if kind == 3 {
        if deg >= 5.0 {
            t = params.radius * (a / 2.0).tan();
        }
        if deg < 5.0 || t < 0.1 {
            kind = 1;
        } else if t > len - 0.01 {
            kind = 2;
        }
    }
    let cw = !inside;
    match kind {
        1 => vec![Segment::Line(Line::new(
            Point::new(start.x - v.x * len, start.y - v.y * len),
            start,
        ))],
        2 => {
            if deg < 1e-6 {
                return vec![Segment::Line(Line::new(
                    Point::new(start.x - v.x * len, start.y - v.y * len),
                    start,
                ))];
            }
            let s = Point::new(
                start.x - (tangent.x + v.x) * len,
                start.y - (tangent.y + v.y) * len,
            );
            vec![Segment::Arc(arc_tangent_at_end(
                s,
                start,
                tangent,
                len / (a / 2.0).tan(),
                cw,
            ))]
        }
        _ => {
            let s = Point::new(
                start.x - (tangent.x + v.x) * t,
                start.y - (tangent.y + v.y) * t,
            );
            let q = Point::new(s.x - v.x * (len - t), s.y - v.y * (len - t));
            vec![
                Segment::Line(Line::new(q, s)),
                Segment::Arc(arc_tangent_at_end(s, start, tangent, params.radius, cw)),
            ]
        }
    }
}

/// Lead-out segments starting at `end`.
pub fn lead_out(end: Point, tangent: Point, params: &LeadParams, inside: bool) -> Vec<Segment> {
    if params.kind == 0 || params.length < MIN_LEN {
        return Vec::new();
    }
    let a = params.angle_deg.to_radians();
    let v = rot(tangent, if inside { a } else { -a });
    let mut kind = params.kind;
    let len = params.length;
    let mut t = 0.0;
    let deg = a.to_degrees();
    if kind == 3 {
        if deg >= 5.0 {
            t = params.radius * (a / 2.0).tan();
        }
        if deg < 5.0 || t < 0.1 {
            kind = 1;
        } else if t > len - 0.01 {
            kind = 2;
        }
    }
    let cw = !inside;
    match kind {
        1 => vec![Segment::Line(Line::new(
            end,
            Point::new(end.x + v.x * len, end.y + v.y * len),
        ))],
        2 => {
            if deg < 1e-6 {
                return vec![Segment::Line(Line::new(
                    end,
                    Point::new(end.x + v.x * len, end.y + v.y * len),
                ))];
            }
            let e = Point::new(
                end.x + (tangent.x + v.x) * len,
                end.y + (tangent.y + v.y) * len,
            );
            vec![Segment::Arc(arc_tangent_at_start(
                end,
                e,
                tangent,
                len / (a / 2.0).tan(),
                cw,
            ))]
        }
        _ => {
            let e = Point::new(end.x + (tangent.x + v.x) * t, end.y + (tangent.y + v.y) * t);
            vec![
                Segment::Arc(arc_tangent_at_start(end, e, tangent, params.radius, cw)),
                Segment::Line(Line::new(
                    e,
                    Point::new(e.x + v.x * (len - t), e.y + v.y * (len - t)),
                )),
            ]
        }
    }
}

const BOUNDARY_TOL: f64 = 0.05;

fn seg_tangent_extrap(seg: &Segment, u: f64) -> Point {
    match seg {
        Segment::Arc(a) => {
            let a0 = (a.start.y - a.center.y).atan2(a.start.x - a.center.x);
            let ang = a0 + a.sweep() * u;
            let sg = if a.ccw { 1.0 } else { -1.0 };
            Point::new(-ang.sin() * sg, ang.cos() * sg)
        }
        Segment::Line(_) => seg_tangent(seg, 0.0),
    }
}

pub(crate) fn start_tangents(c: &Contour, frac: f64, length: Option<f64>) -> (Point, Point) {
    if c.segments.is_empty() {
        return (Point::new(1.0, 0.0), Point::new(1.0, 0.0));
    }
    let lens: Vec<f64> = c.segments.iter().map(Segment::length).collect();
    let total = py312_fsum(lens.iter().copied());
    let target = length.unwrap_or(total) * frac;
    let n = c.segments.len();
    let mut cum = 0.0;
    let mut hit = None;
    let mut idx = n - 1;
    for (i, &sl) in lens.iter().enumerate() {
        cum += sl;
        if (cum - target).abs() < BOUNDARY_TOL {
            hit = Some(i);
            break;
        }
        if target < cum {
            idx = i;
            break;
        }
    }
    if let Some(h) = hit {
        let d_in = if h + 1 < n {
            seg_tangent_extrap(&c.segments[h + 1], 0.0)
        } else if c.closed {
            seg_tangent_extrap(&c.segments[n - 1], 1.0)
        } else {
            seg_tangent_extrap(&c.segments[0], 0.0)
        };
        let d_out = seg_tangent_extrap(&c.segments[h], 0.0);
        return (d_in, d_out);
    }
    let before = py312_fsum(lens[..idx].iter().copied());
    let sl = lens[idx];
    let u = if sl > 0.0 {
        ((target - before) / sl).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let t = seg_tangent_extrap(&c.segments[idx], u);
    (t, t)
}

pub(crate) fn contour_leads(
    c: &Contour,
    lin: &LeadParams,
    lout: &LeadParams,
    flag: bool,
    frac: Option<f64>,
    length: Option<f64>,
    p_override: Option<Point>,
) -> (Vec<Segment>, Vec<Segment>) {
    if c.segments.is_empty() || c.length() < MIN_LEN {
        return (Vec::new(), Vec::new());
    }
    let f = frac.unwrap_or(0.0);
    let (d_in, mut d_out) = start_tangents(c, f, length);
    let p_start = match p_override {
        Some(p) => p,
        None => match frac {
            None => c.segments[0].start(),
            Some(fr) => point_at(c, fr * length.unwrap_or_else(|| c.length())),
        },
    };
    let p_end = if c.closed {
        p_start
    } else {
        c.segments.last().map(Segment::end).unwrap_or(p_start)
    };
    if !c.closed {
        if let Some(last) = c.segments.last() {
            d_out = seg_tangent(last, 1.0);
        }
    }
    (
        lead_in(p_start, d_in, lin, flag),
        lead_out(p_end, d_out, lout, flag),
    )
}
