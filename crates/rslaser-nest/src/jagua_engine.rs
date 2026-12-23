//! Direct native `jagua-rs 2.0` irregular & rectangular nesting engine.
//!
//! Supports:
//! - Rectangular sheets and irregular remnant polygons with interior cutout holes.
//! - Spacing / kerf inflation (`spacing_mm / 2`) and edge margin deflation (`margin_mm`).
//! - Arbitrary discrete rotations & mirror variants per part.
//! - Part-in-part nesting via nested `jagua-rs` hole sub-container `Layout`s.
//! - Deterministic multi-start Bottom-Left-Fill + slide compaction + local-search compression.

use crate::model::{
    NestError, NestOptions, NestPart, NestResult, NestSheet, Placement, SheetLayout,
};
use crate::shapes::{
    IoRing, IoShapes, allowed_orientations, clean_ring, contour_ring, ensure_ccw_ring,
    offset_io_shapes, orient_xy, recognize_shapes, shapes_area, sheet_io_shapes, signed_ring_area,
};
use jagua_rs::collision_detection::CDEConfig;
use jagua_rs::collision_detection::hazards::filter::NoFilter;
use jagua_rs::entities::{Container, Item, Layout, PItemKey};
use jagua_rs::geometry::DTransformation;
use jagua_rs::geometry::fail_fast::SPSurrogateConfig;
use jagua_rs::geometry::geo_traits::Transformable;
use jagua_rs::geometry::primitives::Rect;
use jagua_rs::io::ext_repr::{
    ExtContainer, ExtItem, ExtOrientation, ExtPolygon, ExtRotation, ExtSPolygon, ExtShape,
};
use jagua_rs::io::import::Importer;
use rslaser_model::Contour;
use std::sync::Arc;
use std::time::Instant;

const TOL_FLATTEN: f64 = 0.25;
const SLIDE_TOL: f32 = 1e-3;

fn surrogate_cfg() -> SPSurrogateConfig {
    SPSurrogateConfig {
        n_pole_limits: [(32, 0.0), (16, 0.75), (8, 0.90)],
        ff_pole_area_ratio: 0.75,
    }
}

fn cde_cfg() -> CDEConfig {
    CDEConfig {
        item_surrogate_config: surrogate_cfg(),
    }
}

fn to_ext_spolygon(ring: &[[f64; 2]]) -> Option<ExtSPolygon> {
    let ccw = ensure_ccw_ring(clean_ring(ring, 1e-4));
    if ccw.len() < 3 || signed_ring_area(&ccw).abs() < 1e-5 {
        return None;
    }
    Some(ExtSPolygon(
        ccw.into_iter()
            .map(|p| (p[0] as f32, p[1] as f32))
            .collect(),
    ))
}

#[derive(Clone)]
struct HoleTemplate {
    ring: IoRing,
}

#[derive(Clone)]
struct OrientedVariant {
    angle_deg: f64,
    mirrored: bool,
    item: Arc<Item>,
    /// Centroid of the oriented outer ring in un-shifted coords.
    /// `jagua-rs` centers `item` by subtracting `(cx, cy)`, so a `jagua-rs`
    /// placement at `(tx, ty)` maps to `Placement { x: tx - cx, y: ty - cy, angle_deg, mirrored }`.
    cx: f64,
    cy: f64,
    holes: Vec<HoleTemplate>,
}

struct PreparedPart {
    id: usize,
    net_area: f64,
    bbox_area: f64,
    max_dim: f64,
    height: f64,
    quantity: usize,
    allow_in_hole: bool,
    variants: Vec<OrientedVariant>,
}

struct HoleContainer {
    layout: Layout,
    placed_keys: Vec<(PItemKey, usize, usize)>, // (key, part_idx, variant_idx)
}

#[derive(Clone)]
struct PlacedRecord {
    in_hole: Option<usize>,
    key: PItemKey,
    part_idx: usize,
    variant_idx: usize,
    tx: f32,
    ty: f32,
}

