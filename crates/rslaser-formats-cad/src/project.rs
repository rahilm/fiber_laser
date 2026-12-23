//! `.rsz` ZIP project archive (`mimetype` stored first, tagged JSON `$float -0.0`/`$npy`,
//! draft 2020-12 schema subset, v0->v1 migration, zip-bomb caps, atomic save & autosave).

use indexmap::IndexMap;
use npyz::WriterBuilder as _;
use rslaser_model::{
    Arc as ModelArc, Contour, CoolPoint, Craft, Document, Glyph, GlyphData, GlyphKind, LayerParams,
    LeadParams, Line, MicroJoint, Part, Point, RasterEngravingData, Segment,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::io::{Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tempfile::NamedTempFile;
use thiserror::Error;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

pub const RSZ_MIMETYPE: &[u8] = b"application/vnd.rslaser.project+zip";
pub const PROJECT_VERSION: i32 = 1;
const MAX_JSON_DEPTH: usize = 100;
const CHF_PART_KEYS: &[&str] = &["chf", "_chf_snapshot"];
const CHF_CONTOUR_KEYS: &[&str] = &["chf", "_chf_craft"];
const CHF_DOC_KEYS: &[&str] = &["chf"];
const RATIO_MIN_DEFAULT: u64 = 16 * 1024 * 1024;

static AUTOSAVE_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Error)]
pub enum ProjectError {
    #[error("io error: {0}")]
    Io(String),
    #[error("zip error: {0}")]
    Zip(String),
    #[error("invalid mimetype")]
    BadMimetype,
    #[error("zip bomb cap exceeded: {0}")]
    LimitExceeded(String),
    #[error("schema validation failed: {0}")]
    Schema(String),
    #[error("unsupported project version: {0}")]
    UnsupportedVersion(i32),
    #[error("json error: {0}")]
    Json(String),
}

/// Byte and member-count limits protecting `.rsz` extraction against zip bombs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZipLimits {
    pub max_members: usize,
    pub max_member_bytes: u64,
    pub max_total_bytes: u64,
    pub max_compression_ratio: u64,
}

impl Default for ZipLimits {
    fn default() -> Self {
        Self {
            max_members: 256,
            max_member_bytes: 128 * 1024 * 1024,
            max_total_bytes: 512 * 1024 * 1024,
            max_compression_ratio: 200,
        }
    }
}

/// `.rsz` project container.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Project {
    pub document: Document,
    #[serde(default)]
    pub technology: IndexMap<String, Value>,
    #[serde(default)]
    pub sections: IndexMap<String, Value>,
    #[serde(default)]
    pub version: i32,
}

impl Project {
    pub fn new(document: Document) -> Self {
        Self {
            document,
            technology: IndexMap::new(),
            sections: IndexMap::new(),
            version: PROJECT_VERSION,
        }
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn json_depth_ok(bytes: &[u8]) -> bool {
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escape = false;
    for &b in bytes {
        if in_str {
            if escape {
                escape = false;
            } else if b == b'\\' {
                escape = true;
            } else if b == b'"' {
                in_str = false;
            }
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'{' | b'[' => {
                depth += 1;
                if depth > MAX_JSON_DEPTH {
                    return false;
                }
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    true
}

fn normalize_tagged(value: &Value) -> Value {
    match value {
        Value::Number(n) => {
            if let Some(f) = n.as_f64()
                && f == 0.0
                && f.is_sign_negative()
            {
                return json!({ "$float": "-0.0" });
            }
            value.clone()
        }
        Value::Array(arr) => Value::Array(arr.iter().map(normalize_tagged).collect()),
        Value::Object(map) => {
            let mut out = Map::with_capacity(map.len());
            for (k, v) in map {
                out.insert(k.clone(), normalize_tagged(v));
            }
            Value::Object(out)
        }
        _ => value.clone(),
    }
}

/// Encode JSON preserving `-0.0` (`{"$float": "-0.0"}`) and typed arrays (`{"$npy": ...}`).
pub fn encode_tagged_json(value: &Value) -> Result<Vec<u8>, ProjectError> {
    let normalized = normalize_tagged(value);
    serde_json::to_vec(&normalized).map_err(|e| ProjectError::Json(e.to_string()))
}

/// Decode tagged JSON back into `serde_json::Value`.
pub fn decode_tagged_json(bytes: &[u8]) -> Result<Value, ProjectError> {
    if !json_depth_ok(bytes) {
        return Err(ProjectError::Json(format!(
            "JSON nesting exceeds {MAX_JSON_DEPTH} levels"
        )));
    }
    serde_json::from_slice(bytes).map_err(|e| ProjectError::Json(e.to_string()))
}

fn json_type_matches(v: &Value, expected: &str) -> bool {
    match expected {
        "object" => v.is_object(),
        "array" => v.is_array(),
        "string" => v.is_string(),
        "boolean" => v.is_boolean(),
        "null" => v.is_null(),
        "integer" => v.as_i64().is_some() || v.as_u64().is_some(),
        "number" => v.is_number(),
        _ => false,
    }
}

fn unwrap_tagged_floats(v: &Value) -> Value {
    match v {
        Value::Object(map) => {
            if map.len() == 1
                && let Some(s) = map.get("$float").and_then(Value::as_str)
                && let Ok(f) = if s == "-0.0" {
                    Ok(-0.0_f64)
                } else {
                    s.parse::<f64>()
                }
                && f.is_finite()
                && let Some(num) = serde_json::Number::from_f64(f)
            {
                return Value::Number(num);
            }
            let mut out = Map::with_capacity(map.len());
            for (k, val) in map {
                out.insert(k.clone(), unwrap_tagged_floats(val));
            }
            Value::Object(out)
        }
        Value::Array(arr) => Value::Array(arr.iter().map(unwrap_tagged_floats).collect()),
        _ => v.clone(),
    }
}

fn short_val(v: &Value) -> String {
    let s = v.to_string();
    if s.chars().count() <= 40 {
        s
    } else {
        let prefix: String = s.chars().take(37).collect();
        format!("{prefix}...")
    }
}

fn resolve_ref<'a>(root: &'a Value, reference: &str) -> Option<&'a Value> {
    let stripped = reference.strip_prefix("#/").unwrap_or(reference);
    let mut node = root;
    for part in stripped.split('/') {
        node = node.get(part)?;
    }
    Some(node)
}

fn check_schema(
    v: &Value,
    s: &Value,
    path: &str,
    root: &Value,
    errs: &mut Vec<String>,
    limit: usize,
) {
    if errs.len() >= limit {
        return;
    }
    let Some(obj) = s.as_object() else {
        return;
    };
    if let Some(ref_str) = obj.get("$ref").and_then(Value::as_str) {
        if let Some(target) = resolve_ref(root, ref_str) {
            check_schema(v, target, path, root, errs, limit);
        } else {
            errs.push(format!("{path}: unresolved $ref {ref_str}"));
        }
        return;
    }
    if let Some(any_of) = obj.get("anyOf").and_then(Value::as_array) {
        let mut matched = false;
        for sub in any_of {
            let mut tmp = Vec::new();
            check_schema(v, sub, path, root, &mut tmp, 1);
            if tmp.is_empty() {
                matched = true;
                break;
            }
        }
        if !matched {
            errs.push(format!("{path}: unexpected value {}", short_val(v)));
            return;
        }
    }
    if let Some(enum_vals) = obj.get("enum").and_then(Value::as_array)
        && !enum_vals.contains(v)
    {
        errs.push(format!("{path}: {} is not in enum", short_val(v)));
        return;
    }
    if let Some(t) = obj.get("type").and_then(Value::as_str)
        && !json_type_matches(v, t)
    {
        errs.push(format!("{path}: expected {t}, found {}", short_val(v)));
        return;
    }
    if let Some(min_val) = obj.get("minimum").and_then(Value::as_f64)
        && let Some(num) = v.as_f64()
        && num < min_val
    {
        errs.push(format!("{path}: {num} is below minimum {min_val}"));
    }
    if let Some(v_obj) = v.as_object() {
        if let Some(req) = obj.get("required").and_then(Value::as_array) {
            for k in req.iter().filter_map(Value::as_str) {
                if !v_obj.contains_key(k) {
                    errs.push(format!("{path}: missing required key '{k}'"));
                }
            }
        }
        let props = obj.get("properties").and_then(Value::as_object);
        let add_props = obj.get("additionalProperties");
        for (k, val) in v_obj {
            let child_path = format!("{path}.{k}");
            if let Some(sub) = props.and_then(|p| p.get(k)) {
                check_schema(val, sub, &child_path, root, errs, limit);
            } else if let Some(ap) = add_props
                && ap.is_object()
            {
                check_schema(val, ap, &child_path, root, errs, limit);
            }
            if errs.len() >= limit {
                return;
            }
        }
    }
    if let Some(v_arr) = v.as_array() {
        if let Some(min_items) = obj.get("minItems").and_then(Value::as_u64)
            && (v_arr.len() as u64) < min_items
        {
            errs.push(format!(
                "{path}: needs at least {min_items} items, has {}",
                v_arr.len()
            ));
        }
        if let Some(max_items) = obj.get("maxItems").and_then(Value::as_u64)
            && (v_arr.len() as u64) > max_items
        {
            errs.push(format!("{path}: has more than {max_items} items"));
        }
        let prefix = obj.get("prefixItems").and_then(Value::as_array);
        let items = obj.get("items");
        for (i, elem) in v_arr.iter().enumerate() {
            let sub = prefix.and_then(|p| p.get(i)).or(items);
            if let Some(sub_schema) = sub {
                let child_path = format!("{path}[{i}]");
                check_schema(elem, sub_schema, &child_path, root, errs, limit);
                if errs.len() >= limit {
                    return;
                }
            }
        }
    }
}

/// Validate a JSON instance against the draft 2020-12 schema subset used by `.rsz`.
pub fn validate_schema(schema: &Value, instance: &Value) -> Result<(), ProjectError> {
    let mut errs = Vec::new();
    check_schema(instance, schema, "$", schema, &mut errs, 20);
    if errs.is_empty() {
        Ok(())
    } else {
        Err(ProjectError::Schema(errs.join("; ")))
    }
}

fn manifest_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "required": ["format", "version", "files"],
        "properties": {
            "format": { "enum": ["rslaser-project"] },
            "version": { "type": "integer", "minimum": 0 },
            "app": { "type": "string" },
            "created": { "type": "string" },
            "saved": { "type": "string" },
            "files": {
                "type": "object",
                "additionalProperties": {
                    "type": "object",
                    "required": ["sha256", "size"],
                    "properties": {
                        "sha256": { "type": "string" },
                        "size": { "type": "integer", "minimum": 0 }
                    }
                }
            },
            "sections": { "type": "array", "items": { "type": "string" } },
            "chf": { "anyOf": [{ "type": "null" }, { "type": "object" }] },
            "dropped": { "type": "array", "items": { "type": "string" } }
        }
    })
}

