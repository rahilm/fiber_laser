//! Protocol-free demo controller (`rebuild/rslaser/machine/demo.py`).

use crate::api::{
    AlarmEntry, EndpointUri, JobSpec, MachineApi, MachineCapabilities, MachineProfile,
    MachineState, PLUGIN_PRIVILEGED, PluginPolicy,
};
use crate::events::{EventBus, MachineEvent};
use crate::fault_text::headline;
use crate::jobphase::JobPhase;
use crate::lifecycle::HaltTarget;
use crate::preflight::{
    Action as PreflightAction, PreflightInput, PreflightReport, TravelLimits, check as pf_check,
};
use crate::safety::{SafetyFsm, SafetyState, SafetyStatus};
use arc_swap::ArcSwap;
use parking_lot::Mutex;
use rslaser_cam_nc::cam::{CamParams, build_toolpath_annotated};
use rslaser_model::{Document, LayerParams, dist2d};
use rslaser_toolpath::{CutArc, MotionItem};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub const DEMO_TABLE: (f64, f64, f64, f64) = (0.0, 0.0, 3000.0, 1500.0);
pub const DEMO_JOG_SLOW: f64 = 20.0;
pub const DEMO_JOG_FAST: f64 = 200.0;
pub const DEMO_RAPID: f64 = 400.0;
const DEMO_DEFAULT_CUT_SPEED: f64 = 50.0;

pub type DemoClockFn = Arc<dyn Fn() -> f64 + Send + Sync>;

#[derive(Debug, Clone, Copy)]
enum TimedSeg {
    Rapid {
        p0: (f64, f64),
        p1: (f64, f64),
        speed_mm_s: f64,
        len_mm: f64,
        contour_idx: usize,
    },
    Pierce {
        pt: (f64, f64),
        dwell_s: f64,
        contour_idx: usize,
    },
    Cut {
        p0: (f64, f64),
        p1: (f64, f64),
        speed_mm_s: f64,
        len_mm: f64,
        contour_idx: usize,
        laser: bool,
    },
}

#[derive(Debug, Clone, Copy)]
struct SamplePoint {
    x: f64,
    y: f64,
    speed_mm_s: f64,
    contour_idx: usize,
    is_rapid: bool,
    is_emitting: bool,
}

#[derive(Debug, Clone, Default)]
struct Trajectory {
    segs: Vec<TimedSeg>,
    end_time_s: Vec<f64>,
    end_len_mm: Vec<f64>,
    total_time_s: f64,
    total_len_mm: f64,
    total_contours: usize,
}

impl Trajectory {
    fn is_empty(&self) -> bool {
        self.segs.is_empty()
    }

    fn clear(&mut self) {
        self.segs.clear();
        self.end_time_s.clear();
        self.end_len_mm.clear();
        self.total_time_s = 0.0;
        self.total_len_mm = 0.0;
        self.total_contours = 0;
    }

    fn from_segs(segs: Vec<TimedSeg>, total_contours: usize) -> Self {
        let mut end_time_s = Vec::with_capacity(segs.len());
        let mut end_len_mm = Vec::with_capacity(segs.len());
        let mut t = 0.0_f64;
        let mut d = 0.0_f64;
        for seg in &segs {
            let (dt, dl) = match *seg {
                TimedSeg::Rapid {
                    len_mm, speed_mm_s, ..
                }
                | TimedSeg::Cut {
                    len_mm, speed_mm_s, ..
                } => {
                    let spd = speed_mm_s.max(1e-6);
                    (len_mm / spd, len_mm)
                }
                TimedSeg::Pierce { dwell_s, .. } => (dwell_s.max(0.0), 0.0),
            };
            t += dt;
            d += dl;
            end_time_s.push(t);
            end_len_mm.push(d);
        }
        Self {
            segs,
            end_time_s,
            end_len_mm,
            total_time_s: t,
            total_len_mm: d,
            total_contours,
        }
    }

    fn sample_at(&self, t_s: f64, fallback_xy: (f64, f64)) -> SamplePoint {
        if self.segs.is_empty() {
            return SamplePoint {
                x: fallback_xy.0,
                y: fallback_xy.1,
                speed_mm_s: 0.0,
                contour_idx: 0,
                is_rapid: false,
                is_emitting: false,
            };
        }
        let t = t_s.clamp(0.0, self.total_time_s);
        let idx = self
            .end_time_s
            .partition_point(|&et| et < t)
            .min(self.segs.len() - 1);
        let t0 = if idx == 0 {
            0.0
        } else {
            self.end_time_s[idx - 1]
        };
        let t1 = self.end_time_s[idx];
        let dt = t1 - t0;
        let frac = if dt > 1e-12 {
            ((t - t0) / dt).clamp(0.0, 1.0)
        } else {
            1.0
        };
        match self.segs[idx] {
            TimedSeg::Rapid {
                p0,
                p1,
                speed_mm_s,
                contour_idx,
                ..
            } => SamplePoint {
                x: p0.0 + (p1.0 - p0.0) * frac,
                y: p0.1 + (p1.1 - p0.1) * frac,
                speed_mm_s,
                contour_idx,
                is_rapid: true,
                is_emitting: false,
            },
            TimedSeg::Pierce {
                pt, contour_idx, ..
            } => SamplePoint {
                x: pt.0,
                y: pt.1,
                speed_mm_s: 0.0,
                contour_idx,
                is_rapid: false,
                is_emitting: true,
            },
            TimedSeg::Cut {
                p0,
                p1,
                speed_mm_s,
                contour_idx,
                laser,
                ..
            } => SamplePoint {
                x: p0.0 + (p1.0 - p0.0) * frac,
                y: p0.1 + (p1.1 - p0.1) * frac,
                speed_mm_s,
                contour_idx,
                is_rapid: false,
                is_emitting: laser,
            },
        }
    }

    fn distance_at_time(&self, t_s: f64) -> f64 {
        if self.segs.is_empty() {
            return 0.0;
        }
        let t = t_s.clamp(0.0, self.total_time_s);
        let idx = self
            .end_time_s
            .partition_point(|&et| et < t)
            .min(self.segs.len() - 1);
        let t0 = if idx == 0 {
            0.0
        } else {
            self.end_time_s[idx - 1]
        };
        let t1 = self.end_time_s[idx];
        let d0 = if idx == 0 {
            0.0
        } else {
            self.end_len_mm[idx - 1]
        };
        let d1 = self.end_len_mm[idx];
        let dt = t1 - t0;
        let frac = if dt > 1e-12 {
            ((t - t0) / dt).clamp(0.0, 1.0)
        } else {
            1.0
        };
        d0 + (d1 - d0) * frac
    }

    fn time_for_distance(&self, dist_mm: f64) -> f64 {
        if self.segs.is_empty() || self.total_len_mm <= 0.0 {
            return 0.0;
        }
        let d = dist_mm.clamp(0.0, self.total_len_mm);
        let idx = self
            .end_len_mm
            .partition_point(|&el| el < d)
            .min(self.segs.len() - 1);
        let d0 = if idx == 0 {
            0.0
        } else {
            self.end_len_mm[idx - 1]
        };
        let d1 = self.end_len_mm[idx];
        let t0 = if idx == 0 {
            0.0
        } else {
            self.end_time_s[idx - 1]
        };
        let t1 = self.end_time_s[idx];
        let dd = d1 - d0;
        let frac = if dd > 1e-12 {
            ((d - d0) / dd).clamp(0.0, 1.0)
        } else {
            1.0
        };
        t0 + (t1 - t0) * frac
    }

    fn contour_start_time(&self, contour_idx: usize) -> f64 {
        for (i, seg) in self.segs.iter().enumerate() {
            let cidx = match *seg {
                TimedSeg::Rapid { contour_idx, .. }
                | TimedSeg::Pierce { contour_idx, .. }
                | TimedSeg::Cut { contour_idx, .. } => contour_idx,
            };
            if cidx == contour_idx {
                return if i == 0 { 0.0 } else { self.end_time_s[i - 1] };
            }
        }
        0.0
    }
}

#[derive(Debug, Clone)]
struct StoppedCheckpoint {
    traj: Trajectory,
    elapsed_s: f64,
    mode: String,
    emits: bool,
    contour_idx: usize,
}

fn sample_arc_points(a: &CutArc, max_chord_err: f64) -> Vec<(f64, f64)> {
    let arc = a.as_arc();
    let r = arc.radius();
    let sw = arc.sweep();
    if r <= 1e-9 || sw.abs() <= 1e-12 {
        return vec![(a.end.x, a.end.y)];
    }
    let tol = max_chord_err.max(1e-6);
    let dtheta = if r <= tol {
        std::f64::consts::FRAC_PI_6
    } else {
        2.0 * (1.0 - tol / r).clamp(-1.0, 1.0).acos()
    };
    let n = ((sw.abs() / dtheta).ceil() as usize).clamp(4, 720);
    let a0 = (a.start.y - a.center.y).atan2(a.start.x - a.center.x);
    let mut pts = Vec::with_capacity(n);
    for i in 1..n {
        let ang = a0 + sw * (i as f64 / n as f64);
        pts.push((a.center.x + r * ang.cos(), a.center.y + r * ang.sin()));
    }
    pts.push((a.end.x, a.end.y));
    pts
}

fn toolpath_contour_index(
    doc: &Document,
    part_index: usize,
    contour_index: usize,
) -> Option<usize> {
    let annotated = build_toolpath_annotated(doc, &CamParams::default());
    if !annotated.contour_marks.is_empty() {
        return annotated
            .contour_marks
            .iter()
            .position(|m| m.part_index == part_index && m.contour_index == contour_index);
    }
    flat_contour_index(doc, part_index, contour_index)
}

fn flat_contour_index(doc: &Document, part_index: usize, contour_index: usize) -> Option<usize> {
    let mut flat = 0usize;
    for (pi, p) in doc.parts.iter().enumerate() {
        for (ci, c) in p.contours.iter().enumerate() {
            if c.points(0.5).is_empty() {
                if pi == part_index && ci == contour_index {
                    return None;
                }
                continue;
            }
            if pi == part_index && ci == contour_index {
                return Some(flat);
            }
            flat += 1;
        }
    }
    None
}

