//! Apply a [`NestResult`] back into a drawable [`Document`].

use crate::model::{NestJob, NestResult, NestSheet, Placement, SheetLayout};
use crate::shapes::{shapes_bbox, sheet_io_shapes, transform_part};
use rslaser_model::{Contour, Craft, Document, Line, Part, Point, Segment};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn sheet_frame_part(sheet: &NestSheet, offset: (f64, f64)) -> Part {
    let shift = Placement {
        part_id: usize::MAX,
        x: offset.0,
        y: offset.1,
        angle_deg: 0.0,
        mirrored: false,
    };
    let mut contours = Vec::new();
    if let Some(boundary) = &sheet.boundary {
        contours.push(crate::shapes::transform_contour(boundary, &shift));
    } else {
        let x0 = offset.0;
        let y0 = offset.1;
        let x1 = x0 + sheet.width;
        let y1 = y0 + sheet.height;
        contours.push(Contour::new(
            vec![
                Segment::Line(Line::new(Point::new(x0, y0), Point::new(x1, y0))),
                Segment::Line(Line::new(Point::new(x1, y0), Point::new(x1, y1))),
                Segment::Line(Line::new(Point::new(x1, y1), Point::new(x0, y1))),
                Segment::Line(Line::new(Point::new(x0, y1), Point::new(x0, y0))),
            ],
            true,
        ));
    }
    for hole in &sheet.holes {
        contours.push(crate::shapes::transform_contour(hole, &shift));
    }
    let mut craft = Craft::default();
    craft.layer = 0;
    let mut part = Part::new(sheet.name.clone(), contours, craft);
    part.extra.insert("nest_sheet".to_string(), json!(sheet.id));
    part
}

/// Transform every part in a single [`SheetLayout`], shifted by `(dx, dy)`.
pub fn layout_parts(job: &NestJob, layout: &SheetLayout, offset: (f64, f64)) -> Vec<Part> {
    layout_parts_with_meta(job, layout, 0, offset, None)
}

fn layout_parts_with_meta(
    job: &NestJob,
    layout: &SheetLayout,
    layout_index: usize,
    offset: (f64, f64),
    part_extras: Option<&BTreeMap<usize, Value>>,
) -> Vec<Part> {
    let parts_by_id: BTreeMap<usize, &_> = job.parts.iter().map(|p| (p.id, p)).collect();
    let mut out = Vec::new();
    for (k, pl) in layout.placements.iter().enumerate() {
        let Some(np) = parts_by_id.get(&pl.part_id) else {
            continue;
        };
        let extra_meta = part_extras.and_then(|m| m.get(&pl.part_id));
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
            q.extra.insert(
                "nest".to_string(),
                json!({
                    "part_id": pl.part_id,
                    "sheet_id": layout.sheet_id,
                    "layout_index": layout_index,
                    "index": k,
                    "x": pl.x,
                    "y": pl.y,
                    "angle_deg": pl.angle_deg,
                    "mirror": pl.mirrored,
                }),
            );
            if let Some(meta) = extra_meta {
                match meta {
                    Value::Object(map) => {
                        for (mk, mv) in map {
                            q.extra.insert(mk.clone(), mv.clone());
                        }
                    }
                    Value::Array(_) => {
                        q.extra.insert("orders".to_string(), meta.clone());
                    }
                    other => {
                        q.extra.insert("order_ref".to_string(), other.clone());
                    }
                }
            }
            out.push(q);
        }
    }
    out
}

/// Apply either a single sheet layout (`layout_index = Some(idx)`, placed at `(0, 0)`) or all
/// sheet layouts side by side along `+X` (`gap = 50.0` mm) into a [`Document`].
///
/// Always resolves `layout.sheet_id` against `job.sheets` (never blindly falling back to
/// `job.sheets.first()`), attaches `part.extra["nest"]`, and merges any `part_extras` metadata
/// (such as `order_ref` / `orders`) onto each placed `Part`.
pub fn apply_nest_sheet(
    job: &NestJob,
    result: &NestResult,
    layout_index: Option<usize>,
    include_sheet_frame: bool,
    part_extras: Option<&BTreeMap<usize, Value>>,
) -> Document {
    let sheets_by_id: BTreeMap<usize, &_> = job.sheets.iter().map(|s| (s.id, s)).collect();
    let mut doc = Document::default();
    let gap = 50.0;
    let mut dx = 0.0;

    let selected: Vec<(usize, &SheetLayout)> = match layout_index {
        Some(idx) => match result.layouts.get(idx) {
            Some(lay) => vec![(idx, lay)],
            None => return doc,
        },
        None => result.layouts.iter().enumerate().collect(),
    };

    for (li, lay) in selected {
        let off = if layout_index.is_some() {
            (0.0, 0.0)
        } else {
            (dx, 0.0)
        };
        let sheet = sheets_by_id.get(&lay.sheet_id).copied();
        if include_sheet_frame && let Some(sh) = sheet {
            doc.parts.push(sheet_frame_part(sh, off));
        }
        let placed = layout_parts_with_meta(job, lay, li, off, part_extras);
        doc.parts.extend(placed);
        if layout_index.is_none() {
            if let Some(sh) = sheet {
                let (full, _) = sheet_io_shapes(sh, 0.0, 0.05);
                let width = shapes_bbox(&full)
                    .map(|b| (b[2] - b[0]).max(0.0))
                    .unwrap_or(sh.width.max(0.0));
                dx += width + gap;
            } else {
                dx += gap;
            }
        }
    }
    doc.extra.shift_remove("order");
    doc
}

/// Lay all sheet layouts from `result` side by side along +X (`gap = 50.0` mm) into a [`Document`].
pub fn apply_nest_result(job: &NestJob, result: &NestResult) -> Document {
    apply_nest_sheet(job, result, None, false, None)
}
