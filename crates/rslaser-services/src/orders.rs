//! `OrderBook`: CSV/DXF order intake, material × thickness grouping, and progress tracking.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;
use thiserror::Error;
use uuid::Uuid;

pub const FORMAT: &str = "rslaser-orders/1";
pub const MAX_CSV_BYTES: usize = 5_000_000;
pub const MAX_ROWS: usize = 20_000;

#[derive(Debug, Error)]
pub enum OrderError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("csv error: {0}")]
    Csv(String),
    #[error("order line not found: {0}")]
    NotFound(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrderLine {
    pub id: String,
    pub file: String,
    pub quantity: u32,
    pub material: String,
    pub thickness_mm: f64,
    pub customer: String,
    pub order_ref: String,
    pub due: String,
    pub priority: i32,
    pub part_number: String,
    pub notes: String,
    pub recognition: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CsvRowError {
    pub line_number: usize,
    pub reason: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CsvParseResult {
    pub lines: Vec<OrderLine>,
    pub errors: Vec<CsvRowError>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderProgress {
    pub order_line_id: String,
    pub ordered_qty: u32,
    pub completed_qty: u32,
}

#[derive(Debug, Serialize, Deserialize)]
struct OrderBookFile {
    format: String,
    lines: Vec<OrderLine>,
}

#[derive(Debug, Clone)]
pub struct OrderBook {
    path: Option<PathBuf>,
    lines: Vec<OrderLine>,
}

impl Default for OrderBook {
    fn default() -> Self {
        Self::new()
    }
}

impl OrderBook {
    pub fn new() -> Self {
        Self {
            path: None,
            lines: Vec::new(),
        }
    }

    pub fn open(path: impl Into<PathBuf>) -> Result<Self, OrderError> {
        let p = path.into();
        if !p.exists() {
            return Ok(Self {
                path: Some(p),
                lines: Vec::new(),
            });
        }
        let bytes = std::fs::read(&p)?;
        let parsed: OrderBookFile = serde_json::from_slice(&bytes)?;
        Ok(Self {
            path: Some(p),
            lines: parsed.lines,
        })
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn lines(&self) -> &[OrderLine] {
        &self.lines
    }

    pub fn add(&mut self, mut line: OrderLine) -> String {
        if line.id.trim().is_empty() {
            line.id = Uuid::new_v4().to_string();
        }
        let id = line.id.clone();
        self.lines.push(line);
        id
    }

    pub fn remove(&mut self, id: &str) -> bool {
        if let Some(pos) = self.lines.iter().position(|l| l.id == id) {
            self.lines.remove(pos);
            true
        } else {
            false
        }
    }

    /// Replace any existing order lines whose `id` matches an incoming line's `id` or starts
    /// with `prefix` (when non-empty and matching an incoming ID), returning `(added, replaced)`.
    pub fn replace_by_ids(&mut self, incoming: Vec<OrderLine>) -> (usize, usize) {
        let before = self.lines.len();
        let incoming_ids: std::collections::BTreeSet<String> = incoming
            .iter()
            .filter(|l| !l.id.trim().is_empty())
            .map(|l| l.id.clone())
            .collect();
        self.lines.retain(|l| !incoming_ids.contains(&l.id));
        let replaced = before.saturating_sub(self.lines.len());
        let added = incoming.len();
        for line in incoming {
            self.add(line);
        }
        (added, replaced)
    }

    pub fn group_by_material_thickness(&self) -> IndexMap<(String, String), Vec<OrderLine>> {
        let mut groups: IndexMap<(String, String), Vec<OrderLine>> = IndexMap::new();
        for line in &self.lines {
            let mat = line.material.trim().to_ascii_lowercase();
            let thk = format!("{:.3}", line.thickness_mm);
            groups.entry((mat, thk)).or_default().push(line.clone());
        }
        groups
    }

    pub fn save(&self) -> Result<(), OrderError> {
        let Some(ref path) = self.path else {
            return Err(OrderError::Io(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "order book has no path",
            )));
        };
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)?;
        let payload = OrderBookFile {
            format: FORMAT.to_string(),
            lines: self.lines.clone(),
        };
        let bytes = serde_json::to_vec_pretty(&payload)?;
        let mut tmp = NamedTempFile::new_in(parent)?;
        tmp.write_all(&bytes)?;
        tmp.as_file().sync_all()?;
        tmp.persist(path).map_err(|e| OrderError::Io(e.error))?;
        Ok(())
    }
}

pub fn parse_parts_csv(bytes: &[u8]) -> Result<CsvParseResult, OrderError> {
    if bytes.len() > MAX_CSV_BYTES {
        return Err(OrderError::Csv(format!(
            "CSV exceeds maximum size of {MAX_CSV_BYTES} bytes"
        )));
    }
    let text = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(true)
        .flexible(true)
        .trim(csv::Trim::All)
        .from_reader(text);

    let headers: Vec<String> = reader
        .headers()
        .map_err(|e| OrderError::Csv(e.to_string()))?
        .iter()
        .map(|h| h.trim().to_ascii_lowercase())
        .collect();

    let col = |names: &[&str]| -> Option<usize> {
        headers.iter().position(|h| names.contains(&h.as_str()))
    };
    let c_file = col(&["file", "filename", "path"]);
    let c_qty = col(&["quantity", "qty", "count"]);
    let c_mat = col(&["material", "mat"]);
    let c_thk = col(&["thickness", "thickness_mm", "thk"]);
    let c_cust = col(&["customer", "client"]);
    let c_order = col(&["order", "order_ref", "po"]);
    let c_due = col(&["due", "due_date"]);
    let c_prio = col(&["priority", "prio"]);
    let c_part = col(&["part_number", "part", "sku"]);
    let c_notes = col(&["notes", "note", "comment"]);
    let c_recog = col(&["recognition", "mode"]);

    let mut result = CsvParseResult::default();
    for (idx, rec_res) in reader.records().enumerate() {
        let line_number = idx + 2; // header is line 1
        if idx >= MAX_ROWS {
            result.errors.push(CsvRowError {
                line_number,
                reason: format!("exceeded maximum row count ({MAX_ROWS})"),
            });
            break;
        }
        let rec = match rec_res {
            Ok(r) => r,
            Err(e) => {
                result.errors.push(CsvRowError {
                    line_number,
                    reason: e.to_string(),
                });
                continue;
            }
        };
        let get = |ci: Option<usize>| -> &str {
            ci.and_then(|i| rec.get(i)).map(str::trim).unwrap_or("")
        };
        let file = get(c_file).to_string();
        if file.is_empty() {
            result.errors.push(CsvRowError {
                line_number,
                reason: "missing file name".to_string(),
            });
            continue;
        }
        let qty_str = get(c_qty);
        let quantity = match qty_str.parse::<u32>() {
            Ok(q) if q > 0 => q,
            _ => {
                result.errors.push(CsvRowError {
                    line_number,
                    reason: format!("invalid quantity '{qty_str}'"),
                });
                continue;
            }
        };
        let thk_str = get(c_thk).replace(',', ".");
        let thickness_mm = match thk_str.parse::<f64>() {
            Ok(t) if t.is_finite() && t > 0.0 => t,
            _ => {
                result.errors.push(CsvRowError {
                    line_number,
                    reason: format!("invalid thickness '{thk_str}'"),
                });
                continue;
            }
        };
        let priority = get(c_prio).parse::<i32>().unwrap_or(0);
        let material = get(c_mat).to_string();
        result.lines.push(OrderLine {
            id: Uuid::new_v4().to_string(),
            file,
            quantity,
            material,
            thickness_mm,
            customer: get(c_cust).to_string(),
            order_ref: get(c_order).to_string(),
            due: get(c_due).to_string(),
            priority,
            part_number: get(c_part).to_string(),
            notes: get(c_notes).to_string(),
            recognition: get(c_recog).to_string(),
        });
    }
    Ok(result)
}

pub fn template_csv() -> &'static str {
    "file,quantity,material,thickness,customer,order,due,priority,notes,recognition\n"
}

pub fn sheet_order_refs(sheet_json: &serde_json::Value) -> Vec<OrderLine> {
    let arr = sheet_json
        .get("orders")
        .or_else(|| sheet_json.get("order_refs"))
        .and_then(|v| v.as_array());
    let Some(items) = arr else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|v| serde_json::from_value::<OrderLine>(v.clone()).ok())
        .collect()
}

pub fn order_progress(
    lines: &[OrderLine],
    completed_counts: &IndexMap<String, u32>,
) -> Vec<OrderProgress> {
    lines
        .iter()
        .map(|l| OrderProgress {
            order_line_id: l.id.clone(),
            ordered_qty: l.quantity,
            completed_qty: completed_counts.get(&l.id).copied().unwrap_or(0),
        })
        .collect()
}
