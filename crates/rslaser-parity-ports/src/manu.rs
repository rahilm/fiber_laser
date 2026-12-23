//! `NCModule FUN_10043c20`: `ManuItem` -> FIFO word encoder.
//!
//! Ported operation-for-operation from `rebuild/rslaser/parity_ports/ncmodule/manu.py`.

use crate::layer::{LayerView, gp_bool, gp_f64};
use indexmap::IndexMap;
use rslaser_model::LayerParams;
use rslaser_protocol::enums::{Op, WaitMode, ZfState};
use rslaser_protocol::frames as F;
use rslaser_protocol::manu::{
    CLS_ADV_FIX_HEIGHT, CLS_AFTER_GRADUAL, CLS_DWELL_3002, CLS_FINAL_LIFT, CLS_FIX_HEIGHT,
    CLS_FOLLOW, CLS_LIFT, CLS_MARKER, CLS_PEAK, CLS_PIERCE_END, CLS_PIERCE_START, CLS_PRE_JUMP,
    CLS_SYS, CLS_WAIT_ZF, ManuItem, STAGE_CLEAN, STAGE_SMOOTH, SUB_CRASH, SUB_DA, SUB_DELAY,
    SUB_DO, SUB_LASER_SYNC,
};
use serde::{Deserialize, Serialize};

const FOCUS_WAIT_ADD_MS: f64 = 50.0;
const AF5_AXIS: i32 = 0x10;
const DEFAULT_FOLLOW_TIMEOUT_MS: u32 = 20_000;
const DEFAULT_DRILL_TIMEOUT_MS: u32 = 20_000;
const DEFAULT_Z_PULSES_PER_MM: f64 = 1000.0;
const DEFAULT_DIRECT_DRILL_MAX_HEIGHT: f64 = 6.0;
const DEFAULT_AF_SPEED: f64 = 10.0;
const DEFAULT_AF_AXIS_ACC: u32 = 1000;
const DEFAULT_DA_MIN: u32 = 50;

/// Process configuration fields consumed by [`ManuEncoder`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ManuProcessConfig {
    pub enabled: bool,
    pub zf_type: i32,
    pub af_type: i32,
    pub af_axis: i32,
    pub zf_follow_speed: f64,
    pub zf_up_speed: f64,
    pub zf_dock_height: f64,
    pub crash_protect: bool,
    pub crash_up_height: f64,
    pub crash_min_height: i32,
    pub laser_type: i32,
    pub laser_control: i32,
    pub laser_da_port: i32,
    pub do_laser: i32,
}

impl Default for ManuProcessConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            zf_type: 0,
            af_type: 0,
            af_axis: 4,
            zf_follow_speed: 50.0,
            zf_up_speed: 100.0,
            zf_dock_height: 10.0,
            crash_protect: false,
            crash_up_height: 5.0,
            crash_min_height: 1,
            laser_type: 0,
            laser_control: 1,
            laser_da_port: 0,
            do_laser: 1,
        }
    }
}

impl ManuProcessConfig {
    pub fn has_follower(&self) -> bool {
        self.zf_type != 0
    }

    pub fn peak_da_value(&self, pct: i32) -> Option<u32> {
        if self.laser_control != 3 || self.laser_da_port < 1 {
            return None;
        }
        let mut v = pct as f64;
        if self.laser_type == 7 {
            v *= 0.95;
        }
        // Default laser_da_range = 0 (0-10V -> scale 1.0).
        let n = F::ftol(v * 100.0);
        let n_u = if n > 0 { n as u32 } else { 0 };
        if n_u > 0 && n_u < DEFAULT_DA_MIN {
            Some(DEFAULT_DA_MIN)
        } else {
            Some(n_u)
        }
    }
}

#[inline]
fn is_silent_class(cls: u8) -> bool {
    matches!(cls, 0x0C | 0x0D | 0x0F | 0x10)
}

#[inline]
fn is_zf_class(cls: u8) -> bool {
    matches!(
        cls,
        CLS_PIERCE_START
            | CLS_PIERCE_END
            | CLS_FOLLOW
            | CLS_LIFT
            | CLS_FINAL_LIFT
            | CLS_FIX_HEIGHT
            | CLS_PEAK
            | CLS_ADV_FIX_HEIGHT
    )
}

#[inline]
fn clamp_f64(v: f64, lo: f64, hi: f64) -> f64 {
    if v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
}

struct StageView {
    height: f64,
    focus: f64,
    focus_gradual: bool,
    focus_end: f64,
    peak: i32,
    time_ms: i32,
    bolt: bool,
}

