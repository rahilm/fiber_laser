//! Part + interior-hole hierarchy recognition, `i_overlay` conversion/offsetting,
//! orientation expansion, and rigid placement transforms.

use crate::model::{NestOptions, NestPart, NestSheet, Placement};
use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::float::overlay::FloatOverlay;
use i_overlay::mesh::float::outline::offset::OutlineOffset;
use i_overlay::mesh::float::style::{LineJoin, OutlineStyle};
use rslaser_geom::{flatten_points, point_in_polygon, segments_bbox};
use rslaser_model::{Arc, Contour, CoolPoint, Line, Part, Point, Segment, py312_fsum};
use rstar::{AABB, RTree, RTreeObject};
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

/// Type alias matching `i_overlay`'s multi-polygon with holes representation:
/// `shapes[s][0]` is the outer CCW contour, `shapes[s][1..]` are CW hole contours.
pub type IoRing = Vec<[f64; 2]>;
pub type IoShape = Vec<IoRing>;
pub type IoShapes = Vec<IoShape>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecognizedShape {
    pub outer: Contour,
    pub holes: Vec<Contour>,
    pub area: f64,
}

#[derive(Clone, Debug)]
struct RingEntry {
    idx: usize,
    abs_area: f64,
    bbox: [f64; 4],
    ring: Vec<Point>,
    contour: Contour,
}

#[derive(Clone, Debug)]
struct IndexedBBox {
    entry_pos: usize,
    min: [f64; 2],
    max: [f64; 2],
}

impl RTreeObject for IndexedBBox {
    type Envelope = AABB<[f64; 2]>;

    fn envelope(&self) -> Self::Envelope {
        AABB::from_corners(self.min, self.max)
    }
}

/// Flatten a contour to a deduplicated polygon ring (`[x, y]`, no closing duplicate).
pub fn contour_ring(c: &Contour, tol: f64) -> IoRing {
    let raw = flatten_points(c, tol.max(1e-4));
    let mut out: IoRing = Vec::with_capacity(raw.len());
    for p in raw {
        if let Some(last) = out.last() {
            let dx = p.x - last[0];
            let dy = p.y - last[1];
            if dx * dx + dy * dy <= 1e-18 {
                continue;
            }
        }
        out.push([p.x, p.y]);
    }
    if out.len() > 1 {
        let first = out[0];
        let last = *out.last().unwrap();
        let dx = first[0] - last[0];
        let dy = first[1] - last[1];
        if dx * dx + dy * dy <= 1e-18 {
            out.pop();
        }
    }
    out
}

/// Signed area of a ring (positive = CCW, negative = CW) using Neumaier summation.
pub fn signed_ring_area(ring: &[[f64; 2]]) -> f64 {
    if ring.len() < 3 {
        return 0.0;
    }
    let n = ring.len();
    0.5 * py312_fsum((0..n).map(|i| {
        let a = ring[i];
        let b = ring[(i + 1) % n];
        a[0] * b[1] - b[0] * a[1]
    }))
}

/// Ensure a ring has CCW winding (positive signed area).
pub fn ensure_ccw_ring(mut ring: IoRing) -> IoRing {
    if signed_ring_area(&ring) < 0.0 {
        ring.reverse();
    }
    ring
}

/// Ensure a ring has CW winding (negative signed area).
pub fn ensure_cw_ring(mut ring: IoRing) -> IoRing {
    if signed_ring_area(&ring) > 0.0 {
        ring.reverse();
    }
    ring
}

