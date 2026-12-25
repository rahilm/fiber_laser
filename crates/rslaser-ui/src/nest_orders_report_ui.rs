//! Complete pure-Rust UI views and state controllers for:
//! - **Nest** workspace (`Nest`, `Orders`, `Remnants`, `Approval`, `Add-ons` sub-tabs)
//! - True-shape concave- & hole-safe sheet canvas backed by `triangulate_ring_with_holes` -> `egui::Shape::mesh`
//! - **Orders** book bound directly to `rslaser_services::orders::OrderBook`
//! - **Approval** inbox bound directly to `rslaser_services::intake::IntakeStore`
//! - **Remnants** inventory bound directly to `rslaser_services::remnants::RemnantLibrary`
//! - **Production Report** workspace bound directly to `rslaser_diag_report::ledger::Ledger`
//!   with UTF-8-BOM 24-column CSV and pure-Rust A4 `%PDF-1.4` export hooks.

use crate::icons;
use crate::plugin_host_ui::{
    PluginHostUiState, render_plugin_panel_inline, show_slot_contribution_pill,
};
use crate::shell::{ThemeTokens, current_theme_from_ctx};
use crate::widgets::{DayBar, DayChart, SheetView};
use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Layout, Pos2, Rect, RichText, Role, Sense,
    Stroke, StrokeKind, Vec2, WidgetInfo, pos2, vec2,
};
use indexmap::IndexMap;
use rslaser_cam_nc::cam::leads::{lead_in as cam_lead_in, lead_out as cam_lead_out};
use rslaser_diag_report::ledger::{
    AlarmRecord, CostRates, DaySummary, Ledger, LedgerSummary, ProductionRecord, SummaryReport,
    by_day_with_alarms, export_alarms_csv, export_csv_bom, export_days_csv, summary,
    summary_report,
};
use rslaser_diag_report::pdf_report::{ProductionReportOptions, render_production_report_pdf};
use rslaser_diag_report::registers::DeviceRunInfo;
use rslaser_geom::{is_ccw, rotate_start, seg_tangent};
use rslaser_io::dxf_import::{DxfImportOptions, import_dxf};
use rslaser_io::svg_import::{SvgImportOptions, import_svg};
use rslaser_model::{LayerParams, Part, Point, Segment, py312_fsum};
use rslaser_nest::shapes::{
    extract_part_geometry, point_in_ring, ring_bbox, ring_to_contour, sheet_io_shapes,
    transform_part, triangulate_ring_with_holes,
};
use rslaser_nest::{
    GrainAxis, NestEngineKind, NestExecutionConfig, NestExecutionReport, NestGravity, NestJob,
    NestPart, NestSheet, Placement, ScrapCutMode, SheetLayout,
};
use rslaser_services::config::UnitsConfig;
use rslaser_services::intake::{IntakeEntry, IntakeStatus, IntakeStore};
use rslaser_services::nesting::{NestRunHistory, NestRunSummary};
use rslaser_services::orders::{OrderBook, OrderLine};
use rslaser_services::plugin_manager::{ActiveSlotContribution, PluginManager};
use rslaser_services::remnants::{Remnant, RemnantLibrary, RemnantStatus};
use rslaser_services::technology::TechnologyStore;
use serde_json::Value;
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

// =============================================================================
// Cached Geometry & Triangulated Earcut Meshes (60–120 FPS Nest/Remnant/Approval)
// =============================================================================

#[derive(Debug, Clone)]
struct CachedSolidMesh {
    outer: Vec<[f64; 2]>,
    holes: Vec<Vec<[f64; 2]>>,
    depth: usize,
    verts: Vec<[f64; 2]>,
    tris: Vec<[u32; 3]>,
}

#[derive(Debug, Clone)]
struct CachedPartGeom {
    geom_hash: u64,
    metrics: (f64, f64, f64, usize),
    bbox: [f64; 4],
    solids: Vec<CachedSolidMesh>,
    open_polylines: Vec<Vec<[f64; 2]>>,
}

#[derive(Debug, Clone)]
struct CachedRingMesh {
    geom_hash: u64,
    bbox: [f64; 4],
    outer: Vec<[f64; 2]>,
    holes: Vec<Vec<[f64; 2]>>,
    verts: Vec<[f64; 2]>,
    tris: Vec<[u32; 3]>,
}

#[derive(Debug, Clone)]
struct CachedSheetGeom {
    geom_hash: u64,
    solids: Vec<CachedRingMesh>,
}

fn hash_parts_geom(parts: &[Part]) -> u64 {
    let mut h = DefaultHasher::new();
    parts.len().hash(&mut h);
    for p in parts {
        p.contours.len().hash(&mut h);
        for c in &p.contours {
            c.closed.hash(&mut h);
            c.segments.len().hash(&mut h);
            for s in &c.segments {
                match s {
                    rslaser_model::Segment::Line(l) => {
                        0u8.hash(&mut h);
                        l.start.x.to_bits().hash(&mut h);
                        l.start.y.to_bits().hash(&mut h);
                        l.end.x.to_bits().hash(&mut h);
                        l.end.y.to_bits().hash(&mut h);
                    }
                    rslaser_model::Segment::Arc(a) => {
                        1u8.hash(&mut h);
                        a.start.x.to_bits().hash(&mut h);
                        a.start.y.to_bits().hash(&mut h);
                        a.end.x.to_bits().hash(&mut h);
                        a.end.y.to_bits().hash(&mut h);
                        a.center.x.to_bits().hash(&mut h);
                        a.center.y.to_bits().hash(&mut h);
                        a.ccw.hash(&mut h);
                    }
                }
            }
        }
    }
    h.finish()
}

fn hash_rings(rings: &[Vec<[f64; 2]>]) -> u64 {
    let mut h = DefaultHasher::new();
    rings.len().hash(&mut h);
    for r in rings {
        r.len().hash(&mut h);
        for &[x, y] in r {
            x.to_bits().hash(&mut h);
            y.to_bits().hash(&mut h);
        }
    }
    h.finish()
}

fn hash_sheet(sh: &NestSheet) -> u64 {
    let mut h = DefaultHasher::new();
    sh.id.hash(&mut h);
    sh.width.to_bits().hash(&mut h);
    sh.height.to_bits().hash(&mut h);
    if let Some(ref b) = sh.boundary {
        b.segments.len().hash(&mut h);
        for s in &b.segments {
            let p = s.start();
            p.x.to_bits().hash(&mut h);
            p.y.to_bits().hash(&mut h);
        }
    }
    sh.holes.len().hash(&mut h);
    for hole in &sh.holes {
        hole.segments.len().hash(&mut h);
    }
    h.finish()
}

fn build_cached_part_geom(parts: &[Part], tol: f64) -> CachedPartGeom {
    let geom_hash = hash_parts_geom(parts);
    let geom = extract_part_geometry(parts, tol);
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut areas = Vec::new();
    let mut holes_cnt = 0usize;
    let mut solids = Vec::with_capacity(geom.solids.len());
    for solid in geom.solids {
        areas.push(solid.area);
        holes_cnt += solid.holes.len();
        for &[x, y] in &solid.outer {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
        let (verts, tris) = triangulate_ring_with_holes(&solid.outer, &solid.holes);
        solids.push(CachedSolidMesh {
            outer: solid.outer,
            holes: solid.holes,
            depth: solid.depth,
            verts,
            tris,
        });
    }
    if !min_x.is_finite() {
        for poly in &geom.open_polylines {
            for &[x, y] in poly {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    let (w, h, bbox) = if min_x.is_finite() {
        (
            (max_x - min_x).max(0.0),
            (max_y - min_y).max(0.0),
            [min_x, min_y, max_x, max_y],
        )
    } else {
        (0.0, 0.0, [0.0, 0.0, 0.0, 0.0])
    };
    CachedPartGeom {
        geom_hash,
        metrics: (w, h, py312_fsum(areas.into_iter()).max(0.0), holes_cnt),
        bbox,
        solids,
        open_polylines: geom.open_polylines,
    }
}

fn build_cached_ring_mesh(rings: &[Vec<[f64; 2]>]) -> Option<CachedRingMesh> {
    let outer = rings.first()?.iter().copied().collect::<Vec<_>>();
    if outer.len() < 3 {
        return None;
    }
    let holes: Vec<Vec<[f64; 2]>> = if rings.len() > 1 {
        rings[1..].to_vec()
    } else {
        Vec::new()
    };
    let bbox = ring_bbox(&outer);
    let (verts, tris) = triangulate_ring_with_holes(&outer, &holes);
    Some(CachedRingMesh {
        geom_hash: hash_rings(rings),
        bbox,
        outer,
        holes,
        verts,
        tris,
    })
}

fn mesh_from_cached(
    verts: &[[f64; 2]],
    tris: &[[u32; 3]],
    placement: Option<&Placement>,
    to_px: &impl Fn([f64; 2]) -> Pos2,
    color: Color32,
) -> Option<egui::Mesh> {
    if verts.is_empty() || tris.is_empty() {
        return None;
    }
    let mut mesh = egui::Mesh::default();
    mesh.vertices.reserve(verts.len());
    for &v in verts {
        let w = if let Some(pl) = placement {
            let q = pl.apply(Point::new(v[0], v[1]));
            [q.x, q.y]
        } else {
            v
        };
        mesh.vertices.push(egui::epaint::Vertex {
            pos: to_px(w),
            uv: egui::epaint::WHITE_UV,
            color,
        });
    }
    let flip = placement.is_some_and(|p| p.mirrored);
    mesh.indices.reserve(tris.len() * 3);
    for &t in tris {
        mesh.indices.push(t[0]);
        if flip {
            mesh.indices.push(t[2]);
            mesh.indices.push(t[1]);
        } else {
            mesh.indices.push(t[1]);
            mesh.indices.push(t[2]);
        }
    }
    Some(mesh)
}

fn paint_cached_part_thumbnail(
    painter: &egui::Painter,
    rect: Rect,
    cached: &CachedPartGeom,
    bg: Color32,
    fill: Color32,
    stroke: Color32,
    hole_stroke: Color32,
) {
    painter.rect_filled(rect, CornerRadius::same(3), bg);
    painter.rect_stroke(
        rect,
        CornerRadius::same(3),
        Stroke::new(1.0, Color32::from_gray(64)),
        StrokeKind::Inside,
    );
    let [min_x, min_y, max_x, max_y] = cached.bbox;
    if max_x <= min_x && max_y <= min_y {
        return;
    }
    let bw = (max_x - min_x).max(1e-3);
    let bh = (max_y - min_y).max(1e-3);
    let inner = rect.shrink(3.0);
    let scale = (inner.width() / bw as f32).min(inner.height() / bh as f32);
    let ox = inner.center().x - (bw as f32 * scale) * 0.5;
    let oy = inner.center().y + (bh as f32 * scale) * 0.5;
    let to_px = |xy: [f64; 2]| -> Pos2 {
        pos2(
            ox + (xy[0] - min_x) as f32 * scale,
            oy - (xy[1] - min_y) as f32 * scale,
        )
    };
    let s_outer = Stroke::new(1.2, stroke);
    let s_hole = Stroke::new(1.0, hole_stroke);
    for solid in &cached.solids {
        if let Some(mesh) = mesh_from_cached(&solid.verts, &solid.tris, None, &to_px, fill) {
            painter.add(egui::Shape::mesh(mesh));
        }
        push_closed_polyline(painter, &solid.outer, &to_px, s_outer);
        for hole in &solid.holes {
            push_closed_polyline(painter, hole, &to_px, s_hole);
        }
    }
    for poly in &cached.open_polylines {
        let pts: Vec<Pos2> = poly.iter().map(|&xy| to_px(xy)).collect();
        if pts.len() >= 2 {
            painter.add(egui::Shape::line(pts, s_outer));
        }
    }
}

fn paint_cached_ring_thumbnail(
    painter: &egui::Painter,
    rect: Rect,
    cached: &CachedRingMesh,
    bg: Color32,
    fill: Color32,
    stroke: Color32,
    hole_stroke: Color32,
) {
    painter.rect_filled(rect, CornerRadius::same(3), bg);
    painter.rect_stroke(
        rect,
        CornerRadius::same(3),
        Stroke::new(1.0, Color32::from_gray(64)),
        StrokeKind::Inside,
    );
    let bb = cached.bbox;
    let bw = (bb[2] - bb[0]).max(1e-3);
    let bh = (bb[3] - bb[1]).max(1e-3);
    let inner = rect.shrink(3.0);
    let scale = (inner.width() / bw as f32).min(inner.height() / bh as f32);
    let ox = inner.center().x - (bw as f32 * scale) * 0.5;
    let oy = inner.center().y + (bh as f32 * scale) * 0.5;
    let to_px = |xy: [f64; 2]| -> Pos2 {
        pos2(
            ox + (xy[0] - bb[0]) as f32 * scale,
            oy - (xy[1] - bb[1]) as f32 * scale,
        )
    };
    if let Some(mesh) = mesh_from_cached(&cached.verts, &cached.tris, None, &to_px, fill) {
        painter.add(egui::Shape::mesh(mesh));
    }
    push_closed_polyline(painter, &cached.outer, &to_px, Stroke::new(1.2, stroke));
    for h in &cached.holes {
        push_closed_polyline(painter, h, &to_px, Stroke::new(1.0, hole_stroke));
    }
}

fn nest_len_factor_unit(units: &UnitsConfig) -> (f64, &'static str) {
    if units.length.eq_ignore_ascii_case("in") {
        (1.0 / 25.4, "in")
    } else {
        (1.0, "mm")
    }
}

fn fmt_trimmed_float(val: f64, decimals: usize) -> String {
    if !val.is_finite() {
        return "0".to_string();
    }
    let s = format!("{val:.decimals$}");
    if decimals == 0 || !s.contains('.') {
        return if s == "-0" { "0".to_string() } else { s };
    }
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Format a dimension (`mm` canonically) in active units (`118.11` / `5` for `in`, `3000` / `120.5` for `mm`).
fn fmt_nest_dim(mm: f64, units: &UnitsConfig) -> String {
    if units.length.eq_ignore_ascii_case("in") {
        fmt_trimmed_float(mm / 25.4, 2)
    } else {
        fmt_trimmed_float(mm, 1)
    }
}

/// Format a sheet/material thickness (`mm` canonically) in active units (`0.118` for `in`, `3` / `1.5` for `mm`).
fn fmt_nest_thk(mm: f64, units: &UnitsConfig) -> String {
    if units.length.eq_ignore_ascii_case("in") {
        fmt_trimmed_float(mm / 25.4, 3)
    } else {
        fmt_trimmed_float(mm, 2)
    }
}

/// Format a cutting speed (`mm/s` canonically) in active speed units (`mm/s`, `mm/min`, `in/min`).
fn fmt_nest_speed(mm_s: f64, units: &UnitsConfig) -> String {
    if units.speed.eq_ignore_ascii_case("in/min") {
        format!("{:.1} in/min", mm_s * 60.0 / 25.4)
    } else if units.speed.eq_ignore_ascii_case("mm/min") {
        format!("{:.0} mm/min", mm_s * 60.0)
    } else {
        format!("{:.1} mm/s", mm_s)
    }
}

fn nest_gas_short_name(gas_code: i32) -> &'static str {
    match gas_code {
        1 | 4 => "O2",
        2 | 5 => "N2",
        _ => "Air",
    }
}

fn nest_lead_kind_name(kind: i32) -> &'static str {
    match kind {
        0 => "None",
        1 => "Line",
        2 => "Arc",
        _ => "Line+Arc",
    }
}

fn sample_nest_lead_segments(segs: &[Segment], arc_step_mm: f64) -> Vec<[f64; 2]> {
    let mut out = Vec::new();
    let step = arc_step_mm.max(0.03);
    for (si, seg) in segs.iter().enumerate() {
        match seg {
            Segment::Line(l) => {
                if si == 0 {
                    out.push([l.start.x, l.start.y]);
                }
                out.push([l.end.x, l.end.y]);
            }
            Segment::Arc(a) => {
                let len = a.length().max(0.01);
                let n = ((len / step).ceil() as usize).clamp(8, 72);
                let k0 = usize::from(si > 0);
                for k in k0..=n {
                    let p = a.point_at(k as f64 / n as f64);
                    out.push([p.x, p.y]);
                }
            }
        }
    }
    out
}

// =============================================================================
// Shared Geometry, Mesh, Formatting & Persistence Helpers
// =============================================================================

const PART_PALETTE: [Color32; 6] = [
    Color32::from_rgb(0x00, 0x72, 0xB2),
    Color32::from_rgb(0x00, 0x9E, 0x73),
    Color32::from_rgb(0x56, 0xB4, 0xE9),
    Color32::from_rgb(0xE6, 0x9F, 0x00),
    Color32::from_rgb(0xCC, 0x79, 0xA7),
    Color32::from_rgb(0x4D, 0x8F, 0xF0),
];

/// Build an untextured solid-filled `egui::Mesh` from an arbitrary (possibly concave) outer ring
/// with zero or more interior hole rings using `rslaser_nest::shapes::triangulate_ring_with_holes`.
pub fn build_triangulated_mesh(
    outer: &[[f64; 2]],
    holes: &[Vec<[f64; 2]>],
    to_px: impl Fn([f64; 2]) -> Pos2,
    color: Color32,
) -> Option<egui::Mesh> {
    let (verts, tris) = triangulate_ring_with_holes(outer, holes);
    if verts.is_empty() || tris.is_empty() {
        return None;
    }
    let mut mesh = egui::Mesh::default();
    mesh.vertices.reserve(verts.len());
    for v in verts {
        mesh.vertices.push(egui::epaint::Vertex {
            pos: to_px(v),
            uv: egui::epaint::WHITE_UV,
            color,
        });
    }
    mesh.indices.reserve(tris.len() * 3);
    for t in tris {
        mesh.indices.push(t[0]);
        mesh.indices.push(t[1]);
        mesh.indices.push(t[2]);
    }
    Some(mesh)
}

fn push_closed_polyline(
    painter: &egui::Painter,
    ring: &[[f64; 2]],
    to_px: &impl Fn([f64; 2]) -> Pos2,
    stroke: Stroke,
) {
    if ring.len() < 2 {
        return;
    }
    let mut pts: Vec<Pos2> = ring.iter().map(|&xy| to_px(xy)).collect();
    if pts.first() != pts.last() {
        pts.push(pts[0]);
    }
    painter.add(egui::Shape::line(pts, stroke));
}

/// Paint a concave- and hole-safe vector thumbnail for a slice of model [`Part`]s.
pub fn paint_part_thumbnail(
    painter: &egui::Painter,
    rect: Rect,
    parts: &[Part],
    bg: Color32,
    fill: Color32,
    stroke: Color32,
    hole_stroke: Color32,
) {
    painter.rect_filled(rect, CornerRadius::same(3), bg);
    painter.rect_stroke(
        rect,
        CornerRadius::same(3),
        Stroke::new(1.0, Color32::from_gray(64)),
        StrokeKind::Inside,
    );
    let geom = extract_part_geometry(parts, 0.5);
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for solid in &geom.solids {
        for &[x, y] in &solid.outer {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }
    for poly in &geom.open_polylines {
        for &[x, y] in poly {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }
    if !min_x.is_finite() {
        return;
    }
    let bw = (max_x - min_x).max(1e-3);
    let bh = (max_y - min_y).max(1e-3);
    let inner = rect.shrink(3.0);
    let scale = (inner.width() / bw as f32).min(inner.height() / bh as f32);
    let ox = inner.center().x - (bw as f32 * scale) * 0.5;
    let oy = inner.center().y + (bh as f32 * scale) * 0.5;
    let to_px = |xy: [f64; 2]| -> Pos2 {
        pos2(
            ox + (xy[0] - min_x) as f32 * scale,
            oy - (xy[1] - min_y) as f32 * scale,
        )
    };
    let s_outer = Stroke::new(1.2, stroke);
    let s_hole = Stroke::new(1.0, hole_stroke);
    for solid in &geom.solids {
        if let Some(mesh) = build_triangulated_mesh(&solid.outer, &solid.holes, to_px, fill) {
            painter.add(egui::Shape::mesh(mesh));
        }
        push_closed_polyline(painter, &solid.outer, &to_px, s_outer);
        for hole in &solid.holes {
            push_closed_polyline(painter, hole, &to_px, s_hole);
        }
    }
    for poly in &geom.open_polylines {
        let pts: Vec<Pos2> = poly.iter().map(|&xy| to_px(xy)).collect();
        if pts.len() >= 2 {
            painter.add(egui::Shape::line(pts, s_outer));
        }
    }
}

/// Paint a concave- and hole-safe vector thumbnail for polygon rings (`rings[0]` outer,
/// `rings[1..]` interior defect holes).
pub fn paint_rings_thumbnail(
    painter: &egui::Painter,
    rect: Rect,
    rings: &[Vec<[f64; 2]>],
    bg: Color32,
    fill: Color32,
    stroke: Color32,
    hole_stroke: Color32,
) {
    painter.rect_filled(rect, CornerRadius::same(3), bg);
    painter.rect_stroke(
        rect,
        CornerRadius::same(3),
        Stroke::new(1.0, Color32::from_gray(64)),
        StrokeKind::Inside,
    );
    let Some(outer) = rings.first().filter(|r| r.len() >= 3) else {
        return;
    };
    let holes = if rings.len() > 1 { &rings[1..] } else { &[] };
    let bb = ring_bbox(outer);
    let bw = (bb[2] - bb[0]).max(1e-3);
    let bh = (bb[3] - bb[1]).max(1e-3);
    let inner = rect.shrink(3.0);
    let scale = (inner.width() / bw as f32).min(inner.height() / bh as f32);
    let ox = inner.center().x - (bw as f32 * scale) * 0.5;
    let oy = inner.center().y + (bh as f32 * scale) * 0.5;
    let to_px = |xy: [f64; 2]| -> Pos2 {
        pos2(
            ox + (xy[0] - bb[0]) as f32 * scale,
            oy - (xy[1] - bb[1]) as f32 * scale,
        )
    };
    if let Some(mesh) = build_triangulated_mesh(outer, holes, to_px, fill) {
        painter.add(egui::Shape::mesh(mesh));
    }
    push_closed_polyline(painter, outer, &to_px, Stroke::new(1.2, stroke));
    for h in holes {
        push_closed_polyline(painter, h, &to_px, Stroke::new(1.0, hole_stroke));
    }
}

/// Compute `(width_mm, height_mm, net_area_mm2, hole_count)` for a [`NestPart`].
pub fn part_metrics(np: &NestPart) -> (f64, f64, f64, usize) {
    let geom = extract_part_geometry(&np.parts, 0.5);
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut areas = Vec::new();
    let mut holes = 0usize;
    for solid in &geom.solids {
        areas.push(solid.area);
        holes += solid.holes.len();
        for &[x, y] in &solid.outer {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }
    if !min_x.is_finite() {
        for poly in &geom.open_polylines {
            for &[x, y] in poly {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    let w = if min_x.is_finite() {
        (max_x - min_x).max(0.0)
    } else {
        0.0
    };
    let h = if min_y.is_finite() {
        (max_y - min_y).max(0.0)
    } else {
        0.0
    };
    (w, h, py312_fsum(areas.into_iter()).max(0.0), holes)
}

/// Convert a [`Remnant`] (with optional irregular boundary & defect holes) into a [`NestSheet`].
pub fn remnant_to_nest_sheet(rem: &Remnant, numeric_id: usize) -> NestSheet {
    let spec = rem.to_nest_sheet(numeric_id);
    let boundary = spec
        .boundary
        .as_deref()
        .filter(|r| r.len() >= 3)
        .map(|r| ring_to_contour(r, true));
    let holes = spec
        .holes
        .iter()
        .filter(|h| h.len() >= 3)
        .map(|h| ring_to_contour(h, true))
        .collect();
    NestSheet {
        id: spec.id,
        name: spec.name,
        width: spec.width,
        height: spec.height,
        quantity: 1,
        boundary,
        holes,
    }
}

/// Export order lines as UTF-8-BOM CSV matching `rslaser_services::orders::parse_parts_csv`.
pub fn export_orders_csv_bytes(lines: &[OrderLine]) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    {
        let mut wtr = csv::WriterBuilder::new()
            .terminator(csv::Terminator::CRLF)
            .from_writer(&mut buf);
        let _ = wtr.write_record([
            "file",
            "quantity",
            "material",
            "thickness",
            "customer",
            "order",
            "due",
            "priority",
            "part_number",
            "notes",
            "recognition",
        ]);
        for line in lines {
            let _ = wtr.write_record([
                line.file.clone(),
                line.quantity.to_string(),
                line.material.clone(),
                format!("{:.3}", line.thickness_mm),
                line.customer.clone(),
                line.order_ref.clone(),
                line.due.clone(),
                line.priority.to_string(),
                line.part_number.clone(),
                line.notes.clone(),
                line.recognition.clone(),
            ]);
        }
        let _ = wtr.flush();
    }
    buf
}

/// Update an [`OrderLine`] in-place while preserving row order in [`OrderBook`].
pub fn update_order_line(book: &mut OrderBook, updated: OrderLine) {
    let mut all: Vec<OrderLine> = book.lines().to_vec();
    let mut found = false;
    for item in &mut all {
        if item.id == updated.id {
            *item = updated.clone();
            found = true;
            break;
        }
    }
    if !found {
        book.add(updated);
        return;
    }
    let ids: Vec<String> = all.iter().map(|l| l.id.clone()).collect();
    for id in ids {
        book.remove(&id);
    }
    for line in all {
        book.add(line);
    }
}

/// Delete a remnant by ID from a [`RemnantLibrary`] (persisting atomically when file-backed).
pub fn delete_remnant_from_library(lib: &mut RemnantLibrary, id: &str) -> Result<bool, String> {
    if lib.get(id).is_none() {
        return Ok(false);
    }
    let remaining: Vec<Remnant> = lib
        .remnants()
        .iter()
        .filter(|r| r.id != id)
        .cloned()
        .collect();
    let next_num = remaining
        .iter()
        .filter_map(|r| r.id.strip_prefix("R-").and_then(|s| s.parse::<u64>().ok()))
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    if let Some(path) = lib.path().map(Path::to_path_buf) {
        let payload = serde_json::json!({
            "format": rslaser_services::remnants::FORMAT,
            "next": next_num,
            "remnants": remaining,
        });
        let bytes = serde_json::to_vec_pretty(&payload).map_err(|e| e.to_string())?;
        std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
        *lib = RemnantLibrary::open(&path).map_err(|e| e.to_string())?;
        Ok(true)
    } else {
        let mut rebuilt = RemnantLibrary::in_memory();
        for rem in remaining {
            rebuilt.add_rings(
                rem.rings,
                rem.material,
                rem.thickness_mm,
                rem.location,
                rem.source,
            );
        }
        *lib = rebuilt;
        Ok(true)
    }
}

pub fn now_unix_s() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn format_duration_hms(secs: f64) -> String {
    let total = if secs.is_finite() && secs > 0.0 {
        secs.round_ties_even() as u64
    } else {
        0
    };
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h}h {m:02}m {s:02}s")
    } else if m > 0 {
        format!("{m}m {s:02}s")
    } else {
        format!("{s}s")
    }
}

fn format_timestamp_short(ts: f64) -> String {
    if !ts.is_finite() || ts <= 0.0 {
        return "-".to_string();
    }
    let secs = ts.floor() as i64;
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400) as u32;
    let hh = sod / 3600;
    let mm = (sod % 3600) / 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02} {hh:02}:{mm:02}")
}

fn file_basename(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(path)
        .to_string()
}

fn order_meta_badge(val: &Value) -> Option<String> {
    if let Some(obj) = val.as_object() {
        let r = obj
            .get("order_ref")
            .or_else(|| obj.get("order"))
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty());
        let c = obj
            .get("customer")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty());
        return match (r, c) {
            (Some(rf), Some(cu)) => Some(format!("{rf} · {cu}")),
            (Some(rf), None) => Some(rf.to_string()),
            (None, Some(cu)) => Some(cu.to_string()),
            (None, None) => None,
        };
    }
    if let Some(s) = val.as_str()
        && !s.trim().is_empty()
    {
        return Some(s.to_string());
    }
    None
}

fn try_load_preview_parts(path: &Path) -> Option<Vec<Part>> {
    if !path.is_file() {
        return None;
    }
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    let doc = match ext.as_str() {
        "dxf" => import_dxf(path, &DxfImportOptions::default()).ok()?,
        "svg" => import_svg(path, &SvgImportOptions::default()).ok()?,
        _ => return None,
    };
    if doc.parts.is_empty() {
        None
    } else {
        Some(doc.parts)
    }
}

fn round4_area_m2(area_mm2: f64) -> f64 {
    area_mm2 / 1_000_000.0
}

// =============================================================================
// Rotation Presets & Typed Action Enum
// =============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RotationPreset {
    Free,
    Step90,
    Step180,
    Locked0,
}

impl RotationPreset {
    pub const ALL: [Self; 4] = [Self::Free, Self::Step90, Self::Step180, Self::Locked0];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Free => "Free",
            Self::Step90 => "90°",
            Self::Step180 => "180°",
            Self::Locked0 => "0° Locked",
        }
    }

    pub fn from_angles(angles: &[f64]) -> Self {
        let mut norm: Vec<i64> = angles
            .iter()
            .filter(|a| a.is_finite())
            .map(|a| (a.rem_euclid(360.0) * 100.0).round_ties_even() as i64)
            .collect();
        norm.sort();
        norm.dedup();
        if norm == [0] {
            Self::Locked0
        } else if norm == [0, 18000] {
            Self::Step180
        } else if norm.is_empty() || norm == [0, 9000, 18000, 27000] {
            Self::Step90
        } else if norm.len() >= 8 {
            Self::Free
        } else {
            Self::Step90
        }
    }

    pub fn angles(self) -> Vec<f64> {
        match self {
            Self::Free => (0..24).map(|i| (i as f64) * 15.0).collect(),
            Self::Step90 => vec![0.0, 90.0, 180.0, 270.0],
            Self::Step180 => vec![0.0, 180.0],
            Self::Locked0 => vec![0.0],
        }
    }
}

