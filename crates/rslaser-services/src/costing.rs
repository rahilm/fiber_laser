//! Time, assist-gas (compressible orifice flow), energy, pierce, mass, and material
//! `CostCard` / 18-row `CostCardSummary` estimator.

use crate::technology::{TechnologyStore, material_density_g_cm3, pierce_stages};
use rslaser_geom::{contour_bbox, contour_contains_contour, signed_area};
use rslaser_model::{Contour, Document, LayerParams, Point, py312_fsum};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// Atmospheric pressure (bar) and standard gas temperature (K) at 20 °C.
pub const P_ATM_BAR: f64 = 1.01325;
pub const T_GAS_K: f64 = 293.15;
pub const DEFAULT_WALL_PLUG_EFF: f64 = 0.35;
pub const DEFAULT_NOZZLE_CD: f64 = 0.8;
pub const DEFAULT_RAPID_SPEED_MM_S: f64 = 500.0;
pub const DEFAULT_PIERCE_TIME_S: f64 = 0.3;

/// Ideal-gas properties `(gamma, R [J/(kg*K)], rho_n [kg/m³ at 1.01325 bar, 20 °C])`.
fn gas_props(gas: &str) -> (f64, f64, f64) {
    let g = gas.trim().to_ascii_lowercase();
    if g.contains("n2") || g.contains("nitrogen") {
        (1.40, 296.8, 1.165)
    } else if g.contains("o2") || g.contains("oxygen") {
        (1.40, 259.8, 1.331)
    } else {
        (1.40, 287.0, 1.204)
    }
}

fn gas_name_from_index(idx: i32) -> &'static str {
    match idx {
        1 | 4 => "O2",
        2 | 5 => "N2",
        _ => "Air",
    }
}

/// Compressible ideal-gas orifice flow in normal litres per minute (`L/min`).
/// Matches Python `services/costing.py::orifice_flow_l_min`.
pub fn orifice_flow_l_min(gauge_bar: f64, diameter_mm: f64, gas: &str, cd: f64) -> f64 {
    if !gauge_bar.is_finite() || !diameter_mm.is_finite() || diameter_mm <= 0.0 || gauge_bar <= 0.0
    {
        return 0.0;
    }
    let (g, r_spec, rho_n) = gas_props(gas);
    let p0 = (gauge_bar.max(0.0) + P_ATM_BAR) * 1e5;
    let pa = P_ATM_BAR * 1e5;
    let d_m = diameter_mm * 1e-3;
    let area = std::f64::consts::PI * d_m * d_m / 4.0;
    let crit = (2.0 / (g + 1.0)).powf(g / (g - 1.0));
    let mdot = if pa / p0 <= crit {
        // Choked (sonic) flow.
        cd * area
            * p0
            * (g / (r_spec * T_GAS_K)).sqrt()
            * (2.0 / (g + 1.0)).powf((g + 1.0) / (2.0 * (g - 1.0)))
    } else {
        let ratio = pa / p0;
        let term = (ratio.powf(2.0 / g) - ratio.powf((g + 1.0) / g)).max(0.0);
        cd * area * p0 * (2.0 * g / ((g - 1.0) * r_spec * T_GAS_K) * term).sqrt()
    };
    mdot / rho_n * 1000.0 * 60.0
}

/// Extract the first numeric nozzle diameter (mm) from labels such as `"1.5 single"` or `"D1.2"`.
pub fn nozzle_diameter_mm(name: &str) -> Option<f64> {
    let bytes = name.as_bytes();
    let start = bytes.iter().position(|b| b.is_ascii_digit())?;
    let mut end = start;
    while end < bytes.len()
        && (bytes[end].is_ascii_digit() || bytes[end] == b'.' || bytes[end] == b',')
    {
        end += 1;
    }
    let token = name[start..end].replace(',', ".");
    let val = token.parse::<f64>().ok()?;
    (val.is_finite() && val > 0.0).then_some(val)
}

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

/// One labeled row of the 18-row [`CostCardSummary`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CostCardRow {
    pub key: String,
    pub label: String,
    pub value: f64,
    pub unit: String,
    pub kind: String,
}

