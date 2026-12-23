//! openNURBS cubic NURBS evaluation and `CurveTable` sample table (`splineAnalyerVc100.dll`).
//!
//! Ported operation-for-operation from `rebuild/rslaser/parity_ports/cadmodule/curvetable.py`
//! and `rebuild/rslaser/_native/_geom.c`.

use crate::cpython_math::py_vector_norm;
use crate::crtmath;
use rslaser_model::Point;
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

pub const DBL_MIN_ON: f64 = 2.2250738585072014e-308;
pub const ANGLE_STEP: f64 = 0.017453292519943295 * 2.0;
pub const SAMPLE_TOL: f64 = 0.05;
pub const R_LINE: f64 = 10_000.0;

#[inline(never)]
pub(crate) fn libm_sin(x: f64) -> f64 {
    std::hint::black_box(x).sin()
}

#[inline(never)]
pub(crate) fn libm_cos(x: f64) -> f64 {
    std::hint::black_box(x).cos()
}

/// One `0xa8`-byte record of `CurveTable` (`_Rec` in `curvetable.py`).
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct CurveRec {
    pub u: f64,
    pub x: f64,
    pub y: f64,
    pub s: f64,
    pub inv_d1_sq: f64,
    pub tx: f64,
    pub ty: f64,
    pub kx: f64,
    pub ky: f64,
    pub r: f64,
    pub seg_len: f64,
    pub is_arc: bool,
    pub cx: f64,
    pub cy: f64,
    pub arc_r: f64,
    pub a0: f64,
    pub a1: f64,
    pub p0: Point,
    pub p1: Point,
}

/// Sampled arc-length/curvature lookup table for a cubic NURBS curve piece.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CurveTable {
    pub ctrl: Vec<Point>,
    pub knots: Vec<f64>,
    pub u0: f64,
    pub u1: f64,
    pub total: f64,
    pub length: f64,
    pub recs: Vec<CurveRec>,
}

/// `msvcr100` `_hypot` alias used by `curvetable`.
#[inline]
pub fn ms_hypot(x: f64, y: f64) -> f64 {
    crtmath::hypot(x, y)
}

/// openNURBS `ON_3dVector::Length` (max-component scaled formula; `y` wins ties with `x`).
pub fn on_length(x: f64, y: f64, z: f64) -> f64 {
    let fx = x.abs();
    let fy = y.abs();
    let fz = z.abs();
    let (m, o1, o2) = if fy >= fx && fy >= fz {
        (fy, fz, fx)
    } else if fz >= fx && fz >= fy {
        (fz, fx, fy)
    } else {
        (fx, fy, fz)
    };
    if m <= DBL_MIN_ON {
        return if m > 0.0 && m.is_finite() { m } else { 0.0 };
    }
    let r = 1.0 / m;
    let a = o2 * r;
    let b = o1 * r;
    ((1.0 + a * a) + b * b).sqrt() * m
}

#[inline]
fn unitize(x: f64, y: f64) -> (f64, f64, bool) {
    let d = on_length(x, y, 0.0);
    if d > DBL_MIN_ON {
        let r = 1.0 / d;
        (x * r, y * r, true)
    } else {
        (0.0, 0.0, false)
    }
}

#[inline]
fn acos_clamped(c: f64) -> f64 {
    let clamped = if c > 1.0 {
        1.0
    } else if c < -1.0 {
        -1.0
    } else {
        c
    };
    crtmath::acos(clamped)
}

#[inline]
fn r_of_k(kx: f64, ky: f64) -> f64 {
    if ky.abs() + kx.abs() > 1500.0 {
        return 0.001;
    }
    let q = ky * ky + kx * kx;
    if q <= 1e-8 {
        return R_LINE;
    }
    let r = 1.0 / q.sqrt();
    if r < 0.001 { 0.001 } else { r }
}

#[inline]
fn angle_from_x(vx: f64, vy: f64) -> f64 {
    if ms_hypot(1.0 - vx, 0.0 - vy) < 1e-8 {
        return 0.0;
    }
    let mut d = crtmath::atan2(vy, vx) - 0.0;
    if PI < d {
        d -= 6.283185307179586;
    } else if d <= -3.141592653589793 {
        d += 6.283185307179586;
    }
    d
}