/// Remove consecutive vertices closer than `min_edge`, including wrap-around duplicate.
pub fn clean_ring(ring: &[[f64; 2]], min_edge: f64) -> IoRing {
    let min_sq = min_edge * min_edge;
    let mut out: IoRing = Vec::with_capacity(ring.len());
    for &p in ring {
        if !p[0].is_finite() || !p[1].is_finite() {
            continue;
        }
        if let Some(&last) = out.last() {
            let dx = p[0] - last[0];
            let dy = p[1] - last[1];
            if dx * dx + dy * dy <= min_sq {
                continue;
            }
        }
        out.push(p);
    }
    while out.len() > 2 {
        let a = out[0];
        let b = *out.last().unwrap();
        let dx = a[0] - b[0];
        let dy = a[1] - b[1];
        if dx * dx + dy * dy <= min_sq {
            out.pop();
        } else {
            break;
        }
    }
    // Strip strictly collinear consecutive triples
    if out.len() >= 3 {
        let mut simplified = Vec::with_capacity(out.len());
        let n = out.len();
        for i in 0..n {
            let prev = out[(i + n - 1) % n];
            let curr = out[i];
            let next = out[(i + 1) % n];
            let v1x = curr[0] - prev[0];
            let v1y = curr[1] - prev[1];
            let v2x = next[0] - curr[0];
            let v2y = next[1] - curr[1];
            let cross = (v1x * v2y - v1y * v2x).abs();
            let l1 = (v1x * v1x + v1y * v1y).sqrt();
            let l2 = (v2x * v2x + v2y * v2y).sqrt();
            if l1 * l2 > 0.0 && cross <= 1e-10 * l1 * l2 && (v1x * v2x + v1y * v2y) >= 0.0 {
                continue;
            }
            simplified.push(curr);
        }
        if simplified.len() >= 3 {
            out = simplified;
        }
    }
    out
}

/// Convert a ring of `[x, y]` points back into a `Contour` of `Line` segments.
pub fn ring_to_contour(ring: &[[f64; 2]], closed: bool) -> Contour {
    if ring.len() < 2 {
        return Contour::new(Vec::new(), closed);
    }
    let mut segs = Vec::with_capacity(if closed { ring.len() } else { ring.len() - 1 });
    for i in 0..(ring.len() - 1) {
        segs.push(Segment::Line(Line::new(
            Point::new(ring[i][0], ring[i][1]),
            Point::new(ring[i + 1][0], ring[i + 1][1]),
        )));
    }
    if closed && ring.len() >= 3 {
        let last = *ring.last().unwrap();
        let first = ring[0];
        if (last[0] - first[0]).hypot(last[1] - first[1]) > 1e-12 {
            segs.push(Segment::Line(Line::new(
                Point::new(last[0], last[1]),
                Point::new(first[0], first[1]),
            )));
        }
    }
    Contour::new(segs, closed)
}

/// Compute exact area-weighted bbox of a ring: `[min_x, min_y, max_x, max_y]`.
pub fn ring_bbox(ring: &[[f64; 2]]) -> [f64; 4] {
    if ring.is_empty() {
        return [0.0, 0.0, 0.0, 0.0];
    }
    let mut min_x = ring[0][0];
    let mut min_y = ring[0][1];
    let mut max_x = ring[0][0];
    let mut max_y = ring[0][1];
    for p in &ring[1..] {
        if p[0] < min_x {
            min_x = p[0];
        }
        if p[1] < min_y {
            min_y = p[1];
        }
        if p[0] > max_x {
            max_x = p[0];
        }
        if p[1] > max_y {
            max_y = p[1];
        }
    }
    [min_x, min_y, max_x, max_y]
}

/// Combined bbox of `IoShapes`.
pub fn shapes_bbox(shapes: &IoShapes) -> Option<[f64; 4]> {
    let mut any = false;
    let mut bb = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    for s in shapes {
        if let Some(outer) = s.first() {
            for p in outer {
                any = true;
                bb[0] = bb[0].min(p[0]);
                bb[1] = bb[1].min(p[1]);
                bb[2] = bb[2].max(p[0]);
                bb[3] = bb[3].max(p[1]);
            }
        }
    }
    any.then_some(bb)
}

/// Net area of a single `IoShape` (outer minus holes).
pub fn shape_area(shape: &IoShape) -> f64 {
    if shape.is_empty() {
        return 0.0;
    }
    let outer = signed_ring_area(&shape[0]).abs();
    let holes = py312_fsum(shape[1..].iter().map(|h| signed_ring_area(h).abs()));
    (outer - holes).max(0.0)
}

/// Net area of `IoShapes`.
pub fn shapes_area(shapes: &IoShapes) -> f64 {
    py312_fsum(shapes.iter().map(shape_area))
}