fn make_importer(spacing_mm: f64) -> Result<Importer, NestError> {
    let sep = spacing_mm.max(0.0) as f32;
    Importer::new(cde_cfg(), None, None)
        .with_min_item_separation(sep)
        .map_err(|e| NestError::Geometry(format!("jagua importer error: {e}")))
}

fn prepare_parts(
    parts: &[NestPart],
    opts: &NestOptions,
    importer: &Importer,
) -> Result<Vec<PreparedPart>, NestError> {
    let mut prepared = Vec::new();
    let mut item_idx = 0usize;

    for np in parts {
        if np.quantity == 0 || np.parts.is_empty() {
            continue;
        }
        let all_contours: Vec<Contour> = np
            .parts
            .iter()
            .flat_map(|p| p.contours.iter().cloned())
            .collect();
        let recognized = recognize_shapes(&all_contours);
        if recognized.is_empty() {
            continue;
        }
        // Primary outer shape: largest recognized shape (multi-piece parts keep largest outer
        // or union bounding envelope if disjoint).
        let main = &recognized[0];
        let base_outer = clean_ring(&contour_ring(&main.outer, TOL_FLATTEN), 1e-4);
        if base_outer.len() < 3 || signed_ring_area(&base_outer).abs() <= 1e-6 {
            continue;
        }
        let base_holes: Vec<IoRing> = main
            .holes
            .iter()
            .map(|h| ensure_ccw_ring(clean_ring(&contour_ring(h, TOL_FLATTEN), 1e-4)))
            .filter(|r| r.len() >= 3 && signed_ring_area(r).abs() > 1e-4)
            .collect();

        let orients = allowed_orientations(np, opts);
        let mut variants = Vec::new();

        for (angle_deg, mirrored) in orients {
            let mut o_outer: IoRing = base_outer
                .iter()
                .map(|&p| orient_xy(p, angle_deg, mirrored))
                .collect();
            if mirrored {
                o_outer.reverse();
            }
            let Some(ext_sp) = to_ext_spolygon(&o_outer) else {
                continue;
            };
            let ext_item = ExtItem {
                id: ((np.id as u64) << 16) | (variants.len() as u64),
                orientation: ExtOrientation {
                    rotation: ExtRotation::Discrete { angles: vec![0.0] },
                    reflection_axes: Vec::new(),
                },
                shape: ExtShape::SimplePolygon(ext_sp),
                min_quality: None,
            };
            let item = match importer.import_item(&ext_item, item_idx) {
                Ok(it) => it,
                Err(_) => continue,
            };
            item_idx += 1;
            let pre = item.shape_orig().pre_transform.translation();
            let cx = -(pre.0 as f64);
            let cy = -(pre.1 as f64);

            // Transform interior holes into the item's centered local coordinates
            let mut holes = Vec::new();
            for h in &base_holes {
                let mut oh: IoRing = h
                    .iter()
                    .map(|&p| {
                        let q = orient_xy(p, angle_deg, mirrored);
                        [q[0] - cx, q[1] - cy]
                    })
                    .collect();
                if mirrored {
                    oh.reverse();
                }
                let oh = ensure_ccw_ring(clean_ring(&oh, 1e-4));
                if oh.len() >= 3 && signed_ring_area(&oh).abs() > 1.0 {
                    holes.push(HoleTemplate { ring: oh });
                }
            }

            variants.push(OrientedVariant {
                angle_deg,
                mirrored,
                item,
                cx,
                cy,
                holes,
            });
        }

        if variants.is_empty() {
            continue;
        }
        let bb = variants[0].item.shape_orig().bbox();
        let w = (bb.x_max - bb.x_min) as f64;
        let h = (bb.y_max - bb.y_min) as f64;
        prepared.push(PreparedPart {
            id: np.id,
            net_area: main.area,
            bbox_area: w * h,
            max_dim: w.max(h),
            height: h,
            quantity: np.quantity,
            allow_in_hole: np.allow_in_hole,
            variants,
        });
    }

    Ok(prepared)
}

