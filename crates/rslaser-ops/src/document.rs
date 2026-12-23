//! Document-level geometric transforms (`translate`, `scale`, `rotate`, `mirror`, `align`, `distribute`).

use rslaser_model::{Arc, Document, Line, Point, Segment, py312_fsum};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AlignAxis {
    Left,
    Right,
    CenterX,
    Bottom,
    Top,
    CenterY,
    Center,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DistributeAxis {
    Horizontal,
    Vertical,
}

fn map_part(doc: &mut Document, idx: usize, flip: bool, mut f: impl FnMut(Point) -> Point) {
    let Some(part) = doc.parts.get_mut(idx) else {
        return;
    };
    for c in &mut part.contours {
        for s in &mut c.segments {
            *s = match *s {
                Segment::Line(l) => Segment::Line(Line::new(f(l.start), f(l.end))),
                Segment::Arc(a) => Segment::Arc(Arc::new(
                    f(a.start),
                    f(a.end),
                    f(a.center),
                    if flip { !a.ccw } else { a.ccw },
                )),
            };
        }
    }
}

pub fn translate(doc: &mut Document, indices: &[usize], dx: f64, dy: f64) {
    for &idx in indices {
        map_part(doc, idx, false, |p| p.translate(dx, dy));
    }
}

pub fn scale(doc: &mut Document, indices: &[usize], sx: f64, sy: f64, origin: Point) {
    let flip = (sx * sy) < 0.0;
    let uniform = (sx.abs() - sy.abs()).abs() <= 1e-9;
    let scale_pt = |p: Point| {
        Point::new(
            origin.x + (p.x - origin.x) * sx,
            origin.y + (p.y - origin.y) * sy,
        )
    };
    if uniform {
        let s = sx.abs();
        for &idx in indices {
            map_part(doc, idx, flip, scale_pt);
            if let Some(part) = doc.parts.get_mut(idx) {
                for mj in &mut part.craft.micro_joints {
                    mj.position *= s;
                    mj.width *= s;
                }
                if let Some(ref mut jw) = part.craft.joint_width {
                    *jw *= s;
                }
                for c in &mut part.contours {
                    if let Some(ref mut cr) = c.craft {
                        for mj in &mut cr.micro_joints {
                            mj.position *= s;
                            mj.width *= s;
                        }
                        if let Some(ref mut jw) = cr.joint_width {
                            *jw *= s;
                        }
                    }
                }
            }
        }
        return;
    }
    for &idx in indices {
        let Some(part) = doc.parts.get_mut(idx) else {
            continue;
        };
        for c in &mut part.contours {
            let mut new_segs = Vec::with_capacity(c.segments.len());
            for &seg in &c.segments {
                match seg {
                    Segment::Line(l) => {
                        new_segs.push(Segment::Line(Line::new(scale_pt(l.start), scale_pt(l.end))));
                    }
                    Segment::Arc(a) => {
                        let est_len = a.length() * sx.abs().max(sy.abs());
                        let steps = ((est_len / 0.5).ceil() as usize).clamp(8, 256);
                        let mut prev = scale_pt(a.start);
                        for k in 1..=steps {
                            let p = if k == steps {
                                scale_pt(a.end)
                            } else {
                                scale_pt(a.point_at(k as f64 / steps as f64))
                            };
                            if prev.dist_to(p) > 1e-12 {
                                new_segs.push(Segment::Line(Line::new(prev, p)));
                                prev = p;
                            }
                        }
                    }
                }
            }
            c.segments = new_segs;
        }
    }
}

pub fn rotate(doc: &mut Document, indices: &[usize], angle_deg: f64, origin: Point) {
    let a = angle_deg.to_radians();
    let (ca, sa) = (a.cos(), a.sin());
    for &idx in indices {
        map_part(doc, idx, false, |p| {
            let rx = p.x - origin.x;
            let ry = p.y - origin.y;
            Point::new(origin.x + rx * ca - ry * sa, origin.y + rx * sa + ry * ca)
        });
    }
}

pub fn mirror(doc: &mut Document, indices: &[usize], horizontal: bool, origin: Point) {
    for &idx in indices {
        if horizontal {
            map_part(doc, idx, true, |p| Point::new(2.0 * origin.x - p.x, p.y));
        } else {
            map_part(doc, idx, true, |p| Point::new(p.x, 2.0 * origin.y - p.y));
        }
    }
}

pub fn align(doc: &mut Document, indices: &[usize], axis: AlignAxis) {
    let valid: Vec<usize> = indices
        .iter()
        .copied()
        .filter(|&i| doc.parts.get(i).is_some_and(|p| !p.contours.is_empty()))
        .collect();
    if valid.len() < 2 {
        return;
    }
    let mut union = doc.parts[valid[0]].bbox();
    for &i in &valid[1..] {
        union = union.union(doc.parts[i].bbox());
    }
    let ucenter = union.center();
    for i in valid {
        let bb = doc.parts[i].bbox();
        let c = bb.center();
        let mut dx = 0.0;
        let mut dy = 0.0;
        match axis {
            AlignAxis::Left => dx = union.min_x() - bb.min_x(),
            AlignAxis::Right => dx = union.max_x() - bb.max_x(),
            AlignAxis::CenterX => dx = ucenter.x - c.x,
            AlignAxis::Bottom => dy = union.min_y() - bb.min_y(),
            AlignAxis::Top => dy = union.max_y() - bb.max_y(),
            AlignAxis::CenterY => dy = ucenter.y - c.y,
            AlignAxis::Center => {
                dx = ucenter.x - c.x;
                dy = ucenter.y - c.y;
            }
        }
        map_part(doc, i, false, |p| p.translate(dx, dy));
    }
}

pub fn distribute(doc: &mut Document, indices: &[usize], axis: DistributeAxis) {
    let mut valid: Vec<(usize, rslaser_model::BBox)> = indices
        .iter()
        .copied()
        .filter_map(|i| {
            let p = doc.parts.get(i)?;
            if p.contours.is_empty() {
                None
            } else {
                Some((i, p.bbox()))
            }
        })
        .collect();
    if valid.len() < 3 {
        return;
    }
    match axis {
        DistributeAxis::Horizontal => {
            valid.sort_by(|a, b| a.1.min_x().total_cmp(&b.1.min_x()));
            let span = valid.last().unwrap().1.max_x() - valid[0].1.min_x();
            let total_w = py312_fsum(valid.iter().map(|(_, bb)| bb.width()));
            let gap = (span - total_w) / ((valid.len() - 1) as f64);
            let mut cursor = valid[0].1.max_x() + gap;
            for &(idx, bb) in &valid[1..valid.len() - 1] {
                let dx = cursor - bb.min_x();
                map_part(doc, idx, false, |p| p.translate(dx, 0.0));
                cursor += bb.width() + gap;
            }
        }
        DistributeAxis::Vertical => {
            valid.sort_by(|a, b| a.1.min_y().total_cmp(&b.1.min_y()));
            let span = valid.last().unwrap().1.max_y() - valid[0].1.min_y();
            let total_h = py312_fsum(valid.iter().map(|(_, bb)| bb.height()));
            let gap = (span - total_h) / ((valid.len() - 1) as f64);
            let mut cursor = valid[0].1.max_y() + gap;
            for &(idx, bb) in &valid[1..valid.len() - 1] {
                let dy = cursor - bb.min_y();
                map_part(doc, idx, false, |p| p.translate(0.0, dy));
                cursor += bb.height() + gap;
            }
        }
    }
}
