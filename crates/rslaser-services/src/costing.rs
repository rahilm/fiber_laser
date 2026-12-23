//! Time, assist-gas, energy, pierce, and material `CostCard` breakdown.

use rslaser_model::py312_fsum;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CostRates {
    pub currency: String,
    pub machine_per_hour: f64,
    pub gas_per_m3: f64,
    pub gas_flow_l_min: f64,
    pub energy_per_kwh: f64,
    pub laser_power_kw: f64,
    pub per_pierce: f64,
    pub material_per_m2: f64,
}

impl Default for CostRates {
    fn default() -> Self {
        Self {
            currency: "EUR".to_string(),
            machine_per_hour: 60.0,
            gas_per_m3: 2.5,
            gas_flow_l_min: 180.0,
            energy_per_kwh: 0.25,
            laser_power_kw: 3.0,
            per_pierce: 0.02,
            material_per_m2: 40.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CostLine {
    pub category: String,
    pub quantity: f64,
    pub unit: String,
    pub unit_rate: f64,
    pub amount: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CostCard {
    pub currency: String,
    pub total: f64,
    pub time_cost: f64,
    pub gas_cost: f64,
    pub energy_cost: f64,
    pub pierce_cost: f64,
    pub material_cost: f64,
    pub lines: Vec<CostLine>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct CostInput {
    pub total_time_s: f64,
    pub cut_time_s: f64,
    pub cut_length_m: f64,
    pub rapid_length_m: f64,
    pub pierces: u32,
    pub sheet_area_m2: f64,
}

pub fn estimate_cost(input: &CostInput, rates: &CostRates) -> CostCard {
    let total_h = input.total_time_s.max(0.0) / 3600.0;
    let cut_s = input.cut_time_s.max(0.0);
    let cut_min = cut_s / 60.0;
    let cut_h = cut_s / 3600.0;

    let time_cost = total_h * rates.machine_per_hour;
    let gas_m3 = rates.gas_flow_l_min.max(0.0) * cut_min / 1000.0;
    let gas_cost = gas_m3 * rates.gas_per_m3;
    let energy_kwh = rates.laser_power_kw.max(0.0) * cut_h;
    let energy_cost = energy_kwh * rates.energy_per_kwh;
    let pierce_qty = input.pierces as f64;
    let pierce_cost = pierce_qty * rates.per_pierce;
    let material_area = input.sheet_area_m2.max(0.0);
    let material_cost = material_area * rates.material_per_m2;

    let total =
        py312_fsum([time_cost, gas_cost, energy_cost, pierce_cost, material_cost].into_iter());

    let lines = vec![
        CostLine {
            category: "machine".to_string(),
            quantity: total_h,
            unit: "h".to_string(),
            unit_rate: rates.machine_per_hour,
            amount: time_cost,
        },
        CostLine {
            category: "gas".to_string(),
            quantity: gas_m3,
            unit: "m³".to_string(),
            unit_rate: rates.gas_per_m3,
            amount: gas_cost,
        },
        CostLine {
            category: "energy".to_string(),
            quantity: energy_kwh,
            unit: "kWh".to_string(),
            unit_rate: rates.energy_per_kwh,
            amount: energy_cost,
        },
        CostLine {
            category: "pierce".to_string(),
            quantity: pierce_qty,
            unit: "count".to_string(),
            unit_rate: rates.per_pierce,
            amount: pierce_cost,
        },
        CostLine {
            category: "material".to_string(),
            quantity: material_area,
            unit: "m²".to_string(),
            unit_rate: rates.material_per_m2,
            amount: material_cost,
        },
    ];

    CostCard {
        currency: rates.currency.clone(),
        total,
        time_cost,
        gas_cost,
        energy_cost,
        pierce_cost,
        material_cost,
        lines,
    }
}
