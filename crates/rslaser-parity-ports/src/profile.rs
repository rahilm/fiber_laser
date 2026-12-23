//! 1-D motion profiles ported from `MotionCtrl.dll` / `CADModule.dll` v1.3.23.
//!
//! Ported operation-for-operation from `rebuild/rslaser/parity_ports/cadmodule/profile.py`.

use serde::{Deserialize, Serialize};

/// Seven-phase S-curve (or degenerate trapezoid/accel) profile record (`double[20]`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ScurveProfile {
    pub l: f64,
    pub vs: f64,
    pub vmax: f64,
    pub ve: f64,
    pub a: f64,
    pub j: f64,
    pub t: [f64; 7],
    pub s: [f64; 7],
    pub feasible: bool,
    pub b: f64,
    pub accel_a: f64,
}

#[inline]
fn x87_sqrt(x: f64) -> f64 {
    if x.is_nan() || x < 0.0 {
        f64::NAN
    } else {
        x.sqrt()
    }
}

/// Distance required to ramp from `v0` to `v1` with max acceleration `a` and jerk `j`.
pub fn accel_distance(v0: f64, v1: f64, a: f64, j: f64) -> f64 {
    let s = v0 + v1;
    let dv = v1 - v0;
    if dv < 0.0 {
        return 0.0;
    }
    if dv < (a * a) / j {
        x87_sqrt(dv / j) * s
    } else {
        s * (dv / a + a / j) * 0.5
    }
}

#[inline]
fn f_sat_lo(vlo: f64, vhi: f64, a: f64, j: f64, l: f64, x: f64) -> f64 {
    ((a / j + (x - vlo) / a) * (vlo + x) * 0.5 + x87_sqrt((x - vhi) / j) * (vhi + x)) - l
}

#[inline]
fn f_jerk(vlo: f64, vhi: f64, _a: f64, j: f64, l: f64, x: f64) -> f64 {
    ((vhi + x) * x87_sqrt((x - vhi) / j) + x87_sqrt((x - vlo) / j) * (vlo + x)) - l
}

fn bisect<F: Fn(f64) -> f64>(func: F, lo: f64, hi: f64, tol: f64) -> f64 {
    let flo = func(lo);
    let fhi = func(hi);
    if flo.abs() < tol {
        return lo;
    }
    if !(fhi.abs() >= tol) {
        return hi;
    }
    if !(fhi * flo <= 0.0) {
        return if flo.abs() < fhi.abs() { lo } else { hi };
    }
    let (mut neg, mut pos) = if fhi < flo { (hi, lo) } else { (lo, hi) };
    let mut total = neg + pos;
    let mut mid = total * 0.5;
    for _ in 0..2000 {
        mid = total * 0.5;
        let fm = func(mid);
        if fm <= tol && -tol <= fm {
            return mid;
        }
        if fm <= 0.0 {
            total = mid + pos;
            neg = mid;
        } else {
            total = neg + mid;
            pos = mid;
        }
    }
    mid
}

fn fill_distances(p: &mut ScurveProfile, vlo: f64, vhi: f64, swapped: bool) {
    let j = p.j;
    let a = p.a;
    let vm = p.vmax;
    let mut t = p.t;
    let mut s = [0.0; 7];
    s[0] = t[0] * vlo + (j * t[0] * t[0] * t[0]) / 6.0;
    s[1] = t[1] * a * t[1] * 0.5 + (j * t[0] * t[0] * 0.5 + vlo) * t[1];
    s[2] = vm * t[2] - (j * t[2] * t[2] * t[2]) / 6.0;
    s[4] = vm * t[4] - (j * t[4] * t[4] * t[4]) / 6.0;
    s[5] = (vm - t[4] * j * t[4] * 0.5) * t[5] - a * t[5] * t[5] * 0.5;
    s[6] = t[6] * vhi + (j * t[6] * t[6] * t[6]) / 6.0;
    s[3] = (((((p.l - s[0]) - s[1]) - s[2]) - s[4]) - s[5]) - s[6];
    t[3] = s[3] / vm;
    if swapped {
        p.t = [t[6], t[5], t[4], t[3], t[2], t[1], t[0]];
        p.s = [s[6], s[5], s[4], s[3], s[2], s[1], s[0]];
    } else {
        p.t = t;
        p.s = s;
    }
}

