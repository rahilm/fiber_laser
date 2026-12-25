//! SQLite-backed `TechnologyStore` (`material × thickness × gas × nozzle × power_w -> 164 GP.*`
//! parameters) with per-profile databases, one-time 9-recipe example seeding, soft-delete/restore
//! (`\x1f` key-retirement sentinel), rename-keeping-ID, version deduplication, history/revert/diff/
//! compare, `.bad` corruption quarantine, and JSON / 11-layer `LayerPara.xml` import/export.

use crate::thickness;
use indexmap::{IndexMap, IndexSet};
use parking_lot::Mutex;
use rslaser_formats_cad::params::{ParamRegistry, XmlParamFile};
use rslaser_machine::api::{LaserSourceKind, MachineProfile};
use rslaser_model::{Document, LayerParams, LeadParams};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use thiserror::Error;

pub const FORMAT: &str = "rslaser-technology/1";
pub const LEGACY_FORMAT: &str = "rslaser-technology/0";
pub const SCHEMA_VERSION: u32 = 1;
pub const LAYER_GP_PARAM_COUNT: usize = 164;
pub const MAX_XML_LAYERS: usize = 11;
pub const GAS_NAMES: [&str; 6] = [
    "Air",
    "O2",
    "N2",
    "High-pressure air",
    "High-pressure O2",
    "High-pressure N2",
];
pub const EXAMPLE_NOTE: &str = "EXAMPLE VALUES: verify on your machine before cutting.";
/// `GP.ManuType` -> pierce stage count (`FUN_00464e10` / `LayerView`).
pub const PIERCE_STAGES: [(i64, usize); 8] = [
    (0, 0),
    (1, 0),
    (2, 1),
    (3, 2),
    (4, 3),
    (5, 0),
    (6, 4),
    (7, 5),
];

/// Sentinel prefix written into `technologies.nozzle` on soft-delete so the unique key index
/// allows a fresh recipe with the same key while `technology_versions` retains the real key.
const RETIRED_PREFIX: char = '\x1f';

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
    #[error("technology key already exists: {key} (id={existing_id})")]
    KeyExists { key: String, existing_id: String },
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

/// Number of pierce stages activated by `GP.ManuType`.
pub fn pierce_stages(manu_type: i64) -> usize {
    PIERCE_STAGES
        .iter()
        .find_map(|&(m, s)| (m == manu_type).then_some(s))
        .unwrap_or(0)
}

/// Typical handbook material density (`g/cm³`) for costing fallback.
pub fn material_density_g_cm3(material: &str) -> Option<f64> {
    let m = material.trim().to_ascii_lowercase();
    if m.contains("mild") || m.contains("s235") || m.contains("s355") || m.contains("carbon") {
        Some(7.85)
    } else if m.contains("stainless")
        || m.contains("1.4301")
        || m.contains("304")
        || m.contains("316")
    {
        Some(7.93)
    } else if m.contains("alumin")
        || m.contains("almg")
        || m.contains("al5052")
        || m.contains("6061")
    {
        Some(2.67)
    } else if m.contains("copper") || m.contains("cu-") || m.contains("cuetp") {
        Some(8.96)
    } else if m.contains("brass") {
        Some(8.50)
    } else if m.contains("titanium") {
        Some(4.43)
    } else if m.contains("acrylic") || m.contains("pmma") {
        Some(1.18)
    } else if m.contains("mdf") {
        Some(0.75)
    } else if m.contains("birch") || m.contains("plywood") {
        Some(0.65)
    } else if m.contains("basswood") || m.contains("balsa") {
        Some(0.42)
    } else if m.contains("leather") {
        Some(0.86)
    } else if m.contains("cardstock") || m.contains("kraft") || m.contains("paper") {
        Some(0.70)
    } else if m.contains("abs") || m.contains("polycarbonate") {
        Some(1.05)
    } else {
        None
    }
}

fn param_registry() -> Option<&'static ParamRegistry> {
    static REG: OnceLock<Option<ParamRegistry>> = OnceLock::new();
    REG.get_or_init(|| ParamRegistry::embedded().ok()).as_ref()
}

fn sanitize_profile_id(profile_id: &str) -> String {
    let cleaned: String = profile_id
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        "default".to_string()
    } else {
        cleaned
    }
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

fn json_values_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(na), Value::Number(nb)) => {
            if let (Some(fa), Some(fb)) = (na.as_f64(), nb.as_f64()) {
                let diff = (fa - fb).abs();
                diff <= 1e-12 || diff <= 1e-12 * fa.abs().max(fb.abs())
            } else {
                na == nb
            }
        }
        (Value::Array(aa), Value::Array(ab)) => {
            aa.len() == ab.len() && aa.iter().zip(ab.iter()).all(|(x, y)| json_values_eq(x, y))
        }
        (Value::Object(oa), Value::Object(ob)) => {
            oa.len() == ob.len()
                && oa
                    .iter()
                    .all(|(k, va)| ob.get(k).is_some_and(|vb| json_values_eq(va, vb)))
        }
        _ => a == b,
    }
}

fn params_map_eq(a: &IndexMap<String, Value>, b: &IndexMap<String, Value>) -> bool {
    a.len() == b.len()
        && a.iter()
            .all(|(k, va)| b.get(k).is_some_and(|vb| json_values_eq(va, vb)))
}

fn tech_content_eq(a: &Technology, b: &Technology) -> bool {
    a.key.material == b.key.material
        && (a.key.thickness_mm - b.key.thickness_mm).abs() <= 1e-9
        && a.key.gas == b.key.gas
        && a.key.nozzle == b.key.nozzle
        && a.key.power_w == b.key.power_w
        && params_map_eq(&a.params, &b.params)
        && params_map_eq(&a.craft_defaults, &b.craft_defaults)
        && a.note == b.note
        && a.is_example == b.is_example
        && a.verified == b.verified
        && a.author == b.author
}

