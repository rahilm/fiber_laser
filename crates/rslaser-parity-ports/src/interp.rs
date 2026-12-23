//! Segment and arc interpolation routines (`segInterp`, `segInterp_time`, `arcInterp`).
//!
//! Ported from `rebuild/rslaser/parity_ports/cadmodule/interp.py`.

use crate::cpython_math::py_vector_norm;
use crate::curvetable::{libm_cos, libm_sin};
use crate::profile::make_profile;
use rslaser_model::{Arc, Point};

fn validate_seg(l: f64, vmax: f64, vs: f64, ve: f64, acc: f64) -> i32 {
    if l < 1e-4 {
        return 1;
    }
    if !(0.001..=10_000.0).contains(&vmax) {
        return -2;
    }
    let vs = vs.min(vmax);
    let ve = ve.min(vmax);
    if l < vs.min(ve) * 0.00025 {
        return 1;
    }
    if vs < 0.0 || ve < 0.0 || l > 1e6 || acc < 5.0 {
        return -2;
    }
    0
}

#[inline]
fn ftol(x: f64) -> i64 {
    if x.is_nan() || x.abs() > ((1u64 << 62) as f64) {
        i64::MIN
    } else {
        x as i64
    }
}

/// Normalized `segInterp` samples `s / L` matching `interp.seg_interp`.
pub fn seg_interp_norm(
    length: f64,
    vmax: f64,
    vs: f64,
    ve: f64,
    acc: f64,
    jerk: f64,
    period_ms: f64,
    mode: i32,
) -> Vec<f64> {
    if validate_seg(length, vmax, vs, ve, acc) != 0 {
        return Vec::new();
    }
    let vs = vs.min(vmax);
    let ve = ve.min(vmax);
    make_profile(length, vs, vmax, ve, acc, jerk, mode).sample_normalized(period_ms)
}

/// Normalized `arcInterp` samples matching `interp.arc_interp`.
#[allow(clippy::too_many_arguments)]
pub fn arc_interp_norm(
    a0: f64,
    a1: f64,
    radius: f64,
    vmax: f64,
    vs: f64,
    ve: f64,
    acc_x: f64,
    acc_y: f64,
    jerk_x: f64,
    jerk_y: f64,
    period_ms: f64,
    mode: i32,
) -> Vec<f64> {
    if vmax < 0.0
        || vs < 0.0
        || ve < 0.0
        || acc_x < 5.0
        || acc_y < 5.0
        || jerk_x < 2.0
        || jerk_y < 2.0
        || radius < 0.0
        || period_ms < 0.01
    {
        return Vec::new();
    }
    let d = a1 - a0;
    let l = d.abs() * radius;
    if l <= 0.0 || vmax <= 0.0 || l / vmax > 1e6 {
        return Vec::new();
    }
    if mode == 2 {
        return make_profile(l, vs, vmax, ve, acc_x.min(acc_y), jerk_x.min(jerk_y), 2)
            .sample_normalized(period_ms);
    }
    let t_ms = period_ms;
    let axp = acc_x / 1e6 * t_ms * t_ms;
    let ayp = acc_y / 1e6 * t_ms * t_ms;
    let vmp = vmax / 1000.0 * t_ms;
    let vsp = vs / 1000.0 * t_ms;
    let vep = ve / 1000.0 * t_ms;
    if l / vmp > 1e6 {
        return Vec::new();
    }
    let n = ftol(l / vmp + 0.5);
    if n < 5 {
        let sv = vsp + vep;
        if sv <= 0.0 {
            return Vec::new();
        }
        let n2 = ftol((l + l) / sv + 0.5);
        if n2 < 1 {
            return Vec::new();
        }
        let a = (vep - vsp) / (n2 as f64);
        let h = a * 0.5;
        let mut out: Vec<f64> = (0..n2)
            .map(|i| {
                let fi = i as f64;
                (fi * h * fi + vsp * fi) / l
            })
            .collect();
        out.push(1.0);
        return out;
    }
    let nu = n as usize;
    let dth = d / (nu as f64);
    let r = radius;
    let mut sa = Vec::with_capacity(nu + 1);
    let mut ca = Vec::with_capacity(nu + 1);
    let mut s = Vec::with_capacity(nu + 1);
    let mut c = Vec::with_capacity(nu + 1);
    let mut lim = Vec::with_capacity(nu + 1);
    for k in 0..=nu {
        let th = (k as f64) * dth + a0;
        let sn = libm_sin(th);
        let cs = libm_cos(th);
        s.push(sn);
        c.push(cs);
        let asn = sn.abs();
        let acs = cs.abs();
        sa.push(asn);
        ca.push(acs);
        let x = if 0.001 <= asn {
            if 0.001 <= acs {
                let y = ayp / asn;
                let xx = axp / acs;
                if xx < y { xx } else { y }
            } else {
                ayp / asn
            }
        } else {
            axp / acs
        };
        lim.push(x);
    }
    let mut v: Vec<f64> = lim
        .iter()
        .map(|&lk| {
            let x = (lk * r).sqrt();
            if x < vmp { x } else { vmp }
        })
        .collect();
    if vsp < v[0] {
        v[0] = vsp;
    }
    if vep < v[nu] {
        v[nu] = vep;
    }
    let mut dx = vec![0.0; nu + 1];
    let mut dy = vec![0.0; nu + 1];
    for k in 1..=nu {
        dx[k] = ((c[k] - c[k - 1]) * r).abs();
        dy[k] = ((s[k] - s[k - 1]) * r).abs();
    }
    let relax = |v: &mut [f64], k: usize, j: usize, dxk: f64, dyk: f64| {
        let vx0 = sa[j] * v[j];
        let vy0 = ca[j] * v[j];
        let tx = (sa[k] * v[k] - vx0) / axp;
        let ty = (ca[k] * v[k] - vy0) / ayp;
        if !(tx <= 0.0 || tx <= ty || tx * vx0 + tx * axp * tx * 0.5 <= dxk) {
            v[k] = (vx0 * vx0 + (axp + axp) * dxk).sqrt() / sa[k];
        } else if 0.0 < ty && tx < ty && dyk < ty * vy0 + ty * ayp * ty * 0.5 {
            v[k] = (vy0 * vy0 + (ayp + ayp) * dyk).sqrt() / ca[k];
        }
    };
    for k in 1..=nu {
        relax(&mut v, k, k - 1, dx[k], dy[k]);
    }
    for k in (0..nu).rev() {
        relax(&mut v, k, k + 1, dx[k + 1], dy[k + 1]);
    }
    let ds = l / (nu as f64);
    let mut dt = vec![0.0; nu + 1];
    for k in 1..=nu {
        dt[k] = (ds + ds) / (v[k - 1] + v[k]);
    }
    let mut out = vec![0.0];
    let mut s_acc = 0.0;
    let mut idx = 1usize;
    let mut tcur = 1.0_f64;
    let mut tk = 0.0;
    for k in 1..=nu {
        let tprev = tk;
        tk = tprev + dt[k];
        let acc = (v[k] - v[k - 1]) / dt[k];
        while tcur < tk {
            let u = tcur - tprev;
            out.push((u * v[k - 1] + s_acc + acc * u * u * 0.5) / l);
            idx += 1;
            tcur = idx as f64;
        }
        s_acc = (v[k - 1] + v[k]) * dt[k] * 0.5 + s_acc;
    }
    let inv = 1.0 / *out.last().unwrap();
    out.into_iter().map(|x| x * inv).collect()
}

