//! 3D B-rep planar face grouping, pocket/boss tie-breaking, plane thickness calculation,
//! and exact line/arc/circle/spline 2D projection matching
//! `test-fixtures/domain_vectors.json["onshape_geometry"]`.

use mlaser_model::py312_fsum;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use thiserror::Error;

const M2MM: f64 = 1000.0;
const CHORD_TOL_MM: f64 = 0.02;
const CLOSE_TOL_MM: f64 = 0.01;
const TIE_REL: f64 = 0.01;
const PARALLEL: f64 = 1.0 - 1e-6;
const TAU: f64 = std::f64::consts::TAU;

const PREFERENCE: [Vec3; 6] = [
    Vec3 {
        x: 0.0,
        y: 0.0,
        z: 1.0,
    },
    Vec3 {
        x: 0.0,
        y: -1.0,
        z: 0.0,
    },
    Vec3 {
        x: 1.0,
        y: 0.0,
        z: 0.0,
    },
    Vec3 {
        x: 0.0,
        y: 0.0,
        z: -1.0,
    },
    Vec3 {
        x: 0.0,
        y: 1.0,
        z: 0.0,
    },
    Vec3 {
        x: -1.0,
        y: 0.0,
        z: 0.0,
    },
];

const DIR_NAMES: [(Vec3, &str); 6] = [
    (
        Vec3 {
            x: 0.0,
            y: 0.0,
            z: 1.0,
        },
        "Top (+Z)",
    ),
    (
        Vec3 {
            x: 0.0,
            y: 0.0,
            z: -1.0,
        },
        "Bottom (-Z)",
    ),
    (
        Vec3 {
            x: 0.0,
            y: -1.0,
            z: 0.0,
        },
        "Front (-Y)",
    ),
    (
        Vec3 {
            x: 0.0,
            y: 1.0,
            z: 0.0,
        },
        "Back (+Y)",
    ),
    (
        Vec3 {
            x: 1.0,
            y: 0.0,
            z: 0.0,
        },
        "Right (+X)",
    ),
    (
        Vec3 {
            x: -1.0,
            y: 0.0,
            z: 0.0,
        },
        "Left (-X)",
    ),
];