/// Area-weighted centroid of a ring.
pub fn ring_centroid(ring: &[[f64; 2]]) -> (f64, f64) {
    if ring.is_empty() {
        return (0.0, 0.0);
    }
    if ring.len() < 3 {
        let sx = py312_fsum(ring.iter().map(|p| p[0]));
        let sy = py312_fsum(ring.iter().map(|p| p[1]));
        let n = ring.len() as f64;
        return (sx / n, sy / n);
    }
    let n = ring.len();
    let a2 = py312_fsum((0..n).map(|i| {
        let a = ring[i];
        let b = ring[(i + 1) % n];
        a[0] * b[1] - b[0] * a[1]
    }));
    if a2.abs() < 1e-12 {
        let bb = ring_bbox(ring);
        return (0.5 * (bb[0] + bb[2]), 0.5 * (bb[1] + bb[3]));
    }
    let cx = py312_fsum((0..n).map(|i| {
        let a = ring[i];
        let b = ring[(i + 1) % n];
        (a[0] + b[0]) * (a[0] * b[1] - b[0] * a[1])
    })) / (3.0 * a2);
    let cy = py312_fsum((0..n).map(|i| {
        let a = ring[i];
        let b = ring[(i + 1) % n];
        (a[1] + b[1]) * (a[0] * b[1] - b[0] * a[1])
    })) / (3.0 * a2);
    (cx, cy)
}

/// Area-weighted centroid of `IoShapes`.
pub fn shapes_centroid(shapes: &IoShapes) -> (f64, f64) {
    let mut areas = Vec::new();
    let mut cxs = Vec::new();
    let mut cys = Vec::new();
    for shape in shapes {
        for (k, ring) in shape.iter().enumerate() {
            let a = signed_ring_area(ring).abs();
            if a <= 1e-12 {
                continue;
            }
            let sign = if k == 0 { 1.0 } else { -1.0 };
            let (cx, cy) = ring_centroid(ring);
            areas.push(sign * a);
            cxs.push(sign * a * cx);
            cys.push(sign * a * cy);
        }
    }
    let tot = py312_fsum(areas.iter().copied());
    if tot.abs() <= 1e-12 {
        if let Some(bb) = shapes_bbox(shapes) {
            return (0.5 * (bb[0] + bb[2]), 0.5 * (bb[1] + bb[3]));
        }
        return (0.0, 0.0);
    }
    (
        py312_fsum(cxs.iter().copied()) / tot,
        py312_fsum(cys.iter().copied()) / tot,
    )
}

/// Point-in-ring test (odd-even ray casting) using `[f64; 2]`.
pub fn point_in_ring(p: [f64; 2], ring: &[[f64; 2]]) -> bool {
    let n = ring.len();
    if n < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let a = ring[i];
        let b = ring[j];
        if (a[1] > p[1]) != (b[1] > p[1]) {
            let x = a[0] + (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]);
            if p[0] < x {
                inside = !inside;
            }
        }
        j = i;
    }
    inside
}

/// Point inside `IoShape` (inside outer and outside all holes).
pub fn point_in_io_shape(p: [f64; 2], shape: &IoShape) -> bool {
    if shape.is_empty() || !point_in_ring(p, &shape[0]) {
        return false;
    }
    !shape[1..].iter().any(|h| point_in_ring(p, h))
}

/// Point inside any shape of `IoShapes`.
pub fn point_in_io_shapes(p: [f64; 2], shapes: &IoShapes) -> bool {
    shapes.iter().any(|s| point_in_io_shape(p, s))
}

