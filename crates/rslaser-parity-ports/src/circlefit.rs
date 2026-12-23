//! `CircleFitDLL` polyline-to-lines-and-arcs fitter (`CCircleFit::mainFit`).
//!
//! Ported statement-by-statement from `rebuild/rslaser/parity_ports/circlefit/fit.py`.

use crate::cpython_math::py_vector_norm;
use crate::curvetable::{libm_cos, libm_sin};
use rslaser_model::{Arc, Line, Point, Segment};
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;

pub const ERR_CIRCLEFIT: f64 = 0.02;
pub const ANG_CIRCLEFIT: f64 = PI / 10.0;
pub const RMAX_CIRCLEFIT: f64 = 5000.0;
pub const RADIUS_RATIO: f64 = 50.0;
pub const DUP_EPS: f64 = 1e-6;
const TWO_PI: f64 = 2.0 * PI;
const HALF_PI: f64 = PI / 2.0;

/// Tunable tolerances for [`fit_arcs`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CircleFitOptions {
    pub tol: f64,
    pub min_arc_points: usize,
    pub closed: bool,
}

impl Default for CircleFitOptions {
    fn default() -> Self {
        Self {
            tol: ERR_CIRCLEFIT,
            min_arc_points: 4,
            closed: false,
        }
    }
}

/// Full `CircleFitDLL` parameter block.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FitParams {
    pub err: f64,
    pub ang: f64,
    pub rmax: f64,
    pub ratio: f64,
}

impl Default for FitParams {
    fn default() -> Self {
        Self {
            err: ERR_CIRCLEFIT,
            ang: ANG_CIRCLEFIT,
            rmax: RMAX_CIRCLEFIT,
            ratio: RADIUS_RATIO,
        }
    }
}

#[inline]
fn with_start(s: Segment, p: Point) -> Segment {
    match s {
        Segment::Line(l) => Segment::Line(Line::new(p, l.end)),
        Segment::Arc(a) => Segment::Arc(Arc::new(p, a.end, a.center, a.ccw)),
    }
}

#[inline]
fn ang(x1: f64, y1: f64, x2: f64, y2: f64) -> f64 {
    (y2 - y1).atan2(x2 - x1)
}

#[inline]
fn unwrap_pair(mut a1: f64, mut a2: f64) -> (f64, f64) {
    if a1 > HALF_PI && a2 < -HALF_PI {
        a2 += TWO_PI;
    } else if a2 > HALF_PI && a1 < -HALF_PI {
        a1 += TWO_PI;
    }
    (a1, a2)
}

#[inline]
fn dist_p(a: [f64; 2], b: [f64; 2]) -> f64 {
    py_vector_norm(a[0] - b[0], a[1] - b[1])
}

struct Pts {
    x: Vec<f64>,
    y: Vec<f64>,
    t: Vec<f64>,
}

impl Pts {
    fn new(x: Vec<f64>, y: Vec<f64>) -> Self {
        let n = x.len();
        Self {
            x,
            y,
            t: vec![0.0; n],
        }
    }

    fn reversed_copy(&self, a: usize, b: usize) -> Self {
        let xs: Vec<f64> = self.x[a..=b].iter().rev().copied().collect();
        let ys: Vec<f64> = self.y[a..=b].iter().rev().copied().collect();
        let mut r = Self::new(xs, ys);
        r.tangents(0, b - a);
        r
    }

    fn chord(&self, i: usize, j: usize) -> f64 {
        ang(self.x[i], self.y[i], self.x[j], self.y[j])
    }

