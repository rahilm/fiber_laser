//! Chamfer, fillet, trim, split, and extend CAD editing operators.

use crate::cad::intersect::{
    curve_intersections, locate_point, seg_distance, seg_param, segment_segment, sub_contour,
    sub_segment,
};
use rslaser_model::{Arc, Contour, Line, Point, Segment};
use std::f64::consts::TAU;

fn unit(dx: f64, dy: f64) -> Option<(f64, f64)> {
    let len = dx.hypot(dy);
    if len < 1e-12 {
        None
    } else {
        Some((dx / len, dy / len))
    }
}

fn trim_end(s: Segment, dist: f64) -> Option<(Segment, Point)> {
    let len = s.length();
    if dist <= 0.0 || len <= dist + 1e-9 {
        return None;
    }
    let t = (len - dist) / len;
    let p = s.point_at(t);
    Some((sub_segment(&s, 0.0, t), p))
}

fn trim_start(s: Segment, dist: f64) -> Option<(Segment, Point)> {
    let len = s.length();
    if dist <= 0.0 || len <= dist + 1e-9 {
        return None;
    }
    let t = dist / len;
    let p = s.point_at(t);
    Some((sub_segment(&s, t, 1.0), p))
}

fn corner_indices(contour: &Contour, vertex_idx: usize) -> Option<(usize, usize)> {
    let n = contour.segments.len();
    if n < 2 {
        return None;
    }
    if contour.closed {
        let next = vertex_idx % n;
        let prev = (next + n - 1) % n;
        Some((prev, next))
    } else {
        if vertex_idx == 0 || vertex_idx >= n {
            return None;
        }
        Some((vertex_idx - 1, vertex_idx))
    }
}

pub fn chamfer_corner(contour: &Contour, vertex_idx: usize, dist: f64) -> Contour {
    let Some((prev_i, next_i)) = corner_indices(contour, vertex_idx) else {
        return contour.clone();
    };
    let Some((new_prev, pa)) = trim_end(contour.segments[prev_i], dist) else {
        return contour.clone();
    };
    let Some((new_next, pb)) = trim_start(contour.segments[next_i], dist) else {
        return contour.clone();
    };
    let chamfer = Segment::Line(Line::new(pa, pb));
    let mut segs = Vec::with_capacity(contour.segments.len() + 1);
    for (i, s) in contour.segments.iter().enumerate() {
        if i == prev_i {
            segs.push(new_prev);
            segs.push(chamfer);
        } else if i == next_i {
            segs.push(new_next);
        } else {
            segs.push(*s);
        }
    }
    let mut out = contour.clone();
    out.segments = segs;
    out
}

pub fn fillet_corner(contour: &Contour, vertex_idx: usize, radius: f64) -> Contour {
    if radius <= 1e-9 {
        return contour.clone();
    }
    let Some((prev_i, next_i)) = corner_indices(contour, vertex_idx) else {
        return contour.clone();
    };
    let prev = contour.segments[prev_i];
    let next = contour.segments[next_i];
    let (Segment::Line(l_prev), Segment::Line(l_next)) = (prev, next) else {
        // Fallback: approximate fillet on arc corners via tangent distance equal to radius.
        let Some((new_prev, pa)) = trim_end(prev, radius) else {
            return contour.clone();
        };
        let Some((new_next, pb)) = trim_start(next, radius) else {
            return contour.clone();
        };
        let mid = Point::new(0.5 * (pa.x + pb.x), 0.5 * (pa.y + pb.y));
        let corner = prev.end();
        let v = (corner.x - mid.x, corner.y - mid.y);
        let d = (v.0 * v.0 + v.1 * v.1).sqrt();
        if d < 1e-9 {
            return chamfer_corner(contour, vertex_idx, radius);
        }
        let center = Point::new(mid.x - v.0 * 0.5, mid.y - v.1 * 0.5);
        let cross = (corner.x - pa.x) * (pb.y - corner.y) - (corner.y - pa.y) * (pb.x - corner.x);
        let arc = Segment::Arc(Arc::new(pa, pb, center, cross >= 0.0));
        let mut segs = Vec::with_capacity(contour.segments.len() + 1);
        for (i, s) in contour.segments.iter().enumerate() {
            if i == prev_i {
                segs.push(new_prev);
                segs.push(arc);
            } else if i == next_i {
                segs.push(new_next);
            } else {
                segs.push(*s);
            }
        }
        let mut out = contour.clone();
        out.segments = segs;
        return out;
    };

    let corner = l_prev.end;
    let Some(u1) = unit(l_prev.start.x - corner.x, l_prev.start.y - corner.y) else {
        return contour.clone();
    };
    let Some(u2) = unit(l_next.end.x - corner.x, l_next.end.y - corner.y) else {
        return contour.clone();
    };
    let dot = (u1.0 * u2.0 + u1.1 * u2.1).clamp(-1.0, 1.0);
    let theta = dot.acos();
    if theta < 1e-6 || (std::f64::consts::PI - theta).abs() < 1e-6 {
        return contour.clone();
    }
    let half = theta * 0.5;
    let tan_dist = radius / half.tan();
    let Some((new_prev, pa)) = trim_end(prev, tan_dist) else {
        return contour.clone();
    };
    let Some((new_next, pb)) = trim_start(next, tan_dist) else {
        return contour.clone();
    };
    let Some(bisector) = unit(u1.0 + u2.0, u1.1 + u2.1) else {
        return contour.clone();
    };
    let center_dist = radius / half.sin();
    let center = Point::new(
        corner.x + bisector.0 * center_dist,
        corner.y + bisector.1 * center_dist,
    );
    // Direction from pa -> pb around center.
    let cross = (pa.x - center.x) * (pb.y - center.y) - (pa.y - center.y) * (pb.x - center.x);
    let arc = Segment::Arc(Arc::new(pa, pb, center, cross >= 0.0));

    let mut segs = Vec::with_capacity(contour.segments.len() + 1);
    for (i, s) in contour.segments.iter().enumerate() {
        if i == prev_i {
            segs.push(new_prev);
            segs.push(arc);
        } else if i == next_i {
            segs.push(new_next);
        } else {
            segs.push(*s);
        }
    }
    let mut out = contour.clone();
    out.segments = segs;
    out
}

