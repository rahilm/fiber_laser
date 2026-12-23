//! Parameter registry (`rslaser_params.json`, 1,129 entries), attribute-preserving XML codecs
//! (`HardPara.xml`, `ManuPara.xml`, `LayerPara.xml`), and `.ini` reader/writer.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::Path;
use tempfile::NamedTempFile;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ParamError {
    #[error("io error: {0}")]
    Io(String),
    #[error("json error: {0}")]
    Json(String),
    #[error("xml error: {0}")]
    Xml(String),
    #[error("ini error: {0}")]
    Ini(String),
}

/// Number of standard cutting layers (`LayerParam1..LayerParam11`).
pub const N_LAYERS: usize = 11;

/// One parameter descriptor from `assets/params/rslaser_params.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParamDef {
    pub file: String,
    pub table: String,
    pub index: usize,
    pub category: String,
    pub key: String,
    #[serde(default)]
    pub lang: String,
    #[serde(rename = "type")]
    pub type_code: i32,
    #[serde(default)]
    pub type_name: String,
    #[serde(default)]
    pub default: String,
    #[serde(default)]
    pub unit: String,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    #[serde(default)]
    pub cond: String,
    #[serde(default)]
    pub flag: i32,
    #[serde(default)]
    pub struct_offset: Option<i64>,
    /// Enum option map keyed by integer value string (`"0"`, `"1"`, ...) in declaration order.
    #[serde(default)]
    pub options: IndexMap<String, String>,
}

impl ParamDef {
    /// True when this descriptor represents an enum parameter.
    pub fn is_enum(&self) -> bool {
        self.type_code == 4 || self.type_name == "enum"
    }

    /// Look up the option label/lang key for an integer enum index.
    pub fn option_label(&self, idx: usize) -> Option<&str> {
        self.options.get(&idx.to_string()).map(String::as_str)
    }

    /// Effective validation range, widening `GP.ManuType` to `0..=7` to cover all 5 pierce stages
    /// (`{0:0, 1:0, 2:1, 3:2, 4:3, 5:0, 6:4, 7:5}`).
    pub fn effective_range(&self) -> (Option<f64>, Option<f64>) {
        if self.key == "GP.ManuType" {
            let max = self.max.map(|m| m.max(7.0)).or(Some(7.0));
            return (self.min.or(Some(0.0)), max);
        }
        (self.min, self.max)
    }
}

#[derive(Deserialize)]
struct RawParamOption {
    #[serde(default)]
    lang: String,
    #[serde(default)]
    label: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawParamOptions {
    List(Vec<RawParamOption>),
    Map(IndexMap<String, String>),
}

/// Permissive raw JSON record allowing `null` in `file` (104 entries) and other optional fields.
#[derive(Deserialize)]
struct RawParamDef {
    #[serde(default)]
    file: Option<String>,
    table: String,
    index: usize,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    key: Option<String>,
    #[serde(default)]
    lang: Option<String>,
    #[serde(rename = "type", default)]
    type_code: Option<i32>,
    #[serde(default)]
    type_name: Option<String>,
    #[serde(default)]
    default: Option<String>,
    #[serde(default)]
    unit: Option<String>,
    #[serde(default)]
    min: Option<f64>,
    #[serde(default)]
    max: Option<f64>,
    #[serde(default)]
    cond: Option<String>,
    #[serde(default)]
    flag: Option<i32>,
    #[serde(default)]
    struct_offset: Option<i64>,
    #[serde(default)]
    options: Option<RawParamOptions>,
}

/// Registry holding all 1,129 parameter definitions loaded from `assets/params/rslaser_params.json`.
#[derive(Debug, Clone, Default)]
pub struct ParamRegistry {
    pub entries: Vec<ParamDef>,
    by_key: IndexMap<(String, String), usize>,
}

impl ParamRegistry {
    pub fn load_json_bytes(bytes: &[u8]) -> Result<Self, ParamError> {
        let raw: Vec<RawParamDef> =
            serde_json::from_slice(bytes).map_err(|e| ParamError::Json(e.to_string()))?;
        let mut entries = Vec::with_capacity(raw.len());
        let mut by_key = IndexMap::with_capacity(raw.len());
        for (i, r) in raw.into_iter().enumerate() {
            let options = match r.options {
                Some(RawParamOptions::List(list)) => {
                    let mut map = IndexMap::with_capacity(list.len());
                    for (idx, opt) in list.into_iter().enumerate() {
                        let val = opt.label.unwrap_or(opt.lang);
                        map.insert(idx.to_string(), val);
                    }
                    map
                }
                Some(RawParamOptions::Map(map)) => map,
                None => IndexMap::new(),
            };
            let file = r.file.unwrap_or_default();
            let key = r.key.unwrap_or_default();
            // `rslaser_params.json` records the legacy 0..=3 UI range for `GP.ManuType`, while
            // `nc/process.py::PIERCE_STAGES` defines modes 0..=7 (up to 5 pierce stages).
            let max = if file == "LayerPara.xml" && key == "GP.ManuType" {
                r.max.map(|m| m.max(7.0)).or(Some(7.0))
            } else {
                r.max
            };
            let def = ParamDef {
                file,
                table: r.table,
                index: r.index,
                category: r.category.unwrap_or_default(),
                key,
                lang: r.lang.unwrap_or_default(),
                type_code: r.type_code.unwrap_or(0),
                type_name: r.type_name.unwrap_or_default(),
                default: r.default.unwrap_or_default(),
                unit: r.unit.unwrap_or_default(),
                min: r.min,
                max,
                cond: r.cond.unwrap_or_default(),
                flag: r.flag.unwrap_or(0),
                struct_offset: r.struct_offset,
                options,
            };
            by_key
                .entry((def.file.clone(), def.key.clone()))
                .or_insert(i);
            entries.push(def);
        }
        Ok(Self { entries, by_key })
    }