    fn tangents(&mut self, a: usize, b: usize) {
        if b <= a {
            return;
        }
        let mut ln = vec![0.0; b - a];
        for k in a..b {
            let dx = self.x[k + 1] - self.x[k];
            let dy = self.y[k + 1] - self.y[k];
            ln[k - a] = (dx * dx + dy * dy).sqrt();
        }
        for k in (a + 1)..b {
            let lk = ln[k - a];
            let lprev = ln[k - 1 - a];
            let tx_cur = if lk > 0.0 {
                (self.x[k + 1] - self.x[k]) / lk
            } else {
                0.0
            };
            let ty_cur = if lk > 0.0 {
                (self.y[k + 1] - self.y[k]) / lk
            } else {
                0.0
            };
            let tx_prev = if lprev > 0.0 {
                (self.x[k] - self.x[k - 1]) / lprev
            } else {
                0.0
            };
            let ty_prev = if lprev > 0.0 {
                (self.y[k] - self.y[k - 1]) / lprev
            } else {
                0.0
            };
            let sx = tx_cur + tx_prev;
            let sy = ty_cur + ty_prev;
            self.t[k] = sy.atan2(sx);
        }
        for (k, mut v) in [
            (a, 2.0 * self.chord(a, a + 1) - self.t[a + 1]),
            (b, 2.0 * self.chord(b - 1, b) - self.t[b - 1]),
        ] {
            while v > PI {
                v -= TWO_PI;
            }
            while v < -PI {
                v += TWO_PI;
            }
            self.t[k] = v;
        }
    }

    fn dev(&self, i: usize, j: usize) -> f64 {
        if j >= self.x.len() {
            return f64::INFINITY;
        }
        let mut m = 0.0;
        let a = ang(self.x[i], self.y[i], self.x[j], self.y[j]);
        for k in (i + 1)..j {
            let dy = self.y[i] - self.y[k];
            let dx = self.x[i] - self.x[k];
            let d = (dy * dy + dx * dx).sqrt()
                * libm_sin((ang(self.x[i], self.y[i], self.x[k], self.y[k]) - a).abs()).abs();
            if d > m {
                m = d;
            }
        }
        m
    }

    fn corner(&self, k: usize, ang_tol: f64) -> bool {
        let a = self.t[k - 1];
        let b = self.t[k];
        if b > HALF_PI && a < -HALF_PI {
            return (a + TWO_PI) - b > ang_tol;
        }
        if a > HALF_PI && b < -HALF_PI {
            return (b + TWO_PI) - a > ang_tol;
        }
        (b - a).abs() > ang_tol
    }

    fn turn(&self, k: usize) -> f64 {
        let (a1, a2) = unwrap_pair(self.chord(k - 1, k), self.chord(k, k + 1));
        (a1 - a2).abs()
    }
}

fn circle_test(p: &Pts, a: usize, b: usize, fp: &FitParams) -> Option<(f64, f64, f64)> {
    let n = (b - a + 1) as f64;
    if b - a + 1 <= 2 {
        return None;
    }
    for k in (a + 1)..b {
        if p.corner(k, fp.ang) {
            return None;
        }
    }
    let (mut sx, mut sy, mut sxx, mut syy, mut sxy) = (0.0, 0.0, 0.0, 0.0, 0.0);
    let (mut sxxx, mut syyy, mut sxyy, mut sxxy) = (0.0, 0.0, 0.0, 0.0);
    for k in a..=b {
        let x = p.x[k];
        let y = p.y[k];
        sx += x;
        sy += y;
        let xx = x * x;
        let yy = y * y;
        sxx += xx;
        syy += yy;
        sxxx += xx * x;
        syyy += yy * y;
        sxy += y * x;
        sxyy += yy * x;
        sxxy += y * x * x;
    }
    let ca = n * sxx - sx * sx;
    let cb = n * sxy - sy * sx;
    let cc = n * syy - sy * sy;
    let d1 = (sxyy + sxxx) * n - (syy + sxx) * sx;
    let e1 = (sxxy + syyy) * n - (syy + sxx) * sy;
    let den = cc * ca - cb * cb;
    if den == 0.0 {
        return None;
    }
    let d = (e1 * cb - cc * d1) / den;
    let e = (e1 * ca - d1 * cb) / -den;
    let cx = d * -0.5;
    let cy = e * -0.5;
    let rr = (d * d + e * e) + 4.0 * ((d * sx + e * sy + syy + sxx) / n);
    if rr < 0.0 {
        return None;
    }
    let r = rr.sqrt() * 0.5;
    let mut m = 0.0_f64;
    for k in a..=b {
        m = m.max((py_vector_norm(p.x[k] - cx, p.y[k] - cy) - r).abs());
    }
    for k in a..b {
        let mx = (p.x[k] + p.x[k + 1]) * 0.5;
        let my = (p.y[k] + p.y[k + 1]) * 0.5;
        m = m.max((py_vector_norm(mx - cx, my - cy) - r).abs());
    }
    let end_d2 = (p.y[a] - p.y[b]).powi(2) + (p.x[a] - p.x[b]).powi(2);
    if m < fp.err && fp.err * 0.1 > end_d2 {
        Some((cx, cy, r))
    } else {
        None
    }
}