fn build_sheet_container(
    sheet: &NestSheet,
    opts: &NestOptions,
    importer: &Importer,
) -> Result<(Container, f64), NestError> {
    let half_sep = opts.spacing_mm.max(0.0) * 0.5;
    let margin = opts.margin_mm.max(0.0);
    // `importer.with_min_item_separation(spacing)` deflates outer by `half_sep` and inflates
    // holes by `half_sep`. Pre-adjust sheet by `half_sep - margin` so total margin == `margin`.
    let pre_delta = half_sep - margin;
    let (full, _) = sheet_io_shapes(sheet, 0.0, TOL_FLATTEN);
    let sheet_net_area = shapes_area(&full);
    if full.is_empty() || sheet_net_area <= 1e-6 {
        return Err(NestError::Geometry(format!(
            "sheet {} has empty geometry",
            sheet.id
        )));
    }
    let adjusted: IoShapes = if pre_delta.abs() > 1e-6 {
        let s = offset_io_shapes(&full, pre_delta, false);
        if s.is_empty() { full } else { s }
    } else {
        full
    };
    // Choose the largest connected component if offsetting split the remnant
    let primary = adjusted
        .iter()
        .max_by(|a, b| crate::shapes::shape_area(a).total_cmp(&crate::shapes::shape_area(b)))
        .ok_or_else(|| NestError::Geometry(format!("sheet {} empty after margin", sheet.id)))?;

    let outer = to_ext_spolygon(&primary[0])
        .ok_or_else(|| NestError::Geometry(format!("sheet {} invalid outer ring", sheet.id)))?;
    let mut inner: Vec<ExtSPolygon> = Vec::new();
    for h in &primary[1..] {
        if let Some(sp) = to_ext_spolygon(h) {
            inner.push(sp);
        }
    }

    let ext_container = ExtContainer {
        id: sheet.id as u64,
        shape: ExtShape::Polygon(ExtPolygon { outer, inner }),
        zones: Vec::new(),
    };
    let container = importer
        .import_container(&ext_container)
        .map_err(|e| NestError::Geometry(format!("sheet {} import failed: {e}", sheet.id)))?;
    Ok((container, sheet_net_area))
}

fn build_hole_container(
    hole_id: u64,
    ring_local: &[[f64; 2]],
    tx: f32,
    ty: f32,
    importer: &Importer,
) -> Option<Container> {
    let shifted: IoRing = ring_local
        .iter()
        .map(|p| [p[0] + tx as f64, p[1] + ty as f64])
        .collect();
    let outer = to_ext_spolygon(&shifted)?;
    let ext = ExtContainer {
        id: hole_id,
        shape: ExtShape::SimplePolygon(outer),
        zones: Vec::new(),
    };
    importer.import_container(&ext).ok()
}

/// Test whether `item` at `(tx, ty)` collides in `layout` (using surrogate fail-fast first).
#[inline]
fn collides(layout: &Layout, item: &Item, tx: f32, ty: f32) -> bool {
    let dtrans = DTransformation::new(0.0, (tx, ty));
    let trans = dtrans.compose();
    let cde = layout.cde();
    let base = item.shape_cd();
    if cde.detect_surrogate_collision(base.surrogate(), &trans, &NoFilter) {
        return true;
    }
    let transformed = base.transform_clone(&trans);
    cde.detect_poly_collision(&transformed, &NoFilter)
}

/// Slide a feasible position `(tx, ty)` toward `-x` and `-y` by binary halving down to `SLIDE_TOL`.
fn slide_bottom_left(
    layout: &Layout,
    item: &Item,
    mut tx: f32,
    mut ty: f32,
    x_min: f32,
    y_min: f32,
    left_first: bool,
) -> (f32, f32) {
    let cbbox = layout.cde().bbox();
    let initial_step = (cbbox.x_max - cbbox.x_min)
        .max(cbbox.y_max - cbbox.y_min)
        .max(1.0)
        * 0.25;
    for _ in 0..3 {
        let mut moved = false;
        let axes = if left_first {
            [(0, -1), (-1, 0)]
        } else {
            [(-1, 0), (0, -1)]
        };
        for (dx, dy) in axes {
            let mut step = initial_step;
            while step >= SLIDE_TOL {
                let nx = tx + (dx as f32) * step;
                let ny = ty + (dy as f32) * step;
                if nx >= x_min - 1e-3 && ny >= y_min - 1e-3 && !collides(layout, item, nx, ny) {
                    tx = nx;
                    ty = ny;
                    moved = true;
                } else {
                    step *= 0.5;
                }
            }
        }
        if !moved {
            break;
        }
    }
    (tx, ty)
}

