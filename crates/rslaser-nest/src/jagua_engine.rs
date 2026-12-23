//! Direct native `jagua-rs 2.0` irregular & rectangular nesting engine.
//!
//! Supports:
//! - Rectangular sheets and irregular remnant polygons with interior cutout holes.
//! - Spacing / kerf inflation (`spacing_mm / 2`) and edge margin deflation (`margin_mm`).
//! - Arbitrary discrete rotations, mirror variants, and grain lock per part.
//! - Disjoint multi-piece solids within a single `NestPart` (all pieces checked & placed atomically).
//! - Part-in-part nesting via nested `jagua-rs` hole sub-container `Layout`s (island-aware).
//! - Gravity directions (`Left`, `Bottom`, `Right`, `Top`, `Auto`), per-part priority & `max_quantity`.
//! - Deterministic multi-start fill + slide compaction + local-search compression, progress & cancel.

use crate::model::{
    NestError, NestExecutionConfig, NestGravity, NestOptions, NestPart, NestProgress, NestResult,
    NestSheet, Placement, SheetLayout,
};
use crate::shapes::{
    IoRing, IoShapes, clean_ring, contour_ring, ensure_ccw_ring, ensure_cw_ring, offset_io_shapes,
    orient_xy, point_in_ring, recognize_shapes_with_depth, shape_area, shapes_area,
    sheet_io_shapes, signed_ring_area,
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
use std::sync::atomic::{AtomicBool, Ordering};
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
    islands: Vec<IoRing>,
}

#[derive(Clone)]
struct OrientedPiece {
    item: Arc<Item>,
    /// Offset from the variant's reference piece (`pieces[0]`) centered origin.
    rel_x: f32,
    rel_y: f32,
}

#[derive(Clone)]
struct OrientedVariant {
    angle_deg: f64,
    mirrored: bool,
    pieces: Vec<OrientedPiece>,
    union_bbox: Rect,
    /// Centroid of piece 0's oriented outer ring in un-shifted coords.
    /// `jagua-rs` centers `pieces[0].item` by subtracting `(cx, cy)`, so a `jagua-rs`
    /// placement at `(tx, ty)` maps to `Placement { x: tx - cx, y: ty - cy, angle_deg, mirrored }`.
    cx: f64,
    cy: f64,
    holes: Vec<HoleTemplate>,
}

struct PreparedPart {
    id: usize,
    priority: i32,
    net_area: f64,
    bbox_area: f64,
    max_dim: f64,
    height: f64,
    quantity: usize,
    max_quantity: usize,
    allow_in_hole: bool,
    variants: Vec<OrientedVariant>,
}

struct HoleContainer {
    layout: Layout,
    placed_keys: Vec<(Vec<PItemKey>, usize, usize)>,
}

#[derive(Clone)]
struct PlacedRecord {
    in_hole: Option<usize>,
    keys: Vec<PItemKey>,
    part_idx: usize,
    variant_idx: usize,
    tx: f32,
    ty: f32,
}

fn make_importer(spacing_mm: f64) -> Result<Importer, NestError> {
    let sep = spacing_mm.max(0.0) as f32;
    Importer::new(cde_cfg(), Some(0.001), None)
        .with_min_item_separation(sep)
        .map_err(|e| NestError::Geometry(format!("jagua importer error: {e}")))
}

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|c| c.load(Ordering::Relaxed))
}

fn rect_union(a: Rect, b: Rect) -> Rect {
    Rect::try_new(
        a.x_min.min(b.x_min),
        a.y_min.min(b.y_min),
        a.x_max.max(b.x_max),
        a.y_max.max(b.y_max),
    )
    .unwrap_or(a)
}

