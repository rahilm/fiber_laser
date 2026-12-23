//! Part-in-part recognition (`PartSet`) grouping outers with contained holes and nested islands,
//! plus nest-input conversion helpers (`NestPartSpec`, `document_to_nest_parts`).

use indexmap::IndexMap;
use rslaser_geom::{contour_bbox, contour_contains_contour, signed_area};
use rslaser_model::{Contour, Craft, Document, Part};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecognitionMode {
    #[default]
    Nested,
    Layer,
    Block,
    File,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PartSet {
    pub id: String,
    pub outer_contour_indices: Vec<usize>,
    pub hole_contour_indices: Vec<usize>,
    pub child_part_ids: Vec<String>,
    pub area_mm2: f64,
}

/// Pure-Rust nest-part transfer specification mirroring `rslaser_nest::NestPart`
/// without creating a crate cycle or requiring `Cargo.toml` edits.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NestPartSpec {
    pub id: usize,
    pub name: String,
    pub parts: Vec<Part>,
    pub quantity: usize,
    pub allow_mirror: bool,
    pub rotations_deg: Vec<f64>,
    pub allow_in_hole: bool,
    pub priority: i32,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub extra: IndexMap<String, Value>,
}

fn contour_area(c: &Contour) -> f64 {
    if !c.closed {
        return 0.0;
    }
    signed_area(c, 0.05).abs()
}

fn flatten_doc<'a>(
    doc: &'a Document,
    only_selected: Option<&[u64]>,
) -> Vec<(usize, &'a Contour, f64, i32, &'a str, String, Craft)> {
    let mut flat = Vec::new();
    for part in &doc.parts {
        if let Some(sel) = only_selected
            && !sel.contains(&part.uid)
        {
            continue;
        }
        let block = part
            .extra
            .get("block")
            .and_then(|v| v.as_str())
            .unwrap_or(&part.name);
        let file = part
            .extra
            .get("file")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let part_layer = part.layer.unwrap_or(part.craft.layer);
        for c in &part.contours {
            if c.segments.is_empty() {
                continue;
            }
            let layer = c.craft.as_ref().map_or(part_layer, |cr| cr.layer);
            let idx = flat.len();
            flat.push((
                idx,
                c,
                contour_area(c),
                layer,
                block,
                file.clone(),
                part.craft.clone(),
            ));
        }
    }
    flat
}

pub fn recognize_parts(doc: &Document, mode: RecognitionMode) -> Vec<PartSet> {
    let flat = flatten_doc(doc, None);
    recognize_flat(&flat, mode)
}

