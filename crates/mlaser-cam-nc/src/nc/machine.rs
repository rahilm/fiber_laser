//! Physical machine configuration consumed by the NC compiler.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Machine {
    pub pulses_per_mm_x: f64,
    pub pulses_per_mm_y: f64,
    pub max_step: i32,
    pub period_ms: f64,
    pub smooth: bool,
    pub work_width_mm: f64,
    pub work_height_mm: f64,
}

impl Default for Machine {
    fn default() -> Self {
        Self {
            pulses_per_mm_x: 100.0,
            pulses_per_mm_y: 100.0,
            max_step: 127,
            period_ms: 1.0,
            smooth: true,
            work_width_mm: 3000.0,
            work_height_mm: 1500.0,
        }
    }
}
