//! `MainApp` per-period sample emitter and pulse quantizer (`FUN_00462630` / `FUN_00473bd0`).
//!
//! Ported operation-for-operation from `rebuild/rslaser/parity_ports/mainapp/sampling.py`.

use crate::cpython_math::py_vector_norm;
use rslaser_protocol::frames;
use serde::{Deserialize, Serialize};

/// Default `ManuItem +8` sample power field (`0xFFFF`).
pub const SAMPLE_POWER: u16 = 0xFFFF;
/// `DAT_0084cc18`: mm -> 0.1 um scaling prior to pulse conversion.
pub const PULSE_SCALE: f64 = 10_000.0;

/// Minimal machine pulse/step parameters required by [`Emitter`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MachineParams {
    pub pulses_per_mm_x: f64,
    pub pulses_per_mm_y: f64,
    pub max_step: i32,
    pub period_ms: f64,
}

impl Default for MachineParams {
    fn default() -> Self {
        Self {
            pulses_per_mm_x: 100.0,
            pulses_per_mm_y: 100.0,
            max_step: 127,
            period_ms: 1.0,
        }
    }
}

/// Piecewise speed -> duty/frequency curve used by [`emit_samples`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SpeedCurve {
    pub speeds: Vec<f64>,
    pub values: Vec<f64>,
}

impl SpeedCurve {
    pub fn eval(&self, speed: f64) -> f64 {
        let n = self.speeds.len().min(self.values.len());
        if n == 0 {
            return 0.0;
        }
        if n == 1 || speed <= self.speeds[0] {
            return self.values[0];
        }
        if speed >= self.speeds[n - 1] {
            return self.values[n - 1];
        }
        let pos = self.speeds[..n].partition_point(|&s| s <= speed);
        let i = pos.saturating_sub(1).min(n - 2);
        let ds = self.speeds[i + 1] - self.speeds[i];
        if ds <= 0.0 {
            return self.values[i];
        }
        let t = (speed - self.speeds[i]) / ds;
        self.values[i] + (self.values[i + 1] - self.values[i]) * t
    }
}

/// Input sample for [`emit_samples`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SampleInput {
    pub x: f64,
    pub y: f64,
    pub s: f64,
    pub speed: f64,
}

/// Pulse-quantizing step emitter (`FUN_00462630`, `FUN_00473bd0`).
#[derive(Debug, Clone, PartialEq)]
pub struct Emitter {
    pub machine: MachineParams,
    pub ppu: [f64; 2],
    pub pos: [f64; 2],
    pub cur: [i64; 2],
    pub start_pulses: [i64; 2],
    pub carry: [f64; 2],
    pub wire: Vec<Vec<u32>>,
    pub starts: Vec<usize>,
    pub dry_run: bool,
    pub laser: bool,
    pub power: u16,
    pub duty: i32,
    pub freq: i32,
    pub overspeed: usize,
    pub steps: usize,
    pub on_len: f64,
}

impl Emitter {
    pub fn new(machine: MachineParams, start: [f64; 2], dry_run: bool, carry: [f64; 2]) -> Self {
        let ppu = [
            machine.pulses_per_mm_x / PULSE_SCALE,
            machine.pulses_per_mm_y / PULSE_SCALE,
        ];
        let cur = [
            (start[0] * machine.pulses_per_mm_x).round_ties_even() as i64,
            (start[1] * machine.pulses_per_mm_y).round_ties_even() as i64,
        ];
        Self {
            machine,
            ppu,
            pos: start,
            cur,
            start_pulses: cur,
            carry,
            wire: Vec::new(),
            starts: Vec::new(),
            dry_run,
            laser: false,
            power: SAMPLE_POWER,
            duty: 100,
            freq: 5000,
            overspeed: 0,
            steps: 0,
            on_len: 0.0,
        }
    }

    fn emit_step(
        &mut self,
        dx: i64,
        dy: i64,
        laser: bool,
        duty: Option<i32>,
        freq: Option<i32>,
        power: Option<i32>,
    ) {
        let on = laser && !self.dry_run;
        let d = duty.unwrap_or(self.duty);
        // Dual freq rule: explicit freq clamped 0..=0xFFFF before 0 -> 5000;
        // emitter.freq is only bitmasked (f & 0xFFFF) via cast to u16.
        let f: u16 = match freq {
            Some(fv) => fv.clamp(0, 0xFFFF) as u16,
            None => (self.freq & 0xFFFF) as u16,
        };
        let pw: u16 = if on {
            power.unwrap_or(self.power as i32) as u16
        } else {
            0
        };
        let d_byte: u8 = if on { d.clamp(0, 255) as u8 } else { 0 };
        let dx = dx.clamp(-127, 127);
        let dy = dy.clamp(-127, 127);
        self.starts.push(self.wire.len());
        let item = frames::encode_step(dx as i8, dy as i8, f, d_byte, pw)
            .expect("step delta clamped to -127..=127");
        self.wire.push(item);
        self.steps += 1;
        self.cur[0] += dx;
        self.cur[1] += dy;
        if on && d > 0 {
            self.on_len += py_vector_norm(
                (dx as f64) / self.machine.pulses_per_mm_x,
                (dy as f64) / self.machine.pulses_per_mm_y,
            );
        }
    }

