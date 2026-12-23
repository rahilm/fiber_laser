//! Corner processing (fillet, relief loop, alpha loop, auto cooling points).

use indexmap::IndexMap;
use rslaser_geom::seg_tangent;
use rslaser_model::{Arc, Contour, Line, Point, Segment};
use serde::{Deserialize, Serialize};

const COS_LIMIT: f64 = 0.999;
const ANG_EPS: f64 = 0.01;
const MIN_GLYPH: f64 = 0.05;
const UNLOAD_COS: f64 = 0.97;
const ALPHA_COS: f64 = 0.9998;
const ALPHA_START_K: f64 = 0.35;
const ALPHA_KNOTS: [f64; 9] = [0.0, 0.0, 0.0, 0.0, 2.0, 4.0, 4.0, 4.0, 4.0];

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CornerParams {
    pub max_angle_deg: f64,
    pub loop_radius: f64,
    pub relief_mm: f64,
}

impl Default for CornerParams {
    fn default() -> Self {
        Self {
            max_angle_deg: 120.0,
            loop_radius: 1.0,
            relief_mm: 0.0,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Corner {
    i: usize,
    j: usize,
    point: Point,
    t_in: Point,
    t_out: Point,
    dist: f64,
}

impl Corner {
    fn cos_interior(&self) -> f64 {
        -(self.t_in.x * self.t_out.x + self.t_in.y * self.t_out.y)
    }

    fn turn(&self) -> f64 {
        self.t_in.x * self.t_out.y - self.t_in.y * self.t_out.x
    }
}

fn add_scaled(p: Point, v: Point, k: f64) -> Point {
    Point::new(p.x + v.x * k, p.y + v.y * k)
}

fn find_corners(c: &Contour, close_tol: f64) -> Vec<Corner> {
    let segs = &c.segments;
    let n = segs.len();
    let mut out = Vec::new();
    let mut acc = 0.0;
    for k in 0..n {
        acc += segs[k].length();
        let j = if k + 1 < n {
            k + 1
        } else if c.closed && n > 1 && segs[n - 1].end().dist_to(segs[0].start()) <= close_tol {
            0
        } else {
            continue;
        };
        out.push(Corner {
            i: k,
            j,
            point: segs[k].end(),
            t_in: seg_tangent(&segs[k], 1.0),
            t_out: seg_tangent(&segs[j], 0.0),
            dist: if j != 0 { acc } else { 0.0 },
        });
    }
    out
}

fn snap_start(s: Segment, p: Point) -> Segment {
    if s.start().dist_to(p) > 1e-6 {
        return s;
    }
    match s {
        Segment::Line(l) => Segment::Line(Line::new(p, l.end)),
        Segment::Arc(a) => Segment::Arc(Arc::new(p, a.end, a.center, a.ccw)),
    }
}

fn rebuild(c: &Contour, edits: &IndexMap<usize, (f64, f64, Vec<Segment>)>) -> Contour {
    let n = c.segments.len();
    let mut trim0 = vec![0.0_f64; n];
    let mut trim1 = vec![0.0_f64; n];
    let mut ins: IndexMap<usize, &Vec<Segment>> = IndexMap::new();
    for (&i, (te, ts, segs)) in edits {
        let j = (i + 1) % n;
        trim1[i] += *te;
        trim0[j] += *ts;
        ins.insert(i, segs);
    }
    let mut out = Vec::new();
    for (k, &s) in c.segments.iter().enumerate() {
        if trim0[k] != 0.0 || trim1[k] != 0.0 {
            if let Segment::Line(l) = s {
                let len = s.length();
                if len > 0.0 {
                    let u0 = trim0[k] / len;
                    let u1 = 1.0 - trim1[k] / len;
                    let a = Point::new(
                        l.start.x + (l.end.x - l.start.x) * u0,
                        l.start.y + (l.end.y - l.start.y) * u0,
                    );
                    let b = Point::new(
                        l.start.x + (l.end.x - l.start.x) * u1,
                        l.start.y + (l.end.y - l.start.y) * u1,
                    );
                    if a.dist_to(b) > 1e-9 {
                        out.push(Segment::Line(Line::new(a, b)));
                    }
                }
            } else {
                out.push(s);
            }
        } else {
            out.push(s);
        }
        if let Some(items) = ins.get(&k) {
            out.extend(items.iter().copied());
        }
    }
    for k in 1..out.len() {
        let prev_end = out[k - 1].end();
        out[k] = snap_start(out[k], prev_end);
    }
    if c.closed && !out.is_empty() {
        let last_end = out[out.len() - 1].end();
        out[0] = snap_start(out[0], last_end);
    }
    let mut res = Contour::new(out, c.closed);
    res.extra = c.extra.clone();
    res
}

fn fillet_corner(cn: &Corner, radius: f64) -> Option<(f64, Arc)> {
    if radius < 1e-5 || cn.turn().abs() < 1e-5 {
        return None;
    }
    let half = cn.cos_interior().clamp(-1.0, 1.0).acos() / 2.0;
    if half < 1e-9 {
        return None;
    }
    let d = radius / half.tan();
    let s = add_scaled(cn.point, cn.t_in, -d);
    let e = add_scaled(cn.point, cn.t_out, d);
    let left = cn.turn() > 0.0;
    let nrm = if left {
        Point::new(-cn.t_in.y, cn.t_in.x)
    } else {
        Point::new(cn.t_in.y, -cn.t_in.x)
    };
    let center = add_scaled(s, nrm, radius);
    Some((d, Arc::new(s, e, center, left)))
}

pub fn fillet(contour: &Contour, radius: f64, min_angle: f64, max_angle: f64) -> Contour {
    let cmin = min_angle.to_radians().cos();
    let cmax = max_angle.to_radians().cos() - ANG_EPS;
    let n = contour.segments.len();
    let mut used_end = vec![0.0_f64; n];
    let mut used_start = vec![0.0_f64; n];
    let mut edits: IndexMap<usize, (f64, f64, Vec<Segment>)> = IndexMap::new();
    for cn in find_corners(contour, 0.1) {
        let a = contour.segments[cn.i];
        let b = contour.segments[cn.j];
        if !a.is_line() || !b.is_line() {
            continue;
        }
        if a.length() < MIN_GLYPH || b.length() < MIN_GLYPH {
            continue;
        }
        let cc = cn.cos_interior();
        if !(-COS_LIMIT..=COS_LIMIT).contains(&cc) || cc < cmax || cc > cmin {
            continue;
        }
        if let Some((d, arc)) = fillet_corner(&cn, radius) {
            if used_end[cn.i] + d > a.length() + 1e-9 || used_start[cn.j] + d > b.length() + 1e-9 {
                continue;
            }
            used_end[cn.i] += d;
            used_start[cn.j] += d;
            edits.insert(cn.i, (d, d, vec![Segment::Arc(arc)]));
        }
    }
    if edits.is_empty() {
        contour.clone()
    } else {
        rebuild(contour, &edits)
    }
}

pub fn unload_loop(contour: &Contour, radius: f64) -> Contour {
    let n = contour.segments.len();
    let mut used_end = vec![0.0_f64; n];
    let mut used_start = vec![0.0_f64; n];
    let mut edits: IndexMap<usize, (f64, f64, Vec<Segment>)> = IndexMap::new();
    for cn in find_corners(contour, 0.1) {
        let a = contour.segments[cn.i];
        let b = contour.segments[cn.j];
        if !a.is_line() || !b.is_line() {
            continue;
        }
        if a.length() < 2.0 * radius || b.length() < 2.0 * radius {
            continue;
        }
        let cc = cn.cos_interior();
        if !(-UNLOAD_COS..=UNLOAD_COS).contains(&cc) {
            continue;
        }
        if used_end[cn.i] + radius > a.length() || used_start[cn.j] + radius > b.length() {
            continue;
        }
        let s = add_scaled(cn.point, cn.t_in, -radius);
        let e = add_scaled(cn.point, cn.t_out, radius);
        used_end[cn.i] += radius;
        used_start[cn.j] += radius;
        edits.insert(
            cn.i,
            (
                radius,
                radius,
                vec![Segment::Arc(Arc::new(s, e, cn.point, cn.turn() >= 0.0))],
            ),
        );
    }
    if edits.is_empty() {
        contour.clone()
    } else {
        rebuild(contour, &edits)
    }
}

fn bspline_points(ctrl: &[Point], knots: &[f64], n: usize) -> Vec<Point> {
    let p = 3usize;
    let t0 = knots[p];
    let t1 = knots[knots.len() - p - 1];
    let mut out = Vec::with_capacity(n + 1);
    for s in 0..=n {
        let t = t0 + (t1 - t0) * (s as f64) / (n as f64);
        let mut k = p;
        while k + 1 < knots.len() - p - 1 && t >= knots[k + 1] {
            k += 1;
        }
        let mut d: [Point; 4] = [
            ctrl[k - p],
            ctrl[k - p + 1],
            ctrl[k - p + 2],
            ctrl[k - p + 3],
        ];
        for r in 1..=p {
            for j in (r..=p).rev() {
                let den = knots[j + 1 + k - r] - knots[j + k - p];
                let al = if den == 0.0 {
                    0.0
                } else {
                    (t - knots[j + k - p]) / den
                };
                d[j] = Point::new(
                    (1.0 - al) * d[j - 1].x + al * d[j].x,
                    (1.0 - al) * d[j - 1].y + al * d[j].y,
                );
            }
        }
        out.push(d[p]);
    }
    out
}

fn alpha_loop(cn: &Corner, lead: f64, n: usize) -> Vec<Segment> {
    let a = cn.t_in;
    let b = cn.t_out;
    let amb = Point::new(a.x - b.x, a.y - b.y);
    let x = amb.x.hypot(amb.y);
    let k = 0.5 * lead / x.max(1e-9);
    let p = cn.point;
    let ctrl = [
        p,
        add_scaled(p, a, k),
        add_scaled(p, amb, k),
        add_scaled(p, b, -k),
        p,
    ];
    let mut pts = bspline_points(&ctrl, &ALPHA_KNOTS, n);
    if let Some(first) = pts.first_mut() {
        *first = p;
    }
    if let Some(last) = pts.last_mut() {
        *last = p;
    }
    pts.windows(2)
        .filter(|w| w[0].dist_to(w[1]) > 1e-12)
        .map(|w| Segment::Line(Line::new(w[0], w[1])))
        .collect()
}

pub fn alpha_corners(
    contour: &Contour,
    max_angle: f64,
    min_edge: f64,
    lead: f64,
    mode: i32,
    depth: usize,
    start_dist: f64,
) -> Contour {
    let ccw = if contour.closed {
        rslaser_geom::is_ccw(contour, 0.02)
    } else {
        true
    };
    let mut s = if ccw { 1.0 } else { -1.0 };
    if (mode == 0 && (depth & 1) == 0) || mode == 2 {
        s = -s;
    }
    let cmin = max_angle.to_radians().cos();
    let skip_r = (ALPHA_START_K * lead).min(0.5);
    let total_len = contour.length();
    let mut edits: IndexMap<usize, (f64, f64, Vec<Segment>)> = IndexMap::new();
    for cn in find_corners(contour, 0.1) {
        let a = contour.segments[cn.i];
        let b = contour.segments[cn.j];
        if a.length() < min_edge || b.length() < min_edge {
            continue;
        }
        let cc = cn.cos_interior();
        if cc < cmin || cc > ALPHA_COS {
            continue;
        }
        if mode != 3 && cn.turn() * s < 0.0 {
            continue;
        }
        let mut dd = (cn.dist - start_dist).abs();
        if contour.closed && total_len > 0.0 {
            dd = dd.min(total_len - dd);
        }
        if dd < skip_r {
            continue;
        }
        edits.insert(cn.i, (0.0, 0.0, alpha_loop(&cn, lead, 24)));
    }
    if edits.is_empty() {
        contour.clone()
    } else {
        rebuild(contour, &edits)
    }
}

pub fn auto_cool_points(
    contour: &Contour,
    max_angle: f64,
    sharp: bool,
    lead_point: bool,
    start_dist: f64,
) -> Vec<f64> {
    let mut out = Vec::new();
    if sharp {
        let cmin = max_angle.to_radians().cos();
        let tol = if contour.closed { f64::INFINITY } else { 0.0 };
        for cn in find_corners(contour, tol) {
            if cn.cos_interior() >= cmin - 1e-9 {
                out.push(cn.dist);
            }
        }
    }
    let total = contour.length();
    if lead_point && !out.iter().any(|&d| (d - start_dist).abs() < 0.01 * total) {
        out.push(start_dist);
    }
    out.sort_by(|a, b| a.total_cmp(b));
    out
}

/// Apply corner treatment according to [`CornerParams`]: relief loop if `relief_mm > 0`,
/// else alpha loop if `loop_radius > 0` and sharp corners match `max_angle_deg`.
pub fn process_corners(contour: &Contour, params: &CornerParams) -> Contour {
    if contour.segments.len() < 2 {
        return contour.clone();
    }
    if params.relief_mm > 1e-6 {
        return unload_loop(contour, params.relief_mm);
    }
    if params.loop_radius > 1e-6 {
        return alpha_corners(
            contour,
            params.max_angle_deg,
            1.0,
            params.loop_radius,
            0,
            1,
            0.0,
        );
    }
    contour.clone()
}
