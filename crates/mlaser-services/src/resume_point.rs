//! Breakpoint resume-point persistence across restarts and fault resets.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SavedResumePoint {
    pub job_name: String,
    pub job_path: String,
    pub wire_index: usize,
    pub x_mm: f64,
    pub y_mm: f64,
    pub saved_at_s: f64,
    pub emits: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ResumePointStore {
    current: Option<SavedResumePoint>,
}

impl ResumePointStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get(&self) -> Option<&SavedResumePoint> {
        self.current.as_ref()
    }

    pub fn save(&mut self, point: SavedResumePoint) {
        self.current = Some(point);
    }

    pub fn clear(&mut self) {
        self.current = None;
    }
}