    pub fn load_default_from_path(path: &Path) -> Result<Self, ParamError> {
        let bytes = std::fs::read(path).map_err(|e| ParamError::Io(e.to_string()))?;
        Self::load_json_bytes(&bytes)
    }

    /// Load the embedded `assets/params/rslaser_params.json` compiled into the crate.
    pub fn embedded() -> Result<Self, ParamError> {
        Self::load_json_bytes(include_bytes!("../../../assets/params/rslaser_params.json"))
    }

    pub fn get(&self, file: &str, key: &str) -> Option<&ParamDef> {
        let idx = *self.by_key.get(&(file.to_string(), key.to_string()))?;
        self.entries.get(idx)
    }

    /// Return all descriptors belonging to `table` in canonical registry order.
    pub fn params_for_table(&self, table: &str) -> Vec<&ParamDef> {
        self.entries.iter().filter(|e| e.table == table).collect()
    }

    /// Return the 164 standard `"layer"` parameter descriptors in canonical order.
    pub fn layer_params(&self) -> Vec<&ParamDef> {
        self.params_for_table("layer")
    }

    /// Return the 22 `"co2layer"` parameter descriptors in canonical order.
    pub fn co2_layer_params(&self) -> Vec<&ParamDef> {
        self.params_for_table("co2layer")
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// 0-based layer index -> XML category (`"LayerParam1"` .. `"LayerParam11"`).
pub fn layer_category(index: usize, co2: bool) -> String {
    if co2 {
        format!("CO2LayerParam{}", index + 1)
    } else {
        format!("LayerParam{}", index + 1)
    }
}

/// In-place attribute-preserving parameter XML document (`HardPara`/`ManuPara`/`LayerPara.xml`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct XmlParamFile {
    pub raw_xml: Vec<u8>,
    pub values: IndexMap<(String, String), String>,
}

fn escape_xml_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

fn category_matches(tag: &str, category: &str) -> bool {
    tag == category
        || tag
            .strip_prefix('P')
            .is_some_and(|stripped| stripped == category)
        || category
            .strip_prefix('P')
            .is_some_and(|stripped| stripped == tag)
}

/// Find the byte span `(val_start, val_end)` of an attribute's value (inside quotes) within an
/// XML opening/self-closing tag starting at `tag_start`.
fn find_attr_value_span(xml: &str, tag_start: usize, attr_name: &str) -> Option<(usize, usize)> {
    let bytes = xml.as_bytes();
    let mut i = tag_start;
    if bytes.get(i) != Some(&b'<') {
        return None;
    }
    i += 1;
    // Skip element name.
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'>' && bytes[i] != b'/'
    {
        i += 1;
    }
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] == b'>' || bytes[i] == b'/' {
            return None;
        }
        let name_start = i;
        while i < bytes.len()
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b'>'
            && bytes[i] != b'/'
        {
            i += 1;
        }
        let name = &xml[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) != Some(&b'=') {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let quote = *bytes.get(i)?;
        if quote != b'"' && quote != b'\'' {
            return None;
        }
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        let val_end = i;
        i += 1;
        if name == attr_name {
            return Some((val_start, val_end));
        }
    }
    None
}

/// Find the byte index of the closing `/>` or `>` of an opening tag starting at `tag_start`.
fn find_open_tag_close(xml: &str, tag_start: usize) -> Option<(usize, bool)> {
    let bytes = xml.as_bytes();
    let mut i = tag_start;
    let mut in_quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if b == q {
                in_quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            in_quote = Some(b);
        } else if b == b'/' && bytes.get(i + 1) == Some(&b'>') {
            return Some((i, true));
        } else if b == b'>' {
            return Some((i, false));
        }
        i += 1;
    }
    None
}

