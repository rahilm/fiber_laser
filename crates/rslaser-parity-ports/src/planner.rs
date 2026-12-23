//! Look-ahead velocity planner (`CVelocityPlanning` v1.3.23 in `CADModule.dll`).
//!
//! Ported operation-for-operation from `rebuild/rslaser/parity_ports/cadmodule/planner.py`.

use crate::profile::{ScurveProfile, accel_profile_solve, scurve_solve};
use rslaser_model::py312_fsum;
use serde::{Deserialize, Serialize};

/// Radius value representing straight segments (`R_STRAIGHT` in `planner.py`).
pub const R_STRAIGHT: f64 = 1e9;

/// Ten-double `CVelocityPlanning` parameter block (`this+0x28`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PlannerParams {
    pub max_acc: f64,
    pub acc_time: f64,
    pub precision: f64,
    pub max_vel: f64,
    pub min_vel: f64,
    pub period_ms: f64,
    pub start_slow_len: f64,
    pub start_slow_vel: f64,
    pub end_slow_len: f64,
    pub end_slow_vel: f64,
}

impl Default for PlannerParams {
    fn default() -> Self {
        Self {
            max_acc: 2000.0,
            acc_time: 0.125,
            precision: 0.05,
            max_vel: 200.0,
            min_vel: 0.0,
            period_ms: 1.0,
            start_slow_len: 0.0,
            start_slow_vel: 200.0,
            end_slow_len: 0.0,
            end_slow_vel: 200.0,
        }
    }
}

impl PlannerParams {
    pub fn clamped(&self) -> Self {
        let mut p = *self;
        if p.acc_time < 0.06 {
            p.acc_time = 0.06;
        }
        if 0.25 < p.acc_time {
            p.acc_time = 0.25;
        }
        p.start_slow_vel = if p.min_vel <= p.start_slow_vel {
            p.start_slow_vel
        } else {
            p.min_vel
        };
        p
    }

    pub fn jerk(&self) -> f64 {
        let a = self.max_acc;
        let t = self.acc_time;
        let v = self.max_vel;
        if v <= a * t * 0.5 {
            v * 4.0 / t / t
        } else {
            (a + a) / t
        }
    }
}

/// One 72-byte planner input record.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PathPoint {
    pub s: f64,
    pub radius: f64,
    pub feed: f64,
    pub limit: f64,
    pub factor: f64,
}

impl PathPoint {
    pub const fn new(s: f64, radius: f64, feed: f64) -> Self {
        Self {
            s,
            radius,
            feed,
            limit: 1e9,
            factor: 1.0,
        }
    }
}

/// One planned velocity block spanning indices `[i0, i1]` of the input path.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VelocityBlock {
    pub i0: usize,
    pub i1: usize,
    pub profile: ScurveProfile,
}

/// Output of [`plan_velocity`].
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct VelocityPlan {
    pub duration: f64,
    pub length: f64,
    pub point_vel: Vec<f64>,
    pub blocks: Vec<VelocityBlock>,
    pub params: PlannerParams,
}

impl VelocityPlan {
    /// Sample cumulative arc length at every servo period (`Plan.sample`).
    pub fn sample(&self) -> Vec<f64> {
        self.sample_with_period(self.params.period_ms)
    }

    pub fn sample_with_period(&self, period_ms: f64) -> Vec<f64> {
        let dt = period_ms * 0.001;
        let mut out = Vec::new();
        let mut carry = -1.0_f64;
        let mut off = 0.0_f64;
        for blk in &self.blocks {
            let b = &blk.profile;
            let t0 = if 0.0 <= carry || dt <= carry {
                dt - carry
            } else {
                0.0
            };
            let (pos, tnext) = b.sample_from_dt(t0, dt);
            let total = b.duration();
            carry = if !pos.is_empty() {
                total - (tnext - dt)
            } else {
                carry - total
            };
            for p in pos {
                out.push(p + off);
            }
            off = b.l + off;
        }
        out
    }

    /// `(s, v)` at absolute time `t`.
    pub fn state_at_time(&self, t: f64) -> (f64, f64) {
        let mut acc = 0.0;
        let mut s0 = 0.0;
        for blk in &self.blocks {
            let d = blk.profile.duration();
            if t <= acc + d {
                let (pos, v, _) = blk.profile.state(t - acc);
                return (s0 + pos, v);
            }
            acc += d;
            s0 = blk.profile.l + s0;
        }
        (self.length, 0.0)
    }
}

