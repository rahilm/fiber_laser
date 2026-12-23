//! `MaterialGate` & `LoadSheetCardData`: verifies loaded sheet material and thickness
//! match the active layer recipe(s) within `thickness::same_thickness`, requiring an explicit
//! audited operator override (900 s TTL) when mismatched.

use crate::technology::{TechnologyKey, TechnologyStore};
use crate::thickness;
use indexmap::IndexMap;
use rslaser_model::Document;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

pub const DEFAULT_THICKNESS_TOL_MM: f64 = 0.05;
pub const DEFAULT_OVERRIDE_TTL_S: f64 = 900.0;

#[derive(Debug, Error)]
pub enum MaterialGateError {
    #[error("material mismatch: loaded {loaded}, expected {expected}")]
    Mismatch { loaded: String, expected: String },
    #[error("override reason must be non-empty")]
    EmptyOverrideReason,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SheetInfo {
    pub material: String,
    pub thickness_mm: f64,
    pub width_mm: f64,
    pub height_mm: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MaterialOverride {
    pub operator: String,
    pub reason: String,
    pub loaded: SheetInfo,
    pub recipe_material: String,
    pub recipe_thickness_mm: f64,
    pub timestamp_s: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum MaterialCheckResult {
    Matched,
    Mismatch { reasons: Vec<String> },
    Overridden(MaterialOverride),
}

/// Display data for the Run screen's "Load this sheet" card derived from the live `Document`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LoadSheetCardData {
    pub width_mm: f64,
    pub height_mm: f64,
    pub size_label: String,
    pub material: String,
    pub thickness_mm: f64,
    pub gas: String,
    pub nozzle: String,
    pub power_w: u32,
    pub layer_indices: Vec<i32>,
    pub verified: bool,
    pub mismatch_reasons: Vec<String>,
}

fn gas_label(idx: i32) -> &'static str {
    match idx {
        1 | 4 => "O2",
        2 | 5 => "N2",
        _ => "Air",
    }
}

fn normalize_material(m: &str) -> String {
    m.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn expected_stock_from_document(
    doc: &Document,
    store: Option<&TechnologyStore>,
) -> (String, f64, String, String, u32, Vec<i32>) {
    let mut layer_indices: Vec<i32> = Vec::new();
    for p in &doc.parts {
        let li = p.layer.unwrap_or(p.craft.layer);
        if !layer_indices.contains(&li) {
            layer_indices.push(li);
        }
    }
    if layer_indices.is_empty() {
        for &li in doc.layers.keys() {
            layer_indices.push(li);
        }
    }
    layer_indices.sort();

    let mut material = String::new();
    let mut thickness_mm = 0.0_f64;
    let mut gas = String::new();
    let mut nozzle = String::new();
    let mut power_w = 0_u32;

    for &li in &layer_indices {
        let Some(lp) = doc.layers.get(&li) else {
            continue;
        };
        let tech_obj = lp.extra.get("technology").and_then(Value::as_object);
        let key_obj = tech_obj
            .and_then(|t| t.get("key"))
            .and_then(Value::as_object);

        if let Some(st) = store
            && let Some(id) = tech_obj
                .and_then(|t| t.get("id").or_else(|| t.get("recipe_id")))
                .and_then(|v| match v {
                    Value::String(s) => Some(s.clone()),
                    Value::Number(n) => n.as_i64().map(|i| i.to_string()),
                    _ => None,
                })
            && let Ok(Some(rec)) = st.get(&id)
        {
            if material.is_empty() {
                material = rec.key.material;
            }
            if thickness_mm <= 0.0 {
                thickness_mm = rec.key.thickness_mm;
            }
            if gas.is_empty() {
                gas = rec.key.gas;
            }
            if nozzle.is_empty() {
                nozzle = rec.key.nozzle;
            }
            if power_w == 0 {
                power_w = rec.key.power_w;
            }
        }

        if material.is_empty()
            && let Some(m) = key_obj
                .and_then(|k| k.get("material"))
                .and_then(Value::as_str)
                .or_else(|| lp.extra.get("material").and_then(Value::as_str))
        {
            material = m.to_string();
        }
        if thickness_mm <= 0.0
            && let Some(t) = key_obj
                .and_then(|k| k.get("thickness_mm"))
                .and_then(Value::as_f64)
                .or_else(|| lp.extra.get("thickness_mm").and_then(Value::as_f64))
        {
            thickness_mm = t;
        }
        if gas.is_empty() {
            gas = key_obj
                .and_then(|k| k.get("gas"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| gas_label(lp.gas).to_string());
        }
        if nozzle.is_empty()
            && let Some(n) = key_obj
                .and_then(|k| k.get("nozzle"))
                .and_then(Value::as_str)
                .or_else(|| lp.extra.get("nozzle").and_then(Value::as_str))
        {
            nozzle = n.to_string();
        }
        if power_w == 0
            && let Some(pw) = key_obj
                .and_then(|k| k.get("power_w"))
                .and_then(Value::as_u64)
        {
            power_w = pw as u32;
        }
    }

    if material.is_empty()
        && let Some(m) = doc.extra.get("material").and_then(Value::as_str)
    {
        material = m.to_string();
    }
    if thickness_mm <= 0.0
        && let Some(t) = doc.extra.get("thickness_mm").and_then(Value::as_f64)
    {
        thickness_mm = t;
    }

    (material, thickness_mm, gas, nozzle, power_w, layer_indices)
}

fn loaded_stock_from_document(doc: &Document, width_mm: f64, height_mm: f64) -> Option<SheetInfo> {
    let mat = doc
        .extra
        .get("loaded_material")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let thk = doc
        .extra
        .get("loaded_thickness_mm")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0);
    match (mat, thk) {
        (Some(m), Some(t)) => Some(SheetInfo {
            material: m.to_string(),
            thickness_mm: t,
            width_mm,
            height_mm,
        }),
        _ => None,
    }
}

fn sheet_dims_from_document(doc: &Document) -> (f64, f64) {
    let w = doc
        .extra
        .get("sheet_width_mm")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0);
    let h = doc
        .extra
        .get("sheet_height_mm")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0);
    if let (Some(ww), Some(hh)) = (w, h) {
        return (ww, hh);
    }
    if let Some(arr) = doc.extra.get("sheet_bounds").and_then(Value::as_array)
        && arr.len() == 4
        && let (Some(x0), Some(y0), Some(x1), Some(y1)) = (
            arr[0].as_f64(),
            arr[1].as_f64(),
            arr[2].as_f64(),
            arr[3].as_f64(),
        )
    {
        return ((x1 - x0).max(0.0), (y1 - y0).max(0.0));
    }
    let bb = doc.bbox();
    if bb.is_empty() {
        (0.0, 0.0)
    } else {
        (bb.width().max(0.0), bb.height().max(0.0))
    }
}

