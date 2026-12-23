//! `i_overlay`-backed skeleton scrap cut-up lines, remnant separation cuts, and remnant
//! sheet classification.

use crate::model::{NestGravity, NestPart, NestSheet, SheetLayout};
use crate::shapes::{
    IoShape, IoShapes, contour_ring, diff_io_shapes, ensure_ccw_ring, offset_io_shapes,
    ring_to_contour, shape_area, shapes_bbox, sheet_io_shapes, signed_ring_area, transform_contour,
    union_io_shapes,
};
use i_overlay::core::fill_rule::FillRule;
use i_overlay::float::clip::FloatClip;
use i_overlay::string::clip::ClipRule;
use rslaser_model::{Contour, Line, Point};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemnantClass {
    pub contour: Contour,
    pub area_mm2: f64,
    pub reusable: bool,
}

/// Compute remaining sheet skeleton: `sheet - union(inflated(filled_placed_parts))`.
fn compute_skeleton(
    sheet: &NestSheet,
    layout: &SheetLayout,
    parts: &[NestPart],
    keep_off_mm: f64,
) -> (IoShapes, Option<[f64; 4]>) {
    let tol = 0.05;
    let (sheet_full, _) = sheet_io_shapes(sheet, 0.0, tol);
    let bounds = shapes_bbox(&sheet_full);
    if sheet_full.is_empty() {
        return (Vec::new(), bounds);
    }

    let parts_by_id: BTreeMap<usize, &NestPart> = parts.iter().map(|p| (p.id, p)).collect();
    let mut filled_parts: Vec<IoShapes> = Vec::new();
    for pl in &layout.placements {
        let Some(np) = parts_by_id.get(&pl.part_id) else {
            continue;
        };
        for p in &np.parts {
            for c in &p.contours {
                if !c.closed || c.segments.is_empty() {
                    continue;
                }
                let tc = transform_contour(c, pl);
                let ring = contour_ring(&tc, tol);
                if ring.len() >= 3 && signed_ring_area(&ring).abs() > 1e-6 {
                    filled_parts.push(vec![vec![ensure_ccw_ring(ring)]]);
                }
            }
        }
    }

    let merged = union_io_shapes(&filled_parts);
    let inflated = if keep_off_mm > 1e-6 && !merged.is_empty() {
        offset_io_shapes(&merged, keep_off_mm, false)
    } else {
        merged
    };
    let skeleton = diff_io_shapes(&sheet_full, &inflated);
    (skeleton, bounds)
}

/// Generate axis-aligned scrap cut-up grid lines clipped cleanly against the remaining sheet
/// skeleton via `i_overlay::float::clip::FloatClip`.
pub fn skeleton_cut_lines(
    sheet: &NestSheet,
    layout: &SheetLayout,
    parts: &[NestPart],
    grid_mm: f64,
) -> Vec<Line> {
    if !grid_mm.is_finite() || grid_mm <= 0.0 {
        return Vec::new();
    }
    let pitch = grid_mm.max(0.5);
    let keep_off = 0.1; // half default laser kerf (0.2 mm)
    let (skeleton, bounds) = compute_skeleton(sheet, layout, parts, keep_off);
    let Some([x0, y0, x1, y1]) = bounds else {
        return Vec::new();
    };
    if skeleton.is_empty() {
        return Vec::new();
    }

    let clip_rule = ClipRule {
        invert: false,
        boundary_included: false,
    };
    let min_len = (pitch * 0.05).clamp(1e-3, 1.0);
    let mut lines: Vec<Line> = Vec::new();

    // Vertical grid lines
    let mut x = x0 + pitch;
    while x < x1 - 1e-6 {
        let seg = vec![[x, y0 - 1.0], [x, y1 + 1.0]];
        let clipped = seg.clip_by_as::<i64>(&skeleton, FillRule::EvenOdd, clip_rule);
        for path in clipped {
            for win in path.windows(2) {
                let l = Line::new(
                    Point::new(win[0][0], win[0][1]),
                    Point::new(win[1][0], win[1][1]),
                );
                if l.length() >= min_len {
                    lines.push(l);
                }
            }
        }
        x += pitch;
    }

    // Horizontal grid lines
    let mut y = y0 + pitch;
    while y < y1 - 1e-6 {
        let seg = vec![[x0 - 1.0, y], [x1 + 1.0, y]];
        let clipped = seg.clip_by_as::<i64>(&skeleton, FillRule::EvenOdd, clip_rule);
        for path in clipped {
            for win in path.windows(2) {
                let l = Line::new(
                    Point::new(win[0][0], win[0][1]),
                    Point::new(win[1][0], win[1][1]),
                );
                if l.length() >= min_len {
                    lines.push(l);
                }
            }
        }
        y += pitch;
    }

    lines
}