/// Empirical speed limit for curvature radius `r` (`CAD 0x1010c9f0`).
pub fn curvature_speed(r: f64, q: f64, p: f64) -> f64 {
    let mut v = if r <= 1.6 {
        8.0 * q * r
    } else {
        let g = if r <= 6.0 {
            102.4 * q * q + (r - 1.6) * (30.0 * (q - 3.0) + 40.0)
        } else if r < 12.0 {
            102.4 * q * q + 132.0 * q - 220.0 + 150.0 * (r - 6.0) * (q - 2.0)
        } else {
            102.4 * q * q + 1032.0 * q - 2020.0
        };
        (r * g).max(0.0).sqrt()
    };
    if p >= 0.03 {
        let diff = 73.8 * p - 3.69;
        let d = diff * diff;
        let h = if d > 0.0 {
            25.0 * q * q / d
        } else {
            f64::INFINITY
        };
        v += 73.8 * (p - 0.05) * r.min(h);
    } else {
        let diff = 3.0 - 90.0 * p;
        let d = diff * diff;
        let k = if d > 0.0 { q * q / d } else { f64::INFINITY };
        v += 15.0 * (30.0 * p - 1.0) * r.min(k);
    }
    v
}

#[derive(Debug, Clone, Copy)]
struct Pt {
    ds: f64,
    v: f64,
    w: f64,
    s: f64,
}

#[inline]
fn cbrt_pow(x: f64) -> f64 {
    if x.is_nan() || x < 0.0 {
        f64::NAN
    } else {
        x.powf(1.0 / 3.0)
    }
}

#[inline]
fn x87_gt(a: f64, b: f64) -> bool {
    a > b || a.is_nan() || b.is_nan()
}

#[inline]
fn x87_sqrt(x: f64) -> f64 {
    if x.is_nan() || x < 0.0 {
        f64::NAN
    } else {
        x.sqrt()
    }
}

fn point_limits(points: &[PathPoint], prm: &PlannerParams, use_curvature: bool) -> Vec<Pt> {
    let n = points.len();
    let mut pts = Vec::with_capacity(n);
    if !use_curvature {
        for p in points {
            pts.push(Pt {
                ds: 0.0,
                v: p.limit,
                w: p.feed,
                s: p.s,
            });
        }
        for i in 1..n {
            pts[i].ds = pts[i].s - pts[i - 1].s;
        }
        return pts;
    }
    let q = 0.5 / prm.acc_time;
    for p in points {
        pts.push(Pt {
            ds: 0.0,
            v: curvature_speed(p.radius, q, prm.precision),
            w: p.feed,
            s: p.s,
        });
    }
    for i in 1..n {
        let av = pts[i - 1].v;
        let as_ = pts[i - 1].s;
        let b = &mut pts[i];
        b.w = if b.v <= av { av } else { b.v };
        if points[i].feed < b.w {
            b.w = points[i].feed;
        }
        b.ds = b.s - as_;
    }
    for _ in 0..(4 * n + 8) {
        if n < 2 {
            break;
        }
        let mut done = true;
        let last = n - 1;
        for i in 1..n {
            if pts[i].w <= 0.01 {
                if i < 2 {
                    if i < last && pts[i].w < pts[i + 1].w {
                        pts[i].w = pts[i + 1].w;
                    }
                } else {
                    pts[i].w = pts[i - 1].w;
                }
                if pts[i].w < 0.01 {
                    done = false;
                }
            }
        }
        if done {
            break;
        }
    }
    for (r, p) in pts.iter_mut().zip(points.iter()) {
        if prm.max_vel < r.v {
            r.v = prm.max_vel;
        }
        r.v = p.factor * r.v;
        if r.v < prm.min_vel {
            r.v = prm.min_vel;
        }
        if p.limit < r.v {
            r.v = p.limit;
        }
        if p.feed < r.v {
            r.v = p.feed;
        }
    }
    pts[n - 1].v = 0.0;
    pts[0].v = 0.0;
    pts
}

