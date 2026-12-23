//! Process sequencing (`ProcessConfig`, `ProcessSequencer`) producing `ManuItem` streams,
//! multi-stage pierce logic, `UD_Up*`/`UD_Down*` slow start/end descriptors, and `SpeedCurve`
//! parsing matching `rslaser/nc/process.py`.

use crate::dynval::DynVal;
use rslaser_model::LayerParams;
use rslaser_parity_ports::manu::ManuProcessConfig;
use rslaser_parity_ports::sampling::SpeedCurve as SamplingSpeedCurve;
use rslaser_protocol::{
    ManuItem, SysSub,
    manu::{
        CLS_AFTER_GRADUAL, CLS_FINAL_LIFT, CLS_LIFT, CLS_MOTION, CLS_PIERCE_END, CLS_PIERCE_START,
        CLS_PRE_JUMP,
    },
    sys_cmd,
};
use serde::{Deserialize, Serialize};

pub type ProcessConfig = ManuProcessConfig;

/// Map `GP.ManuType` (`0..=7`) to its pierce stage count (`rslaser/nc/process.py::PIERCE_STAGES`).
#[inline]
pub fn pierce_stage_count(manu_type: i32) -> usize {
    match manu_type {
        2 => 1,
        3 => 2,
        4 => 3,
        6 => 4,
        7 => 5,
        _ => 0,
    }
}

/// Optional gas / follower / bolt-drill wiring matching Python `ProcessConfig`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GasConfig {
    /// 1-based DO ports for `[LowAir, LowO2, LowN2, HighAir, HighO2, HighN2]` (`0` = unconfigured).
    pub gas_valves: [i32; 6],
    /// 1-based DO ports for proportional valve switches `[Air, O2, N2]`.
    pub ratio_switch: [i32; 3],
    /// 1-based DA channels for proportional gas pressure `[Air, O2, N2]`.
    pub ratio_da: [i32; 3],
    /// Full-scale gas pressure (bar/MPa) for `[Air, O2, N2]`.
    pub max_pressure: [f64; 3],
    pub gas_delay_ms: i32,
    pub first_gas_delay_ms: i32,
    pub change_gas_delay_ms: i32,
    pub proportional_open_ms: i32,
    pub interp_cycle_us: i32,
}

impl Default for GasConfig {
    fn default() -> Self {
        Self {
            gas_valves: [0; 6],
            ratio_switch: [0; 3],
            ratio_da: [0; 3],
            max_pressure: [10.0, 10.0, 10.0],
            gas_delay_ms: 100,
            first_gas_delay_ms: 100,
            change_gas_delay_ms: 100,
            proportional_open_ms: 50,
            interp_cycle_us: 1000,
        }
    }
}

impl GasConfig {
    /// Gas pressure -> DA value (`ftol(10.0 * pressure / max_p * 1000.0)`).
    pub fn gas_da_value(&self, kind: i32, pressure: f64) -> i32 {
        if !(0..3).contains(&kind) {
            return 0;
        }
        let k = kind as usize;
        if !(0 < self.ratio_da[k] && self.ratio_da[k] < 3) {
            return 0;
        }
        let mx = if self.max_pressure[k] != 0.0 {
            self.max_pressure[k]
        } else {
            10.0
        };
        (10.0 * pressure / mx * 1000.0) as i32
    }
}

/// Mutable gas/laser/follower state across a sequence of cuts (`rslaser/nc/process.py::SeqState`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeqState {
    pub following: bool,
    pub follow_again: bool,
    pub first_gas: bool,
    pub gas: i32,
    pub gas_on: bool,
    pub freq: u16,
}

impl Default for SeqState {
    fn default() -> Self {
        Self {
            following: false,
            follow_again: false,
            first_gas: true,
            gas: -1,
            gas_on: false,
            freq: 0,
        }
    }
}

/// Parsed per-stage pierce parameters for stage `s` in `0..5`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PierceStageParams {
    pub index: usize,
    pub height_mm: f64,
    pub focus_mm: f64,
    pub peak_pct: i32,
    pub duty: u8,
    pub freq: u16,
    pub gas: i32,
    pub pressure: f64,
    pub time_ms: i32,
    pub gradual: bool,
    pub focus_gradual: bool,
    pub delay_on_ms: i32,
    pub delay_off_ms: i32,
    pub bolt: bool,
    pub bolt_duty: i32,
    pub bolt_freq: i32,
}

/// Slow start/end override descriptor (`GP.UD_Up*` / `GP.UD_Down*`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SlowSegment {
    pub length_mm: f64,
    pub speed_mm_s: f64,
    pub duty: i32,
    pub freq: i32,
    pub adv_enable: bool,
}

