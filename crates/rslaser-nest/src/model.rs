//! Nesting domain model types matching `rslaser.nest.model`.

use rslaser_model::{Contour, Part};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum NestError {
    #[error("invalid nest geometry: {0}")]
    Geometry(String),
    #[error("nest solver failed: {0}")]
    Solver(String),
    #[error("nestproj format error: {0}")]
    Format(String),
    #[error("io error: {0}")]
    Io(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NestPart {
    pub id: usize,
    pub name: String,
    pub parts: Vec<Part>,
    pub quantity: usize,
    #[serde(default)]
    pub allow_mirror: bool,
    #[serde(default = "default_rotations")]
    pub rotations_deg: Vec<f64>,
    #[serde(default)]
    pub allow_in_hole: bool,
}

fn default_rotations() -> Vec<f64> {
    vec![0.0, 90.0, 180.0, 270.0]
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NestSheet {
    pub id: usize,
    pub name: String,
    pub width: f64,
    pub height: f64,
    pub quantity: usize,
    /// Optional irregular outer boundary (if omitted, rectangle `[0..width, 0..height]`).
    #[serde(default)]
    pub boundary: Option<Contour>,
    /// Interior cutout/remnant holes excluded from placement.
    #[serde(default)]
    pub holes: Vec<Contour>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Placement {
    pub part_id: usize,
    pub x: f64,
    pub y: f64,
    pub angle_deg: f64,
    #[serde(default)]
    pub mirrored: bool,
}

impl Placement {
    /// Apply placement transform: mirror across local Y axis (`x -> -x`) if `mirrored`,
    /// rotate CCW by `angle_deg` about local origin, then translate by `(x, y)`.
    pub fn apply(&self, p: rslaser_model::Point) -> rslaser_model::Point {
        let px = if self.mirrored { -p.x } else { p.x };
        let py = p.y;
        let a = self.angle_deg.to_radians();
        let c = a.cos();
        let s = a.sin();
        rslaser_model::Point::new(px * c - py * s + self.x, px * s + py * c + self.y)
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SheetLayout {
    pub sheet_id: usize,
    pub placements: Vec<Placement>,
    #[serde(default)]
    pub utilization: f64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct NestResult {
    pub layouts: Vec<SheetLayout>,
    pub placed: BTreeMap<usize, usize>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct NestJob {
    pub parts: Vec<NestPart>,
    pub sheets: Vec<NestSheet>,
    pub result: NestResult,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct NestOptions {
    pub spacing_mm: f64,
    pub margin_mm: f64,
    pub rotation_step_deg: f64,
    pub allow_part_in_part: bool,
    pub time_limit_s: f64,
}

impl Default for NestOptions {
    fn default() -> Self {
        Self {
            spacing_mm: 2.0,
            margin_mm: 5.0,
            rotation_step_deg: 90.0,
            allow_part_in_part: true,
            time_limit_s: 5.0,
        }
    }
}

/// Nesting engine selector for [`crate::nest_with_control`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NestEngineKind {
    #[default]
    Jagua,
    FftBlf,
}

/// Gravity / packing corner direction matching Python `rslaser.nest.model`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NestGravity {
    #[default]
    Left,
    Bottom,
    Right,
    Top,
    Auto,
}

/// Sheet grain orientation constraint for parts when grain lock is enabled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GrainAxis {
    #[default]
    X,
    Y,
}

/// Skeleton scrap cut-up mode matching Python `SCRAP_OFF` / `SCRAP_GRID` / `SCRAP_GAPS`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScrapCutMode {
    #[default]
    Off,
    Grid,
    Gaps,
}

/// Incremental progress snapshot emitted during controlled nesting runs.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct NestProgress {
    pub phase: String,
    pub sheet_index: usize,
    pub sheets_total: usize,
    pub placed_count: usize,
    pub target_count: usize,
    pub fraction: f64,
    pub elapsed_s: f64,
}

/// Extended nesting configuration supporting engine dispatch, gravity, grain lock,
/// common-line kerf spacing, per-part priority & max-quantity filler caps, skeleton
/// scrap cut-up (`Off`/`Grid`/`Gaps`), and remnant separation cuts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NestExecutionConfig {
    #[serde(default)]
    pub engine: NestEngineKind,
    #[serde(default)]
    pub options: NestOptions,
    #[serde(default)]
    pub gravity: NestGravity,
    #[serde(default)]
    pub grain_lock: bool,
    #[serde(default)]
    pub grain_axis: GrainAxis,
    #[serde(default)]
    pub common_line: bool,
    #[serde(default)]
    pub kerf_mm: f64,
    /// Higher value = placed earlier (default 0).
    #[serde(default)]
    pub priority: BTreeMap<usize, i32>,
    /// Optional upper filler cap per part id (values `< part.quantity` are clamped to `quantity`).
    #[serde(default)]
    pub max_quantity: BTreeMap<usize, usize>,
    #[serde(default)]
    pub scrap_cut: ScrapCutMode,
    #[serde(default = "default_scrap_pitch")]
    pub scrap_pitch_mm: f64,
    #[serde(default)]
    pub scrap_clearance_mm: f64,
    #[serde(default = "default_scrap_min_length")]
    pub scrap_min_length_mm: f64,
    #[serde(default)]
    pub remnant_cut: bool,
    #[serde(default = "default_remnant_min_width")]
    pub remnant_min_width_mm: f64,
    /// FFT BLF grid cell size (mm); `<= 0.0` selects automatic resolution.
    #[serde(default)]
    pub cell_mm: f64,
}

fn default_scrap_pitch() -> f64 {
    500.0
}

fn default_scrap_min_length() -> f64 {
    1.0
}

fn default_remnant_min_width() -> f64 {
    100.0
}

impl Default for NestExecutionConfig {
    fn default() -> Self {
        Self {
            engine: NestEngineKind::Jagua,
            options: NestOptions::default(),
            gravity: NestGravity::Left,
            grain_lock: false,
            grain_axis: GrainAxis::X,
            common_line: false,
            kerf_mm: 0.2,
            priority: BTreeMap::new(),
            max_quantity: BTreeMap::new(),
            scrap_cut: ScrapCutMode::Off,
            scrap_pitch_mm: default_scrap_pitch(),
            scrap_clearance_mm: 0.0,
            scrap_min_length_mm: default_scrap_min_length(),
            remnant_cut: false,
            remnant_min_width_mm: default_remnant_min_width(),
            cell_mm: 0.0,
        }
    }
}

impl NestExecutionConfig {
    /// Effective inter-part spacing (mm), matching Python `NestParams.effective_spacing()`.
    pub fn effective_spacing_mm(&self) -> f64 {
        if self.common_line {
            self.kerf_mm.max(0.0)
        } else {
            self.options.spacing_mm.max(0.0)
        }
    }

    /// Copy of [`NestOptions`] with `spacing_mm` adjusted for `common_line` / `kerf_mm`.
    pub fn effective_options(&self) -> NestOptions {
        let mut opts = self.options;
        opts.spacing_mm = self.effective_spacing_mm();
        opts
    }

    /// Grain-locked discrete orientation angles for `part` when `grain_lock` is enabled.
    pub fn allowed_orientations_for(&self, part: &NestPart) -> Vec<(f64, bool)> {
        let opts = self.effective_options();
        let mut orients = crate::shapes::allowed_orientations(part, &opts);
        if self.grain_lock {
            let grain_targets: [f64; 2] = match self.grain_axis {
                GrainAxis::X => [0.0, 180.0],
                GrainAxis::Y => [90.0, 270.0],
            };
            let filtered: Vec<(f64, bool)> = orients
                .iter()
                .copied()
                .filter(|&(ang, _)| grain_targets.iter().any(|&t| (ang - t).abs() < 1e-4))
                .collect();
            if !filtered.is_empty() {
                orients = filtered;
            } else {
                let mirrors: &[bool] = if part.allow_mirror {
                    &[false, true]
                } else {
                    &[false]
                };
                orients = Vec::with_capacity(grain_targets.len() * mirrors.len());
                for &m in mirrors {
                    for &a in &grain_targets {
                        orients.push((a, m));
                    }
                }
            }
        }
        orients
    }
}

/// Complete output of [`crate::nest_with_control`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct NestExecutionReport {
    pub result: NestResult,
    /// Part ID -> count of required (`NestPart::quantity`) instances that could not be placed.
    pub unplaced: BTreeMap<usize, usize>,
    pub elapsed_s: f64,
    pub cut_length_mm: f64,
    pub pierces: usize,
    /// Per-layout separated remnant polygon rings (`[outer_ccw, hole1_cw, ...]`).
    pub remnant_rings_per_layout: Vec<Vec<Vec<[f64; 2]>>>,
    /// Per-layout skeleton cut-up and remnant separation segments `(start, end)`.
    pub skeleton_lines_per_layout: Vec<Vec<([f64; 2], [f64; 2])>>,
    pub notes: Vec<String>,
}
