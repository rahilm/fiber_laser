//! Collision-free automatic lead placement along contours (`rslaser/cam/leadplace.py`).

use crate::cam::leads::{lead_in, side_flag};
use crate::cam::ordering::build_tree;
use crate::dynval::DynVal;
use rslaser_geom::{is_ccw, point_at, point_in_polygon, polyline, seg_tangent, tangent_at};
use rslaser_model::{BBox, Contour, Document, LeadParams, Point, Segment, py312_fsum};
use rstar::{AABB, RTree, RTreeObject};
use serde::{Deserialize, Serialize};

pub const PREFER_MODES: [&str; 4] = ["auto", "corner", "straight", "keep"];
pub const PREFER_SIDES: [&str; 5] = ["", "left", "right", "bottom", "top"];

/// Rules controlling candidate ranking in [`candidates`] and [`auto_place_leads`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LeadRules {
    /// `"auto"` | `"corner"` | `"straight"` | `"keep"`.
    pub prefer: String,
    /// Segments shorter than this (mm) carry no start.
    pub min_feature: f64,
    /// Corners whose interior angle is at most this (deg) count as sharp.
    pub corner_max_angle: f64,
    /// Parametric position along a straight segment (`0.0..=1.0`).
    pub straight_pos: f64,
    /// Margin kept from the ends of a straight segment (mm).
    pub edge_margin: f64,
    /// `""` | `"left"` | `"right"` | `"bottom"` | `"top"`.
    pub prefer_side: String,
    /// Place starts on holes (even depth).
    pub holes: bool,
    /// Place starts on outer contours (odd depth).
    pub outers: bool,
}

impl Default for LeadRules {
    fn default() -> Self {
        Self {
            prefer: "auto".to_string(),
            min_feature: 5.0,
            corner_max_angle: 100.0,
            straight_pos: 0.5,
            edge_margin: 2.0,
            prefer_side: String::new(),
            holes: true,
            outers: true,
        }
    }
}

/// One ranked candidate contour start position.
#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    /// Start as a fraction of the contour length (`Craft.start_param`).
    pub frac: f64,
    pub point: Point,
    /// `"corner"` | `"straight"` | `"fallback"`.
    pub kind: &'static str,
    pub rank: (f64, f64, f64, f64),
}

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