fn layer_f(lp: Option<&LayerParams>, key: &str, default: f64) -> f64 {
    let Some(lp) = lp else {
        return default;
    };
    let full = if key.starts_with("GP.") {
        key
    } else {
        match key {
            "CutSpeed" => return lp.speed,
            "CutPower" => return lp.duty_pct,
            "CutFreq" => return lp.frequency_hz,
            "CutPeakCurrent" => return lp.power_pct,
            "CutGasType" => return lp.gas as f64,
            "CutAirPressure" => return lp.gas_pressure,
            "CutHeight" => return lp.cut_height,
            _ => key,
        }
    };
    gp_f64(lp, full, default)
}

fn layer_b(lp: Option<&LayerParams>, key: &str) -> bool {
    lp.is_some_and(|l| gp_bool(l, key, false))
}

fn layer_vib(lp: Option<&LayerParams>) -> (u8, u8) {
    let t = layer_f(lp, "ZFVibAbatType", 0.0) as i32;
    let thin = layer_f(lp, "ZFVibAbat_Level", 0.0) as u8;
    let thick = layer_f(lp, "ZFVibAbat_Level_Thick", 0.0) as u8;
    match t {
        0 => (0, 0),
        1 => (thin, 0),
        2 => (0, thick),
        _ => (thin, thick),
    }
}

fn layer_stage(lp: Option<&LayerParams>, s: u8) -> StageView {
    let si = s as usize;
    let mut st = StageView {
        height: layer_f(lp, &format!("DrillHeight{si}"), 5.0),
        focus: layer_f(lp, &format!("DrillFocusPos{si}"), 0.0),
        focus_gradual: layer_b(lp, &format!("EnableFocusGradual{si}")),
        focus_end: layer_f(lp, &format!("FocusGradualEndPos{si}"), 0.0),
        peak: layer_f(lp, &format!("DrillPeakCurrent{si}"), 100.0) as i32,
        time_ms: layer_f(lp, &format!("DrillDelay{si}"), 1000.0) as i32,
        bolt: layer_b(lp, &format!("BoltDrill_Enable_{}", si + 1)),
    };
    if let Some(lp) = lp {
        let lv = LayerView::from_layer(Some(lp), lp.index);
        if let Some(ov) = lv.stages.get(si) {
            st.height = ov.height;
            st.peak = ov.power_pct as i32;
            st.time_ms = ov.time_ms as i32;
        }
    }
    st
}

/// Port of `NCModule FUN_10043c20` (`ManuEncoder`).
#[derive(Debug, Clone)]
pub struct ManuEncoder {
    pub cfg: ManuProcessConfig,
    pub layers: IndexMap<i32, LayerParams>,
    pub dry_run: bool,
    pub prev_cls: i32,
    pub height: f64,
    pub focus: f64,
    pub peak: i32,
    pub process_ms: f64,
}

impl ManuEncoder {
    pub fn new(
        cfg: ManuProcessConfig,
        layers: IndexMap<i32, LayerParams>,
        dry_run: bool,
        focus_pos: f64,
    ) -> Self {
        Self {
            cfg,
            layers,
            dry_run,
            prev_cls: -1,
            height: 0.0,
            focus: focus_pos,
            peak: 0,
            process_ms: 0.0,
        }
    }

    fn has_follower(&self) -> bool {
        self.cfg.enabled && self.cfg.has_follower()
    }

    fn crash(&self, value: u32) -> Vec<Vec<u32>> {
        if self.cfg.crash_protect && self.has_follower() {
            vec![F::encode_crash_protect(value, self.cfg.crash_up_height)]
        } else {
            Vec::new()
        }
    }

    fn peak(&mut self, pct: i32) -> Vec<Vec<u32>> {
        if self.dry_run || self.peak == pct {
            return Vec::new();
        }
        let Some(v) = self.cfg.peak_da_value(pct) else {
            return Vec::new();
        };
        self.peak = pct;
        let ch = (self.cfg.laser_da_port - 1) as u32;
        vec![F::encode_da(ch, v)]
    }

    fn focus_axis(&self) -> u32 {
        if self.cfg.af_type == 5 {
            AF5_AXIS as u32
        } else {
            self.cfg.af_axis as u32
        }
    }