/// Segment of a value-vs-speed curve (`CADModule FUN_101049c0`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CurveSegment {
    pub a: f64,
    pub b: f64,
    pub y0: f64,
    pub slope: f64,
}

/// Value-vs-speed curve matching `rslaser/nc/process.py::SpeedCurve`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerSpeedCurve {
    pub base: i32,
    pub threshold: f64,
    pub segs: Vec<CurveSegment>,
    pub enabled: bool,
}

impl LayerSpeedCurve {
    pub fn new(cut_speed: f64, base: i32, nodes: &[(i32, i32)], enabled: bool) -> Self {
        let threshold = cut_speed - (0.02 * cut_speed).min(0.1);
        let mut pts: Vec<(i32, i32)> = nodes.to_vec();
        if pts.len() >= 3 {
            let mut i = pts.len() - 2;
            while i > 0 {
                let (x0, y0) = pts[i - 1];
                let (x1, y1) = pts[i];
                let (x2, y2) = pts[i + 1];
                let cross =
                    (x1 - x0) as i64 * (y2 - y1) as i64 - (y1 - y0) as i64 * (x2 - x1) as i64;
                if cross == 0 {
                    pts.remove(i);
                }
                i -= 1;
            }
        }
        let mut segs = Vec::with_capacity(pts.len().saturating_sub(1));
        for w in pts.windows(2) {
            let (x0, y0) = w[0];
            let (x1, y1) = w[1];
            let a = x0 as f64 * 0.01 * cut_speed;
            let b = x1 as f64 * 0.01 * cut_speed;
            let y0_val = y0 as f64 * 0.01 * base as f64;
            let slope = if b != a {
                ((y1 - y0) as f64 * 0.01 * base as f64) / (b - a)
            } else {
                0.0
            };
            segs.push(CurveSegment {
                a,
                b,
                y0: y0_val,
                slope,
            });
        }
        let active = enabled && !segs.is_empty();
        Self {
            base,
            threshold,
            segs,
            enabled: active,
        }
    }

    /// Evaluate using Python/x87 truncation order: `trunc((v - a) * slope + (y0 + 0.5))`.
    pub fn eval(&self, v: f64) -> i32 {
        if !self.enabled || self.segs.is_empty() || v > self.threshold {
            return self.base;
        }
        let mut seg = self.segs[0];
        for &s in &self.segs {
            if s.a < v && v <= s.b {
                seg = s;
                break;
            }
        }
        ((v - seg.a) * seg.slope + (seg.y0 + 0.5)) as i32
    }

    /// Convert into `rslaser_parity_ports::sampling::SpeedCurve` for `emit_samples`.
    pub fn to_sampling_curve(&self) -> Option<SamplingSpeedCurve> {
        if !self.enabled || self.segs.is_empty() {
            return None;
        }
        let mut speeds = Vec::with_capacity(self.segs.len() + 1);
        let mut values = Vec::with_capacity(self.segs.len() + 1);
        for (idx, seg) in self.segs.iter().enumerate() {
            if idx == 0 {
                speeds.push(seg.a);
                values.push(seg.y0);
            }
            let y1 = seg.y0 + (seg.b - seg.a) * seg.slope;
            speeds.push(seg.b);
            values.push(y1);
        }
        Some(SamplingSpeedCurve { speeds, values })
    }
}

/// Parse `GP.PWMCurveNodes` / `GP.FreqCurveNodes` into `(speed_pct, value_pct)` pairs.
/// Accepts strings (e.g. `"0,20;50,50;100,100"`) or JSON arrays of pairs / flat numbers.
pub fn parse_curve_nodes_str(s: &str) -> Vec<(i32, i32)> {
    let nums = extract_numbers(s);
    nums.chunks_exact(2)
        .map(|c| (c[0] as i32, c[1] as i32))
        .collect()
}

fn parse_curve_nodes_dyn(val: &DynVal) -> Vec<(i32, i32)> {
    match val {
        DynVal::Seq(arr) => {
            if arr.first().is_some_and(|v| v.as_seq().is_some()) {
                arr.iter()
                    .filter_map(|item| {
                        let pair = item.as_seq()?;
                        if pair.len() < 2 {
                            return None;
                        }
                        let a = pair[0].as_f64()? as i32;
                        let b = pair[1].as_f64()? as i32;
                        Some((a, b))
                    })
                    .collect()
            } else {
                let nums: Vec<i32> = arr
                    .iter()
                    .filter_map(|v| v.as_f64().map(|x| x as i32))
                    .collect();
                nums.chunks_exact(2).map(|c| (c[0], c[1])).collect()
            }
        }
        DynVal::Str(s) => parse_curve_nodes_str(s),
        _ => Vec::new(),
    }
}

