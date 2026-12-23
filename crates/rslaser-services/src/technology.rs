//! SQLite-backed `TechnologyStore` (`material × thickness × gas × nozzle × power_w -> 164 GP.*`
//! parameters) with immutable version history, factory diff, revert, and JSON / `LayerPara.xml`
//! import/export.

use indexmap::{IndexMap, IndexSet};
use rslaser_formats_cad::params::{ParamRegistry, XmlParamFile};
use rslaser_model::{Document, LayerParams, LeadParams};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::OnceLock;
use thiserror::Error;

pub const FORMAT: &str = "rslaser-technology/1";
pub const SCHEMA_VERSION: u32 = 1;
pub const LAYER_GP_PARAM_COUNT: usize = 164;
pub const GAS_NAMES: [&str; 6] = [
    "Air",
    "O2",
    "N2",
    "High-pressure air",
    "High-pressure O2",
    "High-pressure N2",
];
pub const EXAMPLE_NOTE: &str = "EXAMPLE VALUES: verify on your machine before cutting.";

#[derive(Debug, Error)]
pub enum TechnologyError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("xml error: {0}")]
    Xml(String),
    #[error("validation error: {0}")]
    Validation(String),
    #[error("technology not found: {0}")]
    NotFound(String),
}

/// Composite lookup key: `material × thickness × gas × nozzle × power_w`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TechnologyKey {
    pub material: String,
    pub thickness_mm: f64,
    pub gas: String,
    pub nozzle: String,
    pub power_w: u32,
}

impl TechnologyKey {
    pub fn label(&self) -> String {
        format!(
            "{} {:.2}mm {} {} {}W",
            self.material, self.thickness_mm, self.gas, self.nozzle, self.power_w
        )
    }
}

/// Versioned cutting recipe holding up to 164 `GP.*` layer parameters + craft defaults.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Technology {
    pub id: String,
    pub version: u32,
    pub key: TechnologyKey,
    pub params: IndexMap<String, Value>,
    pub craft_defaults: IndexMap<String, Value>,
    pub note: String,
    pub is_example: bool,
    pub verified: bool,
    pub author: String,
    pub timestamp_s: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TechnologyVersion {
    pub id: String,
    pub version: u32,
    pub author: String,
    pub note: String,
    pub timestamp_s: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ParamDiffEntry {
    pub key: String,
    pub baseline: Value,
    pub current: Value,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TechnologyDiff {
    pub id: String,
    pub version: u32,
    pub changed: Vec<ParamDiffEntry>,
}

fn param_registry() -> Option<&'static ParamRegistry> {
    static REG: OnceLock<Option<ParamRegistry>> = OnceLock::new();
    REG.get_or_init(|| ParamRegistry::embedded().ok()).as_ref()
}

fn row_to_technology(row: &rusqlite::Row<'_>) -> rusqlite::Result<Technology> {
    let params_json: String = row.get(7)?;
    let craft_json: String = row.get(8)?;
    let params: IndexMap<String, Value> = serde_json::from_str(&params_json).unwrap_or_default();
    let craft_defaults: IndexMap<String, Value> =
        serde_json::from_str(&craft_json).unwrap_or_default();
    let power_w: i64 = row.get(6)?;
    let is_example: i64 = row.get(10)?;
    let verified: i64 = row.get(11)?;
    Ok(Technology {
        id: row.get(0)?,
        version: row.get::<_, i64>(1)?.max(0) as u32,
        key: TechnologyKey {
            material: row.get(2)?,
            thickness_mm: row.get(3)?,
            gas: row.get(4)?,
            nozzle: row.get(5)?,
            power_w: power_w.max(0) as u32,
        },
        params,
        craft_defaults,
        note: row.get(9)?,
        is_example: is_example != 0,
        verified: verified != 0,
        author: row.get(12)?,
        timestamp_s: row.get(13)?,
    })
}

fn value_as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64().filter(|x| x.is_finite()),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|x| x.is_finite()),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

