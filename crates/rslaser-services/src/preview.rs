//! Wire preview `Timeline` scrubber derived from a compiled job.

use rslaser_cam_nc::nc::CompiledJob;
use serde::{Deserialize, Serialize};

const OP_WAIT: u16 = 2001;
const OP_STEP: u16 = 3000;
const OP_SYS: u16 = 9999;
const SYS_PWM: u32 = 3;
const SYS_PWM_BUS: u32 = 17;

/// Decode op-3000 step item `(dx, dy, freq, duty, power)` matching `rslaser_protocol::decode_step`.
fn decode_step_item(params: &[u32]) -> Option<(i8, i8, u16, u8, u16)> {
    if params.len() < 2 {
        return None;
    }
    let w1 = params[0];
    let w2 = params[1];
    let dx = (w1 & 0xFF) as u8 as i8;
    let dy = ((w1 >> 8) & 0xFF) as u8 as i8;
    let duty = ((w1 >> 16) & 0xFF) as u8;
    let freq = (((w2 & 0xFFFF) << 8) | (w1 >> 24)) as u16;
    let power = (w2 >> 16) as u16;
    Some((dx, dy, freq, duty, power))
}

/// Decode op-2001 time-wait duration in milliseconds matching `rslaser_protocol::decode_wait`.
fn decode_wait_ms(params: &[u32]) -> Option<u32> {
    let cond = *params.first()?;
    if params.len() >= 2 && (cond >> 24) == 0 {
        Some(cond)
    } else {
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TimelineSample {
    pub time_s: f64,
    pub x_mm: f64,
    pub y_mm: f64,
    pub laser_on: bool,
    pub wire_index: usize,
    pub progress: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Timeline {
    pub total_time_s: f64,
    pub samples: Vec<TimelineSample>,
}

pub fn build_timeline(job: &CompiledJob, max_samples: usize) -> Timeline {
    let default_pp_mm = 100.0_f64;
    let period_s = 0.001_f64;

    let mut raw: Vec<TimelineSample> = Vec::new();
    let mut x_pulses: i64 = 0;
    let mut y_pulses: i64 = 0;
    let mut t_s = 0.0_f64;
    let mut laser_on = false;

    raw.push(TimelineSample {
        time_s: 0.0,
        x_mm: 0.0,
        y_mm: 0.0,
        laser_on: false,
        wire_index: 0,
        progress: 0.0,
    });

    for (idx, frame) in job.packed.iter_frames().enumerate() {
        let Some(&hdr) = frame.first() else {
            continue;
        };
        let op = (hdr & 0xFFFF) as u16;
        let params = &frame[1..];
        match op {
            OP_STEP => {
                if let Some((dx, dy, _freq, duty, power)) = decode_step_item(params) {
                    x_pulses += dx as i64;
                    y_pulses += dy as i64;
                    t_s += period_s;
                    laser_on = !job.dry_run && duty > 0 && power > 0;
                    raw.push(TimelineSample {
                        time_s: t_s,
                        x_mm: x_pulses as f64 / default_pp_mm,
                        y_mm: y_pulses as f64 / default_pp_mm,
                        laser_on,
                        wire_index: idx,
                        progress: 0.0,
                    });
                }
            }
            OP_WAIT => {
                if let Some(ms) = decode_wait_ms(params)
                    && ms > 0
                {
                    t_s += ms as f64 * 0.001;
                    raw.push(TimelineSample {
                        time_s: t_s,
                        x_mm: x_pulses as f64 / default_pp_mm,
                        y_mm: y_pulses as f64 / default_pp_mm,
                        laser_on,
                        wire_index: idx,
                        progress: 0.0,
                    });
                }
            }
            OP_SYS => {
                if params.len() >= 4 {
                    let sub = params[0];
                    if sub == SYS_PWM || sub == SYS_PWM_BUS {
                        let duty = params[2];
                        laser_on = !job.dry_run && duty > 0;
                    }
                }
            }
            _ => {}
        }
    }

    let total_time_s = if t_s > 0.0 {
        t_s
    } else {
        job.estimate_total_s.max(0.0)
    };

    if total_time_s > 0.0 {
        let scale = if t_s > 0.0 { total_time_s / t_s } else { 1.0 };
        for s in &mut raw {
            s.time_s *= scale;
            s.progress = (s.time_s / total_time_s).clamp(0.0, 1.0);
        }
    } else if let Some(last) = raw.last_mut() {
        last.progress = 1.0;
    }

    let samples = if max_samples == 0 || raw.len() <= max_samples {
        raw
    } else if max_samples == 1 {
        vec![raw[raw.len() - 1]]
    } else {
        let last_idx = raw.len() - 1;
        let mut out = Vec::with_capacity(max_samples);
        for k in 0..max_samples {
            let idx = (k * last_idx) / (max_samples - 1);
            out.push(raw[idx]);
        }
        out
    };

    Timeline {
        total_time_s,
        samples,
    }
}

pub fn scrub_at_time(timeline: &Timeline, time_s: f64) -> Option<TimelineSample> {
    let first = *timeline.samples.first()?;
    let last = *timeline.samples.last()?;
    if timeline.samples.len() == 1 || time_s <= first.time_s {
        return Some(first);
    }
    if time_s >= last.time_s {
        return Some(last);
    }
    let pos = timeline.samples.partition_point(|s| s.time_s <= time_s);
    if pos == 0 {
        return Some(first);
    }
    let a = timeline.samples[pos - 1];
    let b = timeline.samples[pos];
    let dt = b.time_s - a.time_s;
    if dt <= 1e-12 {
        return Some(a);
    }
    let u = ((time_s - a.time_s) / dt).clamp(0.0, 1.0);
    let progress = if timeline.total_time_s > 0.0 {
        (time_s / timeline.total_time_s).clamp(0.0, 1.0)
    } else {
        a.progress + (b.progress - a.progress) * u
    };
    Some(TimelineSample {
        time_s,
        x_mm: a.x_mm + (b.x_mm - a.x_mm) * u,
        y_mm: a.y_mm + (b.y_mm - a.y_mm) * u,
        laser_on: a.laser_on,
        wire_index: a.wire_index,
        progress,
    })
}

pub fn scrub_at_fraction(timeline: &Timeline, fraction: f64) -> Option<TimelineSample> {
    let f = fraction.clamp(0.0, 1.0);
    scrub_at_time(timeline, timeline.total_time_s * f)
}
