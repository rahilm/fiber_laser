//! Rectangular / staggered / circular / scanline-clipped part array duplication.

use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::float::single::SingleFloatOverlay;
use rslaser_geom::polyline;
use rslaser_model::{Arc, BBox, Contour, Line, Part, Point, Segment};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ArrayParams {
    pub rows: usize,
    pub cols: usize,
    pub spacing_x: f64,
    pub spacing_y: f64,
}

impl Default for ArrayParams {
    fn default() -> Self {
        Self {
            rows: 1,
            cols: 1,
            spacing_x: 10.0,
            spacing_y: 10.0,
        }
    }
}

fn translate_part(p: &Part, dx: f64, dy: f64) -> Part {
    let contours = p
        .contours
        .iter()
        .map(|c| {
            let segs = c
                .segments
                .iter()
                .map(|s| match s {
                    Segment::Line(l) => Segment::Line(Line::new(
                        l.start.translate(dx, dy),
                        l.end.translate(dx, dy),
                    )),
                    Segment::Arc(a) => Segment::Arc(Arc::new(
                        a.start.translate(dx, dy),
                        a.end.translate(dx, dy),
                        a.center.translate(dx, dy),
                        a.ccw,
                    )),
                })
                .collect();
            let mut nc = Contour::new(segs, c.closed);
            nc.layer = c.layer;
            nc.craft = c.craft.clone();
            nc.extra = c.extra.clone();
            nc
        })
        .collect();
    let mut np = Part::new(p.name.clone(), contours, p.craft.clone());
    np.layer = p.layer;
    np.extra = p.extra.clone();
    np
}

/// Generate a serpentine rectangular grid of `parts` (all `rows * cols * parts.len()` instances).
pub fn array_parts(parts: &[Part], params: &ArrayParams) -> Vec<Part> {
    if parts.is_empty() || params.rows == 0 || params.cols == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(params.rows * params.cols * parts.len());
    for r in 0..params.rows {
        let rev = (r & 1) != 0;
        for k in 0..params.cols {
            let col = if rev { params.cols - 1 - k } else { k };
            let dx = (col as f64) * params.spacing_x;
            let dy = (r as f64) * params.spacing_y;
            for p in parts {
                out.push(translate_part(p, dx, dy));
            }
        }
    }
    out
}

/// Circular array helper (copies rotated around `center`).
pub fn circular_array_parts(
    parts: &[Part],
    count: usize,
    center: Point,
    total_angle_deg: f64,
) -> Vec<Part> {
    if parts.is_empty() || count < 2 {
        return parts.to_vec();
    }
    let full = (total_angle_deg.abs() - 360.0).abs() < 1e-9;
    let denom = if full { count } else { count - 1 } as f64;
    let pitch = total_angle_deg.to_radians() / denom;
    let mut out = Vec::with_capacity(count * parts.len());
    for i in 0..count {
        let a = pitch * (i as f64);
        let (ca, sa) = (a.cos(), a.sin());
        let rot = |q: Point| -> Point {
            Point::new(
                center.x + (q.x - center.x) * ca - (q.y - center.y) * sa,
                center.y + (q.x - center.x) * sa + (q.y - center.y) * ca,
            )
        };
        for p in parts {
            let contours = p
                .contours
                .iter()
                .map(|c| {
                    let segs = c
                        .segments
                        .iter()
                        .map(|s| match s {
                            Segment::Line(l) => Segment::Line(Line::new(rot(l.start), rot(l.end))),
                            Segment::Arc(ar) => Segment::Arc(Arc::new(
                                rot(ar.start),
                                rot(ar.end),
                                rot(ar.center),
                                ar.ccw,
                            )),
                        })
                        .collect();
                    let mut nc = Contour::new(segs, c.closed);
                    nc.layer = c.layer;
                    nc.craft = c.craft.clone();
                    nc.extra = c.extra.clone();
                    nc
                })
                .collect();
            let mut np = Part::new(p.name.clone(), contours, p.craft.clone());
            np.layer = p.layer;
            np.extra = p.extra.clone();
            np.raster = p.raster.clone();
            out.push(np);
        }
    }
    out
}

/// Polygon scanline-clipped sheet fill via `i_overlay`.
pub fn fill_polygon_array(parts: &[Part], boundary: &Contour, gap: f64) -> Vec<Part> {
    if parts.is_empty() || boundary.segments.is_empty() {
        return Vec::new();
    }
    let mut bb = BBox::empty();
    let mut first = true;
    for p in parts {
        if !p.contours.is_empty() {
            let pb = p.bbox();
            bb = if first { pb } else { bb.union(pb) };
            first = false;
        }
    }
    if first || bb.width() <= 1e-6 || bb.height() <= 1e-6 {
        return Vec::new();
    }
    let sheet_poly: Vec<[f64; 2]> = polyline(boundary, 0.2)
        .into_iter()
        .map(|p| [p.x, p.y])
        .collect();
    if sheet_poly.len() < 3 {
        return Vec::new();
    }
    let sheet_bb = BBox::from_points(sheet_poly.iter().map(|p| Point::new(p[0], p[1])));
    let step_x = bb.width() + gap.max(0.0);
    let step_y = bb.height() + gap.max(0.0);
    let mut out = Vec::new();
    let mut r = 0usize;
    let mut y = sheet_bb.min.y;
    while y + bb.height() <= sheet_bb.max.y + 1e-6 {
        let mut x = sheet_bb.min.x;
        while x + bb.width() <= sheet_bb.max.x + 1e-6 {
            let cell = vec![
                [x, y],
                [x + bb.width(), y],
                [x + bb.width(), y + bb.height()],
                [x, y + bb.height()],
            ];
            let inside = sheet_poly.overlay(&cell, OverlayRule::Intersect, FillRule::NonZero);
            let mut area = 0.0;
            for sh in &inside {
                if let Some(ring) = sh.first() {
                    let n = ring.len();
                    if n >= 3 {
                        let a: f64 = (0..n)
                            .map(|i| {
                                ring[i][0] * ring[(i + 1) % n][1]
                                    - ring[(i + 1) % n][0] * ring[i][1]
                            })
                            .sum::<f64>()
                            .abs()
                            * 0.5;
                        area += a;
                    }
                }
            }
            if (area - bb.width() * bb.height()).abs() <= 1e-3 * bb.width() * bb.height() {
                let dx = x - bb.min.x;
                let dy = y - bb.min.y;
                for p in parts {
                    out.push(translate_part(p, dx, dy));
                }
            }
            x += step_x;
        }
        r += 1;
        let _ = r;
        y += step_y;
    }
    out
}
