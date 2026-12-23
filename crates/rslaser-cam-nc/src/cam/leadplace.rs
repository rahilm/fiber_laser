//! Collision-free lead placement along contours.

use crate::cam::leads::{lead_in, side_flag};
use crate::cam::ordering::build_tree;
use rslaser_geom::{is_ccw, point_at, polyline, seg_tangent, tangent_at};
use rslaser_model::{Contour, Document, LeadParams, Point, Segment, py312_fsum};
use rstar::{AABB, RTree, RTreeObject};

#[derive(Clone, Copy)]
struct SegBox {
    idx: usize,
    env: AABB<[f64; 2]>,
}

impl RTreeObject for SegBox {
    type Envelope = AABB<[f64; 2]>;

    fn envelope(&self) -> Self::Envelope {
        self.env
    }
}

fn seg_dist_pt(p: Point, s: &Segment) -> f64 {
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

fn lead_clear(
    lead_segs: &[Segment],
    obstacles: &[Contour],
    rtree: &RTree<SegBox>,
    margin: f64,
) -> bool {
    if lead_segs.is_empty() {
        return true;
    }
    let lead_contour = Contour::new(lead_segs.to_vec(), false);
    let pts = polyline(&lead_contour, 0.05);
    if pts.is_empty() {
        return true;
    }
    let bb = rslaser_model::BBox::from_points(pts.iter().copied()).expand(margin.max(0.01));
    let qenv = AABB::from_corners([bb.min.x, bb.min.y], [bb.max.x, bb.max.y]);
    let nearby: Vec<usize> = rtree
        .locate_in_envelope_intersecting(qenv)
        .map(|it| it.idx)
        .collect();
    if nearby.is_empty() {
        return true;
    }
    let tol = margin.max(1e-3);
    for &oi in &nearby {
        let obs = &obstacles[oi];
        for &p in &pts {
            for s in &obs.segments {
                if seg_dist_pt(p, s) < tol {
                    return false;
                }
            }
        }
    }
    true
}

fn candidate_params(contour: &Contour, edge_margin: f64) -> Vec<f64> {
    if !contour.closed || contour.segments.is_empty() {
        return Vec::new();
    }
    let lens: Vec<f64> = contour.segments.iter().map(Segment::length).collect();
    let total = py312_fsum(lens.iter().copied());
    if total <= 1e-9 {
        return Vec::new();
    }
    let mut cum = Vec::with_capacity(lens.len() + 1);
    cum.push(0.0);
    for &l in &lens {
        cum.push(cum.last().unwrap() + l);
    }

    let n = contour.segments.len();
    let sharp_turn = (80.0_f64).to_radians();
    let mut corners: Vec<(f64, f64)> = Vec::new();
    let mut straights: Vec<(f64, f64)> = Vec::new();

    for i in 0..n {
        let prev = &contour.segments[(i + n - 1) % n];
        let cur = &contour.segments[i];
        if n > 1 && lens[(i + n - 1) % n] >= 5.0 && lens[i] >= 5.0 {
            let t0 = seg_tangent(prev, 1.0);
            let t1 = seg_tangent(cur, 0.0);
            let turn = (t0.x * t1.y - t0.y * t1.x)
                .atan2(t0.x * t1.x + t0.y * t1.y)
                .abs();
            if turn >= sharp_turn - 1e-9 && turn > 1.0_f64.to_radians() {
                corners.push((
                    (cum[i] / total).rem_euclid(1.0),
                    -lens[(i + n - 1) % n].min(lens[i]),
                ));
            }
        }
        if cur.is_line() && lens[i] >= (2.0 * edge_margin + 1e-6).max(5.0) {
            let d = (0.5 * lens[i]).clamp(edge_margin, lens[i] - edge_margin);
            straights.push((((cum[i] + d) / total).rem_euclid(1.0), -lens[i]));
        }
    }

    corners.sort_by(|a, b| a.1.total_cmp(&b.1));
    straights.sort_by(|a, b| a.1.total_cmp(&b.1));

    let mut out = Vec::with_capacity(corners.len() + straights.len() + 8);
    let push_unique = |vec: &mut Vec<f64>, f: f64| {
        if !vec
            .iter()
            .any(|&s| (f - s).abs() < 1e-6 || ((f - s).abs() - 1.0).abs() < 1e-6)
        {
            vec.push(f);
        }
    };
    for (f, _) in corners {
        push_unique(&mut out, f);
    }
    for (f, _) in straights {
        push_unique(&mut out, f);
    }
    for k in 0..8 {
        push_unique(&mut out, (k as f64) / 8.0);
    }
    out
}

pub fn best_lead_param(
    contour: &Contour,
    obstacles: &[Contour],
    params: &LeadParams,
) -> Option<f64> {
    if !contour.closed || contour.segments.is_empty() {
        return None;
    }
    let total = contour.length();
    if total <= 1e-9 {
        return None;
    }
    let cands = candidate_params(contour, 2.0);
    if cands.is_empty() {
        return None;
    }
    if obstacles.is_empty() || params.kind == 0 || params.length < 0.01 {
        return Some(cands[0]);
    }
    let tree_items: Vec<SegBox> = obstacles
        .iter()
        .enumerate()
        .filter(|(_, o)| !o.segments.is_empty())
        .map(|(i, o)| {
            let bb = o.bbox(0.05);
            SegBox {
                idx: i,
                env: AABB::from_corners([bb.min.x, bb.min.y], [bb.max.x, bb.max.y]),
            }
        })
        .collect();
    let rtree = RTree::bulk_load(tree_items);
    let flag = side_flag(1, is_ccw(contour, 0.02), false);

    for &f in &cands {
        let p = point_at(contour, f * total);
        let t = tangent_at(contour, f * total);
        let segs = lead_in(p, t, params, flag);
        if lead_clear(&segs, obstacles, &rtree, 0.5) {
            return Some(f);
        }
    }
    Some(cands[0])
}

pub fn place_leads(doc: &mut Document, params: &LeadParams, margin: f64) -> usize {
    let mut items = Vec::new();
    for (pi, part) in doc.parts.iter().enumerate() {
        for (ci, c) in part.contours.iter().enumerate() {
            if !c.segments.is_empty() {
                items.push((c.clone(), (pi, ci), part.craft.layer));
            }
        }
    }
    if items.is_empty() {
        return 0;
    }
    let nodes = build_tree(&items);
    let all_contours: Vec<Contour> = items.iter().map(|(c, _, _)| c.clone()).collect();
    let tree_items: Vec<SegBox> = all_contours
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let bb = c.bbox(0.05);
            SegBox {
                idx: i,
                env: AABB::from_corners([bb.min.x, bb.min.y], [bb.max.x, bb.max.y]),
            }
        })
        .collect();
    let rtree = RTree::bulk_load(tree_items);

    let mut changed = 0usize;
    for (idx, node) in nodes.iter().enumerate() {
        if !node.contour.closed || node.contour.segments.is_empty() {
            continue;
        }
        let (pi, ci) = node.key;
        let total = node.contour.length();
        if total <= 1e-9 {
            continue;
        }
        let cands = candidate_params(&node.contour, 2.0);
        let flag = side_flag(node.depth, is_ccw(&node.contour, 0.02), false);
        let mut chosen = cands.first().copied();

        if params.kind != 0 && params.length >= 0.01 {
            for &f in &cands {
                let p = point_at(&node.contour, f * total);
                let t = tangent_at(&node.contour, f * total);
                let segs = lead_in(p, t, params, flag);
                let lead_c = Contour::new(segs.clone(), false);
                let pts = polyline(&lead_c, 0.05);
                if pts.is_empty() {
                    chosen = Some(f);
                    break;
                }
                let bb =
                    rslaser_model::BBox::from_points(pts.iter().copied()).expand(margin.max(0.01));
                let qenv = AABB::from_corners([bb.min.x, bb.min.y], [bb.max.x, bb.max.y]);
                let mut ok = true;
                for item in rtree.locate_in_envelope_intersecting(qenv) {
                    if item.idx == idx {
                        continue;
                    }
                    let obs = &all_contours[item.idx];
                    for &pt in &pts {
                        if obs
                            .segments
                            .iter()
                            .any(|s| seg_dist_pt(pt, s) < margin.max(1e-3))
                        {
                            ok = false;
                            break;
                        }
                    }
                    if !ok {
                        break;
                    }
                }
                if ok {
                    chosen = Some(f);
                    break;
                }
            }
        }

        if let Some(f) = chosen {
            let part = &mut doc.parts[pi];
            let craft = if part.contours.len() <= 1 {
                &mut part.craft
            } else {
                let fallback = part.craft.clone();
                part.contours[ci].craft.get_or_insert(fallback)
            };
            let unchanged = craft.start_param.is_some_and(|old| (old - f).abs() < 1e-9);
            if !unchanged {
                craft.start_param = Some(f);
                changed += 1;
            }
        }
    }
    changed
}