/// Generate a straight remnant separation cut across the sheet freeing the unused right strip
/// (when its width meets `min_remnant_width`), clipped against the sheet outline.
pub fn remnant_separation_lines(
    sheet: &NestSheet,
    layout: &SheetLayout,
    parts: &[NestPart],
    min_remnant_width: f64,
    kerf_mm: f64,
) -> Vec<Line> {
    if layout.placements.is_empty() {
        return Vec::new();
    }
    let tol = 0.05;
    let (sheet_full, _) = sheet_io_shapes(sheet, 0.0, tol);
    let Some([x0, y0, x1, y1]) = shapes_bbox(&sheet_full) else {
        return Vec::new();
    };
    let parts_by_id: BTreeMap<usize, &NestPart> = parts.iter().map(|p| (p.id, p)).collect();
    let mut max_part_x = x0;
    for pl in &layout.placements {
        if let Some(np) = parts_by_id.get(&pl.part_id) {
            for p in &np.parts {
                for c in &p.contours {
                    let tc = transform_contour(c, pl);
                    let bb = tc.bbox(tol);
                    if bb.max.x > max_part_x {
                        max_part_x = bb.max.x;
                    }
                }
            }
        }
    }
    let cut_x = max_part_x + kerf_mm.max(0.0) * 0.5 + 1.0;
    if cut_x >= x1 || (x1 - cut_x) < min_remnant_width.max(1.0) {
        return Vec::new();
    }
    let line = vec![[cut_x, y0 - 1.0], [cut_x, y1 + 1.0]];
    let clip_rule = ClipRule {
        invert: false,
        boundary_included: false,
    };
    let mut out = Vec::new();
    for path in line.clip_by_as::<i64>(&sheet_full, FillRule::EvenOdd, clip_rule) {
        for win in path.windows(2) {
            let l = Line::new(
                Point::new(win[0][0], win[0][1]),
                Point::new(win[1][0], win[1][1]),
            );
            if l.length() >= 1.0 {
                out.push(l);
            }
        }
    }
    out
}

/// Compute gap-aware cut-up line coordinates in `[lo, hi]` spaced at most `pitch` apart,
/// preferring the midpoint of free intervals between occupied part projections `blocks`.
/// Direct port of Python `rslaser.nest.skeleton._gap_positions`.
pub fn gap_positions(lo: f64, hi: f64, pitch: f64, blocks: &[(f64, f64)]) -> Vec<f64> {
    if !pitch.is_finite() || pitch <= 0.0 || hi <= lo + pitch + 1e-6 {
        return Vec::new();
    }
    let mut filtered: Vec<(f64, f64)> = blocks
        .iter()
        .copied()
        .filter(|&(b0, b1)| b1 > lo && b0 < hi)
        .collect();
    filtered.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));

    let mut free: Vec<(f64, f64)> = Vec::new();
    let mut cur = lo;
    for (b0, b1) in filtered {
        if b0 > cur {
            free.push((cur, b0));
        }
        cur = cur.max(b1);
    }
    if cur < hi {
        free.push((cur, hi));
    }
    let mids: Vec<f64> = free
        .into_iter()
        .filter(|&(a, b)| b - a > 1e-6)
        .map(|(a, b)| 0.5 * (a + b))
        .collect();

    let mut out = Vec::new();
    let mut last = lo;
    while hi - last > pitch + 1e-6 {
        let target = last + pitch;
        let next = mids
            .iter()
            .copied()
            .filter(|&m| m > last + 0.25 * pitch && m <= target + 1e-9)
            .reduce(f64::max)
            .unwrap_or(target);
        out.push(next);
        last = next;
    }
    out
}