/// Score a feasible placement for bottom-left fill.
#[inline]
fn placement_score(item_bbox: Rect, tx: f32, ty: f32, left_gravity: bool) -> (f32, f32) {
    if left_gravity {
        (tx + item_bbox.x_max, ty + item_bbox.y_min)
    } else {
        (ty + item_bbox.y_max, tx + item_bbox.x_min)
    }
}

/// Find best collision-free `(variant_idx, tx, ty)` inside `layout` using critical event
/// coordinates (placed item edges + container bounds) combined with a deterministic grid sweep.
fn find_best_in_layout(
    layout: &Layout,
    part: &PreparedPart,
    left_gravity: bool,
) -> Option<(usize, f32, f32)> {
    let cbbox = layout.cde().bbox();
    let cw = cbbox.x_max - cbbox.x_min;
    let ch = cbbox.y_max - cbbox.y_min;
    if cw <= 0.0 || ch <= 0.0 {
        return None;
    }

    // Gather critical x/y coordinates from placed item bboxes
    let mut xs_crit: Vec<f32> = vec![0.0];
    let mut ys_crit: Vec<f32> = vec![0.0];
    for pi in layout.placed_items().values() {
        let pb = pi.shape().bbox();
        xs_crit.push(pb.x_max);
        xs_crit.push(pb.x_min);
        ys_crit.push(pb.y_max);
        ys_crit.push(pb.y_min);
    }

    let mut best: Option<((f32, f32), usize, f32, f32)> = None;

    for (vi, var) in part.variants.iter().enumerate() {
        let ib = var.item.shape_cd().bbox();
        let iw = ib.x_max - ib.x_min;
        let ih = ib.y_max - ib.y_min;
        let x_lo = cbbox.x_min - ib.x_min + 1e-3;
        let x_hi = cbbox.x_max - ib.x_max - 1e-3;
        let y_lo = cbbox.y_min - ib.y_min + 1e-3;
        let y_hi = cbbox.y_max - ib.y_max - 1e-3;
        if x_lo > x_hi || y_lo > y_hi {
            continue;
        }

        // Build compact, deterministic candidate coordinate lists
        let step_x = (iw * 0.25).clamp((cw / 48.0).max(0.5), (cw / 8.0).max(1.0));
        let step_y = (ih * 0.25).clamp((ch / 48.0).max(0.5), (ch / 8.0).max(1.0));
        let mut xs: Vec<f32> = Vec::with_capacity(64);
        let mut ys: Vec<f32> = Vec::with_capacity(64);

        xs.push(x_lo);
        xs.push(x_hi);
        for &xc in &xs_crit {
            let v1 = xc - ib.x_min + 1e-3;
            if v1 >= x_lo && v1 <= x_hi {
                xs.push(v1);
            }
            let v2 = xc - ib.x_max - 1e-3;
            if v2 >= x_lo && v2 <= x_hi {
                xs.push(v2);
            }
        }
        let mut gx = x_lo + step_x;
        while gx < x_hi {
            xs.push(gx);
            gx += step_x;
        }
        xs.sort_by(f32::total_cmp);
        xs.dedup_by(|a, b| (*a - *b).abs() < 0.05);

        ys.push(y_lo);
        ys.push(y_hi);
        for &yc in &ys_crit {
            let v1 = yc - ib.y_min + 1e-3;
            if v1 >= y_lo && v1 <= y_hi {
                ys.push(v1);
            }
            let v2 = yc - ib.y_max - 1e-3;
            if v2 >= y_lo && v2 <= y_hi {
                ys.push(v2);
            }
        }
        let mut gy = y_lo + step_y;
        while gy < y_hi {
            ys.push(gy);
            gy += step_y;
        }
        ys.sort_by(f32::total_cmp);
        ys.dedup_by(|a, b| (*a - *b).abs() < 0.05);

        let mut found_in_var: Option<((f32, f32), f32, f32)> = None;
        if left_gravity {
            'outer_x: for &x in &xs {
                if let Some((best_sc, _, _)) = best.as_ref().map(|b| (b.0, b.2, b.3))
                    && x + ib.x_max > best_sc.0 + 1e-2
                {
                    break;
                }
                for &y in &ys {
                    if !collides(layout, &var.item, x, y) {
                        let (sx, sy) = slide_bottom_left(layout, &var.item, x, y, x_lo, y_lo, true);
                        let sc = placement_score(ib, sx, sy, true);
                        if found_in_var.is_none_or(|f| sc < f.0) {
                            found_in_var = Some((sc, sx, sy));
                        }
                        break 'outer_x;
                    }
                }
            }
        } else {
            'outer_y: for &y in &ys {
                if let Some((best_sc, _, _)) = best.as_ref().map(|b| (b.0, b.2, b.3))
                    && y + ib.y_max > best_sc.0 + 1e-2
                {
                    break;
                }
                for &x in &xs {
                    if !collides(layout, &var.item, x, y) {
                        let (sx, sy) =
                            slide_bottom_left(layout, &var.item, x, y, x_lo, y_lo, false);
                        let sc = placement_score(ib, sx, sy, false);
                        if found_in_var.is_none_or(|f| sc < f.0) {
                            found_in_var = Some((sc, sx, sy));
                        }
                        break 'outer_y;
                    }
                }
            }
        }

        if let Some((sc, sx, sy)) = found_in_var
            && best.as_ref().is_none_or(|b| sc < b.0)
        {
            best = Some((sc, vi, sx, sy));
        }
    }

    best.map(|(_, vi, tx, ty)| (vi, tx, ty))
}