fn basis(order: usize, knot: &[f64], t: f64) -> Vec<f64> {
    let d = order - 1;
    let mut n = vec![0.0; order * order];
    if knot[d] == knot[d - 1] {
        return n;
    }
    let mut idx = order * order - 1;
    n[idx] = 1.0;
    let mut t_k = vec![0.0; d];
    let mut k_t = vec![0.0; d];
    for j in 0..d {
        t_k[j] = t - knot[d - 1 - j];
        k_t[j] = knot[d + j] - t;
        let prev = idx;
        idx -= order + 1;
        let mut x = 0.0;
        for r in 0..=j {
            let a = t_k[j - r];
            let b = k_t[r];
            let y = n[prev + r] / (b + a);
            n[idx + r] = y * b + x;
            x = a * y;
        }
        n[idx + j + 1] = x;
    }
    let lo = 0.9999999850988388;
    let hi = 1.0000000149011612;
    if n[0] <= lo {
        if lo < n[d] && n[d] != 1.0 && n[d] < hi && n[..d].iter().all(|&v| v == 0.0) {
            n[d] = 1.0;
        }
    } else if n[0] != 1.0 && n[0] < hi && n[1..=d].iter().all(|&v| v == 0.0) {
        n[0] = 1.0;
    }
    n
}

fn basis_derivatives(order: usize, knot: &[f64], der_count: usize, n: &mut [f64]) {
    let d = order - 1;
    let mut dk: Vec<Vec<f64>> = Vec::with_capacity(der_count + 1);
    dk.push(Vec::new());
    for k in 0..der_count {
        let j = d - k;
        let mut row = Vec::with_capacity(j);
        for i in 0..j {
            row.push(1.0 / (knot[k + i + j] - knot[k + i]));
        }
        dk.push(row);
    }
    let mut a0 = vec![0.0; order];
    let mut a1 = vec![0.0; order];
    for i in 0..order {
        a0[0] = 1.0;
        for k in 1..=der_count {
            let base = order * k;
            let mut dn = 0.0;
            let mut j: isize = k as isize - i as isize;
            if j <= 0 {
                a1[0] = a0[0] * dk[k][i - k];
                dn = a1[0] * n[base + i];
                j = 1;
            }
            let jmax: isize = d as isize - i as isize;
            if jmax < k as isize {
                while j <= jmax {
                    let ju = j as usize;
                    a1[ju] = (a0[ju] - a0[ju - 1]) * dk[k][i + ju - k];
                    dn = a1[ju] * n[base + i + ju] + dn;
                    j += 1;
                }
            } else {
                while j < k as isize {
                    let ju = j as usize;
                    a1[ju] = (a0[ju] - a0[ju - 1]) * dk[k][i + ju - k];
                    dn = a1[ju] * n[base + i + ju] + dn;
                    j += 1;
                }
                a1[k] = -(dk[k][i] * a0[k - 1]);
                dn = a1[k] * n[base + i + k] + dn;
            }
            n[base + i] = dn;
            std::mem::swap(&mut a0, &mut a1);
        }
    }
    let mut dn = d as f64;
    let mut c = dn;
    let mut p = order;
    for _ in 0..der_count {
        for i in 0..order {
            n[p + i] = n[p + i] * c;
        }
        p += order;
        dn -= 1.0;
        c = c * dn;
    }
}

fn quotient_rule(v: &mut [[f64; 3]], der_count: usize) -> Vec<[f64; 2]> {
    let w = v[0][2];
    if w == 0.0 {
        return v.iter().map(|r| [r[0], r[1]]).collect();
    }
    let inv_w = 1.0 / w;
    for r in v.iter_mut() {
        r[0] = r[0] * inv_w;
        r[1] = r[1] * inv_w;
        r[2] = r[2] * inv_w;
    }
    if der_count > 0 {
        let f0 = v[0];
        let wp = -v[1][2];
        v[1][0] = f0[0] * wp + v[1][0];
        v[1][1] = f0[1] * wp + v[1][1];
        if der_count > 1 {
            let f1 = v[1];
            let w2 = v[2][2];
            v[2][0] = (wp + wp) * f1[0] + f0[0] * (-w2) + v[2][0];
            v[2][1] = (wp + wp) * f1[1] + f0[1] * (-w2) + v[2][1];
        }
    }
    v.iter().map(|r| [r[0], r[1]]).collect()
}

