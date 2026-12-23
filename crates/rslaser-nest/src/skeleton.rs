//! `i_overlay`-backed skeleton scrap cut-up lines, remnant separation cuts, and remnant
//! sheet classification.

use crate::model::{NestPart, NestSheet, SheetLayout};
use crate::shapes::{
    IoShapes, contour_ring, diff_io_shapes, ensure_ccw_ring, offset_io_shapes, ring_to_contour,
    shape_area, shapes_bbox, sheet_io_shapes, signed_ring_area, transform_contour, union_io_shapes,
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
