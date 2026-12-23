//! Part-in-part recognition (`PartSet`) grouping outers with contained holes and nested islands.

use indexmap::IndexMap;
use rslaser_geom::{contour_bbox, contour_contains_contour, signed_area};
use rslaser_model::{Contour, Document};
use serde::{Deserialize, Serialize};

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

fn contour_area(c: &Contour) -> f64 {
    signed_area(c, 0.05).abs()
}

pub fn recognize_parts(doc: &Document, mode: RecognitionMode) -> Vec<PartSet> {
    let mut flat: Vec<(usize, &Contour, f64, i32, &str, String)> = Vec::new();
    for part in &doc.parts {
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
        for c in &part.contours {
            if c.segments.is_empty() {
                continue;
            }
            let layer = c.craft.as_ref().map_or(part.craft.layer, |cr| cr.layer);
            let idx = flat.len();
            flat.push((idx, c, contour_area(c), layer, block, file.clone()));
        }
    }

    if flat.is_empty() {
        return Vec::new();
    }

    match mode {
        RecognitionMode::Layer => {
            let mut groups: IndexMap<i32, (Vec<usize>, f64)> = IndexMap::new();
            for (idx, _, area, layer, _, _) in flat {
                let entry = groups.entry(layer).or_insert_with(|| (Vec::new(), 0.0));
                entry.0.push(idx);
                entry.1 += area;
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
            for (idx, _, area, _, block, _) in flat {
                let key = if block.is_empty() {
                    "block_default".to_string()
                } else {
                    block.to_string()
                };
                let entry = groups.entry(key).or_insert_with(|| (Vec::new(), 0.0));
                entry.0.push(idx);
                entry.1 += area;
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
            for (idx, _, area, _, _, file) in flat {
                let key = if file.is_empty() {
                    "file_default".to_string()
                } else {
                    file
                };
                let entry = groups.entry(key).or_insert_with(|| (Vec::new(), 0.0));
                entry.0.push(idx);
                entry.1 += area;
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
                .map(|(_, c, _, _, _, _)| contour_bbox(c))
                .collect();
            let areas: Vec<f64> = flat.iter().map(|(_, _, a, _, _, _)| *a).collect();
            let mut parent: Vec<Option<usize>> = vec![None; n];

            // Smallest enclosing closed contour is the immediate parent.
            for i in 0..n {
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