/// Typed UI actions bubbled from Nest, Orders, Approval, Remnants, and Report views
/// back to `RslaserApp` / Wave 5B dispatchers.
#[derive(Debug, Clone, PartialEq)]
pub enum NestOrdersReportAction {
    // Nest workspace actions
    ImportNestFiles,
    AddFromDesign {
        only_selected: bool,
    },
    OpenNestProject,
    SaveNestProject {
        save_as: bool,
    },
    RunNest,
    CancelNest,
    ApplyToDesign {
        layout_index: usize,
    },
    OpenSheetInProcess {
        layout_index: usize,
    },
    OpenSheetInRun {
        layout_index: usize,
    },
    SendAllToQueue,
    CaptureRemnant,
    ExportNestSummaryPdf,
    SelectLayout {
        layout_index: usize,
    },
    ToggleRemnantStock {
        remnant_id: String,
        use_it: bool,
    },
    AddStandardSheet,
    RemoveSheet {
        sheet_id: usize,
    },
    RemoveNestPart {
        part_id: usize,
    },
    ClearNestParts,
    OpenNestLeadsDialog,
    ClearNestLeads,
    AssignNestRecipe {
        layer: i32,
        recipe_id: String,
    },
    ApplyNestLayer {
        layer: i32,
    },
    ApplyNestKerf {
        mode: i32,
        width_mm: f64,
    },
    ApplyNestMicroJoints {
        count: usize,
        width_mm: f64,
    },
    OpenPluginWorkspace {
        plugin_id: String,
        workspace_id: String,
    },

    // Orders actions
    ImportOrdersCsv,
    ExportOrdersCsv,
    AddOrdersCadFiles,
    RemoveSelectedOrders,
    SendOrdersToNest,
    OrdersModified,

    // Approval inbox actions
    RefreshIntake,
    ApproveIntake {
        id: String,
    },
    RejectIntake {
        id: String,
    },

    // Remnant library actions
    AddManualRemnant,
    CaptureRemnantFromSheet,
    SendRemnantToNest {
        remnant_id: String,
    },
    ReleaseRemnant {
        remnant_id: String,
    },
    MarkRemnantUsed {
        remnant_id: String,
    },
    DeleteRemnant {
        remnant_id: String,
    },

    // Report actions
    ReportFilterChanged,
    RefreshReport,
    ExportReportCsv,
    ExportReportDaysCsv,
    ExportReportAlarmsCsv,
    ExportReportPdf,
}

// =============================================================================
// State Controllers
// =============================================================================

/// Extended actions emitted by Nest & Approval views for host routing (`RslaserApp`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NestExtraAction {
    ExportAllSheets,
    OpenApprovalInDesign { id: String },
}

/// Persistent UI & execution controller state for the **Nest** workspace.
#[derive(Debug, Clone)]
pub struct NestUiController {
    pub exec_config: NestExecutionConfig,
    pub last_report: Option<NestExecutionReport>,
    pub history: NestRunHistory,
    pub selected_layout_index: usize,
    pub selected_part_row: Option<usize>,
    pub selected_placement_index: Option<usize>,
    pub only_selected_from_design: bool,
    pub show_options: bool,
    pub include_remnant_ids: Vec<String>,
    pub match_remnant_material: bool,
    pub material: String,
    pub thickness_mm: f64,
    pub target_layer: i32,
    pub selected_recipe_id: Option<String>,
    pub kerf_mode: i32,
    pub kerf_width_mm: f64,
    pub micro_joint_count: usize,
    pub micro_joint_width_mm: f64,
    pub show_leads: bool,
    pub fix_lead_collisions: bool,
    pub tip_avoiding_order: bool,
    pub new_sheet_name: String,
    pub new_sheet_width_mm: f64,
    pub new_sheet_height_mm: f64,
    pub new_sheet_qty: usize,
    pub part_extras: BTreeMap<usize, Value>,
    pub zoom: f32,
    pub pan: Vec2,
    pub is_running: bool,
    pub progress_fraction: f32,
    pub progress_message: String,
    pub status_message: String,
    pub project_path: Option<PathBuf>,
    pub dirty: bool,
    pub units: UnitsConfig,
    pub active_machine_name: String,
    pub machine_bed_mm: [f64; 2],
    pub pending_extra_action: Option<NestExtraAction>,
    part_geom_cache: BTreeMap<usize, CachedPartGeom>,
    sheet_geom_cache: BTreeMap<usize, CachedSheetGeom>,
    dragging_placement: Option<usize>,
}

impl Default for NestUiController {
    fn default() -> Self {
        Self::new()
    }
}

impl NestUiController {
    pub fn new() -> Self {
        Self {
            exec_config: NestExecutionConfig::default(),
            last_report: None,
            history: NestRunHistory::new(),
            selected_layout_index: 0,
            selected_part_row: None,
            selected_placement_index: None,
            only_selected_from_design: false,
            show_options: false,
            include_remnant_ids: Vec::new(),
            match_remnant_material: false,
            material: String::new(),
            thickness_mm: 0.0,
            target_layer: 0,
            selected_recipe_id: None,
            kerf_mode: 0,
            kerf_width_mm: 0.20,
            micro_joint_count: 0,
            micro_joint_width_mm: 0.40,
            show_leads: true,
            fix_lead_collisions: true,
            tip_avoiding_order: false,
            new_sheet_name: String::new(),
            new_sheet_width_mm: 3000.0,
            new_sheet_height_mm: 1500.0,
            new_sheet_qty: 5,
            part_extras: BTreeMap::new(),
            zoom: 1.0,
            pan: Vec2::ZERO,
            is_running: false,
            progress_fraction: 0.0,
            progress_message: String::new(),
            status_message: String::new(),
            project_path: None,
            dirty: false,
            units: UnitsConfig::default(),
            active_machine_name: String::new(),
            machine_bed_mm: [3000.0, 1500.0],
            pending_extra_action: None,
            part_geom_cache: BTreeMap::new(),
            sheet_geom_cache: BTreeMap::new(),
            dragging_placement: None,
        }
    }

    pub fn take_pending_extra_action(&mut self) -> Option<NestExtraAction> {
        self.pending_extra_action.take()
    }

    fn cached_part(&mut self, np: &NestPart) -> &CachedPartGeom {
        let h = hash_parts_geom(&np.parts);
        let needs_rebuild = self
            .part_geom_cache
            .get(&np.id)
            .is_none_or(|c| c.geom_hash != h);
        if needs_rebuild {
            let built = build_cached_part_geom(&np.parts, 0.25);
            self.part_geom_cache.insert(np.id, built);
        }
        self.part_geom_cache.get(&np.id).unwrap()
    }

    fn cached_sheet(&mut self, sh: &NestSheet) -> &CachedSheetGeom {
        let h = hash_sheet(sh);
        let needs_rebuild = self
            .sheet_geom_cache
            .get(&sh.id)
            .is_none_or(|c| c.geom_hash != h);
        if needs_rebuild {
            let (full, _) = sheet_io_shapes(sh, 0.0, 0.25);
            let mut solids = Vec::new();
            for s in &full {
                if let Some(rm) = build_cached_ring_mesh(s) {
                    solids.push(rm);
                }
            }
            self.sheet_geom_cache.insert(
                sh.id,
                CachedSheetGeom {
                    geom_hash: h,
                    solids,
                },
            );
        }
        self.sheet_geom_cache.get(&sh.id).unwrap()
    }

    pub fn clamp_selected_layout(&mut self, layout_count: usize) {
        if layout_count == 0 {
            self.selected_layout_index = 0;
            self.selected_placement_index = None;
        } else if self.selected_layout_index >= layout_count {
            self.selected_layout_index = layout_count - 1;
            self.selected_placement_index = None;
        }
    }

    /// Record a completed [`NestExecutionReport`] into `last_report` and `history`.
    pub fn record_report(&mut self, job: &NestJob, report: NestExecutionReport) {
        let layout_count = report.result.layouts.len();
        let avg_util = if layout_count == 0 {
            0.0
        } else {
            py312_fsum(report.result.layouts.iter().map(|l| l.utilization)) / (layout_count as f64)
        };
        let placed: usize = report.result.placed.values().sum();
        let unplaced: usize = report.unplaced.values().sum();
        let engine_name = match self.exec_config.engine {
            NestEngineKind::Jagua => "jagua-rs",
            NestEngineKind::FftBlf => "FFT BLF",
        };
        let summary_row = NestRunSummary {
            run_number: 0,
            engine: engine_name.to_string(),
            sheets: layout_count,
            utilisation: avg_util,
            placed,
            unplaced,
            elapsed_s: report.elapsed_s,
            spacing_mm: self.exec_config.effective_spacing_mm(),
            margin_mm: self.exec_config.options.margin_mm,
            rotation_step_deg: self.exec_config.options.rotation_step_deg,
            cut_length_mm: report.cut_length_mm,
            pierces: report.pierces,
            common_line: self.exec_config.common_line,
            part_in_hole: self.exec_config.options.allow_part_in_part
                || job.parts.iter().any(|p| p.allow_in_hole),
        };
        let run_no = self.history.record(summary_row);
        self.status_message = format!(
            "Run #{run_no} ({engine_name}): {placed} placed, {unplaced} unplaced on {layout_count} sheet(s) · {:.1}% avg · {:.2}s",
            avg_util * 100.0,
            report.elapsed_s
        );
        self.last_report = Some(report);
        self.clamp_selected_layout(layout_count);
        self.is_running = false;
        self.progress_fraction = 1.0;
    }

    /// Sync the currently selected layout (`self.selected_layout_index`) into [`SheetView`],
    /// delegating directly to `sheet_view.sync_from_nest_job_sheet` so full triangulated solids,
    /// irregular boundaries, defect holes, and layout metadata remain synchronized.
    pub fn sync_sheet_view(&self, job: &NestJob, sheet_view: &mut SheetView) {
        sheet_view.sync_from_nest_job_sheet(job, self.selected_layout_index);
    }

    pub fn part_order_badge(&self, np: &NestPart) -> Option<String> {
        if let Some(v) = self.part_extras.get(&np.id)
            && let Some(b) = order_meta_badge(v)
        {
            return Some(b);
        }
        np.parts
            .iter()
            .find_map(|p| p.extra.get("order"))
            .and_then(order_meta_badge)
    }

    pub fn reset_view(&mut self) {
        self.zoom = 1.0;
        self.pan = Vec2::ZERO;
    }

    pub fn is_remnant_selected(&self, remnant_id: &str) -> bool {
        self.include_remnant_ids.iter().any(|id| id == remnant_id)
    }
}

/// UI state bound directly to [`OrderBook`].
#[derive(Debug, Clone, Default)]
pub struct OrdersUiState {
    pub book: OrderBook,
    pub search_filter: String,
    pub selected_group: Option<(String, String)>,
    pub selected_ids: BTreeSet<String>,
    pub editing_id: Option<String>,
    pub edit_draft: Option<OrderDraft>,
    pub completed_counts: IndexMap<String, u32>,
    pub parse_errors: Vec<String>,
    pub status_message: String,
    pub dirty: bool,
    pub units: UnitsConfig,
}

#[derive(Debug, Clone, Default)]
pub struct OrderDraft {
    pub order_ref: String,
    pub customer: String,
    pub material: String,
    pub thickness_text: String,
    pub due: String,
    pub notes: String,
    pub recognition: String,
}

impl OrdersUiState {
    pub fn open_for_data_dir(data_dir: &Path) -> Self {
        match OrderBook::open_for_data_dir(data_dir) {
            Ok(book) => {
                let status_message = book
                    .load_error()
                    .map(|e| format!("Recovered corrupt orders.json (.bad): {e}"))
                    .unwrap_or_default();
                Self {
                    book,
                    status_message,
                    ..Self::default()
                }
            }
            Err(err) => Self {
                status_message: format!("Failed to open orders.json: {err}"),
                ..Self::default()
            },
        }
    }

    pub fn filtered_indices(&self) -> Vec<usize> {
        let needle = self.search_filter.trim().to_ascii_lowercase();
        let group_ids: Option<BTreeSet<String>> = self.selected_group.as_ref().map(|g| {
            self.book
                .group_by_material_thickness()
                .get(g)
                .map(|rows| rows.iter().map(|r| r.id.clone()).collect())
                .unwrap_or_default()
        });
        let mut out = Vec::new();
        for (idx, line) in self.book.lines().iter().enumerate() {
            if let Some(ref allowed) = group_ids
                && !allowed.contains(&line.id)
            {
                continue;
            }
            if !needle.is_empty() {
                let hay = format!(
                    "{} {} {} {} {} {}",
                    line.order_ref, line.customer, line.file, line.material, line.due, line.notes
                )
                .to_ascii_lowercase();
                if !hay.contains(&needle) {
                    continue;
                }
            }
            out.push(idx);
        }
        out
    }

    /// Return the order lines that should be sent to Nest: explicit selection first,
    /// otherwise active `material × thickness` group, otherwise all filtered lines.
    pub fn lines_for_nest(&self) -> Vec<OrderLine> {
        if !self.selected_ids.is_empty() {
            return self
                .book
                .lines()
                .iter()
                .filter(|l| self.selected_ids.contains(&l.id))
                .cloned()
                .collect();
        }
        if let Some(ref grp) = self.selected_group
            && let Some(rows) = self.book.group_by_material_thickness().get(grp)
        {
            return rows.clone();
        }
        self.filtered_indices()
            .into_iter()
            .filter_map(|i| self.book.lines().get(i).cloned())
            .collect()
    }
}

/// UI state bound directly to [`IntakeStore`].
#[derive(Debug, Clone, Default)]
pub struct ApprovalUiState {
    pub intake: IntakeStore,
    pub selected_id: Option<String>,
    pub status_message: String,
    pub thumbnail_cache: BTreeMap<String, Option<Vec<Part>>>,
    pub pending_extra_action: Option<NestExtraAction>,
    pub units: UnitsConfig,
    thumb_geom_cache: BTreeMap<String, CachedPartGeom>,
}

impl ApprovalUiState {
    pub fn take_pending_extra_action(&mut self) -> Option<NestExtraAction> {
        self.pending_extra_action.take()
    }

    fn ensure_thumb_geom(&mut self, entry: &IntakeEntry) -> Option<&CachedPartGeom> {
        if !self.thumbnail_cache.contains_key(&entry.id) {
            let loaded = try_load_preview_parts(&entry.file_path);
            if let Some(ref parts) = loaded {
                self.thumb_geom_cache
                    .insert(entry.id.clone(), build_cached_part_geom(parts, 0.5));
            }
            self.thumbnail_cache.insert(entry.id.clone(), loaded);
        }
        self.thumb_geom_cache.get(&entry.id)
    }
    pub fn open_for_data_dir(data_dir: &Path) -> Self {
        match IntakeStore::open(data_dir) {
            Ok(intake) => {
                let status_message = intake
                    .load_error()
                    .map(|e| format!("Recovered corrupt pending.json (.bad): {e}"))
                    .unwrap_or_default();
                Self {
                    intake,
                    status_message,
                    ..Self::default()
                }
            }
            Err(err) => Self {
                status_message: format!("Failed to open intake inbox: {err}"),
                ..Self::default()
            },
        }
    }

    pub fn pending_entries(&self) -> Vec<&IntakeEntry> {
        self.intake
            .entries()
            .iter()
            .filter(|e| e.status == IntakeStatus::Pending)
            .collect()
    }

    pub fn selected_pending_id(&self) -> Option<String> {
        let pending = self.pending_entries();
        if let Some(ref id) = self.selected_id
            && pending.iter().any(|e| &e.id == id)
        {
            return Some(id.clone());
        }
        pending.first().map(|e| e.id.clone())
    }

    pub fn refresh_scan(&mut self) -> usize {
        let added = self.intake.scan().len();
        if added > 0 {
            self.status_message = format!("Found {added} new intake submission(s).");
        }
        added
    }
}

/// UI state bound directly to [`RemnantLibrary`].
#[derive(Debug, Clone)]
pub struct RemnantsUiState {
    pub library: RemnantLibrary,
    pub selected_id: Option<String>,
    pub material_filter: String,
    pub status_filter: Option<RemnantStatus>,
    pub show_add_manual: bool,
    pub manual_material: String,
    pub manual_thickness_mm: f64,
    pub manual_width_mm: f64,
    pub manual_height_mm: f64,
    pub manual_location: String,
    pub status_message: String,
    pub units: UnitsConfig,
    ring_geom_cache: BTreeMap<String, CachedRingMesh>,
}

impl Default for RemnantsUiState {
    fn default() -> Self {
        Self {
            library: RemnantLibrary::in_memory(),
            selected_id: None,
            material_filter: String::new(),
            status_filter: None,
            show_add_manual: false,
            manual_material: "SS304".to_string(),
            manual_thickness_mm: 3.0,
            manual_width_mm: 500.0,
            manual_height_mm: 300.0,
            manual_location: String::new(),
            status_message: String::new(),
            units: UnitsConfig::default(),
            ring_geom_cache: BTreeMap::new(),
        }
    }
}

impl RemnantsUiState {
    fn cached_ring(&mut self, rem: &Remnant) -> Option<&CachedRingMesh> {
        let h = hash_rings(&rem.rings);
        let needs_rebuild = self
            .ring_geom_cache
            .get(&rem.id)
            .is_none_or(|c| c.geom_hash != h);
        if needs_rebuild {
            if let Some(built) = build_cached_ring_mesh(&rem.rings) {
                self.ring_geom_cache.insert(rem.id.clone(), built);
            } else {
                self.ring_geom_cache.remove(&rem.id);
            }
        }
        self.ring_geom_cache.get(&rem.id)
    }
    pub fn open_for_data_dir(data_dir: &Path) -> Self {
        match RemnantLibrary::open(data_dir) {
            Ok(library) => {
                let status_message = library
                    .load_error()
                    .map(|e| format!("Recovered corrupt remnants.json (.bad): {e}"))
                    .unwrap_or_default();
                Self {
                    library,
                    status_message,
                    ..Self::default()
                }
            }
            Err(err) => Self {
                status_message: format!("Failed to open remnants.json: {err}"),
                ..Self::default()
            },
        }
    }
}