impl LoadSheetCardData {
    /// Build real sheet card metadata from `doc` and optional `store`.
    pub fn from_document(doc: &Document, store: Option<&TechnologyStore>) -> Self {
        let (width_mm, height_mm) = sheet_dims_from_document(doc);
        let (material, thickness_mm, gas, nozzle, power_w, layer_indices) =
            expected_stock_from_document(doc, store);
        let size_label = if width_mm > 0.0 && height_mm > 0.0 {
            format!("{width_mm:.0} × {height_mm:.0} mm")
        } else {
            String::new()
        };
        let mut mismatch_reasons = Vec::new();
        let loaded = loaded_stock_from_document(doc, width_mm, height_mm);
        let verified = if let Some(ref l) = loaded {
            if !material.is_empty()
                && normalize_material(&l.material) != normalize_material(&material)
            {
                mismatch_reasons.push(format!(
                    "material mismatch: loaded '{}' != expected '{}'",
                    l.material, material
                ));
            }
            if thickness_mm > 0.0 && !thickness::same_thickness(l.thickness_mm, thickness_mm, None)
            {
                mismatch_reasons.push(format!(
                    "thickness mismatch: loaded {:.2} mm != expected {:.2} mm",
                    l.thickness_mm, thickness_mm
                ));
            }
            mismatch_reasons.is_empty()
        } else {
            false
        };

        Self {
            width_mm,
            height_mm,
            size_label,
            material,
            thickness_mm,
            gas,
            nozzle,
            power_w,
            layer_indices,
            verified,
            mismatch_reasons,
        }
    }
}

