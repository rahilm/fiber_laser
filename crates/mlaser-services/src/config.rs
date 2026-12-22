//! `ConfigService`: loads all 1,219 typed descriptors (1,040 registry + 112 app + 67 plugin
//! settings in `ui_services_catalog.json`), validates ranges/units, persists JSON atomically,
//! imports/exports XML, and builds `mlaser_cam_nc::nc::Machine`.

use indexmap::IndexMap;
use mlaser_cam_nc::nc::Machine;
use mlaser_formats_cad::params::XmlParamFile;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Write;
use std::path::Path;
use tempfile::NamedTempFile;
use thiserror::Error;

/// Total expected catalog descriptor count (`ui_services_catalog.json`).
pub const EXPECTED_CATALOG_COUNT: usize = 1_219;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("xml error: {0}")]
    Xml(String),
    #[error("unknown config key: {0}")]
    UnknownKey(String),
    #[error("validation failed for '{key}': {reason}")]
    Validation { key: String, reason: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingKind {
    Bool,
    Int,
    Float,
    Str,
    Enum,
    List,
    Dict,
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingDescriptor {
    pub key: String,
    pub kind: String,
    pub default: Value,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub section: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub home: String,
    #[serde(default)]
    pub file: String,
    #[serde(default)]
    pub unit: String,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default)]
    pub live: bool,
}

/// Permissive raw descriptor allowing `null` strings inside `ui_services_catalog.json`.
#[derive(Deserialize)]
struct RawSettingDescriptor {
    key: String,
    kind: String,
    #[serde(default)]
    default: Value,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    section: Option<String>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    home: Option<String>,
    #[serde(default)]
    file: Option<String>,
    #[serde(default)]
    unit: Option<String>,
    #[serde(default)]
    min: Option<f64>,
    #[serde(default)]
    max: Option<f64>,
    #[serde(default)]
    options: Option<Vec<String>>,
    #[serde(default)]
    live: Option<bool>,
}

impl From<RawSettingDescriptor> for SettingDescriptor {
    fn from(r: RawSettingDescriptor) -> Self {
        Self {
            key: r.key,
            kind: r.kind,
            default: r.default,
            label: r.label.unwrap_or_default(),
            section: r.section.unwrap_or_default(),
            source: r.source.unwrap_or_default(),
            home: r.home.unwrap_or_default(),
            file: r.file.unwrap_or_default(),
            unit: r.unit.unwrap_or_default(),
            min: r.min,
            max: r.max,
            options: r.options.unwrap_or_default(),
            live: r.live.unwrap_or(false),
        }
    }
}

fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<(), ConfigError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| ConfigError::Io(e.error))?;
    Ok(())
}