fn escape_xml(s: &str) -> String {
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

fn gas_index(gas: &str) -> i64 {
    let g = gas.trim().to_ascii_lowercase();
    if g == "o2" || g.contains("oxygen") {
        1
    } else if g == "n2" || g.contains("nitrogen") {
        2
    } else {
        0
    }
}

struct ExampleSpec {
    id: &'static str,
    material: &'static str,
    density_g_cm3: f64,
    gas: &'static str,
    nozzle: &'static str,
    thickness_mm: f64,
    speed: f64,
    peak: i64,
    pressure_bar: f64,
    cut_height: f64,
    focus_pos: f64,
    /// `(height_mm, peak_pct, duty_pct, freq_hz, delay_ms)` in execution order (outer -> inner).
    stages: &'static [(f64, i64, i64, i64, i64)],
}

const EXAMPLE_SPECS: &[ExampleSpec] = &[
    ExampleSpec {
        id: "1",
        material: "Mild steel S235",
        density_g_cm3: 7.85,
        gas: "O2",
        nozzle: "1.0 double",
        thickness_mm: 1.0,
        speed: 100.0,
        peak: 60,
        pressure_bar: 1.0,
        cut_height: 1.0,
        focus_pos: 1.0,
        stages: &[(3.0, 50, 50, 1000, 200)],
    },
    ExampleSpec {
        id: "2",
        material: "Mild steel S235",
        density_g_cm3: 7.85,
        gas: "O2",
        nozzle: "1.2 double",
        thickness_mm: 3.0,
        speed: 45.0,
        peak: 100,
        pressure_bar: 0.8,
        cut_height: 1.0,
        focus_pos: 2.0,
        stages: &[(4.0, 70, 60, 1000, 400)],
    },
    ExampleSpec {
        id: "3",
        material: "Mild steel S235",
        density_g_cm3: 7.85,
        gas: "O2",
        nozzle: "1.5 double",
        thickness_mm: 6.0,
        speed: 22.0,
        peak: 100,
        pressure_bar: 0.6,
        cut_height: 1.0,
        focus_pos: 3.0,
        stages: &[(6.0, 80, 60, 500, 800), (3.0, 100, 80, 1000, 400)],
    },
    ExampleSpec {
        id: "4",
        material: "Stainless steel 1.4301",
        density_g_cm3: 7.93,
        gas: "N2",
        nozzle: "1.2 single",
        thickness_mm: 1.0,
        speed: 300.0,
        peak: 100,
        pressure_bar: 10.0,
        cut_height: 0.8,
        focus_pos: -1.0,
        stages: &[(2.0, 80, 100, 5000, 100)],
    },
    ExampleSpec {
        id: "5",
        material: "Stainless steel 1.4301",
        density_g_cm3: 7.93,
        gas: "N2",
        nozzle: "1.5 single",
        thickness_mm: 2.0,
        speed: 100.0,
        peak: 100,
        pressure_bar: 12.0,
        cut_height: 0.8,
        focus_pos: -2.0,
        stages: &[(3.0, 100, 100, 5000, 200)],
    },
    ExampleSpec {
        id: "6",
        material: "Stainless steel 1.4301",
        density_g_cm3: 7.93,
        gas: "N2",
        nozzle: "1.5 single",
        thickness_mm: 3.0,
        speed: 40.0,
        peak: 100,
        pressure_bar: 14.0,
        cut_height: 0.8,
        focus_pos: -3.0,
        stages: &[(4.0, 100, 80, 3000, 400)],
    },
    ExampleSpec {
        id: "7",
        material: "Aluminium AlMg3",
        density_g_cm3: 2.67,
        gas: "N2",
        nozzle: "1.2 single",
        thickness_mm: 1.0,
        speed: 220.0,
        peak: 100,
        pressure_bar: 10.0,
        cut_height: 0.8,
        focus_pos: -1.0,
        stages: &[(2.0, 80, 100, 5000, 100)],
    },
    ExampleSpec {
        id: "8",
        material: "Aluminium AlMg3",
        density_g_cm3: 2.67,
        gas: "N2",
        nozzle: "1.5 single",
        thickness_mm: 2.0,
        speed: 70.0,
        peak: 100,
        pressure_bar: 12.0,
        cut_height: 0.8,
        focus_pos: -2.0,
        stages: &[(3.0, 100, 100, 5000, 300)],
    },
    ExampleSpec {
        id: "9",
        material: "Aluminium AlMg3",
        density_g_cm3: 2.67,
        gas: "N2",
        nozzle: "1.5 single",
        thickness_mm: 3.0,
        speed: 25.0,
        peak: 100,
        pressure_bar: 14.0,
        cut_height: 0.8,
        focus_pos: -3.0,
        stages: &[(4.0, 100, 80, 3000, 600)],
    },
];

/// Build the 9 canonical seeded example recipes (`Mild steel S235`, `Stainless steel 1.4301`,
/// `Aluminium AlMg3`).
pub fn example_recipes() -> Vec<(Technology, f64)> {
    EXAMPLE_SPECS
        .iter()
        .map(|spec| {
            let g_idx = gas_index(spec.gas);
            let manu_type = match spec.stages.len() {
                1 => 2,
                2 => 3,
                3 => 4,
                4 => 6,
                5 => 7,
                _ => 0,
            };
            let mut params = IndexMap::new();
            params.insert("GP.CutSpeed".to_string(), json!(spec.speed));
            params.insert("GP.CutPeakCurrent".to_string(), json!(spec.peak));
            params.insert("GP.CutPower".to_string(), json!(100));
            params.insert("GP.CutFreq".to_string(), json!(5000));
            params.insert("GP.CutGasType".to_string(), json!(g_idx));
            params.insert("GP.CutAirPressure".to_string(), json!(spec.pressure_bar));
            params.insert("GP.CutHeight".to_string(), json!(spec.cut_height));
            params.insert("GP.CutFocusPos".to_string(), json!(spec.focus_pos));
            params.insert("GP.ManuType".to_string(), json!(manu_type));

            // Stage 0 is executed last (immediately before cutting).
            for (s, &(h, pk, duty, freq, ms)) in spec.stages.iter().rev().enumerate() {
                params.insert(format!("GP.DrillHeight{s}"), json!(h));
                params.insert(format!("GP.DrillPeakCurrent{s}"), json!(pk));
                params.insert(format!("GP.DrillPower{s}"), json!(duty));
                params.insert(format!("GP.DrillFreq{s}"), json!(freq));
                params.insert(format!("GP.DrillDelay{s}"), json!(ms));
                params.insert(format!("GP.DrillGasType{s}"), json!(g_idx));
                params.insert(format!("GP.DrillGasPressure{s}"), json!(spec.pressure_bar));
                params.insert(format!("GP.DrillFocusPos{s}"), json!(spec.focus_pos));
            }

            let kerf = ((0.1 + 0.02 * spec.thickness_mm) * 100.0).round_ties_even() / 100.0;
            let lead_len = ((2.0 + spec.thickness_mm / 2.0) * 10.0).round_ties_even() / 10.0;
            let mj_len = ((0.3 + 0.1 * spec.thickness_mm) * 10.0).round_ties_even() / 10.0;
            let mut craft_defaults = IndexMap::new();
            craft_defaults.insert(
                "lead_in".to_string(),
                json!({
                    "kind": 1,
                    "angle_deg": 90.0,
                    "length": lead_len,
                    "radius": 1.0,
                    "at_corner": false,
                }),
            );
            craft_defaults.insert(
                "lead_out".to_string(),
                json!({
                    "kind": 0,
                    "angle_deg": 90.0,
                    "length": 0.0,
                    "radius": 0.0,
                    "at_corner": false,
                }),
            );
            craft_defaults.insert("kerf_comp".to_string(), json!(1));
            craft_defaults.insert("kerf_width".to_string(), json!(kerf));
            craft_defaults.insert(
                "micro_joint".to_string(),
                json!({
                    "kind": 0,
                    "count": 0,
                    "distance": 100.0,
                    "length": mj_len,
                    "min_size": 0.0,
                }),
            );

            let tech = Technology {
                id: spec.id.to_string(),
                version: 1,
                key: TechnologyKey {
                    material: spec.material.to_string(),
                    thickness_mm: spec.thickness_mm,
                    gas: spec.gas.to_string(),
                    nozzle: spec.nozzle.to_string(),
                    power_w: 1500,
                },
                params,
                craft_defaults,
                note: EXAMPLE_NOTE.to_string(),
                is_example: true,
                verified: false,
                author: "factory".to_string(),
                timestamp_s: 0.0,
            };
            (tech, spec.density_g_cm3)
        })
        .collect()
}

struct NonMetalExampleSpec {
    id: &'static str,
    material: &'static str,
    density_g_cm3: f64,
    gas: &'static str,
    nozzle: &'static str,
    thickness_mm: f64,
    base_speed_20w: f64,
    peak_pct: i64,
    freq_hz: i64,
    kerf_mm: f64,
}

const BENCH_GANTRY_SPECS: &[NonMetalExampleSpec; 9] = &[
    NonMetalExampleSpec {
        id: "1",
        material: "Birch Plywood",
        density_g_cm3: 0.65,
        gas: "Air",
        nozzle: "Air assist",
        thickness_mm: 3.0,
        base_speed_20w: 12.0,
        peak_pct: 90,
        freq_hz: 1000,
        kerf_mm: 0.15,
    },
    NonMetalExampleSpec {
        id: "2",
        material: "Birch Plywood",
        density_g_cm3: 0.65,
        gas: "Air",
        nozzle: "Air assist",
        thickness_mm: 6.0,
        base_speed_20w: 5.0,
        peak_pct: 100,
        freq_hz: 1000,
        kerf_mm: 0.18,
    },
    NonMetalExampleSpec {
        id: "3",
        material: "Cast Acrylic",
        density_g_cm3: 1.18,
        gas: "Air",
        nozzle: "Low air",
        thickness_mm: 3.0,
        base_speed_20w: 10.0,
        peak_pct: 90,
        freq_hz: 5000,
        kerf_mm: 0.14,
    },
    NonMetalExampleSpec {
        id: "4",
        material: "Cast Acrylic",
        density_g_cm3: 1.18,
        gas: "Air",
        nozzle: "Low air",
        thickness_mm: 5.0,
        base_speed_20w: 5.5,
        peak_pct: 100,
        freq_hz: 5000,
        kerf_mm: 0.16,
    },
    NonMetalExampleSpec {
        id: "5",
        material: "MDF",
        density_g_cm3: 0.75,
        gas: "Air",
        nozzle: "Air assist",
        thickness_mm: 3.0,
        base_speed_20w: 9.0,
        peak_pct: 95,
        freq_hz: 1000,
        kerf_mm: 0.15,
    },
    NonMetalExampleSpec {
        id: "6",
        material: "Basswood",
        density_g_cm3: 0.42,
        gas: "Air",
        nozzle: "Air assist",
        thickness_mm: 4.0,
        base_speed_20w: 14.0,
        peak_pct: 85,
        freq_hz: 1000,
        kerf_mm: 0.14,
    },
    NonMetalExampleSpec {
        id: "7",
        material: "Leather",
        density_g_cm3: 0.86,
        gas: "Air",
        nozzle: "Air assist",
        thickness_mm: 2.0,
        base_speed_20w: 18.0,
        peak_pct: 70,
        freq_hz: 2000,
        kerf_mm: 0.12,
    },
    NonMetalExampleSpec {
        id: "8",
        material: "Kraft Cardstock",
        density_g_cm3: 0.70,
        gas: "Air",
        nozzle: "Air assist",
        thickness_mm: 0.5,
        base_speed_20w: 45.0,
        peak_pct: 35,
        freq_hz: 2000,
        kerf_mm: 0.08,
    },
    NonMetalExampleSpec {
        id: "9",
        material: "Anodized Aluminium Mark",
        density_g_cm3: 2.70,
        gas: "Air",
        nozzle: "Focus lens",
        thickness_mm: 1.0,
        base_speed_20w: 80.0,
        peak_pct: 60,
        freq_hz: 5000,
        kerf_mm: 0.06,
    },
];

const GALVO_MARK_SPECS: &[NonMetalExampleSpec; 9] = &[
    NonMetalExampleSpec {
        id: "1",
        material: "Anodized Aluminium Mark",
        density_g_cm3: 2.70,
        gas: "Air",
        nozzle: "F-theta 163mm",
        thickness_mm: 1.0,
        base_speed_20w: 800.0,
        peak_pct: 45,
        freq_hz: 60_000,
        kerf_mm: 0.03,
    },
    NonMetalExampleSpec {
        id: "2",
        material: "Stainless Steel Anneal Black",
        density_g_cm3: 7.93,
        gas: "Air",
        nozzle: "F-theta 163mm",
        thickness_mm: 1.0,
        base_speed_20w: 250.0,
        peak_pct: 55,
        freq_hz: 80_000,
        kerf_mm: 0.03,
    },
    NonMetalExampleSpec {
        id: "3",
        material: "Stainless Steel Deep Engrave",
        density_g_cm3: 7.93,
        gas: "Air",
        nozzle: "F-theta 163mm",
        thickness_mm: 1.5,
        base_speed_20w: 500.0,
        peak_pct: 90,
        freq_hz: 30_000,
        kerf_mm: 0.04,
    },
    NonMetalExampleSpec {
        id: "4",
        material: "Brass Tag Engrave",
        density_g_cm3: 8.50,
        gas: "Air",
        nozzle: "F-theta 163mm",
        thickness_mm: 1.0,
        base_speed_20w: 450.0,
        peak_pct: 80,
        freq_hz: 40_000,
        kerf_mm: 0.04,
    },
    NonMetalExampleSpec {
        id: "5",
        material: "Titanium Color Mark",
        density_g_cm3: 4.43,
        gas: "Air",
        nozzle: "F-theta 163mm",
        thickness_mm: 1.0,
        base_speed_20w: 600.0,
        peak_pct: 40,
        freq_hz: 100_000,
        kerf_mm: 0.03,
    },
    NonMetalExampleSpec {
        id: "6",
        material: "ABS / Polycarbonate Mark",
        density_g_cm3: 1.05,
        gas: "Air",
        nozzle: "F-theta 163mm",
        thickness_mm: 2.0,
        base_speed_20w: 1200.0,
        peak_pct: 25,
        freq_hz: 50_000,
        kerf_mm: 0.04,
    },
    NonMetalExampleSpec {
        id: "7",
        material: "Copper Foil Trim",
        density_g_cm3: 8.96,
        gas: "Air",
        nozzle: "F-theta 163mm",
        thickness_mm: 0.1,
        base_speed_20w: 150.0,
        peak_pct: 95,
        freq_hz: 30_000,
        kerf_mm: 0.03,
    },
    NonMetalExampleSpec {
        id: "8",
        material: "Coated Steel Plate Mark",
        density_g_cm3: 7.85,
        gas: "Air",
        nozzle: "F-theta 163mm",
        thickness_mm: 1.2,
        base_speed_20w: 900.0,
        peak_pct: 50,
        freq_hz: 50_000,
        kerf_mm: 0.03,
    },
    NonMetalExampleSpec {
        id: "9",
        material: "Cast Acrylic Surface Mark",
        density_g_cm3: 1.18,
        gas: "Air",
        nozzle: "F-theta 163mm",
        thickness_mm: 3.0,
        base_speed_20w: 700.0,
        peak_pct: 30,
        freq_hz: 45_000,
        kerf_mm: 0.04,
    },
];

/// Build 9 machine-appropriate seeded example recipes tailored to `profile.driver_kind`,
/// `profile.laser_source()`, and `profile.rated_power_w()`.
pub fn example_recipes_for_profile(profile: &MachineProfile) -> Vec<(Technology, f64)> {
    if profile.driver_kind.eq_ignore_ascii_case("fscut") {
        return example_recipes();
    }

    let power_w = (profile.rated_power_w().round() as u32).max(1);
    let source = profile.laser_source();

    if source == LaserSourceKind::Fiber && !profile.driver_kind.eq_ignore_ascii_case("galvo") {
        let power_scale = (profile.rated_power_w() / 1500.0).clamp(0.25, 4.0);
        return example_recipes()
            .into_iter()
            .map(|(mut tech, density)| {
                tech.key.power_w = power_w;
                if let Some(spd) = tech.params.get("GP.CutSpeed").and_then(value_as_f64) {
                    let scaled = ((spd * power_scale) * 10.0).round_ties_even() / 10.0;
                    tech.params
                        .insert("GP.CutSpeed".to_string(), json!(scaled.max(1.0)));
                }
                if !profile.has_height_follower() {
                    tech.params.insert("GP.ManuType".to_string(), json!(0));
                }
                (tech, density)
            })
            .collect();
    }

    let is_galvo =
        profile.driver_kind.eq_ignore_ascii_case("galvo") || source == LaserSourceKind::UvMopa;
    let specs: &[NonMetalExampleSpec; 9] = if is_galvo {
        GALVO_MARK_SPECS
    } else {
        BENCH_GANTRY_SPECS
    };
    let speed_scale = if is_galvo {
        (profile.rated_power_w() / 30.0).clamp(0.5, 3.0)
    } else {
        (profile.rated_power_w() / 20.0).sqrt().clamp(0.6, 4.5)
    };
    let air_pressure = if profile.has_assist_gas() { 0.8 } else { 0.0 };

    specs
        .iter()
        .map(|spec| {
            let speed = ((spec.base_speed_20w * speed_scale) * 10.0).round_ties_even() / 10.0;
            let mut params = IndexMap::new();
            params.insert("GP.CutSpeed".to_string(), json!(speed.max(1.0)));
            params.insert("GP.CutPeakCurrent".to_string(), json!(spec.peak_pct));
            params.insert("GP.CutPower".to_string(), json!(100));
            params.insert("GP.CutFreq".to_string(), json!(spec.freq_hz));
            params.insert("GP.CutGasType".to_string(), json!(0)); // Air
            params.insert("GP.CutAirPressure".to_string(), json!(air_pressure));
            params.insert("GP.CutHeight".to_string(), json!(0.0));
            params.insert("GP.CutFocusPos".to_string(), json!(0.0));
            params.insert("GP.ManuType".to_string(), json!(0)); // No multi-stage capacitive pierce

            let mut craft_defaults = IndexMap::new();
            craft_defaults.insert(
                "lead_in".to_string(),
                json!({
                    "kind": 0,
                    "angle_deg": 90.0,
                    "length": 0.0,
                    "radius": 0.0,
                    "at_corner": false,
                }),
            );
            craft_defaults.insert(
                "lead_out".to_string(),
                json!({
                    "kind": 0,
                    "angle_deg": 90.0,
                    "length": 0.0,
                    "radius": 0.0,
                    "at_corner": false,
                }),
            );
            craft_defaults.insert("kerf_comp".to_string(), json!(0));
            craft_defaults.insert("kerf_width".to_string(), json!(spec.kerf_mm));
            craft_defaults.insert(
                "micro_joint".to_string(),
                json!({
                    "kind": 0,
                    "count": 0,
                    "distance": 100.0,
                    "length": 0.0,
                    "min_size": 0.0,
                }),
            );

            let tech = Technology {
                id: spec.id.to_string(),
                version: 1,
                key: TechnologyKey {
                    material: spec.material.to_string(),
                    thickness_mm: spec.thickness_mm,
                    gas: spec.gas.to_string(),
                    nozzle: spec.nozzle.to_string(),
                    power_w,
                },
                params,
                craft_defaults,
                note: EXAMPLE_NOTE.to_string(),
                is_example: true,
                verified: false,
                author: "factory".to_string(),
                timestamp_s: 0.0,
            };
            (tech, spec.density_g_cm3)
        })
        .collect()
}

fn quarantine_sqlite_file(path: &Path) {
    let mut bad_name = path.as_os_str().to_os_string();
    bad_name.push(".bad");
    let bad_path = PathBuf::from(bad_name);
    let _ = std::fs::rename(path, &bad_path);
    for side in ["-wal", "-shm", "-journal"] {
        let mut s_from = path.as_os_str().to_os_string();
        s_from.push(side);
        let from = PathBuf::from(s_from);
        if from.exists() {
            let mut s_to = bad_path.as_os_str().to_os_string();
            s_to.push(side);
            let _ = std::fs::rename(from, PathBuf::from(s_to));
        }
    }
}

type TechMeta = (String, Option<f64>, Option<f64>);

#[derive(Default)]
struct TechCache {
    list: Option<Vec<Technology>>,
    list_deleted: Option<Vec<Technology>>,
    by_id: IndexMap<String, Option<Technology>>,
    meta_by_id: IndexMap<String, Option<TechMeta>>,
}

/// SQLite-backed technology database with append-only version history and in-memory read cache.
pub struct TechnologyStore {
    conn: Connection,
    path: Option<PathBuf>,
    profile: String,
    load_error: String,
    generation: AtomicU64,
    cache: Mutex<TechCache>,
    #[cfg(test)]
    db_reads: AtomicU64,
}

impl std::fmt::Debug for TechnologyStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TechnologyStore")
            .field("profile", &self.profile)
            .field("path", &self.path)
            .field("generation", &self.generation())
            .finish_non_exhaustive()
    }
}