    fn focus_move(&mut self, speed: f64, pos: f64) -> (Vec<Vec<u32>>, i32) {
        if !matches!(self.cfg.af_type, 5 | 6) || pos == self.focus {
            return (Vec::new(), -1);
        }
        let speed = speed.max(1.0);
        let ppm = DEFAULT_Z_PULSES_PER_MM;
        let ms = F::ftol((pos - self.focus).abs() / speed * 1000.0 + FOCUS_WAIT_ADD_MS);
        self.focus = pos;
        (
            vec![F::encode_axis_move(
                self.focus_axis(),
                F::ftol(ppm * speed) as u32,
                DEFAULT_AF_AXIS_ACC,
                F::ftol(ppm * pos),
            )],
            ms,
        )
    }

    fn focus_wait(&self, ms: i32) -> Vec<Vec<u32>> {
        if ms < 0 || !matches!(self.cfg.af_type, 5 | 6) {
            return Vec::new();
        }
        vec![F::encode_wait(
            WaitMode::Axis as u32,
            0,
            self.focus_axis(),
            0,
            DEFAULT_FOLLOW_TIMEOUT_MS.wrapping_add(ms as u32),
        )]
    }

    fn zest(&mut self, dist_mm: f64, speed: f64) {
        if speed > 0.0 {
            self.process_ms += dist_mm.abs() / speed * 1000.0;
        }
    }

    fn step_item(item: &ManuItem) -> Vec<u32> {
        F::encode_step(item.a as i8, item.b as i8, item.freq, item.duty, item.power)
            .unwrap_or_else(|_| F::fifo_item(Op::Step as u16, &[0, 0]))
    }

    /// Encode one [`ManuItem`] into zero or more FIFO word packets.
    pub fn encode(&mut self, item: &ManuItem) -> Vec<Vec<u32>> {
        let mut out = Vec::new();
        let cls = item.cls;
        if cls > 0 && cls < 0x14 && cls != CLS_MARKER && self.prev_cls == 0 {
            out.push(F::encode_mark());
        }
        out.extend(self.encode_inner(item));
        self.prev_cls = cls as i32;
        out
    }