fn layer_pierce_dwell_s(layer: Option<&LayerParams>) -> f64 {
    let Some(lp) = layer else {
        return 0.0;
    };
    let proc_obj = lp.extra.get("process").and_then(Value::as_object);
    let get_num = |k: &str| -> Option<f64> {
        proc_obj
            .and_then(|m| m.get(k))
            .and_then(Value::as_f64)
            .or_else(|| lp.params.get(k).copied())
    };
    if let Some(manu) =
        get_num("GP.ManuType").or_else(|| lp.pierce.get("type").and_then(Value::as_f64))
    {
        let stages = match manu.round_ties_even() as i64 {
            2 => 1,
            3 => 2,
            4 => 3,
            6 => 4,
            7 => 5,
            _ => 0,
        };
        if stages == 0 {
            return 0.0;
        }
        let mut total_ms = 0.0;
        for s in 0..stages {
            let key = format!("GP.DrillDelay{s}");
            if let Some(ms) = get_num(&key)
                && ms.is_finite()
                && ms > 0.0
            {
                total_ms += ms;
            }
        }
        return total_ms / 1000.0;
    }
    if let Some(dwell) = lp.pierce.get("dwell_s").and_then(Value::as_f64)
        && dwell.is_finite()
        && dwell > 0.0
    {
        return dwell;
    }
    if let Some(ms) = lp.pierce.get("delay_ms").and_then(Value::as_f64)
        && ms.is_finite()
        && ms > 0.0
    {
        return ms / 1000.0;
    }
    0.0
}

struct DemoInner {
    s: MachineState,
    t: f64,
    jog: BTreeMap<String, (i32, f64)>,
    traj: Trajectory,
    elapsed_s: f64,
    snapshot_dirty: bool,
    resume_mode: String,
    job_t0: f64,
    emits: bool,
    keep_armed: bool,
    laser_until: f64,
    active_alarms: Vec<AlarmEntry>,
    last_preflight: Option<PreflightReport>,
    halts: Vec<String>,
    plugin_policy: Option<PluginPolicy>,
    stopped_checkpoint: Option<StoppedCheckpoint>,
    is_homing: bool,
    active_profile: Option<MachineProfile>,
}

impl DemoInner {
    fn build_doc_trajectory(
        doc: &Document,
        start_xy: (f64, f64),
        selected_only: bool,
        include_pierce: bool,
    ) -> Trajectory {
        let filtered_doc;
        let effective_doc = if selected_only {
            let mut d = Document::default();
            d.layers = doc.layers.clone();
            d.parts = doc.parts.iter().filter(|p| p.selected).cloned().collect();
            filtered_doc = d;
            &filtered_doc
        } else {
            doc
        };

        let annotated = build_toolpath_annotated(effective_doc, &CamParams::default());
        let mut segs = Vec::new();
        let mut cur = start_xy;
        let mut contour_count = 0usize;

        let ensure_rapid = |segs: &mut Vec<TimedSeg>,
                            cur: &mut (f64, f64),
                            target: (f64, f64),
                            contour_idx: usize| {
            let len = dist2d(cur.0, cur.1, target.0, target.1);
            if len > 1e-9 {
                segs.push(TimedSeg::Rapid {
                    p0: *cur,
                    p1: target,
                    speed_mm_s: DEMO_RAPID,
                    len_mm: len,
                    contour_idx,
                });
                *cur = target;
            }
        };

        if !annotated.moves.is_empty() {
            let mut active_contour_idx = 0usize;
            for mv in &annotated.moves {
                match &mv.item {
                    MotionItem::Marker(m) if m.kind == "contour" => {
                        active_contour_idx = contour_count;
                        contour_count += 1;
                    }
                    MotionItem::Rapid(r) => {
                        ensure_rapid(&mut segs, &mut cur, (r.end.x, r.end.y), active_contour_idx);
                    }
                    MotionItem::Pierce(p) => {
                        let pt = (p.point.x, p.point.y);
                        ensure_rapid(&mut segs, &mut cur, pt, active_contour_idx);
                        if include_pierce {
                            let layer = effective_doc.layers.get(&p.layer);
                            let dwell_s = {
                                let d = layer_pierce_dwell_s(layer);
                                if d > 0.0 { d } else { p.time_s }
                            };
                            if dwell_s > 0.0 {
                                segs.push(TimedSeg::Pierce {
                                    pt,
                                    dwell_s,
                                    contour_idx: active_contour_idx,
                                });
                            }
                        }
                    }
                    MotionItem::CutMove(l) => {
                        let p0 = (l.start.x, l.start.y);
                        let p1 = (l.end.x, l.end.y);
                        ensure_rapid(&mut segs, &mut cur, p0, active_contour_idx);
                        let speed = if l.feed.is_finite() && l.feed > 0.0 {
                            l.feed
                        } else {
                            DEMO_DEFAULT_CUT_SPEED
                        };
                        let len = dist2d(p0.0, p0.1, p1.0, p1.1);
                        if len > 1e-9 {
                            segs.push(TimedSeg::Cut {
                                p0,
                                p1,
                                speed_mm_s: speed,
                                len_mm: len,
                                contour_idx: active_contour_idx,
                                laser: l.laser,
                            });
                            cur = p1;
                        }
                    }
                    MotionItem::CutArc(a) => {
                        let start = (a.start.x, a.start.y);
                        ensure_rapid(&mut segs, &mut cur, start, active_contour_idx);
                        let speed = if a.feed.is_finite() && a.feed > 0.0 {
                            a.feed
                        } else {
                            DEMO_DEFAULT_CUT_SPEED
                        };
                        let mut p0 = start;
                        for p1 in sample_arc_points(a, 0.1) {
                            let len = dist2d(p0.0, p0.1, p1.0, p1.1);
                            if len > 1e-9 {
                                segs.push(TimedSeg::Cut {
                                    p0,
                                    p1,
                                    speed_mm_s: speed,
                                    len_mm: len,
                                    contour_idx: active_contour_idx,
                                    laser: a.laser,
                                });
                                p0 = p1;
                            }
                        }
                        cur = p0;
                    }
                    MotionItem::CutSpline(s) => {
                        let pts = if !s.sampled.is_empty() {
                            &s.sampled
                        } else {
                            &s.ctrl
                        };
                        if let Some(first) = pts.first() {
                            let mut p0 = (first.x, first.y);
                            ensure_rapid(&mut segs, &mut cur, p0, active_contour_idx);
                            let speed = if s.feed.is_finite() && s.feed > 0.0 {
                                s.feed
                            } else {
                                DEMO_DEFAULT_CUT_SPEED
                            };
                            for pt in &pts[1..] {
                                let p1 = (pt.x, pt.y);
                                let len = dist2d(p0.0, p0.1, p1.0, p1.1);
                                if len > 1e-9 {
                                    segs.push(TimedSeg::Cut {
                                        p0,
                                        p1,
                                        speed_mm_s: speed,
                                        len_mm: len,
                                        contour_idx: active_contour_idx,
                                        laser: s.laser,
                                    });
                                    p0 = p1;
                                }
                            }
                            cur = p0;
                        }
                    }
                    _ => {}
                }
            }
        } else {
            // Graceful fallback for degenerate open points where CAM produces no moves.
            for p in &effective_doc.parts {
                for c in &p.contours {
                    let pts = c.points(0.5);
                    if pts.is_empty() {
                        continue;
                    }
                    let layer_idx = c
                        .craft
                        .as_ref()
                        .map(|cr| cr.layer)
                        .or(p.layer)
                        .unwrap_or(p.craft.layer);
                    let layer = effective_doc.layers.get(&layer_idx);
                    let cut_speed = layer
                        .map(|l| l.speed)
                        .filter(|s| s.is_finite() && *s > 0.0)
                        .unwrap_or(DEMO_DEFAULT_CUT_SPEED);
                    let contour_idx = contour_count;
                    contour_count += 1;

                    let first = (pts[0].x, pts[0].y);
                    ensure_rapid(&mut segs, &mut cur, first, contour_idx);
                    if include_pierce {
                        let dwell_s = layer_pierce_dwell_s(layer);
                        if dwell_s > 0.0 {
                            segs.push(TimedSeg::Pierce {
                                pt: first,
                                dwell_s,
                                contour_idx,
                            });
                        }
                    }
                    for pair in pts.windows(2) {
                        let len = dist2d(pair[0].x, pair[0].y, pair[1].x, pair[1].y);
                        if len > 1e-9 {
                            segs.push(TimedSeg::Cut {
                                p0: (pair[0].x, pair[0].y),
                                p1: (pair[1].x, pair[1].y),
                                speed_mm_s: cut_speed,
                                len_mm: len,
                                contour_idx,
                                laser: true,
                            });
                        }
                    }
                    if c.closed && pts.len() >= 2 {
                        let last = pts[pts.len() - 1];
                        let close_len = dist2d(last.x, last.y, first.0, first.1);
                        if close_len > 1e-9 {
                            segs.push(TimedSeg::Cut {
                                p0: (last.x, last.y),
                                p1: first,
                                speed_mm_s: cut_speed,
                                len_mm: close_len,
                                contour_idx,
                                laser: true,
                            });
                            cur = first;
                        } else {
                            cur = (last.x, last.y);
                        }
                    } else {
                        let last = pts[pts.len() - 1];
                        cur = (last.x, last.y);
                    }
                }
            }
        }
        if contour_count > 0 && segs.is_empty() {
            segs.push(TimedSeg::Rapid {
                p0: start_xy,
                p1: start_xy,
                speed_mm_s: DEMO_RAPID,
                len_mm: 0.0,
                contour_idx: 0,
            });
        }
        Trajectory::from_segs(segs, contour_count)
    }

    fn build_point_trajectory(
        pts: &[(f64, f64)],
        start_xy: (f64, f64),
        speed_mm_s: f64,
        is_rapid: bool,
    ) -> Trajectory {
        if pts.is_empty() {
            return Trajectory::default();
        }
        let speed = if speed_mm_s.is_finite() && speed_mm_s > 0.0 {
            speed_mm_s
        } else {
            DEMO_RAPID / 2.0
        };
        let mut segs = Vec::with_capacity(pts.len());
        let mut cur = start_xy;
        for &next in pts {
            let len = dist2d(cur.0, cur.1, next.0, next.1);
            if len > 1e-9 {
                let seg = if is_rapid {
                    TimedSeg::Rapid {
                        p0: cur,
                        p1: next,
                        speed_mm_s: speed,
                        len_mm: len,
                        contour_idx: 0,
                    }
                } else {
                    TimedSeg::Cut {
                        p0: cur,
                        p1: next,
                        speed_mm_s: speed,
                        len_mm: len,
                        contour_idx: 0,
                        laser: true,
                    }
                };
                segs.push(seg);
                cur = next;
            }
        }
        if segs.is_empty() {
            segs.push(TimedSeg::Rapid {
                p0: start_xy,
                p1: start_xy,
                speed_mm_s: speed,
                len_mm: 0.0,
                contour_idx: 0,
            });
        }
        Trajectory::from_segs(segs, 1)
    }

