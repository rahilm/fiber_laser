//! Slat-bed tipping stability model predicting cut-part tilt risk and mitigation
//! (`rslaser/cam/tipping.py`).

use crate::cam::ordering::build_tree;
use crate::dynval::{bool_extra, i32_extra, str_extra};
use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::float::single::SingleFloatOverlay;
use rslaser_geom::{point_at, point_in_polygon, polyline};
use rslaser_model::{BBox, Contour, Craft, Document, MicroJoint, Point, py312_fsum};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SlatBed {
    pub pitch_mm: f64,
    pub thickness_mm: f64,
    pub offset_mm: f64,
    pub angle_deg: f64,
}

impl Default for SlatBed {
    fn default() -> Self {
        Self {
            pitch_mm: 50.0,
            thickness_mm: 3.0,
            offset_mm: 0.0,
            angle_deg: 0.0,
        }
    }
}

/// Python-parity slat-bed model (`rslaser/cam/tipping.py::BedModel`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BedModel {
    /// Slat pitch (mm, centre to centre).
    pub pitch: f64,
    /// Slats run along `"y"` (spaced along X) or `"x"` (spaced along Y).
    pub direction: String,
    /// One slat centre in sheet coordinates; `None` tests `phases` worst-case positions.
    pub offset: Option<f64>,
    /// Slat thickness/width (mm).
    pub width: f64,
    /// Pieces whose larger bounding-box side is smaller than this are marked `"small"`.
    pub min_size: f64,
    /// Stability margin around the centre of gravity (mm).
    pub margin: f64,
    /// Number of phase offsets tested when `offset` is `None`.
    pub phases: usize,
}

impl Default for BedModel {
    fn default() -> Self {
        Self {
            pitch: 100.0,
            direction: "y".to_string(),
            offset: None,
            width: 3.0,
            min_size: 10.0,
            margin: 2.0,
            phases: 8,
        }
    }
}

impl From<SlatBed> for BedModel {
    fn from(bed: SlatBed) -> Self {
        let ang = bed.angle_deg.rem_euclid(180.0);
        let direction = if (ang - 90.0).abs() < 45.0 { "x" } else { "y" };
        Self {
            pitch: bed.pitch_mm.max(1.0),
            direction: direction.to_string(),
            offset: Some(bed.offset_mm),
            width: bed.thickness_mm.max(0.1),
            min_size: 10.0,
            margin: 2.0,
            phases: 8,
        }
    }
}

impl From<&SlatBed> for BedModel {
    fn from(bed: &SlatBed) -> Self {
        Self::from(*bed)
    }
}

impl BedModel {
    pub fn offsets(&self) -> Vec<f64> {
        if let Some(off) = self.offset {
            return vec![off];
        }
        let n = self.phases.max(1);
        (0..n)
            .map(|k| self.pitch * (k as f64) / (n as f64))
            .collect()
    }
}

/// Mitigation strategy applied by [`apply`] / [`fix_tipping_risks`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TipStrategy {
    /// Add a holding micro-joint on the side facing the centre of gravity.
    #[default]
    Joint,
    /// Cut the part after stable parts (`cut_phase = 1`) and mark for rapid avoidance.
    Last,
    /// Only mark the piece so rapids route around it once cut.
    Avoid,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TippingRisk {
    pub will_tip: bool,
    pub support_contacts: usize,
    pub centroid: Point,
    pub overhang_mm: f64,
}

/// Per-piece tipping analysis record (`rslaser/cam/tipping.py::TipPiece`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TipPiece {
    pub key: (usize, usize),
    pub slug: bool,
    /// `"held" | "small" | "drops" | "stable" | "tips"`.
    pub state: String,
    pub cg: Point,
    pub size: (f64, f64),
    pub support: Option<Point>,
    pub offset: Option<f64>,
}

impl TipPiece {
    /// Exact Python parity: true when `state == "tips"`.
    pub fn at_risk(&self) -> bool {
        self.state == "tips"
    }