/// Parse `GP.PWMCurveNodes` / `GP.FreqCurveNodes` from any serializable value (string or array).
pub fn parse_curve_nodes<T: Serialize>(val: &T) -> Vec<(i32, i32)> {
    DynVal::from_serialize(val)
        .map(|d| parse_curve_nodes_dyn(&d))
        .unwrap_or_default()
}

fn extract_numbers(s: &str) -> Vec<f64> {
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        let starts_num =
            b.is_ascii_digit() || (b == b'-' && bytes.get(i + 1).is_some_and(u8::is_ascii_digit));
        if !starts_num {
            i += 1;
            continue;
        }
        let start = i;
        if b == b'-' {
            i += 1;
        }
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if bytes.get(i) == Some(&b'.') && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
        }
        if let Ok(v) = s[start..i].parse::<f64>() {
            out.push(v);
        }
    }
    out
}

fn gp_val(lp: &LayerParams, key: &str) -> Option<DynVal> {
    let full = if key.starts_with("GP.") {
        key.to_string()
    } else {
        format!("GP.{key}")
    };
    for sub in ["process", "values"] {
        if let Some(obj) = lp.extra.get(sub).and_then(DynVal::from_serialize) {
            if let Some(v) = obj.get(&full) {
                return Some(v.clone());
            }
            if let Some(short) = full.strip_prefix("GP.")
                && let Some(v) = obj.get(short)
            {
                return Some(v.clone());
            }
        }
    }
    None
}

fn gp_f64(lp: &LayerParams, key: &str, default: f64) -> f64 {
    gp_val(lp, key).and_then(|v| v.as_f64()).unwrap_or(default)
}

fn gp_i32(lp: &LayerParams, key: &str, default: i32) -> i32 {
    gp_val(lp, key)
        .and_then(|v| v.as_f64())
        .map(|v| v as i32)
        .unwrap_or(default)
}

fn gp_bool(lp: &LayerParams, key: &str, default: bool) -> bool {
    gp_val(lp, key).and_then(|v| v.as_bool()).unwrap_or(default)
}

fn gp_f64_any(lp: &LayerParams, keys: &[String], default: f64) -> f64 {
    for k in keys {
        if let Some(v) = gp_val(lp, k).and_then(|v| v.as_f64()) {
            return v;
        }
    }
    default
}

fn stage_override_f64(lp: &LayerParams, stage: usize, keys: &[&str]) -> Option<f64> {
    let val = lp.pierce.get("stages").and_then(DynVal::from_serialize)?;
    let arr = val.as_seq()?;
    let obj = arr.get(stage)?;
    for k in keys {
        if let Some(v) = obj.get(k).and_then(DynVal::as_f64) {
            return Some(v);
        }
    }
    None
}

fn stage_override_bool(lp: &LayerParams, stage: usize, keys: &[&str]) -> Option<bool> {
    let val = lp.pierce.get("stages").and_then(DynVal::from_serialize)?;
    let arr = val.as_seq()?;
    let obj = arr.get(stage)?;
    for k in keys {
        if let Some(v) = obj.get(k).and_then(DynVal::as_bool) {
            return Some(v);
        }
    }
    None
}

/// Resolve `GP.ManuType` from `layer.pierce["type"]`, `layer.pierce["stages"]`, or `GP.ManuType`.
pub fn manu_type_from_layer(lp: &LayerParams) -> i32 {
    if let Some(t) = lp
        .pierce
        .get("type")
        .and_then(DynVal::from_serialize)
        .and_then(|v| v.as_f64())
    {
        return t as i32;
    }
    if let Some(val) = lp.pierce.get("stages").and_then(DynVal::from_serialize)
        && let Some(arr) = val.as_seq()
        && !arr.is_empty()
    {
        return match arr.len().min(5) {
            1 => 2,
            2 => 3,
            3 => 4,
            4 => 6,
            5 => 7,
            _ => 0,
        };
    }
    gp_i32(lp, "GP.ManuType", 0)
}

