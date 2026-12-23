//! `rstar::RTree` spatial index for fast picking, marquee selection, and object snapping.

use crate::scene::{
    CanvasPart, CanvasScene, CanvasSegment, bbox_contains, bbox_intersects, dist2d,
};
use rstar::{AABB, RTree, RTreeObject};
use serde::{Deserialize, Serialize};

pub const DEFAULT_PICK_TOL_PX: f64 = 5.0;
pub const DEFAULT_SNAP_TOL_PX: f64 = 8.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SnapKind {
    End,
    Mid,
    Center,
    Quadrant,
    Intersection,
    Grid,
}

impl SnapKind {
    /// Tie-break priority when two object snaps share the exact same point (lower wins).
    #[inline]
    const fn priority(self) -> u8 {
        match self {
            SnapKind::End => 0,
            SnapKind::Intersection => 1,
            SnapKind::Mid => 2,
            SnapKind::Center => 3,
            SnapKind::Quadrant => 4,
            SnapKind::Grid => 5,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SnapHit {
    pub point: [f64; 2],
    pub kind: SnapKind,
    pub distance_mm: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PickHit {
    pub part_index: usize,
    pub contour_index: usize,
    pub segment_index: usize,
    pub distance_mm: f64,
}

#[derive(Debug, Clone, Copy)]
struct IndexedPart {
    part_index: usize,
    bbox: [f64; 4],
}

impl RTreeObject for IndexedPart {
    type Envelope = AABB<[f64; 2]>;

    fn envelope(&self) -> Self::Envelope {
        AABB::from_corners([self.bbox[0], self.bbox[1]], [self.bbox[2], self.bbox[3]])
    }
}

/// R-tree index over parts in a `CanvasScene`, rebuilt lazily when `static_gen` changes.
#[derive(Debug, Default)]
pub struct SpatialIndex {
    tree: RTree<IndexedPart>,
    built_gen: u64,
    built_count: usize,
    grid_enabled: bool,
    grid_unit: crate::camera::LengthUnit,
    grid_step_mm: Option<f64>,
}

impl SpatialIndex {
    pub fn new() -> Self {
        Self::default()
    }

    /// Enable or disable grid snapping (and optionally override the grid pitch in mm).
    pub fn set_grid_snap(&mut self, enabled: bool, step_mm: Option<f64>) {
        self.grid_enabled = enabled;
        self.grid_step_mm = step_mm.filter(|&s| s.is_finite() && s > 1e-12);
    }

    pub fn ensure_built(&mut self, scene: &CanvasScene) {
        self.grid_enabled = scene.options.show_grid;
        self.grid_unit = scene.options.length_unit;
        if self.built_gen == scene.static_gen && self.built_count == scene.parts.len() {
            return;
        }
        self.rebuild(&scene.parts, scene.static_gen);
    }

    pub fn rebuild(&mut self, parts: &[CanvasPart], generation: u64) {
        let mut items = Vec::with_capacity(parts.len());
        for (pi, part) in parts.iter().enumerate() {
            if part.contours.is_empty()
                && part
                    .raster
                    .as_ref()
                    .is_none_or(|r| r.width == 0 || r.height == 0)
            {
                continue;
            }
            items.push(IndexedPart {
                part_index: pi,
                bbox: part.bbox,
            });
        }
        self.tree = RTree::bulk_load(items);
        self.built_gen = generation;
        self.built_count = parts.len();
    }

    /// Nearest part/contour/segment within `tol_px` screen pixels (default `5.0 px`).
    pub fn pick(
        &self,
        parts: &[CanvasPart],
        world_pt: [f64; 2],
        mm_per_px: f64,
        tol_px: f64,
    ) -> Option<PickHit> {
        let tol_mm = tol_px * mm_per_px.max(1e-12);
        let env = AABB::from_corners(
            [world_pt[0] - tol_mm, world_pt[1] - tol_mm],
            [world_pt[0] + tol_mm, world_pt[1] + tol_mm],
        );
        let mut best: Option<PickHit> = None;
        let mut best_d = tol_mm;

        for entry in self.tree.locate_in_envelope_intersecting(env) {
            let pi = entry.part_index;
            let Some(part) = parts.get(pi) else {
                continue;
            };
            for (ci, contour) in part.contours.iter().enumerate() {
                let cbb = [
                    contour.bbox[0] - best_d,
                    contour.bbox[1] - best_d,
                    contour.bbox[2] + best_d,
                    contour.bbox[3] + best_d,
                ];
                if world_pt[0] < cbb[0]
                    || world_pt[0] > cbb[2]
                    || world_pt[1] < cbb[1]
                    || world_pt[1] > cbb[3]
                {
                    continue;
                }
                for (si, seg) in contour.segments.iter().enumerate() {
                    let d = seg.distance_to_point(world_pt);
                    if d < best_d || (best.is_none() && d <= best_d) {
                        best_d = d;
                        best = Some(PickHit {
                            part_index: pi,
                            contour_index: ci,
                            segment_index: si,
                            distance_mm: d,
                        });
                    }
                }
            }
        }
        if best.is_some() {
            return best;
        }
        // Fallback: hit inside a raster engraving part's world bbox.
        for entry in self
            .tree
            .locate_in_envelope_intersecting(AABB::from_corners(world_pt, world_pt))
        {
            let pi = entry.part_index;
            if let Some(part) = parts.get(pi) {
                if let Some(r) = &part.raster {
                    let rb = r.world_bbox();
                    if world_pt[0] >= rb[0]
                        && world_pt[0] <= rb[2]
                        && world_pt[1] >= rb[1]
                        && world_pt[1] <= rb[3]
                    {
                        return Some(PickHit {
                            part_index: pi,
                            contour_index: 0,
                            segment_index: 0,
                            distance_mm: 0.0,
                        });
                    }
                }
            }
        }
        None
    }

    /// `O(log N + K)` marquee box selection:
    /// - `crossing = false` (Window, left-to-right drag): part bbox entirely inside `rect_mm`.
    /// - `crossing = true` (Crossing, right-to-left drag): part bbox intersects `rect_mm`.
    pub fn marquee_select(
        &self,
        parts: &[CanvasPart],
        rect_mm: [f64; 4],
        crossing: bool,
    ) -> Vec<usize> {
        let r = [
            rect_mm[0].min(rect_mm[2]),
            rect_mm[1].min(rect_mm[3]),
            rect_mm[0].max(rect_mm[2]),
            rect_mm[1].max(rect_mm[3]),
        ];
        let env = AABB::from_corners([r[0], r[1]], [r[2], r[3]]);
        let mut hits = Vec::new();
        for entry in self.tree.locate_in_envelope_intersecting(env) {
            let pi = entry.part_index;
            let Some(part) = parts.get(pi) else {
                continue;
            };
            let ok = if crossing {
                bbox_intersects(r, part.bbox)
            } else {
                bbox_contains(r, part.bbox)
            };
            if ok {
                hits.push(pi);
            }
        }
        hits.sort_unstable();
        hits.dedup();
        hits
    }

    /// Object snap within square window of half-size `tol_px * mm_per_px` (default `8.0 px`).
    /// Detects `End`, `Mid`, `Center`, `Quadrant`, segment-segment `Intersection`, and (when
    /// grid snap is enabled and no object snap is in range) `Grid`.
    /// Returns `None` immediately when `shift_held` is true (snap bypass).
    pub fn snap(
        &self,
        parts: &[CanvasPart],
        world_pt: [f64; 2],
        mm_per_px: f64,
        tol_px: f64,
        shift_held: bool,
        extra: &[([f64; 2], SnapKind)],
    ) -> Option<SnapHit> {
        self.snap_excluding(parts, world_pt, mm_per_px, tol_px, shift_held, extra, &[])
    }

    /// Object snap excluding any part whose `id` is listed in `exclude_part_ids`.
    #[allow(clippy::too_many_arguments)]
    pub fn snap_excluding(
        &self,
        parts: &[CanvasPart],
        world_pt: [f64; 2],
        mm_per_px: f64,
        tol_px: f64,
        shift_held: bool,
        extra: &[([f64; 2], SnapKind)],
        exclude_part_ids: &[u64],
    ) -> Option<SnapHit> {
        if shift_held {
            return None;
        }
        let tol_mm = tol_px * mm_per_px.max(1e-12);
        let mut best: Option<SnapHit> = None;

        let mut test = |q: [f64; 2], kind: SnapKind| {
            if (q[0] - world_pt[0]).abs() <= tol_mm && (q[1] - world_pt[1]).abs() <= tol_mm {
                let d = dist2d(q, world_pt);
                let replace = match best {
                    None => true,
                    Some(b) => {
                        if (d - b.distance_mm).abs() <= 1e-9 {
                            kind.priority() < b.kind.priority()
                        } else {
                            d < b.distance_mm
                        }
                    }
                };
                if replace {
                    best = Some(SnapHit {
                        point: q,
                        kind,
                        distance_mm: d,
                    });
                }
            }
        };

        for &(q, kind) in extra {
            test(q, kind);
        }

        let env = AABB::from_corners(
            [world_pt[0] - tol_mm, world_pt[1] - tol_mm],
            [world_pt[0] + tol_mm, world_pt[1] + tol_mm],
        );
        let bb_pad = tol_mm + 1e-9;
        let mut nearby_segs: Vec<(f64, CanvasSegment)> = Vec::new();
        for entry in self.tree.locate_in_envelope_intersecting(env) {
            let Some(part) = parts.get(entry.part_index) else {
                continue;
            };
            if !exclude_part_ids.is_empty() && exclude_part_ids.contains(&part.id) {
                continue;
            }
            for contour in &part.contours {
                let cbb = [
                    contour.bbox[0] - bb_pad,
                    contour.bbox[1] - bb_pad,
                    contour.bbox[2] + bb_pad,
                    contour.bbox[3] + bb_pad,
                ];
                if world_pt[0] < cbb[0]
                    || world_pt[0] > cbb[2]
                    || world_pt[1] < cbb[1]
                    || world_pt[1] > cbb[3]
                {
                    continue;
                }
                for seg in &contour.segments {
                    for (q, kind) in characteristic_points(seg) {
                        test(q, kind);
                    }
                    let sbb = seg.bbox();
                    if world_pt[0] >= sbb[0] - bb_pad
                        && world_pt[0] <= sbb[2] + bb_pad
                        && world_pt[1] >= sbb[1] - bb_pad
                        && world_pt[1] <= sbb[3] + bb_pad
                    {
                        nearby_segs.push((seg.distance_to_point(world_pt), *seg));
                    }
                }
            }
        }

        // Segment-segment intersections (line-line, line-arc, arc-arc) among nearby segments.
        if nearby_segs.len() > 64 {
            nearby_segs.sort_by(|a, b| a.0.total_cmp(&b.0));
            nearby_segs.truncate(64);
        }
        for i in 0..nearby_segs.len() {
            let a = nearby_segs[i].1;
            let abb = a.bbox();
            for j in (i + 1)..nearby_segs.len() {
                let b = nearby_segs[j].1;
                let bbb = b.bbox();
                let expanded_a = [abb[0] - 1e-7, abb[1] - 1e-7, abb[2] + 1e-7, abb[3] + 1e-7];
                if !bbox_intersects(expanded_a, bbb) {
                    continue;
                }
                for ip in segment_intersections(&a, &b) {
                    test(ip, SnapKind::Intersection);
                }
            }
        }

        // Lower-priority Grid snap only when no object snap is inside the snap window.
        if best.is_none() && self.grid_enabled {
            let step = self.grid_step_mm.unwrap_or_else(|| {
                let px_per_mm = 1.0 / mm_per_px.max(1e-12);
                crate::camera::ruler_step(px_per_mm, self.grid_unit, 56.0).0
            });
            if step.is_finite() && step > 1e-12 {
                let gx = (world_pt[0] / step).round_ties_even() * step;
                let gy = (world_pt[1] / step).round_ties_even() * step;
                if (gx - world_pt[0]).abs() <= tol_mm && (gy - world_pt[1]).abs() <= tol_mm {
                    best = Some(SnapHit {
                        point: [gx, gy],
                        kind: SnapKind::Grid,
                        distance_mm: dist2d([gx, gy], world_pt),
                    });
                }
            }
        }
        best
    }
}

/// Analytic bounded intersections between two `CanvasSegment`s (line-line, line-arc, arc-arc).
pub fn segment_intersections(a: &CanvasSegment, b: &CanvasSegment) -> Vec<[f64; 2]> {
    match (*a, *b) {
        (CanvasSegment::Line { p0: a0, p1: a1 }, CanvasSegment::Line { p0: b0, p1: b1 }) => {
            intersect_line_line(a0, a1, b0, b1).into_iter().collect()
        }
        (CanvasSegment::Line { p0, p1 }, arc @ CanvasSegment::Arc { .. })
        | (arc @ CanvasSegment::Arc { .. }, CanvasSegment::Line { p0, p1 }) => {
            intersect_line_arc(p0, p1, &arc)
        }
        (a_arc @ CanvasSegment::Arc { .. }, b_arc @ CanvasSegment::Arc { .. }) => {
            intersect_arc_arc(&a_arc, &b_arc)
        }
    }
}

fn intersect_line_line(a0: [f64; 2], a1: [f64; 2], b0: [f64; 2], b1: [f64; 2]) -> Option<[f64; 2]> {
    let x1 = a0[0];
    let y1 = a0[1];
    let x2 = a1[0];
    let y2 = a1[1];
    let x3 = b0[0];
    let y3 = b0[1];
    let x4 = b1[0];
    let y4 = b1[1];
    let denom = (x1 - x2) * (y3 - y4) - (y1 - y2) * (x3 - x4);
    if denom.abs() < 1e-12 {
        return None;
    }
    let t = ((x1 - x3) * (y3 - y4) - (y1 - y3) * (x3 - x4)) / denom;
    let u = ((x1 - x3) * (y1 - y2) - (y1 - y3) * (x1 - x2)) / denom;
    let eps = 1e-7;
    if (-eps..=1.0 + eps).contains(&t) && (-eps..=1.0 + eps).contains(&u) {
        Some([x1 + t * (x2 - x1), y1 + t * (y2 - y1)])
    } else {
        None
    }
}

fn point_on_arc_sweep(arc: &CanvasSegment, p: [f64; 2], tol: f64) -> bool {
    let CanvasSegment::Arc { center, ccw, .. } = *arc else {
        return false;
    };
    let Some((r, a0, sweep)) = arc.arc_sweep() else {
        return false;
    };
    if (dist2d(p, center) - r).abs() > tol {
        return false;
    }
    let ap = (p[1] - center[1]).atan2(p[0] - center[0]);
    let ang_tol = tol / r.max(1e-9) + 1e-7;
    let d = if ccw {
        let mut diff = ap - a0;
        while diff < -1e-12 {
            diff += std::f64::consts::TAU;
        }
        diff
    } else {
        let mut diff = a0 - ap;
        while diff < -1e-12 {
            diff += std::f64::consts::TAU;
        }
        diff
    };
    d <= sweep.abs() + ang_tol
}

fn intersect_line_arc(p0: [f64; 2], p1: [f64; 2], arc: &CanvasSegment) -> Vec<[f64; 2]> {
    let CanvasSegment::Arc { center, .. } = *arc else {
        return Vec::new();
    };
    let Some((r, _, _)) = arc.arc_sweep() else {
        return Vec::new();
    };
    let dx = p1[0] - p0[0];
    let dy = p1[1] - p0[1];
    let fx = p0[0] - center[0];
    let fy = p0[1] - center[1];
    let a = dx * dx + dy * dy;
    if a < 1e-18 {
        return Vec::new();
    }
    let b = 2.0 * (fx * dx + fy * dy);
    let c = fx * fx + fy * fy - r * r;
    let disc = b * b - 4.0 * a * c;
    if disc < -1e-9 * a {
        return Vec::new();
    }
    let sqrt_d = disc.max(0.0).sqrt();
    let t0 = (-b - sqrt_d) / (2.0 * a);
    let t1 = (-b + sqrt_d) / (2.0 * a);
    let eps = 1e-7;
    let mut out = Vec::with_capacity(2);
    for t in [t0, t1] {
        if (-eps..=1.0 + eps).contains(&t) {
            let p = [p0[0] + t * dx, p0[1] + t * dy];
            if point_on_arc_sweep(arc, p, 1e-6 * r.max(1.0) + 1e-6)
                && out.iter().all(|&prev| dist2d(prev, p) > 1e-7)
            {
                out.push(p);
            }
        }
    }
    out
}

fn intersect_arc_arc(a: &CanvasSegment, b: &CanvasSegment) -> Vec<[f64; 2]> {
    let (CanvasSegment::Arc { center: c1, .. }, CanvasSegment::Arc { center: c2, .. }) = (*a, *b)
    else {
        return Vec::new();
    };
    let (Some((r1, _, _)), Some((r2, _, _))) = (a.arc_sweep(), b.arc_sweep()) else {
        return Vec::new();
    };
    let d = dist2d(c1, c2);
    if d < 1e-9 || d > r1 + r2 + 1e-9 || d < (r1 - r2).abs() - 1e-9 {
        return Vec::new();
    }
    let aa = (r1 * r1 - r2 * r2 + d * d) / (2.0 * d);
    let h2 = (r1 * r1 - aa * aa).max(0.0);
    let h = h2.sqrt();
    let mx = c1[0] + aa * (c2[0] - c1[0]) / d;
    let my = c1[1] + aa * (c2[1] - c1[1]) / d;
    let tol = 1e-6 * r1.max(r2).max(1.0) + 1e-6;
    let candidates = if h < 1e-9 {
        vec![[mx, my]]
    } else {
        let ox = -h * (c2[1] - c1[1]) / d;
        let oy = h * (c2[0] - c1[0]) / d;
        vec![[mx + ox, my + oy], [mx - ox, my - oy]]
    };
    candidates
        .into_iter()
        .filter(|&p| point_on_arc_sweep(a, p, tol) && point_on_arc_sweep(b, p, tol))
        .collect()
}

/// Characteristic object-snap points for a segment, matching `rslaser/cad/snap.py`.
pub fn characteristic_points(seg: &CanvasSegment) -> Vec<([f64; 2], SnapKind)> {
    match *seg {
        CanvasSegment::Line { p0, p1 } => {
            let mut out = vec![(p0, SnapKind::End), (p1, SnapKind::End)];
            if dist2d(p0, p1) > 1e-9 {
                out.push((
                    [0.5 * (p0[0] + p1[0]), 0.5 * (p0[1] + p1[1])],
                    SnapKind::Mid,
                ));
            }
            out
        }
        CanvasSegment::Arc { p0, p1, center, .. } => {
            if seg.is_full_circle() {
                let r = dist2d(p0, center);
                vec![
                    (center, SnapKind::Center),
                    ([center[0] + r, center[1]], SnapKind::Quadrant),
                    ([center[0], center[1] + r], SnapKind::Quadrant),
                    ([center[0] - r, center[1]], SnapKind::Quadrant),
                    ([center[0], center[1] - r], SnapKind::Quadrant),
                ]
            } else {
                vec![
                    (p0, SnapKind::End),
                    (p1, SnapKind::End),
                    (seg.point_at(0.5), SnapKind::Mid),
                    (center, SnapKind::Center),
                ]
            }
        }
    }
}