#[derive(Clone, Copy)]
struct Biarc {
    c1: [f64; 2],
    r1: f64,
    pm: [f64; 2],
    c2: [f64; 2],
    r2: f64,
}

fn biarc_dll(p: &Pts, i: usize, k: usize) -> Biarc {
    let ax = p.x[i];
    let ay = p.y[i];
    let ta = p.t[i];
    let bx = p.x[k];
    let by = p.y[k];
    let tb = p.t[k];
    let d = ((by - ay).powi(2) + (bx - ax).powi(2)).sqrt();
    let th = ang(ax, ay, bx, by);
    let al = if ta <= HALF_PI || th >= -HALF_PI {
        th - ta
    } else {
        th - ta + TWO_PI
    };
    let be = if th <= HALF_PI || tb >= -HALF_PI {
        tb - th
    } else {
        tb - th + TWO_PI
    };
    let mut s_ab = libm_sin((be + al) * 0.5);
    let mut s_a = libm_sin(al * 0.5);
    let s_b = libm_sin(be * 0.5);
    if s_ab.abs() < 1e-6 {
        s_ab = if s_ab >= 0.0 { 1e-6 } else { -1e-6 };
    }
    if s_a.abs() < 1e-6 {
        s_a = if s_a >= 0.0 { 1e-6 } else { -1e-6 };
    }
    let s_b_den = if s_b.abs() >= 1e-6 { s_b } else { 1e-6 };
    let r1 = (libm_sin(be * 0.5) * d / (s_a * s_ab + s_a * s_ab)).abs();
    let r2 = (libm_sin(al * 0.5) * d / (s_b_den * s_ab + s_b_den * s_ab)).abs();
    let s0 = libm_sin(ta);
    let c0 = libm_cos(ta);
    let s1 = libm_sin(al + ta);
    let c1_ = libm_cos(al + ta);
    let pm = [(-s0 - -s1) * r1 + ax, (c0 - c1_) * r1 + ay];
    let c1 = [-s0 * r1 + ax, c0 * r1 + ay];
    let c2 = [-s1 * r2 + pm[0], c1_ * r2 + pm[1]];
    Biarc { c1, r1, pm, c2, r2 }
}

fn arc_err(p: &Pts, ba: &Biarc, i: usize, k: usize, points: bool, err: f64) -> bool {
    let a0 = ang(ba.c1[0], ba.c1[1], p.x[i], p.y[i]);
    let mut am = ang(ba.c1[0], ba.c1[1], ba.pm[0], ba.pm[1]);
    if am < a0 {
        am += TWO_PI;
    }
    let check = |qx: f64, qy: f64| -> bool {
        let mut a = ang(ba.c1[0], ba.c1[1], qx, qy);
        if a < a0 {
            a += TWO_PI;
        }
        let e = if am <= a {
            (py_vector_norm(qx - ba.c2[0], qy - ba.c2[1]) - ba.r2).abs()
        } else {
            (py_vector_norm(qx - ba.c1[0], qy - ba.c1[1]) - ba.r1).abs()
        };
        e <= err
    };
    if points {
        for m in (i + 1)..k {
            if !check(p.x[m], p.y[m]) {
                return false;
            }
        }
    } else {
        for m in i..k {
            let mx = (p.x[m] + p.x[m + 1]) * 0.5;
            let my = (p.y[m] + p.y[m + 1]) * 0.5;
            if !check(mx, my) {
                return false;
            }
        }
    }
    true
}

