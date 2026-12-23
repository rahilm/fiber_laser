//! Corner blending (`CContoutSmooth`) and scalar linear solver.
//!
//! Ported operation-for-operation from `rebuild/rslaser/parity_ports/cadmodule/smooth.py`
//! and `rebuild/rslaser/_native/_geom.c`.

use crate::cpython_math::py_vector_norm;
use crate::crtmath;
use crate::curvetable::{CurveTable, libm_cos, libm_sin};
use crate::planner::PathPoint;
use rslaser_model::{Arc, Point, Segment};
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

pub const R_LINE: f64 = 10_000.0;
const K_CORNER: f64 = -0.984375;
const CUSP_CROSS: f64 = 0.34;
const TOL_MIN: f64 = 0.01;
const TOL_MAX: f64 = 0.3;
const MIN_BLEND_D: f64 = 1e-5;
const MIN_PIECE_LEN: f64 = 1e-4;
const ARC_HANDLE: f64 = 1.0666666666666667;
const ARC_STEP: f64 = 0.667;
const SHORT_LINE: f64 = 2.0;
const FIT_TOL: f64 = 0.1 * 3.0;

#[inline]
fn arc_arc_cos() -> f64 {
    libm_cos(5.0_f64.to_radians())
}

#[inline]
fn sharp_cos() -> f64 {
    libm_cos(57.29577951308232 * 10.0)
}

/// Configuration knobs read by [`ContourSmoother`] and [`smooth_path_points`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SmoothConfig {
    pub tol: f64,
    pub corner_radius: f64,
    pub enabled: bool,
}

impl Default for SmoothConfig {
    fn default() -> Self {
        Self {
            tol: 0.05,
            corner_radius: 0.0,
            enabled: true,
        }
    }
}

/// `CContoutSmooth` full parameter block (`smooth.SmoothParams`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SmoothParams {
    pub lead_tol: f64,
    pub arc_limit_deg: i32,
    pub line_ext: f64,
    pub arc_ext: f64,
    pub shallow: f64,
}

impl Default for SmoothParams {
    fn default() -> Self {
        Self {
            lead_tol: 0.001,
            arc_limit_deg: 37,
            line_ext: 4.0,
            arc_ext: 2.2,
            shallow: 1.2,
        }
    }
}

impl SmoothParams {
    pub fn clamped(&self) -> Self {
        Self {
            lead_tol: self.lead_tol.max(0.0).min(0.1),
            arc_limit_deg: self.arc_limit_deg.clamp(7, 30),
            line_ext: self.line_ext.max(2.0).min(8.0),
            arc_ext: self.arc_ext.max(2.2).min(4.0),
            shallow: self.shallow.max(1.0).min(8.0),
        }
    }
}

/// Smoother output node `{radius, s, factor}`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SmoothNode {
    pub radius: f64,
    pub s: f64,
    pub factor: f64,
}

/// Result of corner-smoothing a move sequence.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct SmoothedPath {
    /// Curvature/arc-length nodes `[s, radius]`.
    pub nodes: Vec<[f64; 2]>,
    /// Sampled polyline geometry along the smoothed path.
    pub points: Vec<Point>,
    /// Total arc length in mm.
    pub total_length: f64,
    /// Remapped lead-in boundary index if supplied.
    pub lead_index: Option<usize>,
}

/// Move item with optional per-move laser/feed metadata used by full smoothing pipelines.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SmoothMove {
    pub segment: Segment,
    pub laser: bool,
    pub feed: f64,
}

impl SmoothMove {
    pub const fn new(segment: Segment, laser: bool, feed: f64) -> Self {
        Self {
            segment,
            laser,
            feed,
        }
    }
}

#[inline]
fn sub2(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [a[0] - b[0], a[1] - b[1]]
}

#[inline]
fn add2(a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    [a[0] + b[0], a[1] + b[1]]
}

#[inline]
fn mul2(a: [f64; 2], k: f64) -> [f64; 2] {
    [a[0] * k, a[1] * k]
}

#[inline]
fn dot2(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}

#[inline]
fn cross2(a: [f64; 2], b: [f64; 2]) -> f64 {
    a[0] * b[1] - a[1] * b[0]
}

#[inline]
fn dist2(a: [f64; 2], b: [f64; 2]) -> f64 {
    py_vector_norm(a[0] - b[0], a[1] - b[1])
}

#[inline]
fn unit2(a: [f64; 2]) -> [f64; 2] {
    let n = py_vector_norm(a[0], a[1]);
    if n > 0.0 {
        [a[0] / n, a[1] / n]
    } else {
        [1.0, 0.0]
    }
}

#[derive(Debug, Clone)]
struct LineG {
    p0: [f64; 2],
    p1: [f64; 2],
    length: f64,
    dir: [f64; 2],
}

impl LineG {
    fn new(p0: [f64; 2], p1: [f64; 2]) -> Self {
        let length = crtmath::hypot(p1[0] - p0[0], p1[1] - p0[1]);
        let dir = if length > 0.0 {
            let inv = 1.0 / length;
            [(p1[0] - p0[0]) * inv, inv * (-p0[1] + p1[1])]
        } else {
            [1.0, 0.0]
        };
        Self {
            p0,
            p1,
            length,
            dir,
        }
    }

    fn point(&self, s: f64) -> [f64; 2] {
        if self.length <= 0.0 {
            return self.p0;
        }
        let f = s / self.length;
        [
            self.p0[0] + (-self.p0[0] + self.p1[0]) * f,
            f * (self.p1[1] + -self.p0[1]) + self.p0[1],
        ]
    }

    fn tangent(&self, _s: f64) -> [f64; 2] {
        self.dir
    }

    fn sub(&self, s0: f64, s1: f64) -> Self {
        Self::new(self.point(s0), self.point(s1))
    }
}

#[derive(Debug, Clone)]
struct ArcG {
    c: [f64; 2],
    r: f64,
    a0: f64,
    sw: f64,
    length: f64,
}

impl ArcG {
    fn new(c: [f64; 2], r: f64, a0: f64, sw: f64) -> Self {
        Self {
            c,
            r,
            a0,
            sw,
            length: sw.abs() * r,
        }
    }

    fn from_arc(a: &Arc) -> Self {
        let a0 = (a.start.y - a.center.y).atan2(a.start.x - a.center.x);
        Self::new([a.center.x, a.center.y], a.radius(), a0, a.sweep())
    }

    fn ang(&self, s: f64) -> f64 {
        if self.r > 0.0 {
            self.a0 + (s / self.r).copysign(self.sw)
        } else {
            self.a0
        }
    }

    fn point(&self, s: f64) -> [f64; 2] {
        let a = self.ang(s);
        [
            self.c[0] + self.r * libm_cos(a),
            self.c[1] + self.r * libm_sin(a),
        ]
    }

    fn tangent(&self, s: f64) -> [f64; 2] {
        let a = self.ang(s);
        let t = [-libm_sin(a), libm_cos(a)];
        if self.sw > 0.0 { t } else { [-t[0], -t[1]] }
    }