/// UI state bound directly to [`Ledger`] for real production reporting.
#[derive(Debug, Clone)]
pub struct ReportUiState {
    pub ledger_dir: Option<PathBuf>,
    pub ledger: Option<Ledger>,
    pub real_sources_only: bool,
    pub period_days: usize, // 0 = All, 1 = Today, 7 = 7d, 30 = 30d, 90 = 90d
    pub material_filter: String,
    pub sub_tab: usize, // 0 = Jobs, 1 = Days, 2 = Costs, 3 = Alarms
    pub rates: CostRates,
    pub device_run_info: DeviceRunInfo,
    pub filtered_jobs: Vec<ProductionRecord>,
    pub filtered_alarms: Vec<AlarmRecord>,
    pub summary: SummaryReport,
    pub ledger_summary: LedgerSummary,
    pub days: Vec<DaySummary>,
    pub available_materials: Vec<String>,
    pub status_message: String,
    pub loaded_once: bool,
    pub units: UnitsConfig,
}

impl Default for ReportUiState {
    fn default() -> Self {
        Self::new()
    }
}

impl ReportUiState {
    pub fn new() -> Self {
        Self {
            ledger_dir: None,
            ledger: None,
            real_sources_only: true,
            period_days: 30,
            material_filter: String::new(),
            sub_tab: 0,
            rates: CostRates::default(),
            device_run_info: DeviceRunInfo::default(),
            filtered_jobs: Vec::new(),
            filtered_alarms: Vec::new(),
            summary: SummaryReport::default(),
            ledger_summary: LedgerSummary::default(),
            days: Vec::new(),
            available_materials: Vec::new(),
            status_message: String::new(),
            loaded_once: false,
            units: UnitsConfig::default(),
        }
    }

    pub fn open_for_data_dir(data_dir: &Path) -> Self {
        let report_dir = data_dir.join("Report");
        let ledger = Ledger::open(&report_dir).ok();
        Self {
            ledger_dir: Some(report_dir),
            ledger,
            ..Self::new()
        }
    }

    /// Recompute filtered jobs, alarms, KPI summary, daily bars, and material choices
    /// directly from the real JSONL [`Ledger`].
    pub fn recompute(
        &mut self,
        real_sources_only: bool,
        period_days: usize,
        day_chart: &mut DayChart,
    ) {
        self.real_sources_only = real_sources_only;
        self.period_days = period_days;
        self.loaded_once = true;

        let Some(ref ledger) = self.ledger else {
            self.filtered_jobs.clear();
            self.filtered_alarms.clear();
            self.summary = SummaryReport::default();
            self.ledger_summary = LedgerSummary::default();
            self.days.clear();
            self.available_materials.clear();
            day_chart.bars.clear();
            return;
        };

        let now_s = now_unix_s();
        let since = if period_days == 0 {
            None
        } else {
            Some(now_s - (period_days as f64) * 86_400.0)
        };
        let mat_filter = if self.material_filter.trim().is_empty() {
            None
        } else {
            Some(self.material_filter.trim())
        };

        // Gather distinct materials across all jobs for the filter dropdown.
        let mut mats = BTreeSet::new();
        for rec in ledger.jobs(None).unwrap_or_default() {
            let m = rec.material.trim();
            if !m.is_empty() {
                mats.insert(m.to_string());
            }
        }
        self.available_materials = mats.into_iter().collect();

        let jobs = ledger.jobs_filtered(real_sources_only, since, None, mat_filter);
        let alarms = ledger.alarms_filtered(since, None);
        let sr = summary_report(&jobs, &alarms, &self.rates, Some(now_s));
        let ls = summary(&jobs);
        let day_map = by_day_with_alarms(&jobs, &alarms, Some(now_s));
        let days: Vec<DaySummary> = day_map.into_values().collect();

        day_chart.bars = days
            .iter()
            .filter(|d| d.jobs > 0)
            .map(|d| DayBar {
                day: d.day.clone(),
                cut_m: d.cut_m,
                jobs: d.jobs,
            })
            .collect();

        self.filtered_jobs = jobs;
        self.filtered_alarms = alarms;
        self.summary = sr;
        self.ledger_summary = ls;
        self.days = days;
    }

    pub fn export_csv_bytes(&self) -> Result<Vec<u8>, String> {
        export_csv_bom(&self.filtered_jobs).map_err(|e| e.to_string())
    }

    pub fn export_days_csv_bytes(&self) -> Result<Vec<u8>, String> {
        export_days_csv(&self.days).map_err(|e| e.to_string())
    }

    pub fn export_alarms_csv_bytes(&self) -> Result<Vec<u8>, String> {
        export_alarms_csv(&self.filtered_alarms, Some(now_unix_s())).map_err(|e| e.to_string())
    }

    pub fn export_pdf_bytes(&self, machine_name: &str) -> Result<Vec<u8>, String> {
        let period_label = match self.period_days {
            0 => "All time".to_string(),
            1 => "Today".to_string(),
            n => format!("Last {n} days"),
        };
        let opts = ProductionReportOptions {
            title: "rslaser Production Report".to_string(),
            author: "rslaser".to_string(),
            machine_name: machine_name.to_string(),
            period_label,
            include_alarms: true,
            include_job_table: true,
        };
        render_production_report_pdf(
            &self.ledger_summary,
            &self.days,
            &self.filtered_jobs,
            &self.filtered_alarms,
            &opts,
        )
        .map_err(|e| e.to_string())
    }
}

// =============================================================================
// Top-Level Nest Workspace Shell (`Nest` / `Orders` / `Remnants` / `Approval` / `Add-ons`)
// =============================================================================

/// Render the full **Nest** workspace with all 5 sub-tabs (`0 = Nest`, `1 = Orders`,
/// `2 = Remnants`, `3 = Approval`, `4 = Add-ons`).
#[allow(clippy::too_many_arguments)]
pub fn show_nest_workspace_full(
    ui: &mut egui::Ui,
    sub_tab: &mut usize,
    sheet_width_mm: &mut f64,
    sheet_height_mm: &mut f64,
    ctrl: &mut NestUiController,
    sheet_view: &mut SheetView,
    nest_job: &mut NestJob,
    doc_layers: &IndexMap<i32, LayerParams>,
    tech_store: &TechnologyStore,
    orders: &mut OrdersUiState,
    remnants: &mut RemnantsUiState,
    approval: &mut ApprovalUiState,
    nest_import_contribs: &[ActiveSlotContribution],
    general_contribs: &[ActiveSlotContribution],
    plugin_manager: &PluginManager,
    plugin_ui: &mut PluginHostUiState,
) -> Option<NestOrdersReportAction> {
    if *sub_tab > 4 {
        *sub_tab = 0;
    }
    let pending_n = approval.pending_entries().len();
    let approval_lbl = if pending_n > 0 {
        format!("Approval ({pending_n})")
    } else {
        "Approval".to_string()
    };
    let tabs = [
        "Nest".to_string(),
        "Orders".to_string(),
        "Remnants".to_string(),
        approval_lbl,
        "Add-ons".to_string(),
    ];
    ui.horizontal_wrapped(|ui| {
        for (idx, lbl) in tabs.iter().enumerate() {
            if ui.selectable_label(*sub_tab == idx, lbl).clicked() {
                *sub_tab = idx;
            }
        }
    });
    ui.separator();

    match *sub_tab {
        0 => show_nest_tab(
            ui,
            sheet_width_mm,
            sheet_height_mm,
            ctrl,
            sheet_view,
            nest_job,
            doc_layers,
            tech_store,
            remnants,
            nest_import_contribs,
        ),
        1 => show_orders_tab(ui, orders, nest_import_contribs),
        2 => show_remnants_tab(ui, remnants),
        3 => show_approval_panel(ui, approval, false),
        _ => show_addons_tab(
            ui,
            nest_import_contribs,
            general_contribs,
            plugin_manager,
            plugin_ui,
        ),
    }
}

// =============================================================================
// Sub-Tab 0: Nesting Workspace & True-Shape Concave-Safe Sheet Canvas
// =============================================================================

#[allow(clippy::too_many_arguments)]
pub fn show_nest_tab(
    ui: &mut egui::Ui,
    sheet_width_mm: &mut f64,
    sheet_height_mm: &mut f64,
    ctrl: &mut NestUiController,
    sheet_view: &mut SheetView,
    nest_job: &mut NestJob,
    doc_layers: &IndexMap<i32, LayerParams>,
    tech_store: &TechnologyStore,
    remnants: &RemnantsUiState,
    nest_import_contribs: &[ActiveSlotContribution],
) -> Option<NestOrdersReportAction> {
    let mut action: Option<NestOrdersReportAction> = None;
    let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));

    ctrl.clamp_selected_layout(nest_job.result.layouts.len());

    let layouts_len = nest_job.result.layouts.len();
    let open_proc_tooltip = if layouts_len > 0 {
        format!(
            "Open sheet {} of {} in Process to adjust parameters or cutting strategy",
            ctrl.selected_layout_index + 1,
            layouts_len
        )
    } else {
        "Run Nest first to create a sheet layout".to_string()
    };
    let open_run_tooltip = if layouts_len > 0 {
        format!(
            "Open sheet {} of {} in Run",
            ctrl.selected_layout_index + 1,
            layouts_len
        )
    } else {
        "Run Nest first to create a sheet layout".to_string()
    };
    let bar_h = 30.0;
    let use_single_row = ui.available_width() >= 1080.0;

    let render_input_and_cta =
        |ui: &mut egui::Ui,
         ctrl: &mut NestUiController,
         action: &mut Option<NestOrdersReportAction>| {
            let imp_resp = icons::icon_text_button(
                ui,
                "file-import",
                15.0,
                "Import",
                tokens.text,
                vec2(0.0, bar_h),
                None,
                None,
                false,
            )
            .on_hover_text("Import local DXF/SVG part files");
            imp_resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Import"));
            if imp_resp.clicked() {
                *action = Some(NestOrdersReportAction::ImportNestFiles);
            }

            let add_btn = ui
                .add(egui::Button::new("Add from Design").min_size(vec2(0.0, bar_h)))
                .on_hover_text("Add parts from the active Design document");
            if add_btn.clicked() {
                *action = Some(NestOrdersReportAction::AddFromDesign {
                    only_selected: ctrl.only_selected_from_design,
                });
            }
            ui.checkbox(&mut ctrl.only_selected_from_design, "Only selected");

            for contrib in nest_import_contribs {
                let lbl = contrib.workspace.title.clone();
                let btn = ui.add(egui::Button::new(&lbl).min_size(vec2(0.0, bar_h)));
                btn.widget_info({
                    let l = lbl.clone();
                    move || WidgetInfo::labeled(Role::Button, true, l.clone())
                });
                if btn.clicked() {
                    *action = Some(NestOrdersReportAction::OpenPluginWorkspace {
                        plugin_id: contrib.plugin_id.clone(),
                        workspace_id: contrib.workspace.id.clone(),
                    });
                }
            }

            ui.separator();
            ui.menu_button("Project v", |ui| {
                if ui.button("Open Project").clicked() {
                    *action = Some(NestOrdersReportAction::OpenNestProject);
                    ui.close();
                }
                if ui.button("Save Project").clicked() {
                    *action = Some(NestOrdersReportAction::SaveNestProject { save_as: true });
                    ui.close();
                }
                ui.separator();
                if ui.button("New Job").clicked() {
                    ctrl.project_path = None;
                    ctrl.last_report = None;
                    ctrl.selected_part_row = None;
                    ctrl.selected_placement_index = None;
                    ctrl.dirty = false;
                    ctrl.status_message.clear();
                    *action = Some(NestOrdersReportAction::ClearNestParts);
                    ui.close();
                }
            });

            ui.separator();
            if ctrl.is_running {
                if ui
                    .add(egui::Button::new("Cancel").min_size(vec2(72.0, bar_h)))
                    .clicked()
                {
                    *action = Some(NestOrdersReportAction::CancelNest);
                }
            } else {
                let can_nest = !nest_job.parts.is_empty();
                let run_btn =
                    egui::Button::new(RichText::new("Run Nest").strong().color(if can_nest {
                        tokens.accent_text
                    } else {
                        tokens.disabled
                    }))
                    .fill(if can_nest {
                        tokens.accent
                    } else {
                        tokens.button
                    })
                    .min_size(vec2(86.0, bar_h));
                if ui
                    .add_enabled(can_nest, run_btn)
                    .on_disabled_hover_text("Add parts from Design, CAD files, or Orders first")
                    .clicked()
                {
                    *action = Some(NestOrdersReportAction::RunNest);
                }
            }
        };

    let render_results_and_export =
        |ui: &mut egui::Ui,
         ctrl: &mut NestUiController,
         action: &mut Option<NestOrdersReportAction>| {
            ui.menu_button("Export v", |ui| {
                if ui
                    .add_enabled(layouts_len > 0, egui::Button::new("Apply to Design"))
                    .on_disabled_hover_text("Run Nest first to create a sheet layout")
                    .clicked()
                {
                    *action = Some(NestOrdersReportAction::ApplyToDesign {
                        layout_index: ctrl.selected_layout_index,
                    });
                    ui.close();
                }
                if layouts_len == 0 {
                    let _ = ui
                        .add_enabled(false, egui::Button::new("Capture remnant"))
                        .on_disabled_hover_text(
                            "Run Nest first to compute leftover remnant geometry",
                        );
                }
                if ui
                    .add_enabled(layouts_len > 0, egui::Button::new("Export Summary PDF"))
                    .on_disabled_hover_text("Run Nest first to generate a summary PDF")
                    .clicked()
                {
                    *action = Some(NestOrdersReportAction::ExportNestSummaryPdf);
                    ui.close();
                }
                if ui
                    .add_enabled(layouts_len > 0, egui::Button::new("Export All Sheets"))
                    .on_hover_text("Export every nested sheet layout (DXF / SVG / PDF)")
                    .on_disabled_hover_text("Run Nest first to export sheet layouts")
                    .clicked()
                {
                    ctrl.pending_extra_action = Some(NestExtraAction::ExportAllSheets);
                    ui.close();
                }
            });

            if layouts_len > 0
                && ui
                    .add(egui::Button::new("Capture remnant").min_size(vec2(0.0, bar_h)))
                    .on_hover_text("Save leftover remnant polygon from active sheet")
                    .clicked()
            {
                *action = Some(NestOrdersReportAction::CaptureRemnant);
            }

            if ui
                .add_enabled(
                    layouts_len > 0,
                    egui::Button::new("Send to Queue").min_size(vec2(0.0, bar_h)),
                )
                .on_disabled_hover_text("Run Nest first before sending sheets to the job queue")
                .clicked()
            {
                *action = Some(NestOrdersReportAction::SendAllToQueue);
            }

            let proc_resp = ui
                .add_enabled(
                    layouts_len > 0,
                    egui::Button::new("Open in Process").min_size(vec2(0.0, bar_h)),
                )
                .on_hover_text(&open_proc_tooltip)
                .on_disabled_hover_text("Run Nest first to create a sheet layout");
            if proc_resp.clicked() {
                *action = Some(NestOrdersReportAction::OpenSheetInProcess {
                    layout_index: ctrl.selected_layout_index,
                });
            }

            let open_resp = ui
                .add_enabled(
                    layouts_len > 0,
                    egui::Button::new("Open in Run").min_size(vec2(0.0, bar_h)),
                )
                .on_hover_text(&open_run_tooltip)
                .on_disabled_hover_text("Run Nest first to create a sheet layout");
            if open_resp.clicked() {
                *action = Some(NestOrdersReportAction::OpenSheetInRun {
                    layout_index: ctrl.selected_layout_index,
                });
            }
        };

    // Single crisp 32px-tall action bar (wraps gracefully only below 960px)
    if use_single_row {
        let bar_w = ui.available_width();
        ui.allocate_ui_with_layout(
            vec2(bar_w, 32.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                render_input_and_cta(ui, ctrl, &mut action);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    render_results_and_export(ui, ctrl, &mut action);
                });
            },
        );
    } else {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            render_input_and_cta(ui, ctrl, &mut action);
            ui.separator();
            render_results_and_export(ui, ctrl, &mut action);
        });
    }

    if ctrl.is_running {
        ui.add(
            egui::ProgressBar::new(ctrl.progress_fraction.clamp(0.0, 1.0))
                .text(&ctrl.progress_message),
        );
    }

    // Unplaced warning banner
    if let Some(ref rep) = ctrl.last_report {
        let total_unplaced: usize = rep.unplaced.values().sum();
        if total_unplaced > 0 {
            let names: Vec<String> = rep
                .unplaced
                .iter()
                .filter(|(_, count)| **count > 0)
                .map(|(pid, count)| {
                    let pname = nest_job
                        .parts
                        .iter()
                        .find(|p| p.id == *pid)
                        .map(|p| p.name.as_str())
                        .unwrap_or("Part");
                    format!("{pname}: {count}")
                })
                .collect();
            egui::Frame::group(ui.style())
                .fill(tokens.warning_fill)
                .stroke(Stroke::new(1.0, tokens.warning))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(format!(
                            "Warning: {total_unplaced} part(s) could not be placed ({})",
                            names.join(", ")
                        ))
                        .color(tokens.on_warning)
                        .strong(),
                    );
                });
        }
    }

    ui.separator();

    // Multi-sheet result selector bar (rendered above the split so layout tabs appear first in DOM / AccessKit order).
    if !nest_job.result.layouts.is_empty() {
        ui.horizontal_wrapped(|ui| {
            ui.strong("Result sheets:");
            for (idx, lay) in nest_job.result.layouts.iter().enumerate() {
                let lbl = format!("Sheet {} ({:.1}%)", idx + 1, lay.utilization * 100.0);
                let selected = ctrl.selected_layout_index == idx;
                if ui.selectable_label(selected, &lbl).clicked() {
                    ctrl.selected_layout_index = idx;
                    ctrl.selected_placement_index = None;
                    ctrl.sync_sheet_view(nest_job, sheet_view);
                    action = Some(NestOrdersReportAction::SelectLayout { layout_index: idx });
                }
            }
            ui.label(
                RichText::new(format!(
                    "{} / {}",
                    ctrl.selected_layout_index + 1,
                    nest_job.result.layouts.len()
                ))
                .small()
                .weak(),
            );
        });
        ui.separator();
    }

    let wide = ui.available_width() >= 920.0;
    if wide {
        let total_w = ui.available_width();
        let sep_gap = (ui.spacing().item_spacing.x * 2.0 + 14.0).max(30.0);
        let left_w = (total_w * 0.42)
            .clamp(340.0, 540.0)
            .min((total_w - 360.0 - sep_gap).max(300.0));
        let right_w = (total_w - left_w - sep_gap).max(260.0);
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(left_w);
                ui.set_max_width(left_w);
                egui::ScrollArea::vertical()
                    .id_salt("nest_left_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if let Some(a) = show_nest_parts_section(ui, ctrl, nest_job) {
                            action = Some(a);
                        }
                        ui.separator();
                        if let Some(a) = show_nest_process_and_leads_section(
                            ui, ctrl, nest_job, doc_layers, tech_store,
                        ) {
                            action = Some(a);
                        }
                        ui.separator();
                        if let Some(a) = show_nest_stock_section(
                            ui,
                            sheet_width_mm,
                            sheet_height_mm,
                            ctrl,
                            nest_job,
                            remnants,
                        ) {
                            action = Some(a);
                        }
                    });
            });
            ui.separator();
            ui.vertical(|ui| {
                ui.set_width(right_w);
                ui.set_max_width(right_w);
                egui::ScrollArea::vertical()
                    .id_salt("nest_right_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        if let Some(a) =
                            show_nest_canvas_and_results(ui, ctrl, sheet_view, nest_job)
                        {
                            action = Some(a);
                        }
                    });
            });
        });
    } else {
        egui::ScrollArea::vertical()
            .id_salt("nest_narrow_scroll")
            .show(ui, |ui| {
                if let Some(a) = show_nest_canvas_and_results(ui, ctrl, sheet_view, nest_job) {
                    action = Some(a);
                }
                ui.separator();
                if let Some(a) = show_nest_parts_section(ui, ctrl, nest_job) {
                    action = Some(a);
                }
                ui.separator();
                if let Some(a) =
                    show_nest_process_and_leads_section(ui, ctrl, nest_job, doc_layers, tech_store)
                {
                    action = Some(a);
                }
                ui.separator();
                if let Some(a) = show_nest_stock_section(
                    ui,
                    sheet_width_mm,
                    sheet_height_mm,
                    ctrl,
                    nest_job,
                    remnants,
                ) {
                    action = Some(a);
                }
            });
    }

    action
}