enum RawFit {
    Line(usize, usize),
    Arc(usize, usize, Biarc),
}

fn fit_ccw(p: &Pts, i0: usize, j0: usize, fp: &FitParams, out: &mut Vec<RawFit>) {
    let err = fp.err;
    let mut stack = vec![(i0, j0)];
    while let Some((i, j)) = stack.pop() {
        let mut k = i + 1;
        if k <= j {
            if p.dev(i, j) < err {
                out.push(RawFit::Line(i, j));
                continue;
            }
            while k <= j {
                let ba = biarc_dll(p, i, k);
                if !arc_err(p, &ba, i, k, true, err) {
                    break;
                }
                k += 1;
            }
        }
        k -= 1;
        if k > i + 3 {
            let mut found_ba = None;
            loop {
                let ba = biarc_dll(p, i, k);
                if arc_err(p, &ba, i, k, false, err)
                    && ba.r1 <= fp.rmax
                    && ba.r2 <= fp.rmax
                    && ba.r2 <= ba.r1 * fp.ratio
                    && ba.r1 <= ba.r2 * fp.ratio
                    && dist_p(ba.c1, ba.c2) - (ba.r2 - ba.r1).abs() <= err
                {
                    found_ba = Some(ba);
                    break;
                }
                k -= 1;
                if !(k > i + 3) {
                    break;
                }
            }
            if k > i + 3
                && let Some(ba) = found_ba
            {
                out.push(RawFit::Arc(i, k, ba));
                if k > i && k < j {
                    stack.push((k, j));
                }
                continue;
            }
        }
        k = i + 1;
        if k <= j && p.dev(i, k) < err {
            while p.dev(i, k) < err {
                k += 1;
                if j < k || p.corner(k, fp.ang) {
                    break;
                }
            }
            if j < k || p.dev(i, k) > err || p.turn(k - 1) > fp.ang {
                k -= 1;
            }
            if k <= j {
                out.push(RawFit::Line(i, k));
            }
        }
        if k > i && k < j {
            stack.push((k, j));
        }
    }
}

enum Rec {
    Line([f64; 2], [f64; 2]),
    Circle([f64; 2], f64),
    Arc {
        pa: [f64; 2],
        pb: [f64; 2],
        ba: Biarc,
        run: Vec<[f64; 2]>,
        rev: bool,
    },
}

fn emit_recs(recs: Vec<RawFit>, pts: &Pts, rev: bool) -> Vec<Rec> {
    let mut res = Vec::with_capacity(recs.len());
    for r in recs {
        match r {
            RawFit::Line(a, b) => {
                let pa = [pts.x[a], pts.y[a]];
                let pb = [pts.x[b], pts.y[b]];
                if rev {
                    res.push(Rec::Line(pb, pa));
                } else {
                    res.push(Rec::Line(pa, pb));
                }
            }
            RawFit::Arc(a, b, ba) => {
                let pa = [pts.x[a], pts.y[a]];
                let pb = [pts.x[b], pts.y[b]];
                let run: Vec<[f64; 2]> = (a..=b).map(|m| [pts.x[m], pts.y[m]]).collect();
                res.push(Rec::Arc {
                    pa,
                    pb,
                    ba,
                    run,
                    rev,
                });
            }
        }
    }
    if rev {
        res.reverse();
    }
    res
}

