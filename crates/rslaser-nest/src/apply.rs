//! Apply a [`NestResult`] back into a drawable [`Document`].

use crate::model::{NestJob, NestResult, Placement, SheetLayout};
use crate::shapes::{shapes_bbox, sheet_io_shapes, transform_part};
use rslaser_model::{Document, Part};
use std::collections::BTreeMap;

/// Transform every part in a single [`SheetLayout`], shifted by `(dx, dy)`.
pub fn layout_parts(job: &NestJob, layout: &SheetLayout, offset: (f64, f64)) -> Vec<Part> {
    let parts_by_id: BTreeMap<usize, &_> = job.parts.iter().map(|p| (p.id, p)).collect();
    let mut out = Vec::new();
    for pl in &layout.placements {
        let Some(np) = parts_by_id.get(&pl.part_id) else {
            continue;
        };
        for src in &np.parts {
            let mut q = transform_part(src, pl);
            if offset != (0.0, 0.0) {
                let shift = Placement {
                    part_id: pl.part_id,
                    x: offset.0,
                    y: offset.1,
                    angle_deg: 0.0,
                    mirrored: false,
                };
                q = transform_part(&q, &shift);
            }
            q.name = np.name.clone();
            out.push(q);
        }
    }
    out
}

/// Lay all sheet layouts from `result` side by side along +X (`gap = 50.0` mm) into a [`Document`].
pub fn apply_nest_result(job: &NestJob, result: &NestResult) -> Document {
    let sheets_by_id: BTreeMap<usize, &_> = job.sheets.iter().map(|s| (s.id, s)).collect();
    let mut doc = Document::default();
    let gap = 50.0;
    let mut dx = 0.0;
    for lay in &result.layouts {
        let placed = layout_parts(job, lay, (dx, 0.0));
        doc.parts.extend(placed);
        if let Some(sh) = sheets_by_id.get(&lay.sheet_id) {
            let (full, _) = sheet_io_shapes(sh, 0.0, 0.05);
            let width = shapes_bbox(&full)
                .map(|b| (b[2] - b[0]).max(0.0))
                .unwrap_or(sh.width.max(0.0));
            dx += width + gap;
        } else {
            dx += gap;
        }
    }
    doc.extra.shift_remove("order");
    doc
}