fn show_nest_parts_section(
    ui: &mut egui::Ui,
    ctrl: &mut NestUiController,
    nest_job: &mut NestJob,
) -> Option<NestOrdersReportAction> {
    let mut action = None;
    let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
    ui.horizontal(|ui| {
        ui.strong(format!("Parts ({})", nest_job.parts.len()));
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui
                .add_enabled(!nest_job.parts.is_empty(), egui::Button::new("Clear All"))
                .on_disabled_hover_text("Part list is already empty")
                .clicked()
            {
                action = Some(NestOrdersReportAction::ClearNestParts);
            }
        });
    });

    if nest_job.parts.is_empty() {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_min_width((ui.available_width() - 4.0).max(160.0));
            ui.vertical_centered(|ui| {
                ui.add_space(10.0);
                ui.label(
                    RichText::new("No parts added yet. Use Import or Add from Design above.")
                        .weak()
                        .italics(),
                );
                ui.add_space(10.0);
            });
        });
        return action;
    }

    let (len_mul, len_unit) = nest_len_factor_unit(&ctrl.units);
    let mut remove_id: Option<usize> = None;

    egui::ScrollArea::horizontal()
        .id_salt("nest_parts_hscroll")
        .show(ui, |ui| {
            egui::Grid::new("nest_parts_table_grid")
                .num_columns(6)
                .striped(true)
                .min_row_height(34.0)
                .spacing(vec2(8.0, 4.0))
                .show(ui, |ui| {
                    ui.strong("Part");
                    ui.strong("Qty");
                    ui.strong("Rot");
                    ui.strong("In-Hole");
                    ui.strong("Mirror");
                    ui.strong("");
                    ui.end_row();

                    for (idx, np) in nest_job.parts.iter_mut().enumerate() {
                        let part_id = np.id;
                        let cached = ctrl.cached_part(np).clone();
                        let (w, h, area, holes) = cached.metrics;
                        let placed = nest_job.result.placed.get(&part_id).copied().unwrap_or(0);
                        let unplaced = ctrl
                            .last_report
                            .as_ref()
                            .and_then(|r| r.unplaced.get(&part_id).copied())
                            .unwrap_or(0);
                        let badge = ctrl.part_order_badge(np);
                        let thumb_col = PART_PALETTE[idx % PART_PALETTE.len()];
                        let max_q = ctrl
                            .exec_config
                            .max_quantity
                            .get(&part_id)
                            .copied()
                            .unwrap_or(0);
                        let prio_val = ctrl.exec_config.priority.get(&part_id).copied().unwrap_or(0);
                        let area_txt = if len_unit == "in" {
                            format!("{:.2} in²", area * len_mul * len_mul)
                        } else {
                            format!("{area:.0} mm²")
                        };
                        let detail_tip = format!(
                            "{} · {}×{} {len_unit} · {area_txt} · {holes} hole(s) · Placed {placed}/{}{}{} · Prio {prio_val}",
                            np.name,
                            fmt_nest_dim(w, &ctrl.units),
                            fmt_nest_dim(h, &ctrl.units),
                            np.quantity,
                            if unplaced > 0 {
                                format!(" ({unplaced} unplaced)")
                            } else {
                                String::new()
                            },
                            if max_q > 0 {
                                format!(" · Max {max_q}")
                            } else {
                                String::new()
                            },
                        );

                        // Col 0: Thumbnail + Name + WxH subtitle
                        ui.push_id(("np_part", part_id), |ui| {
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                let (tr, tresp) =
                                    ui.allocate_exact_size(vec2(32.0, 24.0), Sense::click());
                                tresp.widget_info({
                                    let lbl = format!("Thumbnail for {}", np.name);
                                    move || WidgetInfo::labeled(Role::Image, true, lbl.clone())
                                });
                                paint_cached_part_thumbnail(
                                    &ui.painter_at(tr),
                                    tr,
                                    &cached,
                                    Color32::from_rgb(0x13, 0x17, 0x1C),
                                    thumb_col.linear_multiply(0.45),
                                    thumb_col,
                                    Color32::from_rgb(0xFF, 0xB3, 0x00),
                                );
                                if tresp.clicked() {
                                    ctrl.selected_part_row = Some(idx);
                                }
                                ui.vertical(|ui| {
                                    ui.set_min_width(136.0);
                                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                                    let selected = ctrl.selected_part_row == Some(idx);
                                    let name_resp = ui
                                        .selectable_label(selected, &np.name)
                                        .on_hover_text(&detail_tip);
                                    if name_resp.clicked() {
                                        ctrl.selected_part_row = Some(idx);
                                    }
                                    let mut sub = format!(
                                        "{}×{} {len_unit}",
                                        fmt_nest_dim(w, &ctrl.units),
                                        fmt_nest_dim(h, &ctrl.units)
                                    );
                                    if unplaced > 0 {
                                        sub.push_str(&format!(" · {unplaced} miss"));
                                    } else if placed > 0 {
                                        sub.push_str(&format!(" · {placed}/{}", np.quantity));
                                    } else if let Some(b) = badge {
                                        sub.push_str(&format!(" · {b}"));
                                    }
                                    ui.label(
                                        RichText::new(sub)
                                            .small()
                                            .monospace()
                                            .color(if unplaced > 0 {
                                                tokens.warning
                                            } else {
                                                tokens.muted
                                            }),
                                    )
                                    .on_hover_text(&detail_tip);
                                });
                            });
                        });

                        // Col 1: Qty
                        ui.push_id(("np_qty", part_id), |ui| {
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                if ui
                                    .add_sized(
                                        vec2(48.0, 22.0),
                                        egui::DragValue::new(&mut np.quantity).range(1..=10_000),
                                    )
                                    .changed()
                                {
                                    ctrl.dirty = true;
                                }
                            });
                        });

                        // Col 2: Rotations preset
                        ui.push_id(("np_rot", part_id), |ui| {
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                let cur_preset = RotationPreset::from_angles(&np.rotations_deg);
                                let rot_cb = egui::ComboBox::from_id_salt(("rot_combo", part_id))
                                    .width(68.0)
                                    .selected_text(cur_preset.label())
                                    .show_ui(ui, |ui| {
                                        for preset in RotationPreset::ALL {
                                            if ui
                                                .selectable_label(
                                                    cur_preset == preset,
                                                    preset.label(),
                                                )
                                                .clicked()
                                            {
                                                np.rotations_deg = preset.angles();
                                                ctrl.dirty = true;
                                            }
                                        }
                                    });
                                rot_cb.response.widget_info({
                                    let lbl = format!(
                                        "Rotation for {} ({})",
                                        np.name,
                                        cur_preset.label()
                                    );
                                    move || WidgetInfo::labeled(Role::ComboBox, true, lbl.clone())
                                });
                            });
                        });

                        // Col 3: In-Hole checkbox (preserves AccessKit query "in hole" / "In hole")
                        ui.push_id(("np_inhole", part_id), |ui| {
                            ui.with_layout(
                                Layout::centered_and_justified(egui::Direction::LeftToRight),
                                |ui| {
                                    let ih_resp = ui
                                        .checkbox(&mut np.allow_in_hole, "")
                                        .on_hover_text(
                                            "Allow nesting this part inside larger holes",
                                        );
                                    ih_resp.widget_info({
                                        let lbl = format!("Allow {} in hole", np.name);
                                        move || {
                                            WidgetInfo::labeled(Role::CheckBox, true, lbl.clone())
                                        }
                                    });
                                    if ih_resp.changed() {
                                        ctrl.dirty = true;
                                    }
                                },
                            );
                        });

                        // Col 4: Mirror checkbox
                        ui.push_id(("np_mirror", part_id), |ui| {
                            ui.with_layout(
                                Layout::centered_and_justified(egui::Direction::LeftToRight),
                                |ui| {
                                    let mir_resp = ui
                                        .checkbox(&mut np.allow_mirror, "")
                                        .on_hover_text(
                                            "Allow mirroring this part during nesting",
                                        );
                                    mir_resp.widget_info({
                                        let lbl = format!("Allow mirror {}", np.name);
                                        move || {
                                            WidgetInfo::labeled(Role::CheckBox, true, lbl.clone())
                                        }
                                    });
                                    if mir_resp.changed() {
                                        ctrl.dirty = true;
                                    }
                                },
                            );
                        });

                        // Col 5: Delete
                        ui.push_id(("np_del", part_id), |ui| {
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                let del_resp = ui
                                    .small_button("×")
                                    .on_hover_text(format!("Remove {}", np.name));
                                del_resp.widget_info({
                                    let lbl = format!("Remove {}", np.name);
                                    move || WidgetInfo::labeled(Role::Button, true, lbl.clone())
                                });
                                if del_resp.clicked() {
                                    remove_id = Some(part_id);
                                }
                            });
                        });

                        ui.end_row();
                    }
                });
        });

    if let Some(pid) = remove_id {
        action = Some(NestOrdersReportAction::RemoveNestPart { part_id: pid });
    }

    // Selected part detail strip (keeps Max filler cap, Priority, and full metrics editable!)
    if let Some(sel_idx) = ctrl.selected_part_row
        && let Some(np) = nest_job.parts.get(sel_idx)
    {
        let part_id = np.id;
        let pname = np.name.clone();
        let min_q = np.quantity;
        let (w, h, area, holes) = ctrl.cached_part(np).metrics;
        let badge = ctrl.part_order_badge(np);
        ui.add_space(4.0);
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(pname).strong().small());
                let area_txt = if len_unit == "in" {
                    format!("{:.2} in²", area * len_mul * len_mul)
                } else {
                    format!("{area:.0} mm²")
                };
                ui.label(
                    RichText::new(format!(
                        "{}×{} {len_unit} · {area_txt} · {holes} hole(s)",
                        fmt_nest_dim(w, &ctrl.units),
                        fmt_nest_dim(h, &ctrl.units)
                    ))
                    .small()
                    .weak()
                    .monospace(),
                );
                if let Some(b) = badge {
                    ui.label(RichText::new(b).small().color(tokens.info));
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Max qty:").small());
                let mut max_q = ctrl
                    .exec_config
                    .max_quantity
                    .get(&part_id)
                    .copied()
                    .unwrap_or(0);
                if ui
                    .add(
                        egui::DragValue::new(&mut max_q)
                            .range(0..=10_000)
                            .custom_formatter(|v, _| {
                                if v <= 0.5 {
                                    "-".to_string()
                                } else {
                                    format!("{}", v.round_ties_even() as usize)
                                }
                            }),
                    )
                    .on_hover_text("Optional filler cap (0 = disabled)")
                    .changed()
                {
                    if max_q == 0 {
                        ctrl.exec_config.max_quantity.remove(&part_id);
                    } else {
                        ctrl.exec_config
                            .max_quantity
                            .insert(part_id, max_q.max(min_q));
                    }
                    ctrl.dirty = true;
                }
                ui.separator();
                ui.label(RichText::new("Priority:").small());
                let prio = ctrl.exec_config.priority.entry(part_id).or_insert(0);
                if ui
                    .add(egui::DragValue::new(prio).range(-100..=100))
                    .changed()
                {
                    ctrl.dirty = true;
                }
            });
        });
    }

    action
}

fn show_nest_process_and_leads_section(
    ui: &mut egui::Ui,
    ctrl: &mut NestUiController,
    nest_job: &NestJob,
    doc_layers: &IndexMap<i32, LayerParams>,
    tech_store: &TechnologyStore,
) -> Option<NestOrdersReportAction> {
    let mut action = None;
    let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
    let (len_mul, len_unit) = nest_len_factor_unit(&ctrl.units);
    let len_suffix = format!(" {len_unit}");

    let active_lp = doc_layers.get(&ctrl.target_layer);
    let layer_badge = if let Some(lp) = active_lp {
        format!(
            "L{} · {} · {:.0}% · {}",
            ctrl.target_layer,
            fmt_nest_speed(lp.speed, &ctrl.units),
            lp.power_pct,
            nest_gas_short_name(lp.gas)
        )
    } else {
        format!("L{} · Default", ctrl.target_layer)
    };

    ui.horizontal(|ui| {
        ui.strong("Cutting Process & Leads");
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.label(
                RichText::new(&layer_badge)
                    .small()
                    .monospace()
                    .color(tokens.info),
            );
        });
    });

    let all_recipes = tech_store.list().unwrap_or_default();
    let selected_recipe_label = ctrl
        .selected_recipe_id
        .as_deref()
        .and_then(|rid| all_recipes.iter().find(|r| r.id == rid))
        .map(|r| {
            format!(
                "{} {} {len_unit} · {} · {}W",
                r.key.material,
                fmt_nest_thk(r.key.thickness_mm, &ctrl.units),
                r.key.gas,
                r.key.power_w
            )
        })
        .unwrap_or_else(|| {
            if !ctrl.material.trim().is_empty() && ctrl.thickness_mm > 0.0 {
                format!(
                    "{} {} {len_unit} (custom)",
                    ctrl.material.trim(),
                    fmt_nest_thk(ctrl.thickness_mm, &ctrl.units)
                )
            } else {
                "Select cutting recipe...".to_string()
            }
        });

    let sample_part = ctrl
        .selected_part_row
        .and_then(|idx| nest_job.parts.get(idx))
        .or_else(|| nest_job.parts.first())
        .and_then(|np| np.parts.first());
    let has_any_leads = nest_job.parts.iter().any(|np| {
        np.parts.iter().any(|p| {
            p.craft.lead_in.kind != 0
                || p.craft.lead_out.kind != 0
                || p.contours.iter().any(|c| {
                    c.craft
                        .as_ref()
                        .is_some_and(|cr| cr.lead_in.kind != 0 || cr.lead_out.kind != 0)
                })
        })
    });
    let lead_summary = if let Some(p) = sample_part {
        let li = &p.craft.lead_in;
        let lo = &p.craft.lead_out;
        if li.kind == 0 && lo.kind == 0 {
            "None".to_string()
        } else {
            let in_txt = if li.kind == 0 {
                "None".to_string()
            } else {
                format!(
                    "{} {}",
                    nest_lead_kind_name(li.kind),
                    fmt_nest_dim(li.length, &ctrl.units)
                )
            };
            let out_txt = if lo.kind == 0 {
                "None".to_string()
            } else {
                format!(
                    "{} {}",
                    nest_lead_kind_name(lo.kind),
                    fmt_nest_dim(lo.length, &ctrl.units)
                )
            };
            format!("{in_txt} / {out_txt} {len_unit}")
        }
    } else {
        "Add parts first".to_string()
    };

    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_min_width((ui.available_width() - 4.0).max(180.0));
        egui::Grid::new("nest_process_leads_grid")
            .num_columns(2)
            .spacing(vec2(10.0, 6.0))
            .show(ui, |ui| {
                // Row 1: Cutting Recipe (from TechnologyStore)
                ui.label("Recipe:");
                let rec_w = (ui.available_width() - 6.0).clamp(160.0, 340.0);
                let rec_cb = egui::ComboBox::from_id_salt("nest_cutting_recipe_cb")
                    .width(rec_w)
                    .selected_text(&selected_recipe_label)
                    .show_ui(ui, |ui| {
                        if all_recipes.is_empty() {
                            ui.label(RichText::new("No recipes in Technology Library").weak());
                        } else {
                            let mat_filter = ctrl.material.trim().to_ascii_lowercase();
                            for rec in &all_recipes {
                                let matches_mat = mat_filter.is_empty()
                                    || rec.key.material.to_ascii_lowercase().contains(&mat_filter);
                                let item_lbl = format!(
                                    "{} {} {len_unit} · {} · {} · {}W",
                                    rec.key.material,
                                    fmt_nest_thk(rec.key.thickness_mm, &ctrl.units),
                                    rec.key.gas,
                                    rec.key.nozzle,
                                    rec.key.power_w
                                );
                                let txt = if matches_mat && !mat_filter.is_empty() {
                                    RichText::new(&item_lbl).strong()
                                } else {
                                    RichText::new(&item_lbl)
                                };
                                let is_sel =
                                    ctrl.selected_recipe_id.as_deref() == Some(rec.id.as_str());
                                if ui.selectable_label(is_sel, txt).clicked() {
                                    ctrl.selected_recipe_id = Some(rec.id.clone());
                                    ctrl.material = rec.key.material.clone();
                                    ctrl.thickness_mm = rec.key.thickness_mm;
                                    ctrl.dirty = true;
                                    action = Some(NestOrdersReportAction::AssignNestRecipe {
                                        layer: ctrl.target_layer,
                                        recipe_id: rec.id.clone(),
                                    });
                                }
                            }
                        }
                    });
                rec_cb.response.widget_info({
                    let lbl = format!("Cutting recipe ({selected_recipe_label})");
                    move || WidgetInfo::labeled(Role::ComboBox, true, lbl.clone())
                });
                ui.end_row();

                // Row 2: Layer + Sheet Material + Thickness
                ui.label("Stock:");
                ui.horizontal_wrapped(|ui| {
                    let layer_lbl = format!("L{}", ctrl.target_layer);
                    let layer_cb = egui::ComboBox::from_id_salt("nest_target_layer_cb")
                        .width(54.0)
                        .selected_text(&layer_lbl)
                        .show_ui(ui, |ui| {
                            for li in 0..=10 {
                                if ui
                                    .selectable_label(ctrl.target_layer == li, format!("L{li}"))
                                    .clicked()
                                {
                                    ctrl.target_layer = li;
                                    ctrl.dirty = true;
                                    action =
                                        Some(NestOrdersReportAction::ApplyNestLayer { layer: li });
                                }
                            }
                        });
                    layer_cb.response.widget_info({
                        let lbl = format!("Nest cutting layer ({layer_lbl})");
                        move || WidgetInfo::labeled(Role::ComboBox, true, lbl.clone())
                    });

                    let mat_r = ui.add(
                        egui::TextEdit::singleline(&mut ctrl.material)
                            .hint_text("Material")
                            .desired_width(110.0),
                    );
                    mat_r.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Sheet material"));
                    if mat_r.changed() {
                        ctrl.dirty = true;
                    }

                    let mut disp_thk = ctrl.thickness_mm * len_mul;
                    let thk_r = ui.add(
                        egui::DragValue::new(&mut disp_thk)
                            .range(0.0..=(100.0 * len_mul))
                            .speed(if len_unit == "in" { 0.005 } else { 0.1 })
                            .max_decimals(if len_unit == "in" { 3 } else { 2 })
                            .suffix(len_suffix.as_str()),
                    );
                    thk_r.widget_info(|| {
                        WidgetInfo::labeled(
                            Role::SpinButton,
                            true,
                            format!("Sheet thickness ({len_unit})"),
                        )
                    });
                    if thk_r.changed() {
                        ctrl.thickness_mm = (disp_thk / len_mul).clamp(0.0, 100.0);
                        ctrl.dirty = true;
                    }
                });
                ui.end_row();

                // Row 3: Lead-In / Lead-Out controls
                ui.label("Leads:");
                ui.horizontal_wrapped(|ui| {
                    let can_cfg = !nest_job.parts.is_empty();
                    let cfg_btn = ui
                        .add_enabled(can_cfg, egui::Button::new("Configure Leads..."))
                        .on_hover_text(
                            "Configure Line, Arc, or Line+Arc lead-ins, lead-outs, and small-hole rules",
                        )
                        .on_disabled_hover_text("Import or add parts to Nest first");
                    if cfg_btn.clicked() {
                        action = Some(NestOrdersReportAction::OpenNestLeadsDialog);
                    }
                    if ui
                        .add_enabled(can_cfg && has_any_leads, egui::Button::new("Clear"))
                        .on_hover_text("Clear lead-ins and lead-outs on Nest parts")
                        .on_disabled_hover_text("No active leads on Nest parts")
                        .clicked()
                    {
                        action = Some(NestOrdersReportAction::ClearNestLeads);
                    }
                    ui.label(
                        RichText::new(&lead_summary)
                            .small()
                            .monospace()
                            .color(if has_any_leads {
                                tokens.text
                            } else {
                                tokens.muted
                            }),
                    );
                });
                ui.end_row();

                // Row 4: Kerf & Micro-joints quick craft bar
                ui.label("Craft:");
                ui.horizontal_wrapped(|ui| {
                    let can_craft = !nest_job.parts.is_empty();
                    let kerf_lbl = match ctrl.kerf_mode {
                        1 => "Kerf Out",
                        -1 => "Kerf In",
                        _ => "Kerf Off",
                    };
                    let kerf_cb = egui::ComboBox::from_id_salt("nest_kerf_mode_cb")
                        .width(78.0)
                        .selected_text(kerf_lbl)
                        .show_ui(ui, |ui| {
                            for (m, lbl) in [(0, "Kerf Off"), (1, "Kerf Out"), (-1, "Kerf In")] {
                                if ui.selectable_label(ctrl.kerf_mode == m, lbl).clicked() {
                                    ctrl.kerf_mode = m;
                                    if can_craft {
                                        action = Some(NestOrdersReportAction::ApplyNestKerf {
                                            mode: ctrl.kerf_mode,
                                            width_mm: ctrl.kerf_width_mm,
                                        });
                                    }
                                }
                            }
                        });
                    kerf_cb.response.widget_info({
                        let lbl = format!("Nest kerf compensation ({kerf_lbl})");
                        move || WidgetInfo::labeled(Role::ComboBox, true, lbl.clone())
                    });

                    if ctrl.kerf_mode != 0 {
                        let mut disp_kw = ctrl.kerf_width_mm * len_mul;
                        if ui
                            .add(
                                egui::DragValue::new(&mut disp_kw)
                                    .range((0.01 * len_mul)..=(5.0 * len_mul))
                                    .speed(if len_unit == "in" { 0.001 } else { 0.02 })
                                    .max_decimals(if len_unit == "in" { 4 } else { 2 })
                                    .suffix(len_suffix.as_str()),
                            )
                            .changed()
                        {
                            ctrl.kerf_width_mm = (disp_kw / len_mul).clamp(0.01, 5.0);
                            if can_craft {
                                action = Some(NestOrdersReportAction::ApplyNestKerf {
                                    mode: ctrl.kerf_mode,
                                    width_mm: ctrl.kerf_width_mm,
                                });
                            }
                        }
                    }

                    ui.separator();
                    ui.label(RichText::new("Tabs:").small());
                    ui.add(
                        egui::DragValue::new(&mut ctrl.micro_joint_count)
                            .range(0..=32)
                            .prefix("×"),
                    )
                    .on_hover_text("Number of micro-joints (holding tabs) per outer contour");
                    let mut disp_jw = ctrl.micro_joint_width_mm * len_mul;
                    if ui
                        .add(
                            egui::DragValue::new(&mut disp_jw)
                                .range((0.05 * len_mul)..=(10.0 * len_mul))
                                .speed(if len_unit == "in" { 0.002 } else { 0.05 })
                                .max_decimals(if len_unit == "in" { 3 } else { 2 })
                                .suffix(len_suffix.as_str()),
                        )
                        .on_hover_text("Micro-joint tab width")
                        .changed()
                    {
                        ctrl.micro_joint_width_mm = (disp_jw / len_mul).clamp(0.05, 10.0);
                    }
                    if ui
                        .add_enabled(can_craft, egui::Button::new("Apply Tabs").small())
                        .on_disabled_hover_text("Import or add parts to Nest first")
                        .clicked()
                    {
                        action = Some(NestOrdersReportAction::ApplyNestMicroJoints {
                            count: ctrl.micro_joint_count,
                            width_mm: ctrl.micro_joint_width_mm,
                        });
                    }
                });
                ui.end_row();
            });
    });

    action
}

