//! Craft attribute mutations (`assign_layer`, `apply_leads`, `apply_kerf`, `apply_microjoints`,
//! `reverse_contour`).

use rslaser_cam_nc::cam::microjoint::auto_joints;
use rslaser_geom::{point_in_polygon, polyline};
use rslaser_model::{Contour, Document, LeadParams, MicroJoint, Point, Segment};

/// Options controlling selective lead-in/lead-out assignment and small-hole lead shrinking.
#[derive(Debug, Clone, PartialEq)]
pub struct ApplyLeadsOptions {
    pub closed_only: bool,
    pub target_outers: bool,
    pub target_holes: bool,
    pub small_hole_max_mm: Option<f64>,
    pub small_hole_lead_len_mm: f64,
}

impl Default for ApplyLeadsOptions {
    fn default() -> Self {
        Self {
            closed_only: false,
            target_outers: true,
            target_holes: true,
            small_hole_max_mm: None,
            small_hole_lead_len_mm: 0.5,
        }
    }
}

struct ClosedContourInfo {
    key: (usize, usize),
    bbox: (f64, f64, f64, f64),
    area: f64,
    max_side: f64,
    probe: Point,
    poly: Vec<Point>,
}

fn contour_probe(c: &Contour) -> Point {
    match c.segments.first() {
        Some(Segment::Line(l)) => {
            Point::new((l.start.x + l.end.x) * 0.5, (l.start.y + l.end.y) * 0.5)
        }
        Some(Segment::Arc(a)) => a.point_at(0.5),
        None => Point::origin(),
    }
}

fn classify_closed_contours(
    doc: &Document,
) -> std::collections::HashMap<(usize, usize), (bool, f64)> {
    let mut infos = Vec::new();
    for (pi, part) in doc.parts.iter().enumerate() {
        for (ci, c) in part.contours.iter().enumerate() {
            if !c.closed || c.segments.is_empty() {
                continue;
            }
            let poly = polyline(c, 0.05);
            if poly.is_empty() {
                continue;
            }
            let mut min_x = poly[0].x;
            let mut min_y = poly[0].y;
            let mut max_x = poly[0].x;
            let mut max_y = poly[0].y;
            for p in &poly[1..] {
                min_x = min_x.min(p.x);
                min_y = min_y.min(p.y);
                max_x = max_x.max(p.x);
                max_y = max_y.max(p.y);
            }
            let w = (max_x - min_x).max(0.0);
            let h = (max_y - min_y).max(0.0);
            infos.push(ClosedContourInfo {
                key: (pi, ci),
                bbox: (min_x, min_y, max_x, max_y),
                area: w * h,
                max_side: w.max(h),
                probe: contour_probe(c),
                poly,
            });
        }
    }

    let mut out = std::collections::HashMap::with_capacity(infos.len());
    for (i, inner) in infos.iter().enumerate() {
        let mut enclosing = 0usize;
        for (j, outer) in infos.iter().enumerate() {
            if i == j || outer.area <= inner.area + 1e-9 {
                continue;
            }
            if inner.bbox.0 < outer.bbox.0 - 1e-6
                || inner.bbox.1 < outer.bbox.1 - 1e-6
                || inner.bbox.2 > outer.bbox.2 + 1e-6
                || inner.bbox.3 > outer.bbox.3 + 1e-6
            {
                continue;
            }
            if point_in_polygon(inner.probe, &outer.poly) {
                enclosing += 1;
            }
        }
        out.insert(inner.key, ((enclosing & 1) == 1, inner.max_side));
    }
    out
}