fn slow_start_end(mut pts: Vec<Pt>, prm: &PlannerParams) -> Vec<Pt> {
    if pts.len() < 2 {
        return pts;
    }
    let mut l1 = prm.end_slow_len;
    let s_end = pts[pts.len() - 1].s;
    let mut l0 = prm.start_slow_len;
    if s_end < l1 + l0 {
        l1 = 0.5 * s_end;
        l0 = l1;
    }
    let p7 = prm.start_slow_vel;
    let p9 = prm.end_slow_vel;
    if 0.1 <= l0 {
        for i in 1..pts.len() {
            if pts[i].s + 0.01 <= l0 {
                continue;
            }
            let d = pts[i].s - l0;
            if 0.05 < d.abs() {
                let mut rec = pts[0];
                if p7 < rec.w {
                    rec.w = p7;
                }
                pts[i].ds = d;
                rec.ds = l0 - pts[i - 1].s;
                rec.v = rec.w;
                rec.s = l0;
                pts.insert(i, rec);
            }
            for r in pts.iter_mut().take(i + 1) {
                r.w = if p7 <= r.w { p7 } else { r.w };
                r.v = if p7 <= r.v { p7 } else { r.v };
            }
            break;
        }
    }
    if 0.1 <= l1 {
        let s_end = pts[pts.len() - 1].s;
        for j in (0..pts.len() - 1).rev() {
            if !(s_end - pts[j].s > l1) {
                continue;
            }
            if 0.05 < ((s_end - pts[j].s) - l1).abs() {
                let x = s_end - l1;
                let mut rec = pts[j + 1];
                rec.ds = x - pts[j].s;
                pts[j + 1].ds = pts[j + 1].s - x;
                rec.s = x;
                pts.insert(j + 1, rec);
            }
            for k in ((j + 2)..pts.len()).rev() {
                let r = &mut pts[k];
                r.w = if p9 <= r.w { p9 } else { r.w };
                r.v = if p9 <= r.v { p9 } else { r.v };
            }
            break;
        }
    }
    pts
}

#[derive(Clone)]
struct BlockRec {
    a: usize,
    b: usize,
    p: ScurveProfile,
}

struct BlockPlanner {
    p: Vec<Pt>,
    a: f64,
    j: f64,
    t: f64,
    vmax: f64,
}

impl BlockPlanner {
    fn block_vmax(&self, a: usize, b: usize) -> f64 {
        let mut m = self.p[a].v;
        for i in (a + 1)..=b {
            if m < self.p[i].w {
                m = self.p[i].w;
            }
        }
        m
    }

    fn jb(&self, vmax: f64, vmin: f64) -> f64 {
        ((vmax - vmin) * 0.6 / self.vmax + 0.4) * self.j
    }

    fn valleys(&self, a: usize, b: usize) -> Vec<usize> {
        if !(2 < b - a) {
            return Vec::new();
        }
        let mut idx = Vec::new();
        let mut tr_sum = Vec::new();
        let mut prev = 0i32;
        for i in (a + 1)..b {
            let dv = self.p[i].v - self.p[i - 1].v;
            let tr = if dv <= 1.0 {
                if -1.0 <= dv { 0 } else { -1 }
            } else {
                1
            };
            if tr * prev < 1 && (prev == -1 || tr == 1) {
                idx.push(i - 1);
                tr_sum.push(tr + prev);
            }
            prev = tr;
        }
        let mut out = Vec::new();
        let n = idx.len();
        let mut k = 0;
        while k < n {
            if tr_sum[k] == 0 {
                out.push(idx[k]);
            } else if tr_sum[k] == -1 && (k == n - 1 || (k < n - 1 && tr_sum[k + 1] == 1)) {
                out.push(idx[k]);
                if k < n - 1 {
                    out.push(idx[k + 1]);
                    k += 1;
                }
            }
            k += 1;
        }
        out
    }

    fn cap_pairs(&mut self, v: &[usize]) {
        if v.len() < 3 {
            return;
        }
        for k in 1..v.len() {
            let a = v[k - 1];
            let b = v[k];
            let va = self.p[a].v;
            let vb = self.p[b].v;
            let mut m = va;
            for i in (a + 1)..=b {
                if m < self.p[i].w {
                    m = self.p[i].w;
                }
            }
            let vhi = if va <= vb { vb } else { va };
            if m < vhi * 1.2 {
                if vhi < self.p[b].v && a + 1 < b {
                    self.p[b].v = vhi;
                }
                if vhi < self.p[b].w {
                    self.p[b].w = vhi;
                }
            }
        }
    }