fn parse_xml_value(raw: &str, desc: &SettingDescriptor) -> Result<Value, ConfigError> {
    let trimmed = raw.trim();
    match desc.kind.as_str() {
        "bool" => {
            let b = match trimmed.to_ascii_lowercase().as_str() {
                "1" | "true" | "yes" | "on" => true,
                "0" | "false" | "no" | "off" => false,
                _ => {
                    return Err(ConfigError::Validation {
                        key: desc.key.clone(),
                        reason: format!("invalid bool '{trimmed}'"),
                    });
                }
            };
            Ok(Value::Bool(b))
        }
        "int" | "enum" => {
            if let Ok(i) = trimmed.parse::<i64>() {
                Ok(Value::Number(i.into()))
            } else if desc.kind == "enum" && desc.options.iter().any(|o| o == trimmed) {
                Ok(Value::String(trimmed.to_string()))
            } else if let Ok(f) = trimmed.parse::<f64>()
                && f.is_finite()
                && f.fract() == 0.0
            {
                Ok(Value::Number((f as i64).into()))
            } else {
                Err(ConfigError::Validation {
                    key: desc.key.clone(),
                    reason: format!("invalid {} '{trimmed}'", desc.kind),
                })
            }
        }
        "float" => {
            let f = trimmed
                .parse::<f64>()
                .map_err(|_| ConfigError::Validation {
                    key: desc.key.clone(),
                    reason: format!("invalid float '{trimmed}'"),
                })?;
            let n = serde_json::Number::from_f64(f).ok_or_else(|| ConfigError::Validation {
                key: desc.key.clone(),
                reason: format!("non-finite float '{trimmed}'"),
            })?;
            Ok(Value::Number(n))
        }
        "json" | "list" | "dict" => serde_json::from_str(trimmed).map_err(ConfigError::Json),
        _ => Ok(Value::String(raw.to_string())),
    }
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

fn format_xml_value(value: &Value, kind: &str) -> String {
    match value {
        Value::Bool(b) => {
            if kind == "bool" {
                if *b { "1" } else { "0" }.to_string()
            } else {
                b.to_string()
            }
        }
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Central typed configuration store backing machine profiles, UI settings, and plugins.
#[derive(Debug, Clone, Default)]
pub struct ConfigService {
    descriptors: IndexMap<String, SettingDescriptor>,
    values: IndexMap<String, Value>,
    profile: String,
}

impl ConfigService {
    pub fn new(profile: impl Into<String>) -> Self {
        Self {
            descriptors: IndexMap::new(),
            values: IndexMap::new(),
            profile: profile.into(),
        }
    }

    /// Load schema descriptors from `ui_services_catalog.json`'s `config_schema` array
    /// or a standalone JSON array of [`SettingDescriptor`].
    pub fn load_catalog_json(json_bytes: &[u8]) -> Result<Self, ConfigError> {
        let root: Value = serde_json::from_slice(json_bytes)?;
        let array_val = match root {
            Value::Array(arr) => Value::Array(arr),
            Value::Object(mut map) => {
                map.remove("config_schema")
                    .ok_or_else(|| ConfigError::Validation {
                        key: "config_schema".to_string(),
                        reason: "missing 'config_schema' array".to_string(),
                    })?
            }
            _ => {
                return Err(ConfigError::Validation {
                    key: "config_schema".to_string(),
                    reason: "expected JSON object or array".to_string(),
                });
            }
        };
        let raw_list: Vec<RawSettingDescriptor> = serde_json::from_value(array_val)?;
        let mut svc = Self::new("params");
        for raw in raw_list {
            svc.register(SettingDescriptor::from(raw));
        }
        Ok(svc)
    }

    pub fn profile(&self) -> &str {
        &self.profile
    }

    pub fn len(&self) -> usize {
        self.descriptors.len()
    }

    pub fn is_empty(&self) -> bool {
        self.descriptors.is_empty()
    }

    pub fn descriptor(&self, key: &str) -> Option<&SettingDescriptor> {
        self.descriptors.get(key)
    }

    pub fn descriptors(&self) -> impl Iterator<Item = &SettingDescriptor> {
        self.descriptors.values()
    }

    pub fn register(&mut self, desc: SettingDescriptor) {
        let default = desc.default.clone();
        let key = desc.key.clone();
        self.values.entry(key.clone()).or_insert(default);
        self.descriptors.insert(key, desc);
    }

    /// Register non-secret Onshape plugin configuration descriptors (preserving
    /// [`EXPECTED_CATALOG_COUNT`] for standalone `load_catalog_json`).
    /// Secrets (`onshape.access_key`, `onshape.secret_key`) live in `mlaser_notify::SecretStore`.
    pub fn register_onshape_defaults(&mut self) {
        let make = |key: &str, kind: &str, default: Value, label: &str, options: Vec<&str>| {
            SettingDescriptor {
                key: key.to_string(),
                kind: kind.to_string(),
                default,
                label: label.to_string(),
                section: "onshape".to_string(),
                source: "plugin".to_string(),
                home: "Plugins".to_string(),
                file: String::new(),
                unit: String::new(),
                min: None,
                max: None,
                options: options.into_iter().map(str::to_string).collect(),
                live: true,
            }
        };
        let descs = [
            make(
                "onshape.base_url",
                "str",
                Value::String("https://cad.onshape.com".to_string()),
                "Onshape server URL",
                vec![],
            ),
            make(
                "onshape.api_version",
                "str",
                Value::String("v6".to_string()),
                "Onshape REST API version",
                vec![],
            ),
            make(
                "onshape.auth_mode",
                "str",
                Value::String("hmac_sha256".to_string()),
                "Onshape authentication scheme",
                vec!["hmac_sha256", "basic"],
            ),
            make(
                "onshape.user_email",
                "str",
                Value::String(String::new()),
                "Signed-in Onshape account email",
                vec![],
            ),
            make(
                "onshape.user_name",
                "str",
                Value::String(String::new()),
                "Signed-in Onshape account name",
                vec![],
            ),
            make(
                "onshape.default_doc_filter",
                "str",
                Value::String("recent".to_string()),
                "Default Onshape document filter tab",
                vec![
                    "recent",
                    "my_documents",
                    "created_by_me",
                    "shared_with_me",
                    "public",
                ],
            ),
            make(
                "onshape.face_selection_mode",
                "str",
                Value::String("largest_face".to_string()),
                "Default Onshape planar face selection mode",
                vec!["largest_face", "side_with_features"],
            ),
            make(
                "onshape.recent_docs",
                "list",
                Value::Array(vec![]),
                "Recently opened Onshape documents",
                vec![],
            ),
            make(
                "onshape.material_map",
                "dict",
                Value::Object(serde_json::Map::new()),
                "Onshape-to-technology material mapping",
                vec![],
            ),
            make(
                "onshape.face_overrides",
                "dict",
                Value::Object(serde_json::Map::new()),
                "Saved per-part DXF face overrides",
                vec![],
            ),
        ];
        for desc in descs {
            self.register(desc);
        }
    }

    pub fn source_counts(&self) -> IndexMap<String, usize> {
        let mut counts = IndexMap::new();
        for desc in self.descriptors.values() {
            *counts.entry(desc.source.clone()).or_insert(0) += 1;
        }
        counts
    }

    pub fn validate_value(&self, key: &str, value: &Value) -> Result<(), ConfigError> {
        let desc = self
            .descriptors
            .get(key)
            .ok_or_else(|| ConfigError::UnknownKey(key.to_string()))?;

        let fail = |reason: String| ConfigError::Validation {
            key: key.to_string(),
            reason,
        };

        let check_range = |num: f64| -> Result<(), ConfigError> {
            if !num.is_finite() {
                return Err(fail("value must be finite".to_string()));
            }
            if let Some(min) = desc.min
                && num < min
            {
                return Err(fail(format!("value {num} is below minimum {min}")));
            }
            if let Some(max) = desc.max
                && num > max
            {
                return Err(fail(format!("value {num} exceeds maximum {max}")));
            }
            Ok(())
        };

        match desc.kind.as_str() {
            "bool" => {
                if !value.is_boolean() {
                    return Err(fail("expected boolean".to_string()));
                }
            }
            "int" => {
                let Some(n) = value.as_number() else {
                    return Err(fail("expected integer".to_string()));
                };
                let v = if let Some(i) = n.as_i64() {
                    i as f64
                } else if let Some(u) = n.as_u64() {
                    u as f64
                } else if let Some(f) = n.as_f64()
                    && f.is_finite()
                    && f.fract() == 0.0
                {
                    f
                } else {
                    return Err(fail("expected integer".to_string()));
                };
                check_range(v)?;
            }
            "float" => {
                let Some(f) = value.as_f64() else {
                    return Err(fail("expected finite number".to_string()));
                };
                check_range(f)?;
            }
            "enum" => match value {
                Value::Number(n) => {
                    let v = if let Some(i) = n.as_i64() {
                        i
                    } else if let Some(u) = n.as_u64()
                        && u <= i64::MAX as u64
                    {
                        u as i64
                    } else {
                        return Err(fail("enum index must be an integer".to_string()));
                    };
                    let vf = v as f64;
                    if desc.min.is_some() || desc.max.is_some() {
                        check_range(vf)?;
                    } else if !desc.options.is_empty()
                        && (v < 0 || (v as usize) >= desc.options.len())
                    {
                        return Err(fail(format!(
                            "enum index {v} out of range 0..{}",
                            desc.options.len()
                        )));
                    }
                }
                Value::String(s) => {
                    if !desc.options.is_empty() && !desc.options.iter().any(|opt| opt == s) {
                        return Err(fail(format!(
                            "value '{s}' not in allowed options {:?}",
                            desc.options
                        )));
                    }
                }
                _ => return Err(fail("expected enum index or option string".to_string())),
            },
            "str" => {
                let Some(s) = value.as_str() else {
                    return Err(fail("expected string".to_string()));
                };
                if !desc.options.is_empty() && !desc.options.iter().any(|opt| opt == s) {
                    return Err(fail(format!(
                        "value '{s}' not in allowed options {:?}",
                        desc.options
                    )));
                }
            }
            "list" => {
                if !value.is_array() {
                    return Err(fail("expected array".to_string()));
                }
            }
            "dict" => {
                if !value.is_object() {
                    return Err(fail("expected object".to_string()));
                }
            }
            "json" => {
                // Any valid JSON value is accepted for `json` descriptors.
            }
            _ => {}
        }

        Ok(())
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.values.get(key)
    }

    pub fn set(&mut self, key: &str, value: Value) -> Result<(), ConfigError> {
        self.validate_value(key, &value)?;
        self.values.insert(key.to_string(), value);
        Ok(())
    }

    pub fn snapshot(&self) -> IndexMap<String, Value> {
        self.values.clone()
    }

    pub fn load_json(&mut self, path: &Path) -> Result<(), ConfigError> {
        let bytes = std::fs::read(path)?;
        let map: IndexMap<String, Value> = serde_json::from_slice(&bytes)?;
        for (k, v) in map {
            if let Some(desc) = self.descriptors.get(&k)
                && desc.default != v
            {
                self.validate_value(&k, &v)?;
            }
            self.values.insert(k, v);
        }
        Ok(())
    }

    pub fn save_json(&self, path: &Path) -> Result<(), ConfigError> {
        let bytes = serde_json::to_vec_pretty(&self.values)?;
        atomic_write_bytes(path, &bytes)
    }

    pub fn import_xml(&mut self, xml_path: &Path) -> Result<usize, ConfigError> {
        let bytes = std::fs::read(xml_path)?;
        let xml = XmlParamFile::from_bytes(&bytes).map_err(|e| ConfigError::Xml(e.to_string()))?;
        let mut imported = 0usize;
        let keys: Vec<String> = self.descriptors.keys().cloned().collect();
        for key in keys {
            let desc = self.descriptors[&key].clone();
            let raw = xml
                .get_raw(&desc.section, &desc.key)
                .or_else(|| {
                    desc.key
                        .split_once('.')
                        .and_then(|(cat, sub)| xml.get_raw(cat, sub))
                })
                .or_else(|| xml.get_raw("", &desc.key));
            if let Some(raw_val) = raw {
                let parsed = parse_xml_value(raw_val, &desc)?;
                self.values.insert(key, parsed);
                imported += 1;
            }
        }
        Ok(imported)
    }

    pub fn export_xml(&self, xml_path: &Path, file_name: &str) -> Result<(), ConfigError> {
        let mut xml = if xml_path.exists() {
            let bytes = std::fs::read(xml_path)?;
            XmlParamFile::from_bytes(&bytes).map_err(|e| ConfigError::Xml(e.to_string()))?
        } else {
            // Seed a clean `<ParameterRoot>` with well-formed `<Item Key="..." Value="..." />`
            // entries grouped by section so `XmlParamFile` round-trips every key losslessly.
            let mut by_section: IndexMap<String, Vec<(&str, String)>> = IndexMap::new();
            for desc in self.descriptors.values() {
                if !file_name.is_empty() && !desc.file.eq_ignore_ascii_case(file_name) {
                    continue;
                }
                if let Some(val) = self.values.get(&desc.key) {
                    let section = if !desc.section.is_empty() {
                        desc.section.clone()
                    } else {
                        desc.key.split('.').next().unwrap_or("General").to_string()
                    };
                    let formatted = format_xml_value(val, &desc.kind);
                    by_section
                        .entry(section)
                        .or_default()
                        .push((desc.key.as_str(), formatted));
                }
            }
            let mut out =
                String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<ParameterRoot>\n");
            for (sec, items) in by_section {
                let tag = if sec.starts_with('P') {
                    escape_xml_attr(&sec)
                } else {
                    format!("P{}", escape_xml_attr(&sec))
                };
                out.push_str(&format!("\t<{tag}>\n"));
                for (k, v) in items {
                    out.push_str(&format!(
                        "\t\t<Item Key=\"{}\" Value=\"{}\" />\n",
                        escape_xml_attr(k),
                        escape_xml_attr(&v)
                    ));
                }
                out.push_str(&format!("\t</{tag}>\n"));
            }
            out.push_str("</ParameterRoot>\n");
            return atomic_write_bytes(xml_path, out.as_bytes());
        };
        for desc in self.descriptors.values() {
            if !file_name.is_empty() && !desc.file.eq_ignore_ascii_case(file_name) {
                continue;
            }
            if let Some(val) = self.values.get(&desc.key) {
                let section = if !desc.section.is_empty() {
                    desc.section.as_str()
                } else {
                    desc.key.split('.').next().unwrap_or("General")
                };
                let formatted = format_xml_value(val, &desc.kind);
                xml.set_raw(section, &desc.key, &formatted);
            }
        }
        let bytes = xml
            .to_bytes()
            .map_err(|e| ConfigError::Xml(e.to_string()))?;
        atomic_write_bytes(xml_path, &bytes)
    }

    fn get_f64(&self, key: &str, default: f64) -> f64 {
        self.values
            .get(key)
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
            .unwrap_or(default)
    }

    fn get_bool(&self, key: &str, default: bool) -> bool {
        self.values
            .get(key)
            .and_then(Value::as_bool)
            .unwrap_or(default)
    }

    /// Build the physical [`Machine`] configuration consumed by the NC compiler.
    pub fn machine(&self) -> Machine {
        let base = Machine::default();
        if self.profile == "bench" {
            return base;
        }
        let pp_x = self.get_f64("A0.PulseEquivalent", base.pulses_per_mm_x);
        let pp_y = self.get_f64("A1.PulseEquivalent", base.pulses_per_mm_y);
        let work_w = self.get_f64(
            "MC.WorkWidth",
            self.get_f64("machine.work_width_mm", base.work_width_mm),
        );
        let work_h = self.get_f64(
            "MC.WorkHeight",
            self.get_f64("machine.work_height_mm", base.work_height_mm),
        );
        let period_ms = self.get_f64("machine.period_ms", base.period_ms).max(0.1);
        let max_step =
            (self.get_f64("machine.max_step", base.max_step as f64) as i32).clamp(1, 127);
        let smooth = self.get_bool("machine.smooth", base.smooth);
        Machine {
            pulses_per_mm_x: if pp_x > 0.0 {
                pp_x
            } else {
                base.pulses_per_mm_x
            },
            pulses_per_mm_y: if pp_y > 0.0 {
                pp_y
            } else {
                base.pulses_per_mm_y
            },
            max_step,
            period_ms,
            smooth,
            work_width_mm: if work_w > 0.0 {
                work_w
            } else {
                base.work_width_mm
            },
            work_height_mm: if work_h > 0.0 {
                work_h
            } else {
                base.work_height_mm
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::tempdir;

    #[test]
    fn json_and_xml_roundtrip_preserve_values() {
        let raw = std::fs::read("../../test-fixtures/ui_services_catalog.json").unwrap();
        let mut cfg = ConfigService::load_catalog_json(&raw).unwrap();
        cfg.set("A0.AxisIndex", json!(2)).unwrap();
        let dir = tempdir().unwrap();

        let json_path = dir.path().join("config.json");
        cfg.save_json(&json_path).unwrap();
        let mut cfg2 = ConfigService::load_catalog_json(&raw).unwrap();
        cfg2.load_json(&json_path).unwrap();
        assert_eq!(cfg2.get("A0.AxisIndex"), Some(&json!(2)));

        let xml_path = dir.path().join("HardPara.xml");
        cfg.export_xml(&xml_path, "HardPara.xml").unwrap();
        let xml_text = std::fs::read_to_string(&xml_path).unwrap();
        let mut cfg3 = ConfigService::load_catalog_json(&raw).unwrap();
        let n = cfg3.import_xml(&xml_path).unwrap();
        assert!(n > 0);
        let pos = xml_text.find("AxisParam").unwrap_or(0);
        assert_eq!(
            cfg3.get("A0.AxisIndex"),
            Some(&json!(2)),
            "imported {n} items; AxisParam slice: {}",
            &xml_text[pos..(pos + 600).min(xml_text.len())]
        );

        let bench = ConfigService::new("bench");
        assert_eq!(bench.machine(), Machine::default());
    }
}
