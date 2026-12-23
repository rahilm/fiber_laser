//! Head/nozzle collision detection against tipped parts and cut boundaries.

use crate::cam::leads::{lead_in, side_flag};
use crate::cam::ordering::build_tree;
use indexmap::IndexMap;
use rslaser_geom::{is_ccw, point_at, polyline, tangent_at};
use rslaser_model::{Document, Point, Segment};
use rstar::{AABB, RTree, RTreeObject};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CollisionIssue {
    pub part_index: usize,
    pub contour_index: usize,
    pub point: Point,
    pub reason: String,
}

#[derive(Clone, Copy)]
struct BoxItem {
    key: (usize, usize),
    env: AABB<[f64; 2]>,
}

impl RTreeObject for BoxItem {
    type Envelope = AABB<[f64; 2]>;

    fn envelope(&self) -> Self::Envelope {
        self.env
    }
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
            (p.x - (l.start.x + dx * t)).hypot(p.y - (l.start.y + dy * t))
        }
        Segment::Arc(a) => {
            let n = ((a.length() / 0.5).ceil() as usize).clamp(4, 64);
            (0..=n)
                .map(|k| p.dist_to(a.point_at((k as f64) / (n as f64))))
                .fold(f64::INFINITY, f64::min)
        }
    }
}

pub fn check_collisions(
    doc: &Document,
    order: &[(usize, usize)],
    clearance: f64,
) -> Vec<CollisionIssue> {
    let mut items = Vec::new();
    let mut by_key: IndexMap<(usize, usize), usize> = IndexMap::new();
    for (pi, part) in doc.parts.iter().enumerate() {
        for (ci, c) in part.contours.iter().enumerate() {
            if !c.segments.is_empty() {
                let idx = items.len();
                by_key.insert((pi, ci), idx);
                items.push((c.clone(), (pi, ci), part.craft.layer));
            }
        }
    }
    if items.is_empty() {
        return Vec::new();
    }
    let nodes = build_tree(&items);
    let tree_items: Vec<BoxItem> = nodes
        .iter()
        .map(|n| BoxItem {
            key: n.key,
            env: AABB::from_corners([n.bbox.0, n.bbox.1], [n.bbox.2, n.bbox.3]),
        })
        .collect();
    let rtree = RTree::bulk_load(tree_items);

    let seq: Vec<(usize, usize)> = if order.is_empty() {
        nodes.iter().map(|n| n.key).collect()
    } else {
        order.to_vec()
    };

    let mut issues = Vec::new();
    for &(pi, ci) in &seq {
        let Some(&idx) = by_key.get(&(pi, ci)) else {
            continue;
        };
        let node = &nodes[idx];
        let part = &doc.parts[pi];
        let craft = node.contour.craft.as_ref().unwrap_or(&part.craft);
        if craft.lead_in.kind == 0 || craft.lead_in.length < 0.01 {
            continue;
        }
        let total = node.contour.length();
        if total <= 1e-9 {
            continue;
        }
        let frac = craft.start_param.unwrap_or(0.0).rem_euclid(1.0);
        let start = point_at(&node.contour, frac * total);
        let tan = tangent_at(&node.contour, frac * total);
        let flag = side_flag(node.depth, is_ccw(&node.contour, 0.02), false);
        let segs = lead_in(start, tan, &craft.lead_in, flag);
        if segs.is_empty() {
            continue;
        }
        let lead_c = rslaser_model::Contour::new(segs, false);
        let pts = polyline(&lead_c, 0.05);
        let Some(&pierce_pt) = pts.first() else {
            continue;
        };
        let r = (craft.kerf_width.max(0.0) / 2.0) + clearance.max(0.0);
        let bb = rslaser_model::BBox::from_points(pts.iter().copied()).expand(r);
        let qenv = AABB::from_corners([bb.min.x, bb.min.y], [bb.max.x, bb.max.y]);

        for hit in rtree.locate_in_envelope_intersecting(qenv) {
            if hit.key == (pi, ci) {
                continue;
            }
            let other = &nodes[by_key[&hit.key]].contour;
            let collides = pts
                .iter()
                .any(|&pt| other.segments.iter().any(|s| seg_dist(pt, s) < r));
            if collides {
                issues.push(CollisionIssue {
                    part_index: pi,
                    contour_index: ci,
                    point: pierce_pt,
                    reason: format!(
                        "lead-in reaches part {} contour {}",
                        hit.key.0 + 1,
                        hit.key.1 + 1
                    ),
                });
                break;
            }
        }
    }
    issues
}
