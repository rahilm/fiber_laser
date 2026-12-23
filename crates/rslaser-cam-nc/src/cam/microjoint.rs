//! Micro-joint placement (`auto_joints`) and contour splitting (`split_by_joints`).

use rslaser_geom::{contour_bbox, sub_path};
use rslaser_model::{Contour, Segment};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SplitPiece {
    pub seg: Segment,
    pub is_gap: bool,
}

/// Merged `[a, b]` arc-length gap intervals (mm) for `(center, width)` micro-joints.
pub(crate) fn joint_intervals(length: f64, joints: &[(f64, f64)], closed: bool) -> Vec<(f64, f64)> {
    let mut iv = Vec::new();
    for &(pos, width) in joints {
        if width <= 0.0 || length <= 0.0 {
            continue;
        }
        if closed {
            let c = pos.rem_euclid(length);
            let a = c - width / 2.0;
            let b = c + width / 2.0;
            if a < 0.0 {
                iv.push((length + a, length));
            }
            if b > length {
                iv.push((0.0, b - length));
            }
            let ac = a.max(0.0);
            let bc = b.min(length);
            if bc > ac {
                iv.push((ac, bc));
            }
        } else {
            let ac = (pos - width / 2.0).max(0.0);
            let bc = (pos + width / 2.0).min(length);
            if bc > ac {
                iv.push((ac, bc));
            }
        }
    }
    iv.sort_by(|x, y| x.0.total_cmp(&y.0).then_with(|| x.1.total_cmp(&y.1)));
    let mut merged: Vec<(f64, f64)> = Vec::new();
    for (a, b) in iv {
        if let Some(last) = merged.last_mut()
            && a <= last.1
        {
            if b > last.1 {
                last.1 = b;
            }
        } else {
            merged.push((a, b));
        }
    }
    merged
}

pub fn auto_joints(
    contour: &Contour,
    count: Option<usize>,
    spacing: Option<f64>,
    joint_len: f64,
    joint_at_head: bool,
) -> Vec<(f64, f64)> {
    let bb = contour_bbox(contour);
    let max_side = bb.width().max(bb.height());
    if max_side < 2.0_f64.max(5.0 * joint_len) {
        return Vec::new();
    }
    let r = contour.length();
    let n: isize = match count {
        Some(c) if c > 0 => c as isize,
        _ => match spacing {
            Some(sp) if sp > 0.0 => (r / sp).floor() as isize - 1,
            _ => 0,
        },
    };
    if n <= 0 {
        return Vec::new();
    }
    let n_u = n as usize;
    let mut l = joint_len;
    if (n_u as f64) * l > r / 2.0 {
        l = r / (2.0 * (n_u as f64));
    }
    if contour.closed || !joint_at_head {
        (1..=n_u)
            .map(|k| (r * (k as f64) / ((n_u + 1) as f64), l))
            .collect()
    } else {
        (1..=n_u)
            .map(|k| (r * (k as f64) / (n_u as f64), l))
            .collect()
    }
}

/// Split `contour` at all interval boundaries from `joints` (`[(a, b)]` arc-length intervals in mm),
/// matching `microjoint.py::split_by_joints`.
pub fn split_by_joints(contour: &Contour, joints: &[(f64, f64)]) -> Vec<SplitPiece> {
    let len = contour.length();
    if len <= 0.0 || contour.segments.is_empty() {
        return Vec::new();
    }
    let d0 = 0.0;
    let d1 = len;
    let mut cuts = vec![d0, d1];
    let laps = if contour.closed && len > 0.0 {
        ((d1 / len).ceil() as usize) + 1
    } else {
        1
    };
    let mut spans = Vec::with_capacity(laps * joints.len());
    for lap in 0..laps {
        let off = (lap as f64) * len;
        for &(a, b) in joints {
            let sa = a + off;
            let sb = b + off;
            spans.push((sa, sb));
            if sa >= d0 && sa <= d1 {
                cuts.push(sa);
            }
            if sb >= d0 && sb <= d1 {
                cuts.push(sb);
            }
        }
    }
    cuts.sort_by(|x, y| x.total_cmp(y));
    cuts.dedup_by(|a, b| (*a - *b).abs() == 0.0);

    let mut out = Vec::new();
    for w in cuts.windows(2) {
        let a = w[0];
        let b = w[1];
        if b - a < 1e-9 {
            continue;
        }
        let mid = (a + b) / 2.0;
        let is_gap = spans.iter().any(|&(sa, sb)| sa <= mid && mid <= sb);
        for seg in sub_path(contour, a, b) {
            out.push(SplitPiece { seg, is_gap });
        }
    }
    out
}

pub(crate) fn split_by_intervals_range(
    contour: &Contour,
    intervals: &[(f64, f64)],
    d0: f64,
    d1: f64,
) -> Vec<(Segment, bool)> {
    let len = contour.length();
    if len <= 0.0 || d1 <= d0 || contour.segments.is_empty() {
        return Vec::new();
    }
    let mut cuts = vec![d0, d1];
    let laps = if contour.closed && len > 0.0 {
        ((d1 / len).ceil() as usize) + 1
    } else {
        1
    };
    let mut spans = Vec::with_capacity(laps * intervals.len());
    for lap in 0..laps {
        let off = (lap as f64) * len;
        for &(a, b) in intervals {
            let sa = a + off;
            let sb = b + off;
            spans.push((sa, sb));
            if sa >= d0 && sa <= d1 {
                cuts.push(sa);
            }
            if sb >= d0 && sb <= d1 {
                cuts.push(sb);
            }
        }
    }
    cuts.sort_by(|x, y| x.total_cmp(y));
    cuts.dedup_by(|a, b| (*a - *b).abs() == 0.0);

    let mut out = Vec::new();
    for w in cuts.windows(2) {
        let a = w[0];
        let b = w[1];
        if b - a < 1e-9 {
            continue;
        }
        let mid = (a + b) / 2.0;
        let laser_on = !spans.iter().any(|&(sa, sb)| sa <= mid && mid <= sb);
        for seg in sub_path(contour, a, b) {
            out.push((seg, laser_on));
        }
    }
    out
}