#[derive(Debug, Error)]
pub enum OnshapeGeometryError {
    #[error("invalid Onshape body JSON: {0}")]
    InvalidJson(String),
    #[error("no planar faces found in body '{0}'")]
    NoPlanarFaces(String),
    #[error("unsupported curve geometry: {0}")]
    UnsupportedCurve(String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Vec3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl Vec3 {
    fn add(self, o: Vec3) -> Vec3 {
        Vec3 {
            x: self.x + o.x,
            y: self.y + o.y,
            z: self.z + o.z,
        }
    }

    fn sub(self, o: Vec3) -> Vec3 {
        Vec3 {
            x: self.x - o.x,
            y: self.y - o.y,
            z: self.z - o.z,
        }
    }

    fn mul(self, s: f64) -> Vec3 {
        Vec3 {
            x: self.x * s,
            y: self.y * s,
            z: self.z * s,
        }
    }

    fn dot(self, o: Vec3) -> f64 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }

    fn cross(self, o: Vec3) -> Vec3 {
        Vec3 {
            x: self.y * o.z - self.z * o.y,
            y: self.z * o.x - self.x * o.z,
            z: self.x * o.y - self.y * o.x,
        }
    }

    fn norm(self) -> f64 {
        self.dot(self).sqrt()
    }

    fn unit(self) -> Result<Vec3, OnshapeGeometryError> {
        let n = self.norm();
        if n < 1e-15 || !n.is_finite() {
            return Err(OnshapeGeometryError::InvalidJson(
                "zero-length direction vector".into(),
            ));
        }
        Ok(Vec3 {
            x: self.x / n,
            y: self.y / n,
            z: self.z / n,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FacePlane {
    pub origin_m: Vec3,
    pub normal: Vec3,
    pub x_axis: Vec3,
    pub y_axis: Vec3,
}

impl FacePlane {
    fn from_origin_normal(origin_m: Vec3, normal: Vec3) -> Result<Self, OnshapeGeometryError> {
        let n = normal.unit()?;
        let axis = if n.x.abs() < 0.9 {
            Vec3 {
                x: 1.0,
                y: 0.0,
                z: 0.0,
            }
        } else {
            Vec3 {
                x: 0.0,
                y: 1.0,
                z: 0.0,
            }
        };
        let u = axis.sub(n.mul(axis.dot(n))).unit()?;
        let v = n.cross(u);
        Ok(Self {
            origin_m,
            normal: n,
            x_axis: u,
            y_axis: v,
        })
    }

    fn p2(&self, p: Vec3) -> [f64; 2] {
        let d = p.sub(self.origin_m);
        [d.dot(self.x_axis) * M2MM, d.dot(self.y_axis) * M2MM]
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProjectedPrim {
    pub kind: String,
    pub center: [f64; 2],
    pub radius: f64,
    pub a0: f64,
    pub a1: f64,
    pub pts: Vec<[f64; 2]>,
    pub reversed: bool,
}

impl ProjectedPrim {
    fn start(&self) -> [f64; 2] {
        match self.kind.as_str() {
            "arc" => polar(
                self.center,
                self.radius,
                if self.reversed { self.a1 } else { self.a0 },
            ),
            "circle" => [self.center[0] + self.radius, self.center[1]],
            _ => self.pts.first().copied().unwrap_or(self.center),
        }
    }

    fn end(&self) -> [f64; 2] {
        match self.kind.as_str() {
            "arc" => polar(
                self.center,
                self.radius,
                if self.reversed { self.a0 } else { self.a1 },
            ),
            "circle" => [self.center[0] + self.radius, self.center[1]],
            _ => self.pts.last().copied().unwrap_or(self.center),
        }
    }

    fn flip(&mut self) {
        if self.kind == "arc" {
            self.reversed = !self.reversed;
        } else if self.kind == "line" || self.kind == "poly" {
            self.pts.reverse();
        }
    }

    fn translate(&mut self, dx: f64, dy: f64) {
        for p in &mut self.pts {
            p[0] += dx;
            p[1] += dy;
        }
        self.center = [self.center[0] + dx, self.center[1] + dy];
    }

    fn bbox(&self) -> [f64; 4] {
        if self.kind == "circle" {
            let [cx, cy] = self.center;
            let r = self.radius;
            return [cx - r, cy - r, cx + r, cy + r];
        }
        let mut pts = Vec::new();
        if self.kind == "arc" {
            pts.push(self.start());
            pts.push(self.end());
            let rem = (self.a1 - self.a0).rem_euclid(360.0);
            let sweep = if rem == 0.0 { 360.0 } else { rem };
            for q in [0.0_f64, 90.0, 180.0, 270.0] {
                if (q - self.a0).rem_euclid(360.0) <= sweep {
                    pts.push(polar(self.center, self.radius, q));
                }
            }
        } else {
            pts.extend_from_slice(&self.pts);
        }
        if pts.is_empty() {
            return [
                self.center[0],
                self.center[1],
                self.center[0],
                self.center[1],
            ];
        }
        let mut x0 = f64::INFINITY;
        let mut y0 = f64::INFINITY;
        let mut x1 = f64::NEG_INFINITY;
        let mut y1 = f64::NEG_INFINITY;
        for p in pts {
            x0 = x0.min(p[0]);
            y0 = y0.min(p[1]);
            x1 = x1.max(p[0]);
            y1 = y1.max(p[1]);
        }
        [x0, y0, x1, y1]
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ProjectedLoop {
    pub prims: Vec<ProjectedPrim>,
}

impl ProjectedLoop {
    fn bbox(&self) -> [f64; 4] {
        let mut x0 = f64::INFINITY;
        let mut y0 = f64::INFINITY;
        let mut x1 = f64::NEG_INFINITY;
        let mut y1 = f64::NEG_INFINITY;
        for p in &self.prims {
            let b = p.bbox();
            x0 = x0.min(b[0]);
            y0 = y0.min(b[1]);
            x1 = x1.max(b[2]);
            y1 = y1.max(b[3]);
        }
        if !x0.is_finite() {
            [0.0, 0.0, 0.0, 0.0]
        } else {
            [x0, y0, x1, y1]
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FaceCandidate {
    pub face_id: String,
    pub label: String,
    pub plane: FacePlane,
    pub area_mm2: f64,
    pub width_mm: f64,
    pub height_mm: f64,
    pub loop_count: usize,
    pub is_pocket: bool,
    pub is_boss: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtrudedProfile {
    pub body_id: String,
    pub chosen_face_id: String,
    pub face_label: String,
    pub choice_reason: String,
    pub planar_face_count: usize,
    pub plane_thickness_mm: Option<f64>,
    pub exact_edges: usize,
    pub tessellated_edges: usize,
    pub outer: ProjectedLoop,
    pub holes: Vec<ProjectedLoop>,
}

#[derive(Debug, Clone)]
struct PlanarFaceData<'a> {
    id: String,
    plane: FacePlane,
    area_m2: f64,
    loops: Vec<&'a Value>,
}

impl PlanarFaceData<'_> {
    fn offset(&self) -> f64 {
        self.plane.origin_m.dot(self.plane.normal)
    }
}

struct ParsedBody<'a> {
    id: String,
    faces: Vec<&'a Value>,
    edges: BTreeMap<String, &'a Value>,
    vertices: BTreeMap<String, Vec3>,
    planar: Vec<PlanarFaceData<'a>>,
}

fn direction_name(n: Vec3) -> String {
    for (d, name) in DIR_NAMES {
        if n.dot(d) > 0.9999 {
            return name.to_string();
        }
    }
    format!("Tilted ({:+.2}, {:+.2}, {:+.2})", n.x, n.y, n.z)
}

fn pref_rank(n: Vec3) -> usize {
    for (i, d) in PREFERENCE.iter().enumerate() {
        if n.dot(*d) > 0.9999 {
            return i;
        }
    }
    PREFERENCE.len()
}

fn parse_vec(v: &Value) -> Result<Vec3, OnshapeGeometryError> {
    if let Some(obj) = v.as_object() {
        let x = obj.get("x").and_then(Value::as_f64).unwrap_or(0.0);
        let y = obj.get("y").and_then(Value::as_f64).unwrap_or(0.0);
        let z = obj.get("z").and_then(Value::as_f64).unwrap_or(0.0);
        return Ok(Vec3 { x, y, z });
    }
    if let Some(arr) = v.as_array()
        && arr.len() >= 3
    {
        let x = arr[0]
            .as_f64()
            .ok_or_else(|| OnshapeGeometryError::InvalidJson("vector x not numeric".into()))?;
        let y = arr[1]
            .as_f64()
            .ok_or_else(|| OnshapeGeometryError::InvalidJson("vector y not numeric".into()))?;
        let z = arr[2]
            .as_f64()
            .ok_or_else(|| OnshapeGeometryError::InvalidJson("vector z not numeric".into()))?;
        return Ok(Vec3 { x, y, z });
    }
    Err(OnshapeGeometryError::InvalidJson(format!(
        "not a vector: {v}"
    )))
}

fn outward_normal(face: &Value, surf: &Value) -> Result<Vec3, OnshapeGeometryError> {
    if let Some(d) = surf
        .get("directionOrientedWithFace")
        .filter(|v| !v.is_null())
    {
        return parse_vec(d)?.unit();
    }
    let raw_n = surf
        .get("normal")
        .filter(|v| !v.is_null())
        .or_else(|| surf.get("direction").filter(|v| !v.is_null()))
        .ok_or_else(|| OnshapeGeometryError::InvalidJson("plane missing normal".into()))?;
    let n = parse_vec(raw_n)?.unit()?;
    let flip = surf
        .get("isOrientedWithFace")
        .and_then(Value::as_bool)
        .or_else(|| face.get("orientation").and_then(Value::as_bool))
        .unwrap_or(true);
    if flip { Ok(n) } else { Ok(n.mul(-1.0)) }
}

fn parse_body_obj<'a>(body_val: &'a Value) -> ParsedBody<'a> {
    let id = body_val
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let faces: Vec<&'a Value> = body_val
        .get("faces")
        .and_then(Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    let mut edges = BTreeMap::new();
    if let Some(arr) = body_val.get("edges").and_then(Value::as_array) {
        for e in arr {
            if let Some(eid) = e.get("id").and_then(Value::as_str) {
                edges.insert(eid.to_string(), e);
            }
        }
    }
    let mut vertices = BTreeMap::new();
    if let Some(arr) = body_val.get("vertices").and_then(Value::as_array) {
        for v in arr {
            if let (Some(vid), Some(pt)) = (v.get("id").and_then(Value::as_str), v.get("point"))
                && let Ok(vec) = parse_vec(pt)
            {
                vertices.insert(vid.to_string(), vec);
            }
        }
    }
    let mut planar = Vec::new();
    for f in &faces {
        let Some(surf) = f.get("surface").filter(|v| v.is_object()) else {
            continue;
        };
        let stype = surf
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_uppercase();
        if stype != "PLANE" {
            continue;
        }
        let Ok(n) = outward_normal(f, surf) else {
            continue;
        };
        let Some(origin_val) = surf.get("origin") else {
            continue;
        };
        let Ok(origin) = parse_vec(origin_val) else {
            continue;
        };
        let Ok(plane) = FacePlane::from_origin_normal(origin, n) else {
            continue;
        };
        let area_m2 = f.get("area").and_then(Value::as_f64).unwrap_or(0.0);
        let loops: Vec<&'a Value> = f
            .get("loops")
            .and_then(Value::as_array)
            .map(|a| a.iter().collect())
            .unwrap_or_default();
        let fid = f
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        planar.push(PlanarFaceData {
            id: fid,
            plane,
            area_m2,
            loops,
        });
    }
    ParsedBody {
        id,
        faces,
        edges,
        vertices,
        planar,
    }
}

fn unwrap_body<'a>(json: &'a Value) -> Result<&'a Value, OnshapeGeometryError> {
    if json.get("faces").is_some() {
        return Ok(json);
    }
    if let Some(bodies) = json.get("bodies").and_then(Value::as_array) {
        let obj_bodies: Vec<&'a Value> = bodies.iter().filter(|b| b.is_object()).collect();
        if obj_bodies.is_empty() {
            return Err(OnshapeGeometryError::NoPlanarFaces(String::new()));
        }
        if let Some(solid) = obj_bodies.iter().find(|b| {
            let t = b
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("SOLID")
                .to_ascii_uppercase();
            t == "SOLID" || t.is_empty()
        }) {
            return Ok(solid);
        }
        return Ok(obj_bodies[0]);
    }
    Err(OnshapeGeometryError::InvalidJson(
        "expected body object or bodies response".into(),
    ))
}

fn polar(c: [f64; 2], r: f64, deg: f64) -> [f64; 2] {
    let a = deg.to_radians();
    [c[0] + r * a.cos(), c[1] + r * a.sin()]
}

fn dist2(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn seg_dist(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let l2 = dx * dx + dy * dy;
    if l2 < 1e-24 {
        return dist2(p, a);
    }
    let t = (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / l2).clamp(0.0, 1.0);
    dist2(p, [a[0] + t * dx, a[1] + t * dy])
}

fn adaptive_sample(
    f: &dyn Fn(f64) -> [f64; 2],
    t0: f64,
    t1: f64,
    tol: f64,
    min_seg: usize,
    depth: usize,
) -> Vec<[f64; 2]> {
    fn rec(
        f: &dyn Fn(f64) -> [f64; 2],
        a: f64,
        pa: [f64; 2],
        b: f64,
        pb: [f64; 2],
        d: usize,
        tol: f64,
        max_depth: usize,
        out: &mut Vec<[f64; 2]>,
    ) {
        let m = (a + b) * 0.5;
        let pm = f(m);
        let mut dev = seg_dist(pm, pa, pb);
        if d > 0 && dev <= tol {
            let q1 = f((a + m) * 0.5);
            let q3 = f((m + b) * 0.5);
            dev = dev.max(seg_dist(q1, pa, pb)).max(seg_dist(q3, pa, pb));
        }
        if dev > tol && d < max_depth {
            rec(f, a, pa, m, pm, d + 1, tol, max_depth, out);
            rec(f, m, pm, b, pb, d + 1, tol, max_depth, out);
        } else {
            out.push(pb);
        }
    }

    let mut out = vec![f(t0)];
    let ts: Vec<f64> = (0..=min_seg)
        .map(|i| t0 + (t1 - t0) * (i as f64) / (min_seg as f64))
        .collect();
    let mut ps = Vec::with_capacity(min_seg + 1);
    ps.push(out[0]);
    for &t in &ts[1..] {
        ps.push(f(t));
    }
    for i in 0..min_seg {
        rec(
            f,
            ts[i],
            ps[i],
            ts[i + 1],
            ps[i + 1],
            1,
            tol,
            depth,
            &mut out,
        );
    }
    out
}

fn find_span(n: usize, p: usize, t: f64, knots: &[f64]) -> usize {
    if t >= knots[n + 1] {
        return n;
    }
    if t <= knots[p] {
        return p;
    }
    let mut lo = p;
    let mut hi = n + 1;
    let mut mid = (lo + hi) / 2;
    while t < knots[mid] || t >= knots[mid + 1] {
        if t < knots[mid] {
            hi = mid;
        } else {
            lo = mid;
        }
        mid = (lo + hi) / 2;
    }
    mid
}

struct BSpline {
    p: usize,
    knots: Vec<f64>,
    n: usize,
    pts: Vec<Vec3>,
    weights: Vec<f64>,
    t0: f64,
    t1: f64,
}

impl BSpline {
    fn from_json(d: &Value) -> Result<Self, OnshapeGeometryError> {
        let p = d.get("degree").and_then(Value::as_u64).unwrap_or(0) as usize;
        let knots: Vec<f64> = d
            .get("knots")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_f64).collect())
            .unwrap_or_default();
        let cp: Vec<f64> = d
            .get("controlPoints")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_f64).collect())
            .unwrap_or_default();
        if p < 1 || knots.len() <= p + 1 || cp.is_empty() {
            return Err(OnshapeGeometryError::UnsupportedCurve(
                "spline without degree, knots or control points".into(),
            ));
        }
        let n = knots.len() - p - 1;
        if n < p + 1 {
            return Err(OnshapeGeometryError::UnsupportedCurve(
                "spline has too few control points".into(),
            ));
        }
        let stride = cp.len() / n;
        if stride * n != cp.len() || (stride != 3 && stride != 4) {
            return Err(OnshapeGeometryError::UnsupportedCurve(format!(
                "spline: {} control values for {} control points",
                cp.len(),
                n
            )));
        }
        let is_rational = d
            .get("isRational")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if is_rational && stride != 4 {
            return Err(OnshapeGeometryError::UnsupportedCurve(
                "rational spline without weights".into(),
            ));
        }
        let mut pts = Vec::with_capacity(n);
        let mut weights = Vec::with_capacity(n);
        for i in 0..n {
            let base = i * stride;
            pts.push(Vec3 {
                x: cp[base],
                y: cp[base + 1],
                z: cp[base + 2],
            });
            let w = if stride == 4 { cp[base + 3] } else { 1.0 };
            if w <= 0.0 || !w.is_finite() {
                return Err(OnshapeGeometryError::UnsupportedCurve(
                    "spline with a non-positive weight".into(),
                ));
            }
            weights.push(w);
        }
        let t0 = knots[p];
        let t1 = knots[n];
        if !(t1 > t0) {
            return Err(OnshapeGeometryError::UnsupportedCurve(
                "spline with an empty parameter range".into(),
            ));
        }
        Ok(Self {
            p,
            knots,
            n,
            pts,
            weights,
            t0,
            t1,
        })
    }

    fn eval(&self, t_in: f64) -> Vec3 {
        let t = t_in.clamp(self.t0, self.t1);
        let k = find_span(self.n - 1, self.p, t, &self.knots);
        let mut d: Vec<[f64; 4]> = (0..=self.p)
            .map(|j| {
                let i = k - self.p + j;
                let w = self.weights[i];
                let pt = self.pts[i];
                [pt.x * w, pt.y * w, pt.z * w, w]
            })
            .collect();
        for r in 1..=self.p {
            for j in (r..=self.p).rev() {
                let i = k - self.p + j;
                let den = self.knots[i + self.p - r + 1] - self.knots[i];
                let a = if den == 0.0 {
                    0.0
                } else {
                    (t - self.knots[i]) / den
                };
                let oma = 1.0 - a;
                let prev = d[j - 1];
                let cur = d[j];
                d[j] = [
                    oma * prev[0] + a * cur[0],
                    oma * prev[1] + a * cur[1],
                    oma * prev[2] + a * cur[2],
                    oma * prev[3] + a * cur[3],
                ];
            }
        }
        let last = d[self.p];
        Vec3 {
            x: last[0] / last[3],
            y: last[1] / last[3],
            z: last[2] / last[3],
        }
    }

    fn closest(&self, q: Vec3) -> f64 {
        const N: usize = 400;
        let span = self.t1 - self.t0;
        let mut best_t = self.t0;
        let mut best_d = f64::INFINITY;
        for i in 0..=N {
            let t = self.t0 + span * (i as f64) / (N as f64);
            let dist = self.eval(t).sub(q).norm();
            if dist < best_d {
                best_d = dist;
                best_t = t;
            }
        }
        let h = span / (N as f64);
        let mut lo = (best_t - h).max(self.t0);
        let mut hi = (best_t + h).min(self.t1);
        for _ in 0..60 {
            let m1 = lo + (hi - lo) * 0.382;
            let m2 = lo + (hi - lo) * 0.618;
            if self.eval(m1).sub(q).norm() < self.eval(m2).sub(q).norm() {
                hi = m2;
            } else {
                lo = m1;
            }
        }
        (lo + hi) * 0.5
    }
}

fn edge_points(edge: &Value, body: &ParsedBody<'_>) -> (Option<Vec3>, Option<Vec3>, Option<Vec3>) {
    let g = edge.get("geometry").filter(|v| v.is_object());
    let mut s = g
        .and_then(|g| g.get("startPoint"))
        .and_then(|v| parse_vec(v).ok());
    let mut e = g
        .and_then(|g| g.get("endPoint"))
        .and_then(|v| parse_vec(v).ok());
    let m = g
        .and_then(|g| g.get("midPoint"))
        .and_then(|v| parse_vec(v).ok());
    let vs: Vec<Vec3> = edge
        .get("vertices")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .filter_map(|id| body.vertices.get(id).copied())
                .collect()
        })
        .unwrap_or_default();
    if s.is_none() {
        s = vs.first().copied();
    }
    if e.is_none() {
        e = vs.last().copied();
    }
    (s, e, m)
}

fn is_closed_edge(edge: &Value, s: Option<Vec3>, e: Option<Vec3>) -> bool {
    let no_verts = edge
        .get("vertices")
        .and_then(Value::as_array)
        .is_none_or(|a| a.is_empty());
    if no_verts && s.is_none() {
        return true;
    }
    match (s, e) {
        (Some(sv), Some(ev)) => sv.sub(ev).norm() * M2MM < 1e-4,
        _ => false,
    }
}

fn ccw_from(a0: f64, a_mid: f64, a1: f64) -> bool {
    (a_mid - a0).rem_euclid(360.0) < (a1 - a0).rem_euclid(360.0)
}

fn circle_prim(
    curve: &Value,
    edge: &Value,
    s: Option<Vec3>,
    e: Option<Vec3>,
    m: Option<Vec3>,
    plane: &FacePlane,
) -> Result<ProjectedPrim, OnshapeGeometryError> {
    let c3 =
        parse_vec(curve.get("origin").ok_or_else(|| {
            OnshapeGeometryError::UnsupportedCurve("circle missing origin".into())
        })?)?;
    let r = curve.get("radius").and_then(Value::as_f64).unwrap_or(0.0) * M2MM;
    if r <= 0.0 || !r.is_finite() {
        return Err(OnshapeGeometryError::UnsupportedCurve(
            "circle without a positive radius".into(),
        ));
    }
    let nrm = curve
        .get("normal")
        .filter(|v| !v.is_null())
        .map(|v| parse_vec(v).and_then(Vec3::unit))
        .transpose()?;
    if let Some(nv) = nrm
        && nv.dot(plane.normal).abs() < PARALLEL
    {
        return Err(OnshapeGeometryError::UnsupportedCurve(
            "circle not in the face plane".into(),
        ));
    }
    let c = plane.p2(c3);
    if is_closed_edge(edge, s, e) {
        return Ok(ProjectedPrim {
            kind: "circle".into(),
            center: c,
            radius: r,
            a0: 0.0,
            a1: 0.0,
            pts: Vec::new(),
            reversed: false,
        });
    }
    let (Some(sv), Some(ev)) = (s, e) else {
        return Err(OnshapeGeometryError::UnsupportedCurve(
            "arc missing start/end point".into(),
        ));
    };
    let s2 = plane.p2(sv);
    let e2 = plane.p2(ev);
    let a0 = (s2[1] - c[1]).atan2(s2[0] - c[0]).to_degrees();
    let a1 = (e2[1] - c[1]).atan2(e2[0] - c[0]).to_degrees();
    let ccw = if let Some(mv) = m {
        let m2 = plane.p2(mv);
        let am = (m2[1] - c[1]).atan2(m2[0] - c[0]).to_degrees();
        ccw_from(a0, am, a1)
    } else {
        let about_n = edge
            .get("geometry")
            .and_then(|g| g.get("arcIsClockwise"))
            .and_then(Value::as_bool)
            .map(|cw| !cw)
            .unwrap_or(true);
        match nrm {
            Some(nv) => about_n == (nv.dot(plane.normal) > 0.0),
            None => about_n,
        }
    };
    if ccw {
        Ok(ProjectedPrim {
            kind: "arc".into(),
            center: c,
            radius: r,
            a0: a0.rem_euclid(360.0),
            a1: a1.rem_euclid(360.0),
            pts: Vec::new(),
            reversed: false,
        })
    } else {
        Ok(ProjectedPrim {
            kind: "arc".into(),
            center: c,
            radius: r,
            a0: a1.rem_euclid(360.0),
            a1: a0.rem_euclid(360.0),
            pts: Vec::new(),
            reversed: true,
        })
    }
}

fn ellipse_prim(
    curve: &Value,
    edge: &Value,
    s: Option<Vec3>,
    e: Option<Vec3>,
    m: Option<Vec3>,
    plane: &FacePlane,
) -> Result<ProjectedPrim, OnshapeGeometryError> {
    let c =
        parse_vec(curve.get("origin").ok_or_else(|| {
            OnshapeGeometryError::UnsupportedCurve("ellipse missing origin".into())
        })?)?;
    let n =
        parse_vec(curve.get("normal").ok_or_else(|| {
            OnshapeGeometryError::UnsupportedCurve("ellipse missing normal".into())
        })?)?
        .unit()?;
    let maj = parse_vec(curve.get("majorAxis").ok_or_else(|| {
        OnshapeGeometryError::UnsupportedCurve("ellipse missing majorAxis".into())
    })?)?
    .unit()?;
    let ra = curve
        .get("majorRadius")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let rb = curve
        .get("minorRadius")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    if ra <= 0.0 || rb <= 0.0 || !ra.is_finite() || !rb.is_finite() {
        return Err(OnshapeGeometryError::UnsupportedCurve(
            "ellipse without positive radii".into(),
        ));
    }
    let min_axis = n.cross(maj);
    let eval_2d = |t: f64| -> [f64; 2] {
        let p = c.add(maj.mul(ra * t.cos())).add(min_axis.mul(rb * t.sin()));
        plane.p2(p)
    };
    let par = |p: Vec3| -> f64 {
        let d = p.sub(c);
        (d.dot(min_axis) / rb).atan2(d.dot(maj) / ra)
    };
    if is_closed_edge(edge, s, e) {
        let pts = adaptive_sample(&eval_2d, 0.0, TAU, CHORD_TOL_MM, 8, 18);
        return Ok(ProjectedPrim {
            kind: "poly".into(),
            center: [0.0, 0.0],
            radius: 0.0,
            a0: 0.0,
            a1: 0.0,
            pts,
            reversed: false,
        });
    }
    let (Some(sv), Some(ev)) = (s, e) else {
        return Err(OnshapeGeometryError::UnsupportedCurve(
            "ellipse edge without end points".into(),
        ));
    };
    let t0 = par(sv);
    let t1 = par(ev);
    let forward = if let Some(mv) = m {
        (par(mv) - t0).rem_euclid(TAU) < (t1 - t0).rem_euclid(TAU)
    } else {
        true
    };
    let pts = if forward {
        adaptive_sample(
            &eval_2d,
            t0,
            t0 + (t1 - t0).rem_euclid(TAU),
            CHORD_TOL_MM,
            8,
            18,
        )
    } else {
        let mut p = adaptive_sample(
            &eval_2d,
            t1,
            t1 + (t0 - t1).rem_euclid(TAU),
            CHORD_TOL_MM,
            8,
            18,
        );
        p.reverse();
        p
    };
    Ok(ProjectedPrim {
        kind: "poly".into(),
        center: [0.0, 0.0],
        radius: 0.0,
        a0: 0.0,
        a1: 0.0,
        pts,
        reversed: false,
    })
}

fn spline_prim(
    curve: &Value,
    edge: &Value,
    s: Option<Vec3>,
    e: Option<Vec3>,
    m: Option<Vec3>,
    plane: &FacePlane,
) -> Result<ProjectedPrim, OnshapeGeometryError> {
    let sp = BSpline::from_json(curve)?;
    let (t0, t1) = if is_closed_edge(edge, s, e) {
        (sp.t0, sp.t1)
    } else {
        let (Some(sv), Some(ev)) = (s, e) else {
            return Err(OnshapeGeometryError::UnsupportedCurve(
                "spline edge without end points".into(),
            ));
        };
        let t0 = sp.closest(sv);
        let t1 = sp.closest(ev);
        let tol = CLOSE_TOL_MM / M2MM;
        if sp.eval(t0).sub(sv).norm() > tol || sp.eval(t1).sub(ev).norm() > tol {
            return Err(OnshapeGeometryError::UnsupportedCurve(
                "spline does not pass through edge end points".into(),
            ));
        }
        if let Some(mv) = m
            && sp.eval(sp.closest(mv)).sub(mv).norm() > tol
        {
            return Err(OnshapeGeometryError::UnsupportedCurve(
                "spline does not pass through edge midpoint".into(),
            ));
        }
        (t0, t1)
    };
    let rev = t1 < t0;
    let (a, b) = if rev { (t1, t0) } else { (t0, t1) };
    let eval_2d = |t: f64| plane.p2(sp.eval(t));
    let mut pts = adaptive_sample(&eval_2d, a, b, CHORD_TOL_MM, 8, 18);
    if rev {
        pts.reverse();
    }
    Ok(ProjectedPrim {
        kind: "poly".into(),
        center: [0.0, 0.0],
        radius: 0.0,
        a0: 0.0,
        a1: 0.0,
        pts,
        reversed: false,
    })
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum EdgeKind {
    Exact,
    Evaluated,
}

fn edge_to_prim(
    edge: &Value,
    body: &ParsedBody<'_>,
    plane: &FacePlane,
) -> Result<(ProjectedPrim, EdgeKind), OnshapeGeometryError> {
    let curve = edge
        .get("curve")
        .filter(|v| v.is_object())
        .unwrap_or(&Value::Null);
    let ctype = curve
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_uppercase();
    let (s, e, m) = edge_points(edge, body);
    match ctype.as_str() {
        "LINE" => {
            let (Some(sv), Some(ev)) = (s, e) else {
                return Err(OnshapeGeometryError::UnsupportedCurve(
                    "line without end points".into(),
                ));
            };
            Ok((
                ProjectedPrim {
                    kind: "line".into(),
                    center: [0.0, 0.0],
                    radius: 0.0,
                    a0: 0.0,
                    a1: 0.0,
                    pts: vec![plane.p2(sv), plane.p2(ev)],
                    reversed: false,
                },
                EdgeKind::Exact,
            ))
        }
        "CIRCLE" => Ok((circle_prim(curve, edge, s, e, m, plane)?, EdgeKind::Exact)),
        "ELLIPSE" => Ok((
            ellipse_prim(curve, edge, s, e, m, plane)?,
            EdgeKind::Evaluated,
        )),
        "BCURVE" => Ok((
            spline_prim(curve, edge, s, e, m, plane)?,
            EdgeKind::Evaluated,
        )),
        other => Err(OnshapeGeometryError::UnsupportedCurve(format!(
            "unsupported curve type '{other}'"
        ))),
    }
}

fn chain_prims(prims: Vec<ProjectedPrim>) -> Vec<ProjectedPrim> {
    if prims.len() <= 1 {
        return prims;
    }
    let mut rest = prims;
    let mut out = vec![rest.remove(0)];
    if !rest.is_empty() {
        let min_end = rest
            .iter()
            .map(|q| dist2(out[0].end(), q.start()).min(dist2(out[0].end(), q.end())))
            .fold(f64::INFINITY, f64::min);
        let min_start = rest
            .iter()
            .map(|q| dist2(out[0].start(), q.start()).min(dist2(out[0].start(), q.end())))
            .fold(f64::INFINITY, f64::min);
        if min_end > min_start {
            out[0].flip();
        }
    }
    while !rest.is_empty() {
        let end = out.last().unwrap().end();
        let mut best_i = 0usize;
        let mut best_d = f64::INFINITY;
        let mut best_flip = false;
        for (i, q) in rest.iter().enumerate() {
            let ds = dist2(end, q.start());
            if ds < best_d {
                best_i = i;
                best_d = ds;
                best_flip = false;
            }
            let de = dist2(end, q.end());
            if de < best_d {
                best_i = i;
                best_d = de;
                best_flip = true;
            }
        }
        let mut q = rest.remove(best_i);
        if best_flip {
            q.flip();
        }
        out.push(q);
    }
    out
}

fn project_planar_face(
    body: &ParsedBody<'_>,
    face: &PlanarFaceData<'_>,
) -> Result<(ProjectedLoop, Vec<ProjectedLoop>, usize, usize, f64, f64), OnshapeGeometryError> {
    let mut loops: Vec<(ProjectedLoop, bool)> = Vec::new();
    let mut exact_edges = 0usize;
    let tessellated_edges = 0usize;

    for raw in &face.loops {
        let Some(coedges) = raw.get("coedges").and_then(Value::as_array) else {
            continue;
        };
        let mut prims = Vec::new();
        for co in coedges {
            let Some(eid) = co.get("edgeId").and_then(Value::as_str) else {
                continue;
            };
            let Some(edge) = body.edges.get(eid) else {
                continue;
            };
            match edge_to_prim(edge, body, &face.plane) {
                Ok((prim, kind)) => {
                    if kind == EdgeKind::Exact {
                        exact_edges += 1;
                    }
                    prims.push(prim);
                }
                Err(err) => return Err(err),
            }
        }
        if !prims.is_empty() {
            let chained = chain_prims(prims);
            let is_outer = raw.get("isOuter").and_then(Value::as_bool).unwrap_or(false);
            loops.push((ProjectedLoop { prims: chained }, is_outer));
        }
    }

    if loops.is_empty() {
        return Err(OnshapeGeometryError::InvalidJson(format!(
            "face '{}' has no edges",
            face.id
        )));
    }

    let outer_idx = if let Some(idx) = loops.iter().position(|(_, is_outer)| *is_outer) {
        idx
    } else {
        loops
            .iter()
            .enumerate()
            .max_by(|(_, (a, _)), (_, (b, _))| {
                let ba = a.bbox();
                let bb = b.bbox();
                let aa = (ba[2] - ba[0]) * (ba[3] - ba[1]);
                let ab = (bb[2] - bb[0]) * (bb[3] - bb[1]);
                aa.partial_cmp(&ab).unwrap_or(std::cmp::Ordering::Equal)
            })
            .map(|(i, _)| i)
            .unwrap_or(0)
    };

    let b = loops[outer_idx].0.bbox();
    let x0 = b[0];
    let y0 = b[1];
    let width = b[2] - b[0];
    let height = b[3] - b[1];

    for (lp, _) in &mut loops {
        for p in &mut lp.prims {
            p.translate(-x0, -y0);
        }
    }

    let outer = loops.remove(outer_idx).0;
    let holes = loops.into_iter().map(|(lp, _)| lp).collect();
    Ok((outer, holes, exact_edges, tessellated_edges, width, height))
}

fn format_face_label(normal: Vec3, width_mm: f64, height_mm: f64) -> String {
    format!(
        "{} {:.0} x {:.0} mm",
        direction_name(normal),
        width_mm.round_ties_even(),
        height_mm.round_ties_even()
    )
}

pub fn parse_body_response(json: &Value, body_id: &str) -> Result<Value, OnshapeGeometryError> {
    let bodies = json
        .get("bodies")
        .and_then(Value::as_array)
        .ok_or_else(|| OnshapeGeometryError::InvalidJson("missing 'bodies' array".into()))?;
    let objs: Vec<&Value> = bodies.iter().filter(|b| b.is_object()).collect();
    if objs.is_empty() {
        return Err(OnshapeGeometryError::NoPlanarFaces(body_id.to_string()));
    }
    if !body_id.is_empty()
        && let Some(hit) = objs
            .iter()
            .find(|b| b.get("id").and_then(Value::as_str) == Some(body_id))
    {
        return Ok((*hit).clone());
    }
    if let Some(solid) = objs.iter().find(|b| {
        let t = b
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("SOLID")
            .to_ascii_uppercase();
        t == "SOLID" || t.is_empty()
    }) {
        return Ok((*solid).clone());
    }
    Ok(objs[0].clone())
}

pub fn group_planar_faces(body_json: &Value) -> Result<Vec<FaceCandidate>, OnshapeGeometryError> {
    let body_val = unwrap_body(body_json)?;
    let body = parse_body_obj(body_val);
    if body.planar.is_empty() {
        return Err(OnshapeGeometryError::NoPlanarFaces(body.id));
    }

    // Group planar faces into coplanar-normal sides to flag recessed pocket / raised boss faces.
    let mut sides: Vec<(Vec3, Vec<usize>)> = Vec::new();
    for (idx, f) in body.planar.iter().enumerate() {
        if let Some((_, members)) = sides
            .iter_mut()
            .find(|(n, _)| n.dot(f.plane.normal) > PARALLEL)
        {
            members.push(idx);
        } else {
            sides.push((f.plane.normal, vec![idx]));
        }
    }

    let mut is_pocket = vec![false; body.planar.len()];
    let mut is_boss = vec![false; body.planar.len()];
    for (_, members) in &sides {
        if members.len() <= 1 {
            continue;
        }
        let top = members
            .iter()
            .map(|&i| body.planar[i].offset())
            .fold(f64::NEG_INFINITY, f64::max);
        let max_area = members
            .iter()
            .map(|&i| body.planar[i].area_m2)
            .fold(0.0_f64, f64::max);
        let has_recess = members
            .iter()
            .any(|&i| top - body.planar[i].offset() > 1e-7);
        for &i in members {
            let f = &body.planar[i];
            if top - f.offset() > 1e-7 && f.area_m2 < max_area {
                is_pocket[i] = true;
            } else if has_recess && (top - f.offset()).abs() <= 1e-7 && f.area_m2 < max_area {
                is_boss[i] = true;
            }
        }
    }

    let mut out = Vec::with_capacity(body.planar.len());
    for (i, f) in body.planar.iter().enumerate() {
        let (width_mm, height_mm) = match project_planar_face(&body, f) {
            Ok((_, _, _, _, w, h)) => (w, h),
            Err(_) => {
                // Fallback to axis-aligned 3D bounding box span if curve unsupported
                let raw_face = body
                    .faces
                    .iter()
                    .find(|rf| rf.get("id").and_then(Value::as_str) == Some(f.id.as_str()));
                raw_face
                    .and_then(|rf| rf.get("box"))
                    .and_then(|bx| {
                        let min_c = parse_vec(bx.get("minCorner")?).ok()?;
                        let max_c = parse_vec(bx.get("maxCorner")?).ok()?;
                        let a = f.plane.p2(min_c);
                        let b = f.plane.p2(max_c);
                        Some(((b[0] - a[0]).abs(), (b[1] - a[1]).abs()))
                    })
                    .unwrap_or((0.0, 0.0))
            }
        };
        let label = format_face_label(f.plane.normal, width_mm, height_mm);
        out.push(FaceCandidate {
            face_id: f.id.clone(),
            label,
            plane: f.plane.clone(),
            area_mm2: f.area_m2 * M2MM * M2MM,
            width_mm,
            height_mm,
            loop_count: f.loops.len(),
            is_pocket: is_pocket[i],
            is_boss: is_boss[i],
        });
    }
    Ok(out)
}

pub fn choose_profile_face(
    candidates: &[FaceCandidate],
) -> Result<(usize, String), OnshapeGeometryError> {
    if candidates.is_empty() {
        return Err(OnshapeGeometryError::NoPlanarFaces(String::new()));
    }

    struct SideGroup {
        normal: Vec3,
        indices: Vec<usize>,
        area: f64,
        features: usize,
    }

    let mut sides: Vec<SideGroup> = Vec::new();
    for (i, c) in candidates.iter().enumerate() {
        if let Some(s) = sides
            .iter_mut()
            .find(|s| s.normal.dot(c.plane.normal) > PARALLEL)
        {
            s.indices.push(i);
        } else {
            sides.push(SideGroup {
                normal: c.plane.normal,
                indices: vec![i],
                area: 0.0,
                features: 0,
            });
        }
    }

    for s in &mut sides {
        let areas: Vec<f64> = s.indices.iter().map(|&i| candidates[i].area_mm2).collect();
        s.area = py312_fsum(areas);
        let top = s
            .indices
            .iter()
            .map(|&i| candidates[i].plane.origin_m.dot(candidates[i].plane.normal))
            .fold(f64::NEG_INFINITY, f64::max);
        s.features = s
            .indices
            .iter()
            .filter(|&&i| {
                let c = &candidates[i];
                let off = c.plane.origin_m.dot(c.plane.normal);
                (top - off > 1e-7) || c.is_pocket || c.is_boss
            })
            .count();
    }

    sides.sort_by(|a, b| {
        b.area
            .partial_cmp(&a.area)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let best_area = sides[0].area;
    let mut ties: Vec<&SideGroup> = sides
        .iter()
        .filter(|s| best_area - s.area <= TIE_REL * best_area)
        .collect();

    let (chosen_side, reason) = if ties.len() > 1 {
        let max_feats = ties.iter().map(|s| s.features).max().unwrap_or(0);
        ties.retain(|s| s.features == max_feats);
        if ties.len() == 1 {
            (ties[0], "auto: the side with pockets / bosses".to_string())
        } else {
            let best = ties
                .into_iter()
                .min_by_key(|s| pref_rank(s.normal))
                .unwrap();
            let reason = format!("auto: symmetric, {}", direction_name(best.normal));
            (best, reason)
        }
    } else {
        (&sides[0], "auto: largest flat side".to_string())
    };

    let mut best_idx = chosen_side.indices[0];
    let mut best_face_area = candidates[best_idx].area_mm2;
    for &idx in &chosen_side.indices[1..] {
        if candidates[idx].area_mm2 > best_face_area {
            best_face_area = candidates[idx].area_mm2;
            best_idx = idx;
        }
    }
    Ok((best_idx, reason))
}

pub fn compute_plane_thickness_mm(
    chosen: &FaceCandidate,
    all_faces: &[FaceCandidate],
) -> Option<f64> {
    let mut opp: Option<&FaceCandidate> = None;
    for f in all_faces {
        if f.plane.normal.dot(chosen.plane.normal) < -PARALLEL
            && opp.is_none_or(|cur| f.area_mm2 > cur.area_mm2)
        {
            opp = Some(f);
        }
    }
    let opp = opp?;
    Some(
        chosen
            .plane
            .origin_m
            .sub(opp.plane.origin_m)
            .dot(chosen.plane.normal)
            .abs()
            * M2MM,
    )
}

/// Fallback thickness calculation from mass-properties volume (`volume_m3 / area_m2 * 1000`).
pub fn compute_volume_thickness_mm(chosen: &FaceCandidate, volume_m3: Option<f64>) -> Option<f64> {
    let vol = volume_m3?;
    if vol <= 0.0 || chosen.area_mm2 <= 0.0 || !vol.is_finite() {
        return None;
    }
    let area_m2 = chosen.area_mm2 / (M2MM * M2MM);
    Some((vol / area_m2) * M2MM)
}

pub fn project_face_to_2d(
    body_json: &Value,
    face_id: &str,
) -> Result<(ProjectedLoop, Vec<ProjectedLoop>, usize, usize), OnshapeGeometryError> {
    let body_val = unwrap_body(body_json)?;
    let body = parse_body_obj(body_val);
    let face = body
        .planar
        .iter()
        .find(|f| f.id == face_id)
        .ok_or_else(|| OnshapeGeometryError::NoPlanarFaces(face_id.to_string()))?;
    let (outer, holes, exact_edges, tessellated_edges, _, _) = project_planar_face(&body, face)?;
    Ok((outer, holes, exact_edges, tessellated_edges))
}

pub fn extract_profile(
    body_response: &Value,
    body_id: &str,
) -> Result<ExtrudedProfile, OnshapeGeometryError> {
    let body_val = if body_response.get("bodies").is_some() {
        parse_body_response(body_response, body_id)?
    } else if body_response.get("faces").is_some() {
        body_response.clone()
    } else {
        return Err(OnshapeGeometryError::InvalidJson(
            "expected BTExportModelBodiesResponse or body object".into(),
        ));
    };

    let candidates = group_planar_faces(&body_val)?;
    let (chosen_idx, choice_reason) = choose_profile_face(&candidates)?;
    let chosen = &candidates[chosen_idx];
    let plane_thickness_mm = compute_plane_thickness_mm(chosen, &candidates);

    let (outer, holes, exact_edges, tessellated_edges) =
        project_face_to_2d(&body_val, &chosen.face_id)?;

    let resolved_body_id = body_val
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(body_id)
        .to_string();

    Ok(ExtrudedProfile {
        body_id: resolved_body_id,
        chosen_face_id: chosen.face_id.clone(),
        face_label: chosen.label.clone(),
        choice_reason,
        planar_face_count: candidates.len(),
        plane_thickness_mm,
        exact_edges,
        tessellated_edges,
        outer,
        holes,
    })
}