fn patch_xml_in_place(raw_xml: &[u8], category: &str, key: &str, value: &str) -> Option<Vec<u8>> {
    let xml = std::str::from_utf8(raw_xml).ok()?;
    let doc = roxmltree::Document::parse(xml).ok()?;
    let root = doc.root_element();
    let escaped = escape_xml_attr(value);

    // Try matching category element directly under root.
    for cat_node in root.children().filter(|n| n.is_element()) {
        if !category_matches(cat_node.tag_name().name(), category) {
            continue;
        }
        // Format 1: <Category><Item Key="..." Value="..." VendorTag="..." /></Category>
        for item in cat_node.children().filter(|n| n.is_element()) {
            if item.tag_name().name() == "Item" && item.attribute("Key") == Some(key) {
                let tag_start = item.range().start;
                if let Some((vs, ve)) = find_attr_value_span(xml, tag_start, "Value") {
                    let mut out = String::with_capacity(xml.len() + escaped.len());
                    out.push_str(&xml[..vs]);
                    out.push_str(&escaped);
                    out.push_str(&xml[ve..]);
                    return Some(out.into_bytes());
                }
                if let Some((close_idx, _)) = find_open_tag_close(xml, tag_start) {
                    let mut out = String::with_capacity(xml.len() + escaped.len() + 12);
                    out.push_str(&xml[..close_idx]);
                    if !xml[..close_idx].ends_with(' ') {
                        out.push(' ');
                    }
                    out.push_str("Value=\"");
                    out.push_str(&escaped);
                    out.push('"');
                    out.push_str(&xml[close_idx..]);
                    return Some(out.into_bytes());
                }
            }
        }

        // Format 2: <ParameterRoot><PCategory><Sub Attr="val" /></PCategory></ParameterRoot>
        let parts: Vec<&str> = key.split('.').collect();
        if !parts.is_empty() {
            let (elem_path, attr_name) = parts.split_at(parts.len() - 1);
            let mut cur = cat_node;
            let mut matched = true;
            for seg in elem_path {
                if let Some(next) = cur
                    .children()
                    .find(|n| n.is_element() && n.tag_name().name() == *seg)
                {
                    cur = next;
                } else {
                    matched = false;
                    break;
                }
            }
            if matched {
                let attr = attr_name[0];
                let tag_start = cur.range().start;
                if let Some((vs, ve)) = find_attr_value_span(xml, tag_start, attr) {
                    let mut out = String::with_capacity(xml.len() + escaped.len());
                    out.push_str(&xml[..vs]);
                    out.push_str(&escaped);
                    out.push_str(&xml[ve..]);
                    return Some(out.into_bytes());
                }
                if let Some((close_idx, _)) = find_open_tag_close(xml, tag_start) {
                    let mut out = String::with_capacity(xml.len() + attr.len() + escaped.len() + 6);
                    out.push_str(&xml[..close_idx]);
                    if !xml[..close_idx].ends_with(' ') {
                        out.push(' ');
                    }
                    out.push_str(attr);
                    out.push_str("=\"");
                    out.push_str(&escaped);
                    out.push('"');
                    out.push_str(&xml[close_idx..]);
                    return Some(out.into_bytes());
                }
            }
        }
    }
    None
}