fn bezier_eval(cv: &[[f64; 2]], t0: f64, t1: f64, der_count: usize, t: f64) -> Vec<[f64; 2]> {
    let order = cv.len();
    let der_count = der_count.min(order - 1);
    let fwd = t0 == t || (t <= (t0 + t1) * 0.5 && t1 != t);
    let mut pts: Vec<[f64; 3]> = if fwd {
        cv.iter().map(|p| [p[0], p[1], 1.0]).collect()
    } else {
        cv.iter().rev().map(|p| [p[0], p[1], 1.0]).collect()
    };
    let (h, a0, a1) = if fwd {
        let h = t1 - t;
        let d = 1.0 / (t1 - t0);
        (h, h * d, (t - t0) * d)
    } else {
        let h = t0 - t;
        let d = 1.0 / (t1 - t0);
        (h, (t - t0) * d, (t1 - t) * d)
    };
    if a1 != 0.0 {
        for lvl in (1..order).rev() {
            for j in 0..lvl {
                let q = pts[j + 1];
                let p = &mut pts[j];
                p[0] = q[0] * a1 + p[0] * a0;
                p[1] = q[1] * a1 + p[1] * a0;
                p[2] = q[2] * a1 + p[2] * a0;
            }
        }
    }
    if der_count > 0 {
        let mut c = order as f64;
        let inv_h = 1.0 / h;
        let top = order.min(der_count + 1);
        for lvl in (1..top).rev() {
            c -= 1.0;
            let fac = c * inv_h;
            for i in (top - lvl..top).rev() {
                let q = pts[i - 1];
                let p = &mut pts[i];
                p[0] = (p[0] - q[0]) * fac;
                p[1] = (p[1] - q[1]) * fac;
                p[2] = (p[2] - q[2]) * fac;
            }
        }
    }
    let mut v = pts[..=der_count].to_vec();
    quotient_rule(&mut v, der_count)
}

pub(crate) struct OnNurbs<'a> {
    ctrl: &'a [[f64; 2]],
    full_knots: &'a [f64],
    on_knot: &'a [f64],
    order: usize,
}

impl<'a> OnNurbs<'a> {
    pub(crate) fn new(ctrl: &'a [[f64; 2]], full_knots: &'a [f64]) -> Self {
        let on_knot = if full_knots.len() >= 2 {
            &full_knots[1..full_knots.len() - 1]
        } else {
            &[]
        };
        Self {
            ctrl,
            full_knots,
            on_knot,
            order: 4,
        }
    }