fn document_schema() -> Value {
    let num =
        json!({ "anyOf": [{ "type": "number" }, { "type": "object", "required": ["$float"] }] });
    let num_or_null = json!({ "anyOf": [num.clone(), { "type": "null" }] });
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "required": ["version", "layers", "parts"],
        "properties": {
            "version": { "type": "integer", "minimum": 1 },
            "layers": { "type": "array", "items": { "$ref": "#/$defs/layer" } },
            "parts": { "type": "array", "items": { "$ref": "#/$defs/part" } },
            "extra": { "type": "object" }
        },
        "$defs": {
            "lead": {
                "type": "object",
                "required": ["kind", "angle_deg", "length", "radius", "at_corner"],
                "properties": {
                    "kind": { "type": "integer" },
                    "angle_deg": num.clone(),
                    "length": num.clone(),
                    "radius": num.clone(),
                    "at_corner": { "type": "boolean" }
                }
            },
            "craft": {
                "type": "object",
                "required": ["layer", "lead_in", "lead_out"],
                "properties": {
                    "layer": { "type": "integer" },
                    "kerf_comp": { "anyOf": [{ "type": "integer" }, { "type": "null" }] },
                    "kerf_width": num_or_null.clone(),
                    "lead_in": { "$ref": "#/$defs/lead" },
                    "lead_out": { "$ref": "#/$defs/lead" },
                    "micro_joints": {
                        "type": "array",
                        "items": {
                            "anyOf": [
                                num.clone(),
                                { "type": "array", "prefixItems": [num.clone(), num.clone()], "minItems": 2 }
                            ]
                        }
                    },
                    "joints_auto": { "type": "array", "items": { "type": "integer", "minimum": 0 } },
                    "joint_widths_chf": { "anyOf": [{ "type": "array" }, { "type": "null" }] },
                    "joint_width": num_or_null.clone(),
                    "cool_points": { "type": "array" },
                    "start_param": num_or_null.clone(),
                    "overcut": num_or_null.clone(),
                    "lead_error": { "type": "boolean" },
                    "extra": { "type": "object" }
                }
            },
            "segment": {
                "type": "array",
                "minItems": 3,
                "prefixItems": [{ "enum": ["L", "A", "G"] }]
            },
            "glyph": {
                "type": "object",
                "required": ["kind"],
                "properties": {
                    "kind": { "type": "integer", "minimum": 1 },
                    "data": { "type": "object" },
                    "dir": { "type": "integer" },
                    "extra": { "type": "object" }
                }
            },
            "contour": {
                "type": "object",
                "required": ["closed", "segments"],
                "properties": {
                    "closed": { "type": "boolean" },
                    "segments": { "type": "array", "items": { "$ref": "#/$defs/segment" } },
                    "layer": { "anyOf": [{ "type": "integer" }, { "type": "null" }] },
                    "craft": { "$ref": "#/$defs/craft" },
                    "glyphs": { "type": "array", "items": { "$ref": "#/$defs/glyph" } },
                    "glyphs_current": { "type": "boolean" },
                    "extra": { "type": "object" }
                }
            },
            "raster": {
                "type": "object",
                "required": ["x0", "x1", "row", "row_y", "power", "frame"],
                "properties": {
                    "x0": { "type": "string" },
                    "x1": { "type": "string" },
                    "row": { "type": "string" },
                    "row_y": { "type": "string" },
                    "power": { "type": "string" },
                    "frame": { "type": "array", "minItems": 4, "maxItems": 4, "items": num.clone() }
                }
            },
            "part": {
                "type": "object",
                "required": ["craft", "contours"],
                "properties": {
                    "name": { "type": "string" },
                    "selected": { "type": "boolean" },
                    "layer": { "anyOf": [{ "type": "integer" }, { "type": "null" }] },
                    "craft": { "$ref": "#/$defs/craft" },
                    "contours": { "type": "array", "items": { "$ref": "#/$defs/contour" } },
                    "raster": { "$ref": "#/$defs/raster" },
                    "extra": { "type": "object" },
                    "chf_graph": { "type": "integer", "minimum": 0 }
                }
            },
            "layer": {
                "type": "object",
                "required": ["index"],
                "properties": {
                    "index": { "type": "integer" },
                    "color": { "type": "string" },
                    "speed": num.clone(),
                    "power_pct": num.clone(),
                    "frequency_hz": num.clone(),
                    "duty_pct": num.clone(),
                    "gas": { "type": "integer" },
                    "gas_pressure": num.clone(),
                    "cut_height": num.clone(),
                    "pierce": { "type": "object" },
                    "params": { "type": "object" },
                    "extra": { "type": "object" }
                }
            }
        }
    })
}