    /// Quantize a target position `(x, y)` in mm into `(dx, dy)` pulse deltas using carry.
    pub fn quantise(&mut self, x: f64, y: f64) -> (i64, i64) {
        let targets = [(x, self.pos[0]), (y, self.pos[1])];
        let mut out = [0i64; 2];
        for (k, (p, q)) in targets.into_iter().enumerate() {
            let v = (p * PULSE_SCALE - q * PULSE_SCALE) * self.ppu[k];
            let t = v + self.carry[k];
            let d = t as i64; // MSVC _ftol: truncate toward zero
            self.carry[k] = t - (d as f64);
            out[k] = d;
        }
        self.pos = [x, y];
        (out[0], out[1])
    }

    /// Emit one or more op-3000 step items to reach `(x, y)` mm (splitting deltas `> max_step`).
    pub fn to(
        &mut self,
        x: f64,
        y: f64,
        laser: bool,
        duty: Option<i32>,
        freq: Option<i32>,
        power: Option<i32>,
    ) {
        let (dx, dy) = self.quantise(x, y);
        let max_d = dx.abs().max(dy.abs());
        let max_step = self.machine.max_step.clamp(1, 127);
        let n = ((max_d as f64) / (max_step as f64)).ceil().max(1.0) as i64;
        self.overspeed += (n - 1) as usize;
        let mut px = 0i64;
        let mut py = 0i64;
        for k in 1..=n {
            let ex = ((dx * k) as f64 / (n as f64)).round_ties_even() as i64;
            let ey = ((dy * k) as f64 / (n as f64)).round_ties_even() as i64;
            self.emit_step(ex - px, ey - py, laser, duty, freq, power);
            px = ex;
            py = ey;
        }
    }

    /// Dwell for `seconds` issuing zero-delta step items.
    pub fn dwell(&mut self, seconds: f64, laser: bool) {
        let n = (seconds * 1000.0 / self.machine.period_ms).round_ties_even() as i64;
        for _ in 0..n {
            self.emit_step(0, 0, laser, None, None, None);
        }
    }
}

/// Inclusive micro-joint gap flags (`FUN_00469950`).
pub fn gap_flags(arc_lengths: &[f64], gaps: &[(f64, f64)]) -> Vec<bool> {
    let n = arc_lengths.len();
    let mut out = vec![false; n];
    if n == 0 {
        return out;
    }
    for &(a, b) in gaps {
        if b <= a {
            continue;
        }
        let ia = arc_lengths.partition_point(|&s| s < a);
        if ia >= n {
            continue;
        }
        let ib = arc_lengths.partition_point(|&s| s < b).min(n - 1);
        if ib < ia {
            continue;
        }
        for flag in &mut out[ia..=ib] {
            *flag = true;
        }
    }
    out
}

/// Derive per-sample speeds from arc lengths and servo period.
pub fn sample_speeds(arc_lengths: &[f64], period_ms: f64) -> Vec<f64> {
    let k = 1000.0 / period_ms;
    let n = arc_lengths.len();
    let mut sp = vec![0.0; n];
    for i in 1..n {
        sp[i] = (arc_lengths[i] - arc_lengths[i - 1]) * k;
    }
    if n > 1 {
        sp[0] = sp[1];
    }
    sp
}

/// Run the `FUN_00462630` sample loop into `emitter`.
pub fn emit_samples(
    emitter: &mut Emitter,
    samples: &[SampleInput],
    gaps: &[(f64, f64)],
    power_curve: Option<&SpeedCurve>,
    freq_curve: Option<&SpeedCurve>,
) {
    let n = samples.len();
    if n == 0 {
        return;
    }
    let ss: Vec<f64> = samples.iter().map(|s| s.s).collect();
    let gap = if gaps.is_empty() {
        vec![false; n]
    } else {
        gap_flags(&ss, gaps)
    };
    let sp = sample_speeds(&ss, emitter.machine.period_ms);
    for (i, sample) in samples.iter().enumerate() {
        let speed = if sp[i] > 0.0 { sp[i] } else { sample.speed };
        let duty = match power_curve {
            Some(c) => Some(c.eval(speed).round_ties_even() as i32),
            None => Some(emitter.duty),
        };
        let freq = match freq_curve {
            Some(c) => Some(c.eval(speed).round_ties_even() as i32),
            None => Some(emitter.freq & 0xFFFF),
        };
        let on = emitter.laser && !gap[i];
        emitter.to(sample.x, sample.y, on, duty, freq, None);
    }
}