impl TechnologyStore {
    pub fn open_in_memory() -> Result<Self, TechnologyError> {
        let conn = Connection::open_in_memory()?;
        Self::init_schema(conn, None, "memory".to_string(), String::new())
    }

    pub fn open_file(path: &Path) -> Result<Self, TechnologyError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        Self::init_schema(
            conn,
            Some(path.to_path_buf()),
            "file".to_string(),
            String::new(),
        )
    }

    /// Open `<data_dir>/technology/<profile.id>.sqlite3`, quarantining corrupt databases
    /// to `<name>.bad` and seeding 9 machine-appropriate example recipes once per database.
    pub fn open_for_machine_profile(
        data_dir: &Path,
        profile: &MachineProfile,
    ) -> Result<Self, TechnologyError> {
        let mut store = Self::open_for_profile_with_options(data_dir, &profile.id, false)?;
        if store.meta("seeded_examples")?.is_none() {
            store.seed_examples_for_profile(profile)?;
        }
        Ok(store)
    }

    /// Open `<data_dir>/technology/<profile_id>.sqlite3`, quarantining corrupt databases
    /// to `<name>.bad` and seeding the 9 canonical example recipes once per database.
    pub fn open_for_profile(data_dir: &Path, profile_id: &str) -> Result<Self, TechnologyError> {
        Self::open_for_profile_with_options(data_dir, profile_id, true)
    }

    pub fn open_for_profile_with_options(
        data_dir: &Path,
        profile_id: &str,
        seed_examples: bool,
    ) -> Result<Self, TechnologyError> {
        let safe = sanitize_profile_id(profile_id);
        let dir = data_dir.join("technology");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{safe}.sqlite3"));

        let mut store = match Self::try_open_and_check(&path, safe.clone()) {
            Ok(s) => s,
            Err(err) => {
                let err_msg = err.to_string();
                quarantine_sqlite_file(&path);
                let conn = Connection::open(&path)?;
                Self::init_schema(conn, Some(path.clone()), safe, err_msg)?
            }
        };

        if seed_examples && store.meta("seeded_examples")?.is_none() {
            store.seed_examples()?;
        }
        Ok(store)
    }

    fn try_open_and_check(path: &Path, profile: String) -> Result<Self, TechnologyError> {
        let conn = Connection::open(path)?;
        let check: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
        if !check.eq_ignore_ascii_case("ok") {
            return Err(TechnologyError::Sqlite(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT),
                Some(check),
            )));
        }
        Self::init_schema(conn, Some(path.to_path_buf()), profile, String::new())
    }

    fn ensure_column(
        conn: &Connection,
        table: &str,
        col: &str,
        ddl: &str,
    ) -> Result<(), TechnologyError> {
        let exists = {
            let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
            let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
            let mut found = false;
            for r in rows {
                if r? == col {
                    found = true;
                }
            }
            found
        };
        if !exists {
            conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {col} {ddl};"))?;
        }
        Ok(())
    }

    fn init_schema(
        conn: Connection,
        path: Option<PathBuf>,
        profile: String,
        load_error: String,
    ) -> Result<Self, TechnologyError> {
        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS meta (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL
            );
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
                factory_version INTEGER,
                deleted INTEGER NOT NULL DEFAULT 0,
                origin TEXT NOT NULL DEFAULT 'user',
                density_g_cm3 REAL,
                gas_flow_l_min REAL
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
        // Migrate older DBs missing newer columns.
        Self::ensure_column(
            &conn,
            "technologies",
            "deleted",
            "INTEGER NOT NULL DEFAULT 0",
        )?;
        Self::ensure_column(
            &conn,
            "technologies",
            "origin",
            "TEXT NOT NULL DEFAULT 'user'",
        )?;
        Self::ensure_column(&conn, "technologies", "density_g_cm3", "REAL")?;
        Self::ensure_column(&conn, "technologies", "gas_flow_l_min", "REAL")?;
        conn.execute_batch(
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_tech_unique_key \
             ON technologies (material, thickness_mm, gas, nozzle, power_w);",
        )?;
        let store = Self {
            conn,
            path,
            profile,
            load_error,
            generation: AtomicU64::new(0),
            cache: Mutex::new(TechCache::default()),
            #[cfg(test)]
            db_reads: AtomicU64::new(0),
        };
        if store.meta("schema")?.is_none() {
            store.set_meta("schema", &SCHEMA_VERSION.to_string())?;
        }
        Ok(store)
    }

    fn meta(&self, key: &str) -> Result<Option<String>, TechnologyError> {
        self.conn
            .query_row("SELECT value FROM meta WHERE key = ?1", params![key], |r| {
                r.get(0)
            })
            .optional()
            .map_err(TechnologyError::Sqlite)
    }

    fn set_meta(&self, key: &str, value: &str) -> Result<(), TechnologyError> {
        self.conn.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn profile(&self) -> &str {
        &self.profile
    }

    pub fn load_error(&self) -> &str {
        &self.load_error
    }

    /// Monotonically increasing cache generation counter, bumped on every mutation.
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Clear all cached reads and bump [`Self::generation`].
    pub fn invalidate_cache(&self) {
        let mut cache = self.cache.lock();
        cache.list = None;
        cache.list_deleted = None;
        cache.by_id.clear();
        cache.meta_by_id.clear();
        self.generation.fetch_add(1, Ordering::Release);
    }

    /// Seed the 9 canonical example recipes once and record `meta.seeded_examples = "1"`.
    pub fn seed_examples(&mut self) -> Result<usize, TechnologyError> {
        let mut inserted = 0usize;
        for (tech, density) in example_recipes() {
            if self.get(&tech.id)?.is_none() && self.find_by_key(&tech.key)?.is_none() {
                self.save(&tech, true)?;
                self.set_metadata(&tech.id, Some("example"), Some(density), None)?;
                inserted += 1;
            }
        }
        self.set_meta("seeded_examples", "1")?;
        Ok(inserted)
    }

    /// Seed 9 machine-appropriate example recipes tailored to `profile` (`fscut` -> 9 fiber metal
    /// recipes; `grblhal` / `ruida` / `galvo` -> 9 diode / CO2 / galvo recipes at
    /// `profile.rated_power_w()`) and record `meta.seeded_examples = "1"`.
    pub fn seed_examples_for_profile(
        &mut self,
        profile: &MachineProfile,
    ) -> Result<usize, TechnologyError> {
        if profile.driver_kind.eq_ignore_ascii_case("fscut") {
            return self.seed_examples();
        }
        let mut inserted = 0usize;
        for (tech, density) in example_recipes_for_profile(profile) {
            if self.get(&tech.id)?.is_none() && self.find_by_key(&tech.key)?.is_none() {
                self.save(&tech, true)?;
                self.set_metadata(&tech.id, Some("example"), Some(density), None)?;
                inserted += 1;
            }
        }
        self.set_meta("seeded_examples", "1")?;
        Ok(inserted)
    }

    /// Update auxiliary recipe metadata (`origin`, `density_g_cm3`, `gas_flow_l_min`).
    pub fn set_metadata(
        &self,
        id: &str,
        origin: Option<&str>,
        density_g_cm3: Option<f64>,
        gas_flow_l_min: Option<f64>,
    ) -> Result<(), TechnologyError> {
        let mut mutated = false;
        if let Some(orig) = origin {
            self.conn.execute(
                "UPDATE technologies SET origin = ?1 WHERE id = ?2",
                params![orig, id],
            )?;
            mutated = true;
        }
        if let Some(d) = density_g_cm3 {
            self.conn.execute(
                "UPDATE technologies SET density_g_cm3 = ?1 WHERE id = ?2",
                params![d, id],
            )?;
            mutated = true;
        }
        if let Some(f) = gas_flow_l_min {
            self.conn.execute(
                "UPDATE technologies SET gas_flow_l_min = ?1 WHERE id = ?2",
                params![f, id],
            )?;
            mutated = true;
        }
        if mutated {
            self.invalidate_cache();
        }
        Ok(())
    }

    /// Read `(origin, density_g_cm3, gas_flow_l_min)` metadata for a recipe (cached).
    pub fn metadata(
        &self,
        id: &str,
    ) -> Result<Option<(String, Option<f64>, Option<f64>)>, TechnologyError> {
        if let Some(cached) = self.cache.lock().meta_by_id.get(id) {
            return Ok(cached.clone());
        }
        #[cfg(test)]
        self.db_reads.fetch_add(1, Ordering::Relaxed);
        let meta = self
            .conn
            .query_row(
                "SELECT origin, density_g_cm3, gas_flow_l_min FROM technologies WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(TechnologyError::Sqlite)?;
        self.cache
            .lock()
            .meta_by_id
            .insert(id.to_string(), meta.clone());
        Ok(meta)
    }

    /// Save a recipe as a new version; identical content returns the current version without
    /// bumping. Enforces unique active key across distinct recipe IDs.
    pub fn save(&mut self, tech: &Technology, is_factory: bool) -> Result<u32, TechnologyError> {
        if tech.id.trim().is_empty() {
            return Err(TechnologyError::Validation(
                "technology id must not be empty".to_string(),
            ));
        }
        if tech.key.material.trim().is_empty() {
            return Err(TechnologyError::Validation(
                "technology material must not be empty".to_string(),
            ));
        }
        if !tech.key.thickness_mm.is_finite() || tech.key.thickness_mm < 0.0 {
            return Err(TechnologyError::Validation(format!(
                "invalid thickness {} mm",
                tech.key.thickness_mm
            )));
        }

        let params_json = serde_json::to_string(&tech.params)?;
        let craft_json = serde_json::to_string(&tech.craft_defaults)?;
        let origin = if tech.is_example {
            "example"
        } else if is_factory || tech.author.eq_ignore_ascii_case("factory") {
            "factory"
        } else {
            "user"
        };

        let tx = self.conn.transaction()?;
        let cur_max: i64 = tx.query_row(
            "SELECT COALESCE(MAX(version), 0) FROM technology_versions WHERE id = ?1",
            params![tech.id],
            |row| row.get(0),
        )?;

        // Check whether another row already holds this key.
        let key_conflict: Option<(String, i64)> = tx
            .query_row(
                "SELECT id, deleted FROM technologies \
                 WHERE material = ?1 AND thickness_mm = ?2 AND gas = ?3 \
                   AND nozzle = ?4 AND power_w = ?5 AND id <> ?6",
                params![
                    tech.key.material,
                    tech.key.thickness_mm,
                    tech.key.gas,
                    tech.key.nozzle,
                    tech.key.power_w as i64,
                    tech.id,
                ],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((other_id, other_deleted)) = key_conflict {
            if other_deleted == 0 {
                return Err(TechnologyError::KeyExists {
                    key: tech.key.label(),
                    existing_id: other_id,
                });
            }
            let retired = format!("{RETIRED_PREFIX}{other_id}");
            tx.execute(
                "UPDATE technologies SET nozzle = ?1 WHERE id = ?2 AND deleted = 1",
                params![retired, other_id],
            )?;
        }

        // Version deduplication: if latest stored version matches content + key, return it.
        if cur_max > 0 {
            let latest: Option<Technology> = tx
                .query_row(
                    r#"
                    SELECT id, version, material, thickness_mm, gas, nozzle, power_w,
                           params_json, craft_json, note, is_example, verified, author, timestamp_s
                    FROM technology_versions
                    WHERE id = ?1 AND version = ?2
                    "#,
                    params![tech.id, cur_max],
                    row_to_technology,
                )
                .optional()?;
            if let Some(prev) = latest
                && tech_content_eq(&prev, tech)
            {
                let cur_ver = cur_max as u32;
                let factory_update: Option<i64> = if is_factory { Some(cur_max) } else { None };
                tx.execute(
                    "UPDATE technologies SET deleted = 0, nozzle = ?1, \
                     factory_version = COALESCE(?2, factory_version) WHERE id = ?3",
                    params![tech.key.nozzle, factory_update, tech.id],
                )?;
                tx.commit()?;
                self.invalidate_cache();
                return Ok(cur_ver);
            }
        }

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

        let density_fallback = material_density_g_cm3(&tech.key.material);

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
                params_json, craft_json, note, is_example, verified, author, timestamp_s,
                factory_version, deleted, origin, density_g_cm3
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, 0, ?16, ?17)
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
                deleted = 0,
                origin = excluded.origin,
                density_g_cm3 = COALESCE(technologies.density_g_cm3, excluded.density_g_cm3),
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
                origin,
                density_fallback,
            ],
        )?;
        tx.commit()?;
        self.invalidate_cache();
        Ok(next_version)
    }

    /// Retrieve a recipe by ID (deleted or active, cached). For soft-deleted rows whose `nozzle`
    /// was retired with `\x1f`, restores the real key from `technology_versions`.
    pub fn get(&self, id: &str) -> Result<Option<Technology>, TechnologyError> {
        if let Some(cached) = self.cache.lock().by_id.get(id) {
            return Ok(cached.clone());
        }
        #[cfg(test)]
        self.db_reads.fetch_add(1, Ordering::Relaxed);
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, version, material, thickness_mm, gas, nozzle, power_w,
                   params_json, craft_json, note, is_example, verified, author, timestamp_s
            FROM technologies WHERE id = ?1
            "#,
        )?;
        let mut result = stmt.query_row(params![id], row_to_technology).optional()?;
        if let Some(ref mut tech) = result
            && tech.key.nozzle.starts_with(RETIRED_PREFIX)
            && let Some(ver) = self.get_version(id, tech.version)?
        {
            tech.key = ver.key;
        }
        self.cache
            .lock()
            .by_id
            .insert(id.to_string(), result.clone());
        Ok(result)
    }

    pub fn is_deleted(&self, id: &str) -> Result<bool, TechnologyError> {
        let flag: Option<i64> = self
            .conn
            .query_row(
                "SELECT deleted FROM technologies WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(flag.is_some_and(|v| v != 0))
    }

    /// Soft-delete a recipe, marking `deleted = 1` and retiring its `nozzle` column with the
    /// `\x1f` sentinel so a new recipe with the same key can still be created.
    pub fn delete_soft(&mut self, id: &str) -> Result<(), TechnologyError> {
        let retired = format!("{RETIRED_PREFIX}{id}");
        let changed = self.conn.execute(
            "UPDATE technologies SET deleted = 1, nozzle = ?1 WHERE id = ?2",
            params![retired, id],
        )?;
        if changed == 0 {
            return Err(TechnologyError::NotFound(id.to_string()));
        }
        self.invalidate_cache();
        Ok(())
    }

    /// Restore a soft-deleted recipe using its original key stored in `technology_versions`.
    pub fn restore_deleted(&mut self, id: &str) -> Result<Technology, TechnologyError> {
        let deleted: Option<(i64, i64)> = self
            .conn
            .query_row(
                "SELECT version, deleted FROM technologies WHERE id = ?1",
                params![id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((ver, _is_del)) = deleted else {
            return Err(TechnologyError::NotFound(id.to_string()));
        };
        let orig = self
            .get_version(id, ver.max(1) as u32)?
            .ok_or_else(|| TechnologyError::NotFound(format!("{id}@v{ver}")))?;

        let tx = self.conn.transaction()?;
        let other: Option<(String, i64)> = tx
            .query_row(
                "SELECT id, deleted FROM technologies \
                 WHERE material = ?1 AND thickness_mm = ?2 AND gas = ?3 \
                   AND nozzle = ?4 AND power_w = ?5 AND id <> ?6",
                params![
                    orig.key.material,
                    orig.key.thickness_mm,
                    orig.key.gas,
                    orig.key.nozzle,
                    orig.key.power_w as i64,
                    id,
                ],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((other_id, other_deleted)) = other {
            if other_deleted == 0 {
                return Err(TechnologyError::KeyExists {
                    key: orig.key.label(),
                    existing_id: other_id,
                });
            }
            let retired = format!("{RETIRED_PREFIX}{other_id}");
            tx.execute(
                "UPDATE technologies SET nozzle = ?1 WHERE id = ?2 AND deleted = 1",
                params![retired, other_id],
            )?;
        }
        tx.execute(
            "UPDATE technologies SET material = ?1, thickness_mm = ?2, gas = ?3, \
             nozzle = ?4, power_w = ?5, deleted = 0 WHERE id = ?6",
            params![
                orig.key.material,
                orig.key.thickness_mm,
                orig.key.gas,
                orig.key.nozzle,
                orig.key.power_w as i64,
                id,
            ],
        )?;
        tx.commit()?;
        self.invalidate_cache();
        Ok(orig)
    }

    /// List all soft-deleted recipes (with their real keys recovered from `technology_versions`,
    /// cached).
    pub fn list_deleted(&self) -> Result<Vec<Technology>, TechnologyError> {
        if let Some(cached) = self.cache.lock().list_deleted.as_ref() {
            return Ok(cached.clone());
        }
        #[cfg(test)]
        self.db_reads.fetch_add(1, Ordering::Relaxed);
        let mut stmt = self
            .conn
            .prepare("SELECT id, version FROM technologies WHERE deleted = 1 ORDER BY id")?;
        let pairs: Vec<(String, u32)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get::<_, i64>(1)?.max(1) as u32)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut out = Vec::with_capacity(pairs.len());
        for (id, ver) in pairs {
            if let Some(t) = self.get_version(&id, ver)? {
                out.push(t);
            }
        }
        out.sort_by(|a, b| {
            a.key
                .material
                .to_ascii_lowercase()
                .cmp(&b.key.material.to_ascii_lowercase())
                .then_with(|| {
                    a.key
                        .thickness_mm
                        .partial_cmp(&b.key.thickness_mm)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| a.key.gas.cmp(&b.key.gas))
                .then_with(|| a.key.nozzle.cmp(&b.key.nozzle))
                .then_with(|| a.key.power_w.cmp(&b.key.power_w))
        });
        {
            let mut cache = self.cache.lock();
            for item in &out {
                cache
                    .by_id
                    .entry(item.id.clone())
                    .or_insert_with(|| Some(item.clone()));
            }
            cache.list_deleted = Some(out.clone());
        }
        Ok(out)
    }

    /// Rename a recipe's key fields in-place while preserving its primary ID so `Document`
    /// layers referencing that `recipe_id` remain linked.
    pub fn rename_recipe(
        &mut self,
        id: &str,
        new_material: &str,
        new_thickness_mm: f64,
        new_gas: &str,
        new_nozzle: &str,
        new_power_w: u32,
    ) -> Result<Technology, TechnologyError> {
        let mut current = self
            .get(id)?
            .ok_or_else(|| TechnologyError::NotFound(id.to_string()))?;
        current.key = TechnologyKey {
            material: new_material.trim().to_string(),
            thickness_mm: new_thickness_mm,
            gas: new_gas.trim().to_string(),
            nozzle: new_nozzle.trim().to_string(),
            power_w: new_power_w,
        };
        let new_ver = self.save(&current, false)?;
        current.version = new_ver;
        Ok(current)
    }

    pub fn find_by_key(&self, key: &TechnologyKey) -> Result<Option<Technology>, TechnologyError> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, version, material, thickness_mm, gas, nozzle, power_w,
                   params_json, craft_json, note, is_example, verified, author, timestamp_s
            FROM technologies
            WHERE deleted = 0
              AND LOWER(material) = LOWER(?1)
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

    /// Return active recipes matching `material`, optional `gas`, and `thickness_mm` within
    /// `thickness::same_thickness`, keeping the nearest thickness match(es).
    pub fn find_matching_thickness(
        &self,
        material: &str,
        thickness_mm: f64,
        gas: Option<&str>,
        tol_pct: Option<f64>,
    ) -> Result<Vec<Technology>, TechnologyError> {
        let mat = material.trim().to_ascii_lowercase();
        let all: Vec<Technology> = self
            .list()?
            .into_iter()
            .filter(|t| {
                t.key.material.trim().to_ascii_lowercase() == mat
                    && gas.is_none_or(|g| t.key.gas.trim().eq_ignore_ascii_case(g.trim()))
            })
            .collect();
        let nearest =
            thickness::nearest_thickness(thickness_mm, &all, |t| t.key.thickness_mm, tol_pct);
        Ok(nearest.into_iter().cloned().collect())
    }

    pub fn list(&self) -> Result<Vec<Technology>, TechnologyError> {
        if let Some(cached) = self.cache.lock().list.as_ref() {
            return Ok(cached.clone());
        }
        #[cfg(test)]
        self.db_reads.fetch_add(1, Ordering::Relaxed);
        let mut stmt = self.conn.prepare(
            r#"
            SELECT id, version, material, thickness_mm, gas, nozzle, power_w,
                   params_json, craft_json, note, is_example, verified, author, timestamp_s
            FROM technologies
            WHERE deleted = 0
            ORDER BY material, thickness_mm, gas, nozzle, power_w, id
            "#,
        )?;
        let rows = stmt.query_map([], row_to_technology)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        {
            let mut cache = self.cache.lock();
            for item in &out {
                cache.by_id.insert(item.id.clone(), Some(item.clone()));
            }
            cache.list = Some(out.clone());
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

    pub fn list_versions(&self, id: &str) -> Result<Vec<TechnologyVersion>, TechnologyError> {
        self.history(id)
    }

    pub fn get_version(
        &self,
        id: &str,
        version: u32,
    ) -> Result<Option<Technology>, TechnologyError> {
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

        Ok(diff_params_only(&baseline, &current))
    }

    /// Compare the latest version of `id` against its immediately preceding version.
    pub fn diff_against_previous(&self, id: &str) -> Result<TechnologyDiff, TechnologyError> {
        let versions = self.history(id)?;
        let Some(latest_info) = versions.last() else {
            return Err(TechnologyError::NotFound(id.to_string()));
        };
        if versions.len() < 2 {
            return Ok(TechnologyDiff {
                id: id.to_string(),
                version: latest_info.version,
                changed: Vec::new(),
            });
        }
        let prev_info = &versions[versions.len() - 2];
        let prev = self
            .get_version(id, prev_info.version)?
            .ok_or_else(|| TechnologyError::NotFound(format!("{id}@v{}", prev_info.version)))?;
        let curr = self
            .get_version(id, latest_info.version)?
            .ok_or_else(|| TechnologyError::NotFound(format!("{id}@v{}", latest_info.version)))?;
        Ok(diff_recipes(&prev, &curr))
    }

    pub fn revert(&mut self, id: &str, target_version: u32) -> Result<Technology, TechnologyError> {
        let mut target = self
            .get_version(id, target_version)?
            .ok_or_else(|| TechnologyError::NotFound(format!("{id}@v{target_version}")))?;
        let current = self
            .get(id)?
            .ok_or_else(|| TechnologyError::NotFound(id.to_string()))?;
        target.key = current.key;
        target.note = format!("reverted to v{target_version}");
        let new_ver = self.save(&target, false)?;
        target.version = new_ver;
        Ok(target)
    }

    pub fn revert_to_version(
        &mut self,
        id: &str,
        target_version: u32,
    ) -> Result<Technology, TechnologyError> {
        self.revert(id, target_version)
    }

    /// Apply recipe `id` to `layer`, pulling DB-stored `density_g_cm3` and `gas_flow_l_min`.
    pub fn apply_to_layer_by_id(
        &self,
        id: &str,
        layer: &mut LayerParams,
    ) -> Result<Technology, TechnologyError> {
        let tech = self
            .get(id)?
            .ok_or_else(|| TechnologyError::NotFound(id.to_string()))?;
        let meta = self.metadata(id)?;
        let (origin, density, flow) = match meta {
            Some((o, d, f)) => (Some(o), d, f),
            None => (None, None, None),
        };
        apply_to_layer_with_meta(&tech, layer, origin.as_deref(), density, flow);
        Ok(tech)
    }

    pub fn export_json(&self) -> Result<String, TechnologyError> {
        let items = self.list()?;
        let envelope = json!({
            "format": FORMAT,
            "schema_version": SCHEMA_VERSION,
            "profile": self.profile,
            "technologies": items,
        });
        Ok(serde_json::to_string_pretty(&envelope)?)
    }

    pub fn import_json(&mut self, json_text: &str) -> Result<usize, TechnologyError> {
        let root: Value = serde_json::from_str(json_text)?;
        let list_val = match root {
            Value::Array(arr) => Value::Array(arr),
            Value::Object(mut obj) => {
                if let Some(fmt) = obj.get("format").and_then(Value::as_str)
                    && fmt != FORMAT
                    && fmt != LEGACY_FORMAT
                {
                    return Err(TechnologyError::Validation(format!(
                        "unsupported technology JSON format '{fmt}' (expected '{FORMAT}')"
                    )));
                }
                obj.remove("technologies").ok_or_else(|| {
                    TechnologyError::Validation("missing 'technologies' array".into())
                })?
            }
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

    /// Import every distinct layer category (`LayerParam1`..`LayerParam11`, `LayerParam_0`..`10`,
    /// or custom category tags) from a `LayerPara.xml` file as independent recipes.
    pub fn import_layer_xml(
        &mut self,
        xml_path: &Path,
        key: &TechnologyKey,
    ) -> Result<usize, TechnologyError> {
        let bytes = std::fs::read(xml_path)?;
        let xml =
            XmlParamFile::from_bytes(&bytes).map_err(|e| TechnologyError::Xml(e.to_string()))?;

        // Group parameters by XML category while preserving order.
        let mut by_cat: IndexMap<String, IndexMap<String, Value>> = IndexMap::new();
        for ((cat, k), raw_v) in &xml.values {
            let full_key = if k.contains('.') {
                k.clone()
            } else {
                format!("{cat}.{k}")
            };
            let parsed = parse_xml_scalar(raw_v);
            by_cat
                .entry(cat.clone())
                .or_default()
                .insert(full_key, parsed);
        }

        if by_cat.is_empty() {
            return Ok(0);
        }

        let multi = by_cat.len() > 1;
        let base_id = format!(
            "xml_{}_{}_{}_{}_{}",
            key.material.to_ascii_lowercase().replace(' ', "_"),
            format!("{:.2}", key.thickness_mm).replace('.', "p"),
            key.gas.to_ascii_lowercase().replace(' ', "_"),
            key.nozzle.to_ascii_lowercase().replace(' ', "_"),
            key.power_w
        );

        let mut imported = 0usize;
        for (idx, (cat, params)) in by_cat.into_iter().enumerate() {
            let layer_num = parse_layer_number(&cat).unwrap_or(idx + 1);
            let mut rec_key = key.clone();
            if multi {
                rec_key.nozzle = if key.nozzle.trim().is_empty() {
                    format!("layer {layer_num}")
                } else {
                    format!("{} L{layer_num}", key.nozzle.trim())
                };
            }
            if rec_key.gas.trim().is_empty()
                && let Some(gas_i) = params.get("GP.CutGasType").and_then(value_as_f64)
            {
                let g = (gas_i.round_ties_even().max(0.0) as usize) % GAS_NAMES.len();
                rec_key.gas = GAS_NAMES[g].to_string();
            }
            let id = if multi {
                format!("{base_id}_L{layer_num}")
            } else {
                base_id.clone()
            };
            let tech = Technology {
                id,
                version: 1,
                key: rec_key,
                params,
                craft_defaults: IndexMap::new(),
                note: format!("imported from {} ({cat})", xml_path.display()),
                is_example: false,
                verified: false,
                author: "import".to_string(),
                timestamp_s: 0.0,
            };
            self.save(&tech, true)?;
            imported += 1;
        }
        Ok(imported)
    }

    /// Export up to 11 recipes as distinct `<PLayerParam1>`..`<PLayerParam11>` sections
    /// inside a well-formed `LayerPara.xml` file.
    pub fn export_layer_xml(&self, ids: &[String], xml_path: &Path) -> Result<(), TechnologyError> {
        let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<ParameterRoot>\n");
        for (idx, id) in ids.iter().take(MAX_XML_LAYERS).enumerate() {
            let tech = self
                .get(id)?
                .ok_or_else(|| TechnologyError::NotFound(id.clone()))?;
            let tag = format!("PLayerParam{}", idx + 1);
            out.push_str(&format!("\t<{tag}>\n"));
            for (k, v) in &tech.params {
                let s = match v {
                    Value::Bool(b) => if *b { "1" } else { "0" }.to_string(),
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                out.push_str(&format!(
                    "\t\t<Item Key=\"{}\" Value=\"{}\" />\n",
                    escape_xml(k),
                    escape_xml(&s)
                ));
            }
            out.push_str(&format!("\t</{tag}>\n"));
        }
        out.push_str("</ParameterRoot>\n");
        if let Some(parent) = xml_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(xml_path, out.as_bytes())?;
        Ok(())
    }
}

fn parse_xml_scalar(raw_v: &str) -> Value {
    let trimmed = raw_v.trim();
    if let Ok(i) = trimmed.parse::<i64>() {
        Value::Number(i.into())
    } else if let Ok(f) = trimmed.parse::<f64>()
        && f.is_finite()
    {
        serde_json::Number::from_f64(f)
            .map(Value::Number)
            .unwrap_or_else(|| Value::String(raw_v.to_string()))
    } else if trimmed.eq_ignore_ascii_case("true") {
        Value::Bool(true)
    } else if trimmed.eq_ignore_ascii_case("false") {
        Value::Bool(false)
    } else {
        Value::String(raw_v.to_string())
    }
}

fn parse_layer_number(cat: &str) -> Option<usize> {
    let stripped = cat.trim().strip_prefix('P').unwrap_or(cat.trim());
    if let Some(n) = stripped.strip_prefix("LayerParam_") {
        return n.parse::<usize>().ok().map(|i| i + 1);
    }
    if let Some(n) = stripped.strip_prefix("LayerParam") {
        return n.parse::<usize>().ok();
    }
    if let Some(n) = stripped.strip_prefix("CO2LayerParam") {
        return n.parse::<usize>().ok();
    }
    None
}

fn diff_params_only(baseline: &Technology, current: &Technology) -> TechnologyDiff {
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
        if !json_values_eq(&b, &c) {
            changed.push(ParamDiffEntry {
                key: k.to_string(),
                baseline: b,
                current: c,
            });
        }
    }
    TechnologyDiff {
        id: current.id.clone(),
        version: current.version,
        changed,
    }
}

/// Compare two recipes across `GP.*` params, `craft_defaults`, key metadata, and note/verified.
pub fn diff_recipes(a: &Technology, b: &Technology) -> TechnologyDiff {
    let mut changed = diff_params_only(a, b).changed;

    let mut craft_keys = IndexSet::new();
    for k in a.craft_defaults.keys() {
        craft_keys.insert(k.as_str());
    }
    for k in b.craft_defaults.keys() {
        craft_keys.insert(k.as_str());
    }
    for k in craft_keys {
        let va = a.craft_defaults.get(k).cloned().unwrap_or(Value::Null);
        let vb = b.craft_defaults.get(k).cloned().unwrap_or(Value::Null);
        if !json_values_eq(&va, &vb) {
            changed.push(ParamDiffEntry {
                key: format!("craft.{k}"),
                baseline: va,
                current: vb,
            });
        }
    }

    if a.key.material != b.key.material {
        changed.push(ParamDiffEntry {
            key: "key.material".to_string(),
            baseline: json!(a.key.material),
            current: json!(b.key.material),
        });
    }
    if (a.key.thickness_mm - b.key.thickness_mm).abs() > 1e-9 {
        changed.push(ParamDiffEntry {
            key: "key.thickness_mm".to_string(),
            baseline: json!(a.key.thickness_mm),
            current: json!(b.key.thickness_mm),
        });
    }
    if a.key.gas != b.key.gas {
        changed.push(ParamDiffEntry {
            key: "key.gas".to_string(),
            baseline: json!(a.key.gas),
            current: json!(b.key.gas),
        });
    }
    if a.key.nozzle != b.key.nozzle {
        changed.push(ParamDiffEntry {
            key: "key.nozzle".to_string(),
            baseline: json!(a.key.nozzle),
            current: json!(b.key.nozzle),
        });
    }
    if a.key.power_w != b.key.power_w {
        changed.push(ParamDiffEntry {
            key: "key.power_w".to_string(),
            baseline: json!(a.key.power_w),
            current: json!(b.key.power_w),
        });
    }
    if a.note != b.note {
        changed.push(ParamDiffEntry {
            key: "note".to_string(),
            baseline: json!(a.note),
            current: json!(b.note),
        });
    }
    if a.verified != b.verified {
        changed.push(ParamDiffEntry {
            key: "verified".to_string(),
            baseline: json!(a.verified),
            current: json!(b.verified),
        });
    }

    TechnologyDiff {
        id: b.id.clone(),
        version: b.version,
        changed,
    }
}

/// Infer `(material, thickness_mm)` from a technology filename (e.g. `"SS 2mm.xml"`,
/// `"Mild steel 0.190in.xml"`).
pub fn guess_key(path: &Path) -> (String, f64) {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .trim();
    if stem.is_empty() {
        return (String::new(), 0.0);
    }

    let find_unit_num = |units: &[&str], factor: f64| -> Option<(usize, usize, f64)> {
        let lower = stem.to_ascii_lowercase();
        let bytes = lower.as_bytes();
        for unit in units {
            let mut search_from = 0usize;
            while let Some(rel) = lower[search_from..].find(unit) {
                let u_start = search_from + rel;
                let u_end = u_start + unit.len();
                let next_is_alpha = bytes.get(u_end).is_some_and(|b| b.is_ascii_alphabetic());
                if !next_is_alpha {
                    let mut n_end = u_start;
                    while n_end > 0 && bytes[n_end - 1].is_ascii_whitespace() {
                        n_end -= 1;
                    }
                    let mut n_start = n_end;
                    while n_start > 0
                        && (bytes[n_start - 1].is_ascii_digit()
                            || bytes[n_start - 1] == b'.'
                            || bytes[n_start - 1] == b',')
                    {
                        n_start -= 1;
                    }
                    if n_start < n_end {
                        let num_s = stem[n_start..n_end].replace(',', ".");
                        if let Ok(v) = num_s.parse::<f64>()
                            && v.is_finite()
                        {
                            return Some((
                                n_start,
                                u_end,
                                (v * factor * 10_000.0).round_ties_even() / 10_000.0,
                            ));
                        }
                    }
                }
                search_from = u_end;
            }
        }
        None
    };

    let found = find_unit_num(&["mm"], 1.0)
        .or_else(|| find_unit_num(&["inch", "in", "\""], 25.4))
        .or_else(|| {
            let bytes = stem.as_bytes();
            let start = bytes.iter().position(|b| b.is_ascii_digit())?;
            let mut end = start;
            while end < bytes.len()
                && (bytes[end].is_ascii_digit() || bytes[end] == b'.' || bytes[end] == b',')
            {
                end += 1;
            }
            let num_s = stem[start..end].replace(',', ".");
            let v = num_s.parse::<f64>().ok()?;
            Some((start, end, (v * 10_000.0).round_ties_even() / 10_000.0))
        });

    let Some((s, e, thickness_mm)) = found else {
        return (stem.to_string(), 0.0);
    };
    let raw_name = format!("{} {}", &stem[..s], &stem[e..]);
    let name: String = raw_name
        .split(|c: char| c.is_whitespace() || matches!(c, '_' | '-' | '·' | ',' | ';'))
        .filter(|tok| !tok.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let final_name = if name.is_empty() {
        stem.to_string()
    } else {
        name
    };
    (final_name, thickness_mm)
}

fn apply_to_layer_with_meta(
    tech: &Technology,
    layer: &mut LayerParams,
    origin: Option<&str>,
    density_g_cm3: Option<f64>,
    gas_flow_l_min: Option<f64>,
) {
    // Drop stale import/override keys so previous settings cannot shadow the applied recipe.
    for stale in [
        "values",
        "gp",
        "process",
        "placeholder",
        "technology",
        "category",
        "co2",
        "overrides",
    ] {
        layer.extra.shift_remove(stale);
    }
    layer.pierce.clear();
    layer.params.clear();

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

    let density = density_g_cm3.or_else(|| material_density_g_cm3(&tech.key.material));
    let origin_str = origin.unwrap_or(if tech.is_example { "example" } else { "user" });
    layer.extra.insert(
        "technology".to_string(),
        json!({
            "id": tech.id,
            "recipe_id": tech.id,
            "version": tech.version,
            "recipe_version": tech.version,
            "key": tech.key,
            "material": tech.key.material,
            "thickness_mm": tech.key.thickness_mm,
            "gas": tech.key.gas,
            "nozzle": tech.key.nozzle,
            "power_w": tech.key.power_w,
            "density_g_cm3": density,
            "gas_flow_l_min": gas_flow_l_min,
            "origin": origin_str,
            "verified": tech.verified,
            "is_example": tech.is_example,
            "example": tech.is_example,
        }),
    );
}

pub fn apply_to_layer(tech: &Technology, layer: &mut LayerParams) {
    apply_to_layer_with_meta(tech, layer, None, None, None);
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
        if let Some(mj) = tech.craft_defaults.get("micro_joint") {
            part.craft
                .extra
                .insert("micro_joint".to_string(), mj.clone());
            if let Some(len) = mj.get("length").and_then(Value::as_f64)
                && len.is_finite()
                && len > 0.0
            {
                part.craft.joint_width = Some(len);
            }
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
            // `rslaser_params.json` lists GP.ManuType max=3, predating 4- and 5-stage pierce modes (6, 7).
            let (min_opt, max_opt) = if key == "GP.ManuType" {
                (Some(0.0), Some(7.0))
            } else {
                (d.min, d.max)
            };
            if strict
                && let (Some(min), Some(max)) = (min_opt, max_opt)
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

    #[test]
    fn profile_seeding_soft_delete_never_reseeds_and_quarantines_corrupt_db() {
        let dir = tempdir().unwrap();
        {
            let mut store = TechnologyStore::open_for_profile(dir.path(), "fscut-main").unwrap();
            assert_eq!(store.list().unwrap().len(), 9);
            // Delete recipe #1 and verify a new recipe with the same key can be created.
            let orig = store.get("1").unwrap().unwrap();
            store.delete_soft("1").unwrap();
            assert_eq!(store.list().unwrap().len(), 8);
            assert_eq!(store.list_deleted().unwrap().len(), 1);

            let mut replacement = orig.clone();
            replacement.id = "custom_dup_key".to_string();
            replacement.is_example = false;
            replacement.note = "replacement".to_string();
            store.save(&replacement, false).unwrap();
            assert_eq!(store.list().unwrap().len(), 9);
            // Restoring "1" while active key exists must error with KeyExists.
            assert!(matches!(
                store.restore_deleted("1"),
                Err(TechnologyError::KeyExists { .. })
            ));
            // Removing replacement lets us restore "1".
            store.delete_soft("custom_dup_key").unwrap();
            let restored = store.restore_deleted("1").unwrap();
            assert_eq!(restored.key.nozzle, orig.key.nozzle);
            // Delete again before reopen to verify no re-seeding.
            store.delete_soft("1").unwrap();
        }
        {
            let reopened = TechnologyStore::open_for_profile(dir.path(), "fscut-main").unwrap();
            assert_eq!(reopened.list().unwrap().len(), 8);
        }

        // Corrupt DB file is quarantined to .bad and recreated with 9 examples.
        let bad_db = dir.path().join("technology").join("corrupt.sqlite3");
        std::fs::create_dir_all(bad_db.parent().unwrap()).unwrap();
        std::fs::write(&bad_db, b"not a valid sqlite database").unwrap();
        let recovered = TechnologyStore::open_for_profile(dir.path(), "corrupt").unwrap();
        assert!(!recovered.load_error().is_empty());
        assert!(bad_db.with_file_name("corrupt.sqlite3.bad").exists());
        assert_eq!(recovered.list().unwrap().len(), 9);
    }

    #[test]
    fn guess_key_handles_mm_and_inches() {
        assert_eq!(guess_key(Path::new("SS 2mm.xml")), ("SS".into(), 2.0));
        assert_eq!(
            guess_key(Path::new("Mild steel 0.190in.xml")),
            ("Mild steel".into(), 4.826)
        );
    }

    #[test]
    fn read_cache_avoids_sqlite_queries_and_generation_bumps_on_mutations() {
        let dir = tempdir().unwrap();
        let mut store = TechnologyStore::open_for_profile(dir.path(), "cache-test").unwrap();
        let g0 = store.generation();
        assert!(g0 > 0);

        let before_list = store.db_reads.load(Ordering::Relaxed);
        let l1 = store.list().unwrap();
        assert_eq!(l1.len(), 9);
        let after_first_list = store.db_reads.load(Ordering::Relaxed);
        assert_eq!(after_first_list, before_list + 1);

        // Subsequent list(), get(), and repeated missing get() hit memory only.
        let l2 = store.list().unwrap();
        assert_eq!(l2.len(), 9);
        assert_eq!(store.get("1").unwrap().unwrap().id, "1");
        assert_eq!(store.db_reads.load(Ordering::Relaxed), after_first_list);

        assert!(store.get("does_not_exist").unwrap().is_none());
        let after_miss = store.db_reads.load(Ordering::Relaxed);
        assert_eq!(after_miss, after_first_list + 1);
        assert!(store.get("does_not_exist").unwrap().is_none());
        assert_eq!(store.db_reads.load(Ordering::Relaxed), after_miss);

        assert!(store.metadata("1").unwrap().is_some());
        let after_meta = store.db_reads.load(Ordering::Relaxed);
        assert_eq!(after_meta, after_miss + 1);
        assert!(store.metadata("1").unwrap().is_some());
        assert_eq!(store.db_reads.load(Ordering::Relaxed), after_meta);

        // set_metadata bumps generation and invalidates cached metadata.
        store
            .set_metadata("1", Some("custom"), Some(8.0), Some(123.0))
            .unwrap();
        let g1 = store.generation();
        assert!(g1 > g0);
        assert_eq!(
            store.metadata("1").unwrap(),
            Some(("custom".to_string(), Some(8.0), Some(123.0)))
        );

        // delete_soft invalidates list & caches list_deleted.
        store.delete_soft("1").unwrap();
        let g2 = store.generation();
        assert!(g2 > g1);
        assert_eq!(store.list().unwrap().len(), 8);
        let d_reads_0 = store.db_reads.load(Ordering::Relaxed);
        assert_eq!(store.list_deleted().unwrap().len(), 1);
        let d_reads_1 = store.db_reads.load(Ordering::Relaxed);
        assert_eq!(d_reads_1, d_reads_0 + 1);
        assert_eq!(store.list_deleted().unwrap().len(), 1);
        assert_eq!(store.db_reads.load(Ordering::Relaxed), d_reads_1);
        // Deleted recipe lookup recovers real key from version table.
        assert_eq!(store.get("1").unwrap().unwrap().key.nozzle, "1.0 double");

        // restore_deleted bumps generation.
        let restored = store.restore_deleted("1").unwrap();
        assert_eq!(restored.id, "1");
        let g3 = store.generation();
        assert!(g3 > g2);
        assert_eq!(store.list().unwrap().len(), 9);
        assert_eq!(store.list_deleted().unwrap().len(), 0);

        // rename_recipe & revert_to_version bump generation.
        let renamed = store
            .rename_recipe("1", "Mild steel S235", 1.5, "O2", "1.0 double", 1500)
            .unwrap();
        let g4 = store.generation();
        assert!(g4 > g3);
        assert!((renamed.key.thickness_mm - 1.5).abs() < 1e-9);
        assert!((store.get("1").unwrap().unwrap().key.thickness_mm - 1.5).abs() < 1e-9);

        let mut edited = renamed.clone();
        edited.params.insert("GP.CutSpeed".into(), json!(123.0));
        let v3 = store.save(&edited, false).unwrap();
        let g5 = store.generation();
        assert!(g5 > g4);
        assert_eq!(v3, 3);

        let reverted = store.revert_to_version("1", 1).unwrap();
        let g6 = store.generation();
        assert!(g6 > g5);
        assert_eq!(reverted.params["GP.CutSpeed"], json!(100.0));
        assert_eq!(
            store.get("1").unwrap().unwrap().params["GP.CutSpeed"],
            json!(100.0)
        );

        // import_json & import_layer_xml bump generation.
        let dumped = store.export_json().unwrap();
        let mut import_store = TechnologyStore::open_in_memory().unwrap();
        let ig0 = import_store.generation();
        assert_eq!(import_store.import_json(&dumped).unwrap(), 9);
        assert!(import_store.generation() > ig0);

        let xml_path = dir.path().join("LayerPara.xml");
        store.export_layer_xml(&["1".into()], &xml_path).unwrap();
        let mut xml_store = TechnologyStore::open_in_memory().unwrap();
        let xg0 = xml_store.generation();
        assert_eq!(
            xml_store.import_layer_xml(&xml_path, &renamed.key).unwrap(),
            1
        );
        assert!(xml_store.generation() > xg0);
    }

    #[test]
    fn open_for_machine_profile_seeds_nine_source_appropriate_recipes_per_driver() {
        use rslaser_machine::api::EndpointUri;
        let dir = tempdir().unwrap();

        let fscut = MachineProfile::fscut_default("fscut-main", "Fiber 1.5kW", "10.1.1.168", 502);
        let f_store = TechnologyStore::open_for_machine_profile(dir.path(), &fscut).unwrap();
        let f_list = f_store.list().unwrap();
        assert_eq!(f_list.len(), 9);
        assert!(f_list.iter().any(|t| t.key.material.contains("Mild steel")));

        let grbl = MachineProfile::grblhal_default(
            "grbl-bench",
            "Bench 20W Diode",
            EndpointUri::serial_8n1("/dev/ttyUSB0", 115_200),
        );
        let g_store = TechnologyStore::open_for_machine_profile(dir.path(), &grbl).unwrap();
        let g_list = g_store.list().unwrap();
        assert_eq!(g_list.len(), 9);
        assert!(
            g_list
                .iter()
                .all(|t| t.key.power_w == 20 && t.key.gas == "Air")
        );
        assert!(g_list.iter().any(|t| t.key.material == "Birch Plywood"));
        assert!(g_list.iter().any(|t| t.key.material == "Cast Acrylic"));
        assert!(
            g_list
                .iter()
                .any(|t| t.key.material == "Anodized Aluminium Mark")
        );

        let ruida =
            MachineProfile::ruida_default("ruida-100", "Ruida 100W CO2", "192.168.1.50", 50200);
        let r_store = TechnologyStore::open_for_machine_profile(dir.path(), &ruida).unwrap();
        let r_list = r_store.list().unwrap();
        assert_eq!(r_list.len(), 9);
        assert!(r_list.iter().all(|t| t.key.power_w == 100));

        let galvo = MachineProfile::galvo_default(
            "galvo-30",
            "Galvo MOPA 30W",
            EndpointUri::Sim {
                instance_id: "glv".into(),
            },
        );
        let v_store = TechnologyStore::open_for_machine_profile(dir.path(), &galvo).unwrap();
        let v_list = v_store.list().unwrap();
        assert_eq!(v_list.len(), 9);
        assert!(v_list.iter().all(|t| t.key.power_w == 30));
    }
}