struct SheetSolve {
    layout: SheetLayout,
    placed_indices: Vec<usize>, // counts placed per part_idx
    used_extent: f64,
}

fn solve_sheet_pass(
    container: Container,
    sheet_id: usize,
    sheet_net_area: f64,
    parts: &[PreparedPart],
    order: &[usize],
    remaining: &[usize],
    opts: &NestOptions,
    importer: &Importer,
    left_gravity: bool,
    deadline: Instant,
) -> Result<SheetSolve, NestError> {
    let mut main_layout = Layout::new(container);
    let mut hole_containers: Vec<HoleContainer> = Vec::new();
    let mut records: Vec<PlacedRecord> = Vec::new();
    let mut placed_counts = vec![0usize; parts.len()];
    let mut next_hole_id = 1_000_000u64 + (sheet_id as u64) * 10_000;
    let mut main_dead = vec![false; parts.len()];

    for &pidx in order {
        let part = &parts[pidx];
        let mut need = remaining[pidx];
        while need > 0 {
            if !records.is_empty() && Instant::now() >= deadline {
                break;
            }
            let mut placed_here = false;

            // 1. Part-in-part: try placing inside any already-placed part's hole sub-container
            if opts.allow_part_in_part && part.allow_in_hole {
                for (hidx, hc) in hole_containers.iter_mut().enumerate() {
                    if let Some((vi, tx, ty)) = find_best_in_layout(&hc.layout, part, left_gravity)
                    {
                        let var = &part.variants[vi];
                        let key = hc
                            .layout
                            .place_item(&var.item, DTransformation::new(0.0, (tx, ty)));
                        hc.placed_keys.push((key, pidx, vi));
                        records.push(PlacedRecord {
                            in_hole: Some(hidx),
                            key,
                            part_idx: pidx,
                            variant_idx: vi,
                            tx,
                            ty,
                        });
                        placed_counts[pidx] += 1;
                        need -= 1;
                        placed_here = true;
                        break;
                    }
                }
            }

            // 2. Otherwise place on the main sheet Layout
            if !placed_here && !main_dead[pidx] {
                if let Some((vi, tx, ty)) = find_best_in_layout(&main_layout, part, left_gravity) {
                    let var = &part.variants[vi];
                    let key =
                        main_layout.place_item(&var.item, DTransformation::new(0.0, (tx, ty)));
                    records.push(PlacedRecord {
                        in_hole: None,
                        key,
                        part_idx: pidx,
                        variant_idx: vi,
                        tx,
                        ty,
                    });
                    // Register interior holes of this placed part as hole sub-containers
                    if opts.allow_part_in_part {
                        for h in &var.holes {
                            if let Some(hc_cont) =
                                build_hole_container(next_hole_id, &h.ring, tx, ty, importer)
                            {
                                next_hole_id += 1;
                                hole_containers.push(HoleContainer {
                                    layout: Layout::new(hc_cont),
                                    placed_keys: Vec::new(),
                                });
                            }
                        }
                    }
                    placed_counts[pidx] += 1;
                    need -= 1;
                    placed_here = true;
                } else {
                    main_dead[pidx] = true;
                }
            }

            if !placed_here {
                break;
            }
        }
    }

    // Local-search strip compression: slide placed main-sheet items that have no hole occupants
    if Instant::now() < deadline && !records.is_empty() {
        let cbbox = main_layout.cde().bbox();
        for rec in &mut records {
            if rec.in_hole.is_some() {
                continue;
            }
            let part = &parts[rec.part_idx];
            if !part.variants[rec.variant_idx].holes.is_empty() {
                // Keep hole parent fixed so hole sub-containers remain strictly aligned.
                continue;
            }
            let var = &part.variants[rec.variant_idx];
            let ib = var.item.shape_cd().bbox();
            let x_lo = cbbox.x_min - ib.x_min + 1e-3;
            let y_lo = cbbox.y_min - ib.y_min + 1e-3;
            main_layout.remove_item(rec.key);
            let (nx, ny) = slide_bottom_left(
                &main_layout,
                &var.item,
                rec.tx,
                rec.ty,
                x_lo,
                y_lo,
                left_gravity,
            );
            let old_sc = placement_score(ib, rec.tx, rec.ty, left_gravity);
            let new_sc = placement_score(ib, nx, ny, left_gravity);
            let (fx, fy) = if new_sc < old_sc {
                (nx, ny)
            } else {
                (rec.tx, rec.ty)
            };
            rec.key = main_layout.place_item(&var.item, DTransformation::new(0.0, (fx, fy)));
            rec.tx = fx;
            rec.ty = fy;
        }
    }

    // Strict collision-free invariant verification via jagua-rs CDE
    if !main_layout.is_collision_free() {
        return Err(NestError::Solver(format!(
            "jagua-rs detected collision on sheet {sheet_id}"
        )));
    }
    for (hi, hc) in hole_containers.iter().enumerate() {
        if !hc.layout.is_collision_free() {
            return Err(NestError::Solver(format!(
                "jagua-rs detected collision in hole sub-container {hi} on sheet {sheet_id}"
            )));
        }
    }

    let mut placements = Vec::with_capacity(records.len());
    let mut net_area_sum = 0.0;
    let mut max_extent = 0.0f64;
    for rec in &records {
        let part = &parts[rec.part_idx];
        let var = &part.variants[rec.variant_idx];
        let x = rec.tx as f64 - var.cx;
        let y = rec.ty as f64 - var.cy;
        placements.push(Placement {
            part_id: part.id,
            x,
            y,
            angle_deg: var.angle_deg,
            mirrored: var.mirrored,
        });
        net_area_sum += part.net_area;
        let ib = var.item.shape_cd().bbox();
        let ext = if left_gravity {
            (rec.tx + ib.x_max) as f64
        } else {
            (rec.ty + ib.y_max) as f64
        };
        if ext > max_extent {
            max_extent = ext;
        }
    }

    let utilization = if sheet_net_area > 0.0 {
        net_area_sum / sheet_net_area
    } else {
        0.0
    };
    Ok(SheetSolve {
        layout: SheetLayout {
            sheet_id,
            placements,
            utilization,
        },
        placed_indices: placed_counts,
        used_extent: max_extent,
    })
}