fn show_nest_stock_section(
    ui: &mut egui::Ui,
    sheet_width_mm: &mut f64,
    sheet_height_mm: &mut f64,
    ctrl: &mut NestUiController,
    nest_job: &mut NestJob,
    remnants: &RemnantsUiState,
) -> Option<NestOrdersReportAction> {
    let mut action = None;

    let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
    let (len_mul, len_unit) = nest_len_factor_unit(&ctrl.units);
    let len_suffix = format!(" {len_unit}");
    let dim_decimals = if len_unit == "in" { 2 } else { 1 };
    let dim_speed = if len_unit == "in" { 0.25 } else { 5.0 };

    let bed_w_mm = ctrl.machine_bed_mm[0].max(1.0);
    let bed_h_mm = ctrl.machine_bed_mm[1].max(1.0);
    let bed_w_str = fmt_nest_dim(bed_w_mm, &ctrl.units);
    let bed_h_str = fmt_nest_dim(bed_h_mm, &ctrl.units);
    let bed_indicator = if ctrl.active_machine_name.trim().is_empty() {
        format!("Bed: {bed_w_str} × {bed_h_str} {len_unit}")
    } else {
        format!(
            "{} bed: {bed_w_str} × {bed_h_str} {len_unit}",
            ctrl.active_machine_name.trim()
        )
    };

    ui.horizontal_wrapped(|ui| {
        ui.strong("Stock Sheets");
        ui.separator();
        ui.label(
            RichText::new(&bed_indicator)
                .small()
                .monospace()
                .color(tokens.info),
        );
        if ui
            .small_button("Match Bed")
            .on_hover_text("Resize stock sheet dimensions to match the active machine bed")
            .clicked()
        {
            *sheet_width_mm = bed_w_mm;
            *sheet_height_mm = bed_h_mm;
            ctrl.new_sheet_width_mm = bed_w_mm;
            ctrl.new_sheet_height_mm = bed_h_mm;
            let total_placements: usize = nest_job
                .result
                .layouts
                .iter()
                .map(|l| l.placements.len())
                .sum();
            if nest_job.sheets.len() == 1
                && total_placements == 0
                && nest_job.sheets[0].boundary.is_none()
                && nest_job.sheets[0].holes.is_empty()
            {
                nest_job.sheets[0].width = bed_w_mm;
                nest_job.sheets[0].height = bed_h_mm;
            }
            ctrl.dirty = true;
        }
    });

    if let Some(over_sh) = nest_job
        .sheets
        .iter()
        .find(|sh| sh.width > bed_w_mm + 1e-3 || sh.height > bed_h_mm + 1e-3)
    {
        let sh_w_str = fmt_nest_dim(over_sh.width, &ctrl.units);
        let sh_h_str = fmt_nest_dim(over_sh.height, &ctrl.units);
        let mach_desc = if ctrl.active_machine_name.trim().is_empty() {
            "active machine".to_string()
        } else {
            ctrl.active_machine_name.trim().to_string()
        };
        let warn_text = format!(
            "Warning: Stock sheet '{}' ({sh_w_str} × {sh_h_str} {len_unit}) exceeds {mach_desc} bed ({bed_w_str} × {bed_h_str} {len_unit}).",
            over_sh.name
        );
        egui::Frame::new()
            .fill(tokens.warning_fill)
            .stroke(Stroke::new(1.0, tokens.warning))
            .corner_radius(CornerRadius::same(4))
            .inner_margin(egui::Margin::symmetric(8, 4))
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    icons::show_icon(ui, "alert-triangle", 14.0, tokens.on_warning);
                    ui.label(
                        RichText::new(warn_text)
                            .small()
                            .strong()
                            .color(tokens.on_warning),
                    );
                });
            });
    }
    ui.horizontal_wrapped(|ui| {
        ui.label("Default:");
        let mut disp_w = *sheet_width_mm * len_mul;
        if ui
            .add(
                egui::DragValue::new(&mut disp_w)
                    .range((50.0 * len_mul)..=(10_000.0 * len_mul))
                    .speed(dim_speed)
                    .max_decimals(dim_decimals)
                    .suffix(len_suffix.as_str()),
            )
            .changed()
        {
            *sheet_width_mm = (disp_w / len_mul).clamp(50.0, 10_000.0);
            ctrl.new_sheet_width_mm = *sheet_width_mm;
            if nest_job.sheets.len() == 1
                && nest_job.sheets[0].boundary.is_none()
                && nest_job.sheets[0].holes.is_empty()
            {
                nest_job.sheets[0].width = *sheet_width_mm;
            }
            ctrl.dirty = true;
        }
        ui.label("×");
        let mut disp_h = *sheet_height_mm * len_mul;
        if ui
            .add(
                egui::DragValue::new(&mut disp_h)
                    .range((50.0 * len_mul)..=(6_000.0 * len_mul))
                    .speed(dim_speed)
                    .max_decimals(dim_decimals)
                    .suffix(len_suffix.as_str()),
            )
            .changed()
        {
            *sheet_height_mm = (disp_h / len_mul).clamp(50.0, 6_000.0);
            ctrl.new_sheet_height_mm = *sheet_height_mm;
            if nest_job.sheets.len() == 1
                && nest_job.sheets[0].boundary.is_none()
                && nest_job.sheets[0].holes.is_empty()
            {
                nest_job.sheets[0].height = *sheet_height_mm;
            }
            ctrl.dirty = true;
        }
        ui.label("Qty:");
        ui.add(egui::DragValue::new(&mut ctrl.new_sheet_qty).range(1..=9999));
        if ui.button("Add Sheet").clicked() {
            ctrl.new_sheet_width_mm = *sheet_width_mm;
            ctrl.new_sheet_height_mm = *sheet_height_mm;
            action = Some(NestOrdersReportAction::AddStandardSheet);
        }
    });

    egui::CollapsingHeader::new(format!("Sheet list ({})", nest_job.sheets.len()))
        .id_salt("nest_stock_sheets_collapse")
        .default_open(nest_job.result.layouts.is_empty())
        .show(ui, |ui| {
            egui::ScrollArea::horizontal()
                .id_salt("nest_sheets_hscroll")
                .show(ui, |ui| {
                    let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
                    egui::Grid::new("nest_sheets_grid")
                        .num_columns(6)
                        .striped(true)
                        .spacing(vec2(10.0, 4.0))
                        .show(ui, |ui| {
                            ui.strong("Sheet");
                            ui.strong(format!("Width ({len_unit})"));
                            ui.strong(format!("Height ({len_unit})"));
                            ui.strong("Qty");
                            ui.strong("Shape");
                            ui.strong("");
                            ui.end_row();
                            let mut remove_sheet_id: Option<usize> = None;
                            for sh in &mut nest_job.sheets {
                                let sid = sh.id;
                                let is_irregular = sh.boundary.is_some() || !sh.holes.is_empty();
                                ui.push_id(("sh_name", sid), |ui| {
                                    ui.label(&sh.name);
                                });
                                if is_irregular {
                                    ui.label(
                                        RichText::new(fmt_nest_dim(sh.width, &ctrl.units))
                                            .monospace(),
                                    );
                                    ui.label(
                                        RichText::new(fmt_nest_dim(sh.height, &ctrl.units))
                                            .monospace(),
                                    );
                                } else {
                                    ui.push_id(("sh_w", sid), |ui| {
                                        let mut sw_disp = sh.width * len_mul;
                                        if ui
                                            .add(
                                                egui::DragValue::new(&mut sw_disp)
                                                    .range((50.0 * len_mul)..=(10_000.0 * len_mul))
                                                    .speed(dim_speed)
                                                    .max_decimals(dim_decimals),
                                            )
                                            .changed()
                                        {
                                            sh.width = (sw_disp / len_mul).clamp(50.0, 10_000.0);
                                            ctrl.dirty = true;
                                        }
                                    });
                                    ui.push_id(("sh_h", sid), |ui| {
                                        let mut sh_disp = sh.height * len_mul;
                                        if ui
                                            .add(
                                                egui::DragValue::new(&mut sh_disp)
                                                    .range((50.0 * len_mul)..=(6_000.0 * len_mul))
                                                    .speed(dim_speed)
                                                    .max_decimals(dim_decimals),
                                            )
                                            .changed()
                                        {
                                            sh.height = (sh_disp / len_mul).clamp(50.0, 6_000.0);
                                            ctrl.dirty = true;
                                        }
                                    });
                                }
                                ui.push_id(("sh_qty", sid), |ui| {
                                    if ui
                                        .add(
                                            egui::DragValue::new(&mut sh.quantity)
                                                .range(1..=10_000),
                                        )
                                        .changed()
                                    {
                                        ctrl.dirty = true;
                                    }
                                });
                                if is_irregular {
                                    ui.label(
                                        RichText::new(format!("Remnant ({}h)", sh.holes.len()))
                                            .small()
                                            .color(tokens.info),
                                    );
                                } else {
                                    ui.label(RichText::new("Rect").small().weak());
                                }
                                ui.push_id(("sh_rm", sid), |ui| {
                                    if ui.small_button("×").on_hover_text("Remove sheet").clicked()
                                    {
                                        remove_sheet_id = Some(sid);
                                    }
                                });
                                ui.end_row();
                            }
                            if let Some(sid) = remove_sheet_id {
                                action =
                                    Some(NestOrdersReportAction::RemoveSheet { sheet_id: sid });
                            }
                        });
                });
        });

    // RemnantLibrary picker (always lists available remnants so R-0001 can be toggled directly!)
    let available: Vec<&Remnant> = remnants
        .library
        .remnants()
        .iter()
        .filter(|r| {
            r.status == RemnantStatus::Available
                && (!ctrl.match_remnant_material
                    || ctrl.material.trim().is_empty()
                    || r.material.eq_ignore_ascii_case(ctrl.material.trim()))
        })
        .collect();
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.strong(format!("Available Remnants ({})", available.len()));
        ui.checkbox(&mut ctrl.match_remnant_material, "Match material");
    });
    if available.is_empty() {
        ui.label(
            RichText::new("No available remnants in library.")
                .small()
                .weak(),
        );
    } else {
        for rem in available {
            let (w, h) = rem.size_mm();
            let holes = rem.rings.len().saturating_sub(1);
            let mut active = ctrl.is_remnant_selected(&rem.id)
                || nest_job.sheets.iter().any(|s| s.name == rem.id);
            let lbl = format!(
                "{}  {}×{} {len_unit}  {} {} {len_unit} ({} hole(s))",
                rem.id,
                fmt_nest_dim(w, &ctrl.units),
                fmt_nest_dim(h, &ctrl.units),
                rem.material,
                fmt_nest_thk(rem.thickness_mm, &ctrl.units),
                holes
            );
            ui.push_id(("rem_pick", &rem.id), |ui| {
                ui.horizontal(|ui| {
                    let (tr, _) = ui.allocate_exact_size(vec2(34.0, 22.0), Sense::hover());
                    paint_rings_thumbnail(
                        &ui.painter_at(tr),
                        tr,
                        &rem.rings,
                        Color32::from_rgb(0x13, 0x17, 0x1C),
                        Color32::from_rgba_unmultiplied(0x00, 0x9E, 0x73, 90),
                        Color32::from_rgb(0x00, 0xE5, 0xB0),
                        Color32::from_rgb(0xFF, 0xB3, 0x00),
                    );
                    let cb = ui.checkbox(&mut active, &lbl);
                    if cb.changed() {
                        if active {
                            if !ctrl.include_remnant_ids.contains(&rem.id) {
                                ctrl.include_remnant_ids.push(rem.id.clone());
                            }
                        } else {
                            ctrl.include_remnant_ids.retain(|x| x != &rem.id);
                        }
                        action = Some(NestOrdersReportAction::ToggleRemnantStock {
                            remnant_id: rem.id.clone(),
                            use_it: active,
                        });
                    }
                });
            });
        }
    }

    // Compact options bar + expandable drawer
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        ui.checkbox(
            &mut ctrl.exec_config.options.allow_part_in_part,
            "Allow part-in-part",
        );
        let arrow = if ctrl.show_options {
            "v Options"
        } else {
            "> Options"
        };
        if ui.selectable_label(ctrl.show_options, arrow).clicked() {
            ctrl.show_options = !ctrl.show_options;
        }
    });
    if ctrl.show_options {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            let (len_mul, len_unit) = nest_len_factor_unit(&ctrl.units);
            let len_suffix = format!(" {len_unit}");
            egui::Grid::new("nest_options_grid")
                .num_columns(2)
                .spacing(vec2(12.0, 5.0))
                .show(ui, |ui| {
                    ui.label("Engine");
                    let eng_cb = egui::ComboBox::from_id_salt("nest_engine_cb")
                        .width(120.0)
                        .selected_text(match ctrl.exec_config.engine {
                            NestEngineKind::Jagua => "jagua-rs",
                            NestEngineKind::FftBlf => "FFT BLF",
                        })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut ctrl.exec_config.engine,
                                NestEngineKind::Jagua,
                                "jagua-rs",
                            );
                            ui.selectable_value(
                                &mut ctrl.exec_config.engine,
                                NestEngineKind::FftBlf,
                                "FFT BLF",
                            );
                        });
                    eng_cb.response.widget_info(|| {
                        WidgetInfo::labeled(Role::ComboBox, true, "Nesting engine")
                    });
                    ui.end_row();

                    ui.label("Gravity");
                    let grav_cb = egui::ComboBox::from_id_salt("nest_gravity_cb")
                        .width(120.0)
                        .selected_text(format!("{:?}", ctrl.exec_config.gravity))
                        .show_ui(ui, |ui| {
                            for g in [
                                NestGravity::Left,
                                NestGravity::Bottom,
                                NestGravity::Right,
                                NestGravity::Top,
                                NestGravity::Auto,
                            ] {
                                ui.selectable_value(
                                    &mut ctrl.exec_config.gravity,
                                    g,
                                    format!("{g:?}"),
                                );
                            }
                        });
                    grav_cb.response.widget_info(|| {
                        WidgetInfo::labeled(Role::ComboBox, true, "Nesting gravity")
                    });
                    ui.end_row();

                    ui.label("Spacing");
                    let mut disp_spacing = ctrl.exec_config.options.spacing_mm * len_mul;
                    if ui
                        .add(
                            egui::DragValue::new(&mut disp_spacing)
                                .range(0.0..=(100.0 * len_mul))
                                .speed(0.1 * len_mul)
                                .suffix(len_suffix.as_str()),
                        )
                        .changed()
                    {
                        ctrl.exec_config.options.spacing_mm =
                            (disp_spacing / len_mul).clamp(0.0, 100.0);
                    }
                    ui.end_row();

                    ui.label("Margin");
                    let mut disp_margin = ctrl.exec_config.options.margin_mm * len_mul;
                    if ui
                        .add(
                            egui::DragValue::new(&mut disp_margin)
                                .range(0.0..=(500.0 * len_mul))
                                .speed(0.5 * len_mul)
                                .suffix(len_suffix.as_str()),
                        )
                        .changed()
                    {
                        ctrl.exec_config.options.margin_mm =
                            (disp_margin / len_mul).clamp(0.0, 500.0);
                    }
                    ui.end_row();

                    ui.label("Time limit");
                    ui.add(
                        egui::DragValue::new(&mut ctrl.exec_config.options.time_limit_s)
                            .range(0.1..=600.0)
                            .speed(0.5)
                            .suffix(" s"),
                    );
                    ui.end_row();

                    ui.checkbox(&mut ctrl.exec_config.grain_lock, "Grain lock");
                    let ga_cb = egui::ComboBox::from_id_salt("nest_grain_axis_cb")
                        .width(64.0)
                        .selected_text(format!("{:?}", ctrl.exec_config.grain_axis))
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut ctrl.exec_config.grain_axis,
                                GrainAxis::X,
                                "X",
                            );
                            ui.selectable_value(
                                &mut ctrl.exec_config.grain_axis,
                                GrainAxis::Y,
                                "Y",
                            );
                        });
                    ga_cb
                        .response
                        .widget_info(|| WidgetInfo::labeled(Role::ComboBox, true, "Grain axis"));
                    ui.end_row();

                    ui.checkbox(&mut ctrl.exec_config.common_line, "Common-line");
                    let mut disp_kerf = ctrl.exec_config.kerf_mm * len_mul;
                    if ui
                        .add(
                            egui::DragValue::new(&mut disp_kerf)
                                .range(0.0..=(5.0 * len_mul))
                                .speed(0.05 * len_mul)
                                .prefix("Kerf ")
                                .suffix(len_suffix.as_str()),
                        )
                        .changed()
                    {
                        ctrl.exec_config.kerf_mm = (disp_kerf / len_mul).clamp(0.0, 5.0);
                    }
                    ui.end_row();

                    ui.label("Skeleton cut");
                    let scrap_cb = egui::ComboBox::from_id_salt("nest_scrap_cb")
                        .width(100.0)
                        .selected_text(format!("{:?}", ctrl.exec_config.scrap_cut))
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut ctrl.exec_config.scrap_cut,
                                ScrapCutMode::Off,
                                "Off",
                            );
                            ui.selectable_value(
                                &mut ctrl.exec_config.scrap_cut,
                                ScrapCutMode::Grid,
                                "Grid",
                            );
                            ui.selectable_value(
                                &mut ctrl.exec_config.scrap_cut,
                                ScrapCutMode::Gaps,
                                "Gaps",
                            );
                        });
                    scrap_cb.response.widget_info(|| {
                        WidgetInfo::labeled(Role::ComboBox, true, "Skeleton cut mode")
                    });
                    ui.end_row();

                    ui.label("Scrap pitch");
                    let mut disp_pitch = ctrl.exec_config.scrap_pitch_mm * len_mul;
                    if ui
                        .add(
                            egui::DragValue::new(&mut disp_pitch)
                                .range((10.0 * len_mul)..=(2000.0 * len_mul))
                                .suffix(len_suffix.as_str()),
                        )
                        .changed()
                    {
                        ctrl.exec_config.scrap_pitch_mm =
                            (disp_pitch / len_mul).clamp(10.0, 2000.0);
                    }
                    ui.end_row();

                    ui.checkbox(&mut ctrl.exec_config.remnant_cut, "Remnant cut");
                    let mut disp_rem_w = ctrl.exec_config.remnant_min_width_mm * len_mul;
                    if ui
                        .add(
                            egui::DragValue::new(&mut disp_rem_w)
                                .range((10.0 * len_mul)..=(2000.0 * len_mul))
                                .prefix("Min W ")
                                .suffix(len_suffix.as_str()),
                        )
                        .changed()
                    {
                        ctrl.exec_config.remnant_min_width_mm =
                            (disp_rem_w / len_mul).clamp(10.0, 2000.0);
                    }
                    ui.end_row();

                    ui.checkbox(&mut ctrl.fix_lead_collisions, "Fix lead collisions");
                    ui.checkbox(&mut ctrl.tip_avoiding_order, "Tip-avoiding order");
                    ui.end_row();
                });
        });
    }

    action
}

fn show_nest_canvas_and_results(
    ui: &mut egui::Ui,
    ctrl: &mut NestUiController,
    sheet_view: &mut SheetView,
    nest_job: &mut NestJob,
) -> Option<NestOrdersReportAction> {
    let action = None;

    ui.horizontal_wrapped(|ui| {
        if nest_job.result.layouts.is_empty() {
            ui.strong("Sheet Canvas (0 sheets)");
        } else {
            ui.strong(format!("Sheet {} Preview", ctrl.selected_layout_index + 1));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.small_button("+").on_hover_text("Zoom in").clicked() {
                ctrl.zoom = (ctrl.zoom * 1.25).clamp(0.25, 16.0);
            }
            if ui.small_button("Fit").on_hover_text("Reset view").clicked() {
                ctrl.reset_view();
            }
            if ui.small_button("−").on_hover_text("Zoom out").clicked() {
                ctrl.zoom = (ctrl.zoom / 1.25).clamp(0.25, 16.0);
            }
            ui.separator();
            ui.checkbox(&mut ctrl.show_leads, "Show leads").on_hover_text(
                "Preview configured Line, Arc, and Line+Arc lead-ins, lead-outs, and pierce points on nested parts",
            );
        });
    });

    // True-shape concave-safe interactive sheet canvas (drag to reposition, R to rotate, red collision highlight)
    let canvas_h = (ui.available_height() * 0.62).clamp(280.0, 480.0);
    let _ = paint_true_shape_nest_sheet_interactive(
        ui,
        vec2(ui.available_width().max(260.0), canvas_h),
        ctrl,
        sheet_view,
        nest_job,
    );

    if !ctrl.status_message.is_empty() {
        ui.label(RichText::new(&ctrl.status_message).small().weak());
    }

    // Selected placement info strip + Rotate +90° control
    let (len_mul, len_unit) = nest_len_factor_unit(&ctrl.units);
    let mut rotate_selected = false;
    if let Some(pidx) = ctrl.selected_placement_index
        && let Some(lay) = nest_job.result.layouts.get(ctrl.selected_layout_index)
        && let Some(pl) = lay.placements.get(pidx)
    {
        let pname = nest_job
            .parts
            .iter()
            .find(|p| p.id == pl.part_id)
            .map(|p| p.name.as_str())
            .unwrap_or("Part");
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(format!(
                    "Selected: {pname} @ ({:.1}, {:.1}) {len_unit} · {:.1}°{}",
                    pl.x * len_mul,
                    pl.y * len_mul,
                    pl.angle_deg,
                    if pl.mirrored { " · mirrored" } else { "" }
                ))
                .small()
                .monospace(),
            );
            if ui
                .small_button("Rotate +90°")
                .on_hover_text("Rotate selected placement by +90° (R)")
                .clicked()
            {
                rotate_selected = true;
            }
        });
    }
    if rotate_selected
        && let Some(pidx) = ctrl.selected_placement_index
        && let Some(lay) = nest_job.result.layouts.get_mut(ctrl.selected_layout_index)
        && let Some(pl) = lay.placements.get_mut(pidx)
    {
        pl.angle_deg = (pl.angle_deg + 90.0).rem_euclid(360.0);
        ctrl.dirty = true;
        ctrl.sync_sheet_view(nest_job, sheet_view);
    }

    // Run comparison history table
    ui.separator();
    ui.strong(format!("Run Comparison ({})", ctrl.history.runs().len()));
    if ctrl.history.runs().is_empty() {
        ui.label(RichText::new("No nesting runs yet.").small().weak());
    } else {
        let best_no = ctrl.history.best().map(|b| b.run_number);
        egui::ScrollArea::vertical()
            .id_salt("nest_history_scroll")
            .max_height(130.0)
            .show(ui, |ui| {
                egui::Grid::new("nest_history_grid")
                    .striped(true)
                    .spacing(vec2(10.0, 3.0))
                    .show(ui, |ui| {
                        ui.strong("Run");
                        ui.strong("Engine");
                        ui.strong("Sheets");
                        ui.strong("Util %");
                        ui.strong("Placed");
                        ui.strong("Unplaced");
                        ui.strong(if len_unit == "in" {
                            "Cut (ft)"
                        } else {
                            "Cut (m)"
                        });
                        ui.strong("Pierces");
                        ui.end_row();
                        for r in ctrl.history.runs().iter().rev() {
                            let is_best = best_no == Some(r.run_number);
                            let tag = if is_best {
                                format!("#{} *", r.run_number)
                            } else {
                                format!("#{}", r.run_number)
                            };
                            ui.label(RichText::new(tag).monospace().small());
                            ui.label(RichText::new(&r.engine).small());
                            ui.label(RichText::new(format!("{}", r.sheets)).monospace().small());
                            ui.label(
                                RichText::new(format!("{:.1}%", r.utilisation * 100.0))
                                    .monospace()
                                    .small(),
                            );
                            ui.label(RichText::new(format!("{}", r.placed)).monospace().small());
                            ui.label(RichText::new(format!("{}", r.unplaced)).monospace().small());
                            let cut_disp = if len_unit == "in" {
                                r.cut_length_mm / 304.8
                            } else {
                                r.cut_length_mm / 1000.0
                            };
                            ui.label(RichText::new(format!("{cut_disp:.2}")).monospace().small());
                            ui.label(RichText::new(format!("{}", r.pierces)).monospace().small());
                            ui.end_row();
                        }
                    });
            });
    }

    action
}

fn aabbs_overlap_strict(a: [f64; 4], b: [f64; 4]) -> bool {
    a[2] > b[0] + 1e-3 && b[2] > a[0] + 1e-3 && a[3] > b[1] + 1e-3 && b[3] > a[1] + 1e-3
}

fn rings_overlap(outer_a: &[[f64; 2]], outer_b: &[[f64; 2]]) -> bool {
    if outer_a.iter().any(|&p| point_in_ring(p, outer_b))
        || outer_b.iter().any(|&p| point_in_ring(p, outer_a))
    {
        return true;
    }
    let seg_cross = |a: [f64; 2], b: [f64; 2], c: [f64; 2], d: [f64; 2]| -> bool {
        let orient = |p: [f64; 2], q: [f64; 2], r: [f64; 2]| {
            (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0])
        };
        let o1 = orient(a, b, c);
        let o2 = orient(a, b, d);
        let o3 = orient(c, d, a);
        let o4 = orient(c, d, b);
        (o1 * o2 < 0.0) && (o3 * o4 < 0.0)
    };
    for i in 0..outer_a.len() {
        let a1 = outer_a[i];
        let a2 = outer_a[(i + 1) % outer_a.len()];
        for j in 0..outer_b.len() {
            let b1 = outer_b[j];
            let b2 = outer_b[(j + 1) % outer_b.len()];
            if seg_cross(a1, a2, b1, b2) {
                return true;
            }
        }
    }
    false
}

/// Interactive concave- & hole-safe nested sheet canvas using cached earcut meshes
/// (`egui::Shape::mesh`, NEVER `Shape::convex_polygon`). Read-only wrapper; use
/// [`paint_true_shape_nest_sheet_interactive`] to enable live drag-move & `R` rotation.
pub fn paint_true_shape_nest_sheet(
    ui: &mut egui::Ui,
    size: Vec2,
    ctrl: &mut NestUiController,
    sheet_view: &mut SheetView,
    nest_job: &NestJob,
) -> Option<usize> {
    let sel_layout = nest_job.result.layouts.get(ctrl.selected_layout_index);
    let active_sheet = sel_layout
        .and_then(|l| nest_job.sheets.iter().find(|s| s.id == l.sheet_id))
        .or_else(|| nest_job.sheets.first());
    paint_nest_sheet_core(
        ui,
        size,
        ctrl,
        sheet_view,
        &nest_job.parts,
        active_sheet,
        sel_layout,
    )
    .0
}