/// In-place `scurve_solve` (`FUN_1000eeb0` / `CAD FUN_101064b0`).
pub fn scurve_solve(p: &mut ScurveProfile) -> bool {
    let vs = p.vs;
    let ve = p.ve;
    let (vlo, vhi, swapped) = if vs <= ve {
        (vs, ve, false)
    } else {
        (ve, vs, true)
    };
    if p.vmax < vhi {
        p.vmax = vhi;
    }
    let a = p.a;
    let j = p.j;
    let l = p.l;
    let aa = a * a;
    let mut feasible = true;
    let mut t = [0.0; 7];
    let d_hi = accel_distance(vhi, p.vmax, a, j);
    let d_lo = accel_distance(vlo, p.vmax, a, j);
    if d_lo + d_hi < l {
        let vm = p.vmax;
        if aa / j <= vm - vlo {
            t[0] = a / j;
            t[2] = t[0];
            t[1] = ((vm - vlo) - j * t[0] * t[0]) / a;
        } else {
            t[0] = x87_sqrt((vm - vlo) / j);
            t[2] = t[0];
        }
        if aa / j <= vm - vhi {
            t[4] = a / j;
            t[6] = t[4];
            t[5] = ((vm - vhi) - j * t[4] * t[4]) / a;
        } else {
            t[4] = x87_sqrt((vm - vhi) / j);
            t[6] = t[4];
        }
        p.t = t;
        fill_distances(p, vlo, vhi, swapped);
        p.feasible = true;
        return true;
    }
    let v3 = aa / j + vhi;
    if l <= ((v3 + vhi) * a) / j + accel_distance(vlo, v3, a, j) {
        if accel_distance(vlo, vhi, a, j) <= l {
            let v2 = (a * a) / j + vlo;
            let v4 = if vhi < v2 { v2 } else { vhi };
            let mut tol = p.vmax / 1000.0;
            if 0.001 < tol {
                tol = 0.001;
            }
            if accel_distance(vhi, v4, a, j) + accel_distance(vlo, v4, a, j) <= l {
                p.vmax = bisect(|x| f_sat_lo(vlo, vhi, a, j, l, x), v4, v3, tol);
                t[0] = a / j;
                t[2] = t[0];
                t[1] = ((p.vmax - t[2] * j * t[2] * 0.5) - (0.5 * j * t[0] * t[0] + vlo)) / a;
            } else {
                if l < 0.01 {
                    p.vmax = x87_sqrt(a * l + vlo * vlo + vhi * vhi);
                    t[1] = (p.vmax - vlo) / a;
                    t[5] = (p.vmax - vhi) / a;
                    p.t = t;
                    fill_distances(p, vlo, vhi, swapped);
                    p.feasible = true;
                    return true;
                }
                p.vmax = bisect(|x| f_jerk(vlo, vhi, a, j, l, x), vhi, v4, tol);
                t[0] = x87_sqrt((p.vmax - vlo) / j);
                t[2] = t[0];
            }
            t[4] = x87_sqrt((p.vmax - vhi) / j);
            t[6] = t[4];
        } else {
            let a2 = ((vhi - vlo) * (vhi + vlo)) / l;
            let j2 = (a2 * (vhi + vlo)) / l;
            p.a = a2;
            p.j = j2;
            p.vmax = (a2 * a2) / j2 + vlo;
            t[0] = a2 / j2;
            t[2] = t[0];
            feasible = false;
        }
    } else {
        let a4 = aa * aa;
        let j2x = j * 2.0;
        let x = ((vhi * vhi + vlo * vlo) * j - (vlo + vhi) * aa) + a * 2.0 * j * l;
        p.vmax = (x87_sqrt(a4 + j2x * x) - aa) / j2x;
        let tj = a / j;
        t = [tj, 0.0, tj, 0.0, tj, 0.0, tj];
        t[1] = ((p.vmax - vlo) - j * tj * tj) / a;
        t[5] = ((p.vmax - vhi) - j * tj * tj) / a;
    }
    p.t = t;
    fill_distances(p, vlo, vhi, swapped);
    p.feasible = feasible;
    feasible
}