fn now_s() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[derive(Debug, Clone)]
pub struct MaterialGate {
    thickness_tol_mm: f64,
    ttl_s: f64,
    loaded_sheet: Option<SheetInfo>,
    overrides: Vec<MaterialOverride>,
    override_keys: IndexMap<String, f64>,
    audit_log: Vec<String>,
}

impl Default for MaterialGate {
    fn default() -> Self {
        Self::new(DEFAULT_THICKNESS_TOL_MM)
    }
}

impl MaterialGate {
    pub fn new(thickness_tol_mm: f64) -> Self {
        Self {
            thickness_tol_mm: thickness_tol_mm.max(0.0),
            ttl_s: DEFAULT_OVERRIDE_TTL_S,
            loaded_sheet: None,
            overrides: Vec::new(),
            override_keys: IndexMap::new(),
            audit_log: Vec::new(),
        }
    }

    pub fn with_ttl_s(mut self, ttl_s: f64) -> Self {
        self.ttl_s = ttl_s.max(0.0);
        self
    }

    pub fn ttl_s(&self) -> f64 {
        self.ttl_s
    }

    pub fn thickness_tol_mm(&self) -> f64 {
        self.thickness_tol_mm
    }

    pub fn loaded_sheet(&self) -> Option<&SheetInfo> {
        self.loaded_sheet.as_ref()
    }

    pub fn overrides(&self) -> &[MaterialOverride] {
        &self.overrides
    }

    pub fn audit_log(&self) -> &[String] {
        &self.audit_log
    }

    pub fn confirm_loaded_sheet(&mut self, sheet: SheetInfo) {
        self.audit_log.push(format!(
            "sheet_confirmed: {} {:.2} mm ({:.0}x{:.0} mm)",
            sheet.material, sheet.thickness_mm, sheet.width_mm, sheet.height_mm
        ));
        self.loaded_sheet = Some(sheet);
    }

    pub fn clear_loaded_sheet(&mut self) {
        self.loaded_sheet = None;
    }

    fn override_signature(loaded: &SheetInfo, exp_mat: &str, exp_thk: f64) -> String {
        format!(
            "{}|{:.2}|{}|{:.2}",
            normalize_material(&loaded.material),
            loaded.thickness_mm,
            normalize_material(exp_mat),
            exp_thk
        )
    }

    pub fn check(&self, loaded: &SheetInfo, recipe: &TechnologyKey) -> MaterialCheckResult {
        self.check_at(loaded, recipe, now_s())
    }

    pub fn check_at(
        &self,
        loaded: &SheetInfo,
        recipe: &TechnologyKey,
        timestamp_s: f64,
    ) -> MaterialCheckResult {
        let mut reasons = Vec::new();
        let mat_ok = normalize_material(&loaded.material) == normalize_material(&recipe.material);
        if !mat_ok {
            reasons.push(format!(
                "material mismatch: loaded '{}' != recipe '{}'",
                loaded.material.trim(),
                recipe.material.trim()
            ));
        }
        if !thickness::same_thickness(loaded.thickness_mm, recipe.thickness_mm, None) {
            reasons.push(format!(
                "thickness mismatch: loaded {:.3} mm != recipe {:.3} mm",
                loaded.thickness_mm, recipe.thickness_mm
            ));
        }

        if reasons.is_empty() {
            return MaterialCheckResult::Matched;
        }

        // Check if a non-expired audited override already covers this sheet & recipe pair.
        if let Some(ov) = self.overrides.iter().rev().find(|ov| {
            let age = timestamp_s - ov.timestamp_s;
            age >= 0.0
                && age <= self.ttl_s
                && normalize_material(&ov.loaded.material) == normalize_material(&loaded.material)
                && thickness::same_thickness(ov.loaded.thickness_mm, loaded.thickness_mm, None)
                && normalize_material(&ov.recipe_material) == normalize_material(&recipe.material)
                && thickness::same_thickness(ov.recipe_thickness_mm, recipe.thickness_mm, None)
        }) {
            return MaterialCheckResult::Overridden(ov.clone());
        }

        MaterialCheckResult::Mismatch { reasons }
    }