fn migrate_craft_0_to_1(c: &Value) -> Value {
    let mut out = c.as_object().cloned().unwrap_or_default();
    let mut ex = out
        .remove("extra")
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    for (old_k, new_k) in [
        ("micro_joint_len", "joint_width"),
        ("overcut", "overcut"),
        ("start_param", "start_param"),
        ("lead_error", "lead_error"),
    ] {
        if let Some(v) = ex.remove(old_k) {
            out.insert(new_k.to_string(), v);
        }
    }
    let lead_err = out
        .get("lead_error")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    out.insert("lead_error".to_string(), Value::Bool(lead_err));

    let mut cps = ex
        .remove("cool_points")
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default();
    if let Some(cp) = out.remove("cool_point")
        && let Some(arr) = cp.as_array()
    {
        cps.push(json!({ "$tuple": arr }));
    }
    out.insert("cool_points".to_string(), Value::Array(cps));

    let widths = ex.remove("micro_joint_widths");
    let widths_arr = widths.as_ref().and_then(Value::as_array);
    let joint_width = out.get("joint_width").and_then(Value::as_f64);
    let mut js = Vec::new();
    let mut auto_idx = Vec::new();
    if let Some(raw_js) = out.get("micro_joints").and_then(Value::as_array) {
        for (i, j) in raw_js.iter().enumerate() {
            if let Some(arr) = j.as_array() {
                if arr.len() >= 2 {
                    js.push(json!([arr[0], arr[1]]));
                }
            } else {
                let w = widths_arr
                    .and_then(|wa| wa.get(i))
                    .and_then(Value::as_f64)
                    .or(joint_width)
                    .unwrap_or(0.5);
                js.push(json!([j, w]));
                auto_idx.push(json!(i));
            }
        }
    }
    out.insert("micro_joints".to_string(), Value::Array(js));
    out.insert("joints_auto".to_string(), Value::Array(auto_idx));
    out.insert(
        "joint_widths_chf".to_string(),
        widths.unwrap_or(Value::Null),
    );
    out.insert("extra".to_string(), Value::Object(ex));
    Value::Object(out)
}

fn migrate_contour_0_to_1(c: &Value) -> Value {
    let mut out = c.as_object().cloned().unwrap_or_default();
    let mut ex = out
        .remove("extra")
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    if let Some(cr) = ex.get("craft")
        && cr.is_object()
    {
        let cr = ex.remove("craft").unwrap();
        out.insert("craft".to_string(), migrate_craft_0_to_1(&cr));
    }
    if let Some(g) = ex.remove("glyphs") {
        out.insert("glyphs".to_string(), g);
        let cur = ex
            .remove("glyphs_current")
            .and_then(|x| x.as_bool())
            .unwrap_or(true);
        out.insert("glyphs_current".to_string(), Value::Bool(cur));
    }
    if !ex.is_empty() {
        out.insert("extra".to_string(), Value::Object(ex));
    }
    Value::Object(out)
}

fn migrate_part_0_to_1(p: &Value) -> Value {
    let mut out = p.as_object().cloned().unwrap_or_default();
    let craft = out.get("craft").cloned().unwrap_or_else(|| json!({}));
    out.insert("craft".to_string(), migrate_craft_0_to_1(&craft));
    let contours = out
        .get("contours")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().map(migrate_contour_0_to_1).collect())
        .unwrap_or_default();
    out.insert("contours".to_string(), Value::Array(contours));
    Value::Object(out)
}

/// Migrate a v0 project JSON manifest/document payload to v1.
pub fn migrate_v0_to_v1(payload: &Value) -> Result<Value, ProjectError> {
    let mut obj = payload
        .as_object()
        .cloned()
        .ok_or_else(|| ProjectError::Json("v0 payload must be a JSON object".to_string()))?;
    let fv = obj
        .get("format_version")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if fv > PROJECT_VERSION as i64 {
        return Err(ProjectError::UnsupportedVersion(fv as i32));
    }
    obj.insert("format_version".to_string(), json!(PROJECT_VERSION));

    if let Some(doc_val) = obj.get("document").cloned()
        && let Some(mut doc) = doc_val.as_object().cloned()
    {
        let parts = doc
            .get("parts")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().map(migrate_part_0_to_1).collect())
            .unwrap_or_default();
        doc.insert("parts".to_string(), Value::Array(parts));
        doc.entry("version".to_string()).or_insert_with(|| json!(9));
        doc.entry("layers".to_string()).or_insert_with(|| json!([]));
        doc.entry("extra".to_string()).or_insert_with(|| json!({}));
        obj.insert("document".to_string(), Value::Object(doc));
    } else if let Some(parts_val) = obj.get("parts").cloned()
        && let Some(arr) = parts_val.as_array()
    {
        let parts: Vec<Value> = arr.iter().map(migrate_part_0_to_1).collect();
        obj.insert("parts".to_string(), Value::Array(parts));
    }
    Ok(Value::Object(obj))
}

fn read_zip_member<R: Read + std::io::Seek>(
    archive: &mut ZipArchive<R>,
    index: usize,
    limits: &ZipLimits,
    total_read: &mut u64,
    expected_size: Option<u64>,
) -> Result<(String, Vec<u8>), ProjectError> {
    let mut entry = archive
        .by_index(index)
        .map_err(|e| ProjectError::Zip(e.to_string()))?;
    let name = entry
        .name()
        .map_err(|e| ProjectError::Zip(e.to_string()))?
        .to_string();
    if name.starts_with('/') || name.split('/').any(|s| s == "..") {
        return Err(ProjectError::Zip(format!("unsafe member name: {name}")));
    }
    let csize = entry.compressed_size().max(1);
    let cap = match expected_size {
        Some(exp) if exp > limits.max_member_bytes => {
            return Err(ProjectError::LimitExceeded(format!(
                "member {name} claims {exp} bytes (> {})",
                limits.max_member_bytes
            )));
        }
        Some(exp) => exp.min(limits.max_member_bytes),
        None => limits.max_member_bytes,
    };

    let ratio_check = !name.starts_with("blobs/");
    let mut buf = Vec::new();
    let mut limited = (&mut entry).take(cap.saturating_add(1));
    let mut chunk = [0u8; 64 * 1024];
    loop {
        let n = limited
            .read(&mut chunk)
            .map_err(|e| ProjectError::Zip(format!("member {name}: {e}")))?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        let cur = buf.len() as u64;
        *total_read = total_read.saturating_add(n as u64);
        if cur > limits.max_member_bytes {
            return Err(ProjectError::LimitExceeded(format!(
                "member {name} exceeded max_member_bytes ({})",
                limits.max_member_bytes
            )));
        }
        if let Some(exp) = expected_size
            && cur > exp
        {
            return Err(ProjectError::Zip(format!(
                "member {name} larger than manifest size ({exp})"
            )));
        }
        if *total_read > limits.max_total_bytes {
            return Err(ProjectError::LimitExceeded(format!(
                "total extracted bytes exceeded max_total_bytes ({})",
                limits.max_total_bytes
            )));
        }
        if ratio_check
            && cur > RATIO_MIN_DEFAULT
            && cur > limits.max_compression_ratio.saturating_mul(csize)
        {
            return Err(ProjectError::LimitExceeded(format!(
                "member {name} compression ratio exceeded {}",
                limits.max_compression_ratio
            )));
        }
    }
    Ok((name, buf))
}

fn dec_f64(v: &Value) -> Result<f64, ProjectError> {
    if let Some(f) = v.as_f64() {
        return Ok(f);
    }
    if let Some(s) = v.get("$float").and_then(Value::as_str) {
        return match s {
            "nan" | "NaN" => Ok(f64::NAN),
            "inf" | "Inf" | "Infinity" => Ok(f64::INFINITY),
            "-inf" | "-Inf" | "-Infinity" => Ok(f64::NEG_INFINITY),
            "-0.0" => Ok(-0.0_f64),
            other => other
                .parse::<f64>()
                .map_err(|e| ProjectError::Json(format!("bad $float {other:?}: {e}"))),
        };
    }
    Err(ProjectError::Json(format!("expected number, got {v}")))
}