fn recognize_flat(
    flat: &[(usize, &Contour, f64, i32, &str, String, Craft)],
    mode: RecognitionMode,
) -> Vec<PartSet> {
    if flat.is_empty() {
        return Vec::new();
    }

    match mode {
        RecognitionMode::Layer => {
            let mut groups: IndexMap<i32, (Vec<usize>, f64)> = IndexMap::new();
            for (idx, _, area, layer, _, _, _) in flat {
                let entry = groups.entry(*layer).or_insert_with(|| (Vec::new(), 0.0));
                entry.0.push(*idx);
                entry.1 += *area;
            }
            groups
                .into_iter()
                .map(|(layer, (indices, area))| PartSet {
                    id: format!("layer_{layer}"),
                    outer_contour_indices: indices,
                    hole_contour_indices: Vec::new(),
                    child_part_ids: Vec::new(),
                    area_mm2: area,
                })
                .collect()
        }
        RecognitionMode::Block => {
            let mut groups: IndexMap<String, (Vec<usize>, f64)> = IndexMap::new();
            for (idx, _, area, _, block, _, _) in flat {
                let key = if block.is_empty() {
                    "block_default".to_string()
                } else {
                    (*block).to_string()
                };
                let entry = groups.entry(key).or_insert_with(|| (Vec::new(), 0.0));
                entry.0.push(*idx);
                entry.1 += *area;
            }
            groups
                .into_iter()
                .map(|(block, (indices, area))| PartSet {
                    id: format!("block_{block}"),
                    outer_contour_indices: indices,
                    hole_contour_indices: Vec::new(),
                    child_part_ids: Vec::new(),
                    area_mm2: area,
                })
                .collect()
        }
        RecognitionMode::File => {
            let mut groups: IndexMap<String, (Vec<usize>, f64)> = IndexMap::new();
            for (idx, _, area, _, _, file, _) in flat {
                let key = if file.is_empty() {
                    "file_default".to_string()
                } else {
                    file.clone()
                };
                let entry = groups.entry(key).or_insert_with(|| (Vec::new(), 0.0));
                entry.0.push(*idx);
                entry.1 += *area;
            }
            groups
                .into_iter()
                .map(|(file, (indices, area))| PartSet {
                    id: format!("file_{file}"),
                    outer_contour_indices: indices,
                    hole_contour_indices: Vec::new(),
                    child_part_ids: Vec::new(),
                    area_mm2: area,
                })
                .collect()
        }
        RecognitionMode::Nested => {
            let n = flat.len();
            let bboxes: Vec<_> = flat
                .iter()
                .map(|(_, c, _, _, _, _, _)| contour_bbox(c))
                .collect();
            let areas: Vec<f64> = flat.iter().map(|(_, _, a, _, _, _, _)| *a).collect();
            let mut parent: Vec<Option<usize>> = vec![None; n];

            // Smallest enclosing closed contour is the immediate parent.
            for i in 0..n {
                if !flat[i].1.closed {
                    continue;
                }
                let mut best_parent: Option<usize> = None;
                let mut best_area = f64::INFINITY;
                for j in 0..n {
                    if i == j || !flat[j].1.closed || areas[j] <= areas[i] + 1e-9 {
                        continue;
                    }
                    let bi = bboxes[i];
                    let bj = bboxes[j];
                    if bj.min_x() > bi.min_x() + 1e-6
                        || bj.max_x() < bi.max_x() - 1e-6
                        || bj.min_y() > bi.min_y() + 1e-6
                        || bj.max_y() < bi.max_y() - 1e-6
                    {
                        continue;
                    }
                    if contour_contains_contour(flat[j].1, flat[i].1, 0.05) && areas[j] < best_area
                    {
                        best_area = areas[j];
                        best_parent = Some(j);
                    }
                }
                parent[i] = best_parent;
            }

            let mut depth = vec![0usize; n];
            for i in 0..n {
                let mut d = 0usize;
                let mut cur = parent[i];
                let mut guard = 0usize;
                while let Some(p) = cur {
                    d += 1;
                    cur = parent[p];
                    guard += 1;
                    if guard > n {
                        break;
                    }
                }
                depth[i] = d;
            }

            // Build a PartSet for every even-depth contour (outer boundaries & islands).
            let mut children: Vec<Vec<usize>> = vec![Vec::new(); n];
            for (i, &p) in parent.iter().enumerate() {
                if let Some(p_idx) = p {
                    children[p_idx].push(i);
                }
            }

            let mut out = Vec::new();
            for i in 0..n {
                if (depth[i] & 1) != 0 {
                    continue;
                }
                let mut holes = Vec::new();
                let mut child_part_ids = Vec::new();
                let mut net_area = areas[i];
                for &h in &children[i] {
                    if !flat[h].1.closed {
                        // Never classify open etch/mark lines inside a closed outer as negative-area holes.
                        continue;
                    }
                    holes.push(h);
                    net_area -= areas[h];
                    for &island in &children[h] {
                        if (depth[island] & 1) == 0 {
                            child_part_ids.push(format!("part_{island}"));
                        }
                    }
                }
                out.push(PartSet {
                    id: format!("part_{i}"),
                    outer_contour_indices: vec![i],
                    hole_contour_indices: holes,
                    child_part_ids,
                    area_mm2: net_area.max(0.0),
                });
            }
            out
        }
    }
}

pub fn group_part_in_part(doc: &Document) -> Vec<PartSet> {
    recognize_parts(doc, RecognitionMode::Nested)
}

/// Group recognized [`PartSet`]s into model [`Part`]s where each `Part` owns its outer
/// contour(s) followed by its interior hole contours (e.g. a gear ring becomes 1 `Part`
/// containing 2 contours).
pub fn group_parts_into_model_parts(doc: &Document, mode: RecognitionMode) -> Vec<Part> {
    group_parts_filtered(doc, mode, None)
}

