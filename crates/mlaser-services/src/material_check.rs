//! `MaterialGate`: verifies loaded sheet material and thickness match the active recipe,
//! requiring an explicit audited operator override when mismatched.

use crate::technology::TechnologyKey;
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};
use thiserror::Error;

pub const DEFAULT_THICKNESS_TOL_MM: f64 = 0.05;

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

fn now_s() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

#[derive(Debug, Clone)]
pub struct MaterialGate {
    thickness_tol_mm: f64,
    overrides: Vec<MaterialOverride>,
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
            overrides: Vec::new(),
        }
    }

    pub fn thickness_tol_mm(&self) -> f64 {
        self.thickness_tol_mm
    }

    pub fn overrides(&self) -> &[MaterialOverride] {
        &self.overrides
    }

    pub fn check(&self, loaded: &SheetInfo, recipe: &TechnologyKey) -> MaterialCheckResult {
        let mut reasons = Vec::new();
        let mat_ok = loaded
            .material
            .trim()
            .eq_ignore_ascii_case(recipe.material.trim());
        if !mat_ok {
            reasons.push(format!(
                "material mismatch: loaded '{}' != recipe '{}'",
                loaded.material.trim(),
                recipe.material.trim()
            ));
        }
        let dt = (loaded.thickness_mm - recipe.thickness_mm).abs();
        if !dt.is_finite() || dt > self.thickness_tol_mm {
            reasons.push(format!(
                "thickness mismatch: loaded {:.3} mm != recipe {:.3} mm (tol {:.3} mm)",
                loaded.thickness_mm, recipe.thickness_mm, self.thickness_tol_mm
            ));
        }

        if reasons.is_empty() {
            return MaterialCheckResult::Matched;
        }

        // Check if an audited override already covers this exact sheet & recipe pair.
        if let Some(ov) = self.overrides.iter().rev().find(|ov| {
            ov.loaded == *loaded
                && ov
                    .recipe_material
                    .eq_ignore_ascii_case(recipe.material.trim())
                && (ov.recipe_thickness_mm - recipe.thickness_mm).abs() <= 1e-6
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
        let ov = MaterialOverride {
            operator: operator.into(),
            reason: reason_str.trim().to_string(),
            loaded: loaded.clone(),
            recipe_material: recipe.material.clone(),
            recipe_thickness_mm: recipe.thickness_mm,
            timestamp_s: now_s(),
        };
        self.overrides.push(ov.clone());
        Ok(ov)
    }
}