    /// True when the piece either tips on a slat or drops completely between slats.
    pub fn needs_mitigation(&self) -> bool {
        matches!(self.state.as_str(), "tips" | "drops")
    }

    pub fn message(&self) -> String {
        let (pi, ci) = self.key;
        let what = if self.slug { "slug of" } else { "part" };
        format!(
            "{what} part {} contour {} ({:.0} x {:.0} mm) can {} on the slats",
            pi + 1,
            ci + 1,
            self.size.0,
            self.size.1,
            if self.state == "drops" { "drop" } else { "tip" }
        )
    }
}

/// Summary report returned by [`apply`] / [`fix_tipping_risks`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct TipReport {
    pub pieces: Vec<TipPiece>,
    pub joints: Vec<((usize, usize), f64)>,
    pub last: Vec<usize>,
    pub avoided: Vec<(usize, usize)>,
}

impl TipReport {
    pub fn at_risk(&self) -> Vec<&TipPiece> {
        self.pieces.iter().filter(|p| p.at_risk()).collect()
    }
}

fn poly_area_and_centroid(pts: &[Point]) -> (f64, Point) {
    let n = pts.len();
    if n < 3 {
        return (0.0, pts.first().copied().unwrap_or_default());
    }
    let cross_terms: Vec<f64> = (0..n)
        .map(|i| {
            let a = pts[i];
            let b = pts[(i + 1) % n];
            a.x * b.y - b.x * a.y
        })
        .collect();
    let area2 = py312_fsum(cross_terms.iter().copied());
    if area2.abs() < 1e-12 {
        let cx = py312_fsum(pts.iter().map(|p| p.x)) / (n as f64);
        let cy = py312_fsum(pts.iter().map(|p| p.y)) / (n as f64);
        return (0.0, Point::new(cx, cy));
    }
    let cx = py312_fsum((0..n).map(|i| (pts[i].x + pts[(i + 1) % n].x) * cross_terms[i]))
        / (3.0 * area2);
    let cy = py312_fsum((0..n).map(|i| (pts[i].y + pts[(i + 1) % n].y) * cross_terms[i]))
        / (3.0 * area2);
    (0.5 * area2.abs(), Point::new(cx, cy))
}

fn shapes_area_and_centroid(shapes: &[Vec<Vec<[f64; 2]>>]) -> (f64, Point, BBox) {
    let mut total_a = 0.0;
    let mut wx = Vec::new();
    let mut wy = Vec::new();
    let mut all_pts = Vec::new();
    for shape in shapes {
        for (ri, ring) in shape.iter().enumerate() {
            let pts: Vec<Point> = ring.iter().map(|p| Point::new(p[0], p[1])).collect();
            if pts.len() < 3 {
                continue;
            }
            let (a, c) = poly_area_and_centroid(&pts);
            let sign = if ri == 0 { 1.0 } else { -1.0 };
            if ri == 0 {
                all_pts.extend(pts);
            }
            total_a += sign * a;
            wx.push(sign * a * c.x);
            wy.push(sign * a * c.y);
        }
    }
    let bb = if all_pts.is_empty() {
        BBox::default()
    } else {
        BBox::from_points(all_pts.iter().copied())
    };
    if total_a.abs() < 1e-12 {
        return (
            0.0,
            Point::new(0.5 * (bb.min.x + bb.max.x), 0.5 * (bb.min.y + bb.max.y)),
            bb,
        );
    }
    let cx = py312_fsum(wx.into_iter()) / total_a;
    let cy = py312_fsum(wy.into_iter()) / total_a;
    (total_a.abs(), Point::new(cx, cy), bb)
}