    pub fn apply_override(
        &mut self,
        loaded: &SheetInfo,
        recipe: &TechnologyKey,
        operator: impl Into<String>,
        reason: impl Into<String>,
    ) -> Result<MaterialOverride, MaterialGateError> {
        let reason_str = reason.into();
        if reason_str.trim().is_empty() {
            return Err(MaterialGateError::EmptyOverrideReason);
        }
        let ts = now_s();
        let op = operator.into();
        let ov = MaterialOverride {
            operator: op.clone(),
            reason: reason_str.trim().to_string(),
            loaded: loaded.clone(),
            recipe_material: recipe.material.clone(),
            recipe_thickness_mm: recipe.thickness_mm,
            timestamp_s: ts,
        };
        let sig = Self::override_signature(loaded, &recipe.material, recipe.thickness_mm);
        self.override_keys.insert(sig, ts);
        self.audit_log.push(format!(
            "material_override: operator={} reason='{}' loaded='{} {:.2}mm' recipe='{} {:.2}mm'",
            op,
            ov.reason,
            loaded.material,
            loaded.thickness_mm,
            recipe.material,
            recipe.thickness_mm
        ));
        self.overrides.push(ov.clone());
        Ok(ov)
    }

    /// Record a 900 s TTL audited mismatch override for the currently loaded sheet and document.
    pub fn override_mismatch(
        &mut self,
        doc: &Document,
        store: Option<&TechnologyStore>,
        operator: impl Into<String>,
        reason: impl Into<String>,
        timestamp_s: f64,
    ) -> Result<MaterialOverride, MaterialGateError> {
        let reason_str = reason.into();
        if reason_str.trim().is_empty() {
            return Err(MaterialGateError::EmptyOverrideReason);
        }
        let (w, h) = sheet_dims_from_document(doc);
        let loaded = self
            .loaded_sheet
            .clone()
            .or_else(|| loaded_stock_from_document(doc, w, h))
            .unwrap_or(SheetInfo {
                material: String::new(),
                thickness_mm: 0.0,
                width_mm: w,
                height_mm: h,
            });
        let (exp_mat, exp_thk, _, _, _, _) = expected_stock_from_document(doc, store);
        let op = operator.into();
        let sig = Self::override_signature(&loaded, &exp_mat, exp_thk);
        self.override_keys.insert(sig, timestamp_s);
        let ov = MaterialOverride {
            operator: op.clone(),
            reason: reason_str.trim().to_string(),
            loaded: loaded.clone(),
            recipe_material: exp_mat.clone(),
            recipe_thickness_mm: exp_thk,
            timestamp_s,
        };
        self.audit_log.push(format!(
            "material_override: operator={} reason='{}' loaded='{} {:.2}mm' expected='{} {:.2}mm' ttl={}s",
            op, ov.reason, loaded.material, loaded.thickness_mm, exp_mat, exp_thk, self.ttl_s
        ));
        self.overrides.push(ov.clone());
        Ok(ov)
    }