/// Nest `parts` onto `sheets` directly using `jagua-rs 2.0` collision detection, supporting
/// rectangular & irregular remnant sheets with interior cutout holes and part-in-part packing.
pub fn nest_jagua(
    parts: &[NestPart],
    sheets: &[NestSheet],
    opts: &NestOptions,
) -> Result<NestResult, NestError> {
    let time_limit = opts.time_limit_s.max(0.05);

    let importer = make_importer(opts.spacing_mm)?;
    let prepared = prepare_parts(parts, opts, &importer)?;
    let deadline = Instant::now() + std::time::Duration::from_secs_f64(time_limit);

    let mut result = NestResult::default();
    if prepared.is_empty() || sheets.is_empty() {
        return Ok(result);
    }

    // Build deterministic multi-start orderings
    let mut order_area: Vec<usize> = (0..prepared.len()).collect();
    order_area.sort_by(|&a, &b| {
        prepared[b]
            .net_area
            .total_cmp(&prepared[a].net_area)
            .then_with(|| prepared[a].id.cmp(&prepared[b].id))
    });
    let mut order_bbox: Vec<usize> = (0..prepared.len()).collect();
    order_bbox.sort_by(|&a, &b| {
        prepared[b]
            .bbox_area
            .total_cmp(&prepared[a].bbox_area)
            .then_with(|| prepared[b].max_dim.total_cmp(&prepared[a].max_dim))
            .then_with(|| prepared[a].id.cmp(&prepared[b].id))
    });
    let mut order_height: Vec<usize> = (0..prepared.len()).collect();
    order_height.sort_by(|&a, &b| {
        prepared[b]
            .height
            .total_cmp(&prepared[a].height)
            .then_with(|| prepared[b].net_area.total_cmp(&prepared[a].net_area))
            .then_with(|| prepared[a].id.cmp(&prepared[b].id))
    });

    let strategies: [(&[usize], bool); 3] = [
        (&order_area, true),
        (&order_bbox, false),
        (&order_height, true),
    ];

    let mut remaining: Vec<usize> = prepared.iter().map(|p| p.quantity).collect();
    for p in &prepared {
        result.placed.insert(p.id, 0);
    }

    for sheet in sheets {
        if sheet.quantity == 0 || remaining.iter().all(|&q| q == 0) {
            continue;
        }
        let (base_container, sheet_net_area) = build_sheet_container(sheet, opts, &importer)?;
        for copy in 0..sheet.quantity {
            if remaining.iter().all(|&q| q == 0) || (copy > 0 && Instant::now() >= deadline) {
                break;
            }
            let mut best: Option<SheetSolve> = None;
            for (s_idx, &(ord, left_grav)) in strategies.iter().enumerate() {
                if s_idx > 0 && Instant::now() >= deadline {
                    break;
                }
                let solve = solve_sheet_pass(
                    base_container.clone(),
                    sheet.id,
                    sheet_net_area,
                    &prepared,
                    ord,
                    &remaining,
                    opts,
                    &importer,
                    left_grav,
                    deadline,
                )?;
                let better = match &best {
                    None => true,
                    Some(prev) => {
                        let c_new: usize = solve.placed_indices.iter().sum();
                        let c_old: usize = prev.placed_indices.iter().sum();
                        c_new > c_old
                            || (c_new == c_old && solve.used_extent < prev.used_extent - 1e-3)
                    }
                };
                if better {
                    best = Some(solve);
                }
            }
            let Some(chosen) = best else {
                break;
            };
            let placed_total: usize = chosen.placed_indices.iter().sum();
            if placed_total == 0 {
                break; // Nothing fits on an empty copy of this sheet
            }
            for (i, &cnt) in chosen.placed_indices.iter().enumerate() {
                remaining[i] -= cnt;
                *result.placed.entry(prepared[i].id).or_insert(0) += cnt;
            }
            result.layouts.push(chosen.layout);
        }
    }

    Ok(result)
}