/// Generate `"gaps"` mode skeleton scrap cut-up lines matching Python `rslaser.nest.skeleton`:
/// lines shift into free columns/rows between parts (keeping `pitch_mm` as max piece size),
/// stop `kerf_mm / 2 + clearance_mm` from part outlines, and exclude any separated `remnant`.
#[allow(clippy::too_many_arguments)]
pub fn skeleton_gap_cut_lines(
    sheet: &NestSheet,
    layout: &SheetLayout,
    parts: &[NestPart],
    pitch_mm: f64,
    clearance_mm: f64,
    kerf_mm: f64,
    min_length_mm: f64,
    remnant_exclude: Option<&IoShape>,
) -> Vec<Line> {
    if !pitch_mm.is_finite() || pitch_mm <= 0.0 {
        return Vec::new();
    }
    let tol = 0.05;
    let pitch = pitch_mm.max(10.0);
    let half_kerf = kerf_mm.max(0.0) * 0.5;
    let keep_off = half_kerf + clearance_mm.max(0.0);
    let min_len = min_length_mm.max(0.0);

    let (sheet_full, _) = sheet_io_shapes(sheet, 0.0, tol);
    let Some([x0, y0, x1, y1]) = shapes_bbox(&sheet_full) else {
        return Vec::new();
    };

    let parts_by_id: BTreeMap<usize, &NestPart> = parts.iter().map(|p| (p.id, p)).collect();
    let mut filled_parts: Vec<IoShapes> = Vec::new();
    let mut x_blocks: Vec<(f64, f64)> = Vec::new();
    let mut y_blocks: Vec<(f64, f64)> = Vec::new();
    for pl in &layout.placements {
        let Some(np) = parts_by_id.get(&pl.part_id) else {
            continue;
        };
        for p in &np.parts {
            for c in &p.contours {
                if !c.closed || c.segments.is_empty() {
                    continue;
                }
                let tc = transform_contour(c, pl);
                let ring = contour_ring(&tc, tol);
                if ring.len() >= 3 && signed_ring_area(&ring).abs() > 1e-6 {
                    let s: IoShapes = vec![vec![ensure_ccw_ring(ring)]];
                    if let Some(bb) = shapes_bbox(&s) {
                        x_blocks.push((bb[0] - keep_off, bb[2] + keep_off));
                        y_blocks.push((bb[1] - keep_off, bb[3] + keep_off));
                    }
                    filled_parts.push(s);
                }
            }
        }
    }

    let merged = union_io_shapes(&filled_parts);
    let mut region = if keep_off > 1e-6 && !merged.is_empty() {
        diff_io_shapes(&sheet_full, &offset_io_shapes(&merged, keep_off, false))
    } else if !merged.is_empty() {
        diff_io_shapes(&sheet_full, &merged)
    } else {
        sheet_full
    };
    if let Some(rem) = remnant_exclude
        && !rem.is_empty()
    {
        let rem_shapes: IoShapes = vec![rem.clone()];
        let inflated_rem = if half_kerf > 1e-6 {
            offset_io_shapes(&rem_shapes, half_kerf, false)
        } else {
            rem_shapes
        };
        region = diff_io_shapes(&region, &inflated_rem);
    }
    if region.is_empty() {
        return Vec::new();
    }

    let xs = if !x_blocks.is_empty() {
        gap_positions(x0, x1, pitch, &x_blocks)
    } else {
        let mut v = Vec::new();
        let mut x = x0 + pitch;
        while x < x1 - 1e-6 {
            v.push(x);
            x += pitch;
        }
        v
    };
    let ys = if !y_blocks.is_empty() {
        gap_positions(y0, y1, pitch, &y_blocks)
    } else {
        let mut v = Vec::new();
        let mut y = y0 + pitch;
        while y < y1 - 1e-6 {
            v.push(y);
            y += pitch;
        }
        v
    };

    let clip_rule = ClipRule {
        invert: false,
        boundary_included: false,
    };
    let mut lines = Vec::new();
    for x in xs {
        let seg = vec![[x, y0 - 1.0], [x, y1 + 1.0]];
        for path in seg.clip_by_as::<i64>(&region, FillRule::EvenOdd, clip_rule) {
            for win in path.windows(2) {
                let l = Line::new(
                    Point::new(win[0][0], win[0][1]),
                    Point::new(win[1][0], win[1][1]),
                );
                if l.length() >= min_len {
                    lines.push(l);
                }
            }
        }
    }
    for y in ys {
        let seg = vec![[x0 - 1.0, y], [x1 + 1.0, y]];
        for path in seg.clip_by_as::<i64>(&region, FillRule::EvenOdd, clip_rule) {
            for win in path.windows(2) {
                let l = Line::new(
                    Point::new(win[0][0], win[0][1]),
                    Point::new(win[1][0], win[1][1]),
                );
                if l.length() >= min_len {
                    lines.push(l);
                }
            }
        }
    }
    lines
}