/// Complete 18-row dynamic cost card calculated directly from a [`Document`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CostCardSummary {
    pub currency: String,
    pub cut_length_mm: f64,
    pub cut_length_m: f64,
    pub rapid_length_mm: f64,
    pub rapid_length_m: f64,
    pub pierce_count: u32,
    pub pierce_time_s: f64,
    pub cut_time_s: f64,
    pub rapid_time_s: f64,
    pub total_time_s: f64,
    pub sheet_area_m2: f64,
    pub parts_net_area_m2: f64,
    pub utilisation_pct: f64,
    pub net_mass_kg: f64,
    pub scrap_mass_kg: f64,
    pub gas_flow_l_min: f64,
    pub gas_volume_l: f64,
    pub gas_volume_m3: f64,
    pub gas_cost: f64,
    pub energy_kwh: f64,
    pub energy_cost: f64,
    pub machine_cost: f64,
    pub pierce_cost: f64,
    pub material_cost: f64,
    pub total_cost: f64,
    pub rows: Vec<CostCardRow>,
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

fn layer_pierce_time_s(layer: &LayerParams) -> f64 {
    let proc_obj = layer.extra.get("process").and_then(Value::as_object);
    let get_num = |k: &str| -> Option<f64> {
        proc_obj
            .and_then(|m| m.get(k))
            .and_then(Value::as_f64)
            .or_else(|| layer.params.get(k).copied())
    };
    if let Some(manu) =
        get_num("GP.ManuType").or_else(|| layer.pierce.get("type").and_then(Value::as_f64))
    {
        let stages = pierce_stages(manu.round_ties_even() as i64);
        if stages == 0 {
            return 0.0;
        }
        let mut total_ms = 0.0;
        let mut any = false;
        for s in 0..stages {
            let key = format!("GP.DrillDelay{s}");
            if let Some(ms) = get_num(&key)
                && ms.is_finite()
                && ms > 0.0
            {
                total_ms += ms;
                any = true;
            }
        }
        if any {
            return total_ms / 1000.0;
        }
    }
    DEFAULT_PIERCE_TIME_S
}

struct LayerMeta {
    speed_mm_s: f64,
    power_pct: f64,
    power_w: f64,
    gas: String,
    pressure_bar: f64,
    nozzle: String,
    flow_l_min: Option<f64>,
    density_g_cm3: Option<f64>,
    thickness_mm: f64,
    pierce_time_s: f64,
}