/// Interactive concave- & hole-safe nested sheet canvas supporting primary-drag repositioning,
/// `R` key +90° rotation, cached earcut meshes, and red overlap/out-of-bounds warning highlights.
pub fn paint_true_shape_nest_sheet_interactive(
    ui: &mut egui::Ui,
    size: Vec2,
    ctrl: &mut NestUiController,
    sheet_view: &mut SheetView,
    nest_job: &mut NestJob,
) -> Option<usize> {
    let (clicked, drag_delta_mm, rotate_key) = {
        let sel_layout = nest_job.result.layouts.get(ctrl.selected_layout_index);
        let active_sheet = sel_layout
            .and_then(|l| nest_job.sheets.iter().find(|s| s.id == l.sheet_id))
            .or_else(|| nest_job.sheets.first());
        paint_nest_sheet_core(
            ui,
            size,
            ctrl,
            sheet_view,
            &nest_job.parts,
            active_sheet,
            sel_layout,
        )
    };
    let mut mutated = false;
    if let Some((pidx, dx, dy)) = drag_delta_mm
        && let Some(lay) = nest_job.result.layouts.get_mut(ctrl.selected_layout_index)
        && let Some(pl) = lay.placements.get_mut(pidx)
    {
        pl.x += dx;
        pl.y += dy;
        ctrl.dirty = true;
        mutated = true;
    }
    if rotate_key
        && let Some(pidx) = ctrl.selected_placement_index
        && let Some(lay) = nest_job.result.layouts.get_mut(ctrl.selected_layout_index)
        && let Some(pl) = lay.placements.get_mut(pidx)
    {
        pl.angle_deg = (pl.angle_deg + 90.0).rem_euclid(360.0);
        ctrl.dirty = true;
        mutated = true;
    }
    if mutated {
        ctrl.last_report = None;
        ctrl.sync_sheet_view(nest_job, sheet_view);
    }
    clicked
}

#[allow(clippy::too_many_arguments)]
fn paint_nest_sheet_core(
    ui: &mut egui::Ui,
    size: Vec2,
    ctrl: &mut NestUiController,
    sheet_view: &mut SheetView,
    parts: &[NestPart],
    active_sheet: Option<&NestSheet>,
    sel_layout: Option<&SheetLayout>,
) -> (Option<usize>, Option<(usize, f64, f64)>, bool) {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());

    let sheet_w = active_sheet
        .map(|s| s.width)
        .unwrap_or(sheet_view.width_mm)
        .max(1.0);
    let sheet_h = active_sheet
        .map(|s| s.height)
        .unwrap_or(sheet_view.height_mm)
        .max(1.0);
    let util = sel_layout.map(|l| l.utilization).unwrap_or(0.0);

    // Keep SheetView metadata aligned with the selected sheet layout and units.
    sheet_view.units = ctrl.units.clone();
    if (sheet_view.width_mm - sheet_w).abs() > 1e-6
        || (sheet_view.height_mm - sheet_h).abs() > 1e-6
        || (sheet_view.utilisation - util).abs() > 1e-9
    {
        sheet_view.width_mm = sheet_w;
        sheet_view.height_mm = sheet_h;
        sheet_view.utilisation = util;
    }

    let (_, len_unit) = nest_len_factor_unit(&ctrl.units);
    let sheet_w_txt = fmt_nest_dim(sheet_w, &ctrl.units);
    let sheet_h_txt = fmt_nest_dim(sheet_h, &ctrl.units);
    resp.widget_info({
        let w_txt = sheet_w_txt.clone();
        let h_txt = sheet_h_txt.clone();
        let util_pct = util * 100.0;
        move || {
            WidgetInfo::labeled(
                Role::Image,
                true,
                format!("True-shape nested sheet {w_txt}x{h_txt} {len_unit}, {util_pct:.1}% used"),
            )
        }
    });

    // Pan & wheel-zoom interaction
    if resp.hovered() {
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll.abs() > 0.1 {
            let factor = if scroll > 0.0 { 1.12 } else { 1.0 / 1.12 };
            ctrl.zoom = (ctrl.zoom * factor).clamp(0.25, 16.0);
        }
    }
    if resp.dragged_by(egui::PointerButton::Secondary)
        || resp.dragged_by(egui::PointerButton::Middle)
    {
        ctrl.pan += resp.drag_delta();
    }

    let p = ui.painter_at(rect);
    let bg = Color32::from_rgb(0x10, 0x13, 0x18);
    p.rect_filled(rect, CornerRadius::same(4), bg);
    p.rect_stroke(
        rect,
        CornerRadius::same(4),
        Stroke::new(1.2, Color32::from_gray(72)),
        StrokeKind::Inside,
    );

    let pad = 16.0_f32;
    let inner = rect.shrink(pad);
    let base_scale = (inner.width() / sheet_w as f32).min(inner.height() / sheet_h as f32);
    let scale = (base_scale * ctrl.zoom).max(1e-4);
    let drawn_w = sheet_w as f32 * scale;
    let drawn_h = sheet_h as f32 * scale;
    let ox = inner.center().x - drawn_w * 0.5 + ctrl.pan.x;
    let oy = inner.center().y + drawn_h * 0.5 + ctrl.pan.y;
    let to_px =
        |xy: [f64; 2]| -> Pos2 { pos2(ox + xy[0] as f32 * scale, oy - xy[1] as f32 * scale) };
    let to_world =
        |pt: Pos2| -> [f64; 2] { [((pt.x - ox) / scale) as f64, ((oy - pt.y) / scale) as f64] };

    // Draw sheet background using cached irregular remnant polygon+holes meshes (0 earcut/frame!).
    let sheet_fill = Color32::from_rgb(0x1D, 0x22, 0x2A);
    let sheet_edge = Stroke::new(1.5, Color32::from_rgb(0x8B, 0x90, 0x99));
    let hole_edge = Stroke::new(1.4, Color32::from_rgb(0xEF, 0x53, 0x50));
    if let Some(sh) = active_sheet {
        if sh.boundary.is_some() || !sh.holes.is_empty() {
            let cached_sh = ctrl.cached_sheet(sh).clone();
            for s in &cached_sh.solids {
                if let Some(mesh) = mesh_from_cached(&s.verts, &s.tris, None, &to_px, sheet_fill) {
                    p.add(egui::Shape::mesh(mesh));
                }
                push_closed_polyline(&p, &s.outer, &to_px, sheet_edge);
                for h in &s.holes {
                    push_closed_polyline(&p, h, &to_px, hole_edge);
                }
            }
        } else {
            let srect = Rect::from_two_pos(to_px([0.0, 0.0]), to_px([sheet_w, sheet_h]));
            p.rect_filled(srect, CornerRadius::ZERO, sheet_fill);
            p.rect_stroke(srect, CornerRadius::ZERO, sheet_edge, StrokeKind::Outside);
        }
    } else {
        let srect = Rect::from_two_pos(to_px([0.0, 0.0]), to_px([sheet_w, sheet_h]));
        p.rect_filled(srect, CornerRadius::ZERO, sheet_fill);
        p.rect_stroke(srect, CornerRadius::ZERO, sheet_edge, StrokeKind::Outside);
    }

    // Draw separated remnant polygons from NestExecutionReport
    if let Some(ref rep) = ctrl.last_report
        && let Some(rem_rings) = rep.remnant_rings_per_layout.get(ctrl.selected_layout_index)
        && let Some(outer) = rem_rings.first()
    {
        let holes = if rem_rings.len() > 1 {
            &rem_rings[1..]
        } else {
            &[]
        };
        if let Some(mesh) = build_triangulated_mesh(
            outer,
            holes,
            to_px,
            Color32::from_rgba_unmultiplied(0x2E, 0xCC, 0x71, 32),
        ) {
            p.add(egui::Shape::mesh(mesh));
        }
        push_closed_polyline(
            &p,
            outer,
            &to_px,
            Stroke::new(1.4, Color32::from_rgb(0x2E, 0xCC, 0x71)),
        );
    }

    // Build transformed solids & collision flags using cached part meshes.
    let mut hit_targets: Vec<(usize, f64, Vec<[f64; 2]>, Vec<Vec<[f64; 2]>>)> = Vec::new();
    let mut drawn_any = false;
    let margin = ctrl.exec_config.options.margin_mm.max(0.0);

    if let Some(lay) = sel_layout {
        let parts_by_id: BTreeMap<usize, &NestPart> = parts.iter().map(|np| (np.id, np)).collect();
        let mut draw_items: Vec<(usize, &Placement, &NestPart, CachedPartGeom, f64)> = Vec::new();
        for (pidx, pl) in lay.placements.iter().enumerate() {
            let Some(&np) = parts_by_id.get(&pl.part_id) else {
                continue;
            };
            let cached = ctrl.cached_part(np).clone();
            let (bw, bh, _, _) = cached.metrics;
            draw_items.push((pidx, pl, np, cached, bw * bh));
        }
        // Largest bbox area first so nested part-in-hole plugs render cleanly on top.
        draw_items.sort_by(|a, b| b.4.total_cmp(&a.4).then_with(|| a.0.cmp(&b.0)));

        // Precompute transformed outer/hole rings & AABBs for overlap/OOB detection.
        struct PlacedBounds {
            pidx: usize,
            bbox: [f64; 4],
            outers: Vec<Vec<[f64; 2]>>,
            holes: Vec<Vec<[f64; 2]>>,
        }
        let mut bounds: Vec<PlacedBounds> = Vec::with_capacity(draw_items.len());
        let mut colliding: BTreeSet<usize> = BTreeSet::new();

        for (pidx, pl, _, cached, _) in &draw_items {
            let mut min_x = f64::INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            let mut outers = Vec::with_capacity(cached.solids.len());
            let mut holes = Vec::new();
            for solid in &cached.solids {
                let outer_w: Vec<[f64; 2]> = solid
                    .outer
                    .iter()
                    .map(|&xy| {
                        let q = pl.apply(Point::new(xy[0], xy[1]));
                        min_x = min_x.min(q.x);
                        min_y = min_y.min(q.y);
                        max_x = max_x.max(q.x);
                        max_y = max_y.max(q.y);
                        [q.x, q.y]
                    })
                    .collect();
                for hr in &solid.holes {
                    holes.push(
                        hr.iter()
                            .map(|&xy| {
                                let q = pl.apply(Point::new(xy[0], xy[1]));
                                [q.x, q.y]
                            })
                            .collect(),
                    );
                }
                outers.push(outer_w);
            }
            if min_x.is_finite() {
                let tol = 0.05;
                if min_x < margin - tol
                    || min_y < margin - tol
                    || max_x > sheet_w - margin + tol
                    || max_y > sheet_h - margin + tol
                {
                    colliding.insert(*pidx);
                }
                bounds.push(PlacedBounds {
                    pidx: *pidx,
                    bbox: [min_x, min_y, max_x, max_y],
                    outers,
                    holes,
                });
            }
        }
        for i in 0..bounds.len() {
            for j in (i + 1)..bounds.len() {
                if !aabbs_overlap_strict(bounds[i].bbox, bounds[j].bbox) {
                    continue;
                }
                // Respect valid part-in-hole nesting (small part strictly inside a hole of big part).
                let inside_i_hole = bounds[j].outers.iter().all(|oj| {
                    bounds[i]
                        .holes
                        .iter()
                        .any(|hi| oj.iter().all(|&pt| point_in_ring(pt, hi)))
                });
                let inside_j_hole = bounds[i].outers.iter().all(|oi| {
                    bounds[j]
                        .holes
                        .iter()
                        .any(|hj| oi.iter().all(|&pt| point_in_ring(pt, hj)))
                });
                if inside_i_hole || inside_j_hole {
                    continue;
                }
                let mut hit = false;
                for oa in &bounds[i].outers {
                    for ob in &bounds[j].outers {
                        if rings_overlap(oa, ob) {
                            hit = true;
                            break;
                        }
                    }
                    if hit {
                        break;
                    }
                }
                if hit {
                    colliding.insert(bounds[i].pidx);
                    colliding.insert(bounds[j].pidx);
                }
            }
        }

        for (pidx, pl, np, cached, _) in draw_items {
            let is_selected = ctrl.selected_placement_index == Some(pidx);
            let is_collision = colliding.contains(&pidx);
            let base_col = PART_PALETTE[np.id % PART_PALETTE.len()];
            let fill_col = if is_collision {
                Color32::from_rgba_unmultiplied(0xEF, 0x53, 0x50, 175)
            } else if is_selected {
                Color32::from_rgba_unmultiplied(0xFF, 0xD5, 0x4F, 180)
            } else {
                Color32::from_rgba_unmultiplied(base_col.r(), base_col.g(), base_col.b(), 150)
            };
            let border_col = if is_collision {
                Color32::from_rgb(0xFF, 0x17, 0x44)
            } else if is_selected {
                Color32::from_rgb(0xFF, 0xEA, 0x00)
            } else {
                base_col
            };
            let border_stroke = Stroke::new(
                if is_selected || is_collision {
                    2.3
                } else {
                    1.3
                },
                border_col,
            );
            let h_stroke = Stroke::new(1.1, Color32::from_rgb(0xFF, 0xB3, 0x00));

            for solid in &cached.solids {
                if let Some(mesh) =
                    mesh_from_cached(&solid.verts, &solid.tris, Some(pl), &to_px, fill_col)
                {
                    p.add(egui::Shape::mesh(mesh));
                    drawn_any = true;
                }
                let outer_w: Vec<[f64; 2]> = solid
                    .outer
                    .iter()
                    .map(|&xy| {
                        let q = pl.apply(Point::new(xy[0], xy[1]));
                        [q.x, q.y]
                    })
                    .collect();
                let holes_w: Vec<Vec<[f64; 2]>> = solid
                    .holes
                    .iter()
                    .map(|h| {
                        h.iter()
                            .map(|&xy| {
                                let q = pl.apply(Point::new(xy[0], xy[1]));
                                [q.x, q.y]
                            })
                            .collect()
                    })
                    .collect();

                push_closed_polyline(&p, &outer_w, &to_px, border_stroke);
                for hw in &holes_w {
                    push_closed_polyline(&p, hw, &to_px, h_stroke);
                }

                let bb = ring_bbox(&outer_w);
                let bbox_area = (bb[2] - bb[0]).max(0.0) * (bb[3] - bb[1]).max(0.0);
                if solid.depth == 0 {
                    let cx_px = 0.5 * (to_px([bb[0], bb[1]]).x + to_px([bb[2], bb[3]]).x);
                    let cy_px = 0.5 * (to_px([bb[0], bb[1]]).y + to_px([bb[2], bb[3]]).y);
                    let px_w = (bb[2] - bb[0]) as f32 * scale;
                    let px_h = (bb[3] - bb[1]) as f32 * scale;
                    let approx_lbl_w = (np.name.chars().count() as f32) * 6.0 + 10.0;
                    if px_w >= approx_lbl_w.max(46.0) && px_h > 20.0 && solid.holes.is_empty() {
                        p.text(
                            pos2(cx_px, cy_px),
                            Align2::CENTER_CENTER,
                            &np.name,
                            FontId::monospace(9.5),
                            Color32::WHITE,
                        );
                    }
                }
                hit_targets.push((pidx, bbox_area, outer_w, holes_w));
            }
            for poly in &cached.open_polylines {
                let pts: Vec<Pos2> = poly
                    .iter()
                    .map(|&xy| {
                        let q = pl.apply(Point::new(xy[0], xy[1]));
                        to_px([q.x, q.y])
                    })
                    .collect();
                if pts.len() >= 2 {
                    p.add(egui::Shape::line(pts, border_stroke));
                }
            }

            // Render live Line / Arc / Line+Arc lead-in, pierce ring, and lead-out directly on the nested sheet!
            if ctrl.show_leads {
                let lead_in_stroke = Stroke::new(1.8, Color32::from_rgb(0xFF, 0x4F, 0xA0));
                let lead_out_stroke = Stroke::new(1.6, Color32::from_rgb(0x38, 0xBD, 0xF8));
                let pierce_stroke = Stroke::new(1.4, Color32::from_rgb(0xFF, 0x4F, 0xA0));
                for src_part in &np.parts {
                    let has_leads = src_part.craft.lead_in.kind != 0
                        || src_part.craft.lead_out.kind != 0
                        || src_part.contours.iter().any(|c| {
                            c.craft
                                .as_ref()
                                .is_some_and(|cr| cr.lead_in.kind != 0 || cr.lead_out.kind != 0)
                        });
                    if !has_leads {
                        continue;
                    }
                    let placed_part = transform_part(src_part, pl);
                    let c_bbs: Vec<Option<rslaser_model::BBox>> = placed_part
                        .contours
                        .iter()
                        .map(|c| {
                            (c.closed && !c.segments.is_empty())
                                .then(|| rslaser_geom::segments_bbox(&c.segments))
                        })
                        .collect();
                    for (ci, c) in placed_part.contours.iter().enumerate() {
                        if !c.closed || c.segments.is_empty() {
                            continue;
                        }
                        let craft = c.craft.as_ref().unwrap_or(&placed_part.craft);
                        if craft.lead_in.kind == 0 && craft.lead_out.kind == 0 {
                            continue;
                        }
                        let raw_len = c.length();
                        let body = if raw_len > 1e-6 {
                            if let Some(sp) = craft.start_param {
                                rotate_start(c, sp.rem_euclid(1.0) * raw_len)
                            } else {
                                c.clone()
                            }
                        } else {
                            c.clone()
                        };
                        if body.segments.is_empty() {
                            continue;
                        }
                        let p_start = body.segments[0].start();
                        let mut depth = 0usize;
                        if let Some(ref my_bb) = c_bbs[ci] {
                            let my_area = (my_bb.max.x - my_bb.min.x) * (my_bb.max.y - my_bb.min.y);
                            for (oj, other_c) in placed_part.contours.iter().enumerate() {
                                if oj == ci {
                                    continue;
                                }
                                if let Some(ref obb) = c_bbs[oj] {
                                    let o_area = (obb.max.x - obb.min.x) * (obb.max.y - obb.min.y);
                                    if o_area > my_area + 1e-6
                                        && p_start.x >= obb.min.x
                                        && p_start.x <= obb.max.x
                                        && p_start.y >= obb.min.y
                                        && p_start.y <= obb.max.y
                                        && rslaser_geom::point_in_polygon(
                                            p_start,
                                            &other_c.points(0.25),
                                        )
                                    {
                                        depth += 1;
                                    }
                                }
                            }
                        }
                        let ccw = is_ccw(&body, 0.02);
                        let inside = ((depth & 1) == 0) ^ (!ccw);
                        let d_tan = seg_tangent(&body.segments[0], 0.0);
                        if craft.lead_in.kind != 0 {
                            let li_pts = sample_nest_lead_segments(
                                &cam_lead_in(p_start, d_tan, &craft.lead_in, inside),
                                0.08,
                            );
                            if li_pts.len() >= 2 {
                                let pierce_px = to_px(li_pts[0]);
                                let px_pts: Vec<Pos2> = li_pts.into_iter().map(&to_px).collect();
                                p.add(egui::Shape::line(px_pts, lead_in_stroke));
                                p.circle_stroke(pierce_px, 2.8, pierce_stroke);
                            }
                        }
                        if craft.lead_out.kind != 0 {
                            let lo_pts = sample_nest_lead_segments(
                                &cam_lead_out(p_start, d_tan, &craft.lead_out, inside),
                                0.08,
                            );
                            if lo_pts.len() >= 2 {
                                let px_pts: Vec<Pos2> = lo_pts.into_iter().map(&to_px).collect();
                                p.add(egui::Shape::line(px_pts, lead_out_stroke));
                            }
                        }
                    }
                }
            }
        }

        if !colliding.is_empty() {
            p.text(
                pos2(rect.min.x + 10.0, rect.min.y + 12.0),
                Align2::LEFT_CENTER,
                format!("Overlap / margin warning: {} placement(s)", colliding.len()),
                FontId::monospace(10.0),
                Color32::from_rgb(0xFF, 0x52, 0x52),
            );
        }
    }

    // Draw skeleton & remnant separation cut lines from NestExecutionReport
    if let Some(ref rep) = ctrl.last_report
        && let Some(lines) = rep
            .skeleton_lines_per_layout
            .get(ctrl.selected_layout_index)
    {
        let cut_stroke = Stroke::new(1.5, Color32::from_rgb(0xE6, 0x9F, 0x00));
        for &(a, b) in lines {
            p.line_segment([to_px(a), to_px(b)], cut_stroke);
        }
    }

    if !drawn_any {
        p.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "No parts nested yet — import DXF/SVG or add from Design, then click Run Nest",
            FontId::proportional(12.5),
            Color32::from_gray(150),
        );
    }

    p.text(
        pos2(rect.max.x - 10.0, rect.max.y - 10.0),
        Align2::RIGHT_CENTER,
        format!(
            "{sheet_w_txt}×{sheet_h_txt} {len_unit} · {:.1}% used",
            util * 100.0
        ),
        FontId::monospace(10.0),
        Color32::from_gray(220),
    );

    let hit_test = |pos: Pos2| -> Option<usize> {
        let wpt = to_world(pos);
        let mut best: Option<(usize, f64)> = None;
        for (pidx, area, outer, holes) in &hit_targets {
            if point_in_ring(wpt, outer) && !holes.iter().any(|h| point_in_ring(wpt, h)) {
                match best {
                    None => best = Some((*pidx, *area)),
                    Some((_, ba)) if *area < ba => best = Some((*pidx, *area)),
                    _ => {}
                }
            }
        }
        best.map(|(i, _)| i)
    };

    // Hit-test placed parts on primary click & drag-move selected placement.
    let mut clicked_part = None;
    let mut drag_delta_mm = None;
    if resp.drag_started_by(egui::PointerButton::Primary)
        && let Some(pos) = resp.interact_pointer_pos()
    {
        if let Some(hit) = hit_test(pos) {
            ctrl.selected_placement_index = Some(hit);
            ctrl.dragging_placement = Some(hit);
        } else {
            ctrl.dragging_placement = None;
        }
    }
    if resp.dragged_by(egui::PointerButton::Primary)
        && let Some(pidx) = ctrl.dragging_placement
    {
        let d = resp.drag_delta();
        if d.x.abs() > 0.0 || d.y.abs() > 0.0 {
            drag_delta_mm = Some((pidx, (d.x / scale) as f64, (-d.y / scale) as f64));
        }
    }
    if resp.drag_stopped() {
        ctrl.dragging_placement = None;
    }
    if resp.clicked()
        && let Some(pos) = resp.interact_pointer_pos()
    {
        clicked_part = hit_test(pos);
        ctrl.selected_placement_index = clicked_part;
    }

    let rotate_key = ctrl.selected_placement_index.is_some()
        && ui.ctx().memory(|m| m.focused().is_none())
        && ui.input(|i| i.key_pressed(egui::Key::R) && !i.modifiers.command && !i.modifiers.ctrl);

    (clicked_part, drag_delta_mm, rotate_key)
}

// =============================================================================
// Sub-Tab 1: Orders Book (bound strictly to OrderBook — zero demo rows!)
// =============================================================================