pub fn split_at_point(contour: &Contour, p: Point, tol: f64) -> Vec<Contour> {
    if contour.segments.is_empty() {
        return vec![contour.clone()];
    }
    let (_seg_i, _t, pos, dist) = locate_point(contour, p);
    if dist > tol {
        return vec![contour.clone()];
    }
    let total = contour.length();
    if pos <= 1e-7 || pos >= total - 1e-7 {
        return vec![contour.clone()];
    }
    let first = sub_contour(contour, 0.0, pos);
    let second = sub_contour(contour, pos, total);
    let mut out = Vec::with_capacity(2);
    if !first.is_empty() {
        let mut c = Contour::new(first, false);
        c.layer = contour.layer;
        c.craft = contour.craft.clone();
        c.extra = contour.extra.clone();
        out.push(c);
    }
    if !second.is_empty() {
        let mut c = Contour::new(second, false);
        c.layer = contour.layer;
        c.craft = contour.craft.clone();
        c.extra = contour.extra.clone();
        out.push(c);
    }
    if out.is_empty() {
        vec![contour.clone()]
    } else {
        out
    }
}

pub fn trim_segment(seg: &Segment, cutters: &[Segment], pick: Point) -> Vec<Segment> {
    let mut ts = Vec::new();
    for c in cutters {
        for p in segment_segment(seg, c) {
            let t = seg_param(seg, p);
            if t > 1e-7 && t < 1.0 - 1e-7 {
                ts.push(t);
            }
        }
    }
    if ts.is_empty() {
        return vec![*seg];
    }
    ts.sort_by(|a, b| a.total_cmp(b));
    ts.dedup_by(|a, b| (*a - *b).abs() <= 1e-7);

    let tp = seg_param(seg, pick);
    let a = ts.iter().copied().rfind(|&x| x <= tp).unwrap_or(0.0);
    let b = ts.iter().copied().find(|&x| x > tp).unwrap_or(1.0);
    let mut out = Vec::new();
    if a > 1e-7 {
        out.push(sub_segment(seg, 0.0, a));
    }
    if b < 1.0 - 1e-7 {
        out.push(sub_segment(seg, b, 1.0));
    }
    out
}

fn beyond_distance(s: &Segment, at_end: bool, q: Point) -> Option<f64> {
    match s {
        Segment::Line(l) => {
            let (ux, uy) = unit(l.end.x - l.start.x, l.end.y - l.start.y)?;
            let d = if at_end {
                (q.x - l.end.x) * ux + (q.y - l.end.y) * uy
            } else {
                -((q.x - l.start.x) * ux + (q.y - l.start.y) * uy)
            };
            if d > 1e-9 { Some(d) } else { None }
        }
        Segment::Arc(a) => {
            let tip = if at_end { a.end } else { a.start };
            let a_tip = (tip.y - a.center.y).atan2(tip.x - a.center.x);
            let a_q = (q.y - a.center.y).atan2(q.x - a.center.x);
            let forward = if at_end { a.ccw } else { !a.ccw };
            let da = if forward {
                (a_q - a_tip).rem_euclid(TAU)
            } else {
                (a_tip - a_q).rem_euclid(TAU)
            };
            let free = TAU - a.sweep().abs();
            if da < 1e-9 || da > free - 1e-9 {
                None
            } else {
                Some(da * a.radius())
            }
        }
    }
}

pub fn extend_segment(seg: &Segment, targets: &[Segment], from_end: bool) -> Option<Segment> {
    let mut best: Option<(Point, f64)> = None;
    for t in targets {
        for q in curve_intersections(seg, t) {
            if seg_distance(t, q) > 1e-6 {
                continue;
            }
            if let Some(d) = beyond_distance(seg, from_end, q)
                && best.is_none_or(|(_, bd)| d < bd)
            {
                best = Some((q, d));
            }
        }
    }
    let (q, _) = best?;
    let extended = match seg {
        Segment::Line(l) => {
            if from_end {
                Segment::Line(Line::new(l.start, q))
            } else {
                Segment::Line(Line::new(q, l.end))
            }
        }
        Segment::Arc(a) => {
            if from_end {
                Segment::Arc(Arc::new(a.start, q, a.center, a.ccw))
            } else {
                Segment::Arc(Arc::new(q, a.end, a.center, a.ccw))
            }
        }
    };
    Some(extended)
}
