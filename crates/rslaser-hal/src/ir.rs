//! Controller-agnostic canonical job IR, compiled artifact envelope, emission audit,
//! and [`JobBackendCompiler`] trait.

use crate::profile::MachineProfile;
use crate::transport::HalError;
use rslaser_model::{Document, LayerParams};
use rslaser_toolpath::ToolpathPlan;
use serde::{Deserialize, Serialize};
use std::any::Any;
use std::collections::BTreeMap;

/// Geometric cursor within a job (replaces driver-specific `wire_index` in saved resume points).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct JobCursor {
    pub block_index: usize,
    pub contour_index: usize,
    pub part_index: usize,
    pub arc_length_mm: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver_native_index: Option<u64>,
}

/// Requested execution mode for a compiled job.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobRunMode {
    #[default]
    Cut,
    DryRun,
    Frame,
    LaserTest,
}

impl JobRunMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cut => "cut",
            Self::DryRun => "dry_run",
            Self::Frame => "frame",
            Self::LaserTest => "laser_test",
        }
    }

    pub const fn emits_by_intent(self) -> bool {
        matches!(self, Self::Cut | Self::LaserTest)
    }
}

/// Optional galvo scan-head job parameters attached to [`CanonicalJobIr`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GalvoJobParams {
    pub field_mm: (f64, f64),
    pub focal_length_mm: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correction_file: Option<String>,
    pub q_switch_freq_khz: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pulse_width_ns: Option<f64>,
    pub jump_speed_mm_s: f64,
    pub mark_speed_mm_s: f64,
    pub hatch_enabled: bool,
    pub hatch_spacing_mm: f64,
    pub hatch_angle_deg: f64,
    pub passes: u32,
}

impl Default for GalvoJobParams {
    fn default() -> Self {
        Self {
            field_mm: (110.0, 110.0),
            focal_length_mm: 163.0,
            correction_file: None,
            q_switch_freq_khz: 30.0,
            pulse_width_ns: None,
            jump_speed_mm_s: 2000.0,
            mark_speed_mm_s: 500.0,
            hatch_enabled: false,
            hatch_spacing_mm: 0.05,
            hatch_angle_deg: 45.0,
            passes: 1,
        }
    }
}

/// Machine-independent job representation lowered by `rslaser-toolpath` for any backend compiler.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CanonicalJobIr {
    pub job_id: String,
    pub run_mode: JobRunMode,
    pub selected_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document: Option<Document>,
    pub plan: ToolpathPlan,
    pub layers: BTreeMap<i32, LayerParams>,
    pub start_mm: [f64; 3],
    pub speed_override_pct: f64,
    pub power_override_pct: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gas_override: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_from: Option<JobCursor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub galvo: Option<GalvoJobParams>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metadata: BTreeMap<String, serde_json::Value>,
}

impl Default for CanonicalJobIr {
    fn default() -> Self {
        Self {
            job_id: String::new(),
            run_mode: JobRunMode::Cut,
            selected_only: false,
            document: None,
            plan: ToolpathPlan::default(),
            layers: BTreeMap::new(),
            start_mm: [0.0, 0.0, 0.0],
            speed_override_pct: 100.0,
            power_override_pct: 100.0,
            gas_override: None,
            resume_from: None,
            galvo: None,
            metadata: BTreeMap::new(),
        }
    }
}

/// Sampled preview timeline point produced by any [`JobBackendCompiler`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PreviewPoint {
    pub t_s: f64,
    pub x_mm: f64,
    pub y_mm: f64,
    pub power_pct: f64,
    pub emitting: bool,
}

/// Protocol-independent metadata attached to every [`CompiledArtifact`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArtifactMetadata {
    pub driver_kind: String,
    pub run_mode: JobRunMode,
    pub estimated_duration_s: f64,
    pub total_cut_mm: f64,
    pub total_rapid_mm: f64,
    pub item_count: usize,
    pub byte_len: usize,
    pub extent_min_mm: [f64; 3],
    pub extent_max_mm: [f64; 3],
    pub sha256_hex: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl ArtifactMetadata {
    pub fn minimal(driver_kind: impl Into<String>, run_mode: JobRunMode) -> Self {
        Self {
            driver_kind: driver_kind.into(),
            run_mode,
            estimated_duration_s: 0.0,
            total_cut_mm: 0.0,
            total_rapid_mm: 0.0,
            item_count: 0,
            byte_len: 0,
            extent_min_mm: [0.0; 3],
            extent_max_mm: [0.0; 3],
            sha256_hex: String::new(),
            extra: BTreeMap::new(),
        }
    }
}

/// Type-erased, `Send + Sync` compiled job artifact produced by a driver's [`JobBackendCompiler`].
pub struct CompiledArtifact {
    metadata: ArtifactMetadata,
    payload: Box<dyn Any + Send + Sync>,
    type_name: &'static str,
}

impl std::fmt::Debug for CompiledArtifact {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledArtifact")
            .field("metadata", &self.metadata)
            .field("type_name", &self.type_name)
            .finish()
    }
}

impl CompiledArtifact {
    pub fn new<T: Any + Send + Sync>(metadata: ArtifactMetadata, payload: T) -> Self {
        Self {
            metadata,
            payload: Box::new(payload),
            type_name: std::any::type_name::<T>(),
        }
    }

    pub fn metadata(&self) -> &ArtifactMetadata {
        &self.metadata
    }

    pub fn type_name(&self) -> &'static str {
        self.type_name
    }

    pub fn is<T: Any + Send + Sync>(&self) -> bool {
        self.payload.is::<T>()
    }

    pub fn downcast_ref<T: Any + Send + Sync>(&self) -> Option<&T> {
        self.payload.downcast_ref::<T>()
    }

    pub fn downcast<T: Any + Send + Sync>(self) -> Result<T, HalError> {
        match self.payload.downcast::<T>() {
            Ok(val) => Ok(*val),
            Err(_) => Err(HalError::ArtifactTypeMismatch {
                expected: std::any::type_name::<T>(),
                actual: self.type_name,
            }),
        }
    }
}

/// Result of independently scanning a [`CompiledArtifact`]'s actual encoded bytes/frames.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct EmissionAudit {
    pub emits: bool,
    pub has_laser_on: bool,
    pub max_power_pct: f64,
    pub guarded_outputs_hit: Vec<u32>,
    pub warnings: Vec<String>,
    pub reasons: Vec<String>,
}

impl EmissionAudit {
    pub fn non_emitting() -> Self {
        Self::default()
    }

    pub fn emitting(reason: impl Into<String>) -> Self {
        Self {
            emits: true,
            has_laser_on: true,
            reasons: vec![reason.into()],
            ..Self::default()
        }
    }
}

/// Backend lowering trait converting [`CanonicalJobIr`] into driver-native [`CompiledArtifact`].
pub trait JobBackendCompiler: Send + Sync {
    fn driver_kind(&self) -> &str;

    fn compile(
        &self,
        ir: &CanonicalJobIr,
        profile: &MachineProfile,
    ) -> Result<CompiledArtifact, HalError>;

    /// Fail-closed independent scan of compiled bytes/frames (`Err` => caller treats as `emits = true`).
    fn audit_emission(
        &self,
        artifact: &CompiledArtifact,
        guarded_outputs: &[u32],
    ) -> Result<EmissionAudit, HalError>;

    fn compiled_extent_mm(
        &self,
        artifact: &CompiledArtifact,
    ) -> Result<([f64; 3], [f64; 3]), HalError>;

    fn timeline_samples(
        &self,
        artifact: &CompiledArtifact,
        max_samples: usize,
    ) -> Vec<PreviewPoint>;
}