    fn build_frame_trajectory(bb: (f64, f64, f64, f64), start_xy: (f64, f64)) -> Trajectory {
        let (x0, y0, x1, y1) = bb;
        let corners = [(x0, y0), (x1, y0), (x1, y1), (x0, y1), (x0, y0)];
        let frame_speed = DEMO_RAPID / 2.0;
        let mut segs = Vec::with_capacity(5);
        let mut cur = start_xy;
        let lead_len = dist2d(cur.0, cur.1, corners[0].0, corners[0].1);
        if lead_len > 1e-9 {
            segs.push(TimedSeg::Rapid {
                p0: cur,
                p1: corners[0],
                speed_mm_s: DEMO_RAPID,
                len_mm: lead_len,
                contour_idx: 0,
            });
            cur = corners[0];
        }
        for &next in &corners[1..] {
            let len = dist2d(cur.0, cur.1, next.0, next.1);
            if len > 1e-9 {
                segs.push(TimedSeg::Rapid {
                    p0: cur,
                    p1: next,
                    speed_mm_s: frame_speed,
                    len_mm: len,
                    contour_idx: 0,
                });
                cur = next;
            }
        }
        if segs.is_empty() {
            segs.push(TimedSeg::Rapid {
                p0: start_xy,
                p1: start_xy,
                speed_mm_s: frame_speed,
                len_mm: 0.0,
                contour_idx: 0,
            });
        }
        Trajectory::from_segs(segs, 1)
    }
}

pub struct DemoController {
    events: EventBus,
    pub fsm: SafetyFsm,
    clock: DemoClockFn,
    laser_enabled: bool,
    generation: AtomicU64,
    keep_armed_next: AtomicBool,
    snapshot: ArcSwap<MachineState>,
    inner: Mutex<DemoInner>,
}

impl DemoController {
    pub fn new(clock: Option<DemoClockFn>, laser_enabled: bool) -> Self {
        let clock = clock.unwrap_or_else(|| {
            let start = std::time::Instant::now();
            Arc::new(move || start.elapsed().as_secs_f64())
        });
        let now = clock();
        let fsm = SafetyFsm::new(None);
        fsm.set_simulator(true);
        if !laser_enabled {
            let _ = fsm.try_set_dry_run(true);
        }
        let s = MachineState::default();
        Self {
            events: EventBus::new(),
            fsm,
            clock,
            laser_enabled,
            generation: AtomicU64::new(0),
            keep_armed_next: AtomicBool::new(false),
            snapshot: ArcSwap::from_pointee(s.clone()),
            inner: Mutex::new(DemoInner {
                s,
                t: now,
                jog: BTreeMap::new(),
                traj: Trajectory::default(),
                elapsed_s: 0.0,
                snapshot_dirty: false,
                resume_mode: "process".to_string(),
                job_t0: 0.0,
                emits: false,
                keep_armed: false,
                laser_until: 0.0,
                active_alarms: Vec::new(),
                last_preflight: None,
                halts: Vec::new(),
                plugin_policy: None,
                stopped_checkpoint: None,
                is_homing: false,
                active_profile: None,
            }),
        }
    }

    fn table_extents(&self) -> (f64, f64, f64, f64) {
        if let Some(p) = self.inner.lock().active_profile.as_ref() {
            let max_x = if p.work_area_mm[0] > 0.0 {
                p.work_area_mm[0]
            } else {
                DEMO_TABLE.2
            };
            let max_y = if p.work_area_mm[1] > 0.0 {
                p.work_area_mm[1]
            } else {
                DEMO_TABLE.3
            };
            return (0.0, 0.0, max_x, max_y);
        }
        DEMO_TABLE
    }

    pub fn travel_limits(&self) -> TravelLimits {
        if let Some(p) = self.inner.lock().active_profile.as_ref() {
            let max_x = if p.work_area_mm[0] > 0.0 {
                p.work_area_mm[0]
            } else {
                DEMO_TABLE.2
            };
            let max_y = if p.work_area_mm[1] > 0.0 {
                p.work_area_mm[1]
            } else {
                DEMO_TABLE.3
            };
            return TravelLimits::new((0.0, max_x), (0.0, max_y), format!("profile:{}", p.id));
        }
        TravelLimits::new(
            (DEMO_TABLE.0, DEMO_TABLE.2),
            (DEMO_TABLE.1, DEMO_TABLE.3),
            "demo table",
        )
    }

    pub fn keep_armed_after_next_job(&self, on: bool) {
        self.keep_armed_next.store(on, Ordering::SeqCst);
    }

    fn take_keep_armed(&self) -> bool {
        self.keep_armed_next.swap(false, Ordering::SeqCst)
    }

    fn invalidate_starts(&self) {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.keep_armed_next.store(false, Ordering::SeqCst);
    }

    pub fn halts(&self) -> Vec<String> {
        self.inner.lock().halts.clone()
    }

    pub fn raise_fault(&self, reason: &str) {
        let _ = self.fsm.raise_fault(reason);
        self.invalidate_starts();
        self.events.publish(MachineEvent::Log {
            message: headline(reason).to_string(),
            level: 40,
            detail: reason.to_string(),
        });
        MachineApi::safe_halt(self, reason);
    }

    fn advance(&self) -> Vec<MachineEvent> {
        let now = (self.clock)();
        let mut events_out = Vec::new();
        let mut finished: Option<(String, bool, String, f64, bool)> = None;
        {
            let mut inner = self.inner.lock();
            let table_max_x = inner
                .active_profile
                .as_ref()
                .map(|p| p.work_area_mm[0])
                .filter(|&w| w > 0.0)
                .unwrap_or(DEMO_TABLE.2);
            let table_max_y = inner
                .active_profile
                .as_ref()
                .map(|p| p.work_area_mm[1])
                .filter(|&h| h > 0.0)
                .unwrap_or(DEMO_TABLE.3);
            let dt = (now - inner.t).max(0.0);
            inner.t = now;
            let mut dirty = inner.snapshot_dirty;
            if !inner.jog.is_empty() && dt > 0.0 {
                let jog_copy: Vec<_> = inner.jog.iter().map(|(k, &v)| (k.clone(), v)).collect();
                for (axis, (dir, v)) in jog_copy {
                    let delta = dir as f64 * v * dt;
                    if delta != 0.0 {
                        match axis.as_str() {
                            "X" => inner.s.x += delta,
                            "Y" => inner.s.y += delta,
                            "Z" => inner.s.z += delta,
                            "W" => inner.s.w += delta,
                            _ => {}
                        }
                        dirty = true;
                    }
                }
            }
            let st = self.fsm.status();
            if !inner.traj.is_empty()
                && matches!(
                    inner.s.mode.as_str(),
                    "process" | "frame" | "dry_run" | "origin"
                )
            {
                let total_t = inner.traj.total_time_s;
                let total_c = inner.traj.total_contours;
                let prev_elapsed = inner.elapsed_s;
                inner.elapsed_s = (inner.elapsed_s + dt).min(total_t);
                let sample = inner
                    .traj
                    .sample_at(inner.elapsed_s, (inner.s.x, inner.s.y));
                let nx = sample.x.clamp(DEMO_TABLE.0, table_max_x);
                let ny = sample.y.clamp(DEMO_TABLE.1, table_max_y);
                let progress = if total_t > 0.0 {
                    (inner.elapsed_s / total_t).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                let eta_s = (total_t - inner.elapsed_s).max(0.0);
                let laser_on = inner.emits && st.armed && sample.is_emitting;

                if inner.elapsed_s != prev_elapsed
                    || inner.s.x != nx
                    || inner.s.y != ny
                    || inner.s.progress != progress
                    || inner.s.eta_s != eta_s
                    || inner.s.total_time_s != total_t
                    || inner.s.current_contour != sample.contour_idx
                    || inner.s.total_contours != total_c
                    || inner.s.is_rapid != sample.is_rapid
                    || inner.s.speed != sample.speed_mm_s
                    || inner.s.outputs.get("laser").copied().unwrap_or(false) != laser_on
                {
                    inner.s.x = nx;
                    inner.s.y = ny;
                    inner.s.progress = progress;
                    inner.s.elapsed_s = inner.elapsed_s;
                    inner.s.eta_s = eta_s;
                    inner.s.total_time_s = total_t;
                    inner.s.current_contour = sample.contour_idx;
                    inner.s.total_contours = total_c;
                    inner.s.is_rapid = sample.is_rapid;
                    inner.s.speed = sample.speed_mm_s;
                    inner.s.outputs.insert("laser".to_string(), laser_on);
                    dirty = true;
                }

                if inner.elapsed_s >= total_t {
                    let mode = inner.s.mode.clone();
                    let was_homing = inner.is_homing;
                    inner.is_homing = false;
                    if mode == "origin" && was_homing {
                        inner.s.homed = true;
                        events_out.push(MachineEvent::HomingDone { ok: true });
                    }
                    inner.traj.clear();
                    inner.elapsed_s = 0.0;
                    inner.s.mode = "ready".to_string();
                    inner.s.speed = 0.0;
                    inner.s.progress = 1.0;
                    inner.s.elapsed_s = total_t;
                    inner.s.eta_s = 0.0;
                    inner.s.current_contour = total_c;
                    inner.s.is_rapid = false;
                    inner.s.outputs.insert("laser".to_string(), false);
                    dirty = true;
                    if mode != "origin" {
                        let keep = inner.keep_armed;
                        inner.keep_armed = false;
                        finished = Some((
                            mode,
                            true,
                            "done".to_string(),
                            now - inner.job_t0,
                            inner.emits && !keep,
                        ));
                    }
                }
            } else if inner.jog.is_empty() && inner.s.mode != "pause" && inner.s.speed != 0.0 {
                inner.s.speed = 0.0;
                dirty = true;
            }
            let cx = inner.s.x.clamp(DEMO_TABLE.0, table_max_x);
            let cy = inner.s.y.clamp(DEMO_TABLE.1, table_max_y);
            if cx != inner.s.x || cy != inner.s.y {
                inner.s.x = cx;
                inner.s.y = cy;
                dirty = true;
            }
            if inner.laser_until > 0.0 && now >= inner.laser_until {
                inner.laser_until = 0.0;
                inner.s.outputs.insert("laser".to_string(), false);
                dirty = true;
            }
            let safety_str = st.state.as_str();
            if inner.s.safety != safety_str
                || inner.s.armed != st.armed
                || inner.s.fault != st.fault
            {
                inner.s.safety = safety_str.to_string();
                inner.s.armed = st.armed;
                inner.s.fault = st.fault;
                dirty = true;
            }
            if dirty {
                inner.snapshot_dirty = false;
                self.snapshot.store(Arc::new(inner.s.clone()));
            }
        }
        if let Some((mode, ok, reason, dur, disarm)) = finished {
            self.fsm.job_ended(&reason, disarm);
            let mut inner = self.inner.lock();
            let st = self.fsm.status();
            let safety_str = st.state.as_str();
            if inner.s.safety != safety_str
                || inner.s.armed != st.armed
                || inner.s.fault != st.fault
            {
                inner.s.safety = safety_str.to_string();
                inner.s.armed = st.armed;
                inner.s.fault = st.fault;
                inner.snapshot_dirty = false;
                self.snapshot.store(Arc::new(inner.s.clone()));
            }
            drop(inner);
            events_out.push(MachineEvent::JobFinished {
                mode,
                ok,
                reason,
                resume: false,
                tracked: true,
                duration_s: dur,
            });
        }
        events_out
    }

    fn advance_and_publish(&self) {
        for ev in self.advance() {
            self.events.publish(ev);
        }
    }

    fn sync_safety_and_store(&self) {
        let st = self.fsm.status();
        let safety_str = st.state.as_str();
        let mut inner = self.inner.lock();
        inner.s.safety = safety_str.to_string();
        inner.s.armed = st.armed;
        inner.s.fault = st.fault;
        inner.snapshot_dirty = false;
        self.snapshot.store(Arc::new(inner.s.clone()));
    }

    fn run_trajectory(&self, traj: Trajectory, mode: &str, emits: bool, is_homing: bool) -> bool {
        self.run_trajectory_at(traj, mode, emits, 0.0, false, is_homing)
    }

    fn run_trajectory_at(
        &self,
        traj: Trajectory,
        mode: &str,
        emits: bool,
        start_elapsed_s: f64,
        resume: bool,
        is_homing: bool,
    ) -> bool {
        if mode != "origin" && self.fsm.job_started(emits).is_err() {
            return false;
        }
        let st = self.fsm.status();
        let now = (self.clock)();
        let len = traj.total_len_mm;
        let t_start = start_elapsed_s.clamp(0.0, traj.total_time_s);
        {
            let mut inner = self.inner.lock();
            if mode != "origin" {
                inner.emits = emits;
                inner.keep_armed = if mode != "frame" {
                    self.take_keep_armed()
                } else {
                    false
                };
                inner.stopped_checkpoint = None;
                inner.is_homing = false;
            } else {
                inner.is_homing = is_homing;
            }
            let sample0 = traj.sample_at(t_start, (inner.s.x, inner.s.y));
            if t_start > 0.0 {
                inner.s.x = sample0.x.clamp(DEMO_TABLE.0, DEMO_TABLE.2);
                inner.s.y = sample0.y.clamp(DEMO_TABLE.1, DEMO_TABLE.3);
            }
            inner.s.total_time_s = traj.total_time_s;
            inner.s.elapsed_s = t_start;
            inner.s.eta_s = (traj.total_time_s - t_start).max(0.0);
            inner.s.total_contours = traj.total_contours;
            inner.s.current_contour = sample0.contour_idx;
            inner.s.is_rapid = sample0.is_rapid;
            inner.s.speed = sample0.speed_mm_s;
            inner.s.mode = mode.to_string();
            inner.s.progress = if traj.total_time_s > 0.0 {
                (t_start / traj.total_time_s).clamp(0.0, 1.0)
            } else {
                0.0
            };
            inner.elapsed_s = t_start;
            inner.t = now;
            inner.job_t0 = now;
            inner.s.outputs.insert(
                "laser".to_string(),
                emits && st.armed && sample0.is_emitting,
            );
            inner.s.safety = st.state.as_str().to_string();
            inner.s.armed = st.armed;
            inner.s.fault = st.fault;
            inner.traj = traj;
            inner.snapshot_dirty = false;
            self.snapshot.store(Arc::new(inner.s.clone()));
        }
        if mode != "origin" {
            self.events.publish(MachineEvent::JobStarted {
                mode: mode.to_string(),
                info: format!("{len:.1} mm"),
                resume,
                tracked: mode != "frame",
            });
        }
        true
    }

    fn refuse_if_bad(&self, rep: PreflightReport) -> bool {
        let ok = rep.ok();
        self.inner.lock().last_preflight = Some(rep);
        if !ok {
            self.keep_armed_next.store(false, Ordering::SeqCst);
            return true;
        }
        false
    }

    fn motion_ok(&self) -> bool {
        self.inner.lock().s.connected && !self.fsm.faulted()
    }
}

impl HaltTarget for DemoController {
    fn safe_halt(&self, reason: &str) {
        MachineApi::safe_halt(self, reason);
    }