/// SQLite-backed technology database with append-only version history.
pub struct TechnologyStore {
    conn: Connection,
}

impl std::fmt::Debug for TechnologyStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TechnologyStore").finish_non_exhaustive()
    }
}

impl TechnologyStore {
    pub fn open_in_memory() -> Result<Self, TechnologyError> {
        let conn = Connection::open_in_memory()?;
        Self::init_schema(conn)
    }

    pub fn open_file(path: &Path) -> Result<Self, TechnologyError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        Self::init_schema(conn)
    }

    fn init_schema(conn: Connection) -> Result<Self, TechnologyError> {
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS technologies (
                id TEXT PRIMARY KEY,
                version INTEGER NOT NULL,
                material TEXT NOT NULL,
                thickness_mm REAL NOT NULL,
                gas TEXT NOT NULL,
                nozzle TEXT NOT NULL,
                power_w INTEGER NOT NULL,
                params_json TEXT NOT NULL,
                craft_json TEXT NOT NULL,
                note TEXT NOT NULL,
                is_example INTEGER NOT NULL DEFAULT 0,
                verified INTEGER NOT NULL DEFAULT 0,
                author TEXT NOT NULL DEFAULT '',
                timestamp_s REAL NOT NULL DEFAULT 0.0,
                factory_version INTEGER
            );
            CREATE TABLE IF NOT EXISTS technology_versions (
                id TEXT NOT NULL,
                version INTEGER NOT NULL,
                material TEXT NOT NULL,
                thickness_mm REAL NOT NULL,
                gas TEXT NOT NULL,
                nozzle TEXT NOT NULL,
                power_w INTEGER NOT NULL,
                params_json TEXT NOT NULL,
                craft_json TEXT NOT NULL,
                note TEXT NOT NULL,
                is_example INTEGER NOT NULL DEFAULT 0,
                verified INTEGER NOT NULL DEFAULT 0,
                author TEXT NOT NULL DEFAULT '',
                timestamp_s REAL NOT NULL DEFAULT 0.0,
                is_factory INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (id, version)
            );
            CREATE INDEX IF NOT EXISTS idx_tech_key
                ON technologies (material, thickness_mm, gas, nozzle, power_w);
            "#,
        )?;
        Ok(Self { conn })
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    pub fn save(&mut self, tech: &Technology, is_factory: bool) -> Result<u32, TechnologyError> {
        if tech.id.trim().is_empty() {
            return Err(TechnologyError::Validation(
                "technology id must not be empty".to_string(),
            ));
        }
        let params_json = serde_json::to_string(&tech.params)?;
        let craft_json = serde_json::to_string(&tech.craft_defaults)?;

        let tx = self.conn.transaction()?;
        let cur_max: i64 = tx.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM technology_versions WHERE id = ?1",
            params![tech.id],
            |row| row.get(0),
        )?;
        let next_version = (cur_max + 1) as u32;

        let existing_factory: Option<i64> = tx
            .query_row(
                "SELECT factory_version FROM technologies WHERE id = ?1",
                params![tech.id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        let factory_version = if is_factory {
            Some(next_version as i64)
        } else {
            existing_factory
        };

        tx.execute(
            r#"
            INSERT INTO technology_versions (
                id, version, material, thickness_mm, gas, nozzle, power_w,
                params_json, craft_json, note, is_example, verified, author, timestamp_s, is_factory
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
            "#,
            params![
                tech.id,
                next_version as i64,
                tech.key.material,
                tech.key.thickness_mm,
                tech.key.gas,
                tech.key.nozzle,
                tech.key.power_w as i64,
                params_json,
                craft_json,
                tech.note,
                i64::from(tech.is_example),
                i64::from(tech.verified),
                tech.author,
                tech.timestamp_s,
                i64::from(is_factory),
            ],
        )?;

        tx.execute(
            r#"
            INSERT INTO technologies (
                id, version, material, thickness_mm, gas, nozzle, power_w,
                params_json, craft_json, note, is_example, verified, author, timestamp_s, factory_version
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
            ON CONFLICT(id) DO UPDATE SET
                version = excluded.version,
                material = excluded.material,
                thickness_mm = excluded.thickness_mm,
                gas = excluded.gas,
                nozzle = excluded.nozzle,
                power_w = excluded.power_w,
                params_json = excluded.params_json,
                craft_json = excluded.craft_json,
                note = excluded.note,
                is_example = excluded.is_example,
                verified = excluded.verified,
                author = excluded.author,
                timestamp_s = excluded.timestamp_s,
                factory_version = COALESCE(excluded.factory_version, technologies.factory_version)
            "#,
            params![
                tech.id,
                next_version as i64,
                tech.key.material,
                tech.key.thickness_mm,
                tech.key.gas,
                tech.key.nozzle,
                tech.key.power_w as i64,
                params_json,
                craft_json,
                tech.note,
                i64::from(tech.is_example),
                i64::from(tech.verified),
                tech.author,
                tech.timestamp_s,
                factory_version,
            ],
        )?;
        tx.commit()?;
        Ok(next_version)
    }

    pub fn get(&self, id: &str) -> Result<Option<Technology>, TechnologyError> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, version, material, thickness_mm, gas, nozzle, power_w,
                   params_json, craft_json, note, is_example, verified, author, timestamp_s
            FROM technologies WHERE id = ?1
            "#,
        )?;
        stmt.query_row(params![id], row_to_technology)
            .optional()
            .map_err(TechnologyError::Sqlite)
    }

    pub fn find_by_key(&self, key: &TechnologyKey) -> Result<Option<Technology>, TechnologyError> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, version, material, thickness_mm, gas, nozzle, power_w,
                   params_json, craft_json, note, is_example, verified, author, timestamp_s
            FROM technologies
            WHERE LOWER(material) = LOWER(?1)
              AND ABS(thickness_mm - ?2) <= 1e-6
              AND LOWER(gas) = LOWER(?3)
              AND LOWER(nozzle) = LOWER(?4)
              AND (power_w = ?5 OR power_w = 0 OR ?5 = 0)
            ORDER BY (CASE WHEN power_w = ?5 THEN 0 ELSE 1 END), version DESC
            LIMIT 1
            "#,
        )?;
        stmt.query_row(
            params![
                key.material.trim(),
                key.thickness_mm,
                key.gas.trim(),
                key.nozzle.trim(),
                key.power_w as i64,
            ],
            row_to_technology,
        )
        .optional()
        .map_err(TechnologyError::Sqlite)
    }

    pub fn list(&self) -> Result<Vec<Technology>, TechnologyError> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, version, material, thickness_mm, gas, nozzle, power_w,
                   params_json, craft_json, note, is_example, verified, author, timestamp_s
            FROM technologies
            ORDER BY material, thickness_mm, gas, nozzle, power_w, id
            "#,
        )?;
        let rows = stmt.query_map([], row_to_technology)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn history(&self, id: &str) -> Result<Vec<TechnologyVersion>, TechnologyError> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, version, author, note, timestamp_s
            FROM technology_versions
            WHERE id = ?1
            ORDER BY version ASC
            "#,
        )?;
        let rows = stmt.query_map(params![id], |row| {
            Ok(TechnologyVersion {
                id: row.get(0)?,
                version: row.get::<_, i64>(1)?.max(0) as u32,
                author: row.get(2)?,
                note: row.get(3)?,
                timestamp_s: row.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    fn get_version(&self, id: &str, version: u32) -> Result<Option<Technology>, TechnologyError> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, version, material, thickness_mm, gas, nozzle, power_w,
                   params_json, craft_json, note, is_example, verified, author, timestamp_s
            FROM technology_versions
            WHERE id = ?1 AND version = ?2
            "#,
        )?;
        stmt.query_row(params![id, version as i64], row_to_technology)
            .optional()
            .map_err(TechnologyError::Sqlite)
    }

    pub fn diff_factory(&self, id: &str) -> Result<TechnologyDiff, TechnologyError> {
        let current = self
            .get(id)?
            .ok_or_else(|| TechnologyError::NotFound(id.to_string()))?;

        let factory_ver: Option<i64> = self
            .conn
            .query_row(
                "SELECT factory_version FROM technologies WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        let baseline_ver = factory_ver.map(|v| v.max(1) as u32).unwrap_or(1);
        let baseline = self
            .get_version(id, baseline_ver)?
            .ok_or_else(|| TechnologyError::NotFound(format!("{id}@v{baseline_ver}")))?;

        let mut all_keys = IndexSet::new();
        for k in baseline.params.keys() {
            all_keys.insert(k.as_str());
        }
        for k in current.params.keys() {
            all_keys.insert(k.as_str());
        }

        let mut changed = Vec::new();
        for k in all_keys {
            let b = baseline.params.get(k).cloned().unwrap_or(Value::Null);
            let c = current.params.get(k).cloned().unwrap_or(Value::Null);
            if b != c {
                changed.push(ParamDiffEntry {
                    key: k.to_string(),
                    baseline: b,
                    current: c,
                });
            }
        }

        Ok(TechnologyDiff {
            id: id.to_string(),
            version: current.version,
            changed,
        })
    }

    pub fn revert(&mut self, id: &str, target_version: u32) -> Result<Technology, TechnologyError> {
        let mut target = self
            .get_version(id, target_version)?
            .ok_or_else(|| TechnologyError::NotFound(format!("{id}@v{target_version}")))?;
        target.note = format!("reverted to v{target_version}");
        let new_ver = self.save(&target, false)?;
        target.version = new_ver;
        Ok(target)
    }

    pub fn export_json(&self) -> Result<String, TechnologyError> {
        let items = self.list()?;
        let envelope = json!({
            "format": FORMAT,
            "schema_version": SCHEMA_VERSION,
            "technologies": items,
        });
        Ok(serde_json::to_string_pretty(&envelope)?)
    }

    pub fn import_json(&mut self, json_text: &str) -> Result<usize, TechnologyError> {
        let root: Value = serde_json::from_str(json_text)?;
        let list_val = match root {
            Value::Array(arr) => Value::Array(arr),
            Value::Object(mut obj) => obj.remove("technologies").ok_or_else(|| {
                TechnologyError::Validation("missing 'technologies' array".into())
            })?,
            _ => {
                return Err(TechnologyError::Validation(
                    "expected JSON object or array".into(),
                ));
            }
        };
        let items: Vec<Technology> = serde_json::from_value(list_val)?;
        let mut count = 0usize;
        for tech in items {
            let is_factory = tech.author.eq_ignore_ascii_case("factory");
            self.save(&tech, is_factory)?;
            count += 1;
        }
        Ok(count)
    }

    pub fn import_layer_xml(
        &mut self,
        xml_path: &Path,
        key: &TechnologyKey,
    ) -> Result<usize, TechnologyError> {
        let bytes = std::fs::read(xml_path)?;
        let xml =
            XmlParamFile::from_bytes(&bytes).map_err(|e| TechnologyError::Xml(e.to_string()))?;
        let mut params: IndexMap<String, Value> = IndexMap::new();
        for ((cat, k), raw_v) in &xml.values {
            let full_key = if k.contains('.') {
                k.clone()
            } else {
                format!("{cat}.{k}")
            };
            let parsed = if let Ok(i) = raw_v.trim().parse::<i64>() {
                Value::Number(i.into())
            } else if let Ok(f) = raw_v.trim().parse::<f64>()
                && f.is_finite()
            {
                serde_json::Number::from_f64(f)
                    .map(Value::Number)
                    .unwrap_or_else(|| Value::String(raw_v.clone()))
            } else if raw_v.eq_ignore_ascii_case("true") {
                Value::Bool(true)
            } else if raw_v.eq_ignore_ascii_case("false") {
                Value::Bool(false)
            } else {
                Value::String(raw_v.clone())
            };
            params.insert(full_key, parsed);
        }
        let id = format!(
            "xml_{}_{}_{}_{}_{}",
            key.material.to_ascii_lowercase().replace(' ', "_"),
            format!("{:.2}", key.thickness_mm).replace('.', "p"),
            key.gas.to_ascii_lowercase(),
            key.nozzle.to_ascii_lowercase(),
            key.power_w
        );
        let tech = Technology {
            id,
            version: 1,
            key: key.clone(),
            params,
            craft_defaults: IndexMap::new(),
            note: format!("imported from {}", xml_path.display()),
            is_example: false,
            verified: false,
            author: "import".to_string(),
            timestamp_s: 0.0,
        };
        self.save(&tech, true)?;
        Ok(1)
    }

    pub fn export_layer_xml(&self, ids: &[String], xml_path: &Path) -> Result<(), TechnologyError> {
        let mut xml = XmlParamFile::default();
        for (idx, id) in ids.iter().enumerate() {
            let tech = self
                .get(id)?
                .ok_or_else(|| TechnologyError::NotFound(id.clone()))?;
            let cat = format!("LayerParam_{idx}");
            for (k, v) in &tech.params {
                let s = match v {
                    Value::Bool(b) => if *b { "1" } else { "0" }.to_string(),
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                xml.set_raw(&cat, k, &s);
            }
        }
        let bytes = xml
            .to_bytes()
            .map_err(|e| TechnologyError::Xml(e.to_string()))?;
        if let Some(parent) = xml_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(xml_path, bytes)?;
        Ok(())
    }
}

pub fn apply_to_layer(tech: &Technology, layer: &mut LayerParams) {
    let mut process = IndexMap::new();
    for (k, v) in &tech.params {
        if let Some(num) = value_as_f64(v) {
            match k.as_str() {
                "GP.CutSpeed" => layer.speed = num,
                "GP.CutPower" => layer.duty_pct = num,
                "GP.CutFreq" => layer.frequency_hz = num,
                "GP.CutPeakCurrent" => layer.power_pct = num,
                "GP.CutGasType" => layer.gas = num.round_ties_even() as i32,
                "GP.CutAirPressure" => layer.gas_pressure = num,
                "GP.CutHeight" => layer.cut_height = num,
                _ => {
                    layer.params.insert(k.clone(), num);
                }
            }
        }
        process.insert(k.clone(), v.clone());
    }
    if let Ok(proc_val) = serde_json::to_value(process) {
        layer.extra.insert("process".to_string(), proc_val);
    }
    layer.extra.insert(
        "technology".to_string(),
        json!({
            "id": tech.id,
            "version": tech.version,
            "key": tech.key,
            "verified": tech.verified,
            "is_example": tech.is_example,
        }),
    );
}

fn apply_lead_json(dst: &mut LeadParams, src: &Value) {
    let Some(obj) = src.as_object() else {
        return;
    };
    if let Some(v) = obj.get("kind").and_then(Value::as_i64) {
        dst.kind = v as i32;
    }
    if let Some(v) = obj.get("angle_deg").and_then(Value::as_f64) {
        dst.angle_deg = v;
    }
    if let Some(v) = obj.get("length").and_then(Value::as_f64) {
        dst.length = v;
    }
    if let Some(v) = obj.get("radius").and_then(Value::as_f64) {
        dst.radius = v;
    }
    if let Some(v) = obj.get("at_corner").and_then(Value::as_bool) {
        dst.at_corner = v;
    }
}

pub fn apply_craft(tech: &Technology, doc: &mut Document) {
    if tech.craft_defaults.is_empty() {
        return;
    }
    for part in &mut doc.parts {
        if let Some(v) = tech.craft_defaults.get("kerf_comp").and_then(Value::as_i64) {
            part.craft.kerf_comp = v as i32;
        }
        if let Some(v) = tech
            .craft_defaults
            .get("kerf_width")
            .and_then(Value::as_f64)
        {
            part.craft.kerf_width = v;
        }
        if let Some(li) = tech.craft_defaults.get("lead_in") {
            apply_lead_json(&mut part.craft.lead_in, li);
        }
        if let Some(lo) = tech.craft_defaults.get("lead_out") {
            apply_lead_json(&mut part.craft.lead_out, lo);
        }
    }
}

pub fn validate_param(key: &str, value: &Value, strict: bool) -> Result<Value, TechnologyError> {
    let Some(reg) = param_registry() else {
        return Ok(value.clone());
    };
    let def = reg.get("LayerPara.xml", key);
    let Some(d) = def else {
        if !strict {
            return Ok(value.clone());
        }
        return Err(TechnologyError::Validation(format!(
            "{key} is not a layer parameter"
        )));
    };
    match d.type_name.as_str() {
        "string" => Ok(Value::String(
            value
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| value.to_string()),
        )),
        "bool" => {
            let b = match value {
                Value::Bool(b) => *b,
                Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
                Value::String(s) => matches!(
                    s.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes" | "on"
                ),
                _ => {
                    return Err(TechnologyError::Validation(format!(
                        "{key}: invalid bool value"
                    )));
                }
            };
            Ok(Value::Bool(b))
        }
        t => {
            let Some(num) = value_as_f64(value) else {
                return Err(TechnologyError::Validation(format!(
                    "{key}: expected numeric value"
                )));
            };
            let out = if t == "int" || t == "enum" {
                Value::Number((num.round_ties_even() as i64).into())
            } else {
                let n = serde_json::Number::from_f64(num).ok_or_else(|| {
                    TechnologyError::Validation(format!("{key}: non-finite number"))
                })?;
                Value::Number(n)
            };
            if strict
                && let (Some(min), Some(max)) = (d.min, d.max)
                && max > min
                && (num < min || num > max)
            {
                return Err(TechnologyError::Validation(format!(
                    "{key}: {num} outside [{min}, {max}] {}",
                    d.unit
                )));
            }
            Ok(out)
        }
    }
}

pub fn layer_registry_count() -> usize {
    LAYER_GP_PARAM_COUNT
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn technology_json_and_layer_xml_roundtrip() {
        let mut store = TechnologyStore::open_in_memory().unwrap();
        let key = TechnologyKey {
            material: "304".into(),
            thickness_mm: 2.0,
            gas: "N2".into(),
            nozzle: "D1.2".into(),
            power_w: 2000,
        };
        let mut params = IndexMap::new();
        params.insert("GP.CutSpeed".into(), json!(180.0));
        params.insert("GP.CutPower".into(), json!(90.0));
        let tech = Technology {
            id: "ss304_2mm".into(),
            version: 1,
            key: key.clone(),
            params,
            craft_defaults: IndexMap::new(),
            note: "factory".into(),
            is_example: false,
            verified: true,
            author: "factory".into(),
            timestamp_s: 1.0,
        };
        store.save(&tech, true).unwrap();

        let dumped = store.export_json().unwrap();
        let mut restored = TechnologyStore::open_in_memory().unwrap();
        assert_eq!(restored.import_json(&dumped).unwrap(), 1);
        assert_eq!(
            restored.get("ss304_2mm").unwrap().unwrap().params["GP.CutSpeed"],
            json!(180.0)
        );

        let dir = tempdir().unwrap();
        let xml_path = dir.path().join("LayerPara.xml");
        store
            .export_layer_xml(&["ss304_2mm".into()], &xml_path)
            .unwrap();
        let mut xml_store = TechnologyStore::open_in_memory().unwrap();
        assert_eq!(xml_store.import_layer_xml(&xml_path, &key).unwrap(), 1);
        assert_eq!(xml_store.list().unwrap().len(), 1);
    }
}