    fn reach_speed(v0: f64, j: f64, l: f64, lo: f64, hi: f64, tol: f64) -> f64 {
        let v02 = v0 * v0;
        let c = l * j * l;
        let f_lo = (v0 + lo) * (lo * lo - v02) - c;
        let f_hi = (v0 + hi) * (hi * hi - v02) - c;
        if f_lo.abs() < tol {
            return lo;
        }
        if !(tol <= f_hi.abs()) {
            return hi;
        }
        if 0.0 < f_hi * f_lo {
            return if f_hi.abs() <= f_lo.abs() { lo } else { hi };
        }
        let (mut x, mut y) = if f_lo <= f_hi { (hi, lo) } else { (lo, hi) };
        let mut mid = (x + y) * 0.5;
        for _ in 0..4000 {
            let lo2 = y;
            mid = (x + lo2) * 0.5;
            let f = (mid + v0) * (mid * mid - v02) - c;
            if f <= tol && -tol <= f {
                return mid;
            }
            if 0.0 < f {
                x = mid;
            } else {
                y = mid;
            }
        }
        mid
    }

    fn block(&mut self, a: usize, b: usize, fixup: bool) -> (bool, BlockRec) {
        let vs = self.p[a].v;
        let ve = self.p[b].v;
        let vm = self.block_vmax(a, b);
        let vmin = if vs <= ve { vs } else { ve };
        let mut blk = ScurveProfile {
            l: self.p[b].s - self.p[a].s,
            vs,
            vmax: vm,
            ve,
            a: self.a,
            j: self.jb(vm, vmin),
            t: [0.0; 7],
            s: [0.0; 7],
            feasible: true,
            b: b as f64,
            accel_a: a as f64,
        };
        let ok = scurve_solve(&mut blk);
        let mut dec = false;
        if !ok && 1.2 <= blk.j / self.j && fixup {
            dec = blk.ve < blk.vs;
            let (lo, hi) = if dec {
                (blk.ve, blk.vs)
            } else {
                (blk.vs, blk.ve)
            };
            let mut tol = blk.vmax * 0.01;
            if 5.0 < tol {
                tol = 5.0;
            }
            let v = Self::reach_speed(lo, blk.j, blk.l, lo, hi, tol);
            if dec {
                blk.vs = v;
            } else {
                blk.ve = v;
            }
            self.p[a].v = blk.vs;
            self.p[b].v = blk.ve;
            blk.a = self.a;
            blk.j = self.j;
            scurve_solve(&mut blk);
        }
        (!dec, BlockRec { a, b, p: blk })
    }

    fn fwd_check(&self, blk: &ScurveProfile, a: usize, b: usize, tol: f64) -> isize {
        let j = blk.j;
        let acc = blk.a;
        let vs = blk.vs;
        let vm = blk.vmax;
        let t = &blk.t;
        let s = &blk.s;
        let v1 = vs + j * t[0] * t[0] * 0.5;
        let v2 = vm - t[2] * j * t[2] * 0.5;
        let e1 = s[0];
        let e2 = s[1] + e1;
        let e3 = s[2] + e2;
        let mut d = 0.0;
        for i in (a + 1)..b {
            d = self.p[i].ds + d;
            let mut m = self.p[i].v * tol;
            if !(1.0 < m) {
                m = 1.0;
            }
            let lim = self.p[i].v + m;
            if !(d >= e1) {
                if lim < v1 {
                    let pp = vs * 6.0 / j;
                    let qq = d * -6.0 / j;
                    let disc = x87_sqrt(pp * pp * pp / 27.0 + qq * qq * 0.25);
                    let h = qq * 0.5;
                    let tt = cbrt_pow(disc - h) - cbrt_pow(h + disc);
                    if !(0.0 > tt) {
                        let v = j * tt * tt * 0.5 + vs;
                        if x87_gt(v, lim) {
                            return i as isize;
                        }
                    }
                }
            } else if !(d >= e2) {
                let v = x87_sqrt(v1 * v1 + (acc + acc) * (d - e1));
                if x87_gt(v, lim) {
                    return i as isize;
                }
            } else {
                if e3 <= d {
                    return -1;
                }
                if vm > lim {
                    let v = x87_sqrt(v2 * v2 + (((vm - v2) / t[2]) * 2.0) * (d - e2));
                    if x87_gt(v, lim) {
                        return i as isize;
                    }
                }
            }
        }
        -1
    }