pub fn apply_leads_with_options(
    doc: &mut Document,
    part_indices: &[usize],
    lead_in: LeadParams,
    lead_out: LeadParams,
    opts: &ApplyLeadsOptions,
) {
    let classes = classify_closed_contours(doc);
    let shrink_len = opts.small_hole_lead_len_mm.max(0.0);

    for &idx in part_indices {
        let Some(part) = doc.parts.get_mut(idx) else {
            continue;
        };
        if part.contours.is_empty() {
            if !opts.closed_only && opts.target_outers {
                part.craft.lead_in = lead_in;
                part.craft.lead_out = lead_out;
            }
            continue;
        }

        let mut desired: Vec<Option<(LeadParams, LeadParams)>> =
            Vec::with_capacity(part.contours.len());
        let mut all_same_as_input = true;
        let mut any_skipped = false;
        let mut primary_leads: Option<(LeadParams, LeadParams)> = None;
        let mut primary_is_hole = true;

        for (ci, c) in part.contours.iter().enumerate() {
            if opts.closed_only && !c.closed {
                desired.push(None);
                all_same_as_input = false;
                any_skipped = true;
                continue;
            }
            let (is_hole, max_side) = if c.closed {
                classes.get(&(idx, ci)).copied().unwrap_or((false, 0.0))
            } else {
                (false, 0.0)
            };
            let targeted = if is_hole {
                opts.target_holes
            } else {
                opts.target_outers
            };
            if !targeted {
                desired.push(None);
                all_same_as_input = false;
                any_skipped = true;
                continue;
            }

            let mut li = lead_in;
            let mut lo = lead_out;
            if is_hole
                && let Some(max_mm) = opts.small_hole_max_mm
                && max_side < max_mm
            {
                let eff_len = li.length.min(shrink_len);
                li.length = eff_len;
                li.radius = eff_len * 0.5;
                lo = LeadParams { kind: 0, ..lo };
            }
            if li != lead_in || lo != lead_out {
                all_same_as_input = false;
            }
            if primary_leads.is_none() || (!is_hole && primary_is_hole) {
                primary_leads = Some((li, lo));
                primary_is_hole = is_hole;
            }
            desired.push(Some((li, lo)));
        }

        if part.contours.len() == 1 {
            if let Some((li, lo)) = desired[0] {
                part.craft.lead_in = li;
                part.craft.lead_out = lo;
                if let Some(ref mut cr) = part.contours[0].craft {
                    cr.lead_in = li;
                    cr.lead_out = lo;
                }
            }
        } else if all_same_as_input {
            part.craft.lead_in = lead_in;
            part.craft.lead_out = lead_out;
            for c in &mut part.contours {
                if let Some(ref mut cr) = c.craft {
                    cr.lead_in = lead_in;
                    cr.lead_out = lead_out;
                }
            }
        } else {
            let base_craft = part.craft.clone();
            for (ci, slot) in desired.into_iter().enumerate() {
                if let Some((li, lo)) = slot {
                    let cr = part.contours[ci]
                        .craft
                        .get_or_insert_with(|| base_craft.clone());
                    cr.lead_in = li;
                    cr.lead_out = lo;
                }
            }
            if !any_skipped && let Some((li, lo)) = primary_leads {
                part.craft.lead_in = li;
                part.craft.lead_out = lo;
            }
        }
    }
}

pub fn assign_layer(doc: &mut Document, indices: &[usize], layer: i32) {
    for &idx in indices {
        if let Some(part) = doc.parts.get_mut(idx) {
            part.craft.layer = layer;
            part.layer = Some(layer);
            for c in &mut part.contours {
                if let Some(ref mut cr) = c.craft {
                    cr.layer = layer;
                }
            }
        }
    }
}

pub fn apply_leads(
    doc: &mut Document,
    indices: &[usize],
    lead_in: LeadParams,
    lead_out: LeadParams,
) {
    for &idx in indices {
        if let Some(part) = doc.parts.get_mut(idx) {
            part.craft.lead_in = lead_in;
            part.craft.lead_out = lead_out;
            for c in &mut part.contours {
                if let Some(ref mut cr) = c.craft {
                    cr.lead_in = lead_in;
                    cr.lead_out = lead_out;
                }
            }
        }
    }
}

pub fn apply_kerf(doc: &mut Document, indices: &[usize], width: f64, comp_mode: i32) {
    for &idx in indices {
        if let Some(part) = doc.parts.get_mut(idx) {
            part.craft.kerf_width = width;
            part.craft.kerf_comp = comp_mode;
            for c in &mut part.contours {
                if let Some(ref mut cr) = c.craft {
                    cr.kerf_width = width;
                    cr.kerf_comp = comp_mode;
                }
            }
        }
    }
}

pub fn apply_microjoints(
    doc: &mut Document,
    indices: &[usize],
    count: Option<usize>,
    spacing: Option<f64>,
    width: f64,
) {
    for &idx in indices {
        let Some(part) = doc.parts.get_mut(idx) else {
            continue;
        };
        if part.contours.is_empty() {
            continue;
        }
        let mut best_ci = 0usize;
        let mut best_len = -1.0_f64;
        for (ci, c) in part.contours.iter().enumerate() {
            let len = c.length();
            if len > best_len {
                best_len = len;
                best_ci = ci;
            }
        }
        let js = auto_joints(&part.contours[best_ci], count, spacing, width, false);
        let mjs: Vec<MicroJoint> = js
            .into_iter()
            .map(|(pos, w)| MicroJoint::new(pos, w))
            .collect();
        part.craft.micro_joints = mjs.clone();
        part.craft.joint_width = Some(width);
        if let Some(ref mut cr) = part.contours[best_ci].craft {
            cr.micro_joints = mjs;
            cr.joint_width = Some(width);
        }
    }
}