/// In-place acceleration-only profile (`FUN_100112c0` / `CAD FUN_10107d20`).
pub fn accel_profile_solve(p: &mut ScurveProfile) -> bool {
    let vs = p.vs;
    let ve = p.ve;
    let (vlo, vhi, swapped) = if ve < vs {
        (ve, vs, true)
    } else {
        (vs, ve, false)
    };
    if !(vhi <= p.vmax) {
        p.vmax = vhi;
    }
    let mut t = [0.0; 7];
    let mut s = [0.0; 7];
    let sum_v = vhi + vlo;
    let dv = vhi - vlo;
    let l = p.l;
    let ret;
    if !(0.001 <= dv) {
        ret = false;
        p.a = sum_v;
        t[3] = l / vlo;
        s[3] = l;
    } else {
        ret = true;
        let j = p.j;
        let r = x87_sqrt(dv / j) * sum_v;
        if !(r < l || r.is_nan()) {
            let a = (dv * sum_v) / l;
            p.a = a;
            p.j = (a * sum_v) / l;
            t[0] = p.a / p.j;
            t[2] = t[0];
        } else {
            if x87_sqrt(dv / (j * 0.5)) * sum_v < l {
                p.j = j * 0.5;
            }
            let j2 = p.j;
            p.a = (j2 * l) / sum_v - x87_sqrt((l / sum_v) * (l / sum_v) - dv / j2) * j2;
            t[0] = p.a / j2;
            t[2] = t[0];
            t[1] = (dv - t[0] * t[0] * j2) / p.a;
        }
    }
    let j = p.j;
    s[0] = (j * t[0] * t[0] * t[0]) / 6.0 + t[0] * vlo;
    s[1] = sum_v * 0.5 * t[1];
    s[2] = t[2] * vhi - (j * t[2] * t[2] * t[2]) / 6.0;
    if swapped {
        p.t = [t[6], t[5], t[4], t[3], t[2], t[1], t[0]];
        p.s = [s[6], s[5], s[4], s[3], s[2], s[1], s[0]];
    } else {
        p.t = t;
        p.s = s;
    }
    ret
}

impl ScurveProfile {
    /// Total duration of all seven phases in seconds.
    #[inline]
    pub fn duration(&self) -> f64 {
        let t = &self.t;
        t[0] + t[1] + t[2] + t[3] + t[4] + t[5] + t[6]
    }

    fn ends_and_base(&self) -> ([f64; 7], [f64; 7]) {
        let mut e = [0.0; 7];
        let mut acc = 0.0;
        for i in 0..7 {
            acc += self.t[i];
            e[i] = acc;
        }
        let mut base = [0.0; 7];
        let mut b = 0.0;
        for i in 0..6 {
            b += self.s[i];
            base[i + 1] = b;
        }
        (e, base)
    }

    fn pos_in_phase(&self, k: usize, tt: f64, e: &[f64; 7], base: &[f64; 7]) -> f64 {
        let j = self.j;
        let a = self.a;
        let vm = self.vmax;
        let t = &self.t;
        match k {
            0 => self.vs * tt + (tt * (tt * tt) * j) / 6.0,
            1 => {
                let u = tt - e[0];
                u * (j * t[0] * t[0] * 0.5 + self.vs) + base[1] + a * u * u * 0.5
            }
            2 => {
                let u = t[2] - (tt - e[1]);
                (self.s[2] + base[2]) - (vm * u - (j * (u * (u * u))) / 6.0)
            }
            3 => (tt - e[2]) * vm + base[3],
            4 => {
                let u = tt - e[3];
                (vm * u + base[4]) - (u * (u * u) * j) / 6.0
            }
            5 => {
                let u = tt - e[4];
                (u * (vm - t[4] * j * t[4] * 0.5) + base[5]) - a * u * u * 0.5
            }
            _ => {
                let u = t[6] - (tt - (e[4] + t[5]));
                (self.s[6] + self.s[5] + base[5]) - ((u * (u * u) * j) / 6.0 + self.ve * u)
            }
        }
    }