    fn span_index(&self, t: f64) -> usize {
        let k = self.on_knot;
        let order = self.order;
        let n = self.ctrl.len();
        let last = n - order;
        if t >= k[n - 2] {
            return last;
        }
        if t < k[order - 1] {
            return 0;
        }
        let mut lo = order - 2;
        let mut hi = n - 1;
        while hi - lo > 1 {
            let mid = (lo + hi) / 2;
            if t < k[mid] {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        let r = lo as isize - (order as isize - 2);
        let r = r.max(0) as usize;
        r.min(last)
    }

    pub(crate) fn evaluate(&self, t: f64, der_count: usize) -> Vec<[f64; 2]> {
        let order = self.order;
        if self.ctrl.len() < order || self.full_knots.len() < self.ctrl.len() + order {
            return Vec::new();
        }
        let si = self.span_index(t);
        let knot = &self.on_knot[si..si + 2 * order - 2];
        let cv = &self.ctrl[si..si + order];
        if knot[order - 2] == knot[0] && knot[2 * order - 3] == knot[order - 1] {
            return bezier_eval(cv, knot[order - 2], knot[order - 1], der_count, t);
        }
        let der_count = der_count.min(order - 1);
        let mut n = basis(order, knot, t);
        if der_count > 0 {
            basis_derivatives(order, knot, der_count, &mut n);
        }
        let mut v = Vec::with_capacity(der_count + 1);
        for j in 0..=der_count {
            let mut vx = 0.0;
            let mut vy = 0.0;
            let mut vw = 0.0;
            for i in 0..order {
                let b = n[j * order + i];
                vx = cv[i][0] * b + vx;
                vy = cv[i][1] * b + vy;
                vw = 1.0 * b + vw;
            }
            v.push([vx, vy, vw]);
        }
        quotient_rule(&mut v, der_count)
    }

    pub(crate) fn ev_tangent(&self, t: f64) -> (bool, [f64; 2], [f64; 2]) {
        let ev = self.evaluate(t, 1);
        let (tx, ty, ok) = unitize(ev[1][0], ev[1][1]);
        (ok, ev[0], [tx, ty])
    }
}

/// Evaluate cubic NURBS position and up to `der_count` derivatives at parameter `t`.
pub fn nurbs_eval(ctrl: &[[f64; 2]], knots: &[f64], t: f64, der_count: usize) -> Vec<[f64; 2]> {
    if ctrl.len() < 4 || knots.len() < ctrl.len() + 4 {
        return Vec::new();
    }
    OnNurbs::new(ctrl, knots).evaluate(t, der_count)
}

#[inline]
fn vec_angle(a: [f64; 2], b: [f64; 2]) -> f64 {
    let dot = a[0] * b[0] + b[1] * a[1];
    let ha = ms_hypot(a[0], a[1]);
    let hb = ms_hypot(b[0], b[1]);
    if ha <= 1e-8 || hb <= 1e-8 {
        return 0.0;
    }
    acos_clamped((dot / ha) / hb)
}

fn sample_span(cur: &OnNurbs<'_>, out: &mut Vec<f64>, u0: f64, u1: f64, angle: f64, tol: f64) {
    let len = u1 - u0;
    if len < 1e-4 {
        return;
    }
    let mut h = len * 0.01;
    if h < 1e-4 {
        h = 1e-4;
    }
    let mut p0 = [0.0; 2];
    let mut t0 = [0.0; 2];
    let mut found0 = false;
    for i in 0..10 {
        let (ok, p, t) = cur.ev_tangent((i as f64) * h + u0);
        if ok {
            p0 = p;
            t0 = t;
            found0 = true;
            break;
        }
    }
    if !found0 {
        return;
    }
    let (_, pm, tm) = cur.ev_tangent((u0 + u1) * 0.5);
    let mut pe = [0.0; 2];
    let mut te = [0.0; 2];
    let mut found_e = false;
    for i in 0..10 {
        let (ok, p, t) = cur.ev_tangent(u1 - (i as f64) * h);
        if ok {
            pe = p;
            te = t;
            found_e = true;
            break;
        }
    }
    if !found_e {
        return;
    }
    let chord = ms_hypot(p0[0] - pm[0], p0[1] - pm[1]) + ms_hypot(pe[0] - pm[0], pe[1] - pm[1]);
    let turn = vec_angle(tm, te) + vec_angle(t0, tm);
    if turn <= 15.0 || chord <= 5.0 * tol {
        let n1 = (turn / angle + 0.5) as i64;
        let n2 = (chord / 0.005) as i64;
        let mut n = n1.min(n2);
        let n3 = (chord / tol + 0.5) as i64;
        n = n.max(n3);
        n = (n + 1).div_euclid(2) * 2;
        if n <= 1 {
            return;
        }
        let nf = n as f64;
        for i in 1..n {
            out.push(((i as f64) * len) / nf + u0);
        }
        return;
    }
    let m = (turn / 15.0 + 0.001) as i64;
    let n = (m + 2).div_euclid(2) * 2;
    let h2 = len / (n as f64);
    for i in 1..=n {
        sample_span(
            cur,
            out,
            u0 + ((i - 1) as f64) * h2,
            (i as f64) * h2 + u0,
            angle,
            tol,
        );
    }
}

/// `FUN_100bfe70`: sample records `[u, x, y, 1/|D1|^2, Tx, Ty, Kx, Ky]` of the analyser curve.
pub fn analyser_samples(
    ctrl: &[[f64; 2]],
    knots: &[f64],
    angle_deg: f64,
    tol: f64,
) -> Vec<[f64; 8]> {
    let nk = knots.len();
    if ctrl.len() < 4 || nk < ctrl.len() + 4 {
        return Vec::new();
    }
    let cur = OnNurbs::new(ctrl, knots);
    let kn = cur.full_knots;
    let ang = 0.017453292519943295 * angle_deg;
    let mut spans: Vec<Vec<f64>> = Vec::new();
    for i in 4..nk - 3 {
        if kn[i] - kn[i - 1] >= 1e-5 {
            let mut us = vec![kn[i - 1]];
            sample_span(&cur, &mut us, kn[i - 1], kn[i], ang, tol);
            us.push(kn[i]);
            spans.push(us);
        } else {
            spans.push(Vec::new());
        }
    }
    let mut recs: Vec<Vec<[f64; 8]>> = Vec::with_capacity(spans.len());
    for us in &spans {
        let mut lst: Vec<[f64; 8]> = Vec::with_capacity(us.len());
        for (k, &u) in us.iter().enumerate() {
            let ev = cur.evaluate(u, 2);
            let (px, py) = (ev[0][0], ev[0][1]);
            let (d1x, d1y) = (ev[1][0], ev[1][1]);
            let (d2x, d2y) = (ev[2][0], ev[2][1]);
            let ln = on_length(d1x, d1y, 0.0);
            let (mut tx, mut ty, kx, ky, f) = if ln == 0.0 {
                (0.0, 0.0, 0.0, 0.0, 0.0)
            } else {
                let r = 1.0 / ln;
                let tx = d1x * r;
                let ty = d1y * r;
                let neg = (-d2x) * tx + (-d2y) * ty;
                let f = 1.0 / (ln * ln);
                let kx = (d2x + tx * neg) * f;
                let ky = (d2y + ty * neg) * f;
                (tx, ty, kx, ky, f)
            };
            if (0.0 - tx).abs() > 1e-8 || (0.0 - ty).abs() > 1e-8 {
                let hh = ms_hypot(tx, ty);
                if (hh - 1.0).abs() > 1e-8 && hh >= 1e-8 {
                    tx /= hh;
                    ty /= hh;
                }
            } else if k < 1 {
                tx = 1.0;
                ty = 0.0;
            } else {
                tx = lst[lst.len() - 1][4];
                ty = lst[lst.len() - 1][5];
            }
            lst.push([u, px, py, f, tx, ty, kx, ky]);
        }
        recs.push(lst);
    }
    let mut out: Vec<[f64; 8]> = Vec::new();
    for lst in &recs {
        if let Some(&first) = lst.first() {
            out.push(first);
            break;
        }
    }
    for lst in &recs {
        for &r in lst.iter().skip(1) {
            let last = *out.last().unwrap();
            if (r[1] - last[1]).abs() > 0.001 || (r[2] - last[2]).abs() > 0.001 {
                out.push(r);
            }
        }
        if let Some(&e) = lst.last() {
            let last = *out.last().unwrap();
            if (last[1] - e[1]).abs() > 0.001 || (last[2] - e[2]).abs() > 0.001 {
                *out.last_mut().unwrap() = e;
            }
        }
    }
    out
}

#[inline]
fn trend(d: f64) -> i32 {
    if d <= 1e-6 {
        if -1e-6 <= d { 0 } else { -1 }
    } else {
        1
    }
}

fn trend_points(recs: &[CurveRec]) -> Vec<usize> {
    let n = recs.len();
    if n < 1 {
        return Vec::new();
    }
    let mut idx = vec![0];
    let mut prev = if n > 1 {
        trend(recs[1].r - recs[0].r)
    } else {
        0
    };
    for k in 1..n.saturating_sub(1) {
        let tr = trend(recs[k + 1].r - recs[k].r);
        if tr != prev {
            idx.push(k);
        }
        prev = tr;
    }
    idx.push(n - 1);
    idx
}

fn prune_points(recs: &[CurveRec], idx: &mut Vec<usize>) {
    let mut k: isize = idx.len() as isize - 3;
    while k >= 2 {
        let ku = k as usize;
        let a = idx[ku - 1];
        let b = idx[ku];
        let c = idx[ku + 1];
        if recs[c].s - recs[b].s < 0.05 && recs[b].s - recs[a].s < 0.05 {
            let r2 = recs[c].r;
            let r3 = recs[a].r;
            let m = if r3 < r2 { r2 } else { r3 };
            if (r3 - r2).abs() < m * 0.1 {
                idx[ku - 1] = idx[ku];
                idx.drain(ku..ku + 2);
                k -= 2;
            }
        }
        k -= 1;
    }
}

fn select_points(recs: &[CurveRec], idx: &[usize], u0: f64, u1: f64, gap: f64) -> Vec<usize> {
    let n = recs.len();
    if n < 2 {
        return Vec::new();
    }
    let mut out = vec![0usize];
    for &cur in idx.iter().skip(1) {
        let mut p = *out.last().unwrap();
        if 0.1 <= recs[cur].s - recs[p].s {
            let mut j = p + 1;
            while j < cur {
                let dot = recs[j - 1].tx * recs[j].tx + recs[j].ty * recs[j - 1].ty;
                if gap < recs[j].s - recs[p].s || dot < 0.85 || 1.00001 < dot {
                    out.push(j);
                    p = j;
                }
                j += 1;
            }
            out.push(cur);
        } else if recs[cur].r < recs[*out.last().unwrap()].r {
            *out.last_mut().unwrap() = cur;
        }
    }
    if *out.last().unwrap() < n - 1 {
        out.push(n - 1);
    }
    let total = recs[n - 1].s;
    let lo = total * u0;
    let hi = total * u1;
    let mut first = 0;
    while first < out.len() && !(lo <= recs[out[first]].s) {
        first += 1;
    }
    let mut last: isize = out.len() as isize - 1;
    while last >= 0 && !(recs[out[last as usize]].s <= hi) {
        last -= 1;
    }
    if last < first as isize {
        return Vec::new();
    }
    out[first..=(last as usize)].to_vec()
}

fn thin_and_floor(nl: &mut [[f64; 3]], curve: bool) {
    let n = nl.len();
    if curve && n > 2 {
        for k in 2..n {
            if nl[k][0] < 0.05 && nl[k - 1][0] < 0.05 {
                if nl[k][0] <= nl[k - 1][0] {
                    nl[k - 1][0] = 0.05;
                } else {
                    nl[k][0] = 0.05;
                }
            }
        }
    }
    for k in (1..n).rev() {
        if nl[k][0] < 0.001 {
            nl[k][0] = 0.001;
        }
    }
}

#[inline]
fn g_ang(r: &CurveRec, d: f64) -> f64 {
    (r.a1 - r.a0) * (d / r.seg_len)
}

impl CurveTable {
    /// Construct the sample table matching `curvetable.CurveTable(ctrl, knots, u0, u1, ref)`.
    pub fn build(ctrl: &[[f64; 2]], knots: &[f64], u0: f64, u1: f64, reference: f64) -> Self {
        let sample_tol = if reference > 0.0 {
            let tol = if 1.0 < reference { 1.0 } else { reference };
            if tol < SAMPLE_TOL { SAMPLE_TOL } else { tol }
        } else {
            SAMPLE_TOL
        };
        let mut recs: Vec<CurveRec> = Vec::new();
        for r in analyser_samples(ctrl, knots, 2.0, sample_tol) {
            if let Some(last) = recs.last() {
                if !((r[1] - last.x).abs() > 1e-4 || (r[2] - last.y).abs() > 1e-4) {
                    continue;
                }
            }
            recs.push(CurveRec {
                u: r[0],
                x: r[1],
                y: r[2],
                s: 0.0,
                inv_d1_sq: r[3],
                tx: r[4],
                ty: r[5],
                kx: r[6],
                ky: r[7],
                r: r_of_k(r[6], r[7]),
                seg_len: 0.0,
                is_arc: false,
                cx: 0.0,
                cy: 0.0,
                arc_r: 0.0,
                a0: 0.0,
                a1: 0.0,
                p0: Point::origin(),
                p1: Point::new(r[1], r[2]),
            });
        }
        for k in 1..recs.len() {
            let p = recs[k - 1];
            let c = &mut recs[k];
            c.p0 = Point::new(p.x, p.y);
            c.p1 = Point::new(c.x, c.y);
            let chord = ms_hypot(p.x - c.x, p.y - c.y);
            let ravg = (p.r + c.r) * 0.5;
            c.is_arc = false;
            if !(500.0 <= ravg || chord > ravg * 0.7853981633974483) {
                let hc = chord * 0.5;
                let dx = c.x - p.x;
                let dy = c.y - p.y;
                let cp = p.ty * dx - dy * p.tx;
                let cc = c.ty * dx - dy * c.tx;
                let direction = if cp > 0.0 {
                    if !(cc > 0.0) { -1 } else { 0 }
                } else if cc > 0.0 {
                    1
                } else {
                    0
                };
                if direction != 0 && !((0.5 * hc) * hc / ravg < 1e-6) {
                    c.is_arc = true;
                    c.arc_r = ravg;
                    let h = (ravg * ravg - hc * hc).sqrt();
                    let sgn = if direction != -1 { 1.0 } else { -1.0 };
                    let q = h / chord;
                    let vx = dx * 0.0 - sgn * dy;
                    let vy = dy * 0.0 + sgn * dx;
                    c.cx = vx * q + (p.x + c.x) * 0.5;
                    c.cy = vy * q + (c.y + p.y) * 0.5;
                    c.a0 = angle_from_x(-c.cx + p.x, -c.cy + p.y);
                    let mut a1 = angle_from_x(-c.cx + c.x, -c.cy + c.y);
                    if direction == -1 {
                        if c.a0 < a1 {
                            a1 -= 6.283185307179586;
                        }
                    } else if a1 < c.a0 {
                        a1 += 6.283185307179586;
                    }
                    c.a1 = a1;
                }
            }
            c.seg_len = if c.is_arc {
                (c.a1 - c.a0).abs() * c.arc_r
            } else {
                chord
            };
        }
        if !recs.is_empty() {
            recs[0].seg_len = 0.0;
            recs[0].s = 0.0;
            recs[0].p0 = Point::new(recs[0].x, recs[0].y);
            recs[0].p1 = recs[0].p0;
        }
        for k in 1..recs.len() {
            recs[k].s = recs[k - 1].s + recs[k].seg_len;
        }
        smooth_radii(&mut recs);
        let total = recs.last().map_or(0.0, |r| r.s);
        let length = (u1 - u0) * total;
        Self {
            ctrl: ctrl.iter().map(|p| Point::new(p[0], p[1])).collect(),
            knots: knots.to_vec(),
            u0,
            u1,
            total,
            length,
            recs,
        }
    }

    pub fn windowed(&self, u0: f64, u1: f64) -> Self {
        let mut c = self.clone();
        c.u0 = u0;
        c.u1 = u1;
        c.length = (u1 - u0) * c.total;
        c
    }

    fn search(&self, target: f64) -> isize {
        let n = self.recs.len();
        if n < 2 {
            return -1;
        }
        let mut lo = 0usize;
        let mut hi = n - 1;
        while lo + 1 < hi {
            let mid = (lo + hi) / 2;
            if target < self.recs[mid].s {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        hi as isize
    }

    pub fn radius_at(&self, u: f64) -> f64 {
        let k = self.search(self.total * u);
        if k < 1 {
            return 99_999.0;
        }
        let ku = k as usize;
        let r1 = &self.recs[ku];
        let r0 = &self.recs[ku - 1];
        let d2 = r1.s - r0.s;
        let d3 = r1.s - self.total * u;
        (r_of_k(r1.kx, r1.ky) * d3 + (d2 - d3) * r_of_k(r0.kx, r0.ky)) / d2
    }

    pub fn is_straight(&self) -> bool {
        if self.ctrl.is_empty() {
            return false;
        }
        let a = self.ctrl[0];
        let b = *self.ctrl.last().unwrap();
        let len = py_vector_norm(b.x - a.x, b.y - a.y);
        if len <= 0.0 {
            return false;
        }
        let ux = (b.x - a.x) / len;
        let uy = (b.y - a.y) / len;
        self.ctrl
            .iter()
            .all(|q| (ux * (q.y - a.y) - uy * (q.x - a.x)).abs() <= 1e-12)
    }

    /// Evaluate curvature nodes `[R, s, factor]` matching `CurveTable.nodes()`.
    pub fn nodes_full(&self) -> Vec<[f64; 3]> {
        if self.is_straight() || self.recs.is_empty() {
            let len = self.length;
            return vec![
                [R_LINE, 0.0, 1.0],
                [R_LINE, len * 0.5, 1.0],
                [R_LINE, len, 1.0],
            ];
        }
        let recs = &self.recs;
        let mut idx = trend_points(recs);
        prune_points(recs, &mut idx);
        let sel = select_points(recs, &idx, self.u0, self.u1, 3.0);
        let mut out = vec![[self.radius_at(self.u0), 0.0, 1.0]];
        let off = self.total * self.u0;
        for k in sel {
            let s = recs[k].s - off;
            let r = recs[k].r;
            let last = out.last_mut().unwrap();
            if s - last[1] <= 0.001 {
                if last[0] > r {
                    last[0] = r;
                }
            } else {
                out.push([r, s, 1.0]);
            }
        }
        let r_end = self.radius_at(self.u1);
        let s_end = self.total * self.u1 - off;
        if out.len() < 2 || 0.05 < s_end - out.last().unwrap()[1] {
            out.push([r_end, s_end, 1.0]);
        } else {
            let last = out.last_mut().unwrap();
            last[1] = s_end;
            if r_end < last[0] {
                last[0] = r_end;
            }
        }
        thin_and_floor(&mut out, true);
        out
    }

    /// Evaluate curvature nodes `(s, radius)` for `ContourSmoother`.
    pub fn nodes(&self) -> Vec<[f64; 2]> {
        self.nodes_full()
            .into_iter()
            .map(|n| [n[1], n[0]])
            .collect()
    }

    /// XY at table fraction `t` (`FUN_100f8180`).
    pub fn point_at_fraction(&self, t: f64) -> [f64; 2] {
        let recs = &self.recs;
        let n = recs.len();
        if n < 2 {
            return recs.first().map_or([0.0, 0.0], |r| [r.x, r.y]);
        }
        let target = t * self.total;
        let mut k = 1;
        while k < n && !(target <= recs[k].s) {
            k += 1;
        }
        if k >= n {
            k = n - 1;
        }
        let r = &recs[k];
        let p = &recs[k - 1];
        let d = r.s - self.total * t;
        let f = d / r.seg_len;
        if !r.is_arc {
            [(p.x - r.x) * f + r.x, (p.y - r.y) * f + r.y]
        } else {
            let ang = r.a1 - (r.a1 - r.a0) * f;
            [
                libm_cos(ang) * r.arc_r + r.cx,
                libm_sin(ang) * r.arc_r + r.cy,
            ]
        }
    }

    /// Evaluate position `(x, y)` at arc length `s` (`FUN_100f8b60`).
    pub fn point(&self, s: f64) -> [f64; 2] {
        let mut t = if self.length > 0.0 {
            s / self.length
        } else {
            0.0
        };
        if ((self.u1 - self.u0) - 1.0).abs() >= 1e-8 {
            t = t * (self.u1 - self.u0) + self.u0;
        }
        self.point_at_fraction(t)
    }

    /// `FUN_100f5ac0`: XY at fraction `f` of the piece window.
    pub fn point_f(&self, f: f64) -> [f64; 2] {
        let t = (self.u1 - self.u0) * f + self.u0;
        let k = self.search(self.total * t);
        if k < 1 {
            return self.ctrl.first().map_or([0.0, 0.0], |p| [p.x, p.y]);
        }
        let ku = k as usize;
        let r = &self.recs[ku];
        let p = &self.recs[ku - 1];
        let d = r.s - self.total * t;
        if !r.is_arc {
            let g = d / r.seg_len;
            [r.x - (r.x + -p.x) * g, r.y - (-p.y + r.y) * g]
        } else {
            let ang = r.a1 - g_ang(r, d);
            [
                libm_cos(ang) * r.arc_r + r.cx,
                libm_sin(ang) * r.arc_r + r.cy,
            ]
        }
    }

    /// `FUN_100f5890`: unit tangent at fraction `f` of the piece window.
    pub fn tangent_f(&self, f: f64) -> [f64; 2] {
        let recs = &self.recs;
        if recs.len() < 2 {
            return [1.0, 0.0];
        }
        let t = (self.u1 - self.u0) * f + self.u0;
        let k = self.search(self.total * t).max(1) as usize;
        let r = &recs[k];
        if !r.is_arc {
            let inv = 1.0 / r.seg_len;
            return [(r.x - recs[k - 1].x) * inv, (r.y - recs[k - 1].y) * inv];
        }
        let ff = (r.s - self.total * t) / r.seg_len;
        if ff < 0.2 {
            return [r.tx, r.ty];
        }
        if ff > 0.8 {
            return [recs[k - 1].tx, recs[k - 1].ty];
        }
        let dd = r.a1 - r.a0;
        let sg = if dd >= 0.0 { 1.0 } else { -1.0 };
        let ang = r.a1 - dd * ff;
        [-libm_sin(ang) * sg, sg * libm_cos(ang)]
    }
}

fn smooth_radii(recs: &mut [CurveRec]) {
    let n = recs.len();
    let mut avg = Vec::with_capacity(n);
    for i in 0..n {
        let mut tot = recs[i].r;
        let mut cnt = 1usize;
        let mut dist = 0.0;
        let mut j: isize = i as isize - 1;
        while j >= 0 {
            if 2.0 <= dist || j < i as isize - 2 {
                break;
            }
            let ju = j as usize;
            dist = dist + recs[ju + 1].seg_len;
            tot = recs[ju].r + tot;
            cnt += 1;
            j -= 1;
        }
        dist = 0.0;
        let mut jf = i + 1;
        while jf < n {
            if 2.0 <= dist || i + 2 < jf {
                break;
            }
            dist = dist + recs[jf].seg_len;
            tot = recs[jf].r + tot;
            cnt += 1;
            jf += 1;
        }
        avg.push(tot / (cnt as f64));
    }
    for i in 0..n {
        if 0.01 <= recs[i].r / avg[i] {
            recs[i].r = recs[i].r - (recs[i].r - avg[i]) * 0.75;
        }
    }
}