fn convex_hull(mut pts: Vec<Point>) -> Vec<Point> {
    if pts.len() <= 2 {
        return pts;
    }
    pts.sort_by(|a, b| a.x.total_cmp(&b.x).then_with(|| a.y.total_cmp(&b.y)));
    pts.dedup_by(|a, b| (a.x - b.x).abs() < 1e-9 && (a.y - b.y).abs() < 1e-9);
    if pts.len() <= 2 {
        return pts;
    }
    let cross =
        |o: Point, a: Point, b: Point| (a.x - o.x) * (b.y - o.y) - (a.y - o.y) * (b.x - o.x);
    let mut lower: Vec<Point> = Vec::new();
    for &p in &pts {
        while lower.len() >= 2 && cross(lower[lower.len() - 2], lower[lower.len() - 1], p) <= 0.0 {
            lower.pop();
        }
        lower.push(p);
    }
    let mut upper: Vec<Point> = Vec::new();
    for &p in pts.iter().rev() {
        while upper.len() >= 2 && cross(upper[upper.len() - 2], upper[upper.len() - 1], p) <= 0.0 {
            upper.pop();
        }
        upper.push(p);
    }
    lower.pop();
    upper.pop();
    lower.extend(upper);
    lower
}

fn rotate_pt(p: Point, cos_a: f64, sin_a: f64) -> Point {
    Point::new(p.x * cos_a - p.y * sin_a, p.x * sin_a + p.y * cos_a)
}