    fn vel_in_phase(&self, k: usize, u: f64) -> f64 {
        let j = self.j;
        let t = &self.t;
        match k {
            0 => self.vs + j * u * u / 2.0,
            1 => self.vs + j * t[0] * t[0] / 2.0 + self.a * u,
            2 => {
                let r = t[2] - u;
                self.vmax - j * r * r / 2.0
            }
            3 => self.vmax,
            4 => self.vmax - j * u * u / 2.0,
            5 => self.vmax - j * t[4] * t[4] / 2.0 - self.a * u,
            _ => {
                let r = t[6] - u;
                self.ve + j * r * r / 2.0
            }
        }
    }

    fn acc_in_phase(&self, k: usize, u: f64) -> f64 {
        let j = self.j;
        let t = &self.t;
        match k {
            0 => j * u,
            1 => self.a,
            2 => j * (t[2] - u),
            3 => 0.0,
            4 => -j * u,
            5 => -self.a,
            _ => -j * (t[6] - u),
        }
    }

    /// `(position, velocity, acceleration)` state at time `t` seconds.
    pub fn state(&self, tt: f64) -> (f64, f64, f64) {
        if tt <= 0.0 {
            return (0.0, self.vs, 0.0);
        }
        if tt >= self.duration() {
            return (self.l, self.ve, 0.0);
        }
        let (e, base) = self.ends_and_base();
        let mut k = 0usize;
        while k < 6 && tt >= e[k] {
            k += 1;
        }
        let start = if k > 0 { e[k - 1] } else { 0.0 };
        let u = tt - start;
        (
            self.pos_in_phase(k, tt, &e, &base),
            self.vel_in_phase(k, u),
            self.acc_in_phase(k, u),
        )
    }

    /// Position in mm at time `t` seconds.
    pub fn position(&self, t: f64) -> f64 {
        self.state(t).0
    }

    /// Velocity in mm/s at time `t` seconds.
    pub fn velocity(&self, t: f64) -> f64 {
        self.state(t).1
    }

    /// Phase-by-phase sampler returning `(positions, next_time)` (`sample_from(t0, dt)` in Python).
    pub fn sample_from_dt(&self, t0: f64, dt: f64) -> (Vec<f64>, f64) {
        let (e, base) = self.ends_and_base();
        let total = self.duration();
        let mut out = Vec::new();
        let mut tt = t0;
        for k in 0..7 {
            let end = e[k];
            if k < 6 {
                while tt < end {
                    out.push(self.pos_in_phase(k, tt, &e, &base));
                    tt += dt;
                }
            } else {
                while tt <= total {
                    out.push(self.pos_in_phase(k, tt, &e, &base));
                    tt += dt;
                }
            }
        }
        (out, tt)
    }

    /// Fixed-period sampler (`period_ms` in milliseconds).
    pub fn sample_from(&self, period_ms: f64, t0: f64) -> Vec<f64> {
        self.sample_from_dt(t0, period_ms * 0.001).0
    }

    /// Normalized `segInterp` samples `s / L` (`Profile.sample(period_ms)`).
    pub fn sample_normalized(&self, period_ms: f64) -> Vec<f64> {
        let n = self.duration() / period_ms * 1000.0 + 0.5;
        if !(n >= 1.0) {
            return Vec::new();
        }
        let dt = period_ms * 0.001;
        let (pos, _) = self.sample_from_dt(0.0, dt);
        if pos.is_empty() {
            return Vec::new();
        }
        let l = self.l;
        let out: Vec<f64> = pos.into_iter().map(|p| p / l).collect();
        let r = 1.0 / *out.last().unwrap();
        out.into_iter().map(|x| x * r).collect()
    }
}

