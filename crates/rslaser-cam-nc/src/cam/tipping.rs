//! Slat-bed tipping stability model predicting cut-part tilt risk.

use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::float::single::SingleFloatOverlay;
use rslaser_geom::{point_in_polygon, polyline};
use rslaser_model::{BBox, Contour, Point, py312_fsum};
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TippingRisk {
    pub will_tip: bool,
    pub support_contacts: usize,
    pub centroid: Point,
    pub overhang_mm: f64,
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

    let k0 = ((bb.min.x - bed.offset_mm - bed.thickness_mm) / pitch).floor() as i64;
    let k1 = ((bb.max.x - bed.offset_mm + bed.thickness_mm) / pitch).ceil() as i64;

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
