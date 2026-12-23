//! Lead-in collision detection and automatic repair (`rslaser/cam/collision.py`).

use crate::cam::leadplace::{
    LeadRules, candidates, dense_lead_points, lead_bbox, lead_min_dist_to_contour, seg_seg_dist,
};
use crate::cam::leads::{lead_in, side_flag};
use crate::cam::ordering::build_tree;
use crate::dynval::DynVal;
use indexmap::IndexMap;
use rslaser_geom::{is_ccw, point_at, point_in_polygon, polyline, tangent_at};
use rslaser_model::{Contour, Craft, Document, Point, Segment};
use rstar::{AABB, RTree, RTreeObject};
use serde::{Deserialize, Serialize};

const OWN_TRIM_MM: f64 = 0.05;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CollisionIssue {
    pub part_index: usize,
    pub contour_index: usize,
    pub point: Point,
    pub reason: String,
}

/// Parameters for [`analyse`] and [`fix_lead_collisions`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LeadCheckParams {
    /// Fallback beam width (mm) when a contour craft has `kerf_width <= 0`.
    pub kerf: f64,
    /// Minimum clearance (mm) kept between lead kerf and neighboring contours.
    pub clearance: f64,
    /// Minimum clearance (mm) kept between pierce point and sheet boundary.
    pub edge_clearance: f64,
    /// Minimum allowed shortened lead length (mm); shorter leads are flagged instead.
    pub min_length: f64,
    pub move_start: bool,
    pub shorten: bool,
    pub max_candidates: usize,
    pub rules: LeadRules,
}

impl Default for LeadCheckParams {
    fn default() -> Self {
        Self {
            kerf: 0.2,
            clearance: 0.5,
            edge_clearance: 2.0,
            min_length: 0.5,
            move_start: true,
            shorten: true,
            max_candidates: 24,
            rules: LeadRules::default(),
        }
    }
}

/// Detailed collision issue (`"contour" | "own" | "edge"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LeadIssue {
    pub key: (usize, usize),
    pub kind: String,
    pub point: Point,
    pub other: Option<(usize, usize)>,
}

impl LeadIssue {
    pub fn message(&self) -> String {
        let (pi, ci) = self.key;
        let where_s = format!("part {} contour {}", pi + 1, ci + 1);
        match self.kind.as_str() {
            "own" => format!("{where_s}: the lead-in crosses its own contour"),
            "edge" => format!("{where_s}: the lead-in pierces at the sheet edge"),
            _ => match self.other {
                Some((opi, oci)) => format!(
                    "{where_s}: the lead-in reaches part {} contour {}",
                    opi + 1,
                    oci + 1
                ),
                None => format!("{where_s}: the lead-in reaches another contour"),
            },
        }
    }
}

/// One applied repair action (`"moved" | "shortened" | "flagged"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LeadFix {
    pub key: (usize, usize),
    pub action: String,
    pub before: f64,
    pub after: f64,
}

/// Summary of [`fix_lead_collisions`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct FixReport {
    pub found: Vec<LeadIssue>,
    pub fixes: Vec<LeadFix>,
    pub remaining: Vec<LeadIssue>,
}

