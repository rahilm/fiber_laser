//! `RemnantStore`: tracks reusable offcut sheets and interior remnant polygons.

use rslaser_model::Contour;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum RemnantError {
    #[error("remnant not found: {0}")]
    NotFound(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemnantRecord {
    pub id: String,
    pub material: String,
    pub thickness_mm: f64,
    pub width_mm: f64,
    pub height_mm: f64,
    pub outline: Option<Contour>,
    pub source_job: String,
    pub consumed: bool,
}

#[derive(Debug, Clone, Default)]
pub struct RemnantStore {
    records: Vec<RemnantRecord>,
}

impl RemnantStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn records(&self) -> &[RemnantRecord] {
        &self.records
    }

    pub fn add(&mut self, mut record: RemnantRecord) -> String {
        if record.id.trim().is_empty() {
            record.id = Uuid::new_v4().to_string();
        }
        let id = record.id.clone();
        self.records.push(record);
        id
    }

    pub fn find_matching(&self, material: &str, thickness_mm: f64) -> Vec<&RemnantRecord> {
        let target = material.trim();
        self.records
            .iter()
            .filter(|r| {
                !r.consumed
                    && r.material.trim().eq_ignore_ascii_case(target)
                    && (r.thickness_mm - thickness_mm).abs() <= 0.05
            })
            .collect()
    }

    pub fn mark_consumed(&mut self, id: &str) -> Result<(), RemnantError> {
        let rec = self
            .records
            .iter_mut()
            .find(|r| r.id == id)
            .ok_or_else(|| RemnantError::NotFound(id.to_string()))?;
        rec.consumed = true;
        Ok(())
    }
}
