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