fn extract_layer_meta(layer: Option<&LayerParams>, store: Option<&TechnologyStore>) -> LayerMeta {
    let Some(lp) = layer else {
        return LayerMeta {
            speed_mm_s: 100.0,
            power_pct: 100.0,
            power_w: 0.0,
            gas: "N2".to_string(),
            pressure_bar: 0.0,
            nozzle: String::new(),
            flow_l_min: None,
            density_g_cm3: None,
            thickness_mm: 0.0,
            pierce_time_s: DEFAULT_PIERCE_TIME_S,
        };
    };

    let ref_obj = lp.extra.get("technology").and_then(Value::as_object);
    let key_obj = ref_obj
        .and_then(|o| o.get("key"))
        .and_then(Value::as_object);
    let recipe_id = ref_obj
        .and_then(|o| o.get("id").or_else(|| o.get("recipe_id")))
        .and_then(|v| match v {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => n.as_i64().map(|i| i.to_string()),
            _ => None,
        });

    let stored_meta = recipe_id
        .as_deref()
        .and_then(|id| store?.metadata(id).ok().flatten());
    let material = key_obj
        .and_then(|k| k.get("material"))
        .and_then(Value::as_str)
        .or_else(|| lp.extra.get("material").and_then(Value::as_str))
        .unwrap_or("");
    let thickness_mm = key_obj
        .and_then(|k| k.get("thickness_mm"))
        .and_then(Value::as_f64)
        .or_else(|| lp.extra.get("thickness_mm").and_then(Value::as_f64))
        .unwrap_or(0.0);
    let nozzle = key_obj
        .and_then(|k| k.get("nozzle"))
        .and_then(Value::as_str)
        .or_else(|| lp.extra.get("nozzle").and_then(Value::as_str))
        .unwrap_or("")
        .to_string();
    let power_w = key_obj
        .and_then(|k| k.get("power_w"))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let gas = key_obj
        .and_then(|k| k.get("gas"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| gas_name_from_index(lp.gas).to_string());
    let density_g_cm3 = ref_obj
        .and_then(|o| o.get("density_g_cm3"))
        .and_then(Value::as_f64)
        .or_else(|| stored_meta.as_ref().and_then(|m| m.1))
        .or_else(|| material_density_g_cm3(material));
    let flow_l_min = ref_obj
        .and_then(|o| o.get("gas_flow_l_min"))
        .and_then(Value::as_f64)
        .or_else(|| stored_meta.as_ref().and_then(|m| m.2));

    LayerMeta {
        speed_mm_s: if lp.speed > 1e-6 { lp.speed } else { 100.0 },
        power_pct: lp.power_pct.clamp(0.0, 100.0),
        power_w,
        gas,
        pressure_bar: lp.gas_pressure.max(0.0),
        nozzle,
        flow_l_min,
        density_g_cm3,
        thickness_mm: thickness_mm.max(0.0),
        pierce_time_s: layer_pierce_time_s(lp),
    }
}

fn net_parts_area_mm2(contours: &[&Contour]) -> f64 {
    let n = contours.len();
    if n == 0 {
        return 0.0;
    }
    let areas: Vec<f64> = contours
        .iter()
        .map(|c| {
            if c.closed {
                signed_area(c, 0.25).abs()
            } else {
                0.0
            }
        })
        .collect();
    let bboxes: Vec<_> = contours.iter().map(|c| contour_bbox(c)).collect();
    let mut parent: Vec<Option<usize>> = vec![None; n];
    for i in 0..n {
        if !contours[i].closed || areas[i] <= 1e-9 {
            continue;
        }
        let mut best_area = f64::INFINITY;
        for j in 0..n {
            if i == j || !contours[j].closed || areas[j] <= areas[i] + 1e-9 {
                continue;
            }
            let bi = bboxes[i];
            let bj = bboxes[j];
            if bj.min_x() > bi.min_x() + 1e-6
                || bj.max_x() < bi.max_x() - 1e-6
                || bj.min_y() > bi.min_y() + 1e-6
                || bj.max_y() < bi.max_y() - 1e-6
            {
                continue;
            }
            if areas[j] < best_area && contour_contains_contour(contours[j], contours[i], 0.25) {
                best_area = areas[j];
                parent[i] = Some(j);
            }
        }
    }
    let mut terms = Vec::with_capacity(n);
    for i in 0..n {
        if !contours[i].closed || areas[i] <= 1e-9 {
            continue;
        }
        let mut depth = 0usize;
        let mut cur = parent[i];
        let mut guard = 0usize;
        while let Some(p) = cur {
            depth += 1;
            cur = parent[p];
            guard += 1;
            if guard > n {
                break;
            }
        }
        if (depth & 1) == 0 {
            terms.push(areas[i]);
        } else {
            terms.push(-areas[i]);
        }
    }
    py312_fsum(terms.into_iter()).max(0.0)
}

fn build_18_rows(s: &CostCardSummary) -> Vec<CostCardRow> {
    let cur = &s.currency;
    vec![
        CostCardRow {
            key: "length.cut".into(),
            label: "Cut length".into(),
            value: s.cut_length_m,
            unit: "m".into(),
            kind: "measured".into(),
        },
        CostCardRow {
            key: "length.travel".into(),
            label: "Rapid length".into(),
            value: s.rapid_length_m,
            unit: "m".into(),
            kind: "measured".into(),
        },
        CostCardRow {
            key: "count.pierces".into(),
            label: "Pierces".into(),
            value: s.pierce_count as f64,
            unit: "".into(),
            kind: "measured".into(),
        },
        CostCardRow {
            key: "time.pierce".into(),
            label: "Pierce time".into(),
            value: s.pierce_time_s,
            unit: "s".into(),
            kind: "estimate".into(),
        },
        CostCardRow {
            key: "time.cut".into(),
            label: "Cut time".into(),
            value: s.cut_time_s,
            unit: "s".into(),
            kind: "estimate".into(),
        },
        CostCardRow {
            key: "time.travel".into(),
            label: "Rapid time".into(),
            value: s.rapid_time_s,
            unit: "s".into(),
            kind: "estimate".into(),
        },
        CostCardRow {
            key: "time.total".into(),
            label: "Total time".into(),
            value: s.total_time_s,
            unit: "s".into(),
            kind: "estimate".into(),
        },
        CostCardRow {
            key: "area.sheet".into(),
            label: "Sheet area".into(),
            value: s.sheet_area_m2,
            unit: "m²".into(),
            kind: "measured".into(),
        },
        CostCardRow {
            key: "area.parts".into(),
            label: "Parts net area".into(),
            value: s.parts_net_area_m2,
            unit: "m²".into(),
            kind: "estimate".into(),
        },
        CostCardRow {
            key: "utilisation".into(),
            label: "Utilisation".into(),
            value: s.utilisation_pct,
            unit: "%".into(),
            kind: "estimate".into(),
        },
        CostCardRow {
            key: "mass.net".into(),
            label: "Net mass".into(),
            value: s.net_mass_kg,
            unit: "kg".into(),
            kind: "estimate".into(),
        },
        CostCardRow {
            key: "mass.scrap".into(),
            label: "Scrap mass".into(),
            value: s.scrap_mass_kg,
            unit: "kg".into(),
            kind: "estimate".into(),
        },
        CostCardRow {
            key: "gas.flow".into(),
            label: "Gas flow".into(),
            value: s.gas_flow_l_min,
            unit: "L/min".into(),
            kind: "estimate".into(),
        },
        CostCardRow {
            key: "gas.volume".into(),
            label: "Gas volume".into(),
            value: s.gas_volume_m3,
            unit: "m³".into(),
            kind: "estimate".into(),
        },
        CostCardRow {
            key: "energy.total".into(),
            label: "Energy".into(),
            value: s.energy_kwh,
            unit: "kWh".into(),
            kind: "estimate".into(),
        },
        CostCardRow {
            key: "cost.machine".into(),
            label: "Machine cost".into(),
            value: s.machine_cost,
            unit: cur.clone(),
            kind: "estimate".into(),
        },
        CostCardRow {
            key: "cost.gas_energy_pierce".into(),
            label: "Gas / Energy / Pierce".into(),
            value: py312_fsum([s.gas_cost, s.energy_cost, s.pierce_cost].into_iter()),
            unit: cur.clone(),
            kind: "estimate".into(),
        },
        CostCardRow {
            key: "cost.total".into(),
            label: "Total cost".into(),
            value: s.total_cost,
            unit: cur.clone(),
            kind: "estimate".into(),
        },
    ]
}

/// Compute the full dynamic 18-row [`CostCardSummary`] for `doc`.
/// On an empty `Document`, every quantity and cost is strictly `0.0`.
pub fn compute_document_cost_card(
    doc: &Document,
    store: Option<&TechnologyStore>,
    rates: &CostRates,
) -> CostCardSummary {
    let mut contours: Vec<(i32, &Contour)> = Vec::new();
    for part in &doc.parts {
        for c in &part.contours {
            if !c.segments.is_empty() {
                let layer_idx = c
                    .craft
                    .as_ref()
                    .map(|cr| cr.layer)
                    .or(part.layer)
                    .unwrap_or(part.craft.layer);
                contours.push((layer_idx, c));
            }
        }
    }

    if contours.is_empty() {
        let mut empty = CostCardSummary {
            currency: rates.currency.clone(),
            ..Default::default()
        };
        empty.rows = build_18_rows(&empty);
        return empty;
    }

    let mut cut_lens = Vec::with_capacity(contours.len());
    let mut rapid_lens = Vec::with_capacity(contours.len());
    let mut cut_times = Vec::with_capacity(contours.len());
    let mut pierce_times = Vec::with_capacity(contours.len());
    let mut gas_vols_l = Vec::with_capacity(contours.len());
    let mut energy_terms_kwh = Vec::with_capacity(contours.len());
    let mut weighted_flow_num = 0.0_f64;
    let mut weighted_flow_den = 0.0_f64;
    let mut density_g_cm3 = 0.0_f64;
    let mut thickness_mm = 0.0_f64;
    let mut prev_end = Point::new(0.0, 0.0);

    let mut layer_meta_cache: BTreeMap<i32, LayerMeta> = BTreeMap::new();
    for &(layer_idx, c) in &contours {
        let meta = layer_meta_cache
            .entry(layer_idx)
            .or_insert_with(|| extract_layer_meta(doc.layers.get(&layer_idx), store));
        if density_g_cm3 <= 0.0
            && let Some(d) = meta.density_g_cm3
        {
            density_g_cm3 = d;
        }
        if thickness_mm <= 0.0 && meta.thickness_mm > 0.0 {
            thickness_mm = meta.thickness_mm;
        }

        let start = c.segments[0].start();
        let end = c.segments[c.segments.len() - 1].end();
        let len_mm = c.length().max(0.0);
        let rapid_mm = prev_end.dist_to(start);
        prev_end = if c.closed { start } else { end };

        let cut_s = len_mm / meta.speed_mm_s;
        let p_s = meta.pierce_time_s;
        let gas_s = cut_s + p_s;
        let flow = if let Some(explicit) = meta.flow_l_min {
            explicit.max(0.0)
        } else if let Some(d_mm) = nozzle_diameter_mm(&meta.nozzle)
            && meta.pressure_bar > 0.0
        {
            orifice_flow_l_min(meta.pressure_bar, d_mm, &meta.gas, DEFAULT_NOZZLE_CD)
        } else {
            rates.gas_flow_l_min.max(0.0)
        };
        weighted_flow_num += flow * gas_s;
        weighted_flow_den += gas_s;

        let rated_kw = if rates.laser_power_kw > 0.0 {
            rates.laser_power_kw
        } else {
            meta.power_w / 1000.0
        };
        let laser_elec_kw = rated_kw * (meta.power_pct / 100.0) / DEFAULT_WALL_PLUG_EFF;
        let energy_kwh = laser_elec_kw * cut_s / 3600.0;

        cut_lens.push(len_mm);
        rapid_lens.push(rapid_mm);
        cut_times.push(cut_s);
        pierce_times.push(p_s);
        gas_vols_l.push(flow * gas_s / 60.0);
        energy_terms_kwh.push(energy_kwh);
    }

    if thickness_mm <= 0.0 {
        thickness_mm = doc
            .extra
            .get("thickness_mm")
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .max(0.0);
    }
    if density_g_cm3 <= 0.0 {
        density_g_cm3 = doc
            .extra
            .get("material")
            .and_then(Value::as_str)
            .and_then(material_density_g_cm3)
            .unwrap_or(0.0);
    }

    let cut_length_mm = py312_fsum(cut_lens.into_iter());
    let cut_length_m = cut_length_mm / 1000.0;
    let rapid_length_mm = py312_fsum(rapid_lens.into_iter());
    let rapid_length_m = rapid_length_mm / 1000.0;
    let pierce_count = contours.len() as u32;
    let cut_time_s = py312_fsum(cut_times.into_iter());
    let pierce_time_s = py312_fsum(pierce_times.into_iter());
    let rapid_time_s = rapid_length_mm / DEFAULT_RAPID_SPEED_MM_S;
    let total_time_s = py312_fsum([cut_time_s, pierce_time_s, rapid_time_s].into_iter());

    let sheet_w = doc
        .extra
        .get("sheet_width_mm")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0);
    let sheet_h = doc
        .extra
        .get("sheet_height_mm")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0);
    let sheet_area_mm2 = match (sheet_w, sheet_h) {
        (Some(w), Some(h)) => w * h,
        _ => {
            let bb = doc.bbox();
            bb.width().max(0.0) * bb.height().max(0.0)
        }
    };
    let sheet_area_m2 = sheet_area_mm2 / 1_000_000.0;

    let contour_refs: Vec<&Contour> = contours.iter().map(|(_, c)| *c).collect();
    let parts_net_area_mm2 = net_parts_area_mm2(&contour_refs);
    let parts_net_area_m2 = parts_net_area_mm2 / 1_000_000.0;
    let utilisation_pct = if sheet_area_m2 > 0.0 {
        (parts_net_area_m2 / sheet_area_m2 * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };

    // Mass (kg) = area (m²) * thickness (mm) * density (g/cm³)
    let sheet_mass_kg = sheet_area_m2 * thickness_mm * density_g_cm3;
    let net_mass_kg = parts_net_area_m2 * thickness_mm * density_g_cm3;
    let scrap_mass_kg = (sheet_mass_kg - net_mass_kg).max(0.0);

    let gas_volume_l = py312_fsum(gas_vols_l.into_iter());
    let gas_volume_m3 = gas_volume_l / 1000.0;
    let gas_flow_l_min = if weighted_flow_den > 0.0 {
        weighted_flow_num / weighted_flow_den
    } else {
        0.0
    };
    let gas_cost = gas_volume_m3 * rates.gas_per_m3;
    let energy_kwh = py312_fsum(energy_terms_kwh.into_iter());
    let energy_cost = energy_kwh * rates.energy_per_kwh;
    let machine_cost = (total_time_s / 3600.0) * rates.machine_per_hour;
    let pierce_cost = pierce_count as f64 * rates.per_pierce;
    let material_cost = sheet_area_m2 * rates.material_per_m2;
    let total_cost = py312_fsum(
        [
            machine_cost,
            gas_cost,
            energy_cost,
            pierce_cost,
            material_cost,
        ]
        .into_iter(),
    );

    let mut summary = CostCardSummary {
        currency: rates.currency.clone(),
        cut_length_mm,
        cut_length_m,
        rapid_length_mm,
        rapid_length_m,
        pierce_count,
        pierce_time_s,
        cut_time_s,
        rapid_time_s,
        total_time_s,
        sheet_area_m2,
        parts_net_area_m2,
        utilisation_pct,
        net_mass_kg,
        scrap_mass_kg,
        gas_flow_l_min,
        gas_volume_l,
        gas_volume_m3,
        gas_cost,
        energy_kwh,
        energy_cost,
        machine_cost,
        pierce_cost,
        material_cost,
        total_cost,
        rows: Vec::new(),
    };
    summary.rows = build_18_rows(&summary);
    summary
}