fn enc_f64(f: f64) -> Value {
    if f.is_nan() {
        json!({ "$float": "nan" })
    } else if f.is_infinite() {
        json!({ "$float": if f.is_sign_positive() { "inf" } else { "-inf" } })
    } else if f == 0.0 && f.is_sign_negative() {
        json!({ "$float": "-0.0" })
    } else {
        json!(f)
    }
}

fn enc_npy_f64(vals: &[f64]) -> Result<Vec<u8>, ProjectError> {
    let mut buf = Vec::new();
    {
        let mut w = npyz::WriteOptions::new()
            .default_dtype()
            .shape(&[vals.len() as u64])
            .writer(&mut buf)
            .begin_nd()
            .map_err(|e| ProjectError::Io(e.to_string()))?;
        w.extend(vals.iter().copied())
            .map_err(|e| ProjectError::Io(e.to_string()))?;
        w.finish().map_err(|e| ProjectError::Io(e.to_string()))?;
    }
    Ok(buf)
}

fn enc_npy_i32(vals: &[i32]) -> Result<Vec<u8>, ProjectError> {
    let mut buf = Vec::new();
    {
        let mut w = npyz::WriteOptions::new()
            .default_dtype()
            .shape(&[vals.len() as u64])
            .writer(&mut buf)
            .begin_nd()
            .map_err(|e| ProjectError::Io(e.to_string()))?;
        w.extend(vals.iter().copied())
            .map_err(|e| ProjectError::Io(e.to_string()))?;
        w.finish().map_err(|e| ProjectError::Io(e.to_string()))?;
    }
    Ok(buf)
}

fn dec_npy_f64(bytes: &[u8]) -> Result<Vec<f64>, ProjectError> {
    let npy = npyz::NpyFile::new(Cursor::new(bytes))
        .map_err(|e| ProjectError::Json(format!("bad npy f64: {e}")))?;
    npy.into_vec::<f64>()
        .map_err(|e| ProjectError::Json(format!("bad npy f64 data: {e}")))
}

fn dec_npy_i32(bytes: &[u8]) -> Result<Vec<i32>, ProjectError> {
    let npy = npyz::NpyFile::new(Cursor::new(bytes))
        .map_err(|e| ProjectError::Json(format!("bad npy i32: {e}")))?;
    npy.into_vec::<i32>()
        .map_err(|e| ProjectError::Json(format!("bad npy i32 data: {e}")))
}

fn enc_lead(l: &LeadParams) -> Value {
    json!({
        "kind": l.kind,
        "angle_deg": enc_f64(l.angle_deg),
        "length": enc_f64(l.length),
        "radius": enc_f64(l.radius),
        "at_corner": l.at_corner,
    })
}

fn dec_lead(v: &Value) -> Result<LeadParams, ProjectError> {
    Ok(LeadParams {
        kind: v.get("kind").and_then(Value::as_i64).unwrap_or(0) as i32,
        angle_deg: v.get("angle_deg").map(dec_f64).transpose()?.unwrap_or(90.0),
        length: v.get("length").map(dec_f64).transpose()?.unwrap_or(2.0),
        radius: v.get("radius").map(dec_f64).transpose()?.unwrap_or(1.0),
        at_corner: v.get("at_corner").and_then(Value::as_bool).unwrap_or(false),
    })
}

fn enc_craft(c: &Craft) -> Value {
    let micro_joints: Vec<Value> = c
        .micro_joints
        .iter()
        .map(|j| json!([enc_f64(j.position), enc_f64(j.width)]))
        .collect();
    let cool_points: Vec<Value> = c
        .cool_points
        .iter()
        .map(|cp| match cp {
            CoolPoint::ArcLength(s) => enc_f64(*s),
            CoolPoint::Point(p) => json!({ "$tuple": [enc_f64(p.x), enc_f64(p.y)] }),
        })
        .collect();
    let extra: Map<String, Value> = c
        .extra
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    json!({
        "layer": c.layer,
        "kerf_comp": c.kerf_comp,
        "kerf_width": enc_f64(c.kerf_width),
        "lead_in": enc_lead(&c.lead_in),
        "lead_out": enc_lead(&c.lead_out),
        "micro_joints": micro_joints,
        "joints_auto": c.mj_auto,
        "joint_widths_chf": c.mj_widths,
        "joint_width": c.joint_width.map(enc_f64),
        "cool_points": cool_points,
        "start_param": c.start_param.map(enc_f64),
        "overcut": c.overcut.map(enc_f64),
        "lead_error": c.lead_error,
        "extra": extra,
    })
}

fn dec_craft(v: &Value) -> Result<Craft, ProjectError> {
    let mut c = Craft {
        layer: v.get("layer").and_then(Value::as_i64).unwrap_or(1) as i32,
        kerf_comp: v.get("kerf_comp").and_then(Value::as_i64).unwrap_or(-1) as i32,
        kerf_width: v
            .get("kerf_width")
            .filter(|x| !x.is_null())
            .map(dec_f64)
            .transpose()?
            .unwrap_or(0.0),
        lead_in: v
            .get("lead_in")
            .map(dec_lead)
            .transpose()?
            .unwrap_or_default(),
        lead_out: v
            .get("lead_out")
            .map(dec_lead)
            .transpose()?
            .unwrap_or_default(),
        joint_width: v
            .get("joint_width")
            .filter(|x| !x.is_null())
            .map(dec_f64)
            .transpose()?,
        start_param: v
            .get("start_param")
            .filter(|x| !x.is_null())
            .map(dec_f64)
            .transpose()?,
        overcut: v
            .get("overcut")
            .filter(|x| !x.is_null())
            .map(dec_f64)
            .transpose()?,
        lead_error: v
            .get("lead_error")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        ..Craft::default()
    };
    if let Some(arr) = v.get("micro_joints").and_then(Value::as_array) {
        for j in arr {
            if let Some(pair) = j.as_array()
                && pair.len() >= 2
            {
                c.micro_joints
                    .push(MicroJoint::new(dec_f64(&pair[0])?, dec_f64(&pair[1])?));
            } else {
                c.micro_joints
                    .push(MicroJoint::with_default_width(dec_f64(j)?));
            }
        }
    }
    if let Some(arr) = v.get("joints_auto").and_then(Value::as_array) {
        c.mj_auto = arr
            .iter()
            .filter_map(|x| x.as_u64().map(|u| u as usize))
            .collect();
    }
    if let Some(arr) = v.get("joint_widths_chf").and_then(Value::as_array) {
        let mut ws = Vec::with_capacity(arr.len());
        for item in arr {
            if item.is_null() {
                ws.push(None);
            } else {
                ws.push(Some(dec_f64(item)?));
            }
        }
        c.mj_widths = Some(ws);
    }
    if let Some(arr) = v.get("cool_points").and_then(Value::as_array) {
        for cp in arr {
            if let Some(tup) = cp.get("$tuple").and_then(Value::as_array)
                && tup.len() >= 2
            {
                c.cool_points.push(CoolPoint::Point(Point::new(
                    dec_f64(&tup[0])?,
                    dec_f64(&tup[1])?,
                )));
            } else if let Some(pair) = cp.as_array()
                && pair.len() >= 2
            {
                c.cool_points.push(CoolPoint::Point(Point::new(
                    dec_f64(&pair[0])?,
                    dec_f64(&pair[1])?,
                )));
            } else {
                c.cool_points.push(CoolPoint::ArcLength(dec_f64(cp)?));
            }
        }
    }
    if let Some(ex) = v.get("extra").and_then(Value::as_object) {
        for (k, val) in ex {
            c.extra.insert(k.clone(), unwrap_tagged_floats(val));
        }
    }
    Ok(c)
}