    /// Verify before an armed laser start that the loaded sheet matches the document's active
    /// layer material and thickness (or has an active non-expired 900 s override).
    pub fn verify_before_armed_start(
        &self,
        doc: &Document,
        store: Option<&TechnologyStore>,
        timestamp_s: f64,
    ) -> Result<(), String> {
        let (w, h) = sheet_dims_from_document(doc);
        let (exp_mat, exp_thk, _, _, _, _) = expected_stock_from_document(doc, store);
        let loaded_opt = self
            .loaded_sheet
            .clone()
            .or_else(|| loaded_stock_from_document(doc, w, h));

        // If neither document nor loaded sheet declare material/thickness, allow start.
        if exp_mat.is_empty() && exp_thk <= 0.0 && loaded_opt.is_none() {
            return Ok(());
        }
        let Some(loaded) = loaded_opt else {
            return Err(format!(
                "sheet not verified: confirm loaded sheet matches {} {:.2} mm before starting",
                if exp_mat.is_empty() { "?" } else { &exp_mat },
                exp_thk
            ));
        };

        let mut reasons = Vec::new();
        if !exp_mat.is_empty()
            && normalize_material(&loaded.material) != normalize_material(&exp_mat)
        {
            reasons.push(format!(
                "material mismatch: loaded sheet '{}' != recipe '{}'",
                loaded.material.trim(),
                exp_mat.trim()
            ));
        }
        if exp_thk > 0.0 && !thickness::same_thickness(loaded.thickness_mm, exp_thk, None) {
            reasons.push(format!(
                "thickness mismatch: loaded sheet {:.2} mm != recipe {:.2} mm",
                loaded.thickness_mm, exp_thk
            ));
        }
        if reasons.is_empty() {
            return Ok(());
        }

        let sig = Self::override_signature(&loaded, &exp_mat, exp_thk);
        if let Some(&ts) = self.override_keys.get(&sig)
            && (timestamp_s - ts) >= 0.0
            && (timestamp_s - ts) <= self.ttl_s
        {
            return Ok(());
        }

        Err(format!(
            "material gate blocked start: {}",
            reasons.join("; ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rslaser_model::{Craft, LayerParams, Part};
    use serde_json::json;

    #[test]
    fn verify_blocks_unverified_and_mismatch_then_respects_900s_override_ttl() {
        let mut lp = LayerParams::new(1);
        lp.extra.insert("material".into(), json!("Al 5052"));
        lp.extra.insert("thickness_mm".into(), json!(2.0));
        lp.extra.insert("nozzle".into(), json!("2.0 single"));
        let mut layers = IndexMap::new();
        layers.insert(1, lp);
        let mut part = Part::new("plate", vec![], Craft::default());
        part.layer = Some(1);
        let mut doc = Document::new(vec![part], layers);
        doc.extra.insert("sheet_width_mm".into(), json!(1200.0));
        doc.extra.insert("sheet_height_mm".into(), json!(600.0));

        let card = LoadSheetCardData::from_document(&doc, None);
        assert_eq!(card.width_mm, 1200.0);
        assert_eq!(card.material, "Al 5052");
        assert!(!card.verified);

        let mut gate = MaterialGate::default();
        assert!(gate.verify_before_armed_start(&doc, None, 1000.0).is_err());

        doc.extra.insert("loaded_material".into(), json!("SS 304"));
        doc.extra.insert("loaded_thickness_mm".into(), json!(6.0));
        assert!(gate.verify_before_armed_start(&doc, None, 1000.0).is_err());

        gate.override_mismatch(&doc, None, "op1", "test scrap", 1000.0)
            .unwrap();
        assert!(gate.verify_before_armed_start(&doc, None, 1500.0).is_ok()); // within 900s
        assert!(gate.verify_before_armed_start(&doc, None, 1901.0).is_err()); // expired

        gate.confirm_loaded_sheet(SheetInfo {
            material: "Al 5052".into(),
            thickness_mm: 2.0,
            width_mm: 1200.0,
            height_mm: 600.0,
        });
        assert!(gate.verify_before_armed_start(&doc, None, 2000.0).is_ok());
    }
}