    fn raise_fault(&self, reason: &str) {
        DemoController::raise_fault(self, reason);
    }
}

impl MachineApi for DemoController {
    fn events(&self) -> &EventBus {
        &self.events
    }

    fn active_alarms(&self) -> Vec<AlarmEntry> {
        self.inner.lock().active_alarms.clone()
    }

    fn laser_enabled(&self) -> bool {
        self.laser_enabled
    }

    fn require_homed(&self) -> bool {
        false
    }

    fn last_preflight(&self) -> Option<PreflightReport> {
        self.inner.lock().last_preflight.clone()
    }

    fn connect(&self, _host: Option<&str>, _port: Option<u16>) -> bool {
        self.invalidate_starts();
        {
            let mut inner = self.inner.lock();
            inner.active_profile = None;
            inner.s.connected = true;
            inner.s.mode = "ready".to_string();
            inner.s.ftc = "ready".to_string();
            inner.s.laser = "ready".to_string();
            inner.s.link_ok = true;
            inner.snapshot_dirty = true;
        }
        self.fsm.set_simulator(true);
        if !self.laser_enabled {
            let _ = self.fsm.try_set_dry_run(true);
        }
        self.fsm.connected();
        self.advance_and_publish();
        true
    }

    fn connect_profile(&self, profile: &MachineProfile) -> bool {
        if !matches!(
            profile.endpoint,
            EndpointUri::Serial { .. }
                | EndpointUri::Tcp { .. }
                | EndpointUri::Udp { .. }
                | EndpointUri::Sim { .. }
                | EndpointUri::UsbBulk { .. }
                | EndpointUri::UsbHid { .. }
        ) {
            return false;
        }
        self.invalidate_starts();
        {
            let mut inner = self.inner.lock();
            inner.active_profile = Some(profile.clone());
            inner.s.connected = true;
            inner.s.mode = "ready".to_string();
            inner.s.ftc = if profile.has_height_follower() {
                "ready".to_string()
            } else {
                "offline".to_string()
            };
            inner.s.laser = "ready".to_string();
            inner.s.link_ok = true;
            for name in profile.io_map.keys() {
                inner.s.outputs.entry(name.clone()).or_insert(false);
            }
            inner.snapshot_dirty = true;
        }
        self.fsm.set_simulator(true);
        if !self.laser_enabled {
            let _ = self.fsm.try_set_dry_run(true);
        }
        self.fsm.connected();
        self.advance_and_publish();
        true
    }

    fn disconnect(&self) {
        self.invalidate_starts();
        if self.job_active() {
            MachineApi::safe_halt(self, "disconnect");
        }
        let snap = {
            let mut inner = self.inner.lock();
            let (x, y) = (inner.s.x, inner.s.y);
            inner.traj.clear();
            inner.stopped_checkpoint = None;
            inner.is_homing = false;
            inner.elapsed_s = 0.0;
            inner.jog.clear();
            inner.laser_until = 0.0;
            inner.s = MachineState {
                x,
                y,
                ..MachineState::default()
            };
            inner.snapshot_dirty = false;
            inner.s.clone()
        };
        self.fsm.offline("disconnected");
        self.snapshot.store(Arc::new(snap));
    }

    fn state(&self) -> MachineState {
        self.advance_and_publish();
        self.inner.lock().s.clone()
    }

    fn snapshot(&self) -> Arc<MachineState> {
        self.advance_and_publish();
        self.snapshot.load_full()
    }

    fn is_simulator(&self) -> bool {
        true
    }

    fn is_demo(&self) -> bool {
        true
    }

    fn endpoint(&self) -> Option<(String, u16)> {
        let guard = self.inner.lock();
        let prof = guard.active_profile.as_ref()?;
        match &prof.endpoint {
            EndpointUri::Udp { host, port, .. } | EndpointUri::Tcp { host, port } => {
                Some((host.clone(), *port))
            }
            _ => None,
        }
    }

    fn endpoint_uri(&self) -> Option<EndpointUri> {
        self.inner
            .lock()
            .active_profile
            .as_ref()
            .map(|p| p.endpoint.clone())
    }

    fn active_profile(&self) -> Option<MachineProfile> {
        self.inner.lock().active_profile.clone()
    }

    fn capabilities(&self) -> Option<MachineCapabilities> {
        let _ = self.table_extents();
        self.inner
            .lock()
            .active_profile
            .as_ref()
            .map(MachineProfile::default_capabilities)
    }

    fn safety(&self) -> SafetyStatus {
        self.fsm.status()
    }

    fn arm(&self, reason: &str, source: &str) -> bool {
        if self.plugin_policy_check(source, "arm", reason).is_some() {
            return false;
        }
        self.advance_and_publish();
        if self.fsm.arm().is_ok() {
            self.sync_safety_and_store();
            self.events.publish(MachineEvent::Armed);
            true
        } else {
            false
        }
    }

    fn set_plugin_policy(&self, policy: Option<PluginPolicy>) {
        self.inner.lock().plugin_policy = policy;
    }

    fn plugin_policy_check(&self, source: &str, action: &str, reason: &str) -> Option<String> {
        if !source.starts_with("plugin:") || !PLUGIN_PRIVILEGED.contains(&action) {
            return None;
        }
        let policy = self.inner.lock().plugin_policy.clone();
        match policy {
            None => Some(format!(
                "{action} refused for {source}: no plugin policy allows it"
            )),
            Some(fn_pol) => fn_pol(source, action, reason),
        }
    }

