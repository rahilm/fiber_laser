//! `OrderBook`: CSV/DXF order intake (UTF-8 BOM + Windows-1252, `;`/`\t`/`,` sniffing,
//! German & English headers, comma decimals, priority words, date parsing), material × thickness
//! grouping (0.01 mm rounding), disk persistence with `.bad` quarantine, and nest conversion.

use crate::parts::{NestPartSpec, RecognitionMode, document_to_nest_parts_with_mode};
use indexmap::IndexMap;
use rslaser_model::Document;
use serde::{Deserialize, Serialize};
use serde_json::json;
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

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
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
    load_error: Option<String>,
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
            load_error: None,
        }
    }

    /// Open an orders JSON file directly (quarantining corrupt JSON to `<name>.bad`).
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, OrderError> {
        let p = path.into();
        if !p.exists() {
            return Ok(Self {
                path: Some(p),
                lines: Vec::new(),
                load_error: None,
            });
        }
        let bytes = std::fs::read(&p)?;
        if bytes.is_empty() || std::str::from_utf8(&bytes).is_ok_and(|s| s.trim().is_empty()) {
            return Ok(Self {
                path: Some(p),
                lines: Vec::new(),
                load_error: None,
            });
        }
        match serde_json::from_slice::<OrderBookFile>(&bytes) {
            Ok(parsed) => Ok(Self {
                path: Some(p),
                lines: parsed.lines,
                load_error: None,
            }),
            Err(err) => {
                quarantine_bad_file(&p);
                Ok(Self {
                    path: Some(p),
                    lines: Vec::new(),
                    load_error: Some(err.to_string()),
                })
            }
        }
    }

    /// Open `<data_dir>/production/orders.json`, quarantining corrupt files to `.bad`.
    pub fn open_for_data_dir(data_dir: &Path) -> Result<Self, OrderError> {
        Self::open(data_dir.join("production").join("orders.json"))
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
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

    /// Replace any existing order lines whose `id` matches an incoming line's `id`,
    /// returning `(added, replaced)`.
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

    /// Group order lines by `(normalized_material, thickness_rounded_0.01mm)`.
    /// Inside each group, lines are stably sorted by `(due_date ascending, -priority descending)`.
    pub fn group_by_material_thickness(&self) -> IndexMap<(String, String), Vec<OrderLine>> {
        let mut groups: IndexMap<(String, String), Vec<OrderLine>> = IndexMap::new();
        for line in &self.lines {
            let mat = normalize_material(&line.material);
            let rounded = (line.thickness_mm * 100.0).round_ties_even() / 100.0;
            let thk = format!("{rounded:.2}");
            groups.entry((mat, thk)).or_default().push(line.clone());
        }
        for items in groups.values_mut() {
            items.sort_by(|a, b| {
                let da = if a.due.trim().is_empty() {
                    "9999-99-99"
                } else {
                    a.due.trim()
                };
                let db = if b.due.trim().is_empty() {
                    "9999-99-99"
                } else {
                    b.due.trim()
                };
                da.cmp(db).then_with(|| b.priority.cmp(&a.priority))
            });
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

fn quarantine_bad_file(path: &Path) {
    let mut bad = path.as_os_str().to_os_string();
    bad.push(".bad");
    let mut dest = PathBuf::from(bad);
    if dest.exists() {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let mut alt = path.as_os_str().to_os_string();
        alt.push(format!(".bad.{ts}"));
        dest = PathBuf::from(alt);
    }
    let _ = std::fs::rename(path, dest);
}

fn normalize_material(material: &str) -> String {
    material
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Exact Windows-1252 `0x80..=0x9F` decoding table (zero C++ / extra crate deps).
const CP1252_80_9F: [char; 32] = [
    '\u{20AC}', '\u{0081}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008D}', '\u{017D}', '\u{008F}',
    '\u{0090}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}', '\u{009D}', '\u{017E}', '\u{0178}',
];

fn decode_csv_bytes(bytes: &[u8]) -> String {
    let stripped = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if let Ok(s) = std::str::from_utf8(stripped) {
        return s.to_string();
    }
    let mut out = String::with_capacity(stripped.len());
    for &b in stripped {
        let ch = if (0x80..=0x9F).contains(&b) {
            CP1252_80_9F[(b - 0x80) as usize]
        } else {
            b as char
        };
        out.push(ch);
    }
    out
}

fn sniff_delimiter(text: &str) -> u8 {
    let candidates = [b';', b'\t', b','];
    let mut best_delim = b',';
    let mut best_score = 0usize;
    let sample_lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .take(20)
        .collect();
    for delim in candidates {
        let dch = delim as char;
        let mut total = 0usize;
        for line in &sample_lines {
            let mut in_quote = false;
            for ch in line.chars() {
                if ch == '"' {
                    in_quote = !in_quote;
                } else if !in_quote && ch == dch {
                    total += 1;
                }
            }
        }
        if total > best_score {
            best_score = total;
            best_delim = delim;
        }
    }
    best_delim
}

fn norm_header(h: &str) -> String {
    h.trim()
        .to_lowercase()
        .chars()
        .filter(|c| !matches!(c, ' ' | '\t' | '_' | '.' | '-' | '(' | ')' | '/'))
        .collect()
}

fn parse_number(raw: &str) -> Option<f64> {
    let mut t = raw.trim().to_lowercase().replace("mm", "");
    t.retain(|c| !c.is_whitespace());
    if t.is_empty() {
        return None;
    }
    if t.chars().filter(|&c| c == ',').count() == 1 && !t.contains('.') {
        t = t.replace(',', ".");
    }
    t.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn parse_priority(raw: &str) -> Result<i32, String> {
    let t = raw.trim().to_ascii_lowercase();
    if t.is_empty() {
        return Ok(0);
    }
    match t.as_str() {
        "low" => Ok(-1),
        "normal" | "medium" => Ok(0),
        "high" => Ok(1),
        "urgent" | "rush" => Ok(2),
        _ => {
            if let Ok(i) = t.parse::<i32>() {
                Ok(i)
            } else if let Ok(f) = t.parse::<f64>()
                && f.is_finite()
                && f.fract() == 0.0
            {
                Ok(f as i32)
            } else {
                Err(format!(
                    "invalid priority '{raw}' (expected integer or low/normal/high/urgent)"
                ))
            }
        }
    }
}

fn valid_ymd(y: i32, m: u32, d: u32) -> bool {
    if !(1900..=2200).contains(&y) || !(1..=12).contains(&m) || d == 0 {
        return false;
    }
    let leap = (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0);
    let max_d = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    d <= max_d
}

fn parse_due_date(raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Ok(String::new());
    }
    // yyyy-mm-dd
    let parts_dash: Vec<&str> = t.split('-').collect();
    if parts_dash.len() == 3
        && let (Ok(y), Ok(m), Ok(d)) = (
            parts_dash[0].parse::<i32>(),
            parts_dash[1].parse::<u32>(),
            parts_dash[2].parse::<u32>(),
        )
        && valid_ymd(y, m, d)
    {
        return Ok(format!("{y:04}-{m:02}-{d:02}"));
    }
    // dd.mm.yyyy or dd.mm.yy
    let parts_dot: Vec<&str> = t.split('.').collect();
    if parts_dot.len() == 3
        && let (Ok(d), Ok(m), Ok(y_raw)) = (
            parts_dot[0].parse::<u32>(),
            parts_dot[1].parse::<u32>(),
            parts_dot[2].parse::<i32>(),
        )
    {
        let y = if parts_dot[2].len() == 2 {
            2000 + y_raw
        } else {
            y_raw
        };
        if valid_ymd(y, m, d) {
            return Ok(format!("{y:04}-{m:02}-{d:02}"));
        }
    }
    // yyyy/mm/dd, mm/dd/yyyy, or dd/mm/yyyy
    let parts_slash: Vec<&str> = t.split('/').collect();
    if parts_slash.len() == 3
        && let (Ok(a), Ok(b), Ok(c)) = (
            parts_slash[0].parse::<i32>(),
            parts_slash[1].parse::<u32>(),
            parts_slash[2].parse::<i32>(),
        )
    {
        if parts_slash[0].len() == 4 && c > 0 && valid_ymd(a, b, c as u32) {
            return Ok(format!("{a:04}-{b:02}-{:02}", c as u32));
        }
        if parts_slash[2].len() == 4 && a > 0 {
            let (m, d) = if b > 12 {
                (a as u32, b)
            } else {
                // Prefer dd/mm/yyyy if first component > 12, otherwise mm/dd/yyyy.
                if a > 12 { (b, a as u32) } else { (a as u32, b) }
            };
            if valid_ymd(c, m, d) {
                return Ok(format!("{c:04}-{m:02}-{d:02}"));
            }
        }
    }
    // yyyymmdd
    if t.len() == 8
        && t.bytes().all(|b| b.is_ascii_digit())
        && let (Ok(y), Ok(m), Ok(d)) = (
            t[0..4].parse::<i32>(),
            t[4..6].parse::<u32>(),
            t[6..8].parse::<u32>(),
        )
        && valid_ymd(y, m, d)
    {
        return Ok(format!("{y:04}-{m:02}-{d:02}"));
    }
    Err(format!(
        "due date '{t}' is not a valid date (use yyyy-mm-dd, dd.mm.yyyy, or mm/dd/yyyy)"
    ))
}

/// Alias matching requested `parse_parts_csv_bytes` naming.
pub fn parse_parts_csv_bytes(bytes: &[u8]) -> Result<CsvParseResult, OrderError> {
    parse_parts_csv(bytes)
}

pub fn parse_parts_csv(bytes: &[u8]) -> Result<CsvParseResult, OrderError> {
    if bytes.len() > MAX_CSV_BYTES {
        return Err(OrderError::Csv(format!(
            "CSV exceeds maximum size of {MAX_CSV_BYTES} bytes"
        )));
    }
    let text = decode_csv_bytes(bytes);
    let delim = sniff_delimiter(&text);

    // Strip blank lines and leading `#` comment lines while preserving 1-based original line numbers.
    let mut filtered_lines: Vec<(usize, &str)> = Vec::new();
    for (idx, raw) in text.lines().enumerate() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        filtered_lines.push((idx + 1, raw));
    }
    if filtered_lines.is_empty() {
        return Ok(CsvParseResult::default());
    }
    let joined: String = filtered_lines
        .iter()
        .map(|(_, l)| *l)
        .collect::<Vec<_>>()
        .join("\n");

    let mut reader = csv::ReaderBuilder::new()
        .delimiter(delim)
        .has_headers(true)
        .flexible(true)
        .trim(csv::Trim::All)
        .from_reader(joined.as_bytes());

    let headers: Vec<String> = reader
        .headers()
        .map_err(|e| OrderError::Csv(e.to_string()))?
        .iter()
        .map(norm_header)
        .collect();

    let col = |names: &[&str], prefix: Option<&str>| -> Option<usize> {
        headers
            .iter()
            .position(|h| names.contains(&h.as_str()) || prefix.is_some_and(|p| h.starts_with(p)))
    };
    let c_file = col(
        &[
            "file", "path", "filename", "drawing", "dxf", "partfile", "part", "datei",
        ],
        None,
    );
    let c_qty = col(
        &[
            "quantity", "qty", "count", "pcs", "pieces", "amount", "menge", "anzahl", "stk",
        ],
        None,
    );
    let c_mat = col(&["material", "mat", "werkstoff"], None);
    let c_thk = col(
        &[
            "thickness",
            "thk",
            "thicknessmm",
            "thick",
            "t",
            "staerke",
            "stärke",
            "dicke",
        ],
        Some("thickness"),
    );
    let c_cust = col(&["customer", "client", "kunde"], None);
    let c_order = col(
        &[
            "order",
            "orderref",
            "ref",
            "reference",
            "orderno",
            "ordernumber",
            "po",
            "job",
            "auftrag",
            "artikelnummer",
        ],
        None,
    );
    let c_due = col(
        &["due", "duedate", "deadline", "date", "delivery", "termin"],
        None,
    );
    let c_prio = col(&["priority", "prio"], None);
    let c_part = col(
        &[
            "partnumber",
            "pn",
            "partno",
            "pno",
            "articlenumber",
            "sachnummer",
            "sku",
        ],
        None,
    );
    let c_notes = col(&["notes", "note", "comment", "remarks"], None);
    let c_recog = col(&["recognition", "mode", "partmode", "grouping"], None);

    let mut result = CsvParseResult::default();
    for (idx, rec_res) in reader.records().enumerate() {
        let line_number = filtered_lines
            .get(idx + 1)
            .map(|(ln, _)| *ln)
            .unwrap_or(idx + 2);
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
        let quantity = if qty_str.is_empty() {
            1
        } else {
            match parse_number(qty_str) {
                Some(q) if q >= 1.0 && q.fract() == 0.0 && q <= 100_000.0 => q as u32,
                _ => {
                    result.errors.push(CsvRowError {
                        line_number,
                        reason: format!("invalid quantity '{qty_str}'"),
                    });
                    continue;
                }
            }
        };
        let thk_str = get(c_thk);
        let thickness_mm = match parse_number(thk_str) {
            Some(t) if t > 0.0 && t <= 100.0 => t,
            _ => {
                result.errors.push(CsvRowError {
                    line_number,
                    reason: format!("invalid thickness '{thk_str}'"),
                });
                continue;
            }
        };
        let due = match parse_due_date(get(c_due)) {
            Ok(d) => d,
            Err(reason) => {
                result.errors.push(CsvRowError {
                    line_number,
                    reason,
                });
                continue;
            }
        };
        let priority = match parse_priority(get(c_prio)) {
            Ok(p) => p,
            Err(reason) => {
                result.errors.push(CsvRowError {
                    line_number,
                    reason,
                });
                continue;
            }
        };
        let material = get(c_mat).split_whitespace().collect::<Vec<_>>().join(" ");
        result.lines.push(OrderLine {
            id: Uuid::new_v4().to_string(),
            file,
            quantity,
            material,
            thickness_mm,
            customer: get(c_cust).to_string(),
            order_ref: get(c_order).to_string(),
            due,
            priority,
            part_number: get(c_part).to_string(),
            notes: get(c_notes).to_string(),
            recognition: get(c_recog).to_ascii_lowercase(),
        });
    }
    Ok(result)
}

pub fn template_csv() -> &'static str {
    "file,quantity,material,thickness,customer,order,due,priority,notes,recognition\n"
}

fn parse_recognition_mode(raw: &str) -> RecognitionMode {
    match raw.trim().to_ascii_lowercase().as_str() {
        "layer" => RecognitionMode::Layer,
        "block" => RecognitionMode::Block,
        "file" => RecognitionMode::File,
        _ => RecognitionMode::Nested,
    }
}

/// Convert open order lines into [`NestPartSpec`] values using `loader` to read drawings,
/// attaching `order` / `order_ref` metadata on both each `NestPartSpec` and inner `Part.extra["order"]`.
pub fn nest_parts_for_orders(
    lines: &[OrderLine],
    loader: impl Fn(&Path) -> Result<Document, String>,
) -> (Vec<NestPartSpec>, Vec<String>) {
    let mut specs = Vec::new();
    let mut problems = Vec::new();
    let mut next_id = 1usize;

    for line in lines {
        let p = Path::new(&line.file);
        let doc = match loader(p) {
            Ok(d) => d,
            Err(err) => {
                problems.push(format!("{}: {err}", line.file));
                continue;
            }
        };
        let mode = parse_recognition_mode(&line.recognition);
        let mut line_specs = document_to_nest_parts_with_mode(&doc, mode, None);
        if line_specs.is_empty() {
            problems.push(format!("{}: no parts found in drawing", line.file));
            continue;
        }
        let stem = p
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(&line.file)
            .to_string();
        let order_meta = json!({
            "line": line.id,
            "order": line.order_ref,
            "order_ref": line.order_ref,
            "customer": line.customer,
            "due": line.due,
            "file": p.file_name().and_then(|s| s.to_str()).unwrap_or(&line.file),
            "material": line.material,
            "thickness_mm": line.thickness_mm,
            "part_number": line.part_number,
        });
        for sp in &mut line_specs {
            sp.id = next_id;
            next_id += 1;
            if sp.name.starts_with("Part ") {
                sp.name = stem.clone();
            }
            sp.quantity = line.quantity.max(1) as usize;
            sp.priority = line.priority;
            sp.extra.insert("order".to_string(), order_meta.clone());
            for inner_part in &mut sp.parts {
                inner_part
                    .extra
                    .insert("order".to_string(), order_meta.clone());
            }
        }
        specs.extend(line_specs);
    }
    (specs, problems)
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

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn parses_german_semicolon_bom_cp1252_dates_and_priority_words() {
        let mut bom_utf8 = vec![0xEF, 0xBB, 0xBF];
        bom_utf8.extend_from_slice(
            "# comment line\n\
Datei;Menge;Werkstoff;Stärke;Kunde;Auftrag;Termin;Prio\n\
bracket.dxf;10;SS304;3,0;Firma A;AUF-1;31.12.2026;urgent\n\
flange.dxf;4;Al5052;2.0;Firma B;AUF-2;11/15/2026;high\n\
plate.dxf;2;S235;1,5;Firma C;AUF-3;2026-10-01;low\n"
                .as_bytes(),
        );
        let parsed = parse_parts_csv_bytes(&bom_utf8).unwrap();
        assert!(parsed.errors.is_empty(), "{:?}", parsed.errors);
        assert_eq!(parsed.lines.len(), 3);
        assert_eq!(parsed.lines[0].due, "2026-12-31");
        assert_eq!(parsed.lines[0].priority, 2);
        assert_eq!(parsed.lines[1].due, "2026-11-15");
        assert_eq!(parsed.lines[1].priority, 1);
        assert_eq!(parsed.lines[2].priority, -1);

        // Windows-1252 header ("St\xe4rke") and comma decimals.
        let cp1252: Vec<u8> =
            b"Datei;Menge;Werkstoff;St\xe4rke;Termin;Prio\npart.dxf;3;S235;4,0;05.03.2027;normal\n"
                .to_vec();
        let parsed_cp = parse_parts_csv_bytes(&cp1252).unwrap();
        assert!(parsed_cp.errors.is_empty(), "{:?}", parsed_cp.errors);
        assert_eq!(parsed_cp.lines[0].thickness_mm, 4.0);
        assert_eq!(parsed_cp.lines[0].due, "2027-03-05");
    }

    #[test]
    fn order_book_persists_and_quarantines_corrupt_file() {
        let dir = tempdir().unwrap();
        {
            let mut book = OrderBook::open_for_data_dir(dir.path()).unwrap();
            book.add(OrderLine {
                id: "o1".into(),
                file: "a.dxf".into(),
                quantity: 5,
                material: "SS304".into(),
                thickness_mm: 3.004,
                customer: "A".into(),
                order_ref: "R1".into(),
                due: "2026-12-01".into(),
                priority: 1,
                part_number: String::new(),
                notes: String::new(),
                recognition: String::new(),
            });
            book.add(OrderLine {
                id: "o2".into(),
                file: "b.dxf".into(),
                quantity: 2,
                material: "ss304".into(),
                thickness_mm: 2.996,
                customer: "B".into(),
                order_ref: "R2".into(),
                due: "2026-12-01".into(),
                priority: 2,
                part_number: String::new(),
                notes: String::new(),
                recognition: String::new(),
            });
            let groups = book.group_by_material_thickness();
            assert_eq!(groups.len(), 1);
            assert_eq!(groups[0][0].id, "o2"); // higher priority first on equal due date
            book.save().unwrap();
        }
        let reloaded = OrderBook::open_for_data_dir(dir.path()).unwrap();
        assert_eq!(reloaded.lines().len(), 2);

        std::fs::write(reloaded.path().unwrap(), b"{corrupt").unwrap();
        let quarantined = OrderBook::open_for_data_dir(dir.path()).unwrap();
        assert!(quarantined.load_error().is_some());
        assert!(dir.path().join("production/orders.json.bad").exists());
    }
}
