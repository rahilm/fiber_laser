//! Sampled `(x, y, laser_on)` path points for previews and simple path followers
//! (mirrors `rebuild/rslaser/toolpath/points.py`).

use crate::items::MotionItem;
use rslaser_model::Point;

/// Flatten a [`MotionItem`] stream into `(x, y, laser_on)` samples.
pub fn path_points(items: &[MotionItem], arc_step_mm: f64) -> Vec<(f64, f64, bool)> {
    let step = arc_step_mm.max(1e-6);
    let mut out: Vec<(f64, f64, bool)> = Vec::new();
    for m in items {
        match m {
            MotionItem::Rapid(r) => {
                out.push((r.end.x, r.end.y, false));
            }
            MotionItem::CutMove(l) => {
                let need_move = out
                    .last()
                    .is_none_or(|&(x, y, _)| Point::new(x, y).dist_to(l.start) > 1e-9);
                if need_move {
                    out.push((l.start.x, l.start.y, false));
                }
                out.push((l.end.x, l.end.y, l.laser));
            }
            MotionItem::CutArc(a) => {
                let need_move = out
                    .last()
                    .is_none_or(|&(x, y, _)| Point::new(x, y).dist_to(a.start) > 1e-9);
                if need_move {
                    out.push((a.start.x, a.start.y, false));
                }
                let arc = a.as_arc();
                let n = ((arc.length() / step) as usize).clamp(2, 720);
                for k in 1..=n {
                    let p = arc.point_at(k as f64 / n as f64);
                    out.push((p.x, p.y, a.laser));
                }
            }
            MotionItem::CutSpline(s) => {
                let pts = if !s.sampled.is_empty() {
                    &s.sampled
                } else {
                    &s.ctrl
                };
                if let Some(&first) = pts.first() {
                    let need_move = out
                        .last()
                        .is_none_or(|&(x, y, _)| Point::new(x, y).dist_to(first) > 1e-9);
                    if need_move {
                        out.push((first.x, first.y, false));
                    }
                    for &p in pts.iter().skip(1) {
                        out.push((p.x, p.y, s.laser));
                    }
                }
            }
            _ => {}
        }
    }
    out
}