#[inline]
fn orient2d(a: Point, b: Point, c: Point) -> f64 {
    (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
}

#[inline]
fn on_segment(a: Point, b: Point, p: Point) -> bool {
    let eps = 1e-12;
    p.x >= a.x.min(b.x) - eps
        && p.x <= a.x.max(b.x) + eps
        && p.y >= a.y.min(b.y) - eps
        && p.y <= a.y.max(b.y) + eps
}

#[inline]
fn point_to_line_dist(p: Point, a: Point, b: Point) -> f64 {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let l2 = dx * dx + dy * dy;
    let t = if l2 <= 0.0 {
        0.0
    } else {
        (((p.x - a.x) * dx + (p.y - a.y) * dy) / l2).clamp(0.0, 1.0)
    };
    (p.x - (a.x + dx * t)).hypot(p.y - (a.y + dy * t))
}

#[inline]
fn lines_intersect(a: Point, b: Point, c: Point, d: Point) -> bool {
    let o1 = orient2d(a, b, c);
    let o2 = orient2d(a, b, d);
    let o3 = orient2d(c, d, a);
    let o4 = orient2d(c, d, b);
    let eps = 1e-12;
    if ((o1 > eps && o2 < -eps) || (o1 < -eps && o2 > eps))
        && ((o3 > eps && o4 < -eps) || (o3 < -eps && o4 > eps))
    {
        return true;
    }
    if o1.abs() <= eps && on_segment(a, b, c) {
        return true;
    }
    if o2.abs() <= eps && on_segment(a, b, d) {
        return true;
    }
    if o3.abs() <= eps && on_segment(c, d, a) {
        return true;
    }
    if o4.abs() <= eps && on_segment(c, d, b) {
        return true;
    }
    false
}

#[inline]
pub(crate) fn line_line_dist(a: Point, b: Point, c: Point, d: Point) -> f64 {
    if lines_intersect(a, b, c, d) {
        return 0.0;
    }
    point_to_line_dist(a, c, d)
        .min(point_to_line_dist(b, c, d))
        .min(point_to_line_dist(c, a, b))
        .min(point_to_line_dist(d, a, b))
}

pub(crate) fn seg_to_polyline(s: &Segment, max_step: f64) -> Vec<Point> {
    match s {
        Segment::Line(l) => vec![l.start, l.end],
        Segment::Arc(a) => {
            let n = ((a.length() / max_step.max(0.05)).ceil() as usize).clamp(8, 128);
            (0..=n).map(|k| a.point_at(k as f64 / n as f64)).collect()
        }
    }
}

pub(crate) fn seg_seg_dist(s1: &Segment, s2: &Segment) -> f64 {
    match (s1, s2) {
        (Segment::Line(l1), Segment::Line(l2)) => {
            line_line_dist(l1.start, l1.end, l2.start, l2.end)
        }
        _ => {
            let p1 = seg_to_polyline(s1, 0.25);
            let p2 = seg_to_polyline(s2, 0.25);
            let mut best = f64::INFINITY;
            for w1 in p1.windows(2) {
                for w2 in p2.windows(2) {
                    let d = line_line_dist(w1[0], w1[1], w2[0], w2[1]);
                    if d < best {
                        best = d;
                        if best <= 0.0 {
                            return 0.0;
                        }
                    }
                }
            }
            best
        }
    }
}

/// Minimum exact distance (with arc densification) from `lead_segs` to `other`.
pub(crate) fn lead_min_dist_to_contour(lead_segs: &[Segment], other: &Contour) -> f64 {
    let mut best = f64::INFINITY;
    for ls in lead_segs {
        for os in &other.segments {
            let d = seg_seg_dist(ls, os);
            if d < best {
                best = d;
                if best <= 0.0 {
                    return 0.0;
                }
            }
        }
    }
    best
}

/// Sample a polyline along `segs` with maximum chord/step spacing `max_step` (mm).
pub(crate) fn dense_lead_points(lead_segs: &[Segment], max_step: f64) -> Vec<Point> {
    let step = max_step.max(0.05);
    let mut out = Vec::new();
    for seg in lead_segs {
        let len = seg.length();
        let n = ((len / step).ceil() as usize).clamp(1, 512);
        let start_k = usize::from(!out.is_empty());
        for k in start_k..=n {
            out.push(seg.point_at(k as f64 / n as f64));
        }
    }
    out
}

pub(crate) fn lead_bbox(lead_segs: &[Segment]) -> BBox {
    let pts = dense_lead_points(lead_segs, 0.25);
    BBox::from_points(pts.iter().copied())
}

fn seg_dist_pt(p: Point, s: &Segment) -> f64 {
    match s {
        Segment::Line(l) => point_to_line_dist(p, l.start, l.end),
        Segment::Arc(a) => {
            let n = ((a.length() / 0.5).ceil() as usize).clamp(4, 64);
            (0..=n)
                .map(|k| p.dist_to(a.point_at((k as f64) / (n as f64))))
                .fold(f64::INFINITY, f64::min)
        }
    }
}

fn turn_angle(a: Point, b: Point) -> f64 {
    (a.x * b.y - a.y * b.x).atan2(a.x * b.x + a.y * b.y)
}

fn round3(v: f64) -> f64 {
    (v * 1000.0).round_ties_even() / 1000.0
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round_ties_even() / 10.0
}

/// Ranked start candidates of a closed contour, best first (`rslaser/cam/leadplace.py::candidates`).
pub fn candidates(contour: &Contour, rules: &LeadRules) -> Vec<Candidate> {
    if !contour.closed || contour.segments.is_empty() {
        return Vec::new();
    }
    let segs = &contour.segments;
    let n = segs.len();
    let lens: Vec<f64> = segs.iter().map(Segment::length).collect();
    let total = py312_fsum(lens.iter().copied());
    if total <= 1e-9 {
        return Vec::new();
    }
    let mut cum = Vec::with_capacity(n + 1);
    cum.push(0.0);
    for &l in &lens {
        cum.push(cum.last().unwrap() + l);
    }

    let mut finished = vec![false; n];
    if let Some(val) = contour
        .extra
        .get("finished_edges")
        .and_then(DynVal::from_serialize)
        && let Some(arr) = val.as_seq()
    {
        for v in arr {
            if let Some(idx) = v.as_f64() {
                finished[((idx as i64).rem_euclid(n as i64)) as usize] = true;
            }
        }
    }
    let fin_segs: Vec<&Segment> = (0..n).filter(|&i| finished[i]).map(|i| &segs[i]).collect();

    let mut x0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y0 = f64::INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for s in segs {
        let p = s.start();
        x0 = x0.min(p.x);
        x1 = x1.max(p.x);
        y0 = y0.min(p.y);
        y1 = y1.max(p.y);
    }
    let w = (x1 - x0).max(1e-9);
    let h = (y1 - y0).max(1e-9);

    let side_score = |p: Point| -> f64 {
        match rules.prefer_side.as_str() {
            "left" => (p.x - x0) / w,
            "right" => (x1 - p.x) / w,
            "bottom" => (p.y - y0) / h,
            "top" => (y1 - p.y) / h,
            _ => 0.0,
        }
    };
    let fin_score = |p: Point| -> f64 {
        if fin_segs.is_empty() {
            0.0
        } else {
            -fin_segs
                .iter()
                .map(|s| seg_dist_pt(p, s))
                .fold(f64::INFINITY, f64::min)
        }
    };

    let sharp_turn = (180.0 - rules.corner_max_angle.clamp(0.0, 180.0)).to_radians();
    let mut corners: Vec<Candidate> = Vec::new();
    let mut straights: Vec<Candidate> = Vec::new();

    for i in 0..n {
        let prev_idx = (i + n - 1) % n;
        let prev = &segs[prev_idx];
        let cur = &segs[i];
        if !finished[prev_idx]
            && !finished[i]
            && n > 1
            && lens[prev_idx] >= rules.min_feature
            && lens[i] >= rules.min_feature
        {
            let turn = turn_angle(seg_tangent(prev, 1.0), seg_tangent(cur, 0.0)).abs();
            if turn >= sharp_turn - 1e-9 && turn > 1.0_f64.to_radians() {
                let p = cur.start();
                let angle = 180.0 - turn.to_degrees();
                corners.push(Candidate {
                    frac: (cum[i] / total).rem_euclid(1.0),
                    point: p,
                    kind: "corner",
                    rank: (
                        round3(side_score(p)),
                        round3(fin_score(p)),
                        round1(angle),
                        -lens[prev_idx].min(lens[i]),
                    ),
                });
            }
        }
        if cur.is_line() && !finished[i] {
            let m = rules.edge_margin;
            if lens[i] >= (2.0 * m + 1e-6).max(rules.min_feature) {
                let d = (rules.straight_pos * lens[i]).clamp(m, lens[i] - m);
                let u = d / lens[i];
                let a = cur.start();
                let b = cur.end();
                let p = Point::new(a.x + (b.x - a.x) * u, a.y + (b.y - a.y) * u);
                straights.push(Candidate {
                    frac: ((cum[i] + d) / total).rem_euclid(1.0),
                    point: p,
                    kind: "straight",
                    rank: (round3(side_score(p)), round3(fin_score(p)), -lens[i], 0.0),
                });
            }
        }
    }

    let cmp_rank = |a: &Candidate, b: &Candidate| {
        a.rank
            .0
            .total_cmp(&b.rank.0)
            .then_with(|| a.rank.1.total_cmp(&b.rank.1))
            .then_with(|| a.rank.2.total_cmp(&b.rank.2))
            .then_with(|| a.rank.3.total_cmp(&b.rank.3))
    };
    corners.sort_by(cmp_rank);
    straights.sort_by(cmp_rank);

    let mut ordered = if rules.prefer == "corner" || (rules.prefer == "auto" && !corners.is_empty())
    {
        corners.extend(straights);
        corners
    } else {
        straights.extend(corners);
        straights
    };

    let mut fb = Vec::new();
    for k in 0..8 {
        let f = (k as f64) / 8.0;
        let dist = f * total;
        let p = point_at(contour, dist);
        let si = (0..n).find(|&j| cum[j + 1] >= dist).unwrap_or(n - 1);
        if finished[si] {
            continue;
        }
        fb.push(Candidate {
            frac: f,
            point: p,
            kind: "fallback",
            rank: (round3(side_score(p)), round3(fin_score(p)), k as f64, 0.0),
        });
    }
    fb.sort_by(cmp_rank);
    ordered.extend(fb);

    let mut res: Vec<Candidate> = Vec::new();
    for cand in ordered {
        let dup = res.iter().any(|s| {
            (cand.frac - s.frac).abs() < 1e-6 || ((cand.frac - s.frac).abs() - 1.0).abs() < 1e-6
        });
        if !dup {
            res.push(cand);
        }
    }
    res
}

fn candidate_params(contour: &Contour, edge_margin: f64) -> Vec<f64> {
    let rules = LeadRules {
        edge_margin,
        ..LeadRules::default()
    };
    candidates(contour, &rules)
        .into_iter()
        .map(|c| c.frac)
        .collect()
}

fn sheet_bounds_of(doc: &Document) -> Option<[f64; 4]> {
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

fn min_lead_clearance(
    idx: usize,
    lead_segs: &[Segment],
    own_poly: Option<&[Point]>,
    is_hole: bool,
    all_contours: &[Contour],
    rtree: &RTree<SegBox>,
    search_margin: f64,
    sheet: Option<[f64; 4]>,
    edge_clearance: f64,
) -> f64 {
    if lead_segs.is_empty() {
        return f64::INFINITY;
    }
    let pts = dense_lead_points(lead_segs, 0.25);
    if let Some(&pierce) = pts.first() {
        if let Some(poly) = own_poly
            && poly.len() >= 3
            && point_in_polygon(pierce, poly) != is_hole
        {
            return -1.0;
        }
        if let Some([x0, y0, x1, y1]) = sheet {
            let e = edge_clearance.max(0.0);
            if pierce.x < x0 + e || pierce.x > x1 - e || pierce.y < y0 + e || pierce.y > y1 - e {
                return -1.0;
            }
        }
    }
    let bb = BBox::from_points(pts.iter().copied()).expand(search_margin.max(0.01));
    let qenv = AABB::from_corners([bb.min.x, bb.min.y], [bb.max.x, bb.max.y]);
    let mut best = f64::INFINITY;
    for item in rtree.locate_in_envelope_intersecting(qenv) {
        if item.idx == idx {
            continue;
        }
        let d = lead_min_dist_to_contour(lead_segs, &all_contours[item.idx]);
        if d < best {
            best = d;
            if best <= 0.0 {
                return 0.0;
            }
        }
    }
    best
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
    let own_poly = polyline(contour, 0.1);
    let mut best_f = cands[0];
    let mut best_clear = f64::NEG_INFINITY;

    for &f in &cands {
        let p = point_at(contour, f * total);
        let t = tangent_at(contour, f * total);
        let segs = lead_in(p, t, params, flag);
        let clear = min_lead_clearance(
            usize::MAX,
            &segs,
            Some(&own_poly),
            false,
            obstacles,
            &rtree,
            0.5,
            None,
            0.0,
        );
        if clear >= 0.5 {
            return Some(f);
        }
        if clear > best_clear {
            best_clear = clear;
            best_f = f;
        }
    }
    Some(best_f)
}

/// Relocate contour start points using each contour's own lead-in parameters, preferring
/// [`LeadRules`] candidates that clear neighboring parts/sibling contours (or maximizing clearance
/// when none meets `margin`). Returns the number of contours whose `start_param` changed.
pub fn auto_place_leads(
    doc: &mut Document,
    rules: &LeadRules,
    margin: f64,
    only_with_lead: bool,
) -> usize {
    if rules.prefer == "keep" {
        return 0;
    }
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
    let all_contours: Vec<Contour> = nodes.iter().map(|n| n.contour.clone()).collect();
    let tree_items: Vec<SegBox> = nodes
        .iter()
        .enumerate()
        .map(|(i, n)| SegBox {
            idx: i,
            env: AABB::from_corners([n.bbox.0, n.bbox.1], [n.bbox.2, n.bbox.3]),
        })
        .collect();
    let rtree = RTree::bulk_load(tree_items);
    let sheet = sheet_bounds_of(doc);
    let mut changed = 0usize;

    for (idx, node) in nodes.iter().enumerate() {
        if !node.contour.closed || node.contour.segments.is_empty() {
            continue;
        }
        let is_hole = (node.depth & 1) == 0;
        if (is_hole && !rules.holes) || (!is_hole && !rules.outers) {
            continue;
        }
        let (pi, ci) = node.key;
        let craft = node
            .contour
            .craft
            .as_ref()
            .unwrap_or(&doc.parts[pi].craft)
            .clone();
        if only_with_lead && (craft.lead_in.kind == 0 || craft.lead_in.length < 0.01) {
            continue;
        }
        let total = node.contour.length();
        if total <= 1e-9 {
            continue;
        }
        let cands = candidates(&node.contour, rules);
        let Some(first) = cands.first() else {
            continue;
        };
        let mut chosen = first.frac;

        if craft.lead_in.kind != 0 && craft.lead_in.length >= 0.01 {
            let flag = side_flag(node.depth, is_ccw(&node.contour, 0.02), false);
            let req = (craft.kerf_width.max(0.0) / 2.0) + margin.max(0.0);
            let own_poly = polyline(&node.contour, 0.1);
            let mut best_clear = f64::NEG_INFINITY;
            for cand in &cands {
                let p = point_at(&node.contour, cand.frac * total);
                let t = tangent_at(&node.contour, cand.frac * total);
                let segs = lead_in(p, t, &craft.lead_in, flag);
                let clear = min_lead_clearance(
                    idx,
                    &segs,
                    Some(&own_poly),
                    is_hole,
                    &all_contours,
                    &rtree,
                    req.max(craft.lead_in.length + 1.0),
                    sheet,
                    2.0,
                );
                if clear >= req {
                    chosen = cand.frac;
                    break;
                }
                if clear > best_clear {
                    best_clear = clear;
                    chosen = cand.frac;
                }
            }
        }

        let part = &mut doc.parts[pi];
        let target = if part.contours.len() <= 1 {
            &mut part.craft
        } else {
            let fallback = part.craft.clone();
            part.contours[ci].craft.get_or_insert(fallback)
        };
        let unchanged = target
            .start_param
            .is_some_and(|old| (old - chosen).abs() < 1e-9);
        if !unchanged {
            target.start_param = Some(chosen);
            changed += 1;
        }
    }
    changed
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
    let all_contours: Vec<Contour> = nodes.iter().map(|n| n.contour.clone()).collect();
    let tree_items: Vec<SegBox> = nodes
        .iter()
        .enumerate()
        .map(|(i, n)| SegBox {
            idx: i,
            env: AABB::from_corners([n.bbox.0, n.bbox.1], [n.bbox.2, n.bbox.3]),
        })
        .collect();
    let rtree = RTree::bulk_load(tree_items);
    let rules = LeadRules::default();
    let sheet = sheet_bounds_of(doc);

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
        let cands = candidates(&node.contour, &rules);
        let Some(first) = cands.first() else {
            continue;
        };
        let mut chosen = first.frac;
        let is_hole = (node.depth & 1) == 0;
        let flag = side_flag(node.depth, is_ccw(&node.contour, 0.02), false);

        if params.kind != 0 && params.length >= 0.01 {
            let own_poly = polyline(&node.contour, 0.1);
            let req = margin.max(1e-3);
            let mut best_clear = f64::NEG_INFINITY;
            for cand in &cands {
                let p = point_at(&node.contour, cand.frac * total);
                let t = tangent_at(&node.contour, cand.frac * total);
                let segs = lead_in(p, t, params, flag);
                let clear = min_lead_clearance(
                    idx,
                    &segs,
                    Some(&own_poly),
                    is_hole,
                    &all_contours,
                    &rtree,
                    req.max(params.length + 1.0),
                    sheet,
                    0.0,
                );
                if clear >= req {
                    chosen = cand.frac;
                    break;
                }
                if clear > best_clear {
                    best_clear = clear;
                    chosen = cand.frac;
                }
            }
        }

        let part = &mut doc.parts[pi];
        let craft = if part.contours.len() <= 1 {
            &mut part.craft
        } else {
            let fallback = part.craft.clone();
            part.contours[ci].craft.get_or_insert(fallback)
        };
        let unchanged = craft
            .start_param
            .is_some_and(|old| (old - chosen).abs() < 1e-9);
        if !unchanged {
            craft.start_param = Some(chosen);
            changed += 1;
        }
    }
    changed
}