fn prepare_parts(
    parts: &[NestPart],
    config: &NestExecutionConfig,
    importer: &Importer,
) -> Result<Vec<PreparedPart>, NestError> {
    let mut prepared = Vec::new();
    let mut item_idx = 0usize;

    for np in parts {
        let req_qty = np.quantity;
        let max_qty = config
            .max_quantity
            .get(&np.id)
            .copied()
            .unwrap_or(req_qty)
            .max(req_qty);
        if max_qty == 0 || np.parts.is_empty() {
            continue;
        }
        let all_contours: Vec<Contour> = np
            .parts
            .iter()
            .flat_map(|p| p.contours.iter().cloned())
            .collect();
        let recognized = recognize_shapes_with_depth(&all_contours, TOL_FLATTEN);
        if recognized.is_empty() {
            continue;
        }

        // Depth-0 shapes are disjoint exterior solids that must ALL be collision-checked.
        // Depth >= 2 shapes are nested islands inside holes of a depth-0 solid.
        let mut base_solids: Vec<(IoRing, Vec<IoRing>)> = Vec::new();
        let mut nested_islands: Vec<IoRing> = Vec::new();
        let mut total_net_area = 0.0_f64;

        for (rs, depth) in &recognized {
            let outer = clean_ring(&contour_ring(&rs.outer, TOL_FLATTEN), 1e-4);
            if outer.len() < 3 || signed_ring_area(&outer).abs() <= 1e-6 {
                continue;
            }
            total_net_area += rs.area;
            if *depth == 0 {
                let holes: Vec<IoRing> = rs
                    .holes
                    .iter()
                    .map(|h| ensure_ccw_ring(clean_ring(&contour_ring(h, TOL_FLATTEN), 1e-4)))
                    .filter(|r| r.len() >= 3 && signed_ring_area(r).abs() > 1e-4)
                    .collect();
                base_solids.push((ensure_ccw_ring(outer), holes));
            } else {
                nested_islands.push(ensure_ccw_ring(outer));
            }
        }
        if base_solids.is_empty() {
            continue;
        }

        let base_holes_with_islands: Vec<(IoRing, Vec<IoRing>)> = base_solids
            .iter()
            .flat_map(|(_, hs)| hs.iter())
            .map(|h| {
                let inside: Vec<IoRing> = nested_islands
                    .iter()
                    .filter(|isl| isl.first().is_some_and(|&pt| point_in_ring(pt, h)))
                    .cloned()
                    .collect();
                (h.clone(), inside)
            })
            .collect();

        let orients = config.allowed_orientations_for(np);
        let mut variants = Vec::new();

        for (angle_deg, mirrored) in orients {
            let mut pieces: Vec<OrientedPiece> = Vec::with_capacity(base_solids.len());
            let mut ref_cx = 0.0_f64;
            let mut ref_cy = 0.0_f64;
            let mut union_bbox: Option<Rect> = None;
            let mut all_ok = true;

            for (s_idx, (base_outer, _)) in base_solids.iter().enumerate() {
                let mut o_outer: IoRing = base_outer
                    .iter()
                    .map(|&p| orient_xy(p, angle_deg, mirrored))
                    .collect();
                if mirrored {
                    o_outer.reverse();
                }
                let Some(ext_sp) = to_ext_spolygon(&o_outer) else {
                    all_ok = false;
                    break;
                };
                let ext_item = ExtItem {
                    id: ((np.id as u64) << 24) | ((variants.len() as u64) << 12) | (s_idx as u64),
                    orientation: ExtOrientation {
                        rotation: ExtRotation::Discrete { angles: vec![0.0] },
                        reflection_axes: Vec::new(),
                    },
                    shape: ExtShape::SimplePolygon(ext_sp),
                    min_quality: None,
                };
                let item = match importer.import_item(&ext_item, item_idx) {
                    Ok(it) => it,
                    Err(_) => {
                        all_ok = false;
                        break;
                    }
                };
                item_idx += 1;
                let pre = item.shape_orig().pre_transform.translation();
                let cx = -(pre.0 as f64);
                let cy = -(pre.1 as f64);
                if s_idx == 0 {
                    ref_cx = cx;
                    ref_cy = cy;
                }
                let rel_x = (cx - ref_cx) as f32;
                let rel_y = (cy - ref_cy) as f32;
                let pb = item.shape_cd().bbox();
                let shifted_bb = Rect::try_new(
                    pb.x_min + rel_x,
                    pb.y_min + rel_y,
                    pb.x_max + rel_x,
                    pb.y_max + rel_y,
                )
                .unwrap_or(pb);
                union_bbox = Some(match union_bbox {
                    None => shifted_bb,
                    Some(prev) => rect_union(prev, shifted_bb),
                });
                pieces.push(OrientedPiece { item, rel_x, rel_y });
            }

            if !all_ok || pieces.is_empty() {
                continue;
            }
            let Some(ub) = union_bbox else {
                continue;
            };

            // Transform interior holes (and any nested islands) into piece 0's centered local coords
            let mut holes = Vec::new();
            for (h, isls) in &base_holes_with_islands {
                let mut oh: IoRing = h
                    .iter()
                    .map(|&p| {
                        let q = orient_xy(p, angle_deg, mirrored);
                        [q[0] - ref_cx, q[1] - ref_cy]
                    })
                    .collect();
                if mirrored {
                    oh.reverse();
                }
                let oh = ensure_ccw_ring(clean_ring(&oh, 1e-4));
                if oh.len() < 3 || signed_ring_area(&oh).abs() <= 1.0 {
                    continue;
                }
                let mut t_isls = Vec::new();
                for isl in isls {
                    let mut oi: IoRing = isl
                        .iter()
                        .map(|&p| {
                            let q = orient_xy(p, angle_deg, mirrored);
                            [q[0] - ref_cx, q[1] - ref_cy]
                        })
                        .collect();
                    if mirrored {
                        oi.reverse();
                    }
                    let oi = ensure_ccw_ring(clean_ring(&oi, 1e-4));
                    if oi.len() >= 3 && signed_ring_area(&oi).abs() > 1.0 {
                        t_isls.push(oi);
                    }
                }
                holes.push(HoleTemplate {
                    ring: oh,
                    islands: t_isls,
                });
            }

            variants.push(OrientedVariant {
                angle_deg,
                mirrored,
                pieces,
                union_bbox: ub,
                cx: ref_cx,
                cy: ref_cy,
                holes,
            });
        }

        if variants.is_empty() {
            continue;
        }
        let bb = variants[0].union_bbox;
        let w = (bb.x_max - bb.x_min) as f64;
        let h = (bb.y_max - bb.y_min) as f64;
        let priority = config.priority.get(&np.id).copied().unwrap_or(0);
        prepared.push(PreparedPart {
            id: np.id,
            priority,
            net_area: total_net_area,
            bbox_area: w * h,
            max_dim: w.max(h),
            height: h,
            quantity: req_qty,
            max_quantity: max_qty,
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
    hole: &HoleTemplate,
    tx: f32,
    ty: f32,
    half_sep: f64,
    spacing_mm: f64,
    hole_importer: &Importer,
) -> Option<Container> {
    let shifted_outer: IoRing = ensure_ccw_ring(
        hole.ring
            .iter()
            .map(|p| [p[0] + tx as f64, p[1] + ty as f64])
            .collect(),
    );
    let mut hole_shape: Vec<IoRing> = Vec::with_capacity(1 + hole.islands.len());
    hole_shape.push(shifted_outer);
    for isl in &hole.islands {
        let shifted_isl: IoRing = ensure_cw_ring(
            isl.iter()
                .map(|p| [p[0] + tx as f64, p[1] + ty as f64])
                .collect(),
        );
        if shifted_isl.len() >= 3 && signed_ring_area(&shifted_isl).abs() > 1.0 {
            hole_shape.push(shifted_isl);
        }
    }
    // Items placed into this hole sub-container are already inflated by `+half_sep` via the main
    // `importer`. Pre-deflate the hole boundary by `-half_sep` (and inflate any islands by
    // `+half_sep`) using `i_overlay`, then import with the zero-separation `hole_importer` so
    // total wall-to-part clearance is `2 * half_sep == spacing_mm` without triggering `jagua-rs`
    // deflate self-intersections on dense circular chord chains.
    let raw_shapes = vec![hole_shape];
    let adjusted: IoShapes = if half_sep > 1e-6 {
        offset_io_shapes(&raw_shapes, -half_sep, true)
    } else {
        raw_shapes
    };
    let primary = adjusted
        .iter()
        .max_by(|a, b| shape_area(a).total_cmp(&shape_area(b)))?;

    let try_import = |min_edge: f64| -> Option<Container> {
        let outer = to_ext_spolygon(&clean_ring(&primary[0], min_edge))?;
        let mut inner = Vec::new();
        for isl in &primary[1..] {
            if let Some(sp) = to_ext_spolygon(&clean_ring(isl, min_edge)) {
                inner.push(sp);
            }
        }
        let ext = ExtContainer {
            id: hole_id,
            shape: if inner.is_empty() {
                ExtShape::SimplePolygon(outer)
            } else {
                ExtShape::Polygon(ExtPolygon { outer, inner })
            },
            zones: Vec::new(),
        };
        hole_importer.import_container(&ext).ok()
    };

    try_import(0.25).or_else(|| try_import((spacing_mm * 1.25).max(0.5)))
}

#[inline]
fn collides_item(layout: &Layout, item: &Item, tx: f32, ty: f32) -> bool {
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

#[inline]
fn collides_variant(layout: &Layout, var: &OrientedVariant, tx: f32, ty: f32) -> bool {
    var.pieces
        .iter()
        .any(|pc| collides_item(layout, &pc.item, tx + pc.rel_x, ty + pc.rel_y))
}

fn place_variant(layout: &mut Layout, var: &OrientedVariant, tx: f32, ty: f32) -> Vec<PItemKey> {
    var.pieces
        .iter()
        .map(|pc| {
            layout.place_item(
                &pc.item,
                DTransformation::new(0.0, (tx + pc.rel_x, ty + pc.rel_y)),
            )
        })
        .collect()
}

/// Slide a feasible position `(tx, ty)` toward the gravity corner by binary halving down to `SLIDE_TOL`.
#[allow(clippy::too_many_arguments)]
fn slide_toward(
    layout: &Layout,
    var: &OrientedVariant,
    mut tx: f32,
    mut ty: f32,
    x_lo: f32,
    x_hi: f32,
    y_lo: f32,
    y_hi: f32,
    gravity: NestGravity,
) -> (f32, f32) {
    let cbbox = layout.cde().bbox();
    let initial_step = (cbbox.x_max - cbbox.x_min)
        .max(cbbox.y_max - cbbox.y_min)
        .max(1.0)
        * 0.25;
    let axes = match gravity {
        NestGravity::Left | NestGravity::Auto => [(0, -1), (-1, 0)],
        NestGravity::Bottom => [(-1, 0), (0, -1)],
        NestGravity::Right => [(0, -1), (1, 0)],
        NestGravity::Top => [(-1, 0), (0, 1)],
    };
    for _ in 0..3 {
        let mut moved = false;
        for (dx, dy) in axes {
            let mut step = initial_step;
            while step >= SLIDE_TOL {
                let nx = tx + (dx as f32) * step;
                let ny = ty + (dy as f32) * step;
                if nx >= x_lo - 1e-3
                    && nx <= x_hi + 1e-3
                    && ny >= y_lo - 1e-3
                    && ny <= y_hi + 1e-3
                    && !collides_variant(layout, var, nx, ny)
                {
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

#[inline]
fn placement_score(item_bbox: Rect, tx: f32, ty: f32, gravity: NestGravity) -> (f32, f32) {
    match gravity {
        NestGravity::Left | NestGravity::Auto => (tx + item_bbox.x_max, ty + item_bbox.y_min),
        NestGravity::Bottom => (ty + item_bbox.y_max, tx + item_bbox.x_min),
        NestGravity::Right => (-(tx + item_bbox.x_min), ty + item_bbox.y_min),
        NestGravity::Top => (-(ty + item_bbox.y_min), tx + item_bbox.x_min),
    }
}

/// Find best collision-free `(variant_idx, tx, ty)` inside `layout` using critical event
/// coordinates combined with a deterministic grid sweep.
fn find_best_in_layout(
    layout: &Layout,
    part: &PreparedPart,
    gravity: NestGravity,
) -> Option<(usize, f32, f32)> {
    let cbbox = layout.cde().bbox();
    let cw = cbbox.x_max - cbbox.x_min;
    let ch = cbbox.y_max - cbbox.y_min;
    if cw <= 0.0 || ch <= 0.0 {
        return None;
    }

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
        let ib = var.union_bbox;
        let iw = ib.x_max - ib.x_min;
        let ih = ib.y_max - ib.y_min;
        let x_lo = cbbox.x_min - ib.x_min + 1e-3;
        let x_hi = cbbox.x_max - ib.x_max - 1e-3;
        let y_lo = cbbox.y_min - ib.y_min + 1e-3;
        let y_hi = cbbox.y_max - ib.y_max - 1e-3;
        if x_lo > x_hi || y_lo > y_hi {
            continue;
        }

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
        match gravity {
            NestGravity::Left | NestGravity::Auto => {
                'outer_x: for &x in &xs {
                    if let Some((best_sc, _, _, _)) = best
                        && x + ib.x_max > best_sc.0 + 1e-2
                    {
                        break;
                    }
                    for &y in &ys {
                        if !collides_variant(layout, var, x, y) {
                            let (sx, sy) =
                                slide_toward(layout, var, x, y, x_lo, x_hi, y_lo, y_hi, gravity);
                            let sc = placement_score(ib, sx, sy, gravity);
                            if found_in_var.is_none_or(|f| sc < f.0) {
                                found_in_var = Some((sc, sx, sy));
                            }
                            break 'outer_x;
                        }
                    }
                }
            }
            NestGravity::Bottom => {
                'outer_y: for &y in &ys {
                    if let Some((best_sc, _, _, _)) = best
                        && y + ib.y_max > best_sc.0 + 1e-2
                    {
                        break;
                    }
                    for &x in &xs {
                        if !collides_variant(layout, var, x, y) {
                            let (sx, sy) =
                                slide_toward(layout, var, x, y, x_lo, x_hi, y_lo, y_hi, gravity);
                            let sc = placement_score(ib, sx, sy, gravity);
                            if found_in_var.is_none_or(|f| sc < f.0) {
                                found_in_var = Some((sc, sx, sy));
                            }
                            break 'outer_y;
                        }
                    }
                }
            }
            NestGravity::Right => {
                'outer_xr: for &x in xs.iter().rev() {
                    if let Some((best_sc, _, _, _)) = best
                        && -(x + ib.x_min) > best_sc.0 + 1e-2
                    {
                        break;
                    }
                    for &y in &ys {
                        if !collides_variant(layout, var, x, y) {
                            let (sx, sy) =
                                slide_toward(layout, var, x, y, x_lo, x_hi, y_lo, y_hi, gravity);
                            let sc = placement_score(ib, sx, sy, gravity);
                            if found_in_var.is_none_or(|f| sc < f.0) {
                                found_in_var = Some((sc, sx, sy));
                            }
                            break 'outer_xr;
                        }
                    }
                }
            }
            NestGravity::Top => {
                'outer_yt: for &y in ys.iter().rev() {
                    if let Some((best_sc, _, _, _)) = best
                        && -(y + ib.y_min) > best_sc.0 + 1e-2
                    {
                        break;
                    }
                    for &x in &xs {
                        if !collides_variant(layout, var, x, y) {
                            let (sx, sy) =
                                slide_toward(layout, var, x, y, x_lo, x_hi, y_lo, y_hi, gravity);
                            let sc = placement_score(ib, sx, sy, gravity);
                            if found_in_var.is_none_or(|f| sc < f.0) {
                                found_in_var = Some((sc, sx, sy));
                            }
                            break 'outer_yt;
                        }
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
    req_placed: Vec<usize>,
    total_placed: Vec<usize>,
    used_extent: f64,
}

#[allow(clippy::too_many_arguments)]
fn solve_sheet_pass(
    container: Container,
    sheet_id: usize,
    sheet_net_area: f64,
    parts: &[PreparedPart],
    order: &[usize],
    req_remaining: &[usize],
    max_remaining: &[usize],
    opts: &NestOptions,
    hole_importer: &Importer,
    gravity: NestGravity,
    deadline: Instant,
    cancel: Option<&AtomicBool>,
) -> Result<SheetSolve, NestError> {
    let cbbox_sheet = container.outer_cd().bbox();
    let mut main_layout = Layout::new(container);
    let mut hole_containers: Vec<HoleContainer> = Vec::new();
    let mut records: Vec<PlacedRecord> = Vec::new();
    let mut req_counts = vec![0usize; parts.len()];
    let mut total_counts = vec![0usize; parts.len()];
    let mut next_hole_id = 1_000_000u64 + (sheet_id as u64) * 10_000;
    let mut main_dead = vec![false; parts.len()];

    // Pass 1: required quantities; Pass 2: optional filler up to max_quantity on this sheet.
    for is_filler in [false, true] {
        for &pidx in order {
            let part = &parts[pidx];
            let mut need = if is_filler {
                max_remaining[pidx].saturating_sub(total_counts[pidx])
            } else {
                req_remaining[pidx]
            };
            while need > 0 {
                if is_cancelled(cancel) || Instant::now() >= deadline {
                    break;
                }
                let mut placed_here = false;

                // 1. Part-in-part: try placing inside any already-placed part's hole sub-container
                if opts.allow_part_in_part && part.allow_in_hole {
                    for (hidx, hc) in hole_containers.iter_mut().enumerate() {
                        if let Some((vi, tx, ty)) = find_best_in_layout(&hc.layout, part, gravity) {
                            let var = &part.variants[vi];
                            let keys = place_variant(&mut hc.layout, var, tx, ty);
                            hc.placed_keys.push((keys.clone(), pidx, vi));
                            records.push(PlacedRecord {
                                in_hole: Some(hidx),
                                keys,
                                part_idx: pidx,
                                variant_idx: vi,
                                tx,
                                ty,
                            });
                            if !is_filler {
                                req_counts[pidx] += 1;
                            }
                            total_counts[pidx] += 1;
                            need -= 1;
                            placed_here = true;
                            break;
                        }
                    }
                }

                // 2. Otherwise place on the main sheet Layout
                if !placed_here && !main_dead[pidx] {
                    if let Some((vi, tx, ty)) = find_best_in_layout(&main_layout, part, gravity) {
                        let var = &part.variants[vi];
                        let keys = place_variant(&mut main_layout, var, tx, ty);
                        records.push(PlacedRecord {
                            in_hole: None,
                            keys,
                            part_idx: pidx,
                            variant_idx: vi,
                            tx,
                            ty,
                        });
                        if opts.allow_part_in_part {
                            let spacing_mm = opts.spacing_mm.max(0.0);
                            let half_sep = spacing_mm * 0.5;
                            for h in &var.holes {
                                if let Some(hc_cont) = build_hole_container(
                                    next_hole_id,
                                    h,
                                    tx,
                                    ty,
                                    half_sep,
                                    spacing_mm,
                                    hole_importer,
                                ) {
                                    next_hole_id += 1;
                                    hole_containers.push(HoleContainer {
                                        layout: Layout::new(hc_cont),
                                        placed_keys: Vec::new(),
                                    });
                                }
                            }
                        }
                        if !is_filler {
                            req_counts[pidx] += 1;
                        }
                        total_counts[pidx] += 1;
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
    }

    // Local-search strip compression: slide placed main-sheet items that have no hole occupants
    if !is_cancelled(cancel) && Instant::now() < deadline && !records.is_empty() {
        let cbbox = main_layout.cde().bbox();
        for rec in &mut records {
            if is_cancelled(cancel) || rec.in_hole.is_some() {
                continue;
            }
            let part = &parts[rec.part_idx];
            if !part.variants[rec.variant_idx].holes.is_empty() {
                continue;
            }
            let var = &part.variants[rec.variant_idx];
            let ib = var.union_bbox;
            let x_lo = cbbox.x_min - ib.x_min + 1e-3;
            let x_hi = cbbox.x_max - ib.x_max - 1e-3;
            let y_lo = cbbox.y_min - ib.y_min + 1e-3;
            let y_hi = cbbox.y_max - ib.y_max - 1e-3;
            for k in rec.keys.drain(..) {
                main_layout.remove_item(k);
            }
            let (nx, ny) = slide_toward(
                &main_layout,
                var,
                rec.tx,
                rec.ty,
                x_lo,
                x_hi,
                y_lo,
                y_hi,
                gravity,
            );
            let old_sc = placement_score(ib, rec.tx, rec.ty, gravity);
            let new_sc = placement_score(ib, nx, ny, gravity);
            let (fx, fy) = if new_sc < old_sc {
                (nx, ny)
            } else {
                (rec.tx, rec.ty)
            };
            rec.keys = place_variant(&mut main_layout, var, fx, fy);
            rec.tx = fx;
            rec.ty = fy;
        }
    }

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
    let mut max_extent = 0.0_f64;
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
        let ib = var.union_bbox;
        let ext = match gravity {
            NestGravity::Left | NestGravity::Auto => (rec.tx + ib.x_max - cbbox_sheet.x_min) as f64,
            NestGravity::Bottom => (rec.ty + ib.y_max - cbbox_sheet.y_min) as f64,
            NestGravity::Right => (cbbox_sheet.x_max - (rec.tx + ib.x_min)) as f64,
            NestGravity::Top => (cbbox_sheet.y_max - (rec.ty + ib.y_min)) as f64,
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
        req_placed: req_counts,
        total_placed: total_counts,
        used_extent: max_extent,
    })
}

/// Extended `jagua-rs 2.0` nesting driver supporting gravity, grain lock, common-line kerf,
/// priority, `max_quantity`, disjoint multi-piece parts, cancellation, and progress callbacks.
pub fn nest_jagua_with_config(
    parts: &[NestPart],
    sheets: &[NestSheet],
    config: &NestExecutionConfig,
    cancel: Option<&AtomicBool>,
    mut progress_cb: Option<&mut (dyn FnMut(NestProgress) + '_)>,
) -> Result<(NestResult, bool, NestGravity, Vec<String>), NestError> {
    let start = Instant::now();
    let opts = config.effective_options();
    let time_limit = opts.time_limit_s.max(0.05);
    let importer = make_importer(opts.spacing_mm)?;
    let hole_importer = Importer::new(cde_cfg(), None, None);
    let prepared = prepare_parts(parts, config, &importer)?;
    let deadline = Instant::now() + std::time::Duration::from_secs_f64(time_limit);

    let mut result = NestResult::default();
    let mut notes = Vec::new();
    let mut resolved_gravity = if config.gravity == NestGravity::Auto {
        NestGravity::Left
    } else {
        config.gravity
    };
    let mut recorded_auto_gravity = false;

    if prepared.is_empty() || sheets.is_empty() {
        return Ok((result, false, resolved_gravity, notes));
    }

    // Build deterministic multi-start orderings (priority DESC, then geometry metric DESC, id ASC)
    let mut order_area: Vec<usize> = (0..prepared.len()).collect();
    order_area.sort_by(|&a, &b| {
        prepared[b]
            .priority
            .cmp(&prepared[a].priority)
            .then_with(|| prepared[b].net_area.total_cmp(&prepared[a].net_area))
            .then_with(|| prepared[a].id.cmp(&prepared[b].id))
    });
    let mut order_bbox: Vec<usize> = (0..prepared.len()).collect();
    order_bbox.sort_by(|&a, &b| {
        prepared[b]
            .priority
            .cmp(&prepared[a].priority)
            .then_with(|| prepared[b].bbox_area.total_cmp(&prepared[a].bbox_area))
            .then_with(|| prepared[b].max_dim.total_cmp(&prepared[a].max_dim))
            .then_with(|| prepared[a].id.cmp(&prepared[b].id))
    });
    let mut order_height: Vec<usize> = (0..prepared.len()).collect();
    order_height.sort_by(|&a, &b| {
        prepared[b]
            .priority
            .cmp(&prepared[a].priority)
            .then_with(|| prepared[b].height.total_cmp(&prepared[a].height))
            .then_with(|| prepared[b].net_area.total_cmp(&prepared[a].net_area))
            .then_with(|| prepared[a].id.cmp(&prepared[b].id))
    });

    let strategies: Vec<(&[usize], NestGravity)> = match config.gravity {
        NestGravity::Auto => vec![
            (&order_area, NestGravity::Left),
            (&order_area, NestGravity::Bottom),
            (&order_bbox, NestGravity::Bottom),
            (&order_height, NestGravity::Left),
        ],
        g => vec![(&order_area, g), (&order_bbox, g), (&order_height, g)],
    };

    let mut req_remaining: Vec<usize> = prepared.iter().map(|p| p.quantity).collect();
    let mut max_remaining: Vec<usize> = prepared.iter().map(|p| p.max_quantity).collect();
    let target_count: usize = req_remaining.iter().sum();
    let sheets_total: usize = sheets.iter().map(|s| s.quantity).sum();
    for p in &prepared {
        result.placed.insert(p.id, 0);
    }

    let mut cancelled = false;
    let mut placed_total_all = 0usize;
    let mut sheet_cursor = 0usize;

    if let Some(cb) = progress_cb.as_deref_mut() {
        cb(NestProgress {
            phase: "preparing".to_string(),
            sheet_index: 0,
            sheets_total,
            placed_count: 0,
            target_count,
            fraction: 0.0,
            elapsed_s: start.elapsed().as_secs_f64(),
        });
    }

    'sheets: for sheet in sheets {
        if sheet.quantity == 0 || req_remaining.iter().all(|&q| q == 0) {
            continue;
        }
        if is_cancelled(cancel) {
            cancelled = true;
            break;
        }
        let (base_container, sheet_net_area) = build_sheet_container(sheet, &opts, &importer)?;
        for copy in 0..sheet.quantity {
            if is_cancelled(cancel) {
                cancelled = true;
                break 'sheets;
            }
            if req_remaining.iter().all(|&q| q == 0) || (copy > 0 && Instant::now() >= deadline) {
                break;
            }
            let mut best: Option<(SheetSolve, NestGravity)> = None;
            for (s_idx, &(ord, grav)) in strategies.iter().enumerate() {
                if is_cancelled(cancel) {
                    cancelled = true;
                    break 'sheets;
                }
                if s_idx > 0 && Instant::now() >= deadline {
                    break;
                }
                let solve = solve_sheet_pass(
                    base_container.clone(),
                    sheet.id,
                    sheet_net_area,
                    &prepared,
                    ord,
                    &req_remaining,
                    &max_remaining,
                    &opts,
                    &hole_importer,
                    grav,
                    deadline,
                    cancel,
                )?;
                let better = match &best {
                    None => true,
                    Some((prev, _)) => {
                        let r_new: usize = solve.req_placed.iter().sum();
                        let r_old: usize = prev.req_placed.iter().sum();
                        let t_new: usize = solve.total_placed.iter().sum();
                        let t_old: usize = prev.total_placed.iter().sum();
                        r_new > r_old
                            || (r_new == r_old && t_new > t_old)
                            || (r_new == r_old
                                && t_new == t_old
                                && solve.used_extent < prev.used_extent - 1e-3)
                    }
                };
                if better {
                    best = Some((solve, grav));
                }
            }
            let Some((chosen, used_grav)) = best else {
                break;
            };
            let placed_sheet: usize = chosen.total_placed.iter().sum();
            if placed_sheet == 0 {
                break;
            }
            if config.gravity == NestGravity::Auto && !recorded_auto_gravity {
                resolved_gravity = used_grav;
                recorded_auto_gravity = true;
            }
            for i in 0..prepared.len() {
                req_remaining[i] = req_remaining[i].saturating_sub(chosen.req_placed[i]);
                max_remaining[i] = max_remaining[i].saturating_sub(chosen.total_placed[i]);
                *result.placed.entry(prepared[i].id).or_insert(0) += chosen.total_placed[i];
                placed_total_all += chosen.total_placed[i];
            }
            result.layouts.push(chosen.layout);
            sheet_cursor += 1;

            if let Some(cb) = progress_cb.as_deref_mut() {
                let frac = if target_count > 0 {
                    (placed_total_all.min(target_count) as f64) / (target_count as f64)
                } else {
                    1.0
                };
                cb(NestProgress {
                    phase: "nesting".to_string(),
                    sheet_index: sheet_cursor,
                    sheets_total,
                    placed_count: placed_total_all,
                    target_count,
                    fraction: frac,
                    elapsed_s: start.elapsed().as_secs_f64(),
                });
            }
        }
    }

    if cancelled {
        notes.push("cancelled".to_string());
    }
    Ok((result, cancelled, resolved_gravity, notes))
}

/// Nest `parts` onto `sheets` directly using `jagua-rs 2.0` collision detection, supporting
/// rectangular & irregular remnant sheets with interior cutout holes and part-in-part packing.
pub fn nest_jagua(
    parts: &[NestPart],
    sheets: &[NestSheet],
    opts: &NestOptions,
) -> Result<NestResult, NestError> {
    let cfg = NestExecutionConfig {
        options: *opts,
        ..NestExecutionConfig::default()
    };
    let (res, _, _, _) = nest_jagua_with_config(parts, sheets, &cfg, None, None)?;
    Ok(res)
}
