//! Craft attribute mutations (`assign_layer`, `apply_leads`, `apply_kerf`, `apply_microjoints`,
//! `reverse_contour`).

use rslaser_cam_nc::cam::microjoint::auto_joints;
use rslaser_model::{Document, LeadParams, MicroJoint};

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