fn mainfit(p: &mut Pts, first: usize, last: usize, fp: &FitParams) -> Vec<Rec> {
    if last - first < 2 {
        return (first..last)
            .map(|k| Rec::Line([p.x[k], p.y[k]], [p.x[k + 1], p.y[k + 1]]))
            .collect();
    }
    p.tangents(first, last);
    if let Some((cx, cy, r)) = circle_test(p, first, last, fp) {
        return vec![Rec::Circle([cx, cy], r)];
    }
    let mut out = Vec::new();
    let ang_tol = fp.ang;
    let mut p2 = first;
    let p3 = last;
    while p2 < p3 {
        let prev_p2 = p2;
        let mut fitted = false;
        let mut k5 = p2 + 1;
        // A: decreasing tangents (CW) fitted on reversed copy
        if p.t[k5] < p.t[k5 - 1] || (p.t[k5 - 1] < -HALF_PI && p.t[k5] > HALF_PI) {
            let mut k = k5;
            let mut k4;
            loop {
                k4 = k;
                if p.t[k4 - 1] <= p.t[k4] && (p.t[k4 - 1] >= -HALF_PI || p.t[k4] <= HALF_PI) {
                    break;
                }
                if p3 < k4 + 1 {
                    k4 = p3;
                    break;
                }
                if p.turn(k4) > ang_tol {
                    break;
                }
                k = k4 + 1;
            }
            if k4 < p3 {
                p.t[k4] = 2.0 * p.chord(k4, k4 + 1) - p.t[k4 + 1];
            }
            if k4 > p2 + 3 {
                let rp = p.reversed_copy(p2, k4);
                let mut recs = Vec::new();
                fit_ccw(&rp, 0, k4 - p2, fp, &mut recs);
                out.extend(emit_recs(recs, &rp, true));
                fitted = true;
                p2 = k4;
            }
            k5 = p2 + 1;
        }
        // B: increasing tangents (CCW)
        if k5 <= p3 && (p.t[k5 - 1] < p.t[k5] || (p.t[k5] < -HALF_PI && p.t[k5 - 1] > HALF_PI)) {
            let mut k = k5;
            let mut k9;
            let mut at_end = false;
            loop {
                k9 = k;
                if p.t[k9] <= p.t[k9 - 1] && (p.t[k9] >= -HALF_PI || p.t[k9 - 1] <= HALF_PI) {
                    break;
                }
                if p3 < k9 + 1 {
                    k9 = p3;
                    at_end = true;
                    break;
                }
                if p.turn(k9) > ang_tol {
                    break;
                }
                k = k9 + 1;
            }
            if !at_end && k9 < p3 {
                p.t[k9] = 2.0 * p.chord(k9 - 1, k9) - p.t[k9 - 1];
            }
            if k9 > p2 + 3 {
                let mut recs = Vec::new();
                fit_ccw(p, p2, k9, fp, &mut recs);
                out.extend(emit_recs(recs, p, false));
                fitted = true;
                p2 = k9;
            }
            if k9 < p3 {
                p.t[k9] = 2.0 * p.chord(k9, k9 + 1) - p.t[k9 + 1];
            }
            k5 = p2 + 1;
        }
        // C: straight line run
        if !fitted && k5 <= p3 && p.dev(p2, k5) < fp.err {
            let mut k4;
            loop {
                k4 = k5;
                k5 = k4 + 1;
                if p3 < k5 {
                    k4 = p3;
                    break;
                }
                if !(p.dev(p2, k5) <= fp.err && p.turn(k4) <= ang_tol) {
                    break;
                }
            }
            if p3 < k4 {
                k4 = p3;
            }
            out.push(Rec::Line([p.x[p2], p.y[p2]], [p.x[k4], p.y[k4]]));
            p2 = k4;
            if k4 < p3 {
                p.t[k4] = 2.0 * p.chord(k4, k4 + 1) - p.t[k4 + 1];
            }
        }
        if p2 == prev_p2 {
            // Degenerate zero-tolerance / NaN guard: advance by one segment.
            out.push(Rec::Line([p.x[p2], p.y[p2]], [p.x[p2 + 1], p.y[p2 + 1]]));
            p2 += 1;
        }
    }
    out
}