fn group_parts_filtered(
    doc: &Document,
    mode: RecognitionMode,
    only_selected: Option<&[u64]>,
) -> Vec<Part> {
    let flat = flatten_doc(doc, only_selected);
    let sets = recognize_flat(&flat, mode);
    let mut parts = Vec::with_capacity(sets.len());
    for (idx, ps) in sets.into_iter().enumerate() {
        let mut contours =
            Vec::with_capacity(ps.outer_contour_indices.len() + ps.hole_contour_indices.len());
        let first_idx = ps
            .outer_contour_indices
            .first()
            .copied()
            .or_else(|| ps.hole_contour_indices.first().copied())
            .unwrap_or(0);
        let (_, _, _, layer, block, _, craft) = &flat[first_idx];
        for ci in &ps.outer_contour_indices {
            contours.push(flat[*ci].1.clone());
        }
        for hi in &ps.hole_contour_indices {
            contours.push(flat[*hi].1.clone());
        }
        let name = if !block.is_empty() && sets_name_from_block(mode) {
            (*block).to_string()
        } else {
            format!("Part {}", idx + 1)
        };
        let mut part = Part::new(name, contours, craft.clone());
        part.layer = Some(*layer);
        parts.push(part);
    }
    parts
}

fn sets_name_from_block(mode: RecognitionMode) -> bool {
    matches!(mode, RecognitionMode::Nested | RecognitionMode::Block)
}

/// Convert recognized parts in `doc` (optionally filtered to `only_selected` part UIDs)
/// into [`NestPartSpec`] values ready to map 1:1 into `rslaser_nest::NestPart`.
pub fn document_to_nest_parts(doc: &Document, only_selected: Option<&[u64]>) -> Vec<NestPartSpec> {
    document_to_nest_parts_with_mode(doc, RecognitionMode::Nested, only_selected)
}

/// Convert `doc` into [`NestPartSpec`] values using an explicit [`RecognitionMode`].
pub fn document_to_nest_parts_with_mode(
    doc: &Document,
    mode: RecognitionMode,
    only_selected: Option<&[u64]>,
) -> Vec<NestPartSpec> {
    group_parts_filtered(doc, mode, only_selected)
        .into_iter()
        .enumerate()
        .map(|(i, part)| {
            let name = part.name.clone();
            NestPartSpec {
                id: i + 1,
                name,
                parts: vec![part],
                quantity: 1,
                allow_mirror: false,
                rotations_deg: vec![0.0, 90.0, 180.0, 270.0],
                allow_in_hole: false,
                priority: 0,
                extra: IndexMap::new(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rslaser_model::{Arc, Point, Segment};
    use std::f64::consts::PI;

    #[test]
    fn concentric_gear_ring_full_circles_group_into_one_part_with_two_contours() {
        let outer = Contour::new(
            vec![Segment::Arc(Arc::from_center_radius_angles(
                Point::new(100.0, 100.0),
                60.0,
                0.0,
                2.0 * PI,
            ))],
            true,
        );
        let bore = Contour::new(
            vec![Segment::Arc(Arc::from_center_radius_angles(
                Point::new(100.0, 100.0),
                25.0,
                0.0,
                2.0 * PI,
            ))],
            true,
        );
        let doc = Document::new(
            vec![
                Part::new("ring_outer", vec![outer], Craft::default()),
                Part::new("ring_bore", vec![bore], Craft::default()),
            ],
            IndexMap::new(),
        );
        let sets = recognize_parts(&doc, RecognitionMode::Nested);
        assert_eq!(sets.len(), 1);
        assert_eq!(sets[0].outer_contour_indices.len(), 1);
        assert_eq!(sets[0].hole_contour_indices.len(), 1);

        let nest_parts = document_to_nest_parts(&doc, None);
        assert_eq!(nest_parts.len(), 1);
        assert_eq!(nest_parts[0].parts.len(), 1);
        assert_eq!(nest_parts[0].parts[0].contours.len(), 2);
    }
}
