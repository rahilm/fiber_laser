//! Diagnostic step-program generators (ball-bar, laser interferometer, pitch
//! compensation table, burn-in, light test, and axis measurement).

use serde::{Deserialize, Serialize};
use std::f64::consts::PI;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ProgramError {
    #[error("invalid diagnostic program parameter: {0}")]
    InvalidParameter(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepProgramKind {
    BallBar,
    Interferometer,
    BurnIn,
    LightTest,
    Measure,
}

/// One deterministic step emitted by a diagnostic program generator.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgramStep {
    pub index: usize,
    pub label: String,
    pub x_mm: Option<f64>,
    pub y_mm: Option<f64>,
    pub z_mm: Option<f64>,
    pub feed_mm_s: Option<f64>,
    pub dwell_s: f64,
    pub laser_on: bool,
    pub duty_pct: f64,
    pub frequency_hz: f64,
    pub capture_sample: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StepProgram {
    pub kind: StepProgramKind,
    pub title: String,
    pub requires_laser_armed: bool,
    pub total_estimated_s: f64,
    pub steps: Vec<ProgramStep>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BallBarParams {
    pub center_x_mm: f64,
    pub center_y_mm: f64,
    pub radius_mm: f64,
    pub speed_mm_s: f64,
    pub loops: u32,
    pub bidirectional: bool,
    pub segments_per_loop: usize,
    pub dwell_s: f64,
}

impl Default for BallBarParams {
    fn default() -> Self {
        Self {
            center_x_mm: 500.0,
            center_y_mm: 500.0,
            radius_mm: 100.0,
            speed_mm_s: 50.0,
            loops: 1,
            bidirectional: true,
            segments_per_loop: 36,
            dwell_s: 0.5,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InterferometerParams {
    pub axis: String,
    pub start_mm: f64,
    pub end_mm: f64,
    pub step_mm: f64,
    pub speed_mm_s: f64,
    pub settle_s: f64,
    pub runs: u32,
    pub bidirectional: bool,
    pub overshoot_mm: f64,
}

impl Default for InterferometerParams {
    fn default() -> Self {
        Self {
            axis: "X".to_string(),
            start_mm: 0.0,
            end_mm: 1000.0,
            step_mm: 100.0,
            speed_mm_s: 100.0,
            settle_s: 2.0,
            runs: 1,
            bidirectional: true,
            overshoot_mm: 5.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PitchCompPoint {
    pub target_mm: f64,
    pub measured_mm: f64,
    pub error_mm: f64,
    pub correction_mm: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BurnInParams {
    pub origin_x_mm: f64,
    pub origin_y_mm: f64,
    pub width_mm: f64,
    pub height_mm: f64,
    pub speed_mm_s: f64,
    pub cycles: u32,
    pub dwell_s: f64,
}

impl Default for BurnInParams {
    fn default() -> Self {
        Self {
            origin_x_mm: 0.0,
            origin_y_mm: 0.0,
            width_mm: 800.0,
            height_mm: 600.0,
            speed_mm_s: 200.0,
            cycles: 5,
            dwell_s: 0.2,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LightTestParams {
    pub pulse_ms: f64,
    pub pulses: u32,
    pub duty_pct: f64,
    pub frequency_hz: f64,
    pub interval_ms: f64,
}

impl Default for LightTestParams {
    fn default() -> Self {
        Self {
            pulse_ms: 50.0,
            pulses: 3,
            duty_pct: 10.0,
            frequency_hz: 1000.0,
            interval_ms: 250.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MeasureParams {
    pub axis: String,
    pub start_mm: f64,
    pub distance_mm: f64,
    pub speed_mm_s: f64,
    pub repeats: u32,
    pub dwell_s: f64,
}

impl Default for MeasureParams {
    fn default() -> Self {
        Self {
            axis: "X".to_string(),
            start_mm: 0.0,
            distance_mm: 200.0,
            speed_mm_s: 50.0,
            repeats: 3,
            dwell_s: 0.5,
        }
    }
}

fn check_finite(name: &str, v: f64) -> Result<(), ProgramError> {
    if v.is_finite() {
        Ok(())
    } else {
        Err(ProgramError::InvalidParameter(format!(
            "{name} must be finite"
        )))
    }
}

fn normalize_axis(axis: &str) -> Result<String, ProgramError> {
    let norm = axis.trim().to_ascii_uppercase();
    match norm.as_str() {
        "X" | "Y" | "Y1" | "Y2" | "W" | "Z" => Ok(norm),
        _ => Err(ProgramError::InvalidParameter(format!(
            "unsupported axis '{axis}'"
        ))),
    }
}

fn axis_coords(axis: &str, pos: f64) -> (Option<f64>, Option<f64>, Option<f64>) {
    match axis {
        "X" => (Some(pos), None, None),
        "Z" => (None, None, Some(pos)),
        _ => (None, Some(pos), None),
    }
}

/// Neumaier compensated sum matching Python 3.12 `sum()`.
fn fsum(values: &[f64]) -> f64 {
    let mut s = 0.0_f64;
    let mut c = 0.0_f64;
    for &x in values {
        let t = s + x;
        if s.abs() >= x.abs() {
            c += (s - t) + x;
        } else {
            c += (x - t) + s;
        }
        s = t;
    }
    s + c
}

fn dist2(x0: f64, y0: f64, x1: f64, y1: f64) -> f64 {
    let dx = x1 - x0;
    let dy = y1 - y0;
    (dx * dx + dy * dy).sqrt()
}

fn move_step(
    index: usize,
    label: String,
    x_mm: Option<f64>,
    y_mm: Option<f64>,
    z_mm: Option<f64>,
    feed_mm_s: Option<f64>,
    dwell_s: f64,
    capture_sample: bool,
) -> ProgramStep {
    ProgramStep {
        index,
        label,
        x_mm,
        y_mm,
        z_mm,
        feed_mm_s,
        dwell_s,
        laser_on: false,
        duty_pct: 0.0,
        frequency_hz: 0.0,
        capture_sample,
    }
}

pub fn generate_ball_bar(params: &BallBarParams) -> Result<StepProgram, ProgramError> {
    check_finite("center_x_mm", params.center_x_mm)?;
    check_finite("center_y_mm", params.center_y_mm)?;
    check_finite("radius_mm", params.radius_mm)?;
    check_finite("speed_mm_s", params.speed_mm_s)?;
    check_finite("dwell_s", params.dwell_s)?;
    if params.radius_mm <= 0.0 {
        return Err(ProgramError::InvalidParameter(
            "radius_mm must be > 0".into(),
        ));
    }
    if params.speed_mm_s <= 0.0 {
        return Err(ProgramError::InvalidParameter(
            "speed_mm_s must be > 0".into(),
        ));
    }
    if params.loops == 0 {
        return Err(ProgramError::InvalidParameter("loops must be >= 1".into()));
    }
    if params.segments_per_loop < 4 {
        return Err(ProgramError::InvalidParameter(
            "segments_per_loop must be >= 4".into(),
        ));
    }
    if params.dwell_s < 0.0 {
        return Err(ProgramError::InvalidParameter(
            "dwell_s must be >= 0".into(),
        ));
    }

    let cx = params.center_x_mm;
    let cy = params.center_y_mm;
    let r = params.radius_mm;
    let segs = params.segments_per_loop;
    let speed = params.speed_mm_s;

    let mut steps = Vec::new();
    let mut durations = Vec::new();

    let start_x = cx + r;
    let start_y = cy;
    steps.push(move_step(
        0,
        "approach".to_string(),
        Some(start_x),
        Some(start_y),
        None,
        Some(speed),
        params.dwell_s,
        false,
    ));
    durations.push(params.dwell_s);

    let mut prev_x = start_x;
    let mut prev_y = start_y;

    for l in 0..params.loops {
        for k in 1..=segs {
            let theta = 2.0 * PI * (k as f64) / (segs as f64);
            let x = cx + r * theta.cos();
            let y = cy + r * theta.sin();
            let seg_t = dist2(prev_x, prev_y, x, y) / speed;
            durations.push(seg_t);
            let dwell = if k == segs { params.dwell_s } else { 0.0 };
            if dwell > 0.0 {
                durations.push(dwell);
            }
            let idx = steps.len();
            steps.push(move_step(
                idx,
                format!("L{l}_CCW_{k}"),
                Some(x),
                Some(y),
                None,
                Some(speed),
                dwell,
                true,
            ));
            prev_x = x;
            prev_y = y;
        }
        if params.bidirectional {
            for k in 1..=segs {
                let theta = -2.0 * PI * (k as f64) / (segs as f64);
                let x = cx + r * theta.cos();
                let y = cy + r * theta.sin();
                let seg_t = dist2(prev_x, prev_y, x, y) / speed;
                durations.push(seg_t);
                let dwell = if k == segs { params.dwell_s } else { 0.0 };
                if dwell > 0.0 {
                    durations.push(dwell);
                }
                let idx = steps.len();
                steps.push(move_step(
                    idx,
                    format!("L{l}_CW_{k}"),
                    Some(x),
                    Some(y),
                    None,
                    Some(speed),
                    dwell,
                    true,
                ));
                prev_x = x;
                prev_y = y;
            }
        }
    }

    Ok(StepProgram {
        kind: StepProgramKind::BallBar,
        title: "Ball-Bar Circularity Test".to_string(),
        requires_laser_armed: false,
        total_estimated_s: fsum(&durations),
        steps,
    })
}

pub fn generate_interferometer(params: &InterferometerParams) -> Result<StepProgram, ProgramError> {
    let axis = normalize_axis(&params.axis)?;
    check_finite("start_mm", params.start_mm)?;
    check_finite("end_mm", params.end_mm)?;
    check_finite("step_mm", params.step_mm)?;
    check_finite("speed_mm_s", params.speed_mm_s)?;
    check_finite("settle_s", params.settle_s)?;
    check_finite("overshoot_mm", params.overshoot_mm)?;

    if params.speed_mm_s < 1.0 {
        return Err(ProgramError::InvalidParameter(
            "speed_mm_s must be >= 1.0".into(),
        ));
    }
    if params.step_mm < 0.001 {
        return Err(ProgramError::InvalidParameter(
            "step_mm must be >= 0.001".into(),
        ));
    }
    let range = (params.end_mm - params.start_mm).abs();
    if params.step_mm > range {
        return Err(ProgramError::InvalidParameter(
            "step_mm must be <= travel range".into(),
        ));
    }
    if params.settle_s < 0.0 {
        return Err(ProgramError::InvalidParameter(
            "settle_s must be >= 0".into(),
        ));
    }
    if params.runs == 0 {
        return Err(ProgramError::InvalidParameter("runs must be >= 1".into()));
    }
    if params.overshoot_mm < 0.0 {
        return Err(ProgramError::InvalidParameter(
            "overshoot_mm must be >= 0".into(),
        ));
    }

    let dir = if params.end_mm >= params.start_mm {
        1.0
    } else {
        -1.0
    };
    let n = ((range / params.step_mm) + 1e-9).floor() as usize;
    let points: Vec<f64> = (0..=n)
        .map(|i| params.start_mm + dir * (i as f64) * params.step_mm)
        .collect();

    let mut steps = Vec::new();
    let mut durations = Vec::new();
    let mut prev_pos: Option<f64> = None;

    let mut push_pos = |label: String, pos: f64, capture: bool| {
        if let Some(prev) = prev_pos {
            durations.push((pos - prev).abs() / params.speed_mm_s);
        }
        if params.settle_s > 0.0 {
            durations.push(params.settle_s);
        }
        prev_pos = Some(pos);
        let (x, y, z) = axis_coords(&axis, pos);
        let idx = steps.len();
        steps.push(move_step(
            idx,
            label,
            x,
            y,
            z,
            Some(params.speed_mm_s),
            params.settle_s,
            capture,
        ));
    };

    for r in 0..params.runs {
        if params.overshoot_mm > 0.0 {
            push_pos(
                format!("R{r}_gap"),
                points[0] - dir * params.overshoot_mm,
                false,
            );
        }
        for (i, &p) in points.iter().enumerate() {
            push_pos(format!("R{r}_+{i}"), p, true);
        }
        if params.bidirectional {
            if params.overshoot_mm > 0.0 {
                push_pos(
                    format!("R{r}_overshoot"),
                    points[points.len() - 1] + dir * params.overshoot_mm,
                    false,
                );
            }
            for (i, &p) in points.iter().enumerate().rev() {
                push_pos(format!("R{r}_-{i}"), p, true);
            }
        }
    }

    Ok(StepProgram {
        kind: StepProgramKind::Interferometer,
        title: format!("Laser Interferometer Test ({axis})"),
        requires_laser_armed: false,
        total_estimated_s: fsum(&durations),
        steps,
    })
}

pub fn generate_pitch_compensation(
    targets_mm: &[f64],
    measured_mm: &[f64],
) -> Result<Vec<PitchCompPoint>, ProgramError> {
    if targets_mm.is_empty() {
        return Err(ProgramError::InvalidParameter(
            "targets_mm must not be empty".into(),
        ));
    }
    if targets_mm.len() != measured_mm.len() {
        return Err(ProgramError::InvalidParameter(format!(
            "targets_mm ({}) and measured_mm ({}) lengths must match",
            targets_mm.len(),
            measured_mm.len()
        )));
    }
    let mut out = Vec::with_capacity(targets_mm.len());
    for (i, (&target_mm, &meas_mm)) in targets_mm.iter().zip(measured_mm.iter()).enumerate() {
        check_finite(&format!("targets_mm[{i}]"), target_mm)?;
        check_finite(&format!("measured_mm[{i}]"), meas_mm)?;
        let error_mm = meas_mm - target_mm;
        let correction_mm = -error_mm;
        out.push(PitchCompPoint {
            target_mm,
            measured_mm: meas_mm,
            error_mm,
            correction_mm,
        });
    }
    Ok(out)
}

pub fn generate_burn_in(params: &BurnInParams) -> Result<StepProgram, ProgramError> {
    check_finite("origin_x_mm", params.origin_x_mm)?;
    check_finite("origin_y_mm", params.origin_y_mm)?;
    check_finite("width_mm", params.width_mm)?;
    check_finite("height_mm", params.height_mm)?;
    check_finite("speed_mm_s", params.speed_mm_s)?;
    check_finite("dwell_s", params.dwell_s)?;

    if params.width_mm < 0.0 || params.height_mm < 0.0 {
        return Err(ProgramError::InvalidParameter(
            "width_mm and height_mm must be >= 0".into(),
        ));
    }
    if params.width_mm == 0.0 && params.height_mm == 0.0 {
        return Err(ProgramError::InvalidParameter(
            "at least one of width_mm or height_mm must be > 0".into(),
        ));
    }
    if params.speed_mm_s <= 0.0 {
        return Err(ProgramError::InvalidParameter(
            "speed_mm_s must be > 0".into(),
        ));
    }
    if params.cycles == 0 {
        return Err(ProgramError::InvalidParameter("cycles must be >= 1".into()));
    }
    if params.dwell_s < 0.0 {
        return Err(ProgramError::InvalidParameter(
            "dwell_s must be >= 0".into(),
        ));
    }

    let ox = params.origin_x_mm;
    let oy = params.origin_y_mm;
    let x1 = ox + params.width_mm;
    let y1 = oy + params.height_mm;
    let corners = [
        ("c1", x1, oy),
        ("c2", x1, y1),
        ("c3", ox, y1),
        ("return", ox, oy),
    ];

    let mut steps = Vec::with_capacity(1 + params.cycles as usize * corners.len());
    let mut durations = Vec::new();
    steps.push(move_step(
        0,
        "origin".to_string(),
        Some(ox),
        Some(oy),
        None,
        Some(params.speed_mm_s),
        0.0,
        false,
    ));

    let mut prev_x = ox;
    let mut prev_y = oy;

    for c in 0..params.cycles {
        for &(tag, x, y) in &corners {
            let seg_t = dist2(prev_x, prev_y, x, y) / params.speed_mm_s;
            durations.push(seg_t);
            let dwell = if tag == "return" { params.dwell_s } else { 0.0 };
            if dwell > 0.0 {
                durations.push(dwell);
            }
            let idx = steps.len();
            steps.push(move_step(
                idx,
                format!("C{c}_{tag}"),
                Some(x),
                Some(y),
                None,
                Some(params.speed_mm_s),
                dwell,
                false,
            ));
            prev_x = x;
            prev_y = y;
        }
    }

    Ok(StepProgram {
        kind: StepProgramKind::BurnIn,
        title: "Burn-In Endurance Test".to_string(),
        requires_laser_armed: false,
        total_estimated_s: fsum(&durations),
        steps,
    })
}

pub fn generate_light_test(params: &LightTestParams) -> Result<StepProgram, ProgramError> {
    check_finite("pulse_ms", params.pulse_ms)?;
    check_finite("duty_pct", params.duty_pct)?;
    check_finite("frequency_hz", params.frequency_hz)?;
    check_finite("interval_ms", params.interval_ms)?;

    if params.pulse_ms <= 0.0 {
        return Err(ProgramError::InvalidParameter(
            "pulse_ms must be > 0".into(),
        ));
    }
    if params.pulses == 0 {
        return Err(ProgramError::InvalidParameter("pulses must be >= 1".into()));
    }
    if !(0.0..=100.0).contains(&params.duty_pct) {
        return Err(ProgramError::InvalidParameter(
            "duty_pct must be within 0..=100".into(),
        ));
    }
    if params.frequency_hz <= 0.0 {
        return Err(ProgramError::InvalidParameter(
            "frequency_hz must be > 0".into(),
        ));
    }
    if params.interval_ms < 0.0 {
        return Err(ProgramError::InvalidParameter(
            "interval_ms must be >= 0".into(),
        ));
    }

    let pulse_s = params.pulse_ms / 1000.0;
    let interval_s = params.interval_ms / 1000.0;
    let mut steps = Vec::with_capacity(params.pulses as usize * 2);
    let mut durations = Vec::with_capacity(params.pulses as usize * 2);

    for p in 0..params.pulses {
        let on_idx = steps.len();
        steps.push(ProgramStep {
            index: on_idx,
            label: format!("pulse_{p}_on"),
            x_mm: None,
            y_mm: None,
            z_mm: None,
            feed_mm_s: None,
            dwell_s: pulse_s,
            laser_on: true,
            duty_pct: params.duty_pct,
            frequency_hz: params.frequency_hz,
            capture_sample: false,
        });
        durations.push(pulse_s);

        let off_dwell = if p + 1 < params.pulses {
            interval_s
        } else {
            0.0
        };
        let off_idx = steps.len();
        steps.push(ProgramStep {
            index: off_idx,
            label: format!("pulse_{p}_off"),
            x_mm: None,
            y_mm: None,
            z_mm: None,
            feed_mm_s: None,
            dwell_s: off_dwell,
            laser_on: false,
            duty_pct: 0.0,
            frequency_hz: params.frequency_hz,
            capture_sample: false,
        });
        if off_dwell > 0.0 {
            durations.push(off_dwell);
        }
    }

    Ok(StepProgram {
        kind: StepProgramKind::LightTest,
        title: "Light / Alignment Pulse Test".to_string(),
        requires_laser_armed: true,
        total_estimated_s: fsum(&durations),
        steps,
    })
}

pub fn generate_measure(params: &MeasureParams) -> Result<StepProgram, ProgramError> {
    let axis = normalize_axis(&params.axis)?;
    check_finite("start_mm", params.start_mm)?;
    check_finite("distance_mm", params.distance_mm)?;
    check_finite("speed_mm_s", params.speed_mm_s)?;
    check_finite("dwell_s", params.dwell_s)?;

    if params.distance_mm == 0.0 {
        return Err(ProgramError::InvalidParameter(
            "distance_mm must be non-zero".into(),
        ));
    }
    if params.speed_mm_s <= 0.0 {
        return Err(ProgramError::InvalidParameter(
            "speed_mm_s must be > 0".into(),
        ));
    }
    if params.repeats == 0 {
        return Err(ProgramError::InvalidParameter(
            "repeats must be >= 1".into(),
        ));
    }
    if params.dwell_s < 0.0 {
        return Err(ProgramError::InvalidParameter(
            "dwell_s must be >= 0".into(),
        ));
    }

    let start = params.start_mm;
    let end = start + params.distance_mm;
    let leg_t = params.distance_mm.abs() / params.speed_mm_s;

    let mut steps = Vec::with_capacity(1 + params.repeats as usize * 2);
    let mut durations = Vec::new();

    let (sx, sy, sz) = axis_coords(&axis, start);
    steps.push(move_step(
        0,
        "start".to_string(),
        sx,
        sy,
        sz,
        Some(params.speed_mm_s),
        params.dwell_s,
        true,
    ));
    if params.dwell_s > 0.0 {
        durations.push(params.dwell_s);
    }

    for r in 0..params.repeats {
        let (ex, ey, ez) = axis_coords(&axis, end);
        let idx_end = steps.len();
        steps.push(move_step(
            idx_end,
            format!("R{r}_end"),
            ex,
            ey,
            ez,
            Some(params.speed_mm_s),
            params.dwell_s,
            true,
        ));
        durations.push(leg_t);
        if params.dwell_s > 0.0 {
            durations.push(params.dwell_s);
        }

        let idx_start = steps.len();
        steps.push(move_step(
            idx_start,
            format!("R{r}_start"),
            sx,
            sy,
            sz,
            Some(params.speed_mm_s),
            params.dwell_s,
            true,
        ));
        durations.push(leg_t);
        if params.dwell_s > 0.0 {
            durations.push(params.dwell_s);
        }
    }

    Ok(StepProgram {
        kind: StepProgramKind::Measure,
        title: format!("Axis Measurement ({axis})"),
        requires_laser_armed: false,
        total_estimated_s: fsum(&durations),
        steps,
    })
}
