//! Motion planning, simulation, and cycle-time estimation built over `rslaser_parity_ports`.

use rslaser_model::{Arc, Point, Segment, py312_fsum};
use rslaser_parity_ports::cpython_math::py_vector_norm;
use rslaser_parity_ports::planner::{
    PathPoint, PlannerParams, R_STRAIGHT, VelocityPlan, plan_velocity,
};
use rslaser_parity_ports::profile::{ScurveProfile, make_profile};
use rslaser_parity_ports::smooth::{CompiledSmoother, SmoothMove, smooth_moves_to_planner};
use rslaser_toolpath::{CutArc, CutMove, MotionItem, Rapid};
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MotionConfig {
    pub planner: PlannerParams,
    pub smooth: bool,
    pub smooth_tol: f64,
    pub rapid_speed: f64,
}

impl Default for MotionConfig {
    fn default() -> Self {
        Self {
            planner: PlannerParams::default(),
            smooth: true,
            smooth_tol: 0.05,
            rapid_speed: 500.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct MotionPlan {
    pub velocity_plan: VelocityPlan,
    pub sampled_points: Vec<Point>,
    pub total_time_s: f64,
    pub total_length_mm: f64,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SimulationResult {
    pub total_time_s: f64,
    pub cut_time_s: f64,
    pub rapid_time_s: f64,
    pub cut_length_mm: f64,
    pub rapid_length_mm: f64,
    pub trace: Vec<(f64, f64, f64, bool)>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum CutPrimitive {
    Line(CutMove),
    Arc(CutArc),
}

impl CutPrimitive {
    pub(crate) fn start(&self) -> Point {
        match self {
            CutPrimitive::Line(m) => m.start,
            CutPrimitive::Arc(a) => a.start,
        }
    }

    pub(crate) fn end(&self) -> Point {
        match self {
            CutPrimitive::Line(m) => m.end,
            CutPrimitive::Arc(a) => a.end,
        }
    }

    pub(crate) fn feed(&self) -> f64 {
        match self {
            CutPrimitive::Line(m) => m.feed,
            CutPrimitive::Arc(a) => a.feed,
        }
    }

    pub(crate) fn laser(&self) -> bool {
        match self {
            CutPrimitive::Line(m) => m.laser,
            CutPrimitive::Arc(a) => a.laser,
        }
    }

    pub(crate) fn length(&self) -> f64 {
        match self {
            CutPrimitive::Line(m) => py_vector_norm(m.end.x - m.start.x, m.end.y - m.start.y),
            CutPrimitive::Arc(a) => a.length(),
        }
    }

    pub(crate) fn point_at(&self, u: f64) -> Point {
        match self {
            CutPrimitive::Line(m) => Point::new(
                m.start.x + (m.end.x - m.start.x) * u,
                m.start.y + (m.end.y - m.start.y) * u,
            ),
            CutPrimitive::Arc(a) => a.as_arc().point_at(u),
        }
    }

    pub(crate) fn tangent(&self, at_end: bool) -> Point {
        let v = match self {
            CutPrimitive::Line(m) => Point::new(m.end.x - m.start.x, m.end.y - m.start.y),
            CutPrimitive::Arc(a) => {
                let p = if at_end { a.end } else { a.start };
                let rx = p.x - a.center.x;
                let ry = p.y - a.center.y;
                if a.ccw {
                    Point::new(-ry, rx)
                } else {
                    Point::new(ry, -rx)
                }
            }
        };
        let n = py_vector_norm(v.x, v.y);
        if n > 0.0 {
            Point::new(v.x / n, v.y / n)
        } else {
            Point::new(1.0, 0.0)
        }
    }

    pub(crate) fn to_segment(&self) -> Segment {
        match self {
            CutPrimitive::Line(m) => Segment::Line(rslaser_model::Line::new(m.start, m.end)),
            CutPrimitive::Arc(a) => Segment::Arc(Arc::new(a.start, a.end, a.center, a.ccw)),
        }
    }
}

pub(crate) enum ChainEntry {
    Path(Vec<CutPrimitive>),
    Rapid(Rapid),
    Dwell(f64),
}

pub(crate) fn split_chains(items: &[MotionItem]) -> Vec<ChainEntry> {
    let mut out = Vec::new();
    let mut cur: Vec<CutPrimitive> = Vec::new();
    for it in items {
        match it {
            MotionItem::CutMove(m) => {
                if let Some(last) = cur.last()
                    && last.end().dist_to(m.start) > 1e-3
                {
                    out.push(ChainEntry::Path(std::mem::take(&mut cur)));
                }
                cur.push(CutPrimitive::Line(*m));
            }
            MotionItem::CutArc(a) => {
                if let Some(last) = cur.last()
                    && last.end().dist_to(a.start) > 1e-3
                {
                    out.push(ChainEntry::Path(std::mem::take(&mut cur)));
                }
                cur.push(CutPrimitive::Arc(*a));
            }
            MotionItem::CutSpline(sp) => {
                let pts = if !sp.sampled.is_empty() {
                    &sp.sampled
                } else {
                    &sp.ctrl
                };
                for w in pts.windows(2) {
                    if let Some(last) = cur.last()
                        && last.end().dist_to(w[0]) > 1e-3
                    {
                        out.push(ChainEntry::Path(std::mem::take(&mut cur)));
                    }
                    cur.push(CutPrimitive::Line(CutMove::new(
                        w[0], w[1], sp.feed, sp.layer, sp.laser,
                    )));
                }
            }
            MotionItem::Rapid(r) => {
                if !cur.is_empty() {
                    out.push(ChainEntry::Path(std::mem::take(&mut cur)));
                }
                out.push(ChainEntry::Rapid(*r));
            }
            MotionItem::Delay(d) => {
                if !cur.is_empty() {
                    out.push(ChainEntry::Path(std::mem::take(&mut cur)));
                }
                out.push(ChainEntry::Dwell(d.seconds));
            }
            MotionItem::Pierce(p) => {
                if !cur.is_empty() {
                    out.push(ChainEntry::Path(std::mem::take(&mut cur)));
                }
                if p.time_s > 0.0 {
                    out.push(ChainEntry::Dwell(p.time_s));
                }
            }
            _ => {}
        }
    }
    if !cur.is_empty() {
        out.push(ChainEntry::Path(cur));
    }
    out
}

fn corner_radius(deflection: f64, tol: f64) -> f64 {
    if deflection < 1e-6 {
        return R_STRAIGHT;
    }
    let c = (deflection.min(PI - 1e-6) / 2.0).cos();
    (tol * c / (1.0 - c)).max(1e-4)
}

pub(crate) fn build_path_points(moves: &[CutPrimitive], tol: f64) -> Vec<PathPoint> {
    if moves.is_empty() {
        return Vec::new();
    }
    let mut pts = vec![PathPoint::new(0.0, R_STRAIGHT, moves[0].feed())];
    let mut s = 0.0;
    for (i, m) in moves.iter().enumerate() {
        let len = m.length();
        let feed = m.feed();
        let r = match m {
            CutPrimitive::Arc(a) => a.as_arc().radius(),
            CutPrimitive::Line(_) => R_STRAIGHT,
        };
        if len > 1e-6 {
            pts.push(PathPoint::new(s + len / 3.0, r, feed));
            pts.push(PathPoint::new(s + 2.0 * len / 3.0, r, feed));
        }
        s += len;
        if i + 1 < moves.len() {
            let t0 = m.tangent(true);
            let t1 = moves[i + 1].tangent(false);
            let dp = (t0.x * t1.x + t0.y * t1.y).clamp(-1.0, 1.0);
            let mut rc = corner_radius(dp.acos(), tol);
            if let CutPrimitive::Arc(na) = moves[i + 1] {
                rc = rc.min(na.as_arc().radius());
            }
            if matches!(m, CutPrimitive::Arc(_)) {
                rc = rc.min(r);
            }
            pts.push(PathPoint::new(s, rc, feed.min(moves[i + 1].feed())));
        } else {
            pts.push(PathPoint::new(s, r, feed));
        }
    }
    let mut out = vec![pts[0]];
    for p in pts.into_iter().skip(1) {
        let last = out.last_mut().unwrap();
        if p.s - last.s > 1e-9 {
            out.push(p);
        } else {
            last.radius = last.radius.min(p.radius);
            last.feed = last.feed.min(p.feed);
        }
    }
    out
}

pub(crate) struct PathGeom {
    moves: Vec<CutPrimitive>,
    cum: Vec<f64>,
}

impl PathGeom {
    pub(crate) fn new(moves: Vec<CutPrimitive>) -> Self {
        let mut cum = Vec::with_capacity(moves.len() + 1);
        cum.push(0.0);
        for m in &moves {
            cum.push(cum.last().unwrap() + m.length());
        }
        Self { moves, cum }
    }

    pub(crate) fn total_len(&self) -> f64 {
        *self.cum.last().unwrap_or(&0.0)
    }

    pub(crate) fn at(&self, s: f64) -> (Point, bool) {
        if self.moves.is_empty() {
            return (Point::origin(), false);
        }
        let idx = self
            .cum
            .partition_point(|&c| c <= s)
            .saturating_sub(1)
            .min(self.moves.len() - 1);
        let m = &self.moves[idx];
        let seg_len = self.cum[idx + 1] - self.cum[idx];
        let u = if seg_len <= 0.0 {
            0.0
        } else {
            ((s - self.cum[idx]) / seg_len).clamp(0.0, 1.0)
        };
        (m.point_at(u), m.laser())
    }
}

pub(crate) fn plan_chain_with_smoother(
    moves: &[CutPrimitive],
    cfg: &MotionConfig,
) -> (VelocityPlan, Option<CompiledSmoother>, f64) {
    if moves.is_empty() {
        return (VelocityPlan::default(), None, 0.0);
    }
    let mut prm = cfg.planner;
    let max_feed = moves.iter().map(CutPrimitive::feed).fold(0.0_f64, f64::max);
    if max_feed > prm.max_vel {
        prm.max_vel = max_feed;
    }
    let (pts, sm_opt, total_len) = if cfg.smooth {
        let sm_moves: Vec<SmoothMove> = moves
            .iter()
            .map(|m| SmoothMove::new(m.to_segment(), m.laser(), m.feed()))
            .collect();
        let (ppts, sm) =
            smooth_moves_to_planner(&sm_moves, cfg.smooth_tol, true, 1.0, 1.0, None, None);
        let ppts = if ppts.len() >= 2 {
            ppts
        } else {
            build_path_points(moves, cfg.smooth_tol)
        };
        let total = if sm.length > 0.0 {
            sm.length
        } else {
            py312_fsum(moves.iter().map(CutPrimitive::length))
        };
        (ppts, Some(sm), total)
    } else {
        let ppts = build_path_points(moves, cfg.smooth_tol);
        let total = py312_fsum(moves.iter().map(CutPrimitive::length));
        (ppts, None, total)
    };
    let plan = plan_velocity(&pts, &prm);
    (plan, sm_opt, total_len)
}

pub(crate) fn plan_chain(
    moves: &[CutPrimitive],
    cfg: &MotionConfig,
) -> (VelocityPlan, Vec<Point>, f64) {
    let (plan, sm_opt, total_len) = plan_chain_with_smoother(moves, cfg);
    let sampled = if let Some(ref sm) = sm_opt {
        sm.nodes()
            .into_iter()
            .map(|n| {
                let p = sm.point_at(n.s);
                Point::new(p[0], p[1])
            })
            .collect()
    } else {
        let mut pts_poly = Vec::with_capacity(moves.len() + 1);
        if let Some(first) = moves.first() {
            pts_poly.push(first.start());
            for m in moves {
                pts_poly.push(m.end());
            }
        }
        pts_poly
    };
    (plan, sampled, total_len)
}

pub(crate) fn rapid_profile(r: &Rapid, cfg: &MotionConfig) -> Option<ScurveProfile> {
    let len = r.length();
    if len <= 1e-9 {
        return None;
    }
    let rp = PlannerParams {
        max_acc: 5000.0,
        acc_time: 0.1,
        max_vel: cfg.rapid_speed.max(1.0),
        period_ms: cfg.planner.period_ms,
        ..PlannerParams::default()
    };
    Some(make_profile(
        len,
        0.0,
        rp.max_vel,
        0.0,
        rp.max_acc,
        rp.clamped().jerk(),
        2,
    ))
}

fn state_at_time(plan: &VelocityPlan, t: f64) -> (f64, f64) {
    if plan.blocks.is_empty() {
        return (0.0, 0.0);
    }
    let mut t_acc = 0.0;
    let mut s_acc = 0.0;
    for blk in &plan.blocks {
        let dur = blk.profile.duration();
        if t <= t_acc + dur {
            let (s_loc, v, _) = blk.profile.state((t - t_acc).max(0.0));
            return (s_acc + s_loc, v);
        }
        t_acc += dur;
        s_acc += blk.profile.l;
    }
    (s_acc, 0.0)
}

pub fn plan_path(items: &[MotionItem], cfg: &MotionConfig) -> MotionPlan {
    let chains = split_chains(items);
    let mut cut_moves = Vec::new();
    for ch in chains {
        if let ChainEntry::Path(moves) = ch {
            cut_moves.extend(moves);
        }
    }
    if cut_moves.is_empty() {
        return MotionPlan::default();
    }
    let (velocity_plan, sampled_points, total_length_mm) = plan_chain(&cut_moves, cfg);
    let total_time_s = velocity_plan.duration;
    MotionPlan {
        velocity_plan,
        sampled_points,
        total_time_s,
        total_length_mm,
    }
}

pub fn simulate(items: &[MotionItem], cfg: &MotionConfig) -> SimulationResult {
    let chains = split_chains(items);
    let dt = (cfg.planner.period_ms.max(0.1)) * 0.001;
    let mut cut_times = Vec::new();
    let mut cut_lens = Vec::new();
    let mut rapid_times = Vec::new();
    let mut rapid_lens = Vec::new();
    let mut dwell_times = Vec::new();
    let mut trace = Vec::new();

    for ch in chains {
        match ch {
            ChainEntry::Path(moves) => {
                let geom = PathGeom::new(moves.clone());
                let (plan, _, total_len) = plan_chain(&moves, cfg);
                let dur = plan.duration;
                let mut k = 0usize;
                while (k as f64) * dt <= dur {
                    let (s, _v) = state_at_time(&plan, (k as f64) * dt);
                    let (p, las) = geom.at(s);
                    trace.push((p.x, p.y, (k as f64) * dt, las));
                    k += 1;
                }
                let (end_p, las) = geom.at(geom.total_len());
                trace.push((end_p.x, end_p.y, dur, las));
                cut_times.push(dur);
                cut_lens.push(total_len);
            }
            ChainEntry::Rapid(r) => {
                if let Some(pr) = rapid_profile(&r, cfg) {
                    let dur = pr.duration();
                    let mut k = 0usize;
                    while (k as f64) * dt <= dur {
                        let (s, _v, _) = pr.state((k as f64) * dt);
                        let u = if pr.l > 0.0 { s / pr.l } else { 1.0 };
                        trace.push((
                            r.start.x + (r.end.x - r.start.x) * u,
                            r.start.y + (r.end.y - r.start.y) * u,
                            (k as f64) * dt,
                            false,
                        ));
                        k += 1;
                    }
                    trace.push((r.end.x, r.end.y, dur, false));
                    rapid_times.push(dur);
                    rapid_lens.push(pr.l);
                }
            }
            ChainEntry::Dwell(s) => {
                if s > 0.0 {
                    dwell_times.push(s);
                }
            }
        }
    }

    let cut_time_s = py312_fsum(cut_times.into_iter());
    let rapid_time_s = py312_fsum(rapid_times.into_iter());
    let dwell_time_s = py312_fsum(dwell_times.into_iter());
    let cut_length_mm = py312_fsum(cut_lens.into_iter());
    let rapid_length_mm = py312_fsum(rapid_lens.into_iter());
    let total_time_s = py312_fsum([cut_time_s, rapid_time_s, dwell_time_s]);

    SimulationResult {
        total_time_s,
        cut_time_s,
        rapid_time_s,
        cut_length_mm,
        rapid_length_mm,
        trace,
    }
}

pub fn estimate_time(items: &[MotionItem], cfg: &MotionConfig) -> f64 {
    let chains = split_chains(items);
    let mut times = Vec::with_capacity(chains.len());
    for ch in chains {
        match ch {
            ChainEntry::Path(moves) => {
                let (plan, _, _) = plan_chain(&moves, cfg);
                times.push(plan.duration);
            }
            ChainEntry::Rapid(r) => {
                if let Some(pr) = rapid_profile(&r, cfg) {
                    times.push(pr.duration());
                }
            }
            ChainEntry::Dwell(s) => {
                if s > 0.0 {
                    times.push(s);
                }
            }
        }
    }
    py312_fsum(times.into_iter())
}
