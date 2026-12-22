//! UI-agnostic Onshape part preview model combining the clean largest-face profile,
//! verified clean DXF, `mlaser_model::Part`, optional shaded PNG thumbnail, thickness
//! cross-checks, and material suggestions.

use crate::OnshapeError;
use crate::client::{OnshapeResourceRef, PartSummary};
use crate::dxf_out::{profile_to_dxf_string, profile_to_model_part};
use crate::dxf_sanitize::{
    DxfSanitizeReport, sanitize_dxf_str, sanitize_model_part, validate_dxf_loads,
};
use crate::geometry::ExtrudedProfile;
use crate::materials::{MaterialMap, label_thickness_mm, suggest_materials};
use mlaser_model::Part;
use serde::{Deserialize, Serialize};

const THICKNESS_WARN_TOL_MM: f64 = 0.1;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThicknessSource {
    Plane,
    Volume,
    MaterialLabel,
    #[default]
    Unknown,
}

impl ThicknessSource {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Plane => "faces",
            Self::Volume => "volume",
            Self::MaterialLabel => "label",
            Self::Unknown => "unknown",
        }
    }
}

/// Complete preview bundle for one selected Onshape part, ready for both the 2D vector
/// preview pane and one-click `"Add to Nesting"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OnshapePartPreview {
    pub resource: OnshapeResourceRef,
    pub part_summary: PartSummary,
    pub profile: ExtrudedProfile,
    pub clean_dxf: String,
    pub model_part: Part,
    pub shaded_png: Option<Vec<u8>>,
    pub detected_thickness_mm: Option<f64>,
    pub thickness_source: ThicknessSource,
    pub material_label: String,
    pub suggested_material: Option<String>,
    pub sanitize_report: DxfSanitizeReport,
    pub feature_free_verified: bool,
    pub warnings: Vec<String>,
}

/// Build an [`OnshapePartPreview`] from an extracted [`ExtrudedProfile`].
pub fn build_part_preview(
    resource: OnshapeResourceRef,
    part_summary: PartSummary,
    profile: ExtrudedProfile,
    shaded_png: Option<Vec<u8>>,
    material_map: &MaterialMap,
    tech_names: &[String],
) -> Result<OnshapePartPreview, OnshapeError> {
    let raw_dxf = profile_to_dxf_string(&profile)?;
    let (clean_dxf, sanitize_report) = sanitize_dxf_str(&raw_dxf)?;
    // Verify the sanitized output passes with zero remaining extraneous features and loads in `dxf`.
    let (_, verify_report) = sanitize_dxf_str(&clean_dxf)?;
    let loads_ok = validate_dxf_loads(&clean_dxf).is_ok();
    let feature_free_verified = verify_report.is_clean() && profile.closed && loads_ok;

    let raw_part = profile_to_model_part(&profile, 0);
    let (mut model_part, part_report) = sanitize_model_part(&raw_part);
    if !part_summary.name.trim().is_empty() {
        model_part.name = part_summary.name.trim().to_string();
    }

    let mut total_report = sanitize_report;
    total_report.stripped_center_marks += part_report.stripped_center_marks;
    total_report.stripped_degenerate += part_report.stripped_degenerate;

    let material_label = part_summary
        .material
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| profile.body_material.clone());

    let (resolved, _) = material_map.resolve_with_tech_names(&material_label, tech_names);
    let suggested_material = if !resolved.is_empty() {
        Some(resolved)
    } else {
        suggest_materials(&material_label, tech_names, 1)
            .into_iter()
            .next()
    };

    let t_plane = profile.plane_thickness_mm;
    let t_volume = profile.volume_thickness_mm;
    let t_label = label_thickness_mm(&material_label);
    let (detected_thickness_mm, thickness_source) = if let Some(tp) = t_plane {
        (Some(tp), ThicknessSource::Plane)
    } else if let Some(tv) = t_volume {
        (Some(tv), ThicknessSource::Volume)
    } else if let Some(tl) = t_label {
        (Some(tl), ThicknessSource::MaterialLabel)
    } else {
        (None, ThicknessSource::Unknown)
    };

    let mut warnings = profile.notes.clone();
    if let (Some(tp), Some(tv)) = (t_plane, t_volume)
        && (tp - tv).abs() > THICKNESS_WARN_TOL_MM.max(0.02 * tp)
    {
        warnings.push(format!(
            "Thickness mismatch: faces measure {tp:.2} mm vs volume/area {tv:.2} mm (pockets or bosses?)"
        ));
    }
    if let (Some(t), Some(tl)) = (detected_thickness_mm, t_label)
        && thickness_source != ThicknessSource::MaterialLabel
        && (t - tl).abs() > THICKNESS_WARN_TOL_MM
    {
        warnings.push(format!(
            "Material name indicates {tl:.3} mm, geometry measures {t:.3} mm"
        ));
    }
    if !profile.closed {
        warnings.push(format!(
            "Profile has an open loop (max gap {:.3} mm)",
            profile.max_gap_mm
        ));
    }
    if total_report.total_stripped() > 0 {
        warnings.push(format!(
            "Removed {} extraneous drafting/center-mark entity(s)",
            total_report.total_stripped()
        ));
    }

    Ok(OnshapePartPreview {
        resource,
        part_summary,
        profile,
        clean_dxf,
        model_part,
        shaded_png,
        detected_thickness_mm,
        thickness_source,
        material_label,
        suggested_material,
        sanitize_report: total_report,
        feature_free_verified,
        warnings,
    })
}