pub fn reverse_contour(doc: &mut Document, part_index: usize, contour_index: usize) {
    if let Some(part) = doc.parts.get_mut(part_index)
        && let Some(c) = part.contours.get_mut(contour_index)
    {
        let rev = rslaser_geom::reverse_contour(c);
        c.segments = rev.segments;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rslaser_model::{Craft, Line, Part};

    fn rect_contour(x: f64, y: f64, w: f64, h: f64) -> Contour {
        Contour::new(
            vec![
                Segment::Line(Line::new(Point::new(x, y), Point::new(x + w, y))),
                Segment::Line(Line::new(Point::new(x + w, y), Point::new(x + w, y + h))),
                Segment::Line(Line::new(Point::new(x + w, y + h), Point::new(x, y + h))),
                Segment::Line(Line::new(Point::new(x, y + h), Point::new(x, y))),
            ],
            true,
        )
    }

    #[test]
    fn apply_leads_with_options_selects_and_shrinks_small_holes() {
        let small_hole = rect_contour(5.0, 5.0, 6.0, 6.0);
        let large_hole = rect_contour(30.0, 30.0, 30.0, 30.0);
        let outer = rect_contour(0.0, 0.0, 100.0, 100.0);
        let open = Contour::new(
            vec![Segment::Line(Line::new(
                Point::new(120.0, 0.0),
                Point::new(150.0, 0.0),
            ))],
            false,
        );
        // Put small hole BEFORE outer to verify part.craft still syncs to outer.
        let part = Part::new(
            "plate",
            vec![small_hole, large_hole, outer, open],
            Craft::default(),
        );
        let mut doc = Document::new(vec![part], Default::default());
        let li = LeadParams {
            kind: 3,
            angle_deg: 90.0,
            length: 4.0,
            radius: 2.0,
            at_corner: false,
        };
        let lo = LeadParams {
            kind: 1,
            angle_deg: 90.0,
            length: 2.0,
            radius: 1.0,
            at_corner: false,
        };

        // closed_only + small-hole shrink
        apply_leads_with_options(
            &mut doc,
            &[0],
            li,
            lo,
            &ApplyLeadsOptions {
                closed_only: true,
                target_outers: true,
                target_holes: true,
                small_hole_max_mm: Some(10.0),
                small_hole_lead_len_mm: 0.8,
            },
        );
        let p = &doc.parts[0];
        let sh = p.contours[0].craft.as_ref().unwrap();
        assert!((sh.lead_in.length - 0.8).abs() < 1e-9);
        assert!((sh.lead_in.radius - 0.4).abs() < 1e-9);
        assert_eq!(sh.lead_out.kind, 0);
        let lh = p.contours[1].craft.as_ref().unwrap();
        assert!((lh.lead_in.length - 4.0).abs() < 1e-9);
        assert_eq!(lh.lead_out.kind, 1);
        let oc = p.contours[2].craft.as_ref().unwrap();
        assert!((oc.lead_in.length - 4.0).abs() < 1e-9);
        // Open contour untouched.
        assert!(p.contours[3].craft.is_none());
        assert_eq!(p.craft.lead_in.kind, 0);

        // Now target holes only without shrinking on a clean doc (with separate outer/hole parts too).
        let mut doc2 = Document::new(
            vec![
                Part::new(
                    "outer_only",
                    vec![rect_contour(0.0, 0.0, 80.0, 80.0)],
                    Craft::default(),
                ),
                Part::new(
                    "small_hole_part",
                    vec![rect_contour(10.0, 10.0, 5.0, 5.0)],
                    Craft::default(),
                ),
            ],
            Default::default(),
        );
        apply_leads_with_options(
            &mut doc2,
            &[0, 1],
            li,
            lo,
            &ApplyLeadsOptions {
                closed_only: true,
                target_outers: false,
                target_holes: true,
                small_hole_max_mm: Some(10.0),
                small_hole_lead_len_mm: 0.6,
            },
        );
        assert_eq!(doc2.parts[0].craft.lead_in.kind, 0);
        assert!((doc2.parts[1].craft.lead_in.length - 0.6).abs() < 1e-9);
        assert!((doc2.parts[1].craft.lead_in.radius - 0.3).abs() < 1e-9);
        assert_eq!(doc2.parts[1].craft.lead_out.kind, 0);

        // When no contour is skipped in a multi-contour part, part.craft syncs to outer leads.
        let mut doc3 = Document::new(
            vec![Part::new(
                "multi",
                vec![
                    rect_contour(5.0, 5.0, 6.0, 6.0),
                    rect_contour(0.0, 0.0, 100.0, 100.0),
                ],
                Craft::default(),
            )],
            Default::default(),
        );
        apply_leads_with_options(
            &mut doc3,
            &[0],
            li,
            lo,
            &ApplyLeadsOptions {
                closed_only: true,
                target_outers: true,
                target_holes: true,
                small_hole_max_mm: Some(10.0),
                small_hole_lead_len_mm: 0.8,
            },
        );
        assert!((doc3.parts[0].craft.lead_in.length - 4.0).abs() < 1e-9);
        assert_eq!(doc3.parts[0].craft.lead_out.kind, 1);
        assert!(
            (doc3.parts[0].contours[0]
                .craft
                .as_ref()
                .unwrap()
                .lead_in
                .length
                - 0.8)
                .abs()
                < 1e-9
        );
    }
}