pub fn show_orders_tab(
    ui: &mut egui::Ui,
    orders: &mut OrdersUiState,
    nest_import_contribs: &[ActiveSlotContribution],
) -> Option<NestOrdersReportAction> {
    let mut action = None;

    ui.horizontal_wrapped(|ui| {
        if ui.button("Import CSV").clicked() {
            action = Some(NestOrdersReportAction::ImportOrdersCsv);
        }
        if ui.button("Export CSV").clicked() {
            action = Some(NestOrdersReportAction::ExportOrdersCsv);
        }
        if ui.button("Add CAD Files").clicked() {
            action = Some(NestOrdersReportAction::AddOrdersCadFiles);
        }
        if ui
            .add_enabled(
                !orders.selected_ids.is_empty(),
                egui::Button::new("Remove Selected"),
            )
            .on_disabled_hover_text("Select one or more order rows first")
            .clicked()
        {
            action = Some(NestOrdersReportAction::RemoveSelectedOrders);
        }
        for contrib in nest_import_contribs {
            let lbl = contrib.workspace.title.clone();
            let btn = ui.button(&lbl);
            btn.widget_info({
                let l = lbl.clone();
                move || WidgetInfo::labeled(Role::Button, true, l.clone())
            });
            if btn.clicked() {
                action = Some(NestOrdersReportAction::OpenPluginWorkspace {
                    plugin_id: contrib.plugin_id.clone(),
                    workspace_id: contrib.workspace.id.clone(),
                });
            }
        }
        ui.separator();
        ui.label("Search:");
        ui.add(
            egui::TextEdit::singleline(&mut orders.search_filter)
                .desired_width(160.0)
                .hint_text("Order, customer, file..."),
        );
        if !orders.search_filter.is_empty() && ui.small_button("Clear").clicked() {
            orders.search_filter.clear();
        }
    });

    // Material × thickness group selector chips (direct single-click AccessKit buttons!)
    let (orders_len_mul, orders_len_unit) = nest_len_factor_unit(&orders.units);
    let groups = orders.book.group_by_material_thickness();
    let filter_avail = ui.available_width();
    if filter_avail >= 520.0 {
        ui.horizontal(|ui| {
            let chips_w = (filter_avail - 130.0).max(200.0);
            ui.allocate_ui_with_layout(
                vec2(chips_w, 26.0),
                Layout::left_to_right(Align::Center).with_main_wrap(true),
                |ui| {
                    ui.strong("Material × thickness:");
                    let all_lbl = format!("All groups ({})", orders.book.lines().len());
                    if ui
                        .selectable_label(orders.selected_group.is_none(), &all_lbl)
                        .clicked()
                    {
                        orders.selected_group = None;
                        orders.selected_ids.clear();
                    }
                    for (key, lines) in &groups {
                        let disp_mat = lines
                            .first()
                            .map(|l| l.material.trim())
                            .filter(|s| !s.is_empty())
                            .unwrap_or(&key.0);
                        let lbl = if orders_len_unit == "in" {
                            let thk_mm = lines
                                .first()
                                .map(|l| l.thickness_mm)
                                .unwrap_or_else(|| key.1.parse::<f64>().unwrap_or(0.0));
                            format!(
                                "{disp_mat} · {} in ({})",
                                fmt_nest_thk(thk_mm, &orders.units),
                                lines.len()
                            )
                        } else {
                            format!("{disp_mat} · {} mm ({})", key.1, lines.len())
                        };
                        let selected = orders.selected_group.as_ref() == Some(key);
                        if ui.selectable_label(selected, &lbl).clicked() {
                            orders.selected_group = Some(key.clone());
                            orders.selected_ids.clear();
                        }
                    }
                },
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let can_send = !orders.lines_for_nest().is_empty();
                if ui
                    .add_enabled(
                        can_send,
                        egui::Button::new(RichText::new("Send to Nest").strong()),
                    )
                    .on_disabled_hover_text("Add or import at least one order line with geometry")
                    .clicked()
                {
                    action = Some(NestOrdersReportAction::SendOrdersToNest);
                }
            });
        });
    } else {
        ui.horizontal_wrapped(|ui| {
            ui.strong("Material × thickness:");
            let all_lbl = format!("All groups ({})", orders.book.lines().len());
            if ui
                .selectable_label(orders.selected_group.is_none(), &all_lbl)
                .clicked()
            {
                orders.selected_group = None;
                orders.selected_ids.clear();
            }
            for (key, lines) in &groups {
                let disp_mat = lines
                    .first()
                    .map(|l| l.material.trim())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&key.0);
                let lbl = if orders_len_unit == "in" {
                    let thk_mm = lines
                        .first()
                        .map(|l| l.thickness_mm)
                        .unwrap_or_else(|| key.1.parse::<f64>().unwrap_or(0.0));
                    format!(
                        "{disp_mat} · {} in ({})",
                        fmt_nest_thk(thk_mm, &orders.units),
                        lines.len()
                    )
                } else {
                    format!("{disp_mat} · {} mm ({})", key.1, lines.len())
                };
                let selected = orders.selected_group.as_ref() == Some(key);
                if ui.selectable_label(selected, &lbl).clicked() {
                    orders.selected_group = Some(key.clone());
                    orders.selected_ids.clear();
                }
            }
            let can_send = !orders.lines_for_nest().is_empty();
            if ui
                .add_enabled(
                    can_send,
                    egui::Button::new(RichText::new("Send to Nest").strong()),
                )
                .on_disabled_hover_text("Add or import at least one order line with geometry")
                .clicked()
            {
                action = Some(NestOrdersReportAction::SendOrdersToNest);
            }
        });
    }

    ui.separator();

    if !orders.parse_errors.is_empty() {
        let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
        egui::Frame::group(ui.style())
            .fill(tokens.danger_fill)
            .show(ui, |ui| {
                for err in orders.parse_errors.iter().take(5) {
                    ui.label(RichText::new(err).small().color(tokens.on_danger));
                }
            });
    }

    let indices = orders.filtered_indices();
    let mut pending_update: Option<OrderLine> = None;
    let mut finish_edit = false;
    let mut start_edit: Option<OrderLine> = None;

    if orders.book.lines().is_empty() {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_min_width((ui.available_width() - 4.0).max(200.0));
            ui.vertical_centered(|ui| {
                ui.add_space(18.0);
                ui.label(
                    RichText::new("No orders loaded — import CSV or add CAD files above.")
                        .weak()
                        .italics(),
                );
                ui.add_space(18.0);
            });
        });
    } else if indices.is_empty() {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_min_width((ui.available_width() - 4.0).max(200.0));
            ui.vertical_centered(|ui| {
                ui.add_space(14.0);
                ui.label(RichText::new("No orders match the active filter.").weak());
                ui.add_space(14.0);
            });
        });
    } else {
        egui::ScrollArea::both()
            .id_salt("orders_table_scroll")
            .show(ui, |ui| {
                egui::Grid::new("orders_book_grid")
                    .num_columns(12)
                    .striped(true)
                    .min_row_height(26.0)
                    .spacing(vec2(12.0, 4.0))
                    .show(ui, |ui| {
                        ui.strong("");
                        ui.strong("Order Ref");
                        ui.strong("Customer");
                        ui.strong("File");
                        ui.strong("Material");
                        ui.strong(format!("Thickness ({orders_len_unit})"));
                        ui.strong("Qty");
                        ui.strong("Progress");
                        ui.strong("Priority");
                        ui.strong("Due Date");
                        ui.strong("Status");
                        ui.strong("");
                        ui.end_row();

                        for idx in indices {
                            let line = orders.book.lines()[idx].clone();
                            let line_id = line.id.clone();
                            let done = orders.completed_counts.get(&line_id).copied().unwrap_or(0);
                            let is_editing = orders.editing_id.as_deref() == Some(&line_id);
                            let mut is_sel = orders.selected_ids.contains(&line_id);

                            // Col 0: Selection checkbox
                            ui.push_id((&line_id, 0u8), |ui| {
                                if ui.checkbox(&mut is_sel, "").changed() {
                                    if is_sel {
                                        orders.selected_ids.insert(line_id.clone());
                                    } else {
                                        orders.selected_ids.remove(&line_id);
                                    }
                                }
                            });

                            if is_editing && let Some(ref mut draft) = orders.edit_draft {
                                // Col 1: Order Ref
                                ui.push_id((&line_id, 1u8), |ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut draft.order_ref)
                                            .desired_width(86.0),
                                    );
                                });
                                // Col 2: Customer
                                ui.push_id((&line_id, 2u8), |ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut draft.customer)
                                            .desired_width(96.0),
                                    );
                                });
                                // Col 3: File
                                ui.label(file_basename(&line.file));
                                // Col 4: Material
                                ui.push_id((&line_id, 4u8), |ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut draft.material)
                                            .desired_width(78.0),
                                    );
                                });
                                // Col 5: Thickness
                                ui.push_id((&line_id, 5u8), |ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut draft.thickness_text)
                                            .desired_width(56.0),
                                    );
                                });
                            } else {
                                // Col 1: Order Ref
                                ui.label(&line.order_ref);
                                // Col 2: Customer
                                ui.label(&line.customer);
                                // Col 3: File
                                ui.label(file_basename(&line.file))
                                    .on_hover_text(format!("{} ({})", line.file, line.material));
                                // Col 4: Material (real material name!)
                                let mat_disp = if line.material.trim().is_empty() {
                                    "—"
                                } else {
                                    line.material.trim()
                                };
                                ui.label(mat_disp);
                                // Col 5: Thickness
                                let thk_txt = if orders_len_unit == "in" {
                                    fmt_nest_thk(line.thickness_mm, &orders.units)
                                } else {
                                    format!("{:.2}", line.thickness_mm)
                                };
                                ui.label(RichText::new(thk_txt).monospace());
                            }

                            // Col 6: Qty
                            ui.push_id((&line_id, 6u8), |ui| {
                                let mut qty = line.quantity;
                                if ui
                                    .add(egui::DragValue::new(&mut qty).range(1..=100_000))
                                    .changed()
                                {
                                    let mut upd = line.clone();
                                    upd.quantity = qty;
                                    pending_update = Some(upd);
                                }
                            });

                            // Col 7: Progress
                            ui.label(
                                RichText::new(format!("{done} / {}", line.quantity)).monospace(),
                            );

                            // Col 8: Priority
                            ui.push_id((&line_id, 8u8), |ui| {
                                let mut prio = line.priority;
                                if ui
                                    .add(egui::DragValue::new(&mut prio).range(-10..=10))
                                    .changed()
                                {
                                    let mut upd = line.clone();
                                    upd.priority = prio;
                                    pending_update = Some(upd);
                                }
                            });

                            // Col 9: Due Date
                            if is_editing && let Some(ref mut draft) = orders.edit_draft {
                                ui.push_id((&line_id, 9u8), |ui| {
                                    ui.add(
                                        egui::TextEdit::singleline(&mut draft.due)
                                            .desired_width(86.0),
                                    );
                                });
                            } else {
                                ui.label(&line.due);
                            }

                            // Col 10: Status
                            let status_lbl = if done >= line.quantity && line.quantity > 0 {
                                "Done"
                            } else if done > 0 {
                                "In progress"
                            } else if line.priority >= 2 {
                                "Urgent"
                            } else if line.priority == 1 {
                                "High"
                            } else {
                                "Ready"
                            };
                            ui.label(status_lbl);

                            // Col 11: Actions
                            ui.push_id((&line_id, 11u8), |ui| {
                                if is_editing {
                                    ui.horizontal(|ui| {
                                        if ui.small_button("Save").clicked() {
                                            if let Some(ref draft) = orders.edit_draft {
                                                let mut upd = line.clone();
                                                upd.order_ref = draft.order_ref.trim().to_string();
                                                upd.customer = draft.customer.trim().to_string();
                                                upd.material = draft.material.trim().to_string();
                                                if let Ok(thk) = draft
                                                    .thickness_text
                                                    .trim()
                                                    .replace(',', ".")
                                                    .parse::<f64>()
                                                    && thk.is_finite()
                                                    && thk > 0.0
                                                {
                                                    upd.thickness_mm = thk / orders_len_mul;
                                                }
                                                upd.due = draft.due.trim().to_string();
                                                upd.notes = draft.notes.trim().to_string();
                                                upd.recognition =
                                                    draft.recognition.trim().to_string();
                                                pending_update = Some(upd);
                                            }
                                            finish_edit = true;
                                        }
                                        if ui.small_button("Cancel").clicked() {
                                            finish_edit = true;
                                        }
                                    });
                                } else if ui.small_button("Edit").clicked() {
                                    start_edit = Some(line.clone());
                                }
                            });

                            ui.end_row();
                        }
                    });
            });
    }

    if let Some(upd) = pending_update {
        update_order_line(&mut orders.book, upd);
        orders.dirty = true;
        action = Some(NestOrdersReportAction::OrdersModified);
    }
    if let Some(line) = start_edit {
        orders.editing_id = Some(line.id.clone());
        let thk_init = if orders_len_unit == "in" {
            fmt_nest_thk(line.thickness_mm, &orders.units)
        } else {
            format!("{:.2}", line.thickness_mm)
        };
        orders.edit_draft = Some(OrderDraft {
            order_ref: line.order_ref,
            customer: line.customer,
            material: line.material,
            thickness_text: thk_init,
            due: line.due,
            notes: line.notes,
            recognition: line.recognition,
        });
    }
    if finish_edit {
        orders.editing_id = None;
        orders.edit_draft = None;
    }

    if !orders.status_message.is_empty() {
        ui.label(RichText::new(&orders.status_message).small().weak());
    }
    action
}

// =============================================================================
// Sub-Tab 3 (and Run Cockpit Embed): Intake Approval Inbox (zero demo rows!)
// =============================================================================

/// Render the pending intake approval inbox bound directly to [`IntakeStore`].
/// Exposes **exactly one** `"Approve"` button and **one** `"Reject"` button acting on
/// the selected pending submission so operators (and AccessKit automation) never face
/// ambiguous duplicates.
pub fn show_approval_panel(
    ui: &mut egui::Ui,
    approval: &mut ApprovalUiState,
    compact: bool,
) -> Option<NestOrdersReportAction> {
    let mut action = None;
    let pending_ids: Vec<(String, IntakeEntry)> = approval
        .pending_entries()
        .into_iter()
        .map(|e| (e.id.clone(), e.clone()))
        .collect();

    ui.horizontal(|ui| {
        let title = if pending_ids.is_empty() {
            "Intake Approval Inbox".to_string()
        } else {
            format!("Intake Approval Inbox ({} pending)", pending_ids.len())
        };
        ui.strong(title);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui.small_button("Refresh Inbox").clicked() {
                action = Some(NestOrdersReportAction::RefreshIntake);
            }
        });
    });

    if pending_ids.is_empty() {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_min_width((ui.available_width() - 4.0).max(180.0));
            ui.vertical_centered(|ui| {
                ui.add_space(12.0);
                ui.label(
                    RichText::new("No pending intake submissions")
                        .weak()
                        .italics(),
                );
                ui.add_space(12.0);
            });
        });
        if !approval.status_message.is_empty() {
            ui.label(RichText::new(&approval.status_message).small().weak());
        }
        return action;
    }

    let selected_id = approval.selected_pending_id();

    let (_, ap_len_unit) = nest_len_factor_unit(&approval.units);
    if compact {
        egui::ScrollArea::vertical()
            .id_salt("approval_compact_scroll")
            .max_height(180.0)
            .show(ui, |ui| {
                for (id, entry) in &pending_ids {
                    let meta = approval.intake.entry_meta(id).cloned().unwrap_or_default();
                    let is_sel = selected_id.as_deref() == Some(id.as_str());
                    let fname = file_basename(&entry.file_path.to_string_lossy());
                    let lbl = format!("{} ({fname})", entry.name);
                    if ui.selectable_label(is_sel, &lbl).clicked() {
                        approval.selected_id = Some(id.clone());
                    }
                    let detail = format!(
                        "Qty {} · {} {} {ap_len_unit} · {} · {}",
                        meta.quantity.max(1),
                        meta.material,
                        fmt_nest_thk(meta.thickness_mm, &approval.units),
                        meta.reference,
                        meta.note
                    );
                    ui.label(RichText::new(detail).small().weak());
                }
            });
    } else {
        egui::ScrollArea::both()
            .id_salt("approval_full_scroll")
            .show(ui, |ui| {
                egui::Grid::new("approval_inbox_grid")
                    .num_columns(7)
                    .striped(true)
                    .min_row_height(36.0)
                    .spacing(vec2(12.0, 6.0))
                    .show(ui, |ui| {
                        ui.strong("Preview");
                        ui.strong("Job / File");
                        ui.strong("Client / Ref");
                        ui.strong("Material");
                        ui.strong("Qty");
                        ui.strong("Submitted");
                        ui.strong("Note");
                        ui.end_row();
                        for (id, entry) in &pending_ids {
                            let meta = approval.intake.entry_meta(id).cloned().unwrap_or_default();
                            let is_sel = selected_id.as_deref() == Some(id.as_str());
                            let fname = file_basename(&entry.file_path.to_string_lossy());
                            let cached_thumb = approval.ensure_thumb_geom(entry).cloned();

                            ui.push_id(("ap_thumb", id), |ui| {
                                let (tr, _) =
                                    ui.allocate_exact_size(vec2(48.0, 32.0), Sense::hover());
                                if let Some(ref cached) = cached_thumb {
                                    paint_cached_part_thumbnail(
                                        &ui.painter_at(tr),
                                        tr,
                                        cached,
                                        Color32::from_rgb(0x13, 0x17, 0x1C),
                                        Color32::from_rgba_unmultiplied(0x56, 0xB4, 0xE9, 80),
                                        Color32::from_rgb(0x56, 0xB4, 0xE9),
                                        Color32::from_rgb(0xFF, 0xB3, 0x00),
                                    );
                                } else {
                                    ui.painter_at(tr).rect_filled(
                                        tr,
                                        CornerRadius::same(3),
                                        Color32::from_rgb(0x1A, 0x1E, 0x24),
                                    );
                                }
                            });

                            ui.push_id(("ap_name", id), |ui| {
                                let lbl = format!("{} ({fname})", entry.name);
                                if ui.selectable_label(is_sel, &lbl).clicked() {
                                    approval.selected_id = Some(id.clone());
                                }
                            });
                            ui.label(
                                format!("{} {} {}", entry.source, meta.client, meta.reference)
                                    .trim()
                                    .to_string(),
                            );
                            let mat = if meta.thickness_mm > 0.0 {
                                format!(
                                    "{} {} {ap_len_unit}",
                                    meta.material,
                                    fmt_nest_thk(meta.thickness_mm, &approval.units)
                                )
                            } else {
                                meta.material.clone()
                            };
                            ui.label(mat.trim().to_string());
                            ui.label(
                                RichText::new(format!("{}", meta.quantity.max(1))).monospace(),
                            );
                            ui.label(format_timestamp_short(entry.submitted_at_s));
                            ui.label(&meta.note);
                            ui.end_row();
                        }
                    });
            });
    }

    ui.add_space(4.0);
    ui.horizontal(|ui| {
        let can_act = selected_id.is_some();
        if ui
            .add_enabled(can_act, egui::Button::new("Approve"))
            .on_disabled_hover_text("Select a pending approval item first")
            .clicked()
            && let Some(id) = selected_id.clone()
        {
            action = Some(NestOrdersReportAction::ApproveIntake { id });
        }
        if ui
            .add_enabled(can_act, egui::Button::new("Reject"))
            .on_disabled_hover_text("Select a pending approval item first")
            .clicked()
            && let Some(id) = selected_id.clone()
        {
            action = Some(NestOrdersReportAction::RejectIntake { id });
        }
        if ui
            .add_enabled(can_act, egui::Button::new("Open in Design"))
            .on_disabled_hover_text("Select a pending approval item first")
            .clicked()
            && let Some(id) = selected_id
        {
            approval.pending_extra_action = Some(NestExtraAction::OpenApprovalInDesign { id });
        }
    });

    if !approval.status_message.is_empty() {
        ui.label(RichText::new(&approval.status_message).small().weak());
    }
    action
}

// =============================================================================
// Sub-Tab 2: Remnant Inventory Library
// =============================================================================

pub fn show_remnants_tab(
    ui: &mut egui::Ui,
    remnants: &mut RemnantsUiState,
) -> Option<NestOrdersReportAction> {
    let mut action = None;

    ui.horizontal_wrapped(|ui| {
        if ui.button("Add Manual Remnant").clicked() {
            remnants.show_add_manual = !remnants.show_add_manual;
        }
        if ui.button("Capture from Sheet").clicked() {
            action = Some(NestOrdersReportAction::CaptureRemnantFromSheet);
        }
        ui.separator();
        ui.label("Material:");
        ui.add(
            egui::TextEdit::singleline(&mut remnants.material_filter)
                .desired_width(110.0)
                .hint_text("All"),
        );
        ui.label("Status:");
        let cur_lbl = match remnants.status_filter {
            None => "All",
            Some(RemnantStatus::Available) => "Available",
            Some(RemnantStatus::Reserved) => "Reserved",
            Some(RemnantStatus::Used) => "Used",
        };
        let rem_cb = egui::ComboBox::from_id_salt("rem_status_filter_cb")
            .selected_text(cur_lbl)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut remnants.status_filter, None, "All");
                ui.selectable_value(
                    &mut remnants.status_filter,
                    Some(RemnantStatus::Available),
                    "Available",
                );
                ui.selectable_value(
                    &mut remnants.status_filter,
                    Some(RemnantStatus::Reserved),
                    "Reserved",
                );
                ui.selectable_value(
                    &mut remnants.status_filter,
                    Some(RemnantStatus::Used),
                    "Used",
                );
            });
        rem_cb
            .response
            .widget_info(|| WidgetInfo::labeled(Role::ComboBox, true, "Remnant status filter"));
    });

    let (rem_len_mul, rem_len_unit) = nest_len_factor_unit(&remnants.units);
    let rem_suffix = format!(" {rem_len_unit}");
    if remnants.show_add_manual {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("Material:");
                ui.add(
                    egui::TextEdit::singleline(&mut remnants.manual_material).desired_width(90.0),
                );
                ui.label("Thk:");
                let mut disp_thk = remnants.manual_thickness_mm * rem_len_mul;
                if ui
                    .add(
                        egui::DragValue::new(&mut disp_thk)
                            .range((0.1 * rem_len_mul)..=(100.0 * rem_len_mul))
                            .speed(if rem_len_unit == "in" { 0.005 } else { 0.1 })
                            .max_decimals(if rem_len_unit == "in" { 3 } else { 2 })
                            .suffix(rem_suffix.as_str()),
                    )
                    .changed()
                {
                    remnants.manual_thickness_mm = (disp_thk / rem_len_mul).clamp(0.1, 100.0);
                }
                ui.label("W:");
                let mut disp_w = remnants.manual_width_mm * rem_len_mul;
                if ui
                    .add(
                        egui::DragValue::new(&mut disp_w)
                            .range((50.0 * rem_len_mul)..=(10_000.0 * rem_len_mul))
                            .speed(if rem_len_unit == "in" { 0.25 } else { 5.0 })
                            .max_decimals(if rem_len_unit == "in" { 2 } else { 1 })
                            .suffix(rem_suffix.as_str()),
                    )
                    .changed()
                {
                    remnants.manual_width_mm = (disp_w / rem_len_mul).clamp(50.0, 10_000.0);
                }
                ui.label("H:");
                let mut disp_h = remnants.manual_height_mm * rem_len_mul;
                if ui
                    .add(
                        egui::DragValue::new(&mut disp_h)
                            .range((50.0 * rem_len_mul)..=(6_000.0 * rem_len_mul))
                            .speed(if rem_len_unit == "in" { 0.25 } else { 5.0 })
                            .max_decimals(if rem_len_unit == "in" { 2 } else { 1 })
                            .suffix(rem_suffix.as_str()),
                    )
                    .changed()
                {
                    remnants.manual_height_mm = (disp_h / rem_len_mul).clamp(50.0, 6_000.0);
                }
                ui.label("Rack:");
                ui.add(
                    egui::TextEdit::singleline(&mut remnants.manual_location).desired_width(90.0),
                );
                if ui.button("Save Remnant").clicked() {
                    action = Some(NestOrdersReportAction::AddManualRemnant);
                }
            });
        });
    }

    ui.separator();

    let mat_needle = remnants.material_filter.trim().to_ascii_lowercase();
    let list: Vec<Remnant> = remnants
        .library
        .remnants()
        .iter()
        .filter(|r| {
            if let Some(st) = remnants.status_filter
                && r.status != st
            {
                return false;
            }
            if !mat_needle.is_empty() && !r.material.to_ascii_lowercase().contains(&mat_needle) {
                return false;
            }
            true
        })
        .cloned()
        .collect();

    if list.is_empty() {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_min_width((ui.available_width() - 4.0).max(200.0));
            ui.vertical_centered(|ui| {
                ui.add_space(18.0);
                ui.label(
                    RichText::new("No remnants in library. Use Add Manual Remnant or capture one from a nested sheet.")
                        .weak()
                        .italics(),
                );
                ui.add_space(18.0);
            });
        });
    } else {
        egui::ScrollArea::both()
            .id_salt("remnants_table_scroll")
            .show(ui, |ui| {
                let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
                egui::Grid::new("remnants_library_grid")
                    .num_columns(10)
                    .striped(true)
                    .min_row_height(36.0)
                    .spacing(vec2(12.0, 5.0))
                    .show(ui, |ui| {
                        ui.strong("Shape");
                        ui.strong("ID");
                        ui.strong("Material");
                        ui.strong(format!("Thickness ({rem_len_unit})"));
                        ui.strong(format!("Size ({rem_len_unit})"));
                        ui.strong(if rem_len_unit == "in" {
                            "Area (ft²)"
                        } else {
                            "Area (m²)"
                        });
                        ui.strong("Holes");
                        ui.strong("Location");
                        ui.strong("Status");
                        ui.strong("Actions");
                        ui.end_row();

                        for rem in &list {
                            let (w, h) = rem.size_mm();
                            let holes = rem.rings.len().saturating_sub(1);
                            let is_sel = remnants.selected_id.as_deref() == Some(rem.id.as_str());
                            let cached_rm = remnants.cached_ring(rem).cloned();

                            ui.push_id(("rm_thumb", &rem.id), |ui| {
                                let (tr, _) =
                                    ui.allocate_exact_size(vec2(48.0, 32.0), Sense::hover());
                                if let Some(ref crm) = cached_rm {
                                    paint_cached_ring_thumbnail(
                                        &ui.painter_at(tr),
                                        tr,
                                        crm,
                                        Color32::from_rgb(0x13, 0x17, 0x1C),
                                        Color32::from_rgba_unmultiplied(0x00, 0x9E, 0x73, 95),
                                        Color32::from_rgb(0x00, 0xE5, 0xB0),
                                        Color32::from_rgb(0xFF, 0xB3, 0x00),
                                    );
                                } else {
                                    ui.painter_at(tr).rect_filled(
                                        tr,
                                        CornerRadius::same(3),
                                        Color32::from_rgb(0x13, 0x17, 0x1C),
                                    );
                                }
                            });
                            ui.push_id(("rm_id", &rem.id), |ui| {
                                if ui.selectable_label(is_sel, &rem.id).clicked() {
                                    remnants.selected_id = Some(rem.id.clone());
                                }
                            });
                            ui.label(&rem.material);
                            let thk_cell = if rem_len_unit == "in" {
                                format!("{} in", fmt_nest_thk(rem.thickness_mm, &remnants.units))
                            } else {
                                format!("{:.2} mm", rem.thickness_mm)
                            };
                            ui.label(RichText::new(thk_cell).monospace());
                            ui.label(
                                RichText::new(format!(
                                    "{} × {}",
                                    fmt_nest_dim(w, &remnants.units),
                                    fmt_nest_dim(h, &remnants.units)
                                ))
                                .monospace(),
                            );
                            let area_cell = if rem_len_unit == "in" {
                                rem.area_mm2() / 92_903.04
                            } else {
                                round4_area_m2(rem.area_mm2())
                            };
                            ui.label(RichText::new(format!("{area_cell:.3}")).monospace());
                            ui.label(RichText::new(format!("{holes}")).monospace());
                            ui.label(&rem.location);
                            let (st_text, st_col) = match rem.status {
                                RemnantStatus::Available => ("Available", tokens.success),
                                RemnantStatus::Reserved => ("Reserved", tokens.warning),
                                RemnantStatus::Used => ("Used", tokens.muted),
                            };
                            ui.label(RichText::new(st_text).color(st_col));
                            ui.push_id(("rm_act", &rem.id), |ui| {
                                ui.horizontal(|ui| {
                                    if rem.status == RemnantStatus::Available
                                        && ui
                                            .small_button("Nest")
                                            .on_hover_text("Send remnant to Nest stock")
                                            .clicked()
                                    {
                                        action = Some(NestOrdersReportAction::SendRemnantToNest {
                                            remnant_id: rem.id.clone(),
                                        });
                                    }
                                    if rem.status != RemnantStatus::Available
                                        && ui
                                            .small_button("Release")
                                            .on_hover_text("Release remnant back to Available")
                                            .clicked()
                                    {
                                        action = Some(NestOrdersReportAction::ReleaseRemnant {
                                            remnant_id: rem.id.clone(),
                                        });
                                    }
                                    if rem.status != RemnantStatus::Used
                                        && ui
                                            .small_button("Used")
                                            .on_hover_text("Mark remnant as used")
                                            .clicked()
                                    {
                                        action = Some(NestOrdersReportAction::MarkRemnantUsed {
                                            remnant_id: rem.id.clone(),
                                        });
                                    }
                                    let del_resp = ui
                                        .small_button("×")
                                        .on_hover_text(format!("Delete remnant {}", rem.id));
                                    del_resp.widget_info({
                                        let lbl = format!("Delete {}", rem.id);
                                        move || WidgetInfo::labeled(Role::Button, true, lbl.clone())
                                    });
                                    if del_resp.clicked() {
                                        action = Some(NestOrdersReportAction::DeleteRemnant {
                                            remnant_id: rem.id.clone(),
                                        });
                                    }
                                });
                            });
                            ui.end_row();
                        }
                    });
            });
    }

    if !remnants.status_message.is_empty() {
        ui.label(RichText::new(&remnants.status_message).small().weak());
    }
    action
}