    fn sub(&self, s0: f64, s1: f64) -> Self {
        Self::new(
            self.c,
            self.r,
            self.ang(s0),
            ((s1 - s0) / self.r).copysign(self.sw),
        )
    }
}

#[derive(Debug, Clone)]
struct SplineG {
    ctrl: Vec<[f64; 2]>,
    p: usize,
    knots: Vec<f64>,
    us: Vec<f64>,
    ss: Vec<f64>,
    lo: f64,
    hi: f64,
    length: f64,
}

impl SplineG {
    fn new(ctrl: Vec<[f64; 2]>, knots: Vec<f64>, degree: usize) -> Self {
        let p = degree.min(ctrl.len().saturating_sub(1));
        let u0 = knots[p];
        let u1 = knots[ctrl.len()];
        let mut distinct: Vec<f64> = knots[p..=ctrl.len()].to_vec();
        distinct.sort_by(|a, b| a.total_cmp(b));
        distinct.dedup();
        let spans = distinct.len().saturating_sub(1).max(1);
        let n = (24 * spans).max(32);
        let mut us = Vec::with_capacity(n + 1);
        let mut pts = Vec::with_capacity(n + 1);
        for i in 0..=n {
            let u = u0 + (u1 - u0) * (i as f64) / (n as f64);
            us.push(u);
            pts.push(de_boor_eval(&ctrl, &knots, p, u));
        }
        let mut ss = Vec::with_capacity(n + 1);
        ss.push(0.0);
        for i in 1..=n {
            let d = dist2(pts[i - 1], pts[i]);
            let prev = *ss.last().unwrap();
            ss.push(prev + d);
        }
        let full = *ss.last().unwrap();
        Self {
            ctrl,
            p,
            knots,
            us,
            ss,
            lo: 0.0,
            hi: full,
            length: full,
        }
    }

    fn deriv_ctrl(ctrl: &[[f64; 2]], knots: &[f64], p: usize) -> (Vec<[f64; 2]>, Vec<f64>, usize) {
        let mut out = Vec::with_capacity(ctrl.len().saturating_sub(1));
        for i in 0..ctrl.len().saturating_sub(1) {
            let den = knots[i + p + 1] - knots[i + 1];
            let k = if den > 0.0 { (p as f64) / den } else { 0.0 };
            out.push([
                (ctrl[i + 1][0] - ctrl[i][0]) * k,
                (ctrl[i + 1][1] - ctrl[i][1]) * k,
            ]);
        }
        let nk = knots[1..knots.len() - 1].to_vec();
        (out, nk, p.saturating_sub(1))
    }

    fn derivs(&self, u: f64) -> ([f64; 2], [f64; 2]) {
        if self.p == 0 || self.ctrl.len() < 2 {
            return ([0.0, 0.0], [0.0, 0.0]);
        }
        let (c1, k1, p1) = Self::deriv_ctrl(&self.ctrl, &self.knots, self.p);
        let d1 = if !c1.is_empty() {
            de_boor_eval(&c1, &k1, p1, u)
        } else {
            [0.0, 0.0]
        };
        let d2 = if p1 >= 1 && c1.len() > 1 {
            let (c2, k2, p2) = Self::deriv_ctrl(&c1, &k1, p1);
            if !c2.is_empty() {
                de_boor_eval(&c2, &k2, p2, u)
            } else {
                [0.0, 0.0]
            }
        } else {
            [0.0, 0.0]
        };
        (d1, d2)
    }

    fn u_at(&self, s: f64) -> f64 {
        let sc = (s + self.lo).max(0.0).min(*self.ss.last().unwrap());
        let pos = self.ss.partition_point(|&v| v <= sc);
        let i = pos.saturating_sub(1).min(self.ss.len() - 2);
        let ds = self.ss[i + 1] - self.ss[i];
        let f = if ds <= 0.0 {
            0.0
        } else {
            (sc - self.ss[i]) / ds
        };
        self.us[i] + (self.us[i + 1] - self.us[i]) * f
    }

    fn point(&self, s: f64) -> [f64; 2] {
        de_boor_eval(&self.ctrl, &self.knots, self.p, self.u_at(s))
    }

    fn tangent(&self, s: f64) -> [f64; 2] {
        let (d1, _) = self.derivs(self.u_at(s));
        unit2(d1)
    }

    fn radius(&self, s: f64) -> f64 {
        let (d1, d2) = self.derivs(self.u_at(s));
        let v = py_vector_norm(d1[0], d1[1]);
        let k = cross2(d1, d2).abs();
        if v <= 0.0 {
            return 0.0;
        }
        if k <= 1e-15 {
            f64::INFINITY
        } else {
            (v * v * v) / k
        }
    }

    fn sub(&self, s0: f64, s1: f64) -> Self {
        let mut c = self.clone();
        c.lo = self.lo + s0;
        c.hi = self.lo + s1;
        c.length = c.hi - c.lo;
        c
    }

    fn is_straight(&self, eps: f64) -> bool {
        if self.ctrl.is_empty() {
            return false;
        }
        let a = self.ctrl[0];
        let b = *self.ctrl.last().unwrap();
        let len = dist2(a, b);
        if len <= 0.0 {
            return false;
        }
        let dv = unit2(sub2(b, a));
        let lim = eps * len.max(1.0);
        self.ctrl
            .iter()
            .all(|&q| cross2(dv, sub2(q, a)).abs() <= lim)
    }
}

fn de_boor_eval(ctrl: &[[f64; 2]], t: &[f64], p: usize, u: f64) -> [f64; 2] {
    let n = ctrl.len() - 1;
    if p == 0 {
        let idx = ((u * (n as f64)) as isize).clamp(0, n as isize) as usize;
        return ctrl[idx];
    }
    let k = if u >= t[n + 1] {
        n
    } else if u <= t[p] {
        p
    } else {
        let pos = t.partition_point(|&kv| kv <= u);
        pos.saturating_sub(1).clamp(p, n)
    };
    let mut d: Vec<[f64; 2]> = (0..=p).map(|j| ctrl[j + k - p]).collect();
    for r in 1..=p {
        for j in (r..=p).rev() {
            let i = j + k - p;
            let den = t[i + p - r + 1] - t[i];
            let a = if den == 0.0 { 0.0 } else { (u - t[i]) / den };
            let prev = d[j - 1];
            let cur = d[j];
            d[j] = [
                (1.0 - a) * prev[0] + a * cur[0],
                (1.0 - a) * prev[1] + a * cur[1],
            ];
        }
    }
    d[p]
}

fn clamped_uniform(n: usize, p: usize) -> Vec<f64> {
    let inner = n - p;
    let mut knots = Vec::with_capacity(n + p + 1);
    knots.extend(std::iter::repeat_n(0.0, p + 1));
    for i in 1..inner {
        knots.push((i as f64) / (inner as f64));
    }
    knots.extend(std::iter::repeat_n(1.0, p + 1));
    knots
}

#[derive(Debug, Clone)]
enum Geom {
    Line(LineG),
    Arc(ArcG),
    Spline(SplineG),
    Table(CurveTable),
}

