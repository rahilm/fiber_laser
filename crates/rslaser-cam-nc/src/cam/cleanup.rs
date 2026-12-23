//! Geometry cleanup (duplicate removal, tiny-segment pruning, open-contour chaining).

use rslaser_geom::{contour_bbox, seg_tangent};
use rslaser_model::{Arc, BBox, Contour, Document, Line, Part, Point, Segment};
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CleanupParams {
    pub dup_tol: f64,
    pub tiny_len: f64,
    pub close_tol: f64,
    pub remove_zero_area: bool,
}

impl Default for CleanupParams {
    fn default() -> Self {
        Self {
            dup_tol: 0.01,
            tiny_len: 0.05,
            close_tol: 0.02,
            remove_zero_area: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CleanupReport {
    pub removed_duplicates: usize,
    pub removed_tiny: usize,
    pub closed_contours: usize,
}

fn seg_dist(p: Point, s: &Segment) -> f64 {
    match s {
        Segment::Line(l) => {
            let dx = l.end.x - l.start.x;
            let dy = l.end.y - l.start.y;
            let l2 = dx * dx + dy * dy;
            let t = if l2 <= 0.0 {
                0.0
            } else {
                (((p.x - l.start.x) * dx + (p.y - l.start.y) * dy) / l2).clamp(0.0, 1.0)
            };
            (p.x - (l.start.x + t * dx)).hypot(p.y - (l.start.y + t * dy))
        }
        Segment::Arc(a) => {
            let r = a.radius();
            let ang = (p.y - a.center.y).atan2(p.x - a.center.x);
            let a0 = a.start_angle();
            let sw = a.sweep();
            let d = if sw > 0.0 {
                (ang - a0).rem_euclid(2.0 * PI)
            } else {
                (a0 - ang).rem_euclid(2.0 * PI)
            };
            if d <= sw.abs() + 1e-12 {
                (p.dist_to(a.center) - r).abs()
            } else {
                p.dist_to(a.start).min(p.dist_to(a.end))
            }
        }
    }
}

fn contour_dist(p: Point, c: &Contour) -> f64 {
    c.segments
        .iter()
        .map(|s| seg_dist(p, s))
        .fold(f64::INFINITY, f64::min)
}

fn samples(c: &Contour, gate: f64) -> Vec<Point> {
    let pts = c.points(gate.min(0.05));
    let Some(&first) = pts.first() else {
        return Vec::new();
    };
    let mut keep = vec![first];
    let step = 5.0 * gate;
    for &q in &pts[1..] {
        let prev = *keep.last().unwrap();
        if (q.x - prev.x).abs() >= step || (q.y - prev.y).abs() >= step {
            keep.push(q);
        }
    }
    if let Some(&last) = pts.last()
        && keep.last().unwrap().dist_to(last) > 1e-9
    {
        keep.push(last);
    }
    for s in &c.segments {
        keep.push(s.point_at(0.5));
    }
    keep
}

fn near_sq(a: Point, b: Point, tol: f64) -> bool {
    (a.x - b.x).abs() <= tol && (a.y - b.y).abs() <= tol
}

fn with_start(s: Segment, p: Point) -> Segment {
    match s {
        Segment::Line(l) => Segment::Line(Line::new(p, l.end)),
        Segment::Arc(a) => Segment::Arc(Arc::new(p, a.end, a.center, a.ccw)),
    }
}

fn with_end(s: Segment, p: Point) -> Segment {
    match s {
        Segment::Line(l) => Segment::Line(Line::new(l.start, p)),
        Segment::Arc(a) => Segment::Arc(Arc::new(a.start, p, a.center, a.ccw)),
    }
}

fn merge_connected(items: Vec<Contour>, tol: f64) -> (Vec<Contour>, usize) {
    let mut closed = Vec::new();
    let mut pool: Vec<Vec<Segment>> = Vec::new();
    for c in items {
        if c.segments.is_empty() {
            continue;
        }
        if c.closed {
            closed.push(c);
        } else {
            pool.push(c.segments);
        }
    }
    let mut used = vec![false; pool.len()];
    let mut out = closed;
    let mut closed_now = 0usize;

    for i in 0..pool.len() {
        if used[i] {
            continue;
        }
        used[i] = true;
        let mut chain = pool[i].clone();

        while !near_sq(chain.last().unwrap().end(), chain[0].start(), tol)
            || (chain.len() == 1 && chain[0].is_line())
        {
            let pt = chain.last().unwrap().end();
            let tan = seg_tangent(chain.last().unwrap(), 1.0);
            let mut best: Option<(usize, bool, f64)> = None;
            for (k, p) in pool.iter().enumerate() {
                if used[k] {
                    continue;
                }
                let rev = if near_sq(p[0].start(), pt, tol) {
                    false
                } else if near_sq(p.last().unwrap().end(), pt, tol) {
                    true
                } else {
                    continue;
                };
                let t = if !rev {
                    seg_tangent(&p[0], 0.0)
                } else {
                    let te = seg_tangent(p.last().unwrap(), 1.0);
                    Point::new(-te.x, -te.y)
                };
                let score = -(t.x * tan.x + t.y * tan.y);
                if best.is_none_or(|b| score < b.2) {
                    best = Some((k, rev, score));
                }
            }
            let Some((k, rev, _)) = best else {
                break;
            };
            used[k] = true;
            let mut segs: Vec<Segment> = if rev {
                pool[k].iter().rev().map(Segment::reversed).collect()
            } else {
                pool[k].clone()
            };
            segs[0] = with_start(segs[0], pt);
            chain.extend(segs);
        }

        let is_closed = (chain.len() > 1 || chain[0].is_arc())
            && near_sq(chain.last().unwrap().end(), chain[0].start(), tol);
        if is_closed {
            let start = chain[0].start();
            let last_idx = chain.len() - 1;
            chain[last_idx] = with_end(chain[last_idx], start);
            closed_now += 1;
        }
        out.push(Contour::new(chain, is_closed));
    }

    (out, closed_now)
}

pub fn cleanup_document(doc: &mut Document, params: &CleanupParams) -> CleanupReport {
    let mut report = CleanupReport::default();
    if doc.parts.is_empty() {
        return report;
    }

    // Step 1: prune tiny segments per contour, preserving part ownership.
    let mut per_part: Vec<(usize, Vec<Contour>)> = Vec::with_capacity(doc.parts.len());
    for (pi, p) in doc.parts.iter().enumerate() {
        let mut cs = Vec::with_capacity(p.contours.len());
        for c in &p.contours {
            let orig_len = c.segments.len();
            let kept: Vec<Segment> = c
                .segments
                .iter()
                .copied()
                .filter(|s| s.length() >= params.tiny_len)
                .collect();
            report.removed_tiny += orig_len - kept.len();
            if !kept.is_empty() {
                let mut nc = Contour::new(kept, c.closed);
                nc.layer = c.layer;
                nc.craft = c.craft.clone();
                nc.extra = c.extra.clone();
                cs.push(nc);
            }
        }
        if !cs.is_empty() || p.raster.is_some() {
            per_part.push((pi, cs));
        }
    }

    // Step 2: remove duplicates globally while keeping surviving contours in their owning part.
    let mut flat: Vec<(usize, Contour)> = Vec::new();
    for (slot, (_, cs)) in per_part.iter().enumerate() {
        for c in cs {
            flat.push((slot, c.clone()));
        }
    }
    let n = flat.len();
    let mut alive = vec![true; n];
    let boxes: Vec<BBox> = flat.iter().map(|(_, c)| contour_bbox(c)).collect();
    let lens: Vec<f64> = flat.iter().map(|(_, c)| c.length()).collect();
    let gate = params.dup_tol;
    for i in (0..n).rev() {
        let bi = boxes[i];
        let mut samp: Option<Vec<Point>> = None;
        for j in (0..n).rev() {
            if j == i || !alive[j] {
                continue;
            }
            if flat[i].1.closed && (lens[i] - lens[j]).abs() > 10.0 * gate {
                continue;
            }
            let bj = boxes[j];
            if bj.min.x > bi.max.x + gate
                || bj.max.x < bi.min.x - gate
                || bj.min.y > bi.max.y + gate
                || bj.max.y < bi.min.y - gate
            {
                continue;
            }
            if flat[i].1.closed != flat[j].1.closed {
                continue;
            }
            if lens[i] > lens[j] + 10.0 * gate {
                continue;
            }
            let pts = samp.get_or_insert_with(|| samples(&flat[i].1, gate));
            if pts.iter().all(|&p| contour_dist(p, &flat[j].1) <= gate) {
                alive[i] = false;
                report.removed_duplicates += 1;
                break;
            }
        }
    }

    let mut survivors: Vec<Vec<Contour>> = vec![Vec::new(); per_part.len()];
    for ((slot, c), ok) in flat.into_iter().zip(alive) {
        if ok {
            survivors[slot].push(c);
        }
    }

    // Step 3: chain open contours & optionally remove zero-area closed contours per part.
    let mut new_parts: Vec<Part> = Vec::with_capacity(per_part.len());
    for (slot, (pi, _)) in per_part.into_iter().enumerate() {
        let has_raster = doc.parts[pi].raster.is_some();
        if survivors[slot].is_empty() && !has_raster {
            continue;
        }
        let (mut joined, closed_now) = if survivors[slot].is_empty() {
            (Vec::new(), 0)
        } else {
            merge_connected(std::mem::take(&mut survivors[slot]), params.close_tol)
        };
        report.closed_contours += closed_now;
        if params.remove_zero_area {
            let before = joined.len();
            joined.retain(|c| {
                if !c.closed {
                    return true;
                }
                let bb = contour_bbox(c);
                bb.width() >= params.tiny_len || bb.height() >= params.tiny_len
            });
            report.removed_tiny += before - joined.len();
        }
        if !joined.is_empty() || has_raster {
            let mut part = doc.parts[pi].clone();
            part.contours = joined;
            new_parts.push(part);
        }
    }

    doc.parts = new_parts;
    doc.extra.shift_remove("order");
    report
}