    fn start_generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    fn start_job(&self, job: &JobSpec, generation: Option<u64>) -> bool {
        if let Some(g) = generation
            && g != self.start_generation()
        {
            return false;
        }
        if !self.motion_ok() || job.points.is_empty() {
            return false;
        }
        self.advance_and_publish();
        if self.job_active() {
            return false;
        }
        let emits = job.mode == "process" && self.laser_enabled && !job.dry_run;
        let action = if job.mode == "frame" {
            PreflightAction::Frame
        } else if emits {
            PreflightAction::Start
        } else {
            PreflightAction::DryRun
        };
        let alarms: Vec<String> = self
            .inner
            .lock()
            .active_alarms
            .iter()
            .map(|a| a.text.clone())
            .collect();
        let st = self.fsm.status();
        let rep = pf_check(PreflightInput {
            action: Some(action),
            document: if job.mode != "frame" {
                job.document.as_ref()
            } else {
                None
            },
            extent: if job.mode != "frame" {
                job.cut_bounds
            } else {
                job.bounds
            },
            travel: Some(self.travel_limits()),
            homed: Some(true),
            require_homed: false,
            armed: st.armed,
            emits,
            alarms: &alarms,
            fault: &st.fault,
            selected_only: job.selected_only,
            ..PreflightInput::default()
        });
        if self.refuse_if_bad(rep) {
            return false;
        }
        let speed = if job.speed_mm_s > 0.0 {
            job.speed_mm_s
        } else {
            DEMO_RAPID / 2.0
        };
        let cur_xy = {
            let inner = self.inner.lock();
            (inner.s.x, inner.s.y)
        };
        let traj =
            DemoInner::build_point_trajectory(&job.points, cur_xy, speed, job.mode == "frame");
        self.run_trajectory(traj, &job.mode, emits, false)
    }

    fn disarm(&self, reason: &str) {
        self.invalidate_starts();
        if self.job_active() && self.fsm.armed() {
            self.stop(true);
        }
        if self.fsm.disarm(reason) {
            self.sync_safety_and_store();
            self.events.publish(MachineEvent::Disarmed {
                reason: reason.to_string(),
            });
        } else {
            self.sync_safety_and_store();
        }
    }

    fn reset_fault(&self) -> bool {
        let ok = self.fsm.reset(false).is_ok();
        self.sync_safety_and_store();
        ok
    }

    fn safe_halt(&self, reason: &str) {
        self.inner.lock().halts.push(reason.to_string());
        self.stop(true);
    }

    fn operator_action(&self, _what: &str) {}

    fn preflight(
        &self,
        action: PreflightAction,
        document: Option<&Document>,
        selected_only: bool,
        target: Option<(f64, f64)>,
    ) -> PreflightReport {
        let st = self.fsm.status();
        let emits = matches!(
            action,
            PreflightAction::Start | PreflightAction::Resume | PreflightAction::LaserTest
        ) && self.laser_enabled;
        let alarms: Vec<String> = self
            .inner
            .lock()
            .active_alarms
            .iter()
            .map(|a| a.text.clone())
            .collect();
        pf_check(PreflightInput {
            action: Some(action),
            document,
            target,
            travel: Some(self.travel_limits()),
            homed: Some(true),
            require_homed: false,
            armed: st.armed,
            emits,
            alarms: &alarms,
            fault: &st.fault,
            selected_only,
            ..PreflightInput::default()
        })
    }

    fn home(&self, axes: &str) {
        if !self.motion_ok() {
            return;
        }
        self.advance_and_publish();
        if self.job_active() {
            return;
        }
        let (cur_xy, target_xy) = {
            let mut inner = self.inner.lock();
            if axes.contains('Z') && inner.s.z != 0.0 {
                inner.s.z = 0.0;
                inner.snapshot_dirty = true;
            }
            let cur = (inner.s.x, inner.s.y);
            let target = (
                if axes.contains('X') { 0.0 } else { inner.s.x },
                if axes.contains('Y') { 0.0 } else { inner.s.y },
            );
            (cur, target)
        };
        let traj = DemoInner::build_point_trajectory(&[target_xy], cur_xy, DEMO_RAPID, true);
        let _ = self.run_trajectory(traj, "origin", false, true);
    }

    fn jog_start(&self, axis: &str, direction: i32, fast: bool) {
        if !self.motion_ok() {
            return;
        }
        self.advance_and_publish();
        if self.job_active() {
            return;
        }
        let mut inner = self.inner.lock();
        inner.jog.insert(
            axis.to_ascii_uppercase(),
            (
                if direction > 0 { 1 } else { -1 },
                if fast { DEMO_JOG_FAST } else { DEMO_JOG_SLOW },
            ),
        );
        inner.s.mode = "jog".to_string();
        inner.snapshot_dirty = true;
    }

    fn jog_stop(&self, axis: Option<&str>) {
        self.advance_and_publish();
        let mut inner = self.inner.lock();
        if let Some(a) = axis {
            inner.jog.remove(&a.to_ascii_uppercase());
        } else {
            inner.jog.clear();
        }
        if inner.jog.is_empty() && inner.s.mode == "jog" {
            inner.s.mode = "ready".to_string();
            inner.snapshot_dirty = true;
        }
    }

    fn jog_keepalive(&self) {}

    fn jog_step(&self, axis: &str, direction: i32, step_mm: f64, _fast: bool) {
        if !self.motion_ok() {
            return;
        }
        self.advance_and_publish();
        if self.job_active() {
            return;
        }
        let delta = if direction > 0 { step_mm } else { -step_mm };
        let mut inner = self.inner.lock();
        match axis.to_ascii_uppercase().as_str() {
            "X" => inner.s.x += delta,
            "Y" => inner.s.y += delta,
            "Z" => inner.s.z += delta,
            "W" => inner.s.w += delta,
            _ => return,
        }
        inner.snapshot_dirty = true;
    }

    fn move_to(&self, x: f64, y: f64) {
        if !self.motion_ok() {
            return;
        }
        self.advance_and_publish();
        if self.job_active() {
            return;
        }
        let rep = self.preflight(PreflightAction::Move, None, false, Some((x, y)));
        if self.refuse_if_bad(rep) {
            return;
        }
        let cur_xy = {
            let inner = self.inner.lock();
            (inner.s.x, inner.s.y)
        };
        let traj = DemoInner::build_point_trajectory(&[(x, y)], cur_xy, DEMO_RAPID, true);
        let _ = self.run_trajectory(traj, "origin", false, false);
    }

    fn move_by(&self, dx: f64, dy: f64, _speed: Option<f64>, _acc: Option<f64>) {
        let (x, y) = self.head_position(false);
        self.move_to(x + dx, y + dy);
    }

    fn set_origin(&self) {}

    fn go_origin_point(&self) {
        self.move_to(0.0, 0.0);
    }

    fn set_output(&self, name: &str, on: bool) -> Result<(), String> {
        let mut inner = self.inner.lock();
        if !inner.s.outputs.contains_key(name) {
            return Err(format!("unknown output '{name}'"));
        }
        if on && matches!(name, "laser" | "shutter") && !self.fsm.armed() {
            return Err(format!("output {name} refused: not armed"));
        }
        inner.s.outputs.insert(name.to_string(), on);
        inner.snapshot_dirty = true;
        Ok(())
    }

    fn set_gas_type(&self, gas_type: i32) {
        let mut inner = self.inner.lock();
        if inner.s.gas_type != gas_type {
            inner.s.gas_type = gas_type;
            inner.snapshot_dirty = true;
        }
    }

    fn set_laser_power(&self, pct: f64) {
        let mut inner = self.inner.lock();
        if inner.s.laser_power_pct != pct {
            inner.s.laser_power_pct = pct;
            inner.snapshot_dirty = true;
        }
    }

    fn laser_press(&self) {
        let _ = self.set_output("laser", true);
    }

    fn laser_release(&self) {
        let _ = self.set_output("laser", false);
    }

    fn laser_off(&self) {
        let mut inner = self.inner.lock();
        if inner.s.outputs.get("laser").copied().unwrap_or(false) {
            inner.s.outputs.insert("laser".to_string(), false);
            inner.snapshot_dirty = true;
        }
    }

    fn laser_test(&self, duration_s: f64, power_pct: Option<f64>) {
        if !self.motion_ok() || !self.fsm.armed() {
            return;
        }
        self.advance_and_publish();
        if self.job_active() {
            return;
        }
        let now = (self.clock)();
        let mut inner = self.inner.lock();
        if let Some(p) = power_pct {
            inner.s.laser_power_pct = p;
        }
        inner.s.outputs.insert("laser".to_string(), true);
        inner.laser_until = now + duration_s.max(0.0);
        inner.snapshot_dirty = true;
    }

    fn start(&self, document: &Document, selected_only: bool) {
        if !self.motion_ok() {
            return;
        }
        self.advance_and_publish();
        {
            let inner = self.inner.lock();
            if inner.s.mode == "pause" {
                if inner.resume_mode == "process" && !inner.traj.is_empty() {
                    drop(inner);
                    self.resume("exact", Some(document));
                }
                return;
            }
        }
        if self.job_active() {
            return;
        }
        let cur_xy = {
            let inner = self.inner.lock();
            (inner.s.x, inner.s.y)
        };
        let traj = DemoInner::build_doc_trajectory(document, cur_xy, selected_only, true);
        if traj.is_empty() {
            return;
        }
        let emits = self.laser_enabled;
        let rep = self.preflight(
            if emits {
                PreflightAction::Start
            } else {
                PreflightAction::DryRun
            },
            Some(document),
            selected_only,
            None,
        );
        if self.refuse_if_bad(rep) {
            return;
        }
        let _ = self.run_trajectory(traj, "process", emits, false);
    }

    fn dry_run(&self, document: &Document) {
        if !self.motion_ok() {
            return;
        }
        self.advance_and_publish();
        if self.job_active() {
            return;
        }
        let cur_xy = {
            let inner = self.inner.lock();
            (inner.s.x, inner.s.y)
        };
        let traj = DemoInner::build_doc_trajectory(document, cur_xy, false, false);
        if traj.is_empty() {
            return;
        }
        let rep = self.preflight(PreflightAction::DryRun, Some(document), false, None);
        if self.refuse_if_bad(rep) {
            return;
        }
        let _ = self.run_trajectory(traj, "dry_run", false, false);
    }

    fn frame(&self, document: &Document) {
        if !self.motion_ok() {
            return;
        }
        self.advance_and_publish();
        if self.job_active() {
            return;
        }
        let bb = document.bbox();
        if bb.is_empty() {
            return;
        }
        let rep = self.preflight(PreflightAction::Frame, None, false, None);
        if self.refuse_if_bad(rep) {
            return;
        }
        let cur_xy = {
            let inner = self.inner.lock();
            (inner.s.x, inner.s.y)
        };
        let traj = DemoInner::build_frame_trajectory(bb.to_tuple(), cur_xy);
        let _ = self.run_trajectory(traj, "frame", false, false);
    }

    fn pause(&self) {
        self.advance_and_publish();
        let paused = {
            let mut inner = self.inner.lock();
            if matches!(inner.s.mode.as_str(), "process" | "dry_run" | "frame") {
                inner.resume_mode = inner.s.mode.clone();
                inner.s.mode = "pause".to_string();
                inner.s.speed = 0.0;
                inner.s.outputs.insert("laser".to_string(), false);
                inner.snapshot_dirty = true;
                true
            } else {
                false
            }
        };
        if paused {
            self.fsm.job_paused(true);
            self.sync_safety_and_store();
        }
    }