fn append_xml_entry(raw_xml: &[u8], category: &str, key: &str, value: &str) -> Vec<u8> {
    let escaped_val = escape_xml_attr(value);
    let escaped_key = escape_xml_attr(key);
    let escaped_cat = escape_xml_attr(category);

    if let Ok(xml) = std::str::from_utf8(raw_xml)
        && let Ok(doc) = roxmltree::Document::parse(xml)
    {
        let root = doc.root_element();
        let is_param_root = root.tag_name().name() == "ParameterRoot";
        let cat_tag = if is_param_root && !category.starts_with('P') {
            format!("P{escaped_cat}")
        } else {
            escaped_cat.clone()
        };

        // Insert into existing category node if present and not self-closing.
        if let Some(cat_node) = root
            .children()
            .find(|n| n.is_element() && category_matches(n.tag_name().name(), category))
        {
            let close_tag = format!("</{}>", cat_node.tag_name().name());
            let node_slice = &xml[cat_node.range()];
            if let Some(rel_end) = node_slice.rfind(&close_tag) {
                let insert_at = cat_node.range().start + rel_end;
                let parts: Vec<&str> = key.split('.').collect();
                let snippet = if is_param_root && parts.len() >= 2 {
                    let mut open = String::new();
                    let mut close = String::new();
                    for seg in &parts[..parts.len() - 1] {
                        open.push('<');
                        open.push_str(seg);
                        open.push(' ');
                    }
                    let attr = parts[parts.len() - 1];
                    let _ = &mut close;
                    if parts.len() == 2 {
                        format!(
                            "\t\t<{} {}=\"{}\" />\n\t",
                            escape_xml_attr(parts[0]),
                            escape_xml_attr(attr),
                            escaped_val
                        )
                    } else {
                        let mut s = String::from("\t\t");
                        for seg in &parts[..parts.len() - 2] {
                            s.push('<');
                            s.push_str(&escape_xml_attr(seg));
                            s.push('>');
                        }
                        s.push('<');
                        s.push_str(&escape_xml_attr(parts[parts.len() - 2]));
                        s.push(' ');
                        s.push_str(&escape_xml_attr(attr));
                        s.push_str("=\"");
                        s.push_str(&escaped_val);
                        s.push_str("\" />");
                        for seg in parts[..parts.len() - 2].iter().rev() {
                            s.push_str("</");
                            s.push_str(&escape_xml_attr(seg));
                            s.push('>');
                        }
                        s.push_str("\n\t");
                        s
                    }
                } else {
                    format!("\t\t<Item Key=\"{escaped_key}\" Value=\"{escaped_val}\" />\n\t")
                };
                let mut out = String::with_capacity(xml.len() + snippet.len());
                out.push_str(&xml[..insert_at]);
                out.push_str(&snippet);
                out.push_str(&xml[insert_at..]);
                return out.into_bytes();
            }
        }

        // Otherwise insert a new category element before root closing tag.
        let root_close = format!("</{}>", root.tag_name().name());
        if let Some(insert_at) = xml.rfind(&root_close) {
            let parts: Vec<&str> = key.split('.').collect();
            let snippet = if is_param_root && parts.len() == 2 {
                format!(
                    "\t<{cat_tag}>\n\t\t<{} {}=\"{escaped_val}\" />\n\t</{cat_tag}>\n",
                    escape_xml_attr(parts[0]),
                    escape_xml_attr(parts[1]),
                )
            } else {
                format!(
                    "\t<{cat_tag}>\n\t\t<Item Key=\"{escaped_key}\" Value=\"{escaped_val}\" />\n\t</{cat_tag}>\n"
                )
            };
            let mut out = String::with_capacity(xml.len() + snippet.len());
            out.push_str(&xml[..insert_at]);
            out.push_str(&snippet);
            out.push_str(&xml[insert_at..]);
            return out.into_bytes();
        }
    }

    // Empty or uninitialized document.
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<ParameterRoot>\n\t<P{escaped_cat}>\n\t\t<Item Key=\"{escaped_key}\" Value=\"{escaped_val}\" />\n\t</P{escaped_cat}>\n</ParameterRoot>\n"
    )
    .into_bytes()
}

