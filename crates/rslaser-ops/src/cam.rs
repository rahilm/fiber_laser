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
    let flat: Vec<_> = doc
        .parts
        .iter()
        .flat_map(|p| p.contours.iter().cloned())
        .collect();
    if flat.is_empty() {
        return 0;
    }
    let mut created = 0usize;
    if let Some(cp) = circle_params {
        let (paths, _used) = circle_fly(&flat, cp);
        if !paths.is_empty() {
            created += paths.len();
            let layer = doc.parts.first().map_or(1, |p| p.craft.layer);
            let mut craft = rslaser_model::Craft::default();
            craft.layer = layer;
            let contours = paths.into_iter().map(|sp| sp.contour).collect();
            doc.parts.push(Part::new("circle_fly", contours, craft));
        }
    }
    if let Some(lp) = line_params {
        let (paths, _used) = line_fly(&flat, lp);
        if !paths.is_empty() {
            created += paths.len();
            let layer = doc.parts.first().map_or(1, |p| p.craft.layer);
            let mut craft = rslaser_model::Craft::default();
            craft.layer = layer;
            let contours = paths.into_iter().map(|sp| sp.contour).collect();
            doc.parts.push(Part::new("line_fly", contours, craft));
        }
    }
    created
}
