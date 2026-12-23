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
}

impl SpatialIndex {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn ensure_built(&mut self, scene: &CanvasScene) {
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
        if shift_held {
            return None;
        }
        let tol_mm = tol_px * mm_per_px.max(1e-12);
        let mut best: Option<SnapHit> = None;

        let mut test = |q: [f64; 2], kind: SnapKind| {
            if (q[0] - world_pt[0]).abs() <= tol_mm && (q[1] - world_pt[1]).abs() <= tol_mm {
                let d = dist2d(q, world_pt);
                if best.is_none_or(|b| d < b.distance_mm) {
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
        for entry in self.tree.locate_in_envelope_intersecting(env) {
            let Some(part) = parts.get(entry.part_index) else {
                continue;
            };
            for contour in &part.contours {
                let cbb = [
                    contour.bbox[0] - tol_mm,
                    contour.bbox[1] - tol_mm,
                    contour.bbox[2] + tol_mm,
                    contour.bbox[3] + tol_mm,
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
                }
            }
        }
        best
    }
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
