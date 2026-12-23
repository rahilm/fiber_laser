//! Onshape assembly BOM extraction, process-property filtering, and grouping by material × thickness.

use crate::client::{OnshapeResourceRef, WvmType};
use crate::materials::{label_thickness_mm, normalize_material_name};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const DEFAULT_PROCESS_PROPS: [&str; 3] = ["Pre Process", "Process", "Process 2"];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MachineFilterConfig {
    pub mode: String, // "process" | "sheet"
    pub values: Vec<String>,
    pub slots: Vec<String>,
    pub include_after_other: bool,
    pub robots: u32,
    pub spares: u32,
    pub sheet_ratio: f64,
    pub max_sheet_mm: f64,
}

impl Default for MachineFilterConfig {
    fn default() -> Self {
        Self {
            mode: "sheet".to_string(),
            values: vec!["laser".to_string(), "fiber laser".to_string()],
            slots: vec!["Process".to_string(), "Process 2".to_string()],
            include_after_other: true,
            robots: 1,
            spares: 0,
            sheet_ratio: 4.0,
            max_sheet_mm: 25.0,
        }
    }
}

/// Compute quantity to cut: `bom_qty * robots + spares - already_made` (never below 0).
pub fn quantity_to_cut(bom_qty: u32, cfg: &MachineFilterConfig, already_made: u32) -> u32 {
    bom_qty
        .saturating_mul(cfg.robots.max(1))
        .saturating_add(cfg.spares)
        .saturating_sub(already_made)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BomLine {
    pub part_id: String,
    pub name: String,
    pub part_number: String,
    pub material: String,
    pub thickness_mm: f64,
    pub quantity: u32,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub processes: BTreeMap<String, String>,
    #[serde(default)]
    pub source: Option<OnshapeResourceRef>,
}

impl BomLine {
    pub fn stable_key(&self) -> String {
        if let Some(ref src) = self.source {
            src.stable_key(&self.part_id)
        } else {
            self.part_id.clone()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BomGroup {
    pub material: String,
    pub thickness_mm: f64,
    pub total_quantity: u32,
    pub lines: Vec<BomLine>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BomTable {
    pub groups: Vec<BomGroup>,
}

fn cell_text(v: Option<&Value>) -> String {
    let Some(val) = v else {
        return String::new();
    };
    match val {
        Value::Null => String::new(),
        Value::String(s) => s.trim().to_string(),
        Value::Number(n) => {
            if let Some(f) = n.as_f64()
                && f.fract() == 0.0
                && f.is_finite()
            {
                format!("{}", f as i64)
            } else {
                n.to_string()
            }
        }
        Value::Bool(b) => b.to_string(),
        Value::Object(obj) => {
            for k in ["displayName", "name", "value", "id"] {
                if let Some(s) = obj.get(k) {
                    let t = cell_text(Some(s));
                    if !t.is_empty() {
                        return t;
                    }
                }
            }
            String::new()
        }
        Value::Array(arr) => arr
            .iter()
            .map(|x| cell_text(Some(x)))
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
    }
}

fn parse_qty(v: Option<&Value>) -> u32 {
    let txt = cell_text(v).replace(',', ".");
    match txt.parse::<f64>() {
        Ok(q) if q.is_finite() && q > 0.0 => q.round_ties_even() as u32,
        _ => 0,
    }
}

fn norm_header(s: &str) -> String {
    normalize_material_name(&s.replace('_', " "))
}

/// Parse an Onshape `BTBillOfMaterialsInfo` response into flat `BomLine` entries
/// (skipping non-part sub-assemblies and standard-content library items, while preserving
/// `itemSource` coordinates, description, and process columns).
pub fn parse_bom_json(bom_json: &Value) -> Vec<BomLine> {
    parse_bom_json_with_props(bom_json, &DEFAULT_PROCESS_PROPS)
}

pub fn parse_bom_json_with_props(bom_json: &Value, process_props: &[&str]) -> Vec<BomLine> {
    let headers = match bom_json.get("headers").and_then(Value::as_array) {
        Some(a) => a,
        None => return Vec::new(),
    };
    let mut by_name: BTreeMap<String, String> = BTreeMap::new();
    for h in headers {
        let Some(hid) = h.get("id").and_then(Value::as_str) else {
            continue;
        };
        for key in ["name", "propertyName"] {
            if let Some(nm) = h.get(key).and_then(Value::as_str) {
                by_name
                    .entry(norm_header(nm))
                    .or_insert_with(|| hid.to_string());
            }
        }
    }
    let find = |aliases: &[&str]| -> Option<String> {
        aliases.iter().find_map(|a| by_name.get(*a).cloned())
    };
    let name_col = find(&["name", "part name"]);
    let pn_col = find(&["part number", "partnumber", "part no", "p/n", "pn"]);
    let qty_col = find(&["quantity", "qty"]);
    let mat_col = find(&["material"]);
    let desc_col = find(&["description"]);
    let thick_col = find(&["thickness", "sheet thickness", "thickness mm"]);
    let proc_cols: Vec<(&str, Option<String>)> = process_props
        .iter()
        .map(|&p| (p, by_name.get(&norm_header(p)).cloned()))
        .collect();

    let Some(rows) = bom_json.get("rows").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for row in rows {
        let Some(src) = row.get("itemSource").and_then(Value::as_object) else {
            continue;
        };
        let Some(part_id) = src
            .get("partId")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if src
            .get("isStandardContent")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            continue;
        }
        let vals = row.get("headerIdToValue").and_then(Value::as_object);
        let get = |col: &Option<String>| -> Option<&Value> {
            col.as_ref().and_then(|c| vals.and_then(|m| m.get(c)))
        };
        let name = {
            let t = cell_text(get(&name_col));
            if t.is_empty() {
                row.get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(part_id)
                    .to_string()
            } else {
                t
            }
        };
        let part_number = cell_text(get(&pn_col));
        let material = cell_text(get(&mat_col));
        let description = cell_text(get(&desc_col));
        let thickness_mm = cell_text(get(&thick_col))
            .replace(',', ".")
            .parse::<f64>()
            .ok()
            .filter(|v| *v > 0.0 && v.is_finite())
            .or_else(|| label_thickness_mm(&material))
            .unwrap_or(0.0);
        let quantity = if qty_col.is_some() {
            parse_qty(get(&qty_col))
        } else {
            1
        };
        let mut processes = BTreeMap::new();
        for (prop_name, col_opt) in &proc_cols {
            let val = cell_text(get(col_opt));
            if !val.is_empty() {
                processes.insert((*prop_name).to_string(), val);
            }
        }
        let did = src.get("documentId").and_then(Value::as_str).unwrap_or("");
        let eid = src.get("elementId").and_then(Value::as_str).unwrap_or("");
        let wvm_type = src
            .get("wvmType")
            .and_then(Value::as_str)
            .and_then(WvmType::parse)
            .unwrap_or(WvmType::Workspace);
        let wvm_id = src.get("wvmId").and_then(Value::as_str).unwrap_or("");
        let source = if !did.is_empty() && !eid.is_empty() {
            let mut r = OnshapeResourceRef::new(did, wvm_type, wvm_id, eid).with_part(part_id);
            if let Some(cfg) = src
                .get("fullConfiguration")
                .or_else(|| src.get("configuration"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                r = r.with_configuration(cfg);
            }
            if let Some(link) = src
                .get("linkDocumentId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                r = r.with_link_document(link);
            }
            Some(r)
        } else {
            None
        };

        out.push(BomLine {
            part_id: part_id.to_string(),
            name,
            part_number,
            material,
            thickness_mm,
            quantity,
            description,
            processes,
            source,
        });
    }
    out
}

/// Group BOM lines deterministically by `(normalized_material, thickness_mm rounded to 0.001 mm)`.
pub fn group_bom_by_material_thickness(lines: &[BomLine]) -> BomTable {
    let mut index_by_key: BTreeMap<(String, i64), usize> = BTreeMap::new();
    let mut groups: Vec<BomGroup> = Vec::new();

    for line in lines {
        let norm_mat = normalize_material_name(&line.material);
        let thick_um = (line.thickness_mm * 1000.0).round_ties_even() as i64;
        let key = (norm_mat, thick_um);
        if let Some(&idx) = index_by_key.get(&key) {
            let g = &mut groups[idx];
            g.total_quantity = g.total_quantity.saturating_add(line.quantity);
            g.lines.push(line.clone());
        } else {
            let idx = groups.len();
            index_by_key.insert(key, idx);
            groups.push(BomGroup {
                material: line.material.clone(),
                thickness_mm: line.thickness_mm,
                total_quantity: line.quantity,
                lines: vec![line.clone()],
            });
        }
    }

    BomTable { groups }
}