    fn back_check(&self, blk: &ScurveProfile, a: usize, b: usize, tol: f64) -> isize {
        let j = blk.j;
        let acc = blk.a;
        let ve = blk.ve;
        let vm = blk.vmax;
        let t = &blk.t;
        let s = &blk.s;
        let u1 = ve + j * t[6] * t[6] * 0.5;
        let u2 = vm - t[4] * j * t[4] * 0.5;
        let e1 = s[6];
        let e2 = s[5] + e1;
        let e3 = s[4] + e2;
        let mut d = 0.0;
        for i in ((a + 1)..b).rev() {
            d = self.p[i + 1].ds + d;
            let lim = tol * self.p[i].v + self.p[i].v + 8.0;
            if !(d >= e1) {
                if lim < u1 {
                    let pp = ve * 6.0 / j;
                    let qq = d * -6.0 / j;
                    let disc = x87_sqrt(pp * pp * pp / 27.0 + qq * qq * 0.25);
                    let h = qq * 0.5;
                    let tt = cbrt_pow(disc - h) - cbrt_pow(h + disc);
                    if !(0.0 > tt) {
                        let v = j * tt * tt * 0.5 + ve;
                        if x87_gt(v, lim) {
                            return i as isize;
                        }
                    }
                }
            } else if !(d >= e2) {
                if vm > lim {
                    let v = x87_sqrt(u1 * u1 + (acc + acc) * (d - e1));
                    if x87_gt(v, lim) {
                        return i as isize;
                    }
                }
            } else {
                if e3 <= d {
                    return -1;
                }
                if vm > lim {
                    // Preserves DLL quirk: uses t[5] where t[4] is meant.
                    let v = x87_sqrt(u2 * u2 + (((vm - u2) / t[5]) * 2.0) * (d - e2));
                    if x87_gt(v, lim) {
                        return i as isize;
                    }
                }
            }
        }
        -1
    }

    fn violation(&self, blk: &ScurveProfile, a: usize, b: usize, tol: f64) -> (i32, isize) {
        if b - a < 2 {
            return (0, -1);
        }
        if blk.ve <= blk.vs {
            let c = self.back_check(blk, a, b, tol * 1.25);
            if 0 < c {
                return (3, c);
            }
            let c2 = if 0.001 < blk.vmax - blk.vs {
                self.fwd_check(blk, a, b, tol + tol)
            } else {
                -1
            };
            if 0 < c2 {
                return (1, c2);
            }
        } else {
            let c = self.fwd_check(blk, a, b, tol * 1.25);
            if 0 < c {
                return (1, c);
            }
            let c2 = if 0.001 < blk.vmax - blk.ve {
                self.back_check(blk, a, b, tol + tol)
            } else {
                -1
            };
            if 0 < c2 {
                return (3, c2);
            }
        }
        let s = &blk.s;
        let acc = s[1] + s[0] + s[2];
        let cr = s[3];
        let mut d = 0.0;
        let mut best: isize = -1;
        for i in (a + 1)..b {
            d = self.p[i].ds + d;
            if acc <= d {
                if cr + acc < d {
                    break;
                }
                let mut m = 0.5;
                if 0.5 <= self.p[i].v * tol {
                    m = self.p[i].v * tol;
                }
                if self.p[i].v + m < blk.vmax
                    && (best == -1 || self.p[i].v < self.p[best as usize].v)
                {
                    best = i as isize;
                }
            }
        }
        if best != -1 { (2, best) } else { (0, -1) }
    }