/// Recognize outer-part / interior-hole hierarchy from flat contours using even-odd containment
/// depth (`depth 0` outer, `depth 1` hole, `depth 2` island inside a hole, ...).
/// Uses an `rstar::RTree` for fast bounding-box candidate lookup.
pub fn recognize_shapes(contours: &[Contour]) -> Vec<RecognizedShape> {
    let tol = 0.05;
    let mut entries: Vec<RingEntry> = Vec::new();
    for (idx, c) in contours.iter().enumerate() {
        if !c.closed || c.segments.is_empty() {
            continue;
        }
        let ring2 = contour_ring(c, tol);
        if ring2.len() < 3 {
            continue;
        }
        let area = signed_ring_area(&ring2).abs();
        if area <= 1e-9 {
            continue;
        }
        let bbox = ring_bbox(&ring2);
        let ring = ring2.into_iter().map(|p| Point::new(p[0], p[1])).collect();
        entries.push(RingEntry {
            idx,
            abs_area: area,
            bbox,
            ring,
            contour: c.clone(),
        });
    }

    // Sort descending by area; break ties stably by original index.
    entries.sort_by(|a, b| {
        b.abs_area
            .total_cmp(&a.abs_area)
            .then_with(|| a.idx.cmp(&b.idx))
    });

    let mut tree: RTree<IndexedBBox> = RTree::new();
    let mut depth = vec![0usize; entries.len()];
    let mut parent: Vec<Option<usize>> = vec![None; entries.len()];

    for i in 0..entries.len() {
        let e = &entries[i];
        let query = AABB::from_corners([e.bbox[0], e.bbox[1]], [e.bbox[2], e.bbox[3]]);
        // Find all previously inserted (larger-or-equal area) contours whose bbox contains ours.
        let mut best_parent: Option<usize> = None;
        for cand in tree.locate_in_envelope_intersecting(query) {
            let j = cand.entry_pos;
            let p = &entries[j];
            if p.abs_area <= e.abs_area + 1e-9 {
                continue;
            }
            if p.bbox[0] > e.bbox[0] + 1e-6
                || p.bbox[1] > e.bbox[1] + 1e-6
                || p.bbox[2] < e.bbox[2] - 1e-6
                || p.bbox[3] < e.bbox[3] - 1e-6
            {
                continue;
            }
            // Test representative vertex (or centroid if vertex lies on edge).
            let mut inside = false;
            for &pt in &e.ring {
                if point_in_polygon(pt, &p.ring) {
                    inside = true;
                    break;
                }
            }
            if !inside {
                // Fallback to bbox center if all vertices touch boundary
                let c = Point::new(0.5 * (e.bbox[0] + e.bbox[2]), 0.5 * (e.bbox[1] + e.bbox[3]));
                if point_in_polygon(c, &p.ring) {
                    inside = true;
                }
            }
            if inside {
                match best_parent {
                    None => best_parent = Some(j),
                    Some(cur) => {
                        if p.abs_area < entries[cur].abs_area {
                            best_parent = Some(j);
                        }
                    }
                }
            }
        }
        if let Some(pj) = best_parent {
            parent[i] = Some(pj);
            depth[i] = depth[pj] + 1;
        }
        tree.insert(IndexedBBox {
            entry_pos: i,
            min: [e.bbox[0], e.bbox[1]],
            max: [e.bbox[2], e.bbox[3]],
        });
    }

    // Build RecognizedShape for every even-depth entry and attach direct odd-depth children as holes.
    let mut entry_to_shape: Vec<Option<usize>> = vec![None; entries.len()];
    let mut shapes: Vec<RecognizedShape> = Vec::new();
    let mut hole_areas: Vec<Vec<f64>> = Vec::new();

    for i in 0..entries.len() {
        if (depth[i] & 1) == 0 {
            let sidx = shapes.len();
            entry_to_shape[i] = Some(sidx);
            shapes.push(RecognizedShape {
                outer: entries[i].contour.clone(),
                holes: Vec::new(),
                area: entries[i].abs_area,
            });
            hole_areas.push(Vec::new());
        } else if let Some(pj) = parent[i]
            && let Some(sidx) = entry_to_shape[pj]
        {
            shapes[sidx].holes.push(entries[i].contour.clone());
            hole_areas[sidx].push(entries[i].abs_area);
        }
    }

    for (sidx, shape) in shapes.iter_mut().enumerate() {
        if !hole_areas[sidx].is_empty() {
            let outer_a = shape.area;
            let ha = py312_fsum(hole_areas[sidx].iter().copied());
            shape.area = (outer_a - ha).max(0.0);
        }
    }

    shapes
}

/// Recognize outer-part / interior-hole shapes inside a single [`Part`].
pub fn part_to_shapes(part: &Part) -> Vec<RecognizedShape> {
    recognize_shapes(&part.contours)
}

/// Convert a set of `Part`s into clean `i_overlay` `IoShapes` using even-odd fill rule.
pub fn parts_to_io_shapes(parts: &[Part], tol: f64) -> IoShapes {
    let mut rings: Vec<IoRing> = Vec::new();
    for p in parts {
        for c in &p.contours {
            if c.segments.is_empty() {
                continue;
            }
            let r = contour_ring(c, tol);
            if c.closed && r.len() >= 3 && signed_ring_area(&r).abs() > 1e-9 {
                rings.push(ensure_ccw_ring(r));
            }
        }
    }
    if rings.is_empty() {
        return Vec::new();
    }
    FloatOverlay::<[f64; 2], i64>::from_subj(&rings)
        .overlay(OverlayRule::Subject, FillRule::EvenOdd)
}