// =============================================================================
// Sub-Tab 4: Add-on Panels (`.rsplugin` dynamic UI slot host)
// =============================================================================

pub fn show_addons_tab(
    ui: &mut egui::Ui,
    nest_import_contribs: &[ActiveSlotContribution],
    general_contribs: &[ActiveSlotContribution],
    plugin_manager: &PluginManager,
    plugin_ui: &mut PluginHostUiState,
) -> Option<NestOrdersReportAction> {
    let mut action = None;
    ui.heading("Enabled Add-on Panels");
    let combined: Vec<&ActiveSlotContribution> = nest_import_contribs
        .iter()
        .chain(general_contribs.iter())
        .collect();
    if combined.is_empty() {
        ui.label(
            "No UI add-ons enabled. Open Tools -> Plugin Manager to download and enable extensions.",
        );
    } else {
        egui::ScrollArea::vertical()
            .id_salt("nest_addons_scroll")
            .show(ui, |ui| {
                for contrib in combined {
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.strong(&contrib.plugin_name);
                            if show_slot_contribution_pill(ui, contrib) {
                                action = Some(NestOrdersReportAction::OpenPluginWorkspace {
                                    plugin_id: contrib.plugin_id.clone(),
                                    workspace_id: contrib.workspace.id.clone(),
                                });
                            }
                        });
                        render_plugin_panel_inline(
                            ui,
                            plugin_ui,
                            plugin_manager,
                            &contrib.plugin_id,
                            &contrib.workspace.id,
                        );
                    });
                    ui.add_space(6.0);
                }
            });
    }
    action
}

// =============================================================================
// Production Report Workspace (bound strictly to real JSONL Ledger — zero fakes!)
// =============================================================================

pub fn show_report_workspace_full(
    ui: &mut egui::Ui,
    real_sources_only: &mut bool,
    period_days: &mut usize,
    report: &mut ReportUiState,
    day_chart: &mut DayChart,
) -> Option<NestOrdersReportAction> {
    let mut action = None;

    if !report.loaded_once
        || report.real_sources_only != *real_sources_only
        || report.period_days != *period_days
    {
        report.recompute(*real_sources_only, *period_days, day_chart);
    }

    egui::ScrollArea::vertical()
        .id_salt("report_ws_scroll")
        .show(ui, |ui| {
            let mut filter_changed = false;
            let bar_w = ui.available_width();
            if bar_w >= 820.0 {
                ui.allocate_ui_with_layout(
                    vec2(bar_w, 30.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if ui.checkbox(real_sources_only, "Production only").changed() {
                            filter_changed = true;
                        }
                        ui.separator();
                        for (days, lbl) in [
                            (1usize, "Today"),
                            (7, "7d"),
                            (30, "30d"),
                            (90, "90d"),
                            (0, "All"),
                        ] {
                            if ui.selectable_label(*period_days == days, lbl).clicked() {
                                *period_days = days;
                                filter_changed = true;
                            }
                        }
                        ui.separator();
                        ui.label("Material:");
                        let cur_mat = if report.material_filter.is_empty() {
                            "All materials"
                        } else {
                            report.material_filter.as_str()
                        };
                        let mats = report.available_materials.clone();
                        let mat_cb = egui::ComboBox::from_id_salt("report_material_cb")
                            .width(116.0)
                            .selected_text(cur_mat)
                            .show_ui(ui, |ui| {
                                if ui
                                    .selectable_label(
                                        report.material_filter.is_empty(),
                                        "All materials",
                                    )
                                    .clicked()
                                {
                                    report.material_filter.clear();
                                    filter_changed = true;
                                }
                                for m in &mats {
                                    if ui
                                        .selectable_label(report.material_filter == *m, m)
                                        .clicked()
                                    {
                                        report.material_filter = m.clone();
                                        filter_changed = true;
                                    }
                                }
                            });
                        mat_cb.response.widget_info(|| {
                            WidgetInfo::labeled(Role::ComboBox, true, "Report material filter")
                        });
                        if ui.button("Refresh").clicked() {
                            report.recompute(*real_sources_only, *period_days, day_chart);
                            action = Some(NestOrdersReportAction::RefreshReport);
                        }
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            if ui.button("Export A4 PDF").clicked() {
                                action = Some(NestOrdersReportAction::ExportReportPdf);
                            }
                            if ui.button("Export CSV").clicked() {
                                action = Some(NestOrdersReportAction::ExportReportCsv);
                            }
                        });
                    },
                );
            } else {
                ui.horizontal_wrapped(|ui| {
                    if ui.checkbox(real_sources_only, "Production only").changed() {
                        filter_changed = true;
                    }
                    ui.separator();
                    for (days, lbl) in [
                        (1usize, "Today"),
                        (7, "7d"),
                        (30, "30d"),
                        (90, "90d"),
                        (0, "All"),
                    ] {
                        if ui.selectable_label(*period_days == days, lbl).clicked() {
                            *period_days = days;
                            filter_changed = true;
                        }
                    }
                    ui.separator();
                    if ui.button("Refresh").clicked() {
                        report.recompute(*real_sources_only, *period_days, day_chart);
                        action = Some(NestOrdersReportAction::RefreshReport);
                    }
                    if ui.button("Export CSV").clicked() {
                        action = Some(NestOrdersReportAction::ExportReportCsv);
                    }
                    if ui.button("Export A4 PDF").clicked() {
                        action = Some(NestOrdersReportAction::ExportReportPdf);
                    }
                });
            }

            if filter_changed {
                report.recompute(*real_sources_only, *period_days, day_chart);
                action = Some(NestOrdersReportAction::ReportFilterChanged);
            }

            ui.separator();

            // 8 equal-width computed KPI tiles (all zeroed when ledger is empty — ZERO hardcoded demo literals)
            let (_, rep_len_unit) = nest_len_factor_unit(&report.units);
            let sr = &report.summary;
            let cur = if sr.currency.is_empty() {
                report.rates.currency.as_str()
            } else {
                sr.currency.as_str()
            };
            let cut_kpi_txt = if rep_len_unit == "in" {
                format!("{:.1} ft", sr.total_cut_m * (1000.0 / 304.8))
            } else {
                format!("{:.1} m", sr.total_cut_m)
            };
            let kpis = [
                ("Jobs", format!("{} / {}", sr.ok_jobs, sr.total_jobs)),
                ("Cut length", cut_kpi_txt),
                ("Cutting time", format_duration_hms(sr.laser_on_s)),
                (
                    "Avg utilisation",
                    format!("{:.1} %", sr.utilisation * 100.0),
                ),
                ("Total cost", format!("{:.2} {cur}", sr.total_cost)),
                ("Pierces", format!("{}", sr.total_pierces)),
                (
                    "Sheets / Parts",
                    format!("{} / {}", sr.sheets_cut, sr.parts_produced),
                ),
                (
                    "Alarms",
                    format!(
                        "{} alarms ({})",
                        sr.alarms_count,
                        format_duration_hms(sr.alarms_duration_s)
                    ),
                ),
            ];
            let avail_w = ui.available_width();
            let cols = if avail_w < 640.0 { 2 } else { 4 };
            let gap = 10.0_f32;
            let card_w = ((avail_w - (cols - 1) as f32 * gap) / cols as f32)
                .floor()
                .max(120.0);
            for row in kpis.chunks(cols) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for (label, val) in row {
                        ui.allocate_ui_with_layout(
                            vec2(card_w, 64.0),
                            Layout::top_down(Align::Min),
                            |ui| {
                                let frame_resp = egui::Frame::group(ui.style()).show(ui, |ui| {
                                    let inner_w = (card_w - 16.0).max(96.0);
                                    ui.set_min_size(vec2(inner_w, 46.0));
                                    ui.set_max_width(inner_w);
                                    ui.vertical(|ui| {
                                        ui.label(RichText::new(*label).small().weak());
                                        ui.add_space(2.0);
                                        ui.label(
                                            RichText::new(val).strong().monospace().size(17.0),
                                        );
                                    });
                                });
                                let _ = frame_resp;
                            },
                        );
                    }
                });
                ui.add_space(8.0);
            }

            // DeviceRunInfo hardware uptime counters (registers 1050..1052)
            let dri = report.device_run_info;
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(format!(
                        "Device counters — Power-on: {} · Comm: {} · Laser-on: {}",
                        format_duration_hms(dri.power_on_s as f64),
                        format_duration_hms(dri.communication_s as f64),
                        format_duration_hms(dri.laser_on_s as f64),
                    ))
                    .small()
                    .weak()
                    .monospace(),
                );
            });

            ui.separator();
            if day_chart.bars.is_empty() {
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.set_min_width((ui.available_width() - 4.0).max(200.0));
                    ui.vertical_centered(|ui| {
                        ui.add_space(16.0);
                        ui.label(
                            RichText::new("No production recorded in selected period.")
                                .weak()
                                .italics(),
                        );
                        ui.add_space(16.0);
                    });
                });
            } else {
                show_day_chart_with_dates(ui, &day_chart.bars);
            }

            ui.separator();
            ui.horizontal(|ui| {
                for (idx, lbl) in ["Jobs", "Days", "Costs", "Alarms"].iter().enumerate() {
                    if ui.selectable_label(report.sub_tab == idx, *lbl).clicked() {
                        report.sub_tab = idx;
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if report.sub_tab == 1 && ui.small_button("Export Days CSV").clicked() {
                        action = Some(NestOrdersReportAction::ExportReportDaysCsv);
                    } else if report.sub_tab == 3 && ui.small_button("Export Alarms CSV").clicked()
                    {
                        action = Some(NestOrdersReportAction::ExportReportAlarmsCsv);
                    }
                });
            });
            ui.separator();

            match report.sub_tab {
                0 => show_report_jobs_table(ui, &report.filtered_jobs),
                1 => show_report_days_table(ui, &report.days),
                2 => show_report_costs_table(ui, &report.summary),
                _ => show_report_alarms_table(ui, &report.filtered_alarms),
            }

            if !report.status_message.is_empty() {
                ui.label(RichText::new(&report.status_message).small().weak());
            }
        });
    action
}

fn short_date_label(day: &str) -> String {
    // Convert "YYYY-MM-DD" -> "MM-DD"
    if day.len() >= 10 && day.as_bytes()[4] == b'-' && day.as_bytes()[7] == b'-' {
        day[5..10].to_string()
    } else {
        day.to_string()
    }
}

fn show_day_chart_with_dates(ui: &mut egui::Ui, day_bars: &[DayBar]) {
    let labels: Vec<String> = day_bars.iter().map(|b| short_date_label(&b.day)).collect();
    let full_days: Vec<String> = day_bars.iter().map(|b| b.day.clone()).collect();
    let cut_vals: Vec<f64> = day_bars.iter().map(|b| b.cut_m).collect();
    let job_counts: Vec<usize> = day_bars.iter().map(|b| b.jobs).collect();
    let bars: Vec<egui_plot::Bar> = day_bars
        .iter()
        .enumerate()
        .map(|(idx, b)| {
            egui_plot::Bar::new(idx as f64, b.cut_m)
                .width(0.68)
                .fill(Color32::from_rgb(0x4D, 0x8F, 0xF0))
        })
        .collect();
    let x_labels = labels.clone();
    egui_plot::Plot::new("day_production_chart")
        .height(210.0)
        .show_axes([true, true])
        .show_grid([false, true])
        .allow_zoom(false)
        .allow_drag(false)
        .allow_scroll(false)
        .x_axis_formatter(move |mark, _range| {
            let rounded = mark.value.round_ties_even();
            if (mark.value - rounded).abs() > 1e-3 || rounded < 0.0 {
                return String::new();
            }
            let idx = rounded as usize;
            x_labels.get(idx).cloned().unwrap_or_default()
        })
        .label_formatter(move |hover| {
            let x = match hover {
                egui_plot::HoverPosition::NearDataPoint { position, .. }
                | egui_plot::HoverPosition::Elsewhere { position } => position.x,
            };
            let idx = x.round_ties_even() as isize;
            if idx >= 0 && (idx as usize) < full_days.len() {
                let i = idx as usize;
                Some(format!(
                    "{}\n{:.1} m · {} job(s)",
                    full_days[i], cut_vals[i], job_counts[i]
                ))
            } else {
                None
            }
        })
        .show(ui, |plot_ui| {
            plot_ui.bar_chart(egui_plot::BarChart::new("Cut meters", bars));
        });
}

fn show_report_jobs_table(ui: &mut egui::Ui, jobs: &[ProductionRecord]) {
    if jobs.is_empty() {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_min_width((ui.available_width() - 4.0).max(200.0));
            ui.vertical_centered(|ui| {
                ui.add_space(10.0);
                ui.label(
                    RichText::new("No jobs recorded in selected period.")
                        .weak()
                        .italics(),
                );
                ui.add_space(10.0);
            });
        });
        return;
    }
    egui::ScrollArea::both()
        .id_salt("report_jobs_scroll")
        .show(ui, |ui| {
            egui::Grid::new("report_jobs_tbl_real")
                .num_columns(10)
                .striped(true)
                .spacing(vec2(12.0, 4.0))
                .show(ui, |ui| {
                    ui.strong("Start");
                    ui.strong("Job");
                    ui.strong("Result");
                    ui.strong("Duration");
                    ui.strong("Cut (m)");
                    ui.strong("Pierces");
                    ui.strong("Material");
                    ui.strong("Util %");
                    ui.strong("Cost");
                    ui.strong("Source");
                    ui.end_row();
                    for rec in jobs.iter().rev() {
                        ui.label(format_timestamp_short(rec.start));
                        ui.label(&rec.name);
                        ui.label(if rec.ok {
                            "OK".to_string()
                        } else {
                            format!("Stopped ({})", rec.reason)
                        });
                        ui.label(RichText::new(format_duration_hms(rec.duration_s)).monospace());
                        ui.label(RichText::new(format!("{:.2}", rec.cut_m)).monospace());
                        ui.label(RichText::new(format!("{}", rec.pierces)).monospace());
                        let mat = if rec.thickness_mm > 0.0 {
                            format!("{} {:.1} mm", rec.material, rec.thickness_mm)
                        } else {
                            rec.material.clone()
                        };
                        ui.label(mat);
                        ui.label(
                            RichText::new(format!("{:.1}%", rec.utilisation * 100.0)).monospace(),
                        );
                        let cost_val = rec.cost.as_ref().map_or(0.0, |c| c.total);
                        ui.label(RichText::new(format!("{cost_val:.2}")).monospace());
                        ui.label(rec.source.as_str());
                        ui.end_row();
                    }
                });
        });
}

fn show_report_days_table(ui: &mut egui::Ui, days: &[DaySummary]) {
    if days.is_empty() {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_min_width((ui.available_width() - 4.0).max(200.0));
            ui.vertical_centered(|ui| {
                ui.add_space(10.0);
                ui.label(
                    RichText::new("No daily production totals.")
                        .weak()
                        .italics(),
                );
                ui.add_space(10.0);
            });
        });
        return;
    }
    egui::ScrollArea::both()
        .id_salt("report_days_scroll")
        .show(ui, |ui| {
            egui::Grid::new("report_days_tbl_real")
                .num_columns(11)
                .striped(true)
                .spacing(vec2(12.0, 4.0))
                .show(ui, |ui| {
                    ui.strong("Day");
                    ui.strong("Jobs");
                    ui.strong("OK");
                    ui.strong("Stopped");
                    ui.strong("Duration");
                    ui.strong("Cut (m)");
                    ui.strong("Pierces");
                    ui.strong("Util %");
                    ui.strong("Cost");
                    ui.strong("Alarms");
                    ui.strong("Alarm time");
                    ui.end_row();
                    for d in days.iter().rev() {
                        ui.label(RichText::new(&d.day).monospace());
                        ui.label(RichText::new(format!("{}", d.jobs)).monospace());
                        ui.label(RichText::new(format!("{}", d.ok_jobs)).monospace());
                        ui.label(RichText::new(format!("{}", d.stopped_jobs)).monospace());
                        ui.label(RichText::new(format_duration_hms(d.duration_s)).monospace());
                        ui.label(RichText::new(format!("{:.2}", d.cut_m)).monospace());
                        ui.label(RichText::new(format!("{}", d.pierces)).monospace());
                        ui.label(
                            RichText::new(format!("{:.1}%", d.utilisation * 100.0)).monospace(),
                        );
                        ui.label(RichText::new(format!("{:.2}", d.total_cost)).monospace());
                        ui.label(RichText::new(format!("{}", d.alarms_count)).monospace());
                        ui.label(
                            RichText::new(format_duration_hms(d.alarms_duration_s)).monospace(),
                        );
                        ui.end_row();
                    }
                });
        });
}

fn show_report_costs_table(ui: &mut egui::Ui, sr: &SummaryReport) {
    let cb = &sr.cost_breakdown;
    let cur = if cb.currency.is_empty() {
        sr.currency.as_str()
    } else {
        cb.currency.as_str()
    };
    egui::Grid::new("report_costs_tbl_real")
        .striped(true)
        .num_columns(2)
        .spacing(vec2(24.0, 4.0))
        .show(ui, |ui| {
            ui.strong("Category");
            ui.strong(format!("Amount ({cur})"));
            ui.end_row();
            for (k, v) in [
                ("Machine", cb.machine),
                ("Assist gas", cb.gas),
                ("Power", cb.power),
                ("Cut length", cb.cut),
                ("Pierces", cb.pierces),
                ("Material", cb.material),
                ("Total", cb.total),
            ] {
                if k == "Total" {
                    ui.strong(k);
                    ui.strong(RichText::new(format!("{v:.2} {cur}")).monospace());
                } else {
                    ui.label(k);
                    ui.label(RichText::new(format!("{v:.2}")).monospace());
                }
                ui.end_row();
            }
        });
}

fn show_report_alarms_table(ui: &mut egui::Ui, alarms: &[AlarmRecord]) {
    if alarms.is_empty() {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_min_width((ui.available_width() - 4.0).max(200.0));
            ui.vertical_centered(|ui| {
                ui.add_space(10.0);
                ui.label(
                    RichText::new("No alarms recorded in selected period.")
                        .weak()
                        .italics(),
                );
                ui.add_space(10.0);
            });
        });
        return;
    }
    let now_s = now_unix_s();
    egui::ScrollArea::both()
        .id_salt("report_alarms_scroll")
        .show(ui, |ui| {
            egui::Grid::new("report_alarms_tbl_real")
                .num_columns(7)
                .striped(true)
                .spacing(vec2(12.0, 4.0))
                .show(ui, |ui| {
                    ui.strong("Raised");
                    ui.strong("Code");
                    ui.strong("Kind");
                    ui.strong("Job");
                    ui.strong("Axis");
                    ui.strong("Duration");
                    ui.strong("Message");
                    ui.end_row();
                    for al in alarms.iter().rev() {
                        ui.label(format_timestamp_short(al.raised_at));
                        ui.label(RichText::new(format!("{}", al.code)).monospace());
                        ui.label(&al.kind);
                        ui.label(&al.job_name);
                        ui.label(
                            al.axis
                                .map(|a| format!("A{a}"))
                                .unwrap_or_else(|| "-".to_string()),
                        );
                        ui.label(
                            RichText::new(format_duration_hms(al.duration_s(Some(now_s))))
                                .monospace(),
                        );
                        ui.label(&al.text);
                        ui.end_row();
                    }
                });
        });
}
