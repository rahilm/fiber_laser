//! Object snapping (endpoint, midpoint, center, intersection, quadrant, grid).

use crate::cad::intersect::{is_full_circle, segment_segment};
use rslaser_model::{Document, Point, Segment};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SnapKind {
    Endpoint,
    Midpoint,
    Center,
    Intersection,
    Quadrant,
    Grid,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SnapTarget {
    pub kind: SnapKind,
    pub point: Point,
    pub distance: f64,
}

pub fn snap_point(
    doc: &Document,
    cursor: Point,
    radius: f64,
    grid_step: Option<f64>,
    enabled: &[SnapKind],
) -> Option<SnapTarget> {
    let has = |k: SnapKind| enabled.contains(&k);
    let mut best: Option<SnapTarget> = None;
    let mut consider = |kind: SnapKind, point: Point| {
        if !has(kind) {
            return;
        }
        let d = cursor.dist_to(point);
        if d <= radius && best.is_none_or(|b| d < b.distance) {
            best = Some(SnapTarget {
                kind,
                point,
                distance: d,
            });
        }
    };

    let want_int = has(SnapKind::Intersection);
    let mut all_segs: Vec<Segment> = Vec::new();

    for part in &doc.parts {
        for c in &part.contours {
            for s in &c.segments {
                match s {
                    Segment::Line(l) => {
                        consider(SnapKind::Endpoint, l.start);
                        consider(SnapKind::Endpoint, l.end);
                        if l.length() > 1e-9 {
                            consider(
                                SnapKind::Midpoint,
                                Point::new(
                                    0.5 * (l.start.x + l.end.x),
                                    0.5 * (l.start.y + l.end.y),
                                ),
                            );
                        }
                    }
                    Segment::Arc(a) => {
                        consider(SnapKind::Center, a.center);
                        if is_full_circle(a) {
                            let r = a.radius();
                            consider(SnapKind::Quadrant, Point::new(a.center.x + r, a.center.y));
                            consider(SnapKind::Quadrant, Point::new(a.center.x, a.center.y + r));
                            consider(SnapKind::Quadrant, Point::new(a.center.x - r, a.center.y));
                            consider(SnapKind::Quadrant, Point::new(a.center.x, a.center.y - r));
                        } else {
                            consider(SnapKind::Endpoint, a.start);
                            consider(SnapKind::Endpoint, a.end);
                            consider(SnapKind::Midpoint, a.point_at(0.5));
                        }
                    }
                }
                if want_int {
                    all_segs.push(*s);
                }
            }
        }
    }

    if want_int {
        for i in 0..all_segs.len() {
            for j in (i + 1)..all_segs.len() {
                for p in segment_segment(&all_segs[i], &all_segs[j]) {
                    consider(SnapKind::Intersection, p);
                }
            }
        }
    }

    if let Some(step) = grid_step
        && step > 0.0
        && has(SnapKind::Grid)
    {
        let gx = (cursor.x / step).round_ties_even() * step;
        let gy = (cursor.y / step).round_ties_even() * step;
        consider(SnapKind::Grid, Point::new(gx, gy));
    }

    best
}