impl Geom {
    fn kind(&self) -> &'static str {
        match self {
            Geom::Line(_) => "line",
            Geom::Arc(_) => "arc",
            Geom::Spline(_) | Geom::Table(_) => "spline",
        }
    }

    fn length(&self) -> f64 {
        match self {
            Geom::Line(g) => g.length,
            Geom::Arc(g) => g.length,
            Geom::Spline(g) => g.length,
            Geom::Table(g) => g.length,
        }
    }

    fn point(&self, s: f64) -> [f64; 2] {
        match self {
            Geom::Line(g) => g.point(s),
            Geom::Arc(g) => g.point(s),
            Geom::Spline(g) => g.point(s),
            Geom::Table(g) => g.point(s),
        }
    }

    fn tangent(&self, s: f64) -> [f64; 2] {
        match self {
            Geom::Line(g) => g.tangent(s),
            Geom::Arc(g) => g.tangent(s),
            Geom::Spline(g) => g.tangent(s),
            Geom::Table(g) => {
                let f = if g.length > 0.0 { s / g.length } else { 0.0 };
                g.tangent_f(f)
            }
        }
    }

    fn sub(&self, s0: f64, s1: f64) -> Geom {
        match self {
            Geom::Line(g) => Geom::Line(g.sub(s0, s1)),
            Geom::Arc(g) => Geom::Arc(g.sub(s0, s1)),
            Geom::Spline(g) => Geom::Spline(g.sub(s0, s1)),
            Geom::Table(g) => {
                let len = g.total;
                if len > 0.0 {
                    Geom::Table(g.windowed(g.u0 + s0 / len, g.u0 + s1 / len))
                } else {
                    Geom::Table(g.clone())
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
struct Prim {
    g: Geom,
    laser: bool,
    feed: f64,
    d_s: f64,
    kd_s: f64,
    d_e: f64,
    kd_e: f64,
    factor_after: f64,
}

impl Prim {
    fn new(g: Geom, laser: bool, feed: f64) -> Self {
        Self {
            g,
            laser,
            feed,
            d_s: 0.0,
            kd_s: 0.0,
            d_e: 0.0,
            kd_e: 0.0,
            factor_after: 1.0,
        }
    }

    fn len(&self) -> f64 {
        self.g.length()
    }

    fn p0(&self) -> [f64; 2] {
        self.g.point(0.0)
    }

    fn p1(&self) -> [f64; 2] {
        self.g.point(self.len())
    }

    fn t0(&self) -> [f64; 2] {
        self.g.tangent(0.0)
    }

    fn t1(&self) -> [f64; 2] {
        self.g.tangent(self.len())
    }
}

#[derive(Debug, Clone)]
struct Piece {
    g: Option<Geom>,
    kind: &'static str,
    feed: f64,
    factor: f64,
    floor: f64,
    sentinel: bool,
}

impl Piece {
    fn length(&self) -> f64 {
        self.g.as_ref().map_or(0.0, Geom::length)
    }
}

/// Compiled smoother retaining exact piece geometry for `at(s)` evaluation.
#[derive(Debug, Clone)]
pub struct CompiledSmoother {
    pieces: Vec<Piece>,
    cum: Vec<f64>,
    in_cum: Vec<f64>,
    in_lasers: Vec<bool>,
    has_real: bool,
    pub tol: f64,
    pub length: f64,
}

impl CompiledSmoother {
    pub fn nodes(&self) -> Vec<SmoothNode> {
        let mut per: Vec<Option<Vec<SmoothNode>>> = self
            .pieces
            .iter()
            .map(|pc| {
                if pc.sentinel {
                    None
                } else {
                    Some(piece_nodes(pc))
                }
            })
            .collect();
        for (k, pc) in self.pieces.iter().enumerate() {
            if !pc.sentinel {
                continue;
            }
            for j in (k + 1)..per.len() {
                if let Some(ref mut nl) = per[j] {
                    if !nl.is_empty() {
                        nl[0].radius = 0.0;
                        break;
                    }
                }
            }
            for j in (0..k).rev() {
                if let Some(ref mut nl) = per[j] {
                    if !nl.is_empty() {
                        nl.last_mut().unwrap().radius = 0.0;
                        break;
                    }
                }
            }
        }
        let Some(first) = per
            .iter()
            .find_map(|o| o.as_ref().filter(|v| !v.is_empty()))
        else {
            return Vec::new();
        };
        let mut out = vec![SmoothNode {
            radius: first[0].radius,
            s: 0.0,
            factor: 1.0,
        }];
        let mut off = 0.0;
        for (pc, opt_nl) in self.pieces.iter().zip(per.iter()) {
            let Some(nl) = opt_nl else {
                continue;
            };
            if nl.is_empty() {
                continue;
            }
            if nl[0].radius < out.last().unwrap().radius {
                out.last_mut().unwrap().radius = nl[0].radius;
            }
            let seg_len = nl.last().unwrap().s;
            if pc.kind == "blend" {
                let m = nl.len();
                if m > 1 {
                    let mut best = 1usize;
                    for k in 2..m.saturating_sub(1) {
                        if nl[k].radius < nl[best].radius {
                            best = k;
                        }
                    }
                    let nd = nl[best];
                    out.push(SmoothNode {
                        radius: nd.radius.max(pc.floor),
                        s: nd.s + off,
                        factor: nd.factor,
                    });
                }
                if m > 2 {
                    let nd = *nl.last().unwrap();
                    out.push(SmoothNode {
                        radius: nd.radius.max(pc.floor),
                        s: nd.s + off,
                        factor: nd.factor,
                    });
                }
            } else {
                for nd in nl.iter().skip(1) {
                    out.push(SmoothNode {
                        radius: nd.radius,
                        s: nd.s + off,
                        factor: nd.factor,
                    });
                }
            }
            off += seg_len;
        }
        out
    }

    fn locate(&self, s: f64) -> Option<(&Piece, f64)> {
        if !self.has_real {
            return None;
        }
        let pos = self.cum.partition_point(|&v| v <= s);
        let mut i = pos
            .saturating_sub(1)
            .min(self.pieces.len().saturating_sub(1));
        while i < self.pieces.len() && self.pieces[i].sentinel {
            i += 1;
        }
        if i >= self.pieces.len() {
            i = self.pieces.len() - 1;
            while self.pieces[i].sentinel {
                i -= 1;
            }
        }
        let pc = &self.pieces[i];
        let u = (s - self.cum[i]).max(0.0).min(pc.length());
        Some((pc, u))
    }

    pub fn point_at(&self, s: f64) -> [f64; 2] {
        match self.locate(s) {
            Some((pc, u)) => pc.g.as_ref().map_or([0.0, 0.0], |g| g.point(u)),
            None => [0.0, 0.0],
        }
    }

    pub fn feed_at(&self, s: f64) -> f64 {
        self.locate(s).map_or(0.0, |(pc, _)| pc.feed)
    }

    pub fn laser_at(&self, s: f64) -> bool {
        if self.in_lasers.is_empty() {
            return false;
        }
        let total = *self.cum.last().unwrap_or(&0.0);
        let in_total = *self.in_cum.last().unwrap_or(&0.0);
        let x = if total > 0.0 {
            s * (in_total / total)
        } else {
            0.0
        };
        let pos = self.in_cum.partition_point(|&v| v <= x);
        let i = pos.saturating_sub(1).min(self.in_lasers.len() - 1);
        self.in_lasers[i]
    }

    pub fn at(&self, s: f64) -> ([f64; 2], bool) {
        (self.point_at(s), self.laser_at(s))
    }
}

fn continues(a: &Prim, b: &Prim) -> bool {
    if a.g.kind() != b.g.kind() || (a.feed != 0.0 && b.feed != 0.0 && a.feed != b.feed) {
        return false;
    }
    if dist2(a.p1(), b.p0()) > 1e-6 {
        return false;
    }
    match (&a.g, &b.g) {
        (Geom::Line(_), Geom::Line(_)) => {
            let v1 = sub2(a.p1(), a.p0());
            let v2 = sub2(b.p1(), b.p0());
            dot2(v1, v2) > 0.0 && cross2(v1, v2).abs() <= 1e-9 * (a.len() * b.len()).max(1.0)
        }
        (Geom::Arc(ga), Geom::Arc(gb)) => {
            dist2(ga.c, gb.c) <= 1e-6 && (ga.r - gb.r).abs() <= 1e-6 && ga.sw * gb.sw > 0.0
        }
        _ => false,
    }
}

fn mergeable(a: &Prim, b: &Prim) -> bool {
    if a.g.kind() != b.g.kind() || (a.feed != 0.0 && b.feed != 0.0 && a.feed != b.feed) {
        return false;
    }
    match (&a.g, &b.g) {
        (Geom::Line(_), Geom::Line(_)) => {
            let v1 = sub2(a.p1(), a.p0());
            let v2 = sub2(b.p1(), b.p0());
            let c = cross2(v2, v1).abs();
            dot2(v1, v2) > 0.0 && c < b.len() * 0.001 && c < a.len() * 0.001
        }
        (Geom::Arc(ga), Geom::Arc(gb)) => {
            (ga.c[0] - gb.c[0]).abs() <= 0.001
                && (ga.c[1] - gb.c[1]).abs() <= 0.001
                && (ga.r - gb.r).abs() < 0.001
                && ga.sw * gb.sw > 0.0
        }
        _ => false,
    }
}

fn prepass_arcs(prims: Vec<Prim>, tol: f64) -> Vec<Prim> {
    let mut prims: Vec<Prim> = prims.into_iter().filter(|p| p.len() >= 0.005).collect();
    let rad30 = 30.0_f64.to_radians();
    for p in &mut prims {
        if let Geom::Arc(ref a) = p.g {
            let sw = a.sw.abs();
            if sw < rad30 && a.r - libm_cos(sw * 0.5) * a.r < 0.01 {
                p.g = Geom::Line(LineG::new(p.p0(), p.p1()));
            }
        }
    }
    let mut i: isize = prims.len() as isize - 2;
    while i > 0 {
        let iu = i as usize;
        let remove = if let (Geom::Line(la), Geom::Arc(arc), Geom::Line(lb)) =
            (&prims[iu - 1].g, &prims[iu].g, &prims[iu + 1].g)
        {
            let da = la.dir;
            let db = lb.dir;
            let dot = dot2(da, db);
            if dot >= 0.05 {
                let p1 = la.p1;
                let p0 = lb.p0;
                let chord = dist2(p1, p0);
                let sag = arc.r - libm_cos(arc.sw.abs() * 0.5) * arc.r;
                if sag <= (dot.min(1.0).acos() * 0.5 / (PI / 2.0) + 0.5) * tol {
                    let cr = cross2(da, db);
                    let x = if cr.abs() >= 1e-5 {
                        let t = cross2(sub2(p0, p1), db) / cr;
                        add2(p1, mul2(da, t))
                    } else {
                        mul2(add2(p1, p0), 0.5)
                    };
                    if (p1[0] - x[0]).abs() <= chord
                        && (p1[1] - x[1]).abs() <= chord
                        && (p0[0] - x[0]).abs() <= chord
                        && (p0[1] - x[1]).abs() <= chord
                    {
                        Some((la.p0, x, lb.p1))
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        if let Some((a0, x, b1)) = remove {
            prims[iu - 1].g = Geom::Line(LineG::new(a0, x));
            prims[iu + 1].g = Geom::Line(LineG::new(x, b1));
            prims.remove(iu);
        }
        i -= 1;
    }
    prims
}

fn merge_prims(prims: Vec<Prim>, mut lead_joint: Option<usize>) -> (Vec<Prim>, Option<usize>) {
    let mut out: Vec<Prim> = Vec::with_capacity(prims.len());
    for (idx, p) in prims.into_iter().enumerate() {
        if let Some(q) = out.last_mut() {
            if lead_joint != Some(idx) && mergeable(q, &p) {
                match (&q.g, &p.g) {
                    (Geom::Line(_), Geom::Line(_)) => {
                        q.g = Geom::Line(LineG::new(q.p0(), p.p1()));
                    }
                    (Geom::Arc(qa), Geom::Arc(pa)) => {
                        q.g = Geom::Arc(ArcG::new(qa.c, qa.r, qa.a0, qa.sw + pa.sw));
                    }
                    _ => {}
                }
                q.laser = q.laser && p.laser;
                if let Some(lj) = lead_joint.as_mut() {
                    if idx < *lj {
                        *lj -= 1;
                    }
                }
                continue;
            }
        }
        if lead_joint == Some(idx) {
            lead_joint = Some(out.len());
        }
        out.push(p);
    }
    (out, lead_joint)
}

fn fit_short_lines(prims: Vec<Prim>) -> Vec<Prim> {
    let sin30 = libm_sin(30.0_f64.to_radians());
    let mut out: Vec<Prim> = Vec::new();
    let mut i = 0;
    let n = prims.len();
    while i < n {
        let p = &prims[i];
        if p.g.kind() != "line" || p.len() > SHORT_LINE {
            out.push(p.clone());
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < n {
            let q = &prims[j];
            if q.g.kind() != "line"
                || q.len() > SHORT_LINE
                || (q.feed != 0.0 && p.feed != 0.0 && q.feed != p.feed)
            {
                break;
            }
            let d0 = match &prims[j - 1].g {
                Geom::Line(l) => l.dir,
                _ => break,
            };
            let d1 = match &q.g {
                Geom::Line(l) => l.dir,
                _ => break,
            };
            if dot2(d0, d1) < 0.0 || cross2(d0, d1).abs() > sin30 {
                break;
            }
            j += 1;
        }
        let run = &prims[i..j];
        if run.len() >= 2 {
            let mut pts = Vec::with_capacity(run.len() + 1);
            pts.push(run[0].p0());
            for r in run {
                pts.push(r.p1());
            }
            if let Some(g) = fit_polyline(&pts, FIT_TOL) {
                let feed = if run[0].feed != 0.0 {
                    run.iter().map(|r| r.feed).fold(f64::INFINITY, f64::min)
                } else {
                    0.0
                };
                out.push(Prim::new(g, p.laser, feed));
            } else {
                out.extend_from_slice(run);
            }
        } else {
            out.extend_from_slice(run);
        }
        i = j;
    }
    out
}

fn dp_reduce(pts: &[[f64; 2]], tol: f64) -> Vec<[f64; 2]> {
    if pts.len() < 3 {
        return pts.to_vec();
    }
    let mut keep = vec![false; pts.len()];
    keep[0] = true;
    keep[pts.len() - 1] = true;
    let mut stack = vec![(0usize, pts.len() - 1)];
    while let Some((i, j)) = stack.pop() {
        let a = pts[i];
        let b = pts[j];
        let len = dist2(a, b);
        let mut best = -1.0;
        let mut bk: isize = -1;
        for k in (i + 1)..j {
            let d = if len > 0.0 {
                cross2(sub2(b, a), sub2(pts[k], a)).abs() / len
            } else {
                dist2(a, pts[k])
            };
            if d > best {
                best = d;
                bk = k as isize;
            }
        }
        if best > tol && bk > 0 {
            let bku = bk as usize;
            keep[bku] = true;
            stack.push((i, bku));
            stack.push((bku, j));
        }
    }
    pts.iter()
        .zip(keep.iter())
        .filter_map(|(&p, &k)| if k { Some(p) } else { None })
        .collect()
}

fn cox_de_boor_basis(i: usize, p: usize, u: f64, t: &[f64], n: usize) -> f64 {
    if p == 0 {
        if t[i] <= u && u < t[i + 1] {
            return 1.0;
        }
        return if u == *t.last().unwrap() && i == n && t[i] < t[i + 1] {
            1.0
        } else {
            0.0
        };
    }
    let mut a = 0.0;
    let den = t[i + p] - t[i];
    if den > 0.0 {
        a = (u - t[i]) / den * cox_de_boor_basis(i, p - 1, u, t, n);
    }
    let den2 = t[i + p + 1] - t[i + 1];
    if den2 > 0.0 {
        a += (t[i + p + 1] - u) / den2 * cox_de_boor_basis(i + 1, p - 1, u, t, n);
    }
    a
}

fn solve_2col(a_in: &[Vec<f64>], b_in: &[[f64; 2]]) -> Option<Vec<[f64; 2]>> {
    let n = a_in.len();
    let mut a: Vec<Vec<f64>> = a_in.to_vec();
    let mut b: Vec<[f64; 2]> = b_in.to_vec();
    let mut hi: Vec<isize> = a
        .iter()
        .map(|r| {
            r.iter()
                .enumerate()
                .filter_map(|(j, &v)| if v != 0.0 { Some(j as isize) } else { None })
                .max()
                .unwrap_or(-1)
        })
        .collect();
    for k in 0..n {
        let mut piv = k;
        for i in (k + 1)..n {
            if a[i][k].abs() > a[piv][k].abs() {
                piv = i;
            }
        }
        if a[piv][k] == 0.0 || a[piv][k].is_nan() {
            return None;
        }
        if piv != k {
            a.swap(k, piv);
            b.swap(k, piv);
            hi.swap(k, piv);
        }
        let d = a[k][k];
        let hik = hi[k];
        let bk = b[k];
        for i in (k + 1)..n {
            if a[i][k] == 0.0 {
                continue;
            }
            let f = a[i][k] / d;
            a[i][k] = 0.0;
            if hik >= (k + 1) as isize {
                for j in (k + 1)..=(hik as usize) {
                    let akj = a[k][j];
                    a[i][j] = a[i][j] - f * akj;
                }
            }
            if hik > hi[i] {
                hi[i] = hik;
            }
            b[i][0] = b[i][0] - f * bk[0];
            b[i][1] = b[i][1] - f * bk[1];
        }
    }
    let mut x = vec![[0.0; 2]; n];
    for k in (0..n).rev() {
        let mut sx = b[k][0];
        let mut sy = b[k][1];
        let hik = hi[k];
        if hik >= (k + 1) as isize {
            for j in (k + 1)..=(hik as usize) {
                let akj = a[k][j];
                if akj != 0.0 {
                    sx = sx - akj * x[j][0];
                    sy = sy - akj * x[j][1];
                }
            }
        }
        x[k] = [sx / a[k][k], sy / a[k][k]];
    }
    if !x.iter().all(|xy| xy[0].is_finite() && xy[1].is_finite()) {
        return None;
    }
    Some(x)
}

fn fit_polyline(pts: &[[f64; 2]], tol: f64) -> Option<Geom> {
    let red = dp_reduce(pts, tol);
    if red.len() == 2 {
        return Some(Geom::Line(LineG::new(red[0], red[1])));
    }
    if red.len() < 4 {
        return None;
    }
    let mut d = Vec::with_capacity(red.len() - 1);
    for i in 1..red.len() {
        let dx = red[i][0] - red[i - 1][0];
        let dy = red[i][1] - red[i - 1][1];
        let dist = (dx * dx + dy * dy).sqrt();
        if dist <= 0.0 {
            return None;
        }
        d.push(dist);
    }
    let total_d: f64 = d.iter().copied().sum();
    let mut u = Vec::with_capacity(red.len());
    u.push(0.0);
    let mut acc = 0.0;
    for dv in &d {
        acc += *dv;
        u.push(acc / total_d);
    }
    let n = red.len() - 1;
    let p = 3usize;
    let mut knots = Vec::with_capacity(n + p + 2);
    knots.extend(std::iter::repeat_n(0.0, p + 1));
    for j in 1..=(n - p) {
        let mean = (u[j] + u[j + 1] + u[j + 2]) / (p as f64);
        knots.push(mean);
    }
    knots.extend(std::iter::repeat_n(1.0, p + 1));
    let mut mat = Vec::with_capacity(n + 1);
    for &uk in &u {
        let mut row = Vec::with_capacity(n + 1);
        for i in 0..=n {
            row.push(cox_de_boor_basis(i, p, uk, &knots, n));
        }
        mat.push(row);
    }
    let ctrl = solve_2col(&mat, &red)?;
    Some(Geom::Spline(SplineG::new(ctrl, knots, 3)))
}

fn size_corners(
    prims: &mut [Prim],
    tol_default: f64,
    prm: &SmoothParams,
    lead_joint: Option<usize>,
) {
    let n = prims.len();
    let f8 = prm.shallow * 0.125;
    let acc_k = K_CORNER.acos();
    let arc_lim = (prm.arc_limit_deg as f64) * PI / 180.0;
    for p in prims.iter_mut() {
        p.d_s = 0.0;
        p.kd_s = 0.0;
        p.d_e = 0.0;
        p.kd_e = 0.0;
    }
    for i in 1..n {
        let tol = if lead_joint == Some(i) {
            prm.lead_tol
        } else {
            tol_default
        };
        let e = prims[i - 1].t1();
        let s = prims[i].t0();
        let c = -dot2(e, s);
        let cr = cross2([-e[0], -e[1]], s);
        if tol < MIN_BLEND_D || (cr.abs() < CUSP_CROSS && c > 0.0) {
            continue;
        }
        let m = c.max(K_CORNER);
        let l0 = tol * 2.0 * 2.0_f64.sqrt() / (1.0 + m).sqrt();
        let v = if c <= K_CORNER {
            l0 * f8
        } else if c >= 0.0 {
            l0
        } else {
            let r = (c.max(-1.0).min(1.0).acos() - PI / 2.0) / (acc_k - PI / 2.0);
            l0 * (1.0 - (1.0 - f8) * r)
        };
        // end side (a = prims[i-1])
        {
            let k = if prims[i - 1].g.kind() == "line" {
                prm.line_ext
            } else {
                prm.arc_ext
            };
            let mut lim = prims[i - 1].len();
            if let Geom::Arc(ref ag) = prims[i - 1].g {
                lim = lim.min(ag.r * arc_lim);
            }
            let d = lim.min(v);
            prims[i - 1].d_e = d;
            prims[i - 1].kd_e = k * d;
        }
        // start side (b = prims[i])
        {
            let k = if prims[i].g.kind() == "line" {
                prm.line_ext
            } else {
                prm.arc_ext
            };
            let mut lim = prims[i].len();
            if let Geom::Arc(ref ag) = prims[i].g {
                lim = lim.min(ag.r * arc_lim);
            }
            let d = lim.min(v);
            prims[i].d_s = d;
            prims[i].kd_s = k * d;
        }
    }
}

fn adjust_prims(prims: &mut [Prim]) {
    for p in prims.iter_mut() {
        let len = p.len();
        let total = p.kd_s + p.kd_e;
        if len < total {
            let sc = len / total;
            p.kd_s *= sc;
            p.kd_e *= sc;
            let dsum = p.d_s + p.d_e;
            if len < 1.5 * dsum {
                let mut f = 1.08;
                if dsum * 0.5 < len {
                    f = (dsum / len - 0.5) * 0.42 + 1.08;
                }
                p.d_s = p.kd_s / f;
                p.d_e = p.kd_e / f;
            }
        }
        let rem = len - p.kd_s - p.kd_e;
        if rem < 0.1 && total > 0.001 {
            if p.kd_s <= p.kd_e {
                p.kd_e += rem;
            } else {
                p.kd_s += rem;
            }
        }
    }
}

fn arc_line_factor(prims: &mut [Prim], kx: f64, ky: f64) {
    for i in 1..prims.len() {
        prims[i - 1].factor_after = 1.0;
        if prims[i - 1].g.kind() == "arc" && prims[i].g.kind() == "line" {
            let s_a = (prims[i - 1].len() - prims[i - 1].kd_e).max(0.0);
            let s_b = prims[i].kd_s.min(prims[i].len());
            let ta = prims[i - 1].g.tangent(s_a);
            let tb = prims[i].g.tangent(s_b);
            let dot = dot2(ta, tb);
            if dot > 0.8 {
                let den = ta[0].abs() + ta[1].abs();
                let w0 = if den > 0.0 { ta[0].abs() / den } else { 0.5 };
                let mut w = (1.0 - w0) * ky + kx * w0;
                w = w - (dot - 1.0) * ((1.0 - w) / 0.19999999999999996);
                prims[i - 1].factor_after = if w >= 1.0 {
                    1.0
                } else if w >= 0.0 {
                    w
                } else {
                    0.0
                };
            }
        }
    }
}

fn arc_handles(p: &Prim, b_side: bool) -> [[f64; 2]; 2] {
    let r = match &p.g {
        Geom::Arc(a) => a.r,
        _ => unreachable!(),
    };
    let (delta, s0, sq) = if b_side {
        let delta = (p.kd_s - p.d_s) * ARC_STEP;
        (delta, p.kd_s, p.kd_s - delta)
    } else {
        let delta = (p.kd_e - p.d_e) * ARC_STEP;
        let s0 = p.len() - p.kd_e;
        (delta, s0, s0 + delta)
    };
    let th = if r > 0.0 { delta / r * 0.5 } else { 0.0 };
    let h = if th.abs() > 1e-12 {
        r * ARC_HANDLE * (1.0 - libm_cos(th)) / libm_sin(th)
    } else {
        0.0
    };
    let p0 = p.g.point(s0);
    let t0 = p.g.tangent(s0);
    let q = p.g.point(sq);
    let t = p.g.tangent(sq);
    if b_side {
        [add2(q, mul2(t, h)), sub2(p0, mul2(t0, h))]
    } else {
        [add2(p0, mul2(t0, h)), sub2(q, mul2(t, h))]
    }
}

fn build_blend(a: &Prim, b: &Prim) -> Option<CurveTable> {
    let v = b.p0();
    let mut a_pts: Vec<[f64; 2]> = Vec::with_capacity(4);
    if let Geom::Table(ref tab) = a.g {
        let fa = 1.0 - a.kd_e / a.len();
        a_pts.push(tab.point_f(fa));
        let c = if b.g.kind() == "line" { 0.25 } else { 0.5 };
        let mut m = a.kd_e - a.d_e;
        if !(m <= a.d_e) {
            m = a.d_e;
        }
        let t = tab.tangent_f(fa);
        a_pts.push([t[0] * m * c + a_pts[0][0], a_pts[0][1] + t[1] * m * c]);
        a_pts.push(a.g.point(a.len() - a.d_e));
    } else {
        a_pts.push(a.g.point(a.len() - a.kd_e));
        match a.g.kind() {
            "line" => {
                a_pts.push(sub2(a.p1(), mul2(a.t1(), a.d_e)));
            }
            "arc" => {
                let hs = arc_handles(a, false);
                a_pts.push(hs[0]);
                a_pts.push(hs[1]);
                a_pts.push(a.g.point(a.len() - a.d_e));
            }
            _ => {
                let c = if b.g.kind() == "line" { 0.25 } else { 0.5 };
                let m = a.d_e.min(a.kd_e - a.d_e);
                let s0 = a.len() - a.kd_e;
                a_pts.push(add2(a_pts[0], mul2(a.g.tangent(s0), m * c)));
                a_pts.push(a.g.point(a.len() - a.d_e));
            }
        }
    }
    let mut b_pts: Vec<[f64; 2]> = Vec::with_capacity(4);
    let pb = b.g.point(b.kd_s);
    let tb_k = b.g.tangent(b.kd_s);
    if b.g.kind() == "line" {
        b_pts.push(add2(b.p0(), mul2(b.t0(), b.d_s)));
    } else {
        let ta = a.t1();
        let tb = b.t0();
        if ta[1] * tb[1] + tb[0] * ta[0] <= sharp_cos() {
            let cr = -ta[0] * tb[1] - tb[0] * -ta[1];
            let mut sharp_near = 0.0 < cr;
            if tb_k[1] * tb[0] - tb[1] * tb_k[0] <= 0.0 {
                sharp_near = cr <= 0.0;
            }
            if sharp_near {
                b_pts.push(sub2(pb, mul2(tb_k, b.d_s)));
            } else {
                b_pts.push(b.g.point(b.d_s));
                if b.g.kind() == "arc" {
                    let hs = arc_handles(b, true);
                    b_pts.push(hs[0]);
                    b_pts.push(hs[1]);
                } else {
                    let m = (b.kd_s - b.d_s).min(b.d_s) * 0.5;
                    b_pts.push(sub2(pb, mul2(tb_k, m)));
                }
            }
        } else {
            b_pts.push(b.g.point(b.d_s));
            if b.g.kind() == "arc" {
                let hs = arc_handles(b, true);
                b_pts.push(hs[0]);
                b_pts.push(hs[1]);
            } else {
                b_pts.push(sub2(pb, mul2(tb_k, (b.kd_s - b.d_s) * 0.5)));
            }
        }
    }
    b_pts.push(pb);
    let mut ctrl = a_pts;
    ctrl.push(v);
    ctrl.extend(b_pts);
    let max_d = ctrl
        .iter()
        .map(|&q| dist2(ctrl[0], q))
        .fold(0.0_f64, f64::max);
    if max_d < 1e-12 {
        return None;
    }
    let knots = clamped_uniform(ctrl.len(), 3);
    Some(CurveTable::build(&ctrl, &knots, 0.0, 1.0, 0.0))
}

fn build_pieces(prims: &[Prim]) -> Vec<Piece> {
    let mut pieces = Vec::new();
    let n = prims.len();
    for (i, p) in prims.iter().enumerate() {
        if let Geom::Table(ref t) = p.g {
            let g = t.windowed(p.kd_s / t.total + t.u0, t.u1 - p.kd_e / t.total);
            if g.length >= MIN_PIECE_LEN {
                pieces.push(Piece {
                    g: Some(Geom::Table(g)),
                    kind: p.g.kind(),
                    feed: p.feed,
                    factor: 1.0,
                    floor: 0.0,
                    sentinel: false,
                });
            }
        } else if p.len() - p.kd_e - p.kd_s >= MIN_PIECE_LEN {
            let g = p.g.sub(p.kd_s, p.len() - p.kd_e);
            pieces.push(Piece {
                g: Some(g),
                kind: p.g.kind(),
                feed: p.feed,
                factor: 1.0,
                floor: 0.0,
                sentinel: false,
            });
        }
        if i + 1 < n {
            let q = &prims[i + 1];
            if p.d_e >= MIN_BLEND_D || q.d_s >= MIN_BLEND_D {
                if let Some(tab) = build_blend(p, q) {
                    if tab.length >= MIN_PIECE_LEN {
                        let floor = match (&p.g, &q.g) {
                            (Geom::Arc(pa), Geom::Arc(qa))
                                if dot2(p.t1(), q.t0()) > arc_arc_cos() =>
                            {
                                pa.r.min(qa.r)
                            }
                            _ => 0.0,
                        };
                        let feed = match (p.feed != 0.0, q.feed != 0.0) {
                            (true, true) => p.feed.min(q.feed),
                            (true, false) => p.feed,
                            (false, true) => q.feed,
                            (false, false) => 0.0,
                        };
                        pieces.push(Piece {
                            g: Some(Geom::Table(tab)),
                            kind: "blend",
                            feed,
                            factor: p.factor_after,
                            floor,
                            sentinel: false,
                        });
                    }
                }
            } else {
                pieces.push(Piece {
                    g: None,
                    kind: "sentinel",
                    feed: 0.0,
                    factor: 1.0,
                    floor: 0.0,
                    sentinel: true,
                });
            }
        }
    }
    pieces
}

fn spline_nodes(g: &SplineG, len: f64) -> Vec<SmoothNode> {
    let n = ((len / 0.02) as usize).clamp(64, 800);
    let mut nl: Vec<SmoothNode> = Vec::new();
    for k in 0..=n {
        let s = len * (k as f64) / (n as f64);
        let mut r = g.radius(s);
        if !r.is_finite() {
            r = R_LINE;
        }
        r = r.min(R_LINE);
        if let Some(last) = nl.last_mut() {
            if s - last.s <= 0.001 {
                last.radius = last.radius.min(r);
                continue;
            }
        }
        nl.push(SmoothNode {
            radius: r,
            s,
            factor: 1.0,
        });
    }
    if nl.len() == 1 {
        let r0 = nl[0].radius;
        nl.push(SmoothNode {
            radius: r0,
            s: len,
            factor: 1.0,
        });
    }
    nl.last_mut().unwrap().s = len;
    for k in 2..nl.len() {
        if nl[k].radius < 0.05 && nl[k - 1].radius < 0.05 {
            if nl[k].radius <= nl[k - 1].radius {
                nl[k - 1].radius = 0.05;
            } else {
                nl[k].radius = 0.05;
            }
        }
    }
    nl
}

fn piece_nodes(pc: &Piece) -> Vec<SmoothNode> {
    let len = pc.length();
    let mut nl = match &pc.g {
        Some(Geom::Table(tab)) => tab
            .nodes_full()
            .into_iter()
            .map(|n| SmoothNode {
                radius: n[0],
                s: n[1],
                factor: 1.0,
            })
            .collect(),
        Some(Geom::Arc(a)) => vec![
            SmoothNode {
                radius: a.r,
                s: 0.0,
                factor: 1.0,
            },
            SmoothNode {
                radius: a.r,
                s: len * 0.5,
                factor: 1.0,
            },
            SmoothNode {
                radius: a.r,
                s: len,
                factor: 1.0,
            },
        ],
        Some(Geom::Line(_)) | None => vec![
            SmoothNode {
                radius: R_LINE,
                s: 0.0,
                factor: 1.0,
            },
            SmoothNode {
                radius: R_LINE,
                s: len * 0.5,
                factor: 1.0,
            },
            SmoothNode {
                radius: R_LINE,
                s: len,
                factor: 1.0,
            },
        ],
        Some(Geom::Spline(g)) => {
            if g.is_straight(1e-9) {
                vec![
                    SmoothNode {
                        radius: R_LINE,
                        s: 0.0,
                        factor: 1.0,
                    },
                    SmoothNode {
                        radius: R_LINE,
                        s: len * 0.5,
                        factor: 1.0,
                    },
                    SmoothNode {
                        radius: R_LINE,
                        s: len,
                        factor: 1.0,
                    },
                ]
            } else {
                let mut nl = spline_nodes(g, len);
                for nd in nl.iter_mut().skip(1) {
                    if nd.radius < 0.001 {
                        nd.radius = 0.001;
                    }
                }
                nl
            }
        }
    };
    if let Some(last) = nl.last_mut() {
        if !matches!(&pc.g, Some(Geom::Table(_))) {
            if last.radius < 0.001 {
                last.radius = 0.001;
            }
        }
        last.factor = pc.factor;
    }
    nl
}

/// Run the full `CContoutSmooth` pipeline over [`SmoothMove`] items.
pub fn compile_smoother_moves(
    moves: &[SmoothMove],
    tol: f64,
    flag: bool,
    kx: f64,
    ky: f64,
    params: Option<SmoothParams>,
    lead_index: Option<usize>,
) -> CompiledSmoother {
    let prm = params.unwrap_or_default().clamped();
    let tol_clamped = tol.max(TOL_MIN).min(TOL_MAX);
    let mut prims: Vec<Prim> = Vec::new();
    let mut lead_joint: Option<usize> = None;
    let mut in_cum = Vec::with_capacity(moves.len() + 1);
    let mut in_lasers = Vec::with_capacity(moves.len());
    in_cum.push(0.0);

    for (i, mv) in moves.iter().enumerate() {
        if lead_index == Some(i) {
            lead_joint = Some(prims.len());
        }
        let seg_len = match mv.segment {
            Segment::Line(l) => py_vector_norm(l.end.x - l.start.x, l.end.y - l.start.y),
            Segment::Arc(a) => a.length(),
        };
        in_cum.push(*in_cum.last().unwrap() + seg_len);
        in_lasers.push(mv.laser);

        let g = match mv.segment {
            Segment::Line(l) => Geom::Line(LineG::new([l.start.x, l.start.y], [l.end.x, l.end.y])),
            Segment::Arc(a) => Geom::Arc(ArcG::from_arc(&a)),
        };
        let p = Prim::new(g, mv.laser, mv.feed);
        let prims_len = prims.len();
        if let Some(q) = prims.last_mut() {
            if q.laser != mv.laser && lead_joint != Some(prims_len) && continues(q, &p) {
                match (&q.g, &p.g) {
                    (Geom::Line(_), Geom::Line(_)) => {
                        q.g = Geom::Line(LineG::new(q.p0(), p.p1()));
                    }
                    (Geom::Arc(qa), Geom::Arc(pa)) => {
                        q.g = Geom::Arc(ArcG::new(qa.c, qa.r, qa.a0, qa.sw + pa.sw));
                    }
                    _ => {}
                }
                continue;
            }
        }
        prims.push(p);
    }

    let pieces = if flag {
        let prims = prepass_arcs(prims, tol_clamped);
        let (prims, lead_joint) = merge_prims(prims, lead_joint);
        let mut prims = fit_short_lines(prims);
        size_corners(&mut prims, tol_clamped, &prm, lead_joint);
        adjust_prims(&mut prims);
        arc_line_factor(&mut prims, kx, ky);
        build_pieces(&prims)
    } else {
        prims
            .into_iter()
            .filter(|p| p.len() > 0.0)
            .map(|p| {
                let kind = p.g.kind();
                Piece {
                    g: Some(p.g),
                    kind,
                    feed: p.feed,
                    factor: 1.0,
                    floor: 0.0,
                    sentinel: false,
                }
            })
            .collect()
    };

    let mut cum = Vec::with_capacity(pieces.len() + 1);
    cum.push(0.0);
    for pc in &pieces {
        let next = *cum.last().unwrap() + pc.length();
        cum.push(next);
    }
    let has_real = pieces.iter().any(|pc| !pc.sentinel);
    let length = *cum.last().unwrap_or(&0.0);
    CompiledSmoother {
        pieces,
        cum,
        in_cum,
        in_lasers,
        has_real,
        tol: tol_clamped,
        length,
    }
}

/// Produce planner `PathPoint`s and a [`CompiledSmoother`] (`smooth_path_points` full form).
pub fn smooth_moves_to_planner(
    moves: &[SmoothMove],
    tol: f64,
    flag: bool,
    kx: f64,
    ky: f64,
    params: Option<SmoothParams>,
    lead_index: Option<usize>,
) -> (Vec<PathPoint>, CompiledSmoother) {
    let sm = compile_smoother_moves(moves, tol, flag, kx, ky, params, lead_index);
    let default_feed = moves.first().map_or(1e9, |m| m.feed);
    let mut out: Vec<PathPoint> = Vec::new();
    for nd in sm.nodes() {
        let f = sm.feed_at(nd.s.min(sm.length));
        let feed = if f != 0.0 { f } else { default_feed };
        let pt = PathPoint {
            s: nd.s,
            radius: nd.radius,
            feed,
            limit: 1e9,
            factor: nd.factor,
        };
        if let Some(last) = out.last_mut() {
            if pt.s - last.s <= 1e-9 {
                last.radius = last.radius.min(pt.radius);
                last.factor = last.factor.min(pt.factor);
                continue;
            }
        }
        out.push(pt);
    }
    (out, sm)
}

/// `CContoutSmooth` corner blender.
#[derive(Debug, Clone, Default)]
pub struct ContourSmoother {
    pub config: SmoothConfig,
}

impl ContourSmoother {
    pub fn new(config: SmoothConfig) -> Self {
        Self { config }
    }

    pub fn smooth(&self, segments: &[Segment]) -> SmoothedPath {
        smooth_path_points(segments, &self.config, None)
    }
}

/// Compute curvature nodes `[s, radius]` for `segments` with tolerance `tol`.
pub fn smooth_nodes(segments: &[Segment], tol: f64) -> Vec<[f64; 2]> {
    let moves: Vec<SmoothMove> = segments
        .iter()
        .map(|&s| SmoothMove::new(s, true, 0.0))
        .collect();
    let sm = compile_smoother_moves(&moves, tol, true, 1.0, 1.0, None, None);
    sm.nodes().into_iter().map(|n| [n.s, n.radius]).collect()
}

/// Smooth path segments and optionally track a lead-in boundary index.
pub fn smooth_path_points(
    segments: &[Segment],
    config: &SmoothConfig,
    lead_index: Option<usize>,
) -> SmoothedPath {
    let moves: Vec<SmoothMove> = segments
        .iter()
        .map(|&s| SmoothMove::new(s, true, 0.0))
        .collect();
    let sm = compile_smoother_moves(
        &moves,
        config.tol,
        config.enabled,
        1.0,
        1.0,
        None,
        lead_index,
    );
    let nodes_full = sm.nodes();
    let nodes: Vec<[f64; 2]> = nodes_full.iter().map(|n| [n.s, n.radius]).collect();
    let points: Vec<Point> = nodes_full
        .iter()
        .map(|n| {
            let p = sm.point_at(n.s);
            Point::new(p[0], p[1])
        })
        .collect();
    SmoothedPath {
        nodes,
        points,
        total_length: sm.length,
        lead_index,
    }
}

/// Scalar Gaussian elimination linear solver used by blend/spline fitting (`smooth._solve` 1-col).
pub fn solve_linear(a_in: &[Vec<f64>], b_in: &[f64]) -> Option<Vec<f64>> {
    let n = a_in.len();
    if b_in.len() != n {
        return None;
    }
    let b2: Vec<[f64; 2]> = b_in.iter().map(|&v| [v, 0.0]).collect();
    let sol = solve_2col(a_in, &b2)?;
    Some(sol.into_iter().map(|r| r[0]).collect())
}