    fn plan_range(&mut self, a: usize, b: usize, fixup: bool, tol: f64) -> Vec<BlockRec> {
        let mut out = Vec::new();
        let mut todo: Vec<(bool, usize, usize, bool)> = vec![(false, a, b, fixup)];
        while let Some((is_block, lo, hi, fx)) = todo.pop() {
            if is_block {
                out.push(self.block(lo, hi, false).1);
                continue;
            }
            if lo == hi {
                continue;
            }
            let (ok, blk) = self.block(lo, hi, fx);
            if !ok {
                continue;
            }
            let (code, c) = self.violation(&blk.p, lo, hi, tol);
            let cu = c as usize;
            match code {
                0 => out.push(blk),
                1 => {
                    out.push(self.block(lo, cu, false).1);
                    todo.push((false, cu, hi, false));
                }
                3 => {
                    todo.push((true, cu, hi, false));
                    todo.push((false, lo, cu, false));
                }
                _ => {
                    todo.push((false, cu, hi, false));
                    todo.push((false, lo, cu, false));
                }
            }
        }
        out
    }

    fn split(&mut self, a: usize, b: usize) -> Vec<BlockRec> {
        if a == b {
            return Vec::new();
        }
        let mut v = self.valleys(a, b);
        v.push(b);
        self.cap_pairs(&v);
        let fixup = self.p.len() < 3;
        let mut out = Vec::new();
        for k in 0..v.len() {
            let lo = if k == 0 { a } else { v[k - 1] };
            out.extend(self.plan_range(lo, v[k], fixup, 0.05));
        }
        out
    }

    fn merge_dist(&self, v0: f64, v1: f64) -> f64 {
        let dv = v1 - v0;
        if !(0.0 <= dv) {
            return 0.0;
        }
        let a = self.a;
        let j = self.j;
        if (a * a) / j <= dv {
            (v0 + v1) * (a / j + dv / a) * 0.5
        } else {
            x87_sqrt(dv / j) * (v0 + v1)
        }
    }

    fn merge_steep(&self, mut blocks: Vec<BlockRec>) -> Vec<BlockRec> {
        let n = blocks.len();
        if n < 2 {
            return blocks;
        }
        let j_base = self.j;
        let mut rev: Vec<BlockRec> = Vec::new();
        let mut k: isize = n as isize - 1;
        while k >= 0 {
            let blk = &blocks[k as usize];
            if blk.p.j < j_base * 1.2 || blk.p.vs < blk.p.ve {
                rev.push(blk.clone());
                k -= 1;
                continue;
            }
            let mut m = blk.clone();
            let ve = m.p.ve;
            let mut j: isize = k - 1;
            let mut vs_new = m.p.vs;
            while j >= 0 {
                let prv = &blocks[j as usize];
                m.a = prv.a;
                m.p.accel_a = m.a as f64;
                m.p.l = m.p.l + prv.p.l;
                m.p.vs = prv.p.vs;
                vs_new = prv.p.vs;
                m.p.vmax = prv.p.vmax;
                if vs_new < ve {
                    break;
                }
                if self.merge_dist(ve, vs_new) < m.p.l {
                    break;
                }
                j -= 1;
            }
            let vmin = if vs_new <= ve { vs_new } else { ve };
            m.p.j = self.jb(m.p.vmax, vmin);
            m.p.a = self.a;
            scurve_solve(&mut m.p);
            rev.push(m);
            k = j - 1;
        }
        rev.reverse();
        blocks = rev;
        let n = blocks.len();
        let mut out: Vec<BlockRec> = Vec::new();
        let mut k = 0usize;
        while k < n {
            let blk = &blocks[k];
            if blk.p.j < j_base * 1.2 || blk.p.ve < blk.p.vs {
                out.push(blk.clone());
                k += 1;
                continue;
            }
            let mut m = blk.clone();
            let vs = m.p.vs;
            let mut j = k + 1;
            let mut ve_new = m.p.ve;
            while j < n {
                let nxt = &blocks[j];
                m.b = nxt.b;
                m.p.b = m.b as f64;
                m.p.l = nxt.p.l + m.p.l;
                m.p.vmax = nxt.p.vmax;
                m.p.ve = nxt.p.ve;
                ve_new = nxt.p.ve;
                if ve_new < vs {
                    break;
                }
                if self.merge_dist(vs, ve_new) < m.p.l {
                    break;
                }
                j += 1;
            }
            let vmin = if ve_new < vs { ve_new } else { vs };
            m.p.j = self.jb(m.p.vmax, vmin);
            m.p.a = self.a;
            scurve_solve(&mut m.p);
            out.push(m);
            k = j + 1;
        }
        out
    }