fn enc_segment(s: &Segment) -> Value {
    match s {
        Segment::Line(l) => json!([
            "L",
            enc_f64(l.start.x),
            enc_f64(l.start.y),
            enc_f64(l.end.x),
            enc_f64(l.end.y)
        ]),
        Segment::Arc(a) => json!([
            "A",
            enc_f64(a.start.x),
            enc_f64(a.start.y),
            enc_f64(a.end.x),
            enc_f64(a.end.y),
            enc_f64(a.center.x),
            enc_f64(a.center.y),
            a.ccw
        ]),
    }
}

fn dec_segment(v: &Value) -> Result<Segment, ProjectError> {
    let arr = v
        .as_array()
        .ok_or_else(|| ProjectError::Json("segment must be an array".to_string()))?;
    let tag = arr.first().and_then(Value::as_str).unwrap_or("");
    match tag {
        "L" if arr.len() >= 5 => Ok(Segment::Line(Line::new(
            Point::new(dec_f64(&arr[1])?, dec_f64(&arr[2])?),
            Point::new(dec_f64(&arr[3])?, dec_f64(&arr[4])?),
        ))),
        "A" if arr.len() >= 8 => Ok(Segment::Arc(ModelArc::new(
            Point::new(dec_f64(&arr[1])?, dec_f64(&arr[2])?),
            Point::new(dec_f64(&arr[3])?, dec_f64(&arr[4])?),
            Point::new(dec_f64(&arr[5])?, dec_f64(&arr[6])?),
            arr[7].as_bool().unwrap_or(true),
        ))),
        "G" if arr.len() >= 3 => {
            let kind = arr[1].as_str().unwrap_or("");
            let pts = arr[2]
                .as_array()
                .ok_or_else(|| ProjectError::Json("G segment missing points".to_string()))?;
            let get_pt = |item: &Value| -> Result<Point, ProjectError> {
                let coords = item
                    .get("$tuple")
                    .and_then(Value::as_array)
                    .or_else(|| item.as_array())
                    .ok_or_else(|| ProjectError::Json("bad point in G segment".to_string()))?;
                if coords.len() < 2 {
                    return Err(ProjectError::Json("short point in G segment".to_string()));
                }
                Ok(Point::new(dec_f64(&coords[0])?, dec_f64(&coords[1])?))
            };
            match kind {
                "Line" if pts.len() >= 2 => {
                    Ok(Segment::Line(Line::new(get_pt(&pts[0])?, get_pt(&pts[1])?)))
                }
                "Arc" if pts.len() >= 4 => Ok(Segment::Arc(ModelArc::new(
                    get_pt(&pts[0])?,
                    get_pt(&pts[1])?,
                    get_pt(&pts[2])?,
                    pts[3].as_bool().unwrap_or(true),
                ))),
                _ => Err(ProjectError::Json(format!("unknown G segment kind {kind}"))),
            }
        }
        _ => Err(ProjectError::Json(format!("invalid segment: {v}"))),
    }
}

fn enc_glyph(g: &Glyph) -> Value {
    let data = serde_json::to_value(&g.data).unwrap_or_else(|_| json!({}));
    let mut obj = Map::new();
    obj.insert("kind".to_string(), json!(g.kind.code()));
    obj.insert("data".to_string(), data);
    obj.insert("dir".to_string(), json!(g.dir));
    if !g.extra.is_empty() {
        let extra: Map<String, Value> = g
            .extra
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        obj.insert("extra".to_string(), Value::Object(extra));
    }
    Value::Object(obj)
}

fn dec_glyph(v: &Value) -> Option<Glyph> {
    let kind_code = v.get("kind").and_then(Value::as_i64)? as i32;
    let kind = GlyphKind::from_i32(kind_code)?;
    let dir = v.get("dir").and_then(Value::as_i64).unwrap_or(1) as i32;
    let data: GlyphData = serde_json::from_value(v.get("data").cloned()?).ok()?;
    let mut extra = IndexMap::new();
    if let Some(ex) = v.get("extra").and_then(Value::as_object) {
        for (k, val) in ex {
            extra.insert(k.clone(), unwrap_tagged_floats(val));
        }
    }
    Some(Glyph {
        kind,
        data,
        dir,
        extra,
    })
}

