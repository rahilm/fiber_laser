//! `ConfigService`: loads all 1,219 typed descriptors (1,040 registry + 112 app + 67 plugin
//! settings in `ui_services_catalog.json`), validates ranges/units, persists `config.toml`
//! (with `config.json` fallback) atomically, imports/exports XML, and builds
//! `rslaser_cam_nc::nc::Machine`.

use crate::costing::CostRates;
use indexmap::IndexMap;
use rslaser_cam_nc::nc::Machine;
use rslaser_formats_cad::params::XmlParamFile;
use rslaser_machine::api::{EndpointUri, KinematicModel, MachineProfile};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;
use thiserror::Error;

/// Total expected catalog descriptor count (`ui_services_catalog.json`).
pub const EXPECTED_CATALOG_COUNT: usize = 1_219;
pub const DEFAULT_API_PORT: u16 = 8766;
pub const DEFAULT_MONITOR_PORT: u16 = 8765;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("toml error: {0}")]
    Toml(String),
    #[error("xml error: {0}")]
    Xml(String),
    #[error("unknown config key: {0}")]
    UnknownKey(String),
    #[error("validation failed for '{key}': {reason}")]
    Validation { key: String, reason: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShellConfig {
    pub theme: String,
    pub colorblind_palette: bool,
    pub classic_ribbon: bool,
    pub language: String,
    pub recent_files: Vec<String>,
    pub recent_commands: Vec<String>,
}

impl Default for ShellConfig {
    fn default() -> Self {
        Self {
            theme: "dark".to_string(),
            colorblind_palette: false,
            classic_ribbon: false,
            language: "en".to_string(),
            recent_files: Vec::new(),
            recent_commands: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnitsConfig {
    pub length: String,
    pub speed: String,
    pub pressure: String,
}

impl Default for UnitsConfig {
    fn default() -> Self {
        Self {
            length: "mm".to_string(),
            speed: "mm/s".to_string(),
            pressure: "bar".to_string(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EditorConfig {
    pub autosave_secs: u64,
    pub grid_mm: f64,
    pub snap_px: f64,
    pub nudge_mm: f64,
    pub tool_memory: IndexMap<String, Value>,
}

impl Default for EditorConfig {
    fn default() -> Self {
        Self {
            autosave_secs: 60,
            grid_mm: 10.0,
            snap_px: 8.0,
            nudge_mm: 1.0,
            tool_memory: IndexMap::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MachineConfig {
    pub active_profile_id: String,
    pub coord_system: String,
    pub tool_offsets: IndexMap<String, [f64; 3]>,
}

impl Default for MachineConfig {
    fn default() -> Self {
        Self {
            active_profile_id: "fscut-main".to_string(),
            coord_system: "floating".to_string(),
            tool_offsets: IndexMap::new(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UsersConfig {
    pub engineer_pin_hash: String,
    pub service_pin_hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WebApiSettingsConfig {
    pub enabled: bool,
    pub bind_host: String,
    pub port: u16,
    pub monitor_port: u16,
    pub require_token: bool,
}

impl Default for WebApiSettingsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind_host: "127.0.0.1".to_string(),
            port: DEFAULT_API_PORT,
            monitor_port: DEFAULT_MONITOR_PORT,
            require_token: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotifySettingsConfig {
    pub enabled: bool,
    pub webhook_url: String,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_user: String,
    pub smtp_from: String,
    pub smtp_to: String,
    pub on_job_done: bool,
    pub on_fault: bool,
}

impl Default for NotifySettingsConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            webhook_url: String::new(),
            smtp_host: String::new(),
            smtp_port: 587,
            smtp_user: String::new(),
            smtp_from: String::new(),
            smtp_to: String::new(),
            on_job_done: true,
            on_fault: true,
        }
    }
}

/// Typed application settings stored in `<data_dir>/config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default)]
    pub shell: ShellConfig,
    #[serde(default)]
    pub units: UnitsConfig,
    #[serde(default)]
    pub editor: EditorConfig,
    #[serde(default)]
    pub machine: MachineConfig,
    #[serde(default)]
    pub cost: CostRates,
    #[serde(default)]
    pub users: UsersConfig,
    #[serde(default)]
    pub api: WebApiSettingsConfig,
    #[serde(default)]
    pub notify: NotifySettingsConfig,
    #[serde(default)]
    pub extra: IndexMap<String, Value>,
}

impl AppSettings {
    pub fn load_from_data_dir(data_dir: &Path) -> Result<(Self, PathBuf), ConfigError> {
        let toml_path = data_dir.join("config.toml");
        if toml_path.exists() && !toml_path.is_dir() {
            let text = std::fs::read_to_string(&toml_path)?;
            if text.trim().is_empty() {
                return Ok((Self::default(), toml_path));
            }
            let parsed: Self =
                toml::from_str(&text).map_err(|e| ConfigError::Toml(e.to_string()))?;
            return Ok((parsed, toml_path));
        }
        let json_path = data_dir.join("config.json");
        if json_path.exists() && !json_path.is_dir() {
            let bytes = std::fs::read(&json_path)?;
            if bytes.is_empty() || std::str::from_utf8(&bytes).is_ok_and(|s| s.trim().is_empty()) {
                return Ok((Self::default(), json_path));
            }
            let parsed: Self = serde_json::from_slice(&bytes)?;
            return Ok((parsed, json_path));
        }
        Ok((Self::default(), toml_path))
    }

    pub fn save_to_data_dir(&self, data_dir: &Path) -> Result<PathBuf, ConfigError> {
        let toml_path = data_dir.join("config.toml");
        let mut clean = self.clone();
        if !clean.extra.is_empty() {
            let mut scalars = IndexMap::new();
            let mut tables = IndexMap::new();
            for (k, v) in clean.extra.drain(..) {
                match v {
                    Value::Null => {}
                    Value::Object(_) => {
                        tables.insert(k, v);
                    }
                    other => {
                        scalars.insert(k, other);
                    }
                }
            }
            scalars.extend(tables);
            clean.extra = scalars;
        }
        let text = toml::to_string_pretty(&clean).map_err(|e| ConfigError::Toml(e.to_string()))?;
        atomic_write_bytes(&toml_path, text.as_bytes())?;
        Ok(toml_path)
    }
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
        if bytes.is_empty() || std::str::from_utf8(&bytes).is_ok_and(|s| s.trim().is_empty()) {
            return Ok(());
        }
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

    pub fn load_toml(&mut self, path: &Path) -> Result<(), ConfigError> {
        let text = std::fs::read_to_string(path)?;
        let table: toml::Value =
            toml::from_str(&text).map_err(|e| ConfigError::Toml(e.to_string()))?;
        let json_val = serde_json::to_value(table)?;
        fn flatten_into(prefix: &str, val: Value, dst: &mut IndexMap<String, Value>) {
            match val {
                Value::Object(map) => {
                    for (k, v) in map {
                        let next_key = if prefix.is_empty() {
                            k
                        } else {
                            format!("{prefix}.{k}")
                        };
                        if matches!(v, Value::Object(_)) {
                            flatten_into(&next_key, v, dst);
                        } else {
                            dst.insert(next_key, v);
                        }
                    }
                }
                other => {
                    if !prefix.is_empty() {
                        dst.insert(prefix.to_string(), other);
                    }
                }
            }
        }
        let mut flat = IndexMap::new();
        flatten_into("", json_val, &mut flat);
        for (k, v) in flat {
            if let Some(desc) = self.descriptors.get(&k)
                && desc.default != v
            {
                let _ = self.validate_value(&k, &v);
            }
            self.values.insert(k, v);
        }
        Ok(())
    }

    pub fn save_toml(&self, path: &Path) -> Result<(), ConfigError> {
        fn strip_nulls(val: &Value) -> Option<Value> {
            match val {
                Value::Null => None,
                Value::Array(arr) => {
                    Some(Value::Array(arr.iter().filter_map(strip_nulls).collect()))
                }
                Value::Object(map) => {
                    let mut out = serde_json::Map::new();
                    for (k, v) in map {
                        if let Some(sv) = strip_nulls(v) {
                            out.insert(k.clone(), sv);
                        }
                    }
                    Some(Value::Object(out))
                }
                other => Some(other.clone()),
            }
        }
        let mut root = serde_json::Map::new();
        for (k, v) in &self.values {
            if let Some(sv) = strip_nulls(v) {
                root.insert(k.clone(), sv);
            }
        }
        let text = toml::to_string_pretty(&Value::Object(root))
            .map_err(|e| ConfigError::Toml(e.to_string()))?;
        atomic_write_bytes(path, text.as_bytes())
    }

    /// Load `<data_dir>/config.toml`, falling back to `<data_dir>/config.json` if present.
    pub fn load_from_data_dir(&mut self, data_dir: &Path) -> Result<PathBuf, ConfigError> {
        let toml_path = data_dir.join("config.toml");
        if toml_path.exists() {
            self.load_toml(&toml_path)?;
            return Ok(toml_path);
        }
        let json_path = data_dir.join("config.json");
        if json_path.exists() {
            self.load_json(&json_path)?;
            return Ok(json_path);
        }
        Ok(toml_path)
    }

    /// Persist active values to `<data_dir>/config.toml`.
    pub fn save_to_data_dir(&self, data_dir: &Path) -> Result<PathBuf, ConfigError> {
        let toml_path = data_dir.join("config.toml");
        self.save_toml(&toml_path)?;
        Ok(toml_path)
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct MachineProfilesFile {
    #[serde(default)]
    profiles: Vec<MachineProfile>,
}

/// Built-in default fleet profiles seeded when `<data_dir>/machines.toml` is missing or empty.
pub fn default_machine_profiles() -> Vec<MachineProfile> {
    vec![
        MachineProfile::fscut_default("fscut-main", "Fiber Laser (FSCUT)", "10.1.1.168", 502),
        MachineProfile::grblhal_default(
            "grbl-bench",
            "Bench G-Code Laser",
            EndpointUri::serial_8n1("/dev/ttyUSB0", 115_200),
        ),
    ]
}

/// Load persistent machine profiles from `<data_dir>/machines.toml`, returning
/// [`default_machine_profiles`] when the file is absent or empty.
pub fn load_machine_profiles(data_dir: &Path) -> Result<Vec<MachineProfile>, ConfigError> {
    let path = data_dir.join("machines.toml");
    if !path.exists() || path.is_dir() {
        return Ok(default_machine_profiles());
    }
    let text = std::fs::read_to_string(&path)?;
    if text.trim().is_empty() {
        return Ok(default_machine_profiles());
    }
    let parsed: MachineProfilesFile =
        toml::from_str(&text).map_err(|e| ConfigError::Toml(e.to_string()))?;
    if parsed.profiles.is_empty() {
        return Ok(default_machine_profiles());
    }
    Ok(parsed.profiles)
}

/// Atomically persist `profiles` to `<data_dir>/machines.toml`.
pub fn save_machine_profiles(
    data_dir: &Path,
    profiles: &[MachineProfile],
) -> Result<PathBuf, ConfigError> {
    let path = data_dir.join("machines.toml");
    let wrapper = MachineProfilesFile {
        profiles: profiles.to_vec(),
    };
    let text = toml::to_string_pretty(&wrapper).map_err(|e| ConfigError::Toml(e.to_string()))?;
    atomic_write_bytes(&path, text.as_bytes())?;
    Ok(path)
}

/// Structured controller/driver parameter descriptor for non-CypCut machine profiles
/// (`grblhal` `$` settings, `ruida` framed-spool parameters, `galvo` scan-head parameters).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriverParamSpec {
    pub key: String,
    pub code: String,
    pub label: String,
    pub category: String,
    pub unit: String,
    pub default_value: String,
    pub description: String,
}

fn fmt_driver_number(v: f64) -> String {
    if !v.is_finite() {
        return "0".to_string();
    }
    if (v - v.round_ties_even()).abs() < 1e-9 {
        format!("{:.1}", v)
    } else {
        let s = format!("{:.3}", v);
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn dspec(
    key: &str,
    code: &str,
    label: &str,
    category: &str,
    unit: &str,
    default_value: impl Into<String>,
    description: &str,
) -> DriverParamSpec {
    DriverParamSpec {
        key: key.to_string(),
        code: code.to_string(),
        label: label.to_string(),
        category: category.to_string(),
        unit: unit.to_string(),
        default_value: default_value.into(),
        description: description.to_string(),
    }
}

fn grblhal_parameter_specs(profile: &MachineProfile) -> Vec<DriverParamSpec> {
    vec![
        dspec(
            "$0",
            "$0",
            "Step pulse time",
            "Stepper & Signals",
            "us",
            "10",
            "Step pulse duration in microseconds",
        ),
        dspec(
            "$1",
            "$1",
            "Step idle delay",
            "Stepper & Signals",
            "ms",
            "25",
            "Stepper hold delay before disabling motors (255 keeps always enabled)",
        ),
        dspec(
            "$2",
            "$2",
            "Step port invert",
            "Stepper & Signals",
            "mask",
            "0",
            "Bitmask inverting X/Y/Z step pulse polarity",
        ),
        dspec(
            "$3",
            "$3",
            "Direction port invert",
            "Stepper & Signals",
            "mask",
            "0",
            "Bitmask inverting X/Y/Z axis direction polarity",
        ),
        dspec(
            "$4",
            "$4",
            "Step enable invert",
            "Stepper & Signals",
            "bool",
            "0",
            "Invert stepper enable pin polarity (0=normal, 1=inverted)",
        ),
        dspec(
            "$5",
            "$5",
            "Limit pins invert",
            "Limits & Homing",
            "bool",
            "0",
            "Invert limit switch input pins (0=NO, 1=NC)",
        ),
        dspec(
            "$10",
            "$10",
            "Status report mask",
            "Reporting",
            "mask",
            "1",
            "Real-time '?' status report content bitmask",
        ),
        dspec(
            "$20",
            "$20",
            "Soft limits enable",
            "Limits & Homing",
            "bool",
            "1",
            "Enforce $130-$132 maximum travel limits after homing",
        ),
        dspec(
            "$21",
            "$21",
            "Hard limits enable",
            "Limits & Homing",
            "bool",
            "0",
            "Trigger immediate ALARM:1 on hard limit switch trip",
        ),
        dspec(
            "$22",
            "$22",
            "Homing cycle enable",
            "Limits & Homing",
            "bool",
            "1",
            "Enable $H homing cycle and require homing lock clearance",
        ),
        dspec(
            "$23",
            "$23",
            "Homing dir invert",
            "Limits & Homing",
            "mask",
            "0",
            "Bitmask controlling homing search direction per axis",
        ),
        dspec(
            "$24",
            "$24",
            "Homing locate feed",
            "Limits & Homing",
            "mm/min",
            "25.0",
            "Precision pull-off locate feed rate during homing",
        ),
        dspec(
            "$25",
            "$25",
            "Homing search seek",
            "Limits & Homing",
            "mm/min",
            "500.0",
            "Rapid search rate toward limit switches during homing",
        ),
        dspec(
            "$27",
            "$27",
            "Homing pull-off",
            "Limits & Homing",
            "mm",
            "1.0",
            "Clearance distance backed off switches after homing",
        ),
        dspec(
            "$30",
            "$30",
            "Max laser/spindle S",
            "Laser & PWM",
            "S",
            "1000",
            "S-word value corresponding to 100% PWM laser output",
        ),
        dspec(
            "$31",
            "$31",
            "Min laser/spindle S",
            "Laser & PWM",
            "S",
            "0",
            "Minimum S-word value when PWM modulation is active",
        ),
        dspec(
            "$32",
            "$32",
            "Laser mode enable",
            "Laser & PWM",
            "bool",
            "1",
            "Enable velocity-scaled laser PWM and continuous S updates ($32=1)",
        ),
        dspec(
            "$100",
            "$100",
            "X steps/mm",
            "Axis Calibration",
            "steps/mm",
            "80.0",
            "X-axis travel resolution in steps per millimeter",
        ),
        dspec(
            "$101",
            "$101",
            "Y steps/mm",
            "Axis Calibration",
            "steps/mm",
            "80.0",
            "Y-axis travel resolution in steps per millimeter",
        ),
        dspec(
            "$102",
            "$102",
            "Z steps/mm",
            "Axis Calibration",
            "steps/mm",
            "400.0",
            "Z-axis travel resolution in steps per millimeter",
        ),
        dspec(
            "$110",
            "$110",
            "X max rate",
            "Kinematics & Limits",
            "mm/min",
            "6000.0",
            "X-axis maximum rapid/feed rate",
        ),
        dspec(
            "$111",
            "$111",
            "Y max rate",
            "Kinematics & Limits",
            "mm/min",
            "6000.0",
            "Y-axis maximum rapid/feed rate",
        ),
        dspec(
            "$112",
            "$112",
            "Z max rate",
            "Kinematics & Limits",
            "mm/min",
            "1000.0",
            "Z-axis maximum rapid/feed rate",
        ),
        dspec(
            "$120",
            "$120",
            "X acceleration",
            "Kinematics & Limits",
            "mm/sec²",
            "500.0",
            "X-axis acceleration",
        ),
        dspec(
            "$121",
            "$121",
            "Y acceleration",
            "Kinematics & Limits",
            "mm/sec²",
            "500.0",
            "Y-axis acceleration",
        ),
        dspec(
            "$122",
            "$122",
            "Z acceleration",
            "Kinematics & Limits",
            "mm/sec²",
            "200.0",
            "Z-axis acceleration",
        ),
        dspec(
            "$130",
            "$130",
            "X max travel",
            "Kinematics & Limits",
            "mm",
            fmt_driver_number(profile.work_area_mm[0]),
            "X-axis soft-limit maximum travel",
        ),
        dspec(
            "$131",
            "$131",
            "Y max travel",
            "Kinematics & Limits",
            "mm",
            fmt_driver_number(profile.work_area_mm[1]),
            "Y-axis soft-limit maximum travel",
        ),
        dspec(
            "$132",
            "$132",
            "Z max travel",
            "Kinematics & Limits",
            "mm",
            fmt_driver_number(profile.work_area_mm[2]),
            "Z-axis soft-limit maximum travel",
        ),
    ]
}

fn ruida_parameter_specs(profile: &MachineProfile) -> Vec<DriverParamSpec> {
    vec![
        dspec(
            "work_area_x",
            "RD-X",
            "X Bed Width",
            "Envelope",
            "mm",
            fmt_driver_number(profile.work_area_mm[0]),
            "Maximum X gantry travel",
        ),
        dspec(
            "work_area_y",
            "RD-Y",
            "Y Bed Height",
            "Envelope",
            "mm",
            fmt_driver_number(profile.work_area_mm[1]),
            "Maximum Y gantry travel",
        ),
        dspec(
            "work_area_z",
            "RD-Z",
            "Z Table Travel",
            "Envelope",
            "mm",
            fmt_driver_number(profile.work_area_mm[2]),
            "Motorized Z table travel",
        ),
        dspec(
            "reply_port",
            "RD-PORT",
            "UDP Reply Port",
            "Communication",
            "port",
            "40200",
            "Local UDP port bound for Ruida status and ACK packets",
        ),
        dspec(
            "autonomous_spool",
            "RD-SPOOL",
            "Autonomous Spool Mode",
            "Execution",
            "bool",
            "true",
            "Spool framed RD job to controller memory with OOB supervision",
        ),
        dspec(
            "max_power_pct",
            "RD-PMAX",
            "Tube Max Power Cap",
            "Laser Tube",
            "%",
            "95.0",
            "Upper CO2 tube current protection limit",
        ),
        dspec(
            "min_power_pct",
            "RD-PMIN",
            "Tube Corner Min Power",
            "Laser Tube",
            "%",
            "10.0",
            "Minimum CO2 ionization power during corner deceleration",
        ),
        dspec(
            "pwm_freq_hz",
            "RD-PWM",
            "Laser PWM Frequency",
            "Laser Tube",
            "Hz",
            "20000",
            "CO2 PSU PWM carrier frequency",
        ),
        dspec(
            "pre_ignition_pct",
            "RD-PREIG",
            "Pre-Ignition Simmer",
            "Laser Tube",
            "%",
            "1.0",
            "RF tube tickle / simmer pulse duty when idle",
        ),
        dspec(
            "x_max_speed_mm_s",
            "RD-VX",
            "X Max Rapid Speed",
            "Kinematics",
            "mm/s",
            "500.0",
            "X-axis maximum rapid traverse velocity",
        ),
        dspec(
            "y_max_speed_mm_s",
            "RD-VY",
            "Y Max Rapid Speed",
            "Kinematics",
            "mm/s",
            "400.0",
            "Y-axis maximum rapid traverse velocity",
        ),
        dspec(
            "xy_accel_mm_s2",
            "RD-ACC",
            "XY Cut Acceleration",
            "Kinematics",
            "mm/s²",
            "3000.0",
            "Vector cutting acceleration limit",
        ),
        dspec(
            "home_on_powerup",
            "RD-HOME",
            "Auto-Home on Boot",
            "Homing & IO",
            "bool",
            "true",
            "Run X/Y datum homing automatically on controller power-up",
        ),
        dspec(
            "water_protect_enable",
            "RD-WP1",
            "Chiller Water Interlock",
            "Homing & IO",
            "bool",
            "true",
            "Require WP1 chiller flow signal before enabling HV emission",
        ),
    ]
}

fn galvo_parameter_specs(profile: &MachineProfile) -> Vec<DriverParamSpec> {
    let focal_default = match profile.kinematics {
        KinematicModel::Galvo2d {
            focal_length_mm, ..
        }
        | KinematicModel::Galvo3d {
            focal_length_mm, ..
        } => focal_length_mm,
        _ => 163.0,
    };
    vec![
        dspec(
            "field_x_mm",
            "GLV-FX",
            "Scan Field X",
            "Optics & Field",
            "mm",
            fmt_driver_number(profile.work_area_mm[0]),
            "F-theta horizontal marking field width",
        ),
        dspec(
            "field_y_mm",
            "GLV-FY",
            "Scan Field Y",
            "Optics & Field",
            "mm",
            fmt_driver_number(profile.work_area_mm[1]),
            "F-theta vertical marking field height",
        ),
        dspec(
            "focal_length_mm",
            "GLV-FL",
            "F-Theta Focal Length",
            "Optics & Field",
            "mm",
            fmt_driver_number(focal_default),
            "Nominal F-theta lens focal length",
        ),
        dspec(
            "q_switch_khz",
            "GLV-QSW",
            "Default Pulse Freq",
            "Laser Source",
            "kHz",
            "30.0",
            "Nominal MOPA / Q-switched pulse repetition frequency",
        ),
        dspec(
            "pulse_width_ns",
            "GLV-PW",
            "MOPA Pulse Width",
            "Laser Source",
            "ns",
            "100",
            "MOPA pulse duration waveform",
        ),
        dspec(
            "simmer_pct",
            "GLV-SIM",
            "MO Simmer / Seed",
            "Laser Source",
            "%",
            "5.0",
            "Master oscillator standby seed level",
        ),
        dspec(
            "dac_bits",
            "GLV-DAC",
            "XY2-100 DAC Resolution",
            "Scanner",
            "bits",
            "16",
            "Galvo mirror DAC bit depth (16=XY2-100, 20=SL2-100)",
        ),
        dspec(
            "jump_speed_mm_s",
            "GLV-JMP",
            "Jump Speed",
            "Scanner",
            "mm/s",
            "4000.0",
            "Laser-off mirror positioning jump velocity",
        ),
        dspec(
            "mark_speed_max_mm_s",
            "GLV-MRK",
            "Max Mark Speed",
            "Scanner",
            "mm/s",
            "2000.0",
            "Maximum laser-on vector marking speed",
        ),
        dspec(
            "laser_on_delay_us",
            "GLV-TON",
            "Laser On Delay",
            "Sky-Writing & Delays",
            "us",
            "120",
            "Galvo mirror lag compensation before gating laser on",
        ),
        dspec(
            "laser_off_delay_us",
            "GLV-TOFF",
            "Laser Off Delay",
            "Sky-Writing & Delays",
            "us",
            "150",
            "Hold laser gate at vector end while mirrors finish stroke",
        ),
        dspec(
            "mark_delay_us",
            "GLV-DMK",
            "Mark Settling Delay",
            "Sky-Writing & Delays",
            "us",
            "200",
            "Mirror settling delay at end of a mark vector",
        ),
        dspec(
            "jump_delay_us",
            "GLV-DJMP",
            "Jump Settling Delay",
            "Sky-Writing & Delays",
            "us",
            "350",
            "Mirror settling delay after a rapid jump",
        ),
        dspec(
            "polygon_delay_us",
            "GLV-DPOLY",
            "Polygon Corner Delay",
            "Sky-Writing & Delays",
            "us",
            "60",
            "Corner dwell between connected polyline segments",
        ),
    ]
}

/// Return the driver-native controller parameter catalog for `profile`.
/// Returns an empty list for `"fscut"`, which uses the full 1,129-item CypCut `ConfigService` catalog.
pub fn driver_parameter_specs(profile: &MachineProfile) -> Vec<DriverParamSpec> {
    match profile.driver_kind.trim().to_ascii_lowercase().as_str() {
        "fscut" => Vec::new(),
        "grblhal" => grblhal_parameter_specs(profile),
        "ruida" => ruida_parameter_specs(profile),
        "galvo" => galvo_parameter_specs(profile),
        _ => vec![
            dspec(
                "work_area_x",
                "ENV-X",
                "X Work Area",
                "Envelope",
                "mm",
                fmt_driver_number(profile.work_area_mm[0]),
                "Maximum X travel",
            ),
            dspec(
                "work_area_y",
                "ENV-Y",
                "Y Work Area",
                "Envelope",
                "mm",
                fmt_driver_number(profile.work_area_mm[1]),
                "Maximum Y travel",
            ),
            dspec(
                "work_area_z",
                "ENV-Z",
                "Z Work Area",
                "Envelope",
                "mm",
                fmt_driver_number(profile.work_area_mm[2]),
                "Maximum Z travel",
            ),
        ],
    }
}

fn format_toml_scalar(v: &toml::Value) -> String {
    match v {
        toml::Value::String(s) => s.clone(),
        toml::Value::Integer(i) => i.to_string(),
        toml::Value::Float(f) => {
            if (f - f.round_ties_even()).abs() < 1e-9 {
                format!("{}", f.round_ties_even() as i64)
            } else {
                let s = format!("{:.3}", f);
                s.trim_end_matches('0').trim_end_matches('.').to_string()
            }
        }
        toml::Value::Boolean(b) => b.to_string(),
        other => other.to_string(),
    }
}

/// Read the effective value of `spec` from `profile`, honoring synced fields
/// (`$30` <-> `max_s_value`, `$32` <-> `laser_mode_s32`, `$130..$132` / `work_area_*` /
/// `field_*_mm` <-> `profile.work_area_mm`, `focal_length_mm` <-> `Galvo2d`/`Galvo3d`).
pub fn read_profile_driver_param(profile: &MachineProfile, spec: &DriverParamSpec) -> String {
    match spec.key.as_str() {
        "$30" => {
            if let Some(v) = profile.driver_params.get("$30") {
                return format_toml_scalar(v);
            }
            if let Some(v) = profile.driver_params.get("max_s_value") {
                return format_toml_scalar(v);
            }
            spec.default_value.clone()
        }
        "$32" => {
            if let Some(v) = profile.driver_params.get("$32") {
                return match v {
                    toml::Value::Boolean(b) => if *b { "1" } else { "0" }.to_string(),
                    _ => format_toml_scalar(v),
                };
            }
            if let Some(v) = profile.driver_params.get("laser_mode_s32") {
                return match v {
                    toml::Value::Boolean(b) => if *b { "1" } else { "0" }.to_string(),
                    toml::Value::Integer(i) => if *i != 0 { "1" } else { "0" }.to_string(),
                    _ => format_toml_scalar(v),
                };
            }
            spec.default_value.clone()
        }
        "$130" | "work_area_x" | "field_x_mm" => {
            if let Some(v) = profile.driver_params.get(&spec.key) {
                return format_toml_scalar(v);
            }
            fmt_driver_number(profile.work_area_mm[0])
        }
        "$131" | "work_area_y" | "field_y_mm" => {
            if let Some(v) = profile.driver_params.get(&spec.key) {
                return format_toml_scalar(v);
            }
            fmt_driver_number(profile.work_area_mm[1])
        }
        "$132" | "work_area_z" => {
            if let Some(v) = profile.driver_params.get(&spec.key) {
                return format_toml_scalar(v);
            }
            fmt_driver_number(profile.work_area_mm[2])
        }
        "focal_length_mm" => {
            if let Some(v) = profile.driver_params.get("focal_length_mm") {
                return format_toml_scalar(v);
            }
            match profile.kinematics {
                KinematicModel::Galvo2d {
                    focal_length_mm, ..
                }
                | KinematicModel::Galvo3d {
                    focal_length_mm, ..
                } => fmt_driver_number(focal_length_mm),
                _ => spec.default_value.clone(),
            }
        }
        other => profile
            .driver_params
            .get(other)
            .map(format_toml_scalar)
            .unwrap_or_else(|| spec.default_value.clone()),
    }
}

fn parse_bool_like(val: &str) -> Option<bool> {
    match val.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        other => other
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
            .map(|v| v >= 0.5),
    }
}

fn parse_toml_driver_value(val: &str) -> toml::Value {
    let trimmed = val.trim();
    if trimmed.eq_ignore_ascii_case("true") {
        toml::Value::Boolean(true)
    } else if trimmed.eq_ignore_ascii_case("false") {
        toml::Value::Boolean(false)
    } else if let Ok(i) = trimmed.parse::<i64>() {
        toml::Value::Integer(i)
    } else if let Ok(f) = trimmed.parse::<f64>()
        && f.is_finite()
    {
        toml::Value::Float(f)
    } else {
        toml::Value::String(trimmed.to_string())
    }
}

/// Write a driver parameter `(key, val)` into `profile`, keeping linked fields synchronized:
/// - `$30` <-> `max_s_value`
/// - `$32` <-> `laser_mode_s32`
/// - `$130..$132` / `work_area_x..z` / `field_x_mm..y_mm` <-> `profile.work_area_mm` (and `Galvo2d`/`Galvo3d` `field_mm`)
/// - `focal_length_mm` <-> `Galvo2d`/`Galvo3d` `focal_length_mm`
/// - `reply_port` <-> `EndpointUri::Udp { local_port, .. }`
pub fn write_profile_driver_param(profile: &mut MachineProfile, key: &str, val: &str) {
    let trimmed = val.trim();
    match key {
        "$30" | "max_s_value" => {
            if let Ok(f) = trimmed.parse::<f64>()
                && f.is_finite()
                && f > 0.0
            {
                profile
                    .driver_params
                    .insert("$30".to_string(), parse_toml_driver_value(trimmed));
                profile
                    .driver_params
                    .insert("max_s_value".to_string(), toml::Value::Float(f));
            }
        }
        "$32" | "laser_mode_s32" => {
            if let Some(b) = parse_bool_like(trimmed) {
                profile.driver_params.insert(
                    "$32".to_string(),
                    toml::Value::Integer(if b { 1 } else { 0 }),
                );
                profile
                    .driver_params
                    .insert("laser_mode_s32".to_string(), toml::Value::Boolean(b));
            }
        }
        "$130" | "work_area_x" | "field_x_mm" => {
            if let Ok(f) = trimmed.parse::<f64>()
                && f.is_finite()
                && f >= 0.0
            {
                profile.work_area_mm[0] = f;
                profile
                    .driver_params
                    .insert(key.to_string(), toml::Value::Float(f));
                match &mut profile.kinematics {
                    KinematicModel::Galvo2d { field_mm, .. }
                    | KinematicModel::Galvo3d { field_mm, .. } => {
                        field_mm.0 = f;
                    }
                    _ => {}
                }
            }
        }
        "$131" | "work_area_y" | "field_y_mm" => {
            if let Ok(f) = trimmed.parse::<f64>()
                && f.is_finite()
                && f >= 0.0
            {
                profile.work_area_mm[1] = f;
                profile
                    .driver_params
                    .insert(key.to_string(), toml::Value::Float(f));
                match &mut profile.kinematics {
                    KinematicModel::Galvo2d { field_mm, .. }
                    | KinematicModel::Galvo3d { field_mm, .. } => {
                        field_mm.1 = f;
                    }
                    _ => {}
                }
            }
        }
        "$132" | "work_area_z" => {
            if let Ok(f) = trimmed.parse::<f64>()
                && f.is_finite()
                && f >= 0.0
            {
                profile.work_area_mm[2] = f;
                profile
                    .driver_params
                    .insert(key.to_string(), toml::Value::Float(f));
            }
        }
        "focal_length_mm" => {
            if let Ok(f) = trimmed.parse::<f64>()
                && f.is_finite()
                && f > 0.0
            {
                profile
                    .driver_params
                    .insert("focal_length_mm".to_string(), toml::Value::Float(f));
                match &mut profile.kinematics {
                    KinematicModel::Galvo2d {
                        focal_length_mm, ..
                    }
                    | KinematicModel::Galvo3d {
                        focal_length_mm, ..
                    } => {
                        *focal_length_mm = f;
                    }
                    _ => {}
                }
            }
        }
        "reply_port" => {
            if let Ok(port) = trimmed.parse::<u16>()
                && port > 0
            {
                profile.driver_params.insert(
                    "reply_port".to_string(),
                    toml::Value::Integer(i64::from(port)),
                );
                if let EndpointUri::Udp { local_port, .. } = &mut profile.endpoint {
                    *local_port = Some(port);
                }
            }
        }
        other => {
            profile
                .driver_params
                .insert(other.to_string(), parse_toml_driver_value(trimmed));
        }
    }
}

/// Export all canonical GRBL / grblHAL `$$` dollar settings for `profile` (`$0=10\n...`).
pub fn export_grbl_dollar_settings(profile: &MachineProfile) -> String {
    let specs = grblhal_parameter_specs(profile);
    let mut out = String::new();
    let mut emitted_ids = std::collections::BTreeSet::new();
    for spec in &specs {
        if let Some(id) = spec
            .code
            .strip_prefix('$')
            .and_then(|s| s.parse::<u32>().ok())
        {
            emitted_ids.insert(id);
        }
        let val = read_profile_driver_param(profile, spec);
        out.push_str(&format!("{}={}\n", spec.code, val));
    }
    let mut extras: Vec<(u32, String)> = profile
        .driver_params
        .iter()
        .filter_map(|(k, v)| {
            let id = k.strip_prefix('$')?.parse::<u32>().ok()?;
            (!emitted_ids.contains(&id)).then(|| (id, format_toml_scalar(v)))
        })
        .collect();
    extras.sort_by_key(|(id, _)| *id);
    for (id, val) in extras {
        out.push_str(&format!("${id}={val}\n"));
    }
    out
}

/// Import GRBL / grblHAL `$$` dollar-setting lines (`$<id>=<val>`) into `profile`,
/// returning the number of settings applied.
pub fn import_grbl_dollar_settings(profile: &mut MachineProfile, text: &str) -> usize {
    let mut applied = 0usize;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty()
            || line.starts_with(';')
            || line.starts_with('#')
            || line.starts_with('[')
            || line.eq_ignore_ascii_case("ok")
        {
            continue;
        }
        let Some(rest) = line.strip_prefix('$') else {
            continue;
        };
        let Some((id_part, val_part)) = rest.split_once('=') else {
            continue;
        };
        let id_trimmed = id_part.trim();
        if id_trimmed.is_empty() || !id_trimmed.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(id) = id_trimmed.parse::<u32>() else {
            continue;
        };
        let cleaned_val = val_part.split(['(', ';', '#']).next().unwrap_or("").trim();
        if cleaned_val.is_empty() {
            continue;
        }
        let key = format!("${id}");
        write_profile_driver_param(profile, &key, cleaned_val);
        applied += 1;
    }
    applied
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

    #[test]
    fn machine_profiles_store_and_driver_param_catalog_sync_and_roundtrip() {
        let dir = tempdir().unwrap();

        // Missing machines.toml returns default profiles (FSCUT 3000x1500x120 + grbl-bench 600x400x80).
        let defaults = load_machine_profiles(dir.path()).unwrap();
        assert_eq!(defaults.len(), 2);
        assert_eq!(defaults[0].id, "fscut-main");
        assert_eq!(defaults[0].work_area_mm, [3000.0, 1500.0, 120.0]);
        assert_eq!(defaults[0].rated_power_w(), 1500.0);
        assert_eq!(defaults[1].id, "grbl-bench");
        assert_eq!(defaults[1].work_area_mm, [600.0, 400.0, 80.0]);
        assert_eq!(defaults[1].rated_power_w(), 20.0);

        // Save heterogeneous fleet (fscut, grblhal, ruida, galvo) and reload atomically.
        let mut fleet = defaults.clone();
        fleet.push(MachineProfile::ruida_default(
            "ruida-shop",
            "Ruida CO2 100W",
            "192.168.1.88",
            50200,
        ));
        fleet.push(MachineProfile::galvo_default(
            "galvo-cell",
            "Galvo MOPA 30W",
            EndpointUri::Sim {
                instance_id: "glv-cell".into(),
            },
        ));
        let saved_path = save_machine_profiles(dir.path(), &fleet).unwrap();
        assert!(saved_path.exists());
        let reloaded = load_machine_profiles(dir.path()).unwrap();
        assert_eq!(reloaded, fleet);

        // FSCUT uses CypCut catalog (empty driver_parameter_specs); grblhal/ruida/galvo expose typed catalogs.
        assert!(driver_parameter_specs(&fleet[0]).is_empty());

        let mut grbl = fleet[1].clone();
        let gspecs = driver_parameter_specs(&grbl);
        assert!(gspecs.len() >= 26);
        let s32 = gspecs.iter().find(|s| s.key == "$32").unwrap();
        assert_eq!(read_profile_driver_param(&grbl, s32), "1");

        write_profile_driver_param(&mut grbl, "$30", "2000");
        write_profile_driver_param(&mut grbl, "$32", "0");
        write_profile_driver_param(&mut grbl, "$130", "850.0");
        write_profile_driver_param(&mut grbl, "$131", "550.0");
        write_profile_driver_param(&mut grbl, "$132", "95.0");
        assert_eq!(grbl.work_area_mm, [850.0, 550.0, 95.0]);
        assert_eq!(
            grbl.driver_params
                .get("max_s_value")
                .and_then(|v| v.as_float()),
            Some(2000.0)
        );
        assert_eq!(
            grbl.driver_params
                .get("laser_mode_s32")
                .and_then(|v| v.as_bool()),
            Some(false)
        );

        let exported = export_grbl_dollar_settings(&grbl);
        assert!(exported.contains("$30=2000\n"));
        assert!(exported.contains("$32=0\n"));
        assert!(exported.contains("$130=850\n"));

        let mut imported_grbl = fleet[1].clone();
        let count = import_grbl_dollar_settings(
            &mut imported_grbl,
            "$0=12 (step pulse)\n$30=4095\n$32=1\n$130=700.5\n$131=450.0\nok\n",
        );
        assert_eq!(count, 5);
        assert_eq!(imported_grbl.work_area_mm[0], 700.5);
        assert_eq!(imported_grbl.work_area_mm[1], 450.0);
        assert_eq!(
            imported_grbl
                .driver_params
                .get("max_s_value")
                .and_then(|v| v.as_float()),
            Some(4095.0)
        );

        let mut ruida = fleet[2].clone();
        let rspecs = driver_parameter_specs(&ruida);
        assert!((12..=16).contains(&rspecs.len()));
        write_profile_driver_param(&mut ruida, "reply_port", "40205");
        write_profile_driver_param(&mut ruida, "work_area_x", "1300");
        assert_eq!(ruida.work_area_mm[0], 1300.0);
        assert!(matches!(
            ruida.endpoint,
            EndpointUri::Udp {
                local_port: Some(40205),
                ..
            }
        ));

        let mut galvo = fleet[3].clone();
        let vspecs = driver_parameter_specs(&galvo);
        assert!((12..=16).contains(&vspecs.len()));
        write_profile_driver_param(&mut galvo, "field_x_mm", "175");
        write_profile_driver_param(&mut galvo, "field_y_mm", "175");
        write_profile_driver_param(&mut galvo, "focal_length_mm", "254");
        assert_eq!(galvo.work_area_mm[0], 175.0);
        assert_eq!(
            galvo.kinematics,
            KinematicModel::Galvo2d {
                field_mm: (175.0, 175.0),
                focal_length_mm: 254.0,
            }
        );
    }
}