fn walk_xml_values(
    node: roxmltree::Node<'_, '_>,
    cat: &str,
    path: &mut Vec<String>,
    out: &mut IndexMap<(String, String), String>,
) {
    if node.tag_name().name() == "Item"
        && let Some(key) = node.attribute("Key")
        && let Some(val) = node.attribute("Value")
    {
        out.insert((cat.to_string(), key.to_string()), val.to_string());
        return;
    }
    let tag = node.tag_name().name();
    path.push(tag.to_string());
    for attr in node.attributes() {
        let full_key = if path.is_empty() {
            attr.name().to_string()
        } else {
            format!("{}.{}", path.join("."), attr.name())
        };
        out.insert((cat.to_string(), full_key), attr.value().to_string());
    }
    for child in node.children().filter(|n| n.is_element()) {
        walk_xml_values(child, cat, path, out);
    }
    path.pop();
}

impl XmlParamFile {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ParamError> {
        let text = std::str::from_utf8(bytes).map_err(|e| ParamError::Xml(e.to_string()))?;
        let doc = roxmltree::Document::parse(text).map_err(|e| ParamError::Xml(e.to_string()))?;
        let root = doc.root_element();
        let is_param_root = root.tag_name().name() == "ParameterRoot";
        let mut values = IndexMap::new();
        for cat_node in root.children().filter(|n| n.is_element()) {
            let raw_cat = cat_node.tag_name().name();
            let cat = if is_param_root {
                raw_cat.strip_prefix('P').unwrap_or(raw_cat)
            } else {
                raw_cat
            };
            let mut path = Vec::new();
            for attr in cat_node.attributes() {
                values.insert(
                    (cat.to_string(), attr.name().to_string()),
                    attr.value().to_string(),
                );
            }
            for child in cat_node.children().filter(|n| n.is_element()) {
                walk_xml_values(child, cat, &mut path, &mut values);
            }
        }
        Ok(Self {
            raw_xml: bytes.to_vec(),
            values,
        })
    }

    pub fn get_raw(&self, category: &str, key: &str) -> Option<&str> {
        if let Some(v) = self.values.get(&(category.to_string(), key.to_string())) {
            return Some(v.as_str());
        }
        if let Some(stripped) = category.strip_prefix('P') {
            if let Some(v) = self.values.get(&(stripped.to_string(), key.to_string())) {
                return Some(v.as_str());
            }
        } else {
            let prefixed = format!("P{category}");
            if let Some(v) = self.values.get(&(prefixed, key.to_string())) {
                return Some(v.as_str());
            }
        }
        None
    }

    pub fn set_raw(&mut self, category: &str, key: &str, value: &str) {
        let store_cat = if self
            .values
            .contains_key(&(category.to_string(), key.to_string()))
        {
            category.to_string()
        } else if let Some(stripped) = category.strip_prefix('P')
            && self
                .values
                .contains_key(&(stripped.to_string(), key.to_string()))
        {
            stripped.to_string()
        } else {
            category.to_string()
        };
        self.values
            .insert((store_cat, key.to_string()), value.to_string());

        if let Some(patched) = patch_xml_in_place(&self.raw_xml, category, key, value) {
            self.raw_xml = patched;
        } else {
            self.raw_xml = append_xml_entry(&self.raw_xml, category, key, value);
        }
    }

    /// Serialize XML preserving all untouched tags, comments, whitespace, and unknown attributes.
    pub fn to_bytes(&self) -> Result<Vec<u8>, ParamError> {
        if self.raw_xml.is_empty() {
            let mut out =
                String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<ParameterRoot>\n");
            let mut by_cat: IndexMap<&str, Vec<(&str, &str)>> = IndexMap::new();
            for ((cat, key), val) in &self.values {
                by_cat
                    .entry(cat.as_str())
                    .or_default()
                    .push((key.as_str(), val.as_str()));
            }
            for (cat, entries) in by_cat {
                let tag = if cat.starts_with('P') {
                    cat.to_string()
                } else {
                    format!("P{cat}")
                };
                out.push_str(&format!("\t<{tag}>\n"));
                for (k, v) in entries {
                    if let Some((sub, attr)) = k.split_once('.') {
                        out.push_str(&format!(
                            "\t\t<{} {}=\"{}\" />\n",
                            escape_xml_attr(sub),
                            escape_xml_attr(attr),
                            escape_xml_attr(v)
                        ));
                    } else {
                        out.push_str(&format!(
                            "\t\t<Item Key=\"{}\" Value=\"{}\" />\n",
                            escape_xml_attr(k),
                            escape_xml_attr(v)
                        ));
                    }
                }
                out.push_str(&format!("\t</{tag}>\n"));
            }
            out.push_str("</ParameterRoot>\n");
            return Ok(out.into_bytes());
        }
        Ok(self.raw_xml.clone())
    }
}

fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<(), ParamError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|e| ParamError::Io(e.to_string()))?;
    let mut tmp = NamedTempFile::new_in(parent).map_err(|e| ParamError::Io(e.to_string()))?;
    tmp.write_all(bytes)
        .map_err(|e| ParamError::Io(e.to_string()))?;
    tmp.as_file()
        .sync_all()
        .map_err(|e| ParamError::Io(e.to_string()))?;
    tmp.persist(path)
        .map_err(|e| ParamError::Io(e.error.to_string()))?;
    Ok(())
}

/// Combined `HardPara.xml`, `ManuPara.xml`, and `LayerPara.xml` bundle.
#[derive(Debug, Clone, Default)]
pub struct MachineParams {
    pub hard: XmlParamFile,
    pub manu: XmlParamFile,
    pub layer: XmlParamFile,
}

impl MachineParams {
    pub fn load_dir(dir: &Path) -> Result<Self, ParamError> {
        let legacy = dir.join("SystemPara.xml");
        let hard_exists = dir.join("HardPara.xml").exists();
        let load_slot = |name: &str| -> Result<XmlParamFile, ParamError> {
            let p = dir.join(name);
            let target = if !p.exists() && legacy.exists() && !hard_exists {
                legacy.clone()
            } else {
                p
            };
            if target.exists() {
                let bytes = std::fs::read(&target).map_err(|e| ParamError::Io(e.to_string()))?;
                XmlParamFile::from_bytes(&bytes)
            } else {
                Ok(XmlParamFile::default())
            }
        };
        Ok(Self {
            hard: load_slot("HardPara.xml")?,
            manu: load_slot("ManuPara.xml")?,
            layer: load_slot("LayerPara.xml")?,
        })
    }

    pub fn save_dir(&self, dir: &Path) -> Result<(), ParamError> {
        std::fs::create_dir_all(dir).map_err(|e| ParamError::Io(e.to_string()))?;
        for (name, file) in [
            ("HardPara.xml", &self.hard),
            ("ManuPara.xml", &self.manu),
            ("LayerPara.xml", &self.layer),
        ] {
            let bytes = file.to_bytes()?;
            atomic_write_bytes(&dir.join(name), &bytes)?;
        }
        Ok(())
    }
}

/// Order-preserving `.ini` configuration file reader/writer.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct IniFile {
    pub sections: IndexMap<String, IndexMap<String, String>>,
}

impl IniFile {
    pub fn parse(text: &str) -> Result<Self, ParamError> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut sections: IndexMap<String, IndexMap<String, String>> = IndexMap::new();
        let mut current: Option<String> = None;
        for raw_line in text.split('\n') {
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line).trim();
            if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
                continue;
            }
            if let Some(rest) = line.strip_prefix('[')
                && let Some(end) = rest.find(']')
            {
                let sec = rest[..end].to_string();
                sections.entry(sec.clone()).or_default();
                current = Some(sec);
            } else if let Some((k, v)) = line.split_once('=') {
                let sec = current.clone().unwrap_or_default();
                sections
                    .entry(sec)
                    .or_default()
                    .entry(k.trim().to_string())
                    .or_insert_with(|| v.trim().to_string());
            }
        }
        Ok(Self { sections })
    }

    pub fn get(&self, section: &str, key: &str) -> Option<&str> {
        self.sections.get(section)?.get(key).map(String::as_str)
    }

    pub fn set(&mut self, section: &str, key: &str, value: &str) {
        self.sections
            .entry(section.to_string())
            .or_default()
            .insert(key.to_string(), value.to_string());
    }

    pub fn to_string_lossless(&self) -> String {
        let mut out = String::new();
        for (sec, kv) in &self.sections {
            if !sec.is_empty() {
                out.push('[');
                out.push_str(sec);
                out.push_str("]\n");
            }
            for (k, v) in kv {
                out.push_str(k);
                out.push('=');
                out.push_str(v);
                out.push('\n');
            }
        }
        out
    }
}