#[cfg(test)]
mod tests {
    use super::*;
    use indexmap::IndexMap;
    use rslaser_model::{Craft, Line, Part, Segment};
    use serde_json::json;

    fn rect(x0: f64, y0: f64, w: f64, h: f64) -> Contour {
        let pts = [
            Point::new(x0, y0),
            Point::new(x0 + w, y0),
            Point::new(x0 + w, y0 + h),
            Point::new(x0, y0 + h),
        ];
        Contour::new(
            (0..4)
                .map(|i| Segment::Line(Line::new(pts[i], pts[(i + 1) % 4])))
                .collect(),
            true,
        )
    }

    #[test]
    fn empty_document_produces_zero_cost_card_with_18_rows() {
        let card = compute_document_cost_card(&Document::default(), None, &CostRates::default());
        assert_eq!(card.rows.len(), 18);
        assert_eq!(card.pierce_count, 0);
        assert_eq!(card.cut_length_mm, 0.0);
        assert_eq!(card.total_cost, 0.0);
    }

    #[test]
    fn orifice_flow_and_plate_cost_card_scale_with_speed_and_thickness() {
        assert!((nozzle_diameter_mm("1.5 single").unwrap() - 1.5).abs() < 1e-9);
        assert!(orifice_flow_l_min(12.0, 1.5, "N2", 0.8) > 100.0);

        let build = |speed: f64, thk: f64| {
            let mut lp = LayerParams::new(0);
            lp.speed = speed;
            lp.gas = 2;
            lp.gas_pressure = 12.0;
            lp.extra.insert(
                "technology".into(),
                json!({
                    "density_g_cm3": 7.93,
                    "key": { "material": "SS304", "thickness_mm": thk, "gas": "N2", "nozzle": "1.5 single", "power_w": 1500 }
                }),
            );
            let mut layers = IndexMap::new();
            layers.insert(0, lp);
            let mut part = Part::new(
                "plate",
                vec![
                    rect(0.0, 0.0, 1000.0, 500.0),
                    rect(100.0, 100.0, 50.0, 50.0),
                ],
                Craft::default(),
            );
            part.layer = Some(0);
            let doc = Document::new(vec![part], layers);
            compute_document_cost_card(&doc, None, &CostRates::default())
        };
        let slow = build(25.0, 2.0);
        let fast = build(100.0, 6.0);
        assert_eq!(slow.rows.len(), 18);
        assert_eq!(slow.pierce_count, 2);
        assert!(slow.cut_time_s > fast.cut_time_s);
        assert!(fast.net_mass_kg > slow.net_mass_kg);
    }

    #[test]
    fn cost_card_memoizes_layer_metadata_with_store() {
        let mut store = TechnologyStore::open_in_memory().unwrap();
        store.seed_examples().unwrap();
        let mut lp = LayerParams::new(0);
        store.apply_to_layer_by_id("1", &mut lp).unwrap();
        let mut layers = IndexMap::new();
        layers.insert(0, lp);
        let contours = vec![
            rect(0.0, 0.0, 100.0, 50.0),
            rect(150.0, 0.0, 40.0, 40.0),
            rect(250.0, 0.0, 40.0, 40.0),
        ];
        let mut part = Part::new("multi", contours, Craft::default());
        part.layer = Some(0);
        let doc = Document::new(vec![part], layers);
        let card = compute_document_cost_card(&doc, Some(&store), &CostRates::default());
        assert_eq!(card.pierce_count, 3);
        assert!(card.total_time_s > 0.0);
    }
}