/// Offset `IoShapes` by `delta` (`> 0` expands solids and shrinks holes; `< 0` shrinks solids and
/// expands holes). Uses round joins when `round == true` (clearance inflation) and miter joins
/// when `round == false` (rectangular margins).
pub fn offset_io_shapes(shapes: &IoShapes, delta: f64, round: bool) -> IoShapes {
    if shapes.is_empty() || delta.abs() <= 1e-9 {
        return shapes.clone();
    }
    let join = if round {
        LineJoin::Round(0.25)
    } else {
        LineJoin::Miter(0.15)
    };
    let style = OutlineStyle::new(delta).line_join(join);
    shapes.outline_as::<i64>(&style)
}

/// Boolean union of multiple `IoShapes` slices.
pub fn union_io_shapes(list: &[IoShapes]) -> IoShapes {
    let mut acc: IoShapes = Vec::new();
    for s in list {
        if s.is_empty() {
            continue;
        }
        if acc.is_empty() {
            acc = s.clone();
        } else {
            acc = FloatOverlay::<[f64; 2], i64>::from_subj_and_clip(&acc, s)
                .overlay(OverlayRule::Union, FillRule::EvenOdd);
        }
    }
    acc
}

/// Boolean difference `subj - clip`.
pub fn diff_io_shapes(subj: &IoShapes, clip: &IoShapes) -> IoShapes {
    if subj.is_empty() {
        return Vec::new();
    }
    if clip.is_empty() {
        return subj.clone();
    }
    FloatOverlay::<[f64; 2], i64>::from_subj_and_clip(subj, clip)
        .overlay(OverlayRule::Difference, FillRule::EvenOdd)
}

/// Build the full sheet region (outer minus holes) and usable region (deflated by `margin`).
pub fn sheet_io_shapes(sheet: &NestSheet, margin: f64, tol: f64) -> (IoShapes, IoShapes) {
    let outer_ring = if let Some(ref b) = sheet.boundary {
        let r = contour_ring(b, tol);
        if r.len() >= 3 && signed_ring_area(&r).abs() > 1e-9 {
            ensure_ccw_ring(r)
        } else {
            rect_ring(0.0, 0.0, sheet.width, sheet.height)
        }
    } else {
        rect_ring(0.0, 0.0, sheet.width, sheet.height)
    };
    let mut full: IoShapes = vec![vec![outer_ring]];
    if !sheet.holes.is_empty() {
        let mut hole_rings: IoShapes = Vec::new();
        for h in &sheet.holes {
            let r = contour_ring(h, tol);
            if r.len() >= 3 && signed_ring_area(&r).abs() > 1e-9 {
                hole_rings.push(vec![ensure_ccw_ring(r)]);
            }
        }
        if !hole_rings.is_empty() {
            full = diff_io_shapes(&full, &hole_rings);
        }
    }
    let usable = if margin > 1e-9 {
        offset_io_shapes(&full, -margin, false)
    } else {
        full.clone()
    };
    (full, usable)
}

/// Build a CCW rectangle ring `[x0,y0] -> [x1,y0] -> [x1,y1] -> [x0,y1]`.
pub fn rect_ring(x0: f64, y0: f64, x1: f64, y1: f64) -> IoRing {
    vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1]]
}

/// Normalize angle in degrees into `[0.0, 360.0)` with `-0.0` cleared.
pub fn norm_angle_deg(deg: f64) -> f64 {
    let mut a = deg.rem_euclid(360.0);
    if a >= 360.0 - 1e-12 || a.abs() < 1e-12 {
        a = 0.0;
    }
    a
}