/// Compute a 7-phase S-curve profile (`FUN_101064b0` / `FUN_1000eeb0`).
pub fn scurve_profile(length: f64, vs: f64, vmax: f64, ve: f64, a: f64, j: f64) -> ScurveProfile {
    let mut p = ScurveProfile {
        l: length,
        vs,
        vmax,
        ve,
        a,
        j,
        t: [0.0; 7],
        s: [0.0; 7],
        feasible: true,
        b: 0.0,
        accel_a: 0.0,
    };
    if length <= 0.0 {
        p.vmax = vmax.max(vs).max(ve);
        return p;
    }
    scurve_solve(&mut p);
    p
}

/// Compute a trapezoidal velocity profile (`mode != 2`).
pub fn trapezoid_profile(length: f64, vs: f64, vmax: f64, ve: f64, a: f64) -> ScurveProfile {
    let (vlo, vhi) = if vs <= ve { (vs, ve) } else { (ve, vs) };
    let mut vmax = vmax.max(vhi);
    let mut p = ScurveProfile {
        l: length,
        vs,
        vmax,
        ve,
        a,
        j: 0.0,
        t: [0.0; 7],
        s: [0.0; 7],
        feasible: true,
        b: 0.0,
        accel_a: 0.0,
    };
    let mut ta = (vmax - vs) / a;
    let mut td = (vmax - ve) / a;
    let mut da = (vmax + vs) * ta * 0.5;
    let mut dd = (vmax + ve) * td * 0.5;
    let mut cruise = length - da - dd;
    if cruise < 0.0 {
        let need = (vhi + vlo) * (vhi - vlo) / (2.0 * a);
        if need <= length {
            let vp = (a * length + (vs * vs + ve * ve) / 2.0).sqrt();
            vmax = vp;
            p.vmax = vp;
            ta = (vp - vs) / a;
            td = (vp - ve) / a;
            da = (vp * vp - vs * vs) / (2.0 * a);
            dd = (vp * vp - ve * ve) / (2.0 * a);
            cruise = 0.0;
        } else {
            p.feasible = false;
            vmax = vhi;
            p.vmax = vhi;
            let total_t = if vlo + vhi > 0.0 {
                2.0 * length / (vlo + vhi)
            } else {
                0.0
            };
            p.a = if total_t > 0.0 {
                (vhi - vlo) / total_t
            } else {
                a
            };
            if vs <= ve {
                ta = total_t;
                td = 0.0;
                da = length;
                dd = 0.0;
            } else {
                ta = 0.0;
                td = total_t;
                da = 0.0;
                dd = length;
            }
            cruise = 0.0;
        }
    }
    let tc = if vmax > 0.0 { cruise / vmax } else { 0.0 };
    p.t = [0.0, ta, 0.0, tc, 0.0, td, 0.0];
    p.s = [0.0, da, 0.0, cruise.max(0.0), 0.0, dd, 0.0];
    p
}

/// Compute an acceleration-only profile (`FUN_10107d20`).
pub fn accel_profile(vs: f64, ve: f64, a: f64, j: f64) -> ScurveProfile {
    let mut p = ScurveProfile {
        l: accel_distance(vs.min(ve), vs.max(ve), a, j),
        vs,
        vmax: vs.max(ve),
        ve,
        a,
        j,
        t: [0.0; 7],
        s: [0.0; 7],
        feasible: true,
        b: 0.0,
        accel_a: 0.0,
    };
    accel_profile_solve(&mut p);
    p
}

/// Mode-dispatching profile builder (`FUN_10106d40`; `mode == 2` selects S-curve).
pub fn make_profile(
    length: f64,
    vs: f64,
    vmax: f64,
    ve: f64,
    a: f64,
    j: f64,
    mode: i32,
) -> ScurveProfile {
    if mode == 2 {
        scurve_profile(length, vs, vmax, ve, a, j)
    } else {
        trapezoid_profile(length, vs, vmax, ve, a)
    }
}