    fn encode_inner(&mut self, item: &ManuItem) -> Vec<Vec<u32>> {
        let zf = self.has_follower();
        let cls = item.cls;
        if cls == CLS_SYS {
            return match item.a {
                1 | 2 => vec![F::encode_laser(item.freq, item.duty, false)],
                SUB_DA => vec![F::encode_da(item.b as u32, item.value as u32)],
                SUB_DO => {
                    let w = F::encode_output(item.b as u8, item.value != 0);
                    if w.is_empty() { Vec::new() } else { vec![w] }
                }
                SUB_DELAY => {
                    if item.value > 0 {
                        self.process_ms += item.value as f64;
                        vec![F::wait_ms(item.value as u32, F::WAIT_DEFAULT_TIMEOUT_MS)]
                    } else {
                        Vec::new()
                    }
                }
                SUB_CRASH => self.crash(item.value as u32),
                SUB_LASER_SYNC => vec![F::encode_laser_sync(if item.b == 1 { 1000 } else { 0 })],
                _ => Vec::new(),
            };
        }
        if cls == CLS_DWELL_3002 {
            return vec![F::fifo_item(Op::Dwell3002 as u16, &[item.value as u32])];
        }
        if cls == CLS_MARKER {
            return vec![F::encode_mark()];
        }
        if is_silent_class(cls) {
            return Vec::new();
        }
        let lp = self.layers.get(&(item.layer() as i32)).cloned();
        let lpr = lp.as_ref();
        if cls == CLS_WAIT_ZF {
            return if item.a == 3 {
                let mut out = self.focus_wait(10_000);
                out.push(F::encode_wait(
                    WaitMode::Zf as u32,
                    0,
                    0,
                    item.b as u32,
                    DEFAULT_FOLLOW_TIMEOUT_MS,
                ));
                out
            } else {
                Vec::new()
            };
        }
        if cls == CLS_PRE_JUMP {
            if layer_b(lpr, "EnableSmoothPierce") {
                return self
                    .focus_move(
                        DEFAULT_AF_SPEED,
                        layer_f(lpr, "SmoothPierceDrillFocusPos", 0.0),
                    )
                    .0;
            }
            let n = LayerView::n_stages(lpr);
            if n > 0 {
                let st = layer_stage(lpr, (n - 1) as u8);
                return self.focus_move(DEFAULT_AF_SPEED, st.focus).0;
            }
            let mut out = self.peak(layer_f(lpr, "CutPeakCurrent", 100.0) as i32);
            out.extend(
                self.focus_move(DEFAULT_AF_SPEED, layer_f(lpr, "CutFocusPos", 0.0))
                    .0,
            );
            return out;
        }
        if cls == CLS_AFTER_GRADUAL {
            let mut out = Vec::new();
            if zf {
                out.push(F::wait_zf(ZfState::Arrived, DEFAULT_DRILL_TIMEOUT_MS));
            }
            out.extend(self.focus_wait(0));
            return out;
        }
        if !is_zf_class(cls) || !zf {
            return vec![Self::step_item(item)];
        }
        match cls {
            CLS_PIERCE_START => self.pierce_start(item, lpr),
            CLS_PIERCE_END => self.pierce_end(item, lpr),
            CLS_FOLLOW => {
                let mut out = self.crash(0);
                let (fi, ms) = self.focus_move(DEFAULT_AF_SPEED, layer_f(lpr, "CutFocusPos", 0.0));
                out.extend(fi);
                out.extend(self.peak(layer_f(lpr, "CutPeakCurrent", 100.0) as i32));
                let cut_h = layer_f(lpr, "CutHeight", 1.0);
                let h = cut_h.max(0.5);
                let (thin, thick) = layer_vib(lpr);
                out.push(F::encode_follow_on(
                    self.cfg.zf_follow_speed,
                    F::ftol(h * DEFAULT_Z_PULSES_PER_MM) as u32,
                    thin,
                    thick,
                ));
                out.push(F::wait_zf(ZfState::Following, DEFAULT_FOLLOW_TIMEOUT_MS));
                self.zest(self.cfg.zf_dock_height, self.cfg.zf_follow_speed);
                self.height = cut_h;
                out.extend(self.focus_wait(ms));
                out
            }
            CLS_LIFT => {
                let up_h = layer_f(lpr, "UpHeight", 20.0);
                let mut out = vec![
                    F::encode_z_rel(self.cfg.zf_follow_speed, -up_h),
                    F::wait_zf(ZfState::Arrived, DEFAULT_FOLLOW_TIMEOUT_MS),
                ];
                self.zest(up_h, self.cfg.zf_follow_speed);
                out.extend(self.crash(self.cfg.crash_min_height as u32));
                out
            }
            CLS_FINAL_LIFT => {
                self.zest(self.cfg.zf_dock_height, self.cfg.zf_up_speed);
                vec![
                    F::encode_z_rel(self.cfg.zf_up_speed, -self.cfg.zf_dock_height),
                    F::wait_zf(ZfState::Arrived, DEFAULT_FOLLOW_TIMEOUT_MS),
                ]
            }
            CLS_PEAK => self.peak(layer_f(lpr, "CutPeakCurrent", 100.0) as i32),
            CLS_FIX_HEIGHT => {
                let (fi, ms) = self.focus_move(DEFAULT_AF_SPEED, layer_f(lpr, "CutFocusPos", 0.0));
                let mut out = fi;
                out.extend(self.peak(layer_f(lpr, "CutPeakCurrent", 100.0) as i32));
                out.push(F::fifo_item(
                    Op::FollowOn as u16,
                    &[F::ftol(self.cfg.zf_follow_speed * 10.0) as u32, 1000],
                ));
                out.push(F::wait_zf(ZfState::Following, DEFAULT_FOLLOW_TIMEOUT_MS));
                let cut_h = layer_f(lpr, "CutHeight", 1.0);
                out.push(F::encode_z_rel(self.cfg.zf_follow_speed, -cut_h - 1.0));
                out.push(F::wait_zf(ZfState::Arrived, DEFAULT_FOLLOW_TIMEOUT_MS));
                out.extend(self.focus_wait(ms));
                out
            }
            CLS_ADV_FIX_HEIGHT => {
                let (fi, ms) = self.focus_move(DEFAULT_AF_SPEED, layer_f(lpr, "CutFocusPos", 0.0));
                let mut out = fi;
                out.extend(self.peak(layer_f(lpr, "CutPeakCurrent", 100.0) as i32));
                let pos = layer_f(lpr, "AdvFixHeightCutPos", 20.0);
                out.push(F::encode_z_abs(self.cfg.zf_follow_speed, pos));
                out.push(F::wait_zf(ZfState::Arrived, DEFAULT_FOLLOW_TIMEOUT_MS));
                out.extend(self.focus_wait(ms));
                out
            }
            _ => Vec::new(),
        }
    }