    fn resume(&self, resume_kind: &str, document: Option<&Document>) {
        self.advance_and_publish();
        if !self.motion_ok() {
            return;
        }
        let now = (self.clock)();
        let armed_live = self.laser_enabled && self.fsm.armed();

        // Case 1: resume from active pause.
        let resumed_from_pause = {
            let mut inner = self.inner.lock();
            if inner.s.mode == "pause" {
                if matches!(resume_kind, "contour_start" | "cut_remaining") {
                    inner.elapsed_s = inner.traj.contour_start_time(inner.s.current_contour);
                }
                inner.s.mode = inner.resume_mode.clone();
                let total_t = inner.traj.total_time_s;
                let sample = inner
                    .traj
                    .sample_at(inner.elapsed_s, (inner.s.x, inner.s.y));
                inner.s.x = sample.x.clamp(DEMO_TABLE.0, DEMO_TABLE.2);
                inner.s.y = sample.y.clamp(DEMO_TABLE.1, DEMO_TABLE.3);
                inner.s.elapsed_s = inner.elapsed_s;
                inner.s.eta_s = (total_t - inner.elapsed_s).max(0.0);
                inner.s.progress = if total_t > 0.0 {
                    (inner.elapsed_s / total_t).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                inner.s.current_contour = sample.contour_idx;
                inner.s.speed = sample.speed_mm_s;
                inner.s.is_rapid = sample.is_rapid;
                inner.t = now;
                let laser_on = inner.emits && armed_live && sample.is_emitting;
                inner.s.outputs.insert("laser".to_string(), laser_on);
                inner.snapshot_dirty = true;
                true
            } else {
                false
            }
        };
        if resumed_from_pause {
            self.fsm.job_resumed();
            self.sync_safety_and_store();
            return;
        }

        // Case 2: resume from stopped checkpoint or fresh document.
        if self.job_active() {
            return;
        }
        let launch = {
            let inner = self.inner.lock();
            if inner.s.mode != "ready" {
                return;
            }
            let cur_xy = (inner.s.x, inner.s.y);
            if let Some(cp) = inner.stopped_checkpoint.clone() {
                let (run_mode, emits) = if cp.mode == "process" && cp.emits {
                    if armed_live {
                        ("process".to_string(), true)
                    } else {
                        ("dry_run".to_string(), false)
                    }
                } else {
                    (cp.mode.clone(), false)
                };
                let traj = if !cp.traj.is_empty() && !(cp.emits && !emits && document.is_some()) {
                    cp.traj
                } else if let Some(doc) = document {
                    if cp.mode == "frame" {
                        let bb = doc.bbox();
                        if bb.is_empty() {
                            cp.traj
                        } else {
                            DemoInner::build_frame_trajectory(bb.to_tuple(), cur_xy)
                        }
                    } else {
                        DemoInner::build_doc_trajectory(doc, cur_xy, false, emits)
                    }
                } else {
                    cp.traj
                };
                if traj.is_empty() {
                    None
                } else {
                    let start_elapsed_s =
                        if matches!(resume_kind, "contour_start" | "cut_remaining") {
                            traj.contour_start_time(cp.contour_idx)
                                .min(traj.total_time_s)
                        } else {
                            cp.elapsed_s.min(traj.total_time_s)
                        };
                    Some((traj, run_mode, emits, start_elapsed_s))
                }
            } else if let Some(doc) = document {
                let (run_mode, emits) = if armed_live {
                    ("process".to_string(), true)
                } else {
                    ("dry_run".to_string(), false)
                };
                let traj = DemoInner::build_doc_trajectory(doc, cur_xy, false, emits);
                if traj.is_empty() {
                    None
                } else {
                    Some((traj, run_mode, emits, 0.0))
                }
            } else {
                None
            }
        };
        if let Some((traj, run_mode, emits, start_elapsed_s)) = launch {
            let _ = self.run_trajectory_at(traj, &run_mode, emits, start_elapsed_s, true, false);
        }
    }

    fn has_stopped_checkpoint(&self) -> bool {
        self.inner.lock().stopped_checkpoint.is_some()
    }

    fn resume_at_contour(
        &self,
        _mode: &str,
        document: &Document,
        part_index: usize,
        contour_index: usize,
    ) -> bool {
        self.advance_and_publish();
        if !self.motion_ok() {
            return false;
        }
        let Some(flat_idx) = toolpath_contour_index(document, part_index, contour_index) else {
            return false;
        };
        let now = (self.clock)();
        let armed_live = self.laser_enabled && self.fsm.armed();

        let paused_ok = {
            let mut inner = self.inner.lock();
            if inner.s.mode == "pause"
                && !inner.traj.is_empty()
                && flat_idx < inner.traj.total_contours
            {
                inner.elapsed_s = inner.traj.contour_start_time(flat_idx);
                inner.s.mode = inner.resume_mode.clone();
                let total_t = inner.traj.total_time_s;
                let sample = inner
                    .traj
                    .sample_at(inner.elapsed_s, (inner.s.x, inner.s.y));
                inner.s.x = sample.x.clamp(DEMO_TABLE.0, DEMO_TABLE.2);
                inner.s.y = sample.y.clamp(DEMO_TABLE.1, DEMO_TABLE.3);
                inner.s.elapsed_s = inner.elapsed_s;
                inner.s.eta_s = (total_t - inner.elapsed_s).max(0.0);
                inner.s.progress = if total_t > 0.0 {
                    (inner.elapsed_s / total_t).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                inner.s.current_contour = sample.contour_idx;
                inner.s.speed = sample.speed_mm_s;
                inner.s.is_rapid = sample.is_rapid;
                inner.t = now;
                let laser_on = inner.emits && armed_live && sample.is_emitting;
                inner.s.outputs.insert("laser".to_string(), laser_on);
                inner.snapshot_dirty = true;
                true
            } else {
                false
            }
        };
        if paused_ok {
            self.fsm.job_resumed();
            self.sync_safety_and_store();
            return true;
        }
        if self.job_active() {
            return false;
        }
        let launch = {
            let inner = self.inner.lock();
            if inner.s.mode != "ready" {
                return false;
            }
            let (run_mode, emits) = match inner.stopped_checkpoint.as_ref().map(|c| c.mode.as_str())
            {
                Some("dry_run") => ("dry_run".to_string(), false),
                Some("frame") => ("frame".to_string(), false),
                _ => {
                    if armed_live {
                        ("process".to_string(), true)
                    } else {
                        ("dry_run".to_string(), false)
                    }
                }
            };
            let traj =
                DemoInner::build_doc_trajectory(document, (inner.s.x, inner.s.y), false, emits);
            if traj.is_empty() {
                None
            } else {
                let start_s = traj.contour_start_time(flat_idx).min(traj.total_time_s);
                Some((traj, run_mode, emits, start_s))
            }
        };
        if let Some((traj, run_mode, emits, start_s)) = launch {
            self.run_trajectory_at(traj, &run_mode, emits, start_s, true, false)
        } else {
            false
        }
    }

    fn recut_single_contour(
        &self,
        document: &Document,
        part_index: usize,
        contour_index: usize,
    ) -> bool {
        self.advance_and_publish();
        if !self.motion_ok() || self.job_active() {
            return false;
        }
        let Some(part) = document.parts.get(part_index) else {
            return false;
        };
        let Some(contour) = part.contours.get(contour_index) else {
            return false;
        };
        let mut single_part = part.clone();
        single_part.contours = vec![contour.clone()];
        single_part.selected = true;
        let mut single_doc = document.clone();
        single_doc.parts = vec![single_part];
        if self.fsm.armed() && self.laser_enabled {
            self.start(&single_doc, false);
        } else {
            self.dry_run(&single_doc);
        }
        self.job_active()
    }

    fn stop(&self, _wait: bool) {
        self.invalidate_starts();
        self.advance_and_publish();
        let fsm_active = self.job_active();
        let (was, mode, dur, disarm) = {
            let mut inner = self.inner.lock();
            let was = fsm_active
                && matches!(
                    inner.s.mode.as_str(),
                    "process" | "dry_run" | "frame" | "pause"
                );
            let mode = if inner.s.mode == "pause" {
                inner.resume_mode.clone()
            } else {
                inner.s.mode.clone()
            };
            if was
                && !inner.traj.is_empty()
                && matches!(mode.as_str(), "process" | "dry_run" | "frame")
            {
                inner.stopped_checkpoint = Some(StoppedCheckpoint {
                    traj: inner.traj.clone(),
                    elapsed_s: inner.elapsed_s,
                    mode: mode.clone(),
                    emits: inner.emits,
                    contour_idx: inner.s.current_contour,
                });
            }
            inner.traj.clear();
            inner.is_homing = false;
            inner.elapsed_s = 0.0;
            inner.jog.clear();
            inner.laser_until = 0.0;
            inner.s.mode = if inner.s.connected {
                "ready".to_string()
            } else {
                "offline".to_string()
            };
            inner.s.progress = 0.0;
            inner.s.current_contour = 0;
            inner.s.total_contours = 0;
            inner.s.speed = 0.0;
            inner.s.elapsed_s = 0.0;
            inner.s.eta_s = 0.0;
            inner.s.total_time_s = 0.0;
            inner.s.is_rapid = false;
            inner.s.outputs.insert("laser".to_string(), false);
            inner.snapshot_dirty = true;
            let dur = (self.clock)() - inner.job_t0;
            let disarm = inner.emits;
            inner.emits = false;
            inner.keep_armed = false;
            (was, mode, dur, disarm)
        };
        if was {
            self.fsm.job_ended("stopped", disarm);
        }
        self.sync_safety_and_store();
        if was {
            self.events.publish(MachineEvent::JobFinished {
                mode,
                ok: false,
                reason: "stopped".to_string(),
                resume: false,
                tracked: true,
                duration_s: dur,
            });
        }
    }

    fn step_backward(&self, length_mm: f64) {
        self.advance_and_publish();
        let mut inner = self.inner.lock();
        if !inner.traj.is_empty() && inner.s.mode == "pause" {
            let cur_d = inner.traj.distance_at_time(inner.elapsed_s);
            let new_d = (cur_d - length_mm).max(0.0);
            inner.elapsed_s = inner.traj.time_for_distance(new_d);
            let sample = inner
                .traj
                .sample_at(inner.elapsed_s, (inner.s.x, inner.s.y));
            inner.s.x = sample.x.clamp(DEMO_TABLE.0, DEMO_TABLE.2);
            inner.s.y = sample.y.clamp(DEMO_TABLE.1, DEMO_TABLE.3);
            inner.s.elapsed_s = inner.elapsed_s;
            inner.s.eta_s = (inner.traj.total_time_s - inner.elapsed_s).max(0.0);
            inner.s.progress = if inner.traj.total_time_s > 0.0 {
                (inner.elapsed_s / inner.traj.total_time_s).clamp(0.0, 1.0)
            } else {
                1.0
            };
            inner.s.current_contour = sample.contour_idx;
            inner.s.is_rapid = sample.is_rapid;
            inner.snapshot_dirty = false;
            self.snapshot.store(Arc::new(inner.s.clone()));
        }
    }

    fn step_forward(&self, length_mm: f64) {
        self.advance_and_publish();
        let mut inner = self.inner.lock();
        if !inner.traj.is_empty() && inner.s.mode == "pause" {
            let cur_d = inner.traj.distance_at_time(inner.elapsed_s);
            let new_d = (cur_d + length_mm).min(inner.traj.total_len_mm);
            inner.elapsed_s = inner.traj.time_for_distance(new_d);
            let sample = inner
                .traj
                .sample_at(inner.elapsed_s, (inner.s.x, inner.s.y));
            inner.s.x = sample.x.clamp(DEMO_TABLE.0, DEMO_TABLE.2);
            inner.s.y = sample.y.clamp(DEMO_TABLE.1, DEMO_TABLE.3);
            inner.s.elapsed_s = inner.elapsed_s;
            inner.s.eta_s = (inner.traj.total_time_s - inner.elapsed_s).max(0.0);
            inner.s.progress = if inner.traj.total_time_s > 0.0 {
                (inner.elapsed_s / inner.traj.total_time_s).clamp(0.0, 1.0)
            } else {
                1.0
            };
            inner.s.current_contour = sample.contour_idx;
            inner.s.is_rapid = sample.is_rapid;
            inner.snapshot_dirty = false;
            self.snapshot.store(Arc::new(inner.s.clone()));
        }
    }

    fn job_active(&self) -> bool {
        self.fsm.state().is_job_state()
    }

    fn job_phase(&self) -> JobPhase {
        match self.fsm.state() {
            SafetyState::Running { .. } => JobPhase::Running,
            SafetyState::Paused {
                has_breakpoint: true,
                ..
            } => JobPhase::AtBreakpoint,
            SafetyState::Paused {
                has_breakpoint: false,
                ..
            } => JobPhase::Holding,
            _ => JobPhase::Idle,
        }
    }

    fn head_position(&self, _fresh: bool) -> (f64, f64) {
        let s = self.state();
        (s.x, s.y)
    }

    fn clear_alarms(&self) {
        let mut inner = self.inner.lock();
        if !inner.s.alarms.is_empty() || !inner.active_alarms.is_empty() {
            inner.s.alarms.clear();
            inner.active_alarms.clear();
            inner.snapshot_dirty = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rslaser_model::{Contour, Craft, Line, Part, Point, Segment};

    fn rect_contour(x: f64, y: f64, w: f64, h: f64) -> Contour {
        Contour::new(
            vec![
                Segment::Line(Line::new(Point::new(x, y), Point::new(x + w, y))),
                Segment::Line(Line::new(Point::new(x + w, y), Point::new(x + w, y + h))),
                Segment::Line(Line::new(Point::new(x + w, y + h), Point::new(x, y + h))),
                Segment::Line(Line::new(Point::new(x, y + h), Point::new(x, y))),
            ],
            true,
        )
    }

    fn make_two_layer_doc() -> Document {
        let mut doc = Document::default();
        let mut l0 = LayerParams::default();
        l0.index = 0;
        l0.speed = 50.0;
        l0.params.insert("GP.ManuType".into(), 2.0);
        l0.params.insert("GP.DrillDelay0".into(), 500.0);
        doc.layers.insert(0, l0);

        let mut l1 = LayerParams::default();
        l1.index = 1;
        l1.speed = 100.0;
        doc.layers.insert(1, l1);

        let mut c0 = Craft::default();
        c0.layer = 0;
        // Closed 50x25 rectangle on layer 0 (perimeter 150 mm at 50 mm/s = 3.0 s)
        let mut p0 = Part::new("P0", vec![rect_contour(10.0, 0.0, 50.0, 25.0)], c0);
        p0.layer = Some(0);
        doc.parts.push(p0);

        let mut c1 = Craft::default();
        c1.layer = 1;
        // 100x50 rectangle starting at (110, 0) (rapid 100 mm at 400 mm/s = 0.25 s, cut 300 mm at 100 mm/s = 3.0 s)
        let mut p1 = Part::new("P1", vec![rect_contour(110.0, 0.0, 100.0, 50.0)], c1);
        p1.layer = Some(1);
        doc.parts.push(p1);
        doc
    }

    #[test]
    fn timed_process_trajectory_respects_speeds_pierce_rapid_laser_and_eta() {
        let now = Arc::new(Mutex::new(0.0_f64));
        let now_c = Arc::clone(&now);
        let ctl = DemoController::new(Some(Arc::new(move || *now_c.lock())), true);
        let seen_finished = Arc::new(Mutex::new(Vec::new()));
        let seen_c = Arc::clone(&seen_finished);
        let _sub = ctl.events().subscribe(Arc::new(move |env| {
            if let MachineEvent::JobFinished {
                mode, ok, reason, ..
            } = &env.event
            {
                seen_c.lock().push((mode.clone(), *ok, reason.clone()));
            }
        }));

        assert!(ctl.connect(None, None));
        assert!(ctl.arm("cut", "operator"));

        let doc = make_two_layer_doc();
        // CamParams::default() uses start_mode=0 (long-side midpoint; Craft::default() lead_in.length=2.0):
        //   P0 starts at (35, 0), P1 starts at (160, 0).
        // Rapid(0,0 -> 35,0): 35/400 = 0.0875s
        // Pierce layer 0: 0.500s
        // Cut layer 0 (150mm @ 50mm/s): 3.000s
        // Rapid(35,0 -> 160,0): 125/400 = 0.3125s
        // Cut layer 1 (300mm @ 100mm/s): 3.000s
        // Total = 6.900s
        ctl.start(&doc, false);
        let s0 = ctl.snapshot();
        assert_eq!(s0.mode, "process");
        assert_eq!(s0.total_contours, 2);
        assert_eq!(s0.current_contour, 0);
        assert!(s0.is_rapid);
        assert!(!s0.outputs["laser"], "laser must stay off during rapid");
        assert!((s0.total_time_s - 6.900).abs() < 1e-6);
        assert!((s0.eta_s - 6.900).abs() < 1e-6);

        // During pierce dwell on contour 0
        *now.lock() = 0.25;
        let sp = ctl.snapshot();
        assert!(!sp.is_rapid);
        assert!(
            sp.outputs["laser"],
            "laser must fire during pierce when armed"
        );
        assert!((sp.x - 35.0).abs() < 1e-6 && sp.y.abs() < 1e-6);
        assert!((sp.speed - 0.0).abs() < 1e-6);
        assert!((sp.eta_s - 6.650).abs() < 1e-6);

        // Mid-cut on contour 0 (t = 0.9875 => 0.4s into cut => 20 mm along bottom edge from x=35)
        *now.lock() = 0.9875;
        let sc0 = ctl.snapshot();
        assert!(!sc0.is_rapid);
        assert!(sc0.outputs["laser"]);
        assert_eq!(sc0.current_contour, 0);
        assert!((sc0.speed - 50.0).abs() < 1e-6);
        assert!((sc0.x - 55.0).abs() < 1e-6 && sc0.y.abs() < 1e-6);
        assert!((sc0.progress - 0.9875 / 6.900).abs() < 1e-6);
        assert!((sc0.eta_s - 5.9125).abs() < 1e-6);

        // During rapid between contour 0 and contour 1 (t = 3.74375 => halfway from x=35 to x=160)
        *now.lock() = 3.74375;
        let sr = ctl.snapshot();
        assert!(sr.is_rapid);
        assert!(
            !sr.outputs["laser"],
            "laser must turn off during inter-contour rapid"
        );
        assert_eq!(sr.current_contour, 1);
        assert!((sr.speed - DEMO_RAPID).abs() < 1e-6);
        assert!((sr.x - 97.5).abs() < 1e-6);

        // Pause/step/resume mid-contour 1 (t = 4.2 => 0.3s into contour 1 => x=190)
        *now.lock() = 4.2;
        ctl.pause();
        let spaused = ctl.snapshot();
        assert_eq!(spaused.mode, "pause");
        assert!(!spaused.outputs["laser"]);
        assert!((spaused.x - 190.0).abs() < 1e-6);
        ctl.step_backward(20.0);
        let sback = ctl.snapshot();
        assert!((sback.x - 170.0).abs() < 1e-6);
        ctl.step_forward(10.0);
        let sfwd = ctl.snapshot();
        assert!((sfwd.x - 180.0).abs() < 1e-6);
        ctl.resume("exact", None);
        let sres = ctl.snapshot();
        assert_eq!(sres.mode, "process");
        assert!(sres.outputs["laser"]);

        // Complete the job
        *now.lock() = 8.0;
        let sdone = ctl.snapshot();
        assert_eq!(sdone.mode, "ready");
        assert!((sdone.progress - 1.0).abs() < 1e-9);
        assert!((sdone.eta_s - 0.0).abs() < 1e-9);
        assert!(!sdone.outputs["laser"]);
        assert!(
            !sdone.armed,
            "armed process job must auto-disarm on completion"
        );
        assert_eq!(
            *seen_finished.lock(),
            vec![("process".to_string(), true, "done".to_string())]
        );
    }

    #[test]
    fn dry_run_skips_pierce_and_keeps_laser_off_even_when_armed() {
        let now = Arc::new(Mutex::new(0.0_f64));
        let now_c = Arc::clone(&now);
        let ctl = DemoController::new(Some(Arc::new(move || *now_c.lock())), true);
        assert!(ctl.connect(None, None));
        assert!(ctl.arm("test", "operator"));

        let doc = make_two_layer_doc();
        ctl.dry_run(&doc);
        let s0 = ctl.snapshot();
        assert_eq!(s0.mode, "dry_run");
        // Same as process minus the 0.500s pierce dwell => 6.400s
        assert!((s0.total_time_s - 6.400).abs() < 1e-6);
        assert!(!s0.outputs["laser"]);

        *now.lock() = 1.0;
        let smid = ctl.snapshot();
        assert!(!smid.outputs["laser"], "dry_run must never fire laser");
        assert!((smid.eta_s - 5.400).abs() < 1e-6);
    }

    #[test]
    fn frame_traverses_bbox_perimeter_with_eta_and_emits_job_finished() {
        let now = Arc::new(Mutex::new(0.0_f64));
        let now_c = Arc::clone(&now);
        let ctl = DemoController::new(Some(Arc::new(move || *now_c.lock())), true);
        let finished = Arc::new(Mutex::new(false));
        let finished_c = Arc::clone(&finished);
        let _sub = ctl.events().subscribe(Arc::new(move |env| {
            if let MachineEvent::JobFinished { mode, ok, .. } = &env.event
                && mode == "frame"
                && *ok
            {
                *finished_c.lock() = true;
            }
        }));
        assert!(ctl.connect(None, None));
        assert!(ctl.arm("frame_test", "operator"));

        let mut doc = Document::default();
        doc.parts.push(Part::new(
            "Box",
            vec![rect_contour(0.0, 0.0, 100.0, 50.0)],
            Craft::default(),
        ));
        // Head starts at (0,0), bbox perimeter = 300 mm @ 200 mm/s = 1.5 s
        ctl.frame(&doc);
        let s0 = ctl.snapshot();
        assert_eq!(s0.mode, "frame");
        assert!((s0.total_time_s - 1.5).abs() < 1e-6);
        assert!(!s0.outputs["laser"]);

        *now.lock() = 0.5;
        let s1 = ctl.snapshot();
        assert!((s1.x - 100.0).abs() < 1e-6 && s1.y.abs() < 1e-6);
        assert!((s1.eta_s - 1.0).abs() < 1e-6);
        assert!(!s1.outputs["laser"]);

        *now.lock() = 1.0;
        let s2 = ctl.snapshot();
        assert!((s2.x - 50.0).abs() < 1e-6 && (s2.y - 50.0).abs() < 1e-6);

        *now.lock() = 1.6;
        let sdone = ctl.snapshot();
        assert_eq!(sdone.mode, "ready");
        assert!((sdone.progress - 1.0).abs() < 1e-9);
        assert!((sdone.eta_s - 0.0).abs() < 1e-9);
        assert!(*finished.lock());
    }

    #[test]
    fn idle_snapshot_is_dirty_guarded_and_reuses_arc() {
        let now = Arc::new(Mutex::new(0.0_f64));
        let now_c = Arc::clone(&now);
        let ctl = DemoController::new(Some(Arc::new(move || *now_c.lock())), true);
        assert!(ctl.connect(None, None));
        let a = ctl.snapshot();
        *now.lock() = 1.0;
        let b = ctl.snapshot();
        *now.lock() = 2.0;
        let c = ctl.snapshot();
        assert!(Arc::ptr_eq(&a, &b));
        assert!(Arc::ptr_eq(&b, &c));

        // Mutating gas_type marks dirty and produces a fresh Arc.
        ctl.set_gas_type(2);
        let d = ctl.snapshot();
        assert!(!Arc::ptr_eq(&c, &d));
        assert_eq!(d.gas_type, 2);
        let e = ctl.snapshot();
        assert!(Arc::ptr_eq(&d, &e));
    }

    #[test]
    fn home_at_origin_completes_and_machine_state_serde_defaults() {
        let now = Arc::new(Mutex::new(0.0_f64));
        let now_c = Arc::clone(&now);
        let ctl = DemoController::new(Some(Arc::new(move || *now_c.lock())), true);
        let homed = Arc::new(Mutex::new(false));
        let homed_c = Arc::clone(&homed);
        let _sub = ctl.events().subscribe(Arc::new(move |env| {
            if matches!(env.event, MachineEvent::HomingDone { ok: true }) {
                *homed_c.lock() = true;
            }
        }));
        assert!(ctl.connect(None, None));
        ctl.home("XY");
        let s = ctl.snapshot();
        assert!(s.homed);
        assert_eq!(s.mode, "ready");
        assert!(*homed.lock());

        // Legacy MachineState JSON without telemetry fields deserializes cleanly.
        let mut legacy = serde_json::to_value(MachineState::default()).unwrap();
        let obj = legacy.as_object_mut().unwrap();
        for k in [
            "elapsed_s",
            "eta_s",
            "total_time_s",
            "current_contour",
            "total_contours",
            "is_rapid",
        ] {
            obj.remove(k);
        }
        let decoded: MachineState = serde_json::from_value(legacy).unwrap();
        assert_eq!(decoded.eta_s, 0.0);
        assert_eq!(decoded.total_contours, 0);
        assert!(!decoded.is_rapid);
    }

    #[test]
    fn demo_trajectory_traces_arc_lead_in_and_out_with_smooth_sampling_and_contour_idx() {
        use rslaser_model::{LeadParams, MicroJoint};
        let mut craft = Craft::default();
        craft.layer = 0;
        craft.lead_in = LeadParams {
            kind: 2,
            angle_deg: 90.0,
            length: 2.0,
            radius: 1.0,
            at_corner: false,
        };
        craft.lead_out = LeadParams {
            kind: 1,
            angle_deg: 90.0,
            length: 2.0,
            radius: 1.0,
            at_corner: false,
        };
        craft.micro_joints = vec![MicroJoint::new(15.0, 2.0)];

        let mut doc = Document::default();
        let mut l0 = LayerParams::new(0);
        l0.speed = 50.0;
        l0.pierce.insert("time_s".into(), serde_json::json!(0.2));
        doc.layers.insert(0, l0);
        doc.parts.push(Part::new(
            "LeadRect",
            vec![rect_contour(20.0, 20.0, 60.0, 40.0)],
            craft,
        ));

        let ann = build_toolpath_annotated(&doc, &CamParams::default());
        let expected_pierce = ann.contour_marks[0].pierce;
        assert!(expected_pierce.dist_to(ann.contour_marks[0].body_start) > 1.0);

        let traj = DemoInner::build_doc_trajectory(&doc, (0.0, 0.0), false, true);
        assert_eq!(traj.total_contours, 1);

        let mut saw_pierce = false;
        let mut saw_microjoint_gap = false;
        let mut cut_count = 0usize;
        for seg in &traj.segs {
            match *seg {
                TimedSeg::Rapid { contour_idx, .. } => assert_eq!(contour_idx, 0),
                TimedSeg::Pierce {
                    pt,
                    dwell_s,
                    contour_idx,
                } => {
                    assert_eq!(contour_idx, 0);
                    assert!((dwell_s - 0.2).abs() < 1e-9);
                    assert!(dist2d(pt.0, pt.1, expected_pierce.x, expected_pierce.y) < 1e-6);
                    saw_pierce = true;
                }
                TimedSeg::Cut {
                    contour_idx, laser, ..
                } => {
                    assert_eq!(contour_idx, 0);
                    cut_count += 1;
                    if !laser {
                        saw_microjoint_gap = true;
                    }
                }
            }
        }
        assert!(
            saw_pierce,
            "trajectory must include Pierce at lead-in start"
        );
        assert!(
            saw_microjoint_gap,
            "trajectory must preserve non-emitting micro-joint gaps"
        );
        // 4 sides + arc lead-in (>= 4 chord segments) + line lead-out + micro-joint split
        assert!(
            cut_count >= 10,
            "expected smoothly sampled lead arc, got {cut_count} cut segs"
        );

        // Verify sample_arc_points chord error stays <= 0.1 mm even on small 1..5 mm arcs.
        let arc_item = ann
            .moves
            .iter()
            .find_map(|m| match m.item {
                MotionItem::CutArc(a) => Some(a),
                _ => None,
            })
            .expect("kind=2 lead-in must emit CutArc");
        let arc = arc_item.as_arc();
        let r = arc.radius();
        let pts = sample_arc_points(&arc_item, 0.1);
        assert!(pts.len() >= 4);
        let mut prev = (arc_item.start.x, arc_item.start.y);
        for p in pts {
            let mid = ((prev.0 + p.0) * 0.5, (prev.1 + p.1) * 0.5);
            let err = (dist2d(mid.0, mid.1, arc_item.center.x, arc_item.center.y) - r).abs();
            assert!(err <= 0.1 + 1e-9, "arc chord error {err} > 0.1 mm");
            prev = p;
        }
    }

    #[test]
    fn demo_connect_profile_supports_serial_tcp_udp_sim_and_restores_defaults_on_connect() {
        let ctl = DemoController::new(None, true);
        let serial_prof = MachineProfile::grblhal_default(
            "grbl-bench",
            "Bench G-Code Laser",
            EndpointUri::serial_8n1("/dev/ttyUSB0", 115_200),
        );
        assert!(ctl.connect_profile(&serial_prof));
        assert!(ctl.state().connected);
        assert_eq!(ctl.active_profile().as_ref(), Some(&serial_prof));
        assert_eq!(ctl.endpoint_uri(), Some(serial_prof.endpoint.clone()));
        assert_eq!(ctl.endpoint(), None);
        let caps = ctl.capabilities().expect("capabilities on connect_profile");
        assert_eq!(caps.driver_kind, "grblhal");
        assert_eq!(caps.work_envelope_mm.1, [600.0, 400.0, 80.0]);
        assert!(!caps.supports_height_follower);
        assert_eq!(ctl.travel_limits().x, (0.0, 600.0));
        assert_eq!(ctl.travel_limits().y, (0.0, 400.0));

        // Sim, TCP, and UDP profiles also succeed.
        let mut sim_prof = serial_prof.clone();
        sim_prof.endpoint = EndpointUri::Sim {
            instance_id: "demo-sim".into(),
        };
        assert!(ctl.connect_profile(&sim_prof));
        assert_eq!(ctl.endpoint_uri(), Some(sim_prof.endpoint));

        let mut tcp_prof = serial_prof.clone();
        tcp_prof.endpoint = EndpointUri::Tcp {
            host: "127.0.0.1".into(),
            port: 23,
        };
        assert!(ctl.connect_profile(&tcp_prof));
        assert_eq!(ctl.endpoint(), Some(("127.0.0.1".into(), 23)));

        let udp_prof = MachineProfile::fscut_default("fscut-main", "Fiber", "10.1.1.168", 502);
        assert!(ctl.connect_profile(&udp_prof));
        assert_eq!(ctl.endpoint(), Some(("10.1.1.168".into(), 502)));
        assert!(ctl.capabilities().unwrap().supports_height_follower);

        // Plain connect(host, port) restores default profile-less demo behavior.
        assert!(ctl.connect(None, None));
        assert!(ctl.active_profile().is_none());
        assert!(ctl.endpoint_uri().is_none());
        assert!(ctl.capabilities().is_none());
        assert_eq!(ctl.travel_limits().x, (0.0, 3000.0));
    }
}