fn enc_document(
    doc: &Document,
    blobs: &mut IndexMap<String, Vec<u8>>,
    strip_chf: bool,
) -> Result<Value, ProjectError> {
    let mut layers = Vec::with_capacity(doc.layers.len());
    for (&k, lp) in &doc.layers {
        let pierce: Map<String, Value> = lp
            .pierce
            .iter()
            .map(|(pk, pv)| (pk.clone(), pv.clone()))
            .collect();
        let params: Map<String, Value> = lp
            .params
            .iter()
            .map(|(pk, pv)| (pk.clone(), enc_f64(*pv)))
            .collect();
        let extra: Map<String, Value> = lp
            .extra
            .iter()
            .map(|(ek, ev)| (ek.clone(), ev.clone()))
            .collect();
        let mut lo = json!({
            "index": lp.index,
            "color": lp.color,
            "speed": enc_f64(lp.speed),
            "power_pct": enc_f64(lp.power_pct),
            "frequency_hz": enc_f64(lp.frequency_hz),
            "duty_pct": enc_f64(lp.duty_pct),
            "gas": lp.gas,
            "gas_pressure": enc_f64(lp.gas_pressure),
            "cut_height": enc_f64(lp.cut_height),
            "pierce": pierce,
            "extra": extra,
            "key": k,
        });
        if !params.is_empty()
            && let Some(obj) = lo.as_object_mut()
        {
            obj.insert("params".to_string(), Value::Object(params));
        }
        layers.push(lo);
    }

    let mut put_blob = |bytes: Vec<u8>, ext: &str| -> String {
        let name = format!("blobs/{:05}.{ext}", blobs.len());
        blobs.insert(name.clone(), bytes);
        name
    };

    let mut parts = Vec::with_capacity(doc.parts.len());
    for (i, p) in doc.parts.iter().enumerate() {
        let mut contours = Vec::with_capacity(p.contours.len());
        for c in &p.contours {
            let mut co = Map::new();
            co.insert("closed".to_string(), Value::Bool(c.closed));
            co.insert(
                "segments".to_string(),
                Value::Array(c.segments.iter().map(enc_segment).collect()),
            );
            if let Some(layer) = c.layer {
                co.insert("layer".to_string(), json!(layer));
            }
            if let Some(cr) = &c.craft {
                co.insert("craft".to_string(), enc_craft(cr));
            }
            if let Some(gs) = &c.glyphs {
                co.insert(
                    "glyphs".to_string(),
                    Value::Array(gs.iter().map(enc_glyph).collect()),
                );
                co.insert(
                    "glyphs_current".to_string(),
                    Value::Bool(c.glyphs_current()),
                );
            }
            let ex: Map<String, Value> = c
                .extra
                .iter()
                .filter(|(k, _)| !strip_chf || !CHF_CONTOUR_KEYS.contains(&k.as_str()))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            if !ex.is_empty() {
                co.insert("extra".to_string(), Value::Object(ex));
            }
            contours.push(Value::Object(co));
        }

        let mut po = Map::new();
        po.insert("name".to_string(), Value::String(p.name.clone()));
        po.insert("selected".to_string(), Value::Bool(p.selected));
        if let Some(layer) = p.layer {
            po.insert("layer".to_string(), json!(layer));
        }
        po.insert("craft".to_string(), enc_craft(&p.craft));
        po.insert("contours".to_string(), Value::Array(contours));
        if strip_chf && p.extra.contains_key("chf") {
            po.insert("chf_graph".to_string(), json!(i));
        }
        if let Some(r) = &p.raster {
            let x0 = put_blob(enc_npy_f64(&r.x0)?, "npy");
            let x1 = put_blob(enc_npy_f64(&r.x1)?, "npy");
            let row = put_blob(enc_npy_i32(&r.row)?, "npy");
            let row_y = put_blob(enc_npy_f64(&r.row_y)?, "npy");
            let power = put_blob(enc_npy_i32(&r.power)?, "npy");
            let params: Map<String, Value> = r
                .params
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            po.insert(
                "raster".to_string(),
                json!({
                    "x0": x0,
                    "x1": x1,
                    "row": row,
                    "row_y": row_y,
                    "power": power,
                    "rho": r.rho,
                    "overscan": enc_f64(r.overscan),
                    "direction": r.direction,
                    "params": params,
                    "frame": [
                        enc_f64(r.frame.min.x),
                        enc_f64(r.frame.min.y),
                        enc_f64(r.frame.max.x),
                        enc_f64(r.frame.max.y),
                    ],
                }),
            );
        }
        let ex: Map<String, Value> = p
            .extra
            .iter()
            .filter(|(k, _)| !strip_chf || !CHF_PART_KEYS.contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        if !ex.is_empty() {
            po.insert("extra".to_string(), Value::Object(ex));
        }
        parts.push(Value::Object(po));
    }

    let doc_extra: Map<String, Value> = doc
        .extra
        .iter()
        .filter(|(k, _)| !strip_chf || !CHF_DOC_KEYS.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

    Ok(json!({
        "version": doc.version,
        "layers": layers,
        "parts": parts,
        "extra": doc_extra,
    }))
}

fn dec_document(
    ddoc: &Value,
    members: &IndexMap<String, Vec<u8>>,
) -> Result<Document, ProjectError> {
    let mut layers = IndexMap::new();
    if let Some(arr) = ddoc.get("layers").and_then(Value::as_array) {
        for ld in arr {
            let idx = ld.get("index").and_then(Value::as_i64).unwrap_or(1) as i32;
            let key = ld
                .get("key")
                .and_then(Value::as_i64)
                .map(|k| k as i32)
                .unwrap_or(idx);
            let mut lp = LayerParams::new(idx);
            if let Some(s) = ld.get("color").and_then(Value::as_str) {
                lp.color = s.to_string();
            }
            if let Some(v) = ld.get("speed") {
                lp.speed = dec_f64(v)?;
            }
            if let Some(v) = ld.get("power_pct") {
                lp.power_pct = dec_f64(v)?;
            }
            if let Some(v) = ld.get("frequency_hz") {
                lp.frequency_hz = dec_f64(v)?;
            }
            if let Some(v) = ld.get("duty_pct") {
                lp.duty_pct = dec_f64(v)?;
            }
            if let Some(v) = ld.get("gas").and_then(Value::as_i64) {
                lp.gas = v as i32;
            }
            if let Some(v) = ld.get("gas_pressure") {
                lp.gas_pressure = dec_f64(v)?;
            }
            if let Some(v) = ld.get("cut_height") {
                lp.cut_height = dec_f64(v)?;
            }
            if let Some(pobj) = ld.get("pierce").and_then(Value::as_object) {
                for (pk, pv) in pobj {
                    lp.pierce.insert(pk.clone(), unwrap_tagged_floats(pv));
                }
            }
            if let Some(pobj) = ld.get("params").and_then(Value::as_object) {
                for (pk, pv) in pobj {
                    lp.params.insert(pk.clone(), dec_f64(pv)?);
                }
            }
            if let Some(eobj) = ld.get("extra").and_then(Value::as_object) {
                for (ek, ev) in eobj {
                    lp.extra.insert(ek.clone(), unwrap_tagged_floats(ev));
                }
            }
            layers.insert(key, lp);
        }
    }

    let mut parts = Vec::new();
    if let Some(arr) = ddoc.get("parts").and_then(Value::as_array) {
        for pd in arr {
            let name = pd
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let selected = pd.get("selected").and_then(Value::as_bool).unwrap_or(false);
            let craft = pd
                .get("craft")
                .map(dec_craft)
                .transpose()?
                .unwrap_or_default();
            let mut contours = Vec::new();
            if let Some(carr) = pd.get("contours").and_then(Value::as_array) {
                for cd in carr {
                    let closed = cd.get("closed").and_then(Value::as_bool).unwrap_or(true);
                    let mut segs = Vec::new();
                    if let Some(sarr) = cd.get("segments").and_then(Value::as_array) {
                        for sd in sarr {
                            segs.push(dec_segment(sd)?);
                        }
                    }
                    let mut c = Contour::new(segs, closed);
                    c.layer = cd.get("layer").and_then(Value::as_i64).map(|x| x as i32);
                    if let Some(cr) = cd.get("craft")
                        && !cr.is_null()
                    {
                        c.craft = Some(dec_craft(cr)?);
                    }
                    if let Some(gs) = cd.get("glyphs").and_then(Value::as_array) {
                        let parsed: Vec<Glyph> = gs.iter().filter_map(dec_glyph).collect();
                        if cd
                            .get("glyphs_current")
                            .and_then(Value::as_bool)
                            .unwrap_or(false)
                        {
                            c.set_source_glyphs(parsed);
                        } else {
                            c.glyphs = Some(parsed);
                        }
                    }
                    if let Some(ex) = cd.get("extra").and_then(Value::as_object) {
                        for (k, v) in ex {
                            c.extra.insert(k.clone(), unwrap_tagged_floats(v));
                        }
                    }
                    contours.push(c);
                }
            }
            let mut p = Part::new(name, contours, craft);
            p.selected = selected;
            p.layer = pd.get("layer").and_then(Value::as_i64).map(|x| x as i32);
            if let Some(ex) = pd.get("extra").and_then(Value::as_object) {
                for (k, v) in ex {
                    p.extra.insert(k.clone(), unwrap_tagged_floats(v));
                }
            }
            if let Some(rd) = pd.get("raster").and_then(Value::as_object) {
                let get_blob = |k: &str| -> Result<&[u8], ProjectError> {
                    let bname = rd
                        .get(k)
                        .and_then(Value::as_str)
                        .ok_or_else(|| ProjectError::Json(format!("missing raster key {k}")))?;
                    members
                        .get(bname)
                        .map(Vec::as_slice)
                        .ok_or_else(|| ProjectError::Json(format!("missing blob {bname}")))
                };
                let x0 = dec_npy_f64(get_blob("x0")?)?;
                let x1 = dec_npy_f64(get_blob("x1")?)?;
                let row = dec_npy_i32(get_blob("row")?)?;
                let row_y = dec_npy_f64(get_blob("row_y")?)?;
                let power = dec_npy_i32(get_blob("power")?)?;
                let mut re = RasterEngravingData::new(x0, x1, row, row_y, power)
                    .map_err(|e| ProjectError::Json(e.to_string()))?;
                re.rho = rd.get("rho").and_then(Value::as_i64).map(|x| x as i32);
                if let Some(ov) = rd.get("overscan") {
                    re.overscan = dec_f64(ov)?;
                }
                if let Some(dir) = rd.get("direction").and_then(Value::as_str) {
                    re.direction = dir.to_string();
                }
                if let Some(pobj) = rd.get("params").and_then(Value::as_object) {
                    for (k, v) in pobj {
                        re.params.insert(k.clone(), unwrap_tagged_floats(v));
                    }
                }
                if let Some(farr) = rd.get("frame").and_then(Value::as_array)
                    && farr.len() == 4
                {
                    re.frame = rslaser_model::BBox::from_coords(
                        dec_f64(&farr[0])?,
                        dec_f64(&farr[1])?,
                        dec_f64(&farr[2])?,
                        dec_f64(&farr[3])?,
                    );
                }
                p.raster = Some(re);
            }
            parts.push(p);
        }
    }

    let mut doc = Document::new(parts, layers);
    doc.version = ddoc.get("version").and_then(Value::as_i64).unwrap_or(9) as i32;
    if let Some(ex) = ddoc.get("extra").and_then(Value::as_object) {
        for (k, v) in ex {
            doc.extra.insert(k.clone(), unwrap_tagged_floats(v));
        }
    }
    Ok(doc)
}

fn manifest_for(members: &IndexMap<String, Vec<u8>>, version: i32, sections: Vec<String>) -> Value {
    let mut files = Map::new();
    let mut keys: Vec<&String> = members
        .keys()
        .filter(|k| k.as_str() != "manifest.json" && k.as_str() != "mimetype")
        .collect();
    keys.sort();
    for k in keys {
        let data = &members[k];
        files.insert(
            k.clone(),
            json!({
                "sha256": sha256_hex(data),
                "size": data.len(),
            }),
        );
    }
    json!({
        "format": "rslaser-project",
        "version": version,
        "files": files,
        "app": "rslaser-rust",
        "sections": sections,
        "chf": Value::Null,
        "dropped": [],
    })
}

/// Load a `.rsz` archive from bytes with zip-bomb enforcement.
pub fn load_project_bytes(bytes: &[u8], limits: &ZipLimits) -> Result<Project, ProjectError> {
    let mut archive =
        ZipArchive::new(Cursor::new(bytes)).map_err(|e| ProjectError::Zip(e.to_string()))?;
    if archive.len() > limits.max_members {
        return Err(ProjectError::LimitExceeded(format!(
            "archive has {} members (> {})",
            archive.len(),
            limits.max_members
        )));
    }

    let mut name_to_idx: IndexMap<String, usize> = IndexMap::new();
    let mut declared_total = 0u64;
    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .map_err(|e| ProjectError::Zip(e.to_string()))?;
        let name = entry
            .name()
            .map_err(|e| ProjectError::Zip(e.to_string()))?
            .to_string();
        if name.starts_with('/') || name.split('/').any(|s| s == "..") {
            return Err(ProjectError::Zip(format!("unsafe member name: {name}")));
        }
        if !entry.is_dir() {
            let sz = entry.size();
            if sz > limits.max_member_bytes {
                return Err(ProjectError::LimitExceeded(format!(
                    "member {name} exceeds max_member_bytes ({})",
                    limits.max_member_bytes
                )));
            }
            declared_total = declared_total.saturating_add(sz);
            if declared_total > limits.max_total_bytes {
                return Err(ProjectError::LimitExceeded(format!(
                    "total archive bytes exceed max_total_bytes ({})",
                    limits.max_total_bytes
                )));
            }
            name_to_idx.insert(name, i);
        }
    }

    let mut total_read = 0u64;
    let mut members: IndexMap<String, Vec<u8>> = IndexMap::new();

    for meta in ["mimetype", "manifest.json"] {
        if let Some(&idx) = name_to_idx.get(meta) {
            let (name, data) = read_zip_member(&mut archive, idx, limits, &mut total_read, None)?;
            members.insert(name, data);
        }
    }

    if let Some(mt) = members.get("mimetype")
        && mt.as_slice() != RSZ_MIMETYPE
    {
        return Err(ProjectError::BadMimetype);
    }

    if !members.contains_key("manifest.json") {
        if let Some(&idx) = name_to_idx.get("project.json") {
            let (_, proj_raw) = read_zip_member(&mut archive, idx, limits, &mut total_read, None)?;
            let v0 = decode_tagged_json(&proj_raw)?;
            let fv = v0
                .get("format_version")
                .and_then(Value::as_i64)
                .unwrap_or(-1);
            if fv != 0 {
                return Err(ProjectError::UnsupportedVersion(fv as i32));
            }
            let migrated = migrate_v0_to_v1(&v0)?;
            let ddoc = migrated
                .get("document")
                .ok_or_else(|| ProjectError::Schema("migrated v0 missing document".to_string()))?;
            // Also read any blobs/* present in archive.
            let blob_keys: Vec<(String, usize)> = name_to_idx
                .iter()
                .filter(|(k, _)| k.starts_with("blobs/"))
                .map(|(k, &i)| (k.clone(), i))
                .collect();
            for (_, bidx) in blob_keys {
                let (bname, bdata) =
                    read_zip_member(&mut archive, bidx, limits, &mut total_read, None)?;
                members.insert(bname, bdata);
            }
            let doc = dec_document(ddoc, &members)?;
            let mut project = Project::new(doc);
            if let Some(secs) = migrated.get("sections").and_then(Value::as_object) {
                for (k, v) in secs {
                    if k == "technology" {
                        if let Some(tobj) = v.as_object() {
                            for (tk, tv) in tobj {
                                project.technology.insert(tk.clone(), tv.clone());
                            }
                        }
                    } else {
                        project.sections.insert(k.clone(), v.clone());
                    }
                }
            }
            return Ok(project);
        }
        // Enforce streaming limits across remaining entries even when manifest.json is missing
        // (protects against forged zip headers).
        let remaining: Vec<usize> = name_to_idx
            .iter()
            .filter(|(k, _)| !members.contains_key(*k))
            .map(|(_, &i)| i)
            .collect();
        for idx in remaining {
            let _ = read_zip_member(&mut archive, idx, limits, &mut total_read, None)?;
        }
        return Err(ProjectError::Zip("missing manifest.json".to_string()));
    }

    let man = decode_tagged_json(&members["manifest.json"])?;
    validate_schema(&manifest_schema(), &man)?;
    let version = man.get("version").and_then(Value::as_i64).unwrap_or(-1) as i32;
    if version > PROJECT_VERSION {
        return Err(ProjectError::UnsupportedVersion(version));
    }

    let files_obj = man
        .get("files")
        .and_then(Value::as_object)
        .ok_or_else(|| ProjectError::Schema("manifest missing files".to_string()))?;

    let mut claimed_total = 0u64;
    for finfo in files_obj.values() {
        let sz = finfo.get("size").and_then(Value::as_u64).unwrap_or(0);
        claimed_total = claimed_total.saturating_add(sz);
    }
    if claimed_total > limits.max_total_bytes {
        return Err(ProjectError::LimitExceeded(format!(
            "manifest claims {claimed_total} bytes (> {})",
            limits.max_total_bytes
        )));
    }

    for (fname, finfo) in files_obj {
        if let Some(&idx) = name_to_idx.get(fname) {
            let exp_size = finfo.get("size").and_then(Value::as_u64);
            let (_, data) = read_zip_member(&mut archive, idx, limits, &mut total_read, exp_size)?;
            let exp_sha = finfo.get("sha256").and_then(Value::as_str).unwrap_or("");
            if Some(data.len() as u64) != exp_size || sha256_hex(&data) != exp_sha {
                return Err(ProjectError::Zip(format!(
                    "checksum mismatch for member {fname}"
                )));
            }
            members.insert(fname.clone(), data);
        } else {
            return Err(ProjectError::Zip(format!(
                "missing member listed in manifest: {fname}"
            )));
        }
    }

    let ddoc_raw = members
        .get("document.json")
        .ok_or_else(|| ProjectError::Zip("missing document.json".to_string()))?;
    let ddoc = decode_tagged_json(ddoc_raw)?;
    validate_schema(&document_schema(), &ddoc)?;
    let mut doc = dec_document(&ddoc, &members)?;

    // Graft opaque .chf records back if present and codec is available.
    if let Some(chf_member) = man
        .get("chf")
        .and_then(|c| c.get("member"))
        .and_then(Value::as_str)
        && let Some(chf_bytes) = members.get(chf_member)
        && let Ok(cdoc) = rslaser_parity_ports::chf::loads_chf(chf_bytes)
    {
        if let Some(parts_arr) = ddoc.get("parts").and_then(Value::as_array) {
            for (p, pd) in doc.parts.iter_mut().zip(parts_arr.iter()) {
                if let Some(g) = pd.get("chf_graph").and_then(Value::as_u64)
                    && let Some(src) = cdoc.parts.get(g as usize)
                    && src.contours.len() == p.contours.len()
                {
                    for &k in CHF_PART_KEYS {
                        if let Some(v) = src.extra.get(k) {
                            p.extra.insert(k.to_string(), v.clone());
                        }
                    }
                    for (c, sc) in p.contours.iter_mut().zip(src.contours.iter()) {
                        for &k in CHF_CONTOUR_KEYS {
                            if let Some(v) = sc.extra.get(k) {
                                c.extra.insert(k.to_string(), v.clone());
                            }
                        }
                    }
                }
            }
        }
        for &k in CHF_DOC_KEYS {
            if let Some(v) = cdoc.extra.get(k) {
                doc.extra.insert(k.to_string(), v.clone());
            }
        }
    }

    let mut technology = IndexMap::new();
    let mut sections = IndexMap::new();
    let mut sec_keys: Vec<&String> = members
        .keys()
        .filter(|k| k.starts_with("sections/") && k.ends_with(".json"))
        .collect();
    sec_keys.sort();
    for k in sec_keys {
        let sec_name = &k["sections/".len()..k.len() - ".json".len()];
        let val = decode_tagged_json(&members[k])?;
        if sec_name == "technology" {
            if let Some(obj) = val.as_object() {
                for (tk, tv) in obj {
                    technology.insert(tk.clone(), tv.clone());
                }
            }
        } else {
            sections.insert(sec_name.to_string(), val);
        }
    }

    Ok(Project {
        document: doc,
        technology,
        sections,
        version: PROJECT_VERSION,
    })
}

/// Serialize a [`Project`] to `.rsz` bytes (`mimetype` stored uncompressed as first entry).
pub fn save_project_bytes(project: &Project) -> Result<Vec<u8>, ProjectError> {
    let has_chf = project.document.extra.contains_key("chf")
        || project
            .document
            .parts
            .iter()
            .any(|p| p.extra.contains_key("chf"));
    let chf_bytes_opt = if has_chf {
        rslaser_parity_ports::chf::dumps_chf(&project.document, project.document.version).ok()
    } else {
        None
    };

    let mut blobs: IndexMap<String, Vec<u8>> = IndexMap::new();
    let ddoc = enc_document(&project.document, &mut blobs, chf_bytes_opt.is_some())?;
    let mut members: IndexMap<String, Vec<u8>> = IndexMap::new();
    members.insert("mimetype".to_string(), RSZ_MIMETYPE.to_vec());

    let mut chf_info = Value::Null;
    if let Some(chf_bytes) = chf_bytes_opt {
        members.insert("chf/records.chf".to_string(), chf_bytes);
        chf_info = json!({ "member": "chf/records.chf", "version": project.document.version });
    }

    members.insert("document.json".to_string(), encode_tagged_json(&ddoc)?);

    let mut sec_names = Vec::new();
    if !project.technology.is_empty() {
        let tech_val: Map<String, Value> = project
            .technology
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        members.insert(
            "sections/technology.json".to_string(),
            encode_tagged_json(&Value::Object(tech_val))?,
        );
        sec_names.push("technology".to_string());
    }
    for (name, val) in &project.sections {
        if !name
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '-')
        {
            return Err(ProjectError::Json(format!("bad section name: {name}")));
        }
        members.insert(format!("sections/{name}.json"), encode_tagged_json(val)?);
        sec_names.push(name.clone());
    }
    sec_names.sort();

    for (bname, bdata) in blobs {
        members.insert(bname, bdata);
    }

    let mut man = manifest_for(&members, PROJECT_VERSION, sec_names);
    if !chf_info.is_null() {
        man["chf"] = chf_info;
    }
    members.insert("manifest.json".to_string(), encode_tagged_json(&man)?);

    let mut buf = Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut buf);
        // First entry MUST be uncompressed `mimetype`.
        zw.start_file(
            "mimetype",
            SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
        )
        .map_err(|e| ProjectError::Zip(e.to_string()))?;
        zw.write_all(RSZ_MIMETYPE)
            .map_err(|e| ProjectError::Zip(e.to_string()))?;

        let mut ordered: Vec<String> = vec!["manifest.json".to_string()];
        let mut rest: Vec<String> = members
            .keys()
            .filter(|k| k.as_str() != "mimetype" && k.as_str() != "manifest.json")
            .cloned()
            .collect();
        rest.sort();
        ordered.extend(rest);

        for name in ordered {
            let data = &members[&name];
            let method = if name.ends_with(".npy") && data.len() < 256 {
                CompressionMethod::Stored
            } else {
                CompressionMethod::Deflated
            };
            zw.start_file(
                &name,
                SimpleFileOptions::default().compression_method(method),
            )
            .map_err(|e| ProjectError::Zip(e.to_string()))?;
            zw.write_all(data)
                .map_err(|e| ProjectError::Zip(e.to_string()))?;
        }
        zw.finish().map_err(|e| ProjectError::Zip(e.to_string()))?;
    }
    Ok(buf.into_inner())
}