impl FixReport {
    pub fn count(&self, action: &str) -> usize {
        self.fixes.iter().filter(|f| f.action == action).count()
    }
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

fn sheet_of(doc: &Document, sheet: Option<[f64; 4]>) -> Option<[f64; 4]> {
    if let Some(s) = sheet {
        return Some(s);
    }
    let val = doc
        .extra
        .get("sheet_bounds")
        .and_then(DynVal::from_serialize)?;
    let arr = val.as_seq()?;
    if arr.len() != 4 {
        return None;
    }
    Some([
        arr[0].as_f64()?,
        arr[1].as_f64()?,
        arr[2].as_f64()?,
        arr[3].as_f64()?,
    ])
}

fn effective_kerf(craft: &Craft, params: &LeadCheckParams) -> f64 {
    if craft.kerf_width > 0.0 {
        craft.kerf_width
    } else {
        params.kerf
    }
}

fn trim_end_segs(segs: &[Segment], trim_len: f64) -> Vec<Segment> {
    if trim_len <= 0.0 || segs.is_empty() {
        return segs.to_vec();
    }
    let mut rem = trim_len;
    let mut rev: Vec<Segment> = Vec::new();
    for seg in segs.iter().rev() {
        let len = seg.length();
        if rem >= len {
            rem -= len;
            continue;
        }
        if rem > 0.0 && len > 0.0 {
            let u1 = ((len - rem) / len).clamp(0.0, 1.0);
            if u1 > 1e-6 {
                rev.push(rslaser_geom::sub_seg(seg, 0.0, u1));
            }
            rem = 0.0;
        } else {
            rev.push(*seg);
        }
    }
    rev.reverse();
    rev
}

fn lead_segs_for(contour: &Contour, depth: usize, craft: &Craft) -> Vec<Segment> {
    if craft.lead_in.kind == 0 || craft.lead_in.length < 0.01 {
        return Vec::new();
    }
    let total = contour.length();
    if total <= 1e-9 {
        return Vec::new();
    }
    let frac = craft.start_param.unwrap_or(0.0).rem_euclid(1.0);
    let start = point_at(contour, frac * total);
    let tan = tangent_at(contour, frac * total);
    let flag = side_flag(depth, is_ccw(contour, 0.02), false);
    lead_in(start, tan, &craft.lead_in, flag)
}

fn lead_conflicts_for(
    key: (usize, usize),
    contour: &Contour,
    own_poly: &[Point],
    is_hole: bool,
    craft: &Craft,
    lead_segs: &[Segment],
    nodes: &[crate::cam::ordering::Node],
    by_key: &IndexMap<(usize, usize), usize>,
    rtree: &RTree<BoxItem>,
    sheet: Option<[f64; 4]>,
    params: &LeadCheckParams,
    first_only: bool,
) -> Vec<LeadIssue> {
    if lead_segs.is_empty() {
        return Vec::new();
    }
    let pts = dense_lead_points(lead_segs, 0.25);
    let Some(&pierce_pt) = pts.first() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let r = (effective_kerf(craft, params).max(0.0) / 2.0) + params.clearance.max(0.0);
    let bb = lead_bbox(lead_segs).expand(r);
    let qenv = AABB::from_corners([bb.min.x, bb.min.y], [bb.max.x, bb.max.y]);

    for hit in rtree.locate_in_envelope_intersecting(qenv) {
        if hit.key == key {
            continue;
        }
        let other = &nodes[by_key[&hit.key]].contour;
        if lead_min_dist_to_contour(lead_segs, other) < r {
            out.push(LeadIssue {
                key,
                kind: "contour".to_string(),
                point: pierce_pt,
                other: Some(hit.key),
            });
            if first_only {
                return out;
            }
            break;
        }
    }

    let trimmed = trim_end_segs(lead_segs, OWN_TRIM_MM);
    let crosses_own = !trimmed.is_empty() && lead_min_dist_to_contour(&trimmed, contour) <= 1e-6;
    let wrong_side =
        contour.closed && own_poly.len() >= 3 && point_in_polygon(pierce_pt, own_poly) != is_hole;
    if crosses_own || wrong_side {
        out.push(LeadIssue {
            key,
            kind: "own".to_string(),
            point: pierce_pt,
            other: None,
        });
        if first_only {
            return out;
        }
    }

    if let Some([x0, y0, x1, y1]) = sheet {
        let e = params.edge_clearance.max(0.0);
        let pierce_bad = pierce_pt.x < x0 + e
            || pierce_pt.x > x1 - e
            || pierce_pt.y < y0 + e
            || pierce_pt.y > y1 - e;
        let lead_out = pts
            .iter()
            .any(|p| p.x < x0 - 1e-9 || p.x > x1 + 1e-9 || p.y < y0 - 1e-9 || p.y > y1 + 1e-9);
        if pierce_bad || lead_out {
            out.push(LeadIssue {
                key,
                kind: "edge".to_string(),
                point: pierce_pt,
                other: None,
            });
        }
    }

    out
}

fn first_conflict_dist(
    key: (usize, usize),
    contour: &Contour,
    own_poly: &[Point],
    is_hole: bool,
    craft: &Craft,
    lead_segs: &[Segment],
    nodes: &[crate::cam::ordering::Node],
    by_key: &IndexMap<(usize, usize), usize>,
    rtree: &RTree<BoxItem>,
    sheet: Option<[f64; 4]>,
    params: &LeadCheckParams,
) -> (f64, &'static str) {
    let r = (effective_kerf(craft, params).max(0.0) / 2.0) + params.clearance.max(0.0);
    let bb = lead_bbox(lead_segs).expand(r);
    let qenv = AABB::from_corners([bb.min.x, bb.min.y], [bb.max.x, bb.max.y]);
    let near: Vec<&Contour> = rtree
        .locate_in_envelope_intersecting(qenv)
        .filter(|h| h.key != key)
        .map(|h| &nodes[by_key[&h.key]].contour)
        .collect();

    // Walk outward from the contour start (reverse of lead-in travel order).
    let pts: Vec<Point> = dense_lead_points(lead_segs, 0.05)
        .into_iter()
        .rev()
        .collect();
    let mut acc = 0.0;
    for w in pts.windows(2) {
        let a = w[0];
        let b = w[1];
        let d = a.dist_to(b);
        let m = ((d / 0.05).ceil() as usize).max(1);
        for j in 1..=m {
            let u = j as f64 / m as f64;
            let q = Point::new(a.x + (b.x - a.x) * u, a.y + (b.y - a.y) * u);
            let s = acc + d * u;
            let probe = Segment::Line(rslaser_model::Line::new(q, q));
            if near
                .iter()
                .any(|other| other.segments.iter().any(|os| seg_seg_dist(&probe, os) < r))
            {
                return (s, "contour");
            }
            if s > OWN_TRIM_MM {
                let hits_own = contour
                    .segments
                    .iter()
                    .any(|os| seg_seg_dist(&probe, os) < 1e-3);
                let wrong = contour.closed
                    && own_poly.len() >= 3
                    && point_in_polygon(q, own_poly) != is_hole;
                if hits_own || wrong {
                    return (s, "own");
                }
            }
            if let Some([x0, y0, x1, y1]) = sheet {
                let e = params.edge_clearance.max(0.0);
                if q.x < x0 + e || q.x > x1 - e || q.y < y0 + e || q.y > y1 - e {
                    return (s, "edge");
                }
            }
        }
        acc += d;
    }
    (acc, "")
}

fn kind_rank(kind: &str) -> usize {
    match kind {
        "contour" => 0,
        "own" => 1,
        "edge" => 2,
        _ => 3,
    }
}

fn mutate_craft<F: FnOnce(&mut Craft)>(doc: &mut Document, key: (usize, usize), f: F) {
    let (pi, ci) = key;
    let part = &mut doc.parts[pi];
    if part.contours.len() <= 1 {
        f(&mut part.craft);
    } else {
        let fallback = part.craft.clone();
        let cr = part.contours[ci].craft.get_or_insert(fallback);
        f(cr);
    }
}

/// Detect lead-in collisions against neighboring contours (exact segment-to-segment distance
/// with kerf/2 + clearance).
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
        let segs = lead_segs_for(&node.contour, node.depth, craft);
        if segs.is_empty() {
            continue;
        }
        let pts = dense_lead_points(&segs, 0.25);
        let Some(&pierce_pt) = pts.first() else {
            continue;
        };
        let r = (craft.kerf_width.max(0.0) / 2.0) + clearance.max(0.0);
        let bb = lead_bbox(&segs).expand(r);
        let qenv = AABB::from_corners([bb.min.x, bb.min.y], [bb.max.x, bb.max.y]);

