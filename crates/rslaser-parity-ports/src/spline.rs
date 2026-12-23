//! Exact spline curves carried through the cutting pipeline (`parity JC-07`).

use crate::cpython_math::py_vector_norm;
use crate::curvetable::OnNurbs;
use rslaser_geom::curves::{bspline_derivative, bspline_point, flatten_bspline_params};
use rslaser_model::Point;
use serde::{Deserialize, Serialize};

/// Exact cubic/rational spline curve representation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SplineCurve {
    pub ctrl: Vec<Point>,
    pub knots: Vec<f64>,
    pub weights: Option<Vec<f64>>,
    pub degree: usize,
    pub u0: f64,
    pub u1: f64,
}

impl SplineCurve {
    pub fn new(ctrl: Vec<Point>, knots: Vec<f64>, degree: usize) -> Self {
        let u0 = knots.get(degree).copied().unwrap_or(0.0);
        let u1 = knots
            .len()
            .checked_sub(degree + 1)
            .and_then(|i| knots.get(i).copied())
            .unwrap_or(1.0);
        Self {
            ctrl,
            knots,
            weights: None,
            degree,
            u0,
            u1,
        }
    }

    pub fn eval(&self, u: f64) -> Point {
        if self.ctrl.is_empty() {
            return Point::origin();
        }
        if let Some(ref w) = self.weights {
            // Rational Cox-de Boor / homogeneous de Boor evaluation.
            return rational_bspline_eval(&self.ctrl, &self.knots, w, self.degree, u);
        }
        bspline_point(&self.ctrl, &self.knots, u)
    }

    pub fn derivative(&self, u: f64, order: usize) -> Point {
        bspline_derivative(&self.ctrl, &self.knots, u, order)
    }

    pub fn sample_table(&self) -> (Vec<f64>, Vec<Point>, Vec<f64>) {
        let tab = flatten_bspline_params(&self.ctrl, &self.knots);
        let mut us = Vec::with_capacity(tab.len());
        let mut pts: Vec<Point> = Vec::with_capacity(tab.len());
        let mut ss = Vec::with_capacity(tab.len());
        for (u, p) in tab {
            if let Some(&prev) = pts.last() {
                let d = py_vector_norm(p.x - prev.x, p.y - prev.y);
                let prev_s = *ss.last().unwrap();
                ss.push(prev_s + d);
            } else {
                ss.push(0.0);
            }
            us.push(u);
            pts.push(p);
        }
        (us, pts, ss)
    }

    pub fn u_at(&self, s: f64) -> f64 {
        let (us, _, ss) = self.sample_table();
        let n = ss.len();
        if n < 2 {
            return us.first().copied().unwrap_or(0.0);
        }
        let mut k = if s > ss[1] {
            ss[1..n - 1].partition_point(|&v| v < s) + 1
        } else {
            1
        };
        while k < n - 1 && !(s <= ss[k]) {
            k += 1;
        }
        let ds = ss[k] - ss[k - 1];
        let f = if ds > 0.0 { (s - ss[k - 1]) / ds } else { 0.0 };
        us[k - 1] + (us[k] - us[k - 1]) * f
    }

    pub fn tangent(&self, u: f64) -> Point {
        if self.knots.len() == self.ctrl.len() + 4 && self.ctrl.len() >= 4 && self.weights.is_none()
        {
            let ctrl_arr: Vec<[f64; 2]> = self.ctrl.iter().map(|p| [p.x, p.y]).collect();
            let cur = OnNurbs::new(&ctrl_arr, &self.knots);
            let (ok, _, t) = cur.ev_tangent(u);
            if ok {
                return Point::new(t[0], t[1]);
            }
        }
        let d = self.derivative(u, 1);
        let n = py_vector_norm(d.x, d.y);
        let denom = if n == 0.0 { 1.0 } else { n };
        Point::new(d.x / denom, d.y / denom)
    }

    pub fn curvature(&self, u: f64) -> f64 {
        let d1 = self.derivative(u, 1);
        let d2 = self.derivative(u, 2);
        let n = py_vector_norm(d1.x, d1.y);
        if n < 1e-15 {
            0.0
        } else {
            (d1.x * d2.y - d1.y * d2.x) / (n * n * n)
        }
    }

    pub fn length(&self) -> f64 {
        let (_, _, ss) = self.sample_table();
        ss.last().copied().unwrap_or(0.0)
    }
}

fn rational_bspline_eval(
    ctrl: &[Point],
    knots: &[f64],
    weights: &[f64],
    p: usize,
    u: f64,
) -> Point {
    let n = ctrl.len() - 1;
    let p = p.min(n);
    if knots.len() < n + p + 2 || weights.len() != ctrl.len() {
        return bspline_point(ctrl, knots, u);
    }
    let k = if u >= knots[n + 1] {
        n
    } else if u <= knots[p] {
        p
    } else {
        let pos = knots.partition_point(|&kv| kv <= u);
        pos.saturating_sub(1).clamp(p, n)
    };
    let mut d: Vec<[f64; 3]> = (0..=p)
        .map(|j| {
            let idx = j + k - p;
            let w = weights[idx];
            [ctrl[idx].x * w, ctrl[idx].y * w, w]
        })
        .collect();
    for r in 1..=p {
        for j in (r..=p).rev() {
            let i = j + k - p;
            let den = knots[i + p - r + 1] - knots[i];
            let a = if den == 0.0 {
                0.0
            } else {
                (u - knots[i]) / den
            };
            let prev = d[j - 1];
            let cur = d[j];
            d[j] = [
                (1.0 - a) * prev[0] + a * cur[0],
                (1.0 - a) * prev[1] + a * cur[1],
                (1.0 - a) * prev[2] + a * cur[2],
            ];
        }
    }
    let w = d[p][2];
    if w == 0.0 {
        Point::origin()
    } else {
        Point::new(d[p][0] / w, d[p][1] / w)
    }
}

/// Reference slice pointing into a [`SplineCurve`] over parameter interval `[u0, u1]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CurveRef {
    pub curve_id: usize,
    pub u0: f64,
    pub u1: f64,
    pub reversed: bool,
}