/// Load a `.rsz` file from disk using default [`ZipLimits`].
pub fn load_project(path: &Path) -> Result<Project, ProjectError> {
    let bytes = std::fs::read(path).map_err(|e| ProjectError::Io(e.to_string()))?;
    load_project_bytes(&bytes, &ZipLimits::default())
}

/// Atomically save a `.rsz` file via `tempfile::NamedTempFile` in the target directory.
pub fn save_project(path: &Path, project: &Project) -> Result<(), ProjectError> {
    let bytes = save_project_bytes(project)?;
    atomic_write(path, &bytes)
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), ProjectError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|e| ProjectError::Io(e.to_string()))?;
    let mut tmp = NamedTempFile::new_in(parent).map_err(|e| ProjectError::Io(e.to_string()))?;
    tmp.write_all(bytes)
        .map_err(|e| ProjectError::Io(e.to_string()))?;
    tmp.as_file()
        .sync_all()
        .map_err(|e| ProjectError::Io(e.to_string()))?;
    tmp.persist(path)
        .map_err(|e| ProjectError::Io(e.error.to_string()))?;
    Ok(())
}

/// Rotating autosave manager writing `.rsz` snapshots atomically.
#[derive(Debug, Clone)]
pub struct Autosave {
    pub dir: PathBuf,
    pub keep: usize,
}