fn oriented_arc(p0: [f64; 2], p1: [f64; 2], c: [f64; 2], run: &[[f64; 2]]) -> Arc {
    let mut best: Option<(f64, Arc)> = None;
    for ccw in [true, false] {
        let a = Arc::new(
            Point::new(p0[0], p0[1]),
            Point::new(p1[0], p1[1]),
            Point::new(c[0], c[1]),
            ccw,
        );
        let m = a.point_at(0.5);
        let d = run
            .iter()
            .map(|q| (q[0] - m.x).powi(2) + (q[1] - m.y).powi(2))
            .fold(f64::INFINITY, f64::min);
        if best.is_none_or(|(bd, _)| d < bd) {
            best = Some((d, a));
        }
    }
    best.unwrap().1
}

/// Fit lines and circular arcs to an ordered polyline with explicit [`FitParams`].
pub fn fit_arcs_with_params(points: &[Point], fp: &FitParams, closed: bool) -> Vec<Segment> {
    let mut pts: Vec<[f64; 2]> = Vec::with_capacity(points.len() + 1);
    for p in points {
        if pts.is_empty()
            || (p.x - pts.last().unwrap()[0]).abs() >= DUP_EPS
            || (p.y - pts.last().unwrap()[1]).abs() >= DUP_EPS
        {
            pts.push([p.x, p.y]);
        }
    }
    if closed && pts.len() > 1 && dist_p(pts[0], *pts.last().unwrap()) > DUP_EPS {
        pts.push(pts[0]);
    }
    if pts.len() < 2 {
        return Vec::new();
    }
    let mut p = Pts::new(
        pts.iter().map(|q| q[0]).collect(),
        pts.iter().map(|q| q[1]).collect(),
    );
    let recs = mainfit(&mut p, 0, pts.len() - 1, fp);
    if recs.len() == 1 {
        if let Rec::Circle([cx, cy], r) = recs[0] {
            let mut area = 0.0;
            for k in 0..pts.len() - 1 {
                area += pts[k][0] * pts[k + 1][1] - pts[k + 1][0] * pts[k][1];
            }
            let d0 = dist_p(pts[0], [cx, cy]);
            let d0 = if d0 == 0.0 { 1.0 } else { d0 };
            let p0 = Point::new(
                cx + r * (pts[0][0] - cx) / d0,
                cy + r * (pts[0][1] - cy) / d0,
            );
            return vec![Segment::Arc(Arc::new(
                p0,
                p0,
                Point::new(cx, cy),
                area > 0.0,
            ))];
        }
    }
    let mut out = Vec::new();
    for rec in recs {
        match rec {
            Rec::Line(a, b) => {
                if dist_p(a, b) > 0.0 {
                    out.push(Segment::Line(Line::new(
                        Point::new(a[0], a[1]),
                        Point::new(b[0], b[1]),
                    )));
                }
            }
            Rec::Circle([cx, cy], r) => {
                let p0 = Point::new(cx + r, cy);
                out.push(Segment::Arc(Arc::new(p0, p0, Point::new(cx, cy), true)));
            }
            Rec::Arc {
                pa,
                pb,
                ba,
                run,
                rev,
            } => {
                let a1 = oriented_arc(pa, ba.pm, ba.c1, &run);
                let a2 = oriented_arc(ba.pm, pb, ba.c2, &run);
                let segs = if rev {
                    [a2.reversed(), a1.reversed()]
                } else {
                    [a1, a2]
                };
                for s in segs {
                    if py_vector_norm(s.end.x - s.start.x, s.end.y - s.start.y) > 0.0 {
                        out.push(Segment::Arc(s));
                    }
                }
            }
        }
    }
    for k in 1..out.len() {
        let prev_end = out[k - 1].end();
        out[k] = with_start(out[k], prev_end);
    }
    out
}

/// Fit lines and circular arcs to an ordered polyline (`CCircleFit::mainFit` defaults).
pub fn fit_arcs(points: &[Point], closed: bool) -> Vec<Segment> {
    fit_arcs_with_params(points, &FitParams::default(), closed)
}