fn point_to_seg_dist(p: Point, a: Point, b: Point) -> f64 {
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

fn point_inside_margin(p: Point, hull: &[Point], margin: f64) -> bool {
    if hull.len() < 3 || !point_in_polygon(p, hull) {
        return false;
    }
    if margin <= 0.0 {
        return true;
    }
    let n = hull.len();
    for i in 0..n {
        if point_to_seg_dist(p, hull[i], hull[(i + 1) % n]) < margin {
            return false;
        }
    }
    true
}

fn shapes_state(
    shapes: &[Vec<Vec<[f64; 2]>>],
    cg: Point,
    bb: BBox,
    bed: &BedModel,
) -> (&'static str, Option<Point>, Option<f64>) {
    if bb.width().max(bb.height()) < bed.min_size {
        return ("small", None, None);
    }
    let pitch = bed.pitch.max(1.0);
    let half_w = bed.width.max(0.1) / 2.0;
    let mut stable_seen = false;
    let is_y = bed.direction != "x";
    let (lo, hi) = if is_y {
        (bb.min.x, bb.max.x)
    } else {
        (bb.min.y, bb.max.y)
    };

    const MAX_SLAT_ITERS: i64 = 10_000;
    for off in bed.offsets() {
        let f0 = ((lo - off - bed.width) / pitch).floor();
        let f1 = ((hi - off + bed.width) / pitch).ceil();
        if !f0.is_finite() || !f1.is_finite() || f1 < f0 {
            continue;
        }
        let k0 = f0.clamp(-1e12, 1e12) as i64;
        let k1 = f1.clamp(-1e12, 1e12) as i64;
        if k1.saturating_sub(k0) > MAX_SLAT_ITERS {
            continue;
        }
        let mut support_pts = Vec::new();
        for k in k0..=k1 {
            let c = off + (k as f64) * pitch;
            if c + half_w < lo || c - half_w > hi {
                continue;
            }
            let strip = if is_y {
                vec![
                    [c - half_w, bb.min.y - 1.0],
                    [c + half_w, bb.min.y - 1.0],
                    [c + half_w, bb.max.y + 1.0],
                    [c - half_w, bb.max.y + 1.0],
                ]
            } else {
                vec![
                    [bb.min.x - 1.0, c - half_w],
                    [bb.max.x + 1.0, c - half_w],
                    [bb.max.x + 1.0, c + half_w],
                    [bb.min.x - 1.0, c + half_w],
                ]
            };
            for shape in shapes {
                let inter = shape.overlay(&strip, OverlayRule::Intersect, FillRule::NonZero);
                for sh in &inter {
                    if let Some(outer) = sh.first() {
                        let pts: Vec<Point> =
                            outer.iter().map(|p| Point::new(p[0], p[1])).collect();
                        let (a, _) = poly_area_and_centroid(&pts);
                        if a > 1e-6 {
                            support_pts.extend(pts);
                        }
                    }
                }
            }
        }
        if support_pts.is_empty() {
            continue;
        }
        let hull = convex_hull(support_pts);
        if !point_inside_margin(cg, &hull, bed.margin) {
            let (_, sup_c) = poly_area_and_centroid(&hull);
            return ("tips", Some(sup_c), Some(off));
        }
        stable_seen = true;
    }

    if stable_seen {
        ("stable", None, None)
    } else {
        ("drops", None, None)
    }
}

fn joint_position(c: &Contour, cg: Point, support: Option<Point>, start_mm: f64, keep: f64) -> f64 {
    let total = c.length();
    if total <= 1e-9 {
        return 0.0;
    }
    let dir = support.and_then(|sup| {
        let d = cg.dist_to(sup);
        if d > 1e-6 {
            Some(((cg.x - sup.x) / d, (cg.y - sup.y) / d))
        } else {
            None
        }
    });
    let n = ((total / 1.0) as usize).clamp(16, 720);
    let mut scored: Vec<(f64, f64)> = Vec::with_capacity(n);
    for k in 0..n {
        let s = total * (k as f64) / (n as f64);
        let raw_d = (s - start_mm).abs();
        let dd = raw_d.min(total - raw_d);
        if dd < keep {
            continue;
        }
        let p = point_at(c, s);
        let score = if let Some((vx, vy)) = dir {
            (p.x - cg.x) * vx + (p.y - cg.y) * vy
        } else {
            dd
        };
        scored.push((s, score));
    }
    if scored.is_empty() {
        return 0.0;
    }
    let best_sc = scored
        .iter()
        .map(|(_, sc)| *sc)
        .fold(f64::NEG_INFINITY, f64::max);
    let best: Vec<f64> = scored
        .into_iter()
        .filter(|(_, sc)| *sc >= best_sc - 0.5)
        .map(|(s, _)| s)
        .collect();
    best[best.len() / 2]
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

pub fn assess_tipping(contour: &Contour, bed: &SlatBed) -> TippingRisk {
    let raw_pts = polyline(contour, 0.2);
    if raw_pts.len() < 3 {
        return TippingRisk {
            will_tip: false,
            support_contacts: 0,
            centroid: raw_pts.first().copied().unwrap_or_default(),
            overhang_mm: 0.0,
        };
    }
    let (_, centroid) = poly_area_and_centroid(&raw_pts);
    let ang = -bed.angle_deg.to_radians();
    let (ca, sa) = (ang.cos(), ang.sin());
    let rot_pts: Vec<Point> = raw_pts.iter().map(|&p| rotate_pt(p, ca, sa)).collect();
    let rot_cg = rotate_pt(centroid, ca, sa);
    let bb = BBox::from_points(rot_pts.iter().copied());
    let pitch = bed.pitch_mm.max(1.0);
    let half_w = bed.thickness_mm.max(0.1) / 2.0;

    const MAX_SLAT_ITERS: i64 = 10_000;
    let f0 = ((bb.min.x - bed.offset_mm - bed.thickness_mm) / pitch).floor();
    let f1 = ((bb.max.x - bed.offset_mm + bed.thickness_mm) / pitch).ceil();
    let (k0, k1) = if f0.is_finite() && f1.is_finite() && f1 >= f0 {
        let lo = f0.clamp(-1e12, 1e12) as i64;
        let hi = f1.clamp(-1e12, 1e12) as i64;
        if hi.saturating_sub(lo) <= MAX_SLAT_ITERS {
            (lo, hi)
        } else {
            (0, -1)
        }
    } else {
        (0, -1)
    };

    let subj: Vec<[f64; 2]> = rot_pts.iter().map(|p| [p.x, p.y]).collect();
    let mut contacts = 0usize;
    let mut support_pts = Vec::new();
    let mut sup_min_x = f64::INFINITY;
    let mut sup_max_x = f64::NEG_INFINITY;

    for k in k0..=k1 {
        let cx = bed.offset_mm + (k as f64) * pitch;
        if cx + half_w < bb.min.x || cx - half_w > bb.max.x {
            continue;
        }
        let strip = vec![
            [cx - half_w, bb.min.y - 1.0],
            [cx + half_w, bb.min.y - 1.0],
            [cx + half_w, bb.max.y + 1.0],
            [cx - half_w, bb.max.y + 1.0],
        ];
        let inter = subj.overlay(&strip, OverlayRule::Intersect, FillRule::NonZero);
        let mut hit_area = 0.0_f64;
        for shape in &inter {
            if let Some(outer) = shape.first() {
                let pts: Vec<Point> = outer.iter().map(|p| Point::new(p[0], p[1])).collect();
                let (a, _) = poly_area_and_centroid(&pts);
                if a > 1e-6 {
                    hit_area += a;
                    for &p in &pts {
                        sup_min_x = sup_min_x.min(p.x);
                        sup_max_x = sup_max_x.max(p.x);
                        support_pts.push(p);
                    }
                }
            }
        }
        if hit_area > 1e-6 {
            contacts += 1;
        }
    }

    if contacts == 0 {
        return TippingRisk {
            will_tip: true,
            support_contacts: 0,
            centroid,
            overhang_mm: bb.width(),
        };
    }

    let left_over = (sup_min_x - bb.min.x).max(0.0);
    let right_over = (bb.max.x - sup_max_x).max(0.0);
    let overhang_mm = left_over.max(right_over);
    let hull = convex_hull(support_pts);
    let will_tip = if hull.len() < 3 {
        true
    } else {
        !point_in_polygon(rot_cg, &hull)
    };

    TippingRisk {
        will_tip,
        support_contacts: contacts,
        centroid,
        overhang_mm,
    }
}

/// Analyse every freed piece of `doc` on `bed` (`rslaser/cam/tipping.py::analyse`).
pub fn analyse(doc: &Document, bed: &BedModel) -> Vec<TipPiece> {
    let mut items = Vec::new();
    for (pi, part) in doc.parts.iter().enumerate() {
        if part.extra.contains_key("strategy") {
            continue;
        }
        for (ci, c) in part.contours.iter().enumerate() {
            if c.closed && !c.segments.is_empty() {
                items.push((c.clone(), (pi, ci), part.craft.layer));
            }
        }
    }
    if items.is_empty() {
        return Vec::new();
    }
    let nodes = build_tree(&items);
    let mut out = Vec::with_capacity(nodes.len());

    for node in &nodes {
        let raw_pts = polyline(&node.contour, 0.2);
        if raw_pts.len() < 3 {
            continue;
        }
        let mut shapes: Vec<Vec<Vec<[f64; 2]>>> =
            vec![vec![raw_pts.iter().map(|p| [p.x, p.y]).collect()]];
        for &child_idx in &node.children {
            let hpts = polyline(&nodes[child_idx].contour, 0.2);
            if hpts.len() >= 3 {
                let hole: Vec<[f64; 2]> = hpts.iter().map(|p| [p.x, p.y]).collect();
                let mut next = Vec::new();
                for sh in &shapes {
                    next.extend(sh.overlay(&hole, OverlayRule::Difference, FillRule::NonZero));
                }
                shapes = next;
            }
        }
        let (area, cg, bb) = shapes_area_and_centroid(&shapes);
        if area <= 1e-9 {
            continue;
        }
        let (pi, _ci) = node.key;
        let slug = (node.depth & 1) == 0;
        let size = (bb.width(), bb.height());
        let craft = node.contour.craft.as_ref().unwrap_or(&doc.parts[pi].craft);
        if !craft.micro_joints.is_empty() {
            out.push(TipPiece {
                key: node.key,
                slug,
                state: "held".to_string(),
                cg,
                size,
                support: None,
                offset: None,
            });
            continue;
        }
        let (state, support, offset) = shapes_state(&shapes, cg, bb, bed);
        out.push(TipPiece {
            key: node.key,
            slug,
            state: state.to_string(),
            cg,
            size,
            support,
            offset,
        });
    }
    out
}

/// Return all freed pieces of `doc` that tip or drop on `bed`.
pub fn check_tipping_risks(doc: &Document, bed: &SlatBed) -> Vec<TipPiece> {
    let model = BedModel::from(bed);
    analyse(doc, &model)
        .into_iter()
        .filter(TipPiece::needs_mitigation)
        .collect()
}

/// Mitigate every tipping/dropping piece of `doc` using `strategy` (`rslaser/cam/tipping.py::apply`).
pub fn apply(
    doc: &mut Document,
    bed: &BedModel,
    strategy: TipStrategy,
    joint_width: f64,
    slugs: bool,
) -> TipReport {
    let pieces = analyse(doc, bed);
    let mut rep = TipReport {
        pieces,
        joints: Vec::new(),
        last: Vec::new(),
        avoided: Vec::new(),
    };
    let targets: Vec<TipPiece> = rep
        .pieces
        .iter()
        .filter(|p| p.needs_mitigation() && (!p.slug || slugs))
        .cloned()
        .collect();

    for piece in targets {
        let (pi, ci) = piece.key;
        match strategy {
            TipStrategy::Joint => {
                let contour = doc.parts[pi].contours[ci].clone();
                let craft = contour
                    .craft
                    .as_ref()
                    .unwrap_or(&doc.parts[pi].craft)
                    .clone();
                let start_mm = craft.start_param.unwrap_or(0.0).rem_euclid(1.0) * contour.length();
                let keep = (craft.lead_in.length + 2.0).max(2.0);
                let pos = joint_position(&contour, piece.cg, piece.support, start_mm, keep);
                mutate_craft(doc, piece.key, |cr| {
                    cr.micro_joints.push(MicroJoint::new(pos, joint_width));
                    if let Some(v) = str_extra("joint") {
                        cr.extra.insert("tip_mitigation".to_string(), v);
                    }
                });
                rep.joints.push((piece.key, pos));
            }
            TipStrategy::Last => {
                if !piece.slug {
                    let cur = doc.parts[pi]
                        .extra
                        .get("cut_phase")
                        .and_then(crate::dynval::DynVal::from_serialize)
                        .and_then(|d| d.as_f64())
                        .map(|f| f as i32)
                        .unwrap_or(0);
                    if let Some(v) = i32_extra(cur.max(1)) {
                        doc.parts[pi].extra.insert("cut_phase".to_string(), v);
                    }
                    rep.last.push(pi);
                }
                if piece.slug {
                    if let Some(v) = bool_extra(true) {
                        doc.parts[pi].contours[ci]
                            .extra
                            .insert("tip_risk".to_string(), v);
                    }
                    if let Some(v) = bool_extra(true) {
                        doc.parts[pi].extra.insert("tip_risk_holes".to_string(), v);
                    }
                } else if let Some(v) = bool_extra(true) {
                    doc.parts[pi].extra.insert("tip_risk".to_string(), v);
                }
                mutate_craft(doc, piece.key, |cr| {
                    if let Some(v) = str_extra("last") {
                        cr.extra.insert("tip_mitigation".to_string(), v);
                    }
                });
                rep.avoided.push(piece.key);
            }
            TipStrategy::Avoid => {
                if piece.slug {
                    if let Some(v) = bool_extra(true) {
                        doc.parts[pi].contours[ci]
                            .extra
                            .insert("tip_risk".to_string(), v);
                    }
                    if let Some(v) = bool_extra(true) {
                        doc.parts[pi].extra.insert("tip_risk_holes".to_string(), v);
                    }
                } else if let Some(v) = bool_extra(true) {
                    doc.parts[pi].extra.insert("tip_risk".to_string(), v);
                }
                mutate_craft(doc, piece.key, |cr| {
                    if let Some(v) = str_extra("avoid") {
                        cr.extra.insert("tip_mitigation".to_string(), v);
                    }
                });
                rep.avoided.push(piece.key);
            }
        }
    }
    rep
}

/// Mitigate tipping/dropping pieces against a [`SlatBed`] using `strategy`.
pub fn fix_tipping_risks(
    doc: &mut Document,
    bed: &SlatBed,
    strategy: TipStrategy,
    joint_width: f64,
    slugs: bool,
) -> TipReport {
    let model = BedModel::from(bed);
    apply(doc, &model, strategy, joint_width, slugs)
}