impl Autosave {
    pub fn new(dir: PathBuf, keep: usize) -> Self {
        Self { dir, keep }
    }

    fn list_snapshots(&self) -> Result<Vec<PathBuf>, ProjectError> {
        if !self.dir.exists() {
            return Ok(Vec::new());
        }
        let mut files = Vec::new();
        for entry in std::fs::read_dir(&self.dir).map_err(|e| ProjectError::Io(e.to_string()))? {
            let entry = entry.map_err(|e| ProjectError::Io(e.to_string()))?;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) == Some("rsz") {
                files.push(path);
            }
        }
        files.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
        Ok(files)
    }

    pub fn write_snapshot(&self, project: &Project) -> Result<PathBuf, ProjectError> {
        std::fs::create_dir_all(&self.dir).map_err(|e| ProjectError::Io(e.to_string()))?;
        let existing = self.list_snapshots()?;
        let max_disk = existing
            .iter()
            .filter_map(|p| {
                p.file_stem()
                    .and_then(|s| s.to_str())
                    .and_then(|s| s.strip_prefix("autosave-"))
                    .and_then(|n| n.parse::<u64>().ok())
            })
            .max()
            .unwrap_or(0);
        let next_atomic = AUTOSAVE_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
        let seq = max_disk.saturating_add(1).max(next_atomic);
        let path = self.dir.join(format!("autosave-{seq:06}.rsz"));
        save_project(&path, project)?;

        if self.keep > 0 {
            let all = self.list_snapshots()?;
            if all.len() > self.keep {
                let to_drop = all.len() - self.keep;
                for old in &all[..to_drop] {
                    let _ = std::fs::remove_file(old);
                }
            }
        }
        Ok(path)
    }

    pub fn latest(&self) -> Result<Option<PathBuf>, ProjectError> {
        let mut all = self.list_snapshots()?;
        Ok(all.pop())
    }
}