    fn ramp_class(&self, blk: &ScurveProfile) -> i32 {
        let t = &blk.t;
        let ta = t[1] + t[0] + t[2];
        let td = t[5] + t[4] + t[6];
        let total = t[3] + ta + td;
        if total <= self.t * 1.5 && (ta <= 0.001 || td <= 0.001) {
            if 0.75 < ta / total {
                return 1;
            }
            if 0.75 < td / total {
                return -1;
            }
        }
        0
    }

    fn merge_short(&self, blocks: Vec<BlockRec>) -> Vec<BlockRec> {
        let n = blocks.len();
        let cls: Vec<i32> = blocks.iter().map(|b| self.ramp_class(&b.p)).collect();
        let mut out = Vec::new();
        let mut k = 0usize;
        while k < n {
            if cls[k] == 0 {
                out.push(blocks[k].clone());
                k += 1;
                continue;
            }
            let mut j = k + 1;
            while j < n && cls[j] == cls[k] {
                j += 1;
            }
            let a = blocks[k].a;
            let b = blocks[j - 1].b;
            let vs = self.p[a].v;
            let ve = self.p[b].v;
            let vm = if ve < vs { vs } else { ve };
            let vmin = if vs <= ve { vs } else { ve };
            let mut m = ScurveProfile {
                l: self.p[b].s - self.p[a].s,
                vs,
                vmax: vm,
                ve,
                a: self.a,
                j: self.jb(vm, vmin),
                t: [0.0; 7],
                s: [0.0; 7],
                feasible: true,
                b: b as f64,
                accel_a: a as f64,
            };
            accel_profile_solve(&mut m);
            out.push(BlockRec { a, b, p: m });
            k = j;
        }
        out
    }

    fn flatten(blocks: &mut [BlockRec]) {
        for blk in blocks.iter_mut().rev() {
            let p = &mut blk.p;
            let vhi = if p.vs < p.ve { p.ve } else { p.vs };
            if p.vmax <= 1.33 * vhi && 0.01 + vhi <= p.vmax {
                p.vmax = vhi;
                let t = p.t;
                let ta = t[1] + t[0] + t[2];
                let td = t[5] + t[4] + t[6];
                let x = if p.vs < p.ve { td } else { ta };
                if 0.2 <= (x + t[3]) / (td + ta + t[3]) {
                    scurve_solve(p);
                } else {
                    accel_profile_solve(p);
                }
            }
        }
    }

    fn run(mut self) -> Vec<BlockRec> {
        let n = self.p.len();
        if n < 2 {
            return Vec::new();
        }
        let blocks = self.split(0, n - 1);
        let blocks = self.merge_steep(blocks);
        let mut blocks = self.merge_short(blocks);
        Self::flatten(&mut blocks);
        blocks
    }
}

/// Run the look-ahead velocity planner over `points` with explicit `use_curvature`.
pub fn plan_velocity_with_mode(
    points: &[PathPoint],
    params: &PlannerParams,
    use_curvature: bool,
) -> VelocityPlan {
    let prm = params.clamped();
    if points.is_empty() {
        return VelocityPlan {
            params: prm,
            ..Default::default()
        };
    }
    let pts = point_limits(points, &prm, use_curvature);
    let pts = slow_start_end(pts, &prm);
    let j = prm.jerk();
    let point_vel: Vec<f64> = pts.iter().map(|r| r.v).collect();
    let bp = BlockPlanner {
        p: pts,
        a: prm.max_acc,
        j,
        t: prm.acc_time,
        vmax: prm.max_vel,
    };
    let recs = bp.run();
    let duration = py312_fsum(recs.iter().map(|r| r.p.duration()));
    let length = py312_fsum(recs.iter().map(|r| r.p.l));
    let blocks = recs
        .into_iter()
        .map(|r| VelocityBlock {
            i0: r.a,
            i1: r.b,
            profile: r.p,
        })
        .collect();
    VelocityPlan {
        duration,
        length,
        point_vel,
        blocks,
        params: prm,
    }
}

/// Run the look-ahead velocity planner over `points`.
pub fn plan_velocity(points: &[PathPoint], params: &PlannerParams) -> VelocityPlan {
    plan_velocity_with_mode(points, params, true)
}