/// Read parameters for pierce stage `s` (`0..5`), supporting canonical `GP.Drill*` keys,
/// legacy aliases (`DrillTime`, `DrillDuty`, `DrillFocus`), and `layer.pierce["stages"][s]`.
pub fn stage_params(lp: &LayerParams, s: usize) -> PierceStageParams {
    let height_mm = stage_override_f64(lp, s, &["height", "DrillHeight"])
        .unwrap_or_else(|| gp_f64(lp, &format!("GP.DrillHeight{s}"), 5.0));
    let focus_mm = stage_override_f64(lp, s, &["focus", "DrillFocusPos", "DrillFocus"])
        .unwrap_or_else(|| {
            gp_f64_any(
                lp,
                &[format!("GP.DrillFocusPos{s}"), format!("GP.DrillFocus{s}")],
                0.0,
            )
        });
    let peak_pct = stage_override_f64(lp, s, &["peak", "DrillPeakCurrent"])
        .map(|v| v as i32)
        .unwrap_or_else(|| gp_i32(lp, &format!("GP.DrillPeakCurrent{s}"), 100));
    let duty_raw =
        stage_override_f64(lp, s, &["duty", "DrillPower", "DrillDuty"]).unwrap_or_else(|| {
            gp_f64_any(
                lp,
                &[format!("GP.DrillPower{s}"), format!("GP.DrillDuty{s}")],
                50.0,
            )
        });
    let freq_raw = stage_override_f64(lp, s, &["freq", "DrillFreq"])
        .unwrap_or_else(|| gp_f64(lp, &format!("GP.DrillFreq{s}"), 500.0));
    let gas = stage_override_f64(lp, s, &["gas", "DrillGasType"])
        .map(|v| v as i32)
        .unwrap_or_else(|| gp_i32(lp, &format!("GP.DrillGasType{s}"), 0));
    let pressure = stage_override_f64(lp, s, &["pressure", "DrillGasPressure"])
        .unwrap_or_else(|| gp_f64(lp, &format!("GP.DrillGasPressure{s}"), 5.0));
    let time_ms = if let Some(ts) = stage_override_f64(lp, s, &["time_s"]) {
        (ts * 1000.0).round_ties_even() as i32
    } else if let Some(tm) = stage_override_f64(lp, s, &["time_ms", "DrillDelay", "DrillTime"]) {
        tm as i32
    } else {
        gp_f64_any(
            lp,
            &[format!("GP.DrillDelay{s}"), format!("GP.DrillTime{s}")],
            1000.0,
        ) as i32
    };
    let gradual = stage_override_bool(lp, s, &["gradual", "EnableGradualDrill"])
        .unwrap_or_else(|| gp_bool(lp, &format!("GP.EnableGradualDrill{s}"), false));
    let focus_gradual = stage_override_bool(lp, s, &["focus_gradual", "EnableFocusGradual"])
        .unwrap_or_else(|| gp_bool(lp, &format!("GP.EnableFocusGradual{s}"), false));
    let delay_on_ms = stage_override_f64(lp, s, &["delay_on_ms", "BeforeLaserOffDelay"])
        .map(|v| v as i32)
        .unwrap_or_else(|| gp_i32(lp, &format!("GP.BeforeLaserOffDelay{s}"), 0));
    let delay_off_ms = stage_override_f64(lp, s, &["delay_off_ms", "AfterLaserOffDelay"])
        .map(|v| v as i32)
        .unwrap_or_else(|| gp_i32(lp, &format!("GP.AfterLaserOffDelay{s}"), 0));
    let bolt = stage_override_bool(lp, s, &["bolt", "BoltDrill_Enable"])
        .unwrap_or_else(|| gp_bool(lp, &format!("GP.BoltDrill_Enable_{}", s + 1), false));
    let bolt_duty = stage_override_f64(lp, s, &["bolt_duty", "BoltDrill_Power"])
        .map(|v| v as i32)
        .unwrap_or_else(|| gp_i32(lp, &format!("GP.BoltDrill_Power_{}", s + 1), 10));
    let bolt_freq = stage_override_f64(lp, s, &["bolt_freq", "BoltDrill_Freq"])
        .map(|v| v as i32)
        .unwrap_or_else(|| gp_i32(lp, &format!("GP.BoltDrill_Freq_{}", s + 1), 1000));

    PierceStageParams {
        index: s,
        height_mm,
        focus_mm,
        peak_pct,
        duty: (duty_raw.round_ties_even() as i32).clamp(0, 255) as u8,
        freq: (freq_raw.round_ties_even() as i32).clamp(1, 65535) as u16,
        gas,
        pressure,
        time_ms: time_ms.max(0),
        gradual,
        focus_gradual,
        delay_on_ms: delay_on_ms.max(0),
        delay_off_ms: delay_off_ms.max(0),
        bolt,
        bolt_duty,
        bolt_freq,
    }
}