/// Compute a straight remnant separation cut along the free side opposite `gravity` AND the
/// separated remnant polygon (`IoShape`: `[outer_ccw, hole1_cw, ...]`).
pub fn remnant_cut_and_polygon(
    sheet: &NestSheet,
    layout: &SheetLayout,
    parts: &[NestPart],
    gravity: NestGravity,
    min_remnant_width: f64,
    kerf_mm: f64,
) -> Option<(Line, IoShape)> {
    let tol = 0.05;
    let (sheet_full, _) = sheet_io_shapes(sheet, 0.0, tol);
    let [x0, y0, x1, y1] = shapes_bbox(&sheet_full)?;
    if layout.placements.is_empty() {
        return None;
    }
    let parts_by_id: BTreeMap<usize, &NestPart> = parts.iter().map(|p| (p.id, p)).collect();
    let mut min_px = x1;
    let mut min_py = y1;
    let mut max_px = x0;
    let mut max_py = y0;
    let mut found = false;
    for pl in &layout.placements {
        if let Some(np) = parts_by_id.get(&pl.part_id) {
            for p in &np.parts {
                for c in &p.contours {
                    if c.segments.is_empty() {
                        continue;
                    }
                    let tc = transform_contour(c, pl);
                    let bb = tc.bbox(tol);
                    min_px = min_px.min(bb.min.x);
                    min_py = min_py.min(bb.min.y);
                    max_px = max_px.max(bb.max.x);
                    max_py = max_py.max(bb.max.y);
                    found = true;
                }
            }
        }
    }
    if !found {
        return None;
    }

    let half_kerf = kerf_mm.max(0.0) * 0.5;
    let min_w = min_remnant_width.max(1.0);
    let (cut_seg, keep_rect) = match gravity {
        NestGravity::Left | NestGravity::Auto => {
            let cut_x = max_px + half_kerf + 1.0;
            if cut_x >= x1 || (x1 - cut_x) < min_w {
                return None;
            }
            (
                vec![[cut_x, y0 - 1.0], [cut_x, y1 + 1.0]],
                crate::shapes::rect_ring(cut_x + half_kerf, y0 - 1.0, x1 + 1.0, y1 + 1.0),
            )
        }
        NestGravity::Right => {
            let cut_x = min_px - half_kerf - 1.0;
            if cut_x <= x0 || (cut_x - x0) < min_w {
                return None;
            }
            (
                vec![[cut_x, y0 - 1.0], [cut_x, y1 + 1.0]],
                crate::shapes::rect_ring(x0 - 1.0, y0 - 1.0, cut_x - half_kerf, y1 + 1.0),
            )
        }
        NestGravity::Bottom => {
            let cut_y = max_py + half_kerf + 1.0;
            if cut_y >= y1 || (y1 - cut_y) < min_w {
                return None;
            }
            (
                vec![[x0 - 1.0, cut_y], [x1 + 1.0, cut_y]],
                crate::shapes::rect_ring(x0 - 1.0, cut_y + half_kerf, x1 + 1.0, y1 + 1.0),
            )
        }
        NestGravity::Top => {
            let cut_y = min_py - half_kerf - 1.0;
            if cut_y <= y0 || (cut_y - y0) < min_w {
                return None;
            }
            (
                vec![[x0 - 1.0, cut_y], [x1 + 1.0, cut_y]],
                crate::shapes::rect_ring(x0 - 1.0, y0 - 1.0, x1 + 1.0, cut_y - half_kerf),
            )
        }
    };

    let clip_rule = ClipRule {
        invert: false,
        boundary_included: false,
    };
    let best_line = cut_seg
        .clip_by_as::<i64>(&sheet_full, FillRule::EvenOdd, clip_rule)
        .into_iter()
        .flat_map(|path| {
            path.windows(2)
                .map(|w| Line::new(Point::new(w[0][0], w[0][1]), Point::new(w[1][0], w[1][1])))
                .collect::<Vec<_>>()
        })
        .max_by(|a, b| a.length().total_cmp(&b.length()))?;
    if best_line.length() < 1.0 {
        return None;
    }

    let keep_shapes: IoShapes = vec![vec![keep_rect]];
    let inter = i_overlay::float::overlay::FloatOverlay::<[f64; 2], i64>::from_subj_and_clip(
        &sheet_full,
        &keep_shapes,
    )
    .overlay(
        i_overlay::core::overlay_rule::OverlayRule::Intersect,
        FillRule::EvenOdd,
    );
    let rem = inter
        .into_iter()
        .max_by(|a, b| shape_area(a).total_cmp(&shape_area(b)))?;
    if rem.is_empty() || shape_area(&rem) <= 1e-6 {
        return None;
    }
    Some((best_line, rem))
}

