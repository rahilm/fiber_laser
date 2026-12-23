//! CAM operation orchestrators (`run_cleanup`, `apply_sort`, `apply_array`, `apply_common_edge`,
//! `apply_flycut`).

use rslaser_cam_nc::cam::array::{ArrayParams, array_parts};
use rslaser_cam_nc::cam::cleanup::{CleanupParams, CleanupReport, cleanup_document};
use rslaser_cam_nc::cam::commonedge::{CommonEdgeParams, merge_common_edges};
use rslaser_cam_nc::cam::flycut::{CircleFlyParams, LineFlyParams, circle_fly, line_fly};
use rslaser_cam_nc::cam::ordering::order_contours;
use rslaser_model::{Document, Part};

pub fn run_cleanup(doc: &mut Document, params: &CleanupParams) -> CleanupReport {
    cleanup_document(doc, params)
}

pub fn apply_sort(doc: &mut Document, mode: i32, small_first: bool) -> Vec<(usize, usize)> {
    let order = order_contours(doc, mode, small_first);
    let _ = rslaser_cam_nc::cam::manual::apply_manual_order(doc, &order);
    order
}

/// Append the new grid copies (excluding cell `(0, 0)`, which stays as the original).
pub fn apply_array(doc: &mut Document, indices: &[usize], params: &ArrayParams) -> usize {
    let selected: Vec<Part> = indices
        .iter()
        .filter_map(|&i| doc.parts.get(i).cloned())
        .collect();
    if selected.is_empty() || params.rows == 0 || params.cols == 0 {
        return 0;
    }
    let all = array_parts(&selected, params);
    let orig_count = selected.len();
    if all.len() <= orig_count {
        return 0;
    }
    let added: Vec<Part> = all.into_iter().skip(orig_count).collect();
    let count = added.len();
    doc.parts.extend(added);
    doc.extra.shift_remove("order");
    count
}

pub fn apply_common_edge(doc: &mut Document, params: &CommonEdgeParams) -> usize {
    merge_common_edges(doc, params)
}

pub fn apply_flycut(
    doc: &mut Document,
    circle_params: Option<&CircleFlyParams>,
    line_params: Option<&LineFlyParams>,
) -> usize {
    let owners: Vec<(usize, usize)> = doc
        .parts
        .iter()
        .enumerate()
        .flat_map(|(pi, p)| (0..p.contours.len()).map(move |ci| (pi, ci)))
        .collect();
    let flat: Vec<_> = doc
        .parts
        .iter()
        .flat_map(|p| p.contours.iter().cloned())
        .collect();
    if flat.is_empty() {
        return 0;
    }
    let mut created = 0usize;
    let mut used_flat = vec![false; flat.len()];
    let mut new_parts = Vec::new();
    let default_layer = doc.parts.first().map_or(1, |p| p.craft.layer);
    if let Some(cp) = circle_params {
        let (paths, used) = circle_fly(&flat, cp);
        if !paths.is_empty() {
            for idx in used {
                if let Some(slot) = used_flat.get_mut(idx) {
                    *slot = true;
                }
            }
            created += paths.len();
            let mut craft = rslaser_model::Craft::default();
            craft.layer = default_layer;
            let contours = paths.into_iter().map(|sp| sp.contour).collect();
            new_parts.push(Part::new("circle_fly", contours, craft));
        }
    }
    if let Some(lp) = line_params {
        let avail_idx: Vec<usize> = used_flat
            .iter()
            .enumerate()
            .filter_map(|(i, &u)| (!u).then_some(i))
            .collect();
        let avail: Vec<_> = avail_idx.iter().map(|&i| flat[i].clone()).collect();
        let (paths, used) = line_fly(&avail, lp);
        if !paths.is_empty() {
            for idx in used {
                if let Some(&orig) = avail_idx.get(idx) {
                    used_flat[orig] = true;
                }
            }
            created += paths.len();
            let mut craft = rslaser_model::Craft::default();
            craft.layer = default_layer;
            let contours = paths.into_iter().map(|sp| sp.contour).collect();
            new_parts.push(Part::new("line_fly", contours, craft));
        }
    }
    if created > 0 {
        let mut remove_per_part: Vec<Vec<bool>> = doc
            .parts
            .iter()
            .map(|p| vec![false; p.contours.len()])
            .collect();
        for (fi, &is_used) in used_flat.iter().enumerate() {
            if is_used {
                let (pi, ci) = owners[fi];
                remove_per_part[pi][ci] = true;
            }
        }
        let mut kept_parts = Vec::with_capacity(doc.parts.len() + new_parts.len());
        for (pi, mut part) in doc.parts.drain(..).enumerate() {
            let flags = &remove_per_part[pi];
            let mut ci = 0usize;
            part.contours.retain(|_| {
                let keep = !flags[ci];
                ci += 1;
                keep
            });
            if !part.contours.is_empty() || part.raster.is_some() {
                kept_parts.push(part);
            }
        }
        kept_parts.extend(new_parts);
        doc.parts = kept_parts;
        doc.extra.shift_remove("order");
    }
    created
}