/// Extract `(duty_curve, freq_curve)` for `layer` matching `rslaser/nc/process.py::layer_curves`.
/// Curves are `None` when their corresponding enable flag is false or node list is empty.
pub fn layer_curves(lp: &LayerParams) -> (Option<LayerSpeedCurve>, Option<LayerSpeedCurve>) {
    let raw_speed = gp_f64(lp, "GP.CutSpeed", lp.speed);
    let cut_speed = if raw_speed > 0.0 {
        raw_speed
    } else if lp.speed > 0.0 {
        lp.speed
    } else {
        100.0
    };
    let duty_base = gp_f64(lp, "GP.CutPower", lp.duty_pct).round_ties_even() as i32;
    let freq_base = gp_f64(lp, "GP.CutFreq", lp.frequency_hz).round_ties_even() as i32;

    let duty_enabled = gp_bool(lp, "GP.PowerAdjustWithSpeed", false);
    let duty_curve = if duty_enabled {
        gp_val(lp, "GP.PWMCurveNodes")
            .map(|v| parse_curve_nodes_dyn(&v))
            .filter(|n| !n.is_empty())
            .map(|nodes| LayerSpeedCurve::new(cut_speed, duty_base, &nodes, true))
    } else {
        None
    };

    let freq_enabled = gp_bool(lp, "GP.FreqAdjustWithSpeed", false);
    let freq_curve = if freq_enabled {
        gp_val(lp, "GP.FreqCurveNodes")
            .map(|v| parse_curve_nodes_dyn(&v))
            .filter(|n| !n.is_empty())
            .map(|nodes| LayerSpeedCurve::new(cut_speed, freq_base, &nodes, true))
    } else {
        None
    };

    (duty_curve, freq_curve)
}