/// Interpolate a straight segment with the specified kinematic parameters and period in ms.
#[allow(clippy::too_many_arguments)]
pub fn seg_interp(
    start: Point,
    end: Point,
    vs: f64,
    vmax: f64,
    ve: f64,
    acc: f64,
    jerk: f64,
    period_ms: f64,
    mode: i32,
) -> Vec<Point> {
    let length = py_vector_norm(end.x - start.x, end.y - start.y);
    seg_interp_norm(length, vmax, vs, ve, acc, jerk, period_ms, mode)
        .into_iter()
        .map(|f| {
            Point::new(
                start.x + (end.x - start.x) * f,
                start.y + (end.y - start.y) * f,
            )
        })
        .collect()
}

/// Total duration in milliseconds of `seg_interp` for a move of length `length`.
pub fn seg_interp_time(
    length: f64,
    vs: f64,
    vmax: f64,
    ve: f64,
    acc: f64,
    jerk: f64,
    mode: i32,
) -> f64 {
    if validate_seg(length, vmax, vs, ve, acc) != 0 {
        return 0.0;
    }
    let vs = vs.min(vmax);
    let ve = ve.min(vmax);
    make_profile(length, vs, vmax, ve, acc, jerk, mode).duration() * 1000.0
}

/// Interpolate a circular arc at fixed servo period `period_ms`.
#[allow(clippy::too_many_arguments)]
pub fn arc_interp(
    arc: &Arc,
    vs: f64,
    vmax: f64,
    ve: f64,
    acc: f64,
    jerk: f64,
    period_ms: f64,
    mode: i32,
) -> Vec<Point> {
    let a0 = arc.start_angle();
    let sw = arc.sweep();
    let a1 = a0 + sw;
    let r = arc.radius();
    arc_interp_norm(
        a0, a1, r, vmax, vs, ve, acc, acc, jerk, jerk, period_ms, mode,
    )
    .into_iter()
    .map(|f| {
        let ang = a0 + sw * f;
        Point::new(
            arc.center.x + r * libm_cos(ang),
            arc.center.y + r * libm_sin(ang),
        )
    })
    .collect()
}