    fn pierce_start(&mut self, item: &ManuItem, lp: Option<&LayerParams>) -> Vec<Vec<u32>> {
        let mut out = self.crash(0);
        let (thin, thick) = layer_vib(lp);
        if item.stage() == STAGE_SMOOTH {
            let raw = layer_f(lp, "SmoothPierceDrillHeight", 5.0);
            let h = if raw > 10.0 { 1.0 } else { raw };
            out.push(F::encode_follow_to(
                self.cfg.zf_follow_speed,
                h,
                self.cfg.zf_up_speed,
                raw - h,
                thin,
                thick,
            ));
            out.push(F::wait_zf(ZfState::FollowToDone, DEFAULT_DRILL_TIMEOUT_MS));
            self.zest(self.cfg.zf_dock_height, self.cfg.zf_follow_speed);
            self.height = raw;
            return out;
        }
        let st = layer_stage(lp, item.stage());
        out.extend(self.peak(st.peak));
        let (fi, ms) = self.focus_move(DEFAULT_AF_SPEED, st.focus);
        out.extend(fi);
        if item.first() == 1 {
            let h = if st.height > DEFAULT_DIRECT_DRILL_MAX_HEIGHT {
                1.0
            } else {
                st.height
            };
            out.push(F::encode_follow_to(
                self.cfg.zf_follow_speed,
                h,
                self.cfg.zf_up_speed,
                st.height - h,
                thin,
                thick,
            ));
            out.push(F::wait_zf(ZfState::FollowToDone, DEFAULT_DRILL_TIMEOUT_MS));
            self.zest(self.cfg.zf_dock_height, self.cfg.zf_follow_speed);
        } else {
            out.push(F::encode_z_rel(
                self.cfg.zf_up_speed,
                -(st.height - self.height),
            ));
            out.push(F::wait_zf(ZfState::Arrived, DEFAULT_DRILL_TIMEOUT_MS));
            self.zest(st.height - self.height, self.cfg.zf_up_speed);
        }
        out.extend(self.focus_wait(ms));
        self.height = st.height;
        out
    }

    fn pierce_end(&mut self, item: &ManuItem, lp: Option<&LayerParams>) -> Vec<Vec<u32>> {
        let s = item.stage();
        if s == STAGE_CLEAN {
            return Vec::new();
        }
        let mut out = Vec::new();
        if s == STAGE_SMOOTH {
            out.extend(self.peak(layer_f(lp, "SmoothPierceDrillPeakCurrent", 100.0) as i32));
            let t = layer_f(lp, "SmoothPierceDrillTime_ms", 100.0) as i32;
            let ts = t.max(1) as f64 * 0.001;
            let fpos = layer_f(lp, "SmoothPierceDrillFocusPos", 0.0);
            let cpos = layer_f(lp, "CutFocusPos", 0.0);
            let (fi, ms) = self.focus_move(clamp_f64((fpos - cpos).abs() / ts, 0.01, 30.0), cpos);
            out.extend(fi);
            let h0 = layer_f(lp, "SmoothPierceDrillHeight", 5.0);
            let h1 = layer_f(lp, "CutHeight", 1.0);
            let delta = h0 - h1;
            let v = clamp_f64(delta.abs() / ts, 0.1, 200.0);
            out.push(F::encode_z_gradual(v, delta, h1));
            out.push(F::wait_zf(
                ZfState::Arrived,
                DEFAULT_DRILL_TIMEOUT_MS.wrapping_add(t as u32),
            ));
            self.height = h1;
            out.extend(self.focus_wait(ms));
            return out;
        }
        let st = layer_stage(lp, s);
        out.extend(self.peak(st.peak));
        let ts = st.time_ms.max(1) as f64 * 0.001;
        let (fi, ms) = if st.focus_gradual {
            self.focus_move(
                clamp_f64((st.focus_end - st.focus).abs() / ts, 0.01, 30.0),
                st.focus_end,
            )
        } else {
            self.focus_move(DEFAULT_AF_SPEED, st.focus)
        };
        out.extend(fi);
        let (nxt, last) = if s == 0 {
            (layer_f(lp, "CutHeight", 1.0), true)
        } else {
            (layer_stage(lp, s - 1).height, false)
        };
        let delta = st.height - nxt;
        let v = clamp_f64(delta.abs() / ts, 0.1, 200.0);
        if last {
            out.push(F::encode_z_gradual(v, delta, nxt));
        } else {
            out.push(F::encode_z_rel(v, delta));
        }
        if !st.bolt {
            out.push(F::wait_zf(
                ZfState::Arrived,
                DEFAULT_DRILL_TIMEOUT_MS.wrapping_add(st.time_ms as u32),
            ));
            out.extend(self.focus_wait(ms));
        }
        self.process_ms += st.time_ms as f64;
        self.height = nxt;
        out
    }
}