/// Extract `(slow_start, slow_end)` from `GP.UD_Up*` and `GP.UD_Down*` flags.
pub fn slow_start_end(lp: &LayerParams) -> (Option<SlowSegment>, Option<SlowSegment>) {
    let blk = |prefix: &str| {
        if !gp_bool(lp, &format!("GP.UD_{prefix}Enable"), false) {
            return None;
        }
        Some(SlowSegment {
            length_mm: gp_f64(lp, &format!("GP.UD_{prefix}Len"), 10.0),
            speed_mm_s: gp_f64(lp, &format!("GP.UD_{prefix}Speed"), 100.0),
            duty: gp_i32(lp, &format!("GP.UD_{prefix}Duty"), 10),
            freq: gp_i32(lp, &format!("GP.UD_{prefix}Freq"), 1000),
            adv_enable: gp_bool(lp, &format!("GP.UD_{prefix}AdvEnable"), false),
        })
    };
    (blk("Up"), blk("Down"))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProcessSequencer {
    pub cfg: ProcessConfig,
    pub dry_run: bool,
}

impl ProcessSequencer {
    pub fn new(cfg: ProcessConfig, dry_run: bool) -> Self {
        Self { cfg, dry_run }
    }

    /// Emit `gas_select` items (`FUN_004645d0`).
    pub fn gas_select(
        &self,
        gas_cfg: &GasConfig,
        st: &SeqState,
        gas: i32,
        pressure: f64,
    ) -> Vec<ManuItem> {
        let mut out = Vec::new();
        let cur = st.gas;
        if cur != -1 && cur != gas && (0..6).contains(&cur) {
            let cu = cur as usize;
            if gas_cfg.gas_valves[cu] > 0 {
                out.push(sys_cmd(SysSub::Do, gas_cfg.gas_valves[cu] - 1, 0, 0, 0));
            }
            let k = if cu > 2 { cu - 3 } else { cu };
            if k < 3 {
                if gas_cfg.ratio_switch[k] > 0 {
                    out.push(sys_cmd(SysSub::Do, gas_cfg.ratio_switch[k] - 1, 0, 0, 0));
                }
                if gas_cfg.ratio_da[k] > 0 {
                    out.push(sys_cmd(SysSub::Da, gas_cfg.ratio_da[k] - 1, 0, 0, 0));
                }
            }
        }
        if (0..6).contains(&gas) {
            let gu = gas as usize;
            if gas_cfg.gas_valves[gu] > 0 {
                out.push(sys_cmd(SysSub::Do, gas_cfg.gas_valves[gu] - 1, 1, 0, 0));
            }
            let k = if gu > 2 { gu - 3 } else { gu };
            if k < 3 {
                if gas_cfg.ratio_switch[k] > 0 {
                    out.push(sys_cmd(SysSub::Do, gas_cfg.ratio_switch[k] - 1, 1, 0, 0));
                }
                if gas_cfg.ratio_da[k] > 0 {
                    out.push(sys_cmd(
                        SysSub::Delay,
                        0,
                        gas_cfg.proportional_open_ms,
                        0,
                        0,
                    ));
                    out.push(sys_cmd(
                        SysSub::Da,
                        gas_cfg.ratio_da[k] - 1,
                        gas_cfg.gas_da_value(k as i32, pressure),
                        0,
                        0,
                    ));
                }
            }
        }
        out
    }

    /// Emit `gas_delay` (`FUN_004649c0`) and update `st`.
    pub fn gas_delay(
        &self,
        gas_cfg: &GasConfig,
        st: &mut SeqState,
        gas: i32,
        consumed_ms: i32,
    ) -> Vec<ManuItem> {
        let mut ms = 0;
        if st.first_gas {
            ms = gas_cfg.first_gas_delay_ms;
            st.first_gas = false;
        }
        if !st.gas_on {
            ms += gas_cfg.gas_delay_ms;
        }
        if st.gas != -1 && gas != st.gas {
            ms += gas_cfg.change_gas_delay_ms;
        }
        st.gas = gas;
        st.gas_on = true;
        vec![sys_cmd(SysSub::Delay, 0, (ms - consumed_ms).max(0), 0, 0)]
    }

    /// Emit `gas_off` (`FUN_004648d0`) and clear `st.gas_on`.
    pub fn gas_off(&self, gas_cfg: &GasConfig, st: &mut SeqState) -> Vec<ManuItem> {
        let mut out = Vec::new();
        let g = st.gas;
        if (0..6).contains(&g) && gas_cfg.gas_valves[g as usize] > 0 {
            out.push(sys_cmd(
                SysSub::Do,
                gas_cfg.gas_valves[g as usize] - 1,
                0,
                0,
                0,
            ));
        }
        if (0..3).contains(&g) && gas_cfg.ratio_da[g as usize] > 0 {
            out.push(sys_cmd(
                SysSub::Da,
                gas_cfg.ratio_da[g as usize] - 1,
                0,
                0,
                0,
            ));
        }
        st.gas_on = false;
        out
    }

    /// Emit `laser_on` (`FUN_00464ab0`).
    pub fn laser_on(&self, st: &mut SeqState, freq: u16, duty: u8, on: bool) -> Vec<ManuItem> {
        let mut out = Vec::new();
        if self.cfg.do_laser > 0 {
            out.push(sys_cmd(SysSub::Do, self.cfg.do_laser - 1, 1, 0, 0));
        }
        let f = if freq > 0 { freq } else { 1 };
        st.freq = f;
        out.push(sys_cmd(SysSub::Laser, 0, 0, if on { duty } else { 0 }, f));
        out
    }

    /// Emit `laser_off` (`FUN_00464c40`), keeping the last frequency in `st.freq`.
    pub fn laser_off(&self, st: &SeqState) -> Vec<ManuItem> {
        let mut out = Vec::new();
        if self.cfg.do_laser > 0 {
            out.push(sys_cmd(SysSub::Do, self.cfg.do_laser - 1, 0, 0, 0));
        }
        out.push(sys_cmd(SysSub::Laser, 0, 0, 0, st.freq));
        out
    }

    /// Emit a zero-delta motion delay (`FUN_00464d60` motion branch).
    pub fn motion_delay(&self, interp_cycle_us: i32, ms: i32) -> Vec<ManuItem> {
        let n = (1000 / interp_cycle_us.max(1)) * ms.max(0);
        vec![
            ManuItem {
                cls: CLS_MOTION,
                power: 0,
                ..ManuItem::default()
            };
            n.max(0) as usize
        ]
    }

    /// Emit bolt-drill ramp items (`FUN_00458650`).
    pub fn bolt_ramp(
        &self,
        interp_cycle_us: i32,
        ms: i32,
        stage: &PierceStageParams,
    ) -> Vec<ManuItem> {
        if !stage.bolt {
            return Vec::new();
        }
        let n = (1000 / interp_cycle_us.max(1)) * ms.max(0);
        if n <= 0 {
            return Vec::new();
        }
        let dd = (stage.bolt_duty - stage.duty as i32) as f64 / n as f64;
        let df = (stage.bolt_freq - stage.freq as i32) as f64 / n as f64;
        let mut out = Vec::with_capacity(n as usize);
        for k in 1..=n {
            let f = ((stage.freq as f64) + (k as f64) * df) as i32 as u16;
            let d = ((stage.duty as f64) + (k as f64) * dd) as i32 as u8;
            out.push(sys_cmd(SysSub::Laser, 0, 0, d, f));
        }
        out
    }

    /// Class `0x12` pre-jump item before a rapid leading into a cut.
    pub fn pre_jump(&self, next_layer: i32) -> Vec<ManuItem> {
        vec![ManuItem {
            cls: CLS_PRE_JUMP,
            value: next_layer,
            ..ManuItem::default()
        }]
    }

    /// Full Python-parity pierce sequence (`rslaser/nc/process.py::ProcessSequencer.pierce`)
    /// including gas select/delay/off, smooth pierce, descending stages `(0..n).rev()`,
    /// gradual follow vs dwell, and bolt-drill ramps.
    pub fn pierce_sequence(
        &self,
        layer: &LayerParams,
        gas_cfg: &GasConfig,
        st: &mut SeqState,
    ) -> Vec<ManuItem> {
        if !self.cfg.enabled || !self.cfg.has_follower() || self.dry_run {
            return Vec::new();
        }
        let idx = (layer.index & 0xF) as i32;
        let smooth = gp_bool(layer, "GP.EnableSmoothPierce", false);
        let manu_type = manu_type_from_layer(layer);
        if manu_type == 0 && !smooth {
            return Vec::new();
        }
        let mut out = Vec::new();
        if smooth {
            let cut_gas = gp_i32(layer, "GP.CutGasType", layer.gas);
            let cut_p = gp_f64(layer, "GP.CutAirPressure", layer.gas_pressure);
            out.extend(self.gas_select(gas_cfg, st, cut_gas, cut_p));
            out.extend(self.gas_delay(gas_cfg, st, cut_gas, 0));
            out.push(ManuItem {
                cls: CLS_PIERCE_START,
                value: idx | 0xE0,
                ..ManuItem::default()
            });
            let sf = gp_i32(layer, "GP.SmoothPierceDrillFreq", 500).clamp(1, 65535) as u16;
            let sd = gp_i32(layer, "GP.SmoothPierceDrillPower", 50).clamp(0, 255) as u8;
            out.extend(self.laser_on(st, sf, sd, true));
            if gp_i32(layer, "GP.SmoothPierceDrillTime_ms", 100) >= 1 {
                out.push(ManuItem {
                    cls: CLS_PIERCE_END,
                    value: idx | 0xE0,
                    ..ManuItem::default()
                });
            }
            return out;
        }
        let n = pierce_stage_count(manu_type);
        for s in (0..n).rev() {
            let sp = stage_params(layer, s);
            out.extend(self.gas_select(gas_cfg, st, sp.gas, sp.pressure));
            out.extend(self.gas_delay(gas_cfg, st, sp.gas, 0));
            let first = if s == n - 1 { 0x100 } else { 0 };
            out.push(ManuItem {
                cls: CLS_PIERCE_START,
                value: ((s as i32) << 4) | idx | first,
                ..ManuItem::default()
            });
            out.extend(self.laser_on(st, sp.freq, sp.duty, true));
            if sp.delay_on_ms > 0 {
                out.push(sys_cmd(SysSub::Delay, 0, sp.delay_on_ms, 0, 0));
            }
            let gradual = (sp.gradual || (sp.focus_gradual && (1..=6).contains(&self.cfg.af_type)))
                && sp.time_ms >= 1;
            if !gradual {
                if sp.bolt {
                    out.extend(self.motion_delay(gas_cfg.interp_cycle_us, sp.time_ms));
                } else {
                    out.push(sys_cmd(SysSub::Delay, 0, sp.time_ms, 0, 0));
                }
            } else {
                out.push(ManuItem {
                    cls: CLS_PIERCE_END,
                    value: ((s as i32) << 4) | idx,
                    ..ManuItem::default()
                });
            }
            if sp.bolt {
                out.extend(self.bolt_ramp(gas_cfg.interp_cycle_us, sp.time_ms, &sp));
                if gradual {
                    out.push(ManuItem {
                        cls: CLS_AFTER_GRADUAL,
                        value: idx,
                        ..ManuItem::default()
                    });
                }
            }
            out.extend(self.laser_off(st));
            if sp.delay_off_ms > 0 {
                out.push(sys_cmd(SysSub::Delay, 0, sp.delay_off_ms, 0, 0));
            }
            out.extend(self.gas_off(gas_cfg, st));
        }
        out
    }

    pub fn pierce_start(&self, layer: &LayerParams) -> Vec<ManuItem> {
        if !self.cfg.enabled || !self.cfg.has_follower() || self.dry_run {
            return Vec::new();
        }
        let mut out = Vec::new();
        let idx = (layer.index & 0xF) as i32;
        if gp_bool(layer, "GP.EnableSmoothPierce", false) {
            out.push(ManuItem {
                cls: CLS_PIERCE_START,
                value: idx | 0xE0,
                ..ManuItem::default()
            });
            if self.cfg.do_laser > 0 {
                out.push(sys_cmd(SysSub::Do, self.cfg.do_laser - 1, 1, 0, 0));
            }
            let freq = gp_i32(layer, "GP.SmoothPierceDrillFreq", 500).clamp(1, 65535) as u16;
            let duty = gp_i32(layer, "GP.SmoothPierceDrillPower", 50).clamp(0, 255) as u8;
            out.push(sys_cmd(SysSub::Laser, 0, 0, duty, freq));
            if gp_i32(layer, "GP.SmoothPierceDrillTime_ms", 100) >= 1 {
                out.push(ManuItem {
                    cls: CLS_PIERCE_END,
                    value: idx | 0xE0,
                    ..ManuItem::default()
                });
            }
            return out;
        }

        let n_stages = pierce_stage_count(manu_type_from_layer(layer));
        if n_stages > 0 {
            for s in (0..n_stages).rev() {
                let sp = stage_params(layer, s);
                let first = if s == n_stages - 1 { 0x100 } else { 0 };
                out.push(ManuItem {
                    cls: CLS_PIERCE_START,
                    value: ((s as i32) << 4) | idx | first,
                    ..ManuItem::default()
                });
                if self.cfg.do_laser > 0 {
                    out.push(sys_cmd(SysSub::Do, self.cfg.do_laser - 1, 1, 0, 0));
                }
                let last_freq = sp.freq.max(1);
                out.push(sys_cmd(SysSub::Laser, 0, 0, sp.duty, last_freq));
                if sp.delay_on_ms > 0 {
                    out.push(sys_cmd(SysSub::Delay, 0, sp.delay_on_ms, 0, 0));
                }
                let gradual = (sp.gradual
                    || (sp.focus_gradual && (1..=6).contains(&self.cfg.af_type)))
                    && sp.time_ms >= 1;
                if sp.time_ms > 0 {
                    out.push(sys_cmd(SysSub::Delay, 0, sp.time_ms, 0, 0));
                }
                out.push(ManuItem {
                    cls: CLS_PIERCE_END,
                    value: ((s as i32) << 4) | idx,
                    ..ManuItem::default()
                });
                if sp.bolt {
                    out.extend(self.bolt_ramp(1000, sp.time_ms, &sp));
                    if gradual {
                        out.push(ManuItem {
                            cls: CLS_AFTER_GRADUAL,
                            value: idx,
                            ..ManuItem::default()
                        });
                    }
                }
                if self.cfg.do_laser > 0 {
                    out.push(sys_cmd(SysSub::Do, self.cfg.do_laser - 1, 0, 0, 0));
                }
                out.push(sys_cmd(SysSub::Laser, 0, 0, 0, last_freq));
                if sp.delay_off_ms > 0 {
                    out.push(sys_cmd(SysSub::Delay, 0, sp.delay_off_ms, 0, 0));
                }
            }
            return out;
        }

        // Legacy single-stage fallback (ManuType 0/1/5).
        out.push(ManuItem {
            cls: CLS_PIERCE_START,
            value: idx | 0x100,
            ..ManuItem::default()
        });
        let freq = (layer.frequency_hz.round_ties_even() as i32).clamp(1, 65535) as u16;
        let duty = (layer.duty_pct.round_ties_even() as i32).clamp(0, 100) as u8;
        if self.cfg.do_laser > 0 {
            out.push(sys_cmd(SysSub::Do, self.cfg.do_laser - 1, 1, 0, 0));
        }
        out.push(sys_cmd(SysSub::Laser, 0, 0, duty, freq));
        let delay_ms = layer
            .pierce
            .get("time_s")
            .and_then(|v| v.as_f64())
            .map(|s| (s * 1000.0).round_ties_even() as i32)
            .unwrap_or(0)
            .max(0);
        if delay_ms > 0 {
            out.push(sys_cmd(SysSub::Delay, 0, delay_ms, 0, 0));
        }
        out
    }

    pub fn pierce_end(&self, layer: &LayerParams) -> Vec<ManuItem> {
        if !self.cfg.enabled || !self.cfg.has_follower() || self.dry_run {
            return Vec::new();
        }
        let mut out = Vec::new();
        let idx = (layer.index & 0xF) as i32;
        out.push(ManuItem {
            cls: CLS_PIERCE_END,
            value: idx,
            ..ManuItem::default()
        });
        if self.cfg.do_laser > 0 {
            out.push(sys_cmd(SysSub::Do, self.cfg.do_laser - 1, 0, 0, 0));
        }
        let freq = (layer.frequency_hz.round_ties_even() as i32).clamp(1, 65535) as u16;
        out.push(sys_cmd(SysSub::Laser, 0, 0, 0, freq));
        out
    }

    pub fn lift(&self, height_mm: f64) -> Vec<ManuItem> {
        if !self.cfg.enabled || !self.cfg.has_follower() {
            return Vec::new();
        }
        let cls = if height_mm <= 0.0 {
            CLS_FINAL_LIFT
        } else {
            CLS_LIFT
        };
        let units = (height_mm * 1000.0).round_ties_even() as i32;
        vec![ManuItem {
            cls,
            a: units,
            ..ManuItem::default()
        }]
    }
}