/// Return the separated remnant polygon rings (`[outer_ccw, hole1_cw, ...]`) for a nested layout,
/// or an empty `Vec` if the leftover strip is narrower than `min_remnant_width`.
pub fn remnant_rings(
    sheet: &NestSheet,
    layout: &SheetLayout,
    parts: &[NestPart],
    gravity: NestGravity,
    min_remnant_width: f64,
    kerf_mm: f64,
) -> Vec<Vec<[f64; 2]>> {
    remnant_cut_and_polygon(sheet, layout, parts, gravity, min_remnant_width, kerf_mm)
        .map(|(_, shape)| shape)
        .unwrap_or_default()
}

/// Classify connected remaining skeleton regions by area (`>= min_area_mm2` -> `reusable`).
pub fn classify_remnants(
    sheet: &NestSheet,
    layout: &SheetLayout,
    parts: &[NestPart],
    min_area_mm2: f64,
) -> Vec<RemnantClass> {
    let (skeleton, _) = compute_skeleton(sheet, layout, parts, 0.0);
    let mut out: Vec<RemnantClass> = Vec::new();
    for shape in &skeleton {
        if shape.is_empty() || shape[0].len() < 3 {
            continue;
        }
        let area_mm2 = shape_area(shape);
        if area_mm2 <= 1e-6 {
            continue;
        }
        let contour = ring_to_contour(&shape[0], true);
        out.push(RemnantClass {
            contour,
            area_mm2,
            reusable: area_mm2 >= min_area_mm2,
        });
    }
    out.sort_by(|a, b| b.area_mm2.total_cmp(&a.area_mm2));
    out
}

/// Classify remaining skeleton regions requiring minimum bounding-box dimensions
/// (`min_remnant_width × min_remnant_height`) in addition to positive area.
pub fn classify_remnants_by_dims(
    sheet: &NestSheet,
    layout: &SheetLayout,
    parts: &[NestPart],
    min_remnant_width: f64,
    min_remnant_height: f64,
) -> Vec<RemnantClass> {
    let mut list = classify_remnants(sheet, layout, parts, 0.0);
    for rc in &mut list {
        let bb = rc.contour.bbox(0.05);
        let w = bb.max.x - bb.min.x;
        let h = bb.max.y - bb.min.y;
        rc.reusable = (w >= min_remnant_width && h >= min_remnant_height)
            || (h >= min_remnant_width && w >= min_remnant_height);
    }
    list
}