        for hit in rtree.locate_in_envelope_intersecting(qenv) {
            if hit.key == (pi, ci) {
                continue;
            }
            let other = &nodes[by_key[&hit.key]].contour;
            if lead_min_dist_to_contour(&segs, other) < r {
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

/// Alias for [`check_collisions`] matching the Cutting Strategy API naming.
pub fn check_lead_collisions(
    doc: &Document,
    order: &[(usize, usize)],
    clearance: f64,
) -> Vec<CollisionIssue> {
    check_collisions(doc, order, clearance)
}

/// Full Python-parity lead-in collision analysis (`"contour"`, `"own"`, `"edge"`).
pub fn analyse(
    doc: &Document,
    sheet: Option<[f64; 4]>,
    params: &LeadCheckParams,
) -> Vec<LeadIssue> {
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
    let sh = sheet_of(doc, sheet);

    let mut out = Vec::new();
    for node in &nodes {
        let (pi, _) = node.key;
        let craft = node.contour.craft.as_ref().unwrap_or(&doc.parts[pi].craft);
        let segs = lead_segs_for(&node.contour, node.depth, craft);
        if segs.is_empty() {
            continue;
        }
        let own_poly = polyline(&node.contour, 0.1);
        let is_hole = (node.depth & 1) == 0;
        out.extend(lead_conflicts_for(
            node.key,
            &node.contour,
            &own_poly,
            is_hole,
            craft,
            &segs,
            &nodes,
            &by_key,
            &rtree,
            sh,
            params,
            false,
        ));
    }
    out.sort_by(|a, b| {
        a.key
            .cmp(&b.key)
            .then_with(|| kind_rank(&a.kind).cmp(&kind_rank(&b.kind)))
    });
    out
}

/// Repair every colliding lead-in in place:
/// 1. move start along [`candidates`] to the first clear position;
/// 2. else shorten the lead-in (down to `params.min_length`);
/// 3. else flag `Craft.lead_error = true`.
pub fn fix_lead_collisions(
    doc: &mut Document,
    params: &LeadCheckParams,
    sheet: Option<[f64; 4]>,
) -> FixReport {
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
        return FixReport::default();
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
    let sh = sheet_of(doc, sheet);

    let mut rep = FixReport::default();
    for node in &nodes {
        let (pi, _) = node.key;
        let craft = node
            .contour
            .craft
            .as_ref()
            .unwrap_or(&doc.parts[pi].craft)
            .clone();
        let segs = lead_segs_for(&node.contour, node.depth, &craft);
        if segs.is_empty() {
            continue;
        }
        let own_poly = polyline(&node.contour, 0.1);
        let is_hole = (node.depth & 1) == 0;
        let found = lead_conflicts_for(
            node.key,
            &node.contour,
            &own_poly,
            is_hole,
            &craft,
            &segs,
            &nodes,
            &by_key,
            &rtree,
            sh,
            params,
            false,
        );
        if found.is_empty() {
            continue;
        }
        rep.found.extend(found);
        let before_start = craft.start_param.unwrap_or(0.0);
        let mut done = false;

        if params.move_start && node.contour.closed {
            let max_cands = params.max_candidates.max(1);
            for cand in candidates(&node.contour, &params.rules)
                .into_iter()
                .take(max_cands)
            {
                let mut trial = craft.clone();
                trial.start_param = Some(cand.frac);
                let tp = lead_segs_for(&node.contour, node.depth, &trial);
                if !tp.is_empty()
                    && lead_conflicts_for(
                        node.key,
                        &node.contour,
                        &own_poly,
                        is_hole,
                        &trial,
                        &tp,
                        &nodes,
                        &by_key,
                        &rtree,
                        sh,
                        params,
                        true,
                    )
                    .is_empty()
                {
                    mutate_craft(doc, node.key, |cr| {
                        cr.start_param = Some(cand.frac);
                        cr.lead_error = false;
                    });
                    rep.fixes.push(LeadFix {
                        key: node.key,
                        action: "moved".to_string(),
                        before: before_start,
                        after: cand.frac,
                    });
                    done = true;
                    break;
                }
            }
        }

        if !done && params.shorten {
            let len0 = craft.lead_in.length;
            let (d, kind) = first_conflict_dist(
                node.key,
                &node.contour,
                &own_poly,
                is_hole,
                &craft,
                &segs,
                &nodes,
                &by_key,
                &rtree,
                sh,
                params,
            );
            let factor = if kind == "own" || craft.lead_in.kind == 1 {
                1.0
            } else {
                0.7
            };
            let mut new_len = len0.min(d * factor);
            for _ in 0..8 {
                if new_len < params.min_length {
                    break;
                }
                let mut trial = craft.clone();
                trial.lead_in.length = new_len;
                let tp = lead_segs_for(&node.contour, node.depth, &trial);
                if !tp.is_empty()
                    && lead_conflicts_for(
                        node.key,
                        &node.contour,
                        &own_poly,
                        is_hole,
                        &trial,
                        &tp,
                        &nodes,
                        &by_key,
                        &rtree,
                        sh,
                        params,
                        true,
                    )
                    .is_empty()
                {
                    mutate_craft(doc, node.key, |cr| {
                        cr.lead_in.length = new_len;
                        cr.lead_error = false;
                    });
                    rep.fixes.push(LeadFix {
                        key: node.key,
                        action: "shortened".to_string(),
                        before: len0,
                        after: new_len,
                    });
                    done = true;
                    break;
                }
                new_len *= 0.7;
            }
        }

        if !done {
            mutate_craft(doc, node.key, |cr| {
                cr.lead_error = true;
            });
            rep.fixes.push(LeadFix {
                key: node.key,
                action: "flagged".to_string(),
                before: craft.lead_in.length,
                after: craft.lead_in.length,
            });
        }
    }

    if !rep.found.is_empty() {
        rep.remaining = analyse(doc, sheet, params);
    }
    rep
}

/// Alias matching Python `rslaser/cam/collision.py::fix`.
pub fn fix(doc: &mut Document, sheet: Option<[f64; 4]>, params: &LeadCheckParams) -> FixReport {
    fix_lead_collisions(doc, params, sheet)
}

/// Mark contours referenced by `issues` with `Craft.lead_error = true`. Returns count marked.
pub fn mark(doc: &mut Document, issues: &[LeadIssue]) -> usize {
    let mut keys: Vec<(usize, usize)> = issues.iter().map(|i| i.key).collect();
    keys.sort();
    keys.dedup();
    for &key in &keys {
        mutate_craft(doc, key, |cr| {
            cr.lead_error = true;
        });
    }
    keys.len()
}