/// Discrete `(angle_deg, mirrored)` orientations allowed for `part`.
pub fn allowed_orientations(part: &NestPart, opts: &NestOptions) -> Vec<(f64, bool)> {
    let mut angles: Vec<f64> = Vec::new();
    if !part.rotations_deg.is_empty() {
        for &a in &part.rotations_deg {
            if !a.is_finite() {
                continue;
            }
            let na = norm_angle_deg(a);
            if !angles.iter().any(|&x| (x - na).abs() < 1e-6) {
                angles.push(na);
            }
        }
    } else {
        let step = opts.rotation_step_deg;
        if step.is_finite() && step > 0.0 && step < 360.0 {
            let n = ((360.0 / step).round_ties_even() as usize).max(1);
            for i in 0..n {
                let a = (i as f64) * step;
                if a < 360.0 - 1e-9 {
                    let na = norm_angle_deg(a);
                    if !angles.iter().any(|&x| (x - na).abs() < 1e-6) {
                        angles.push(na);
                    }
                }
            }
        }
    }
    if angles.is_empty() {
        angles.push(0.0);
    }
    let mirrors: &[bool] = if part.allow_mirror {
        &[false, true]
    } else {
        &[false]
    };
    let mut out = Vec::with_capacity(angles.len() * mirrors.len());
    for &m in mirrors {
        for &a in &angles {
            out.push((a, m));
        }
    }
    out
}

/// Transform a `[f64; 2]` point by `(angle_deg, mirrored, tx, ty)`.
#[inline]
pub fn orient_xy(p: [f64; 2], angle_deg: f64, mirrored: bool) -> [f64; 2] {
    let px = if mirrored { -p[0] } else { p[0] };
    let py = p[1];
    let rad = angle_deg * (PI / 180.0);
    let c = rad.cos();
    let s = rad.sin();
    [px * c - py * s, px * s + py * c]
}

/// Transform `IoShapes` by `mirror` -> `rotate(angle_deg)` -> `translate(tx, ty)`.
pub fn transform_io_shapes(
    shapes: &IoShapes,
    angle_deg: f64,
    mirrored: bool,
    tx: f64,
    ty: f64,
) -> IoShapes {
    let rad = angle_deg * (PI / 180.0);
    let c = rad.cos();
    let s = rad.sin();
    shapes
        .iter()
        .map(|shape| {
            shape
                .iter()
                .map(|ring| {
                    let mut r: IoRing = ring
                        .iter()
                        .map(|&p| {
                            let px = if mirrored { -p[0] } else { p[0] };
                            [px * c - p[1] * s + tx, px * s + p[1] * c + ty]
                        })
                        .collect();
                    // Preserve canonical CCW outer / CW hole orientation after reflection.
                    if mirrored {
                        r.reverse();
                    }
                    r
                })
                .collect()
        })
        .collect()
}

/// Transform a `Contour` by `Placement` (`mirror x -> -x`, rotate CCW `angle_deg`, translate).
/// Flips `Arc::ccw` under mirror so the drawn curve is the exact mirror image.
pub fn transform_contour(c: &Contour, pl: &Placement) -> Contour {
    let segs: Vec<Segment> = c
        .segments
        .iter()
        .map(|s| match s {
            Segment::Line(l) => Segment::Line(Line::new(pl.apply(l.start), pl.apply(l.end))),
            Segment::Arc(a) => Segment::Arc(Arc::new(
                pl.apply(a.start),
                pl.apply(a.end),
                pl.apply(a.center),
                a.ccw != pl.mirrored,
            )),
        })
        .collect();
    let mut out = Contour::new(segs, c.closed);
    out.layer = c.layer;
    out.craft = c.craft.clone();
    out.extra = c.extra.clone();
    out
}

/// Deep-clone and transform a `Part` by `Placement`.
pub fn transform_part(part: &Part, pl: &Placement) -> Part {
    let mut q = part.clone();
    q.contours = part
        .contours
        .iter()
        .map(|c| transform_contour(c, pl))
        .collect();
    q.craft.cool_points = q
        .craft
        .cool_points
        .iter()
        .map(|cp| match cp {
            CoolPoint::Point(p) => CoolPoint::Point(pl.apply(*p)),
            CoolPoint::ArcLength(s) => CoolPoint::ArcLength(*s),
        })
        .collect();
    q.selected = false;
    q
}

/// Exact bounding box of a `NestPart`'s contours (or `[0,0,0,0]` if empty).
pub fn part_bbox(parts: &[Part]) -> Option<[f64; 4]> {
    let mut any = false;
    let mut bb = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    for p in parts {
        for c in &p.contours {
            if c.segments.is_empty() {
                continue;
            }
            let cb = segments_bbox(&c.segments);
            any = true;
            bb[0] = bb[0].min(cb.min.x);
            bb[1] = bb[1].min(cb.min.y);
            bb[2] = bb[2].max(cb.max.x);
            bb[3] = bb[3].max(cb.max.y);
        }
    }
    any.then_some(bb)
}
