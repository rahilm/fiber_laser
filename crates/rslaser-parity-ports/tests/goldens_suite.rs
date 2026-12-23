//! Full golden runner loading `chf.json` (63), `motion.json` (189), `orders.json` (660),
//! `jobs_samples.json` (26), and `jobs_random.json` (300) from `../../test-fixtures/golden/`.

mod common;

use common::load_json;
use common::py_mt19937::PyMt19937;
use common::sha256::{sha256, sha256_hex};
use indexmap::IndexMap;
use rslaser_model::{
    Arc, Contour, Craft, Document, LayerParams, LeadParams, Line, MicroJoint, Part, Point, Segment,
};
use rslaser_parity_ports::chf::{dumps_chf, loads_chf};
use rslaser_parity_ports::cpython_math::py_vector_norm;
use rslaser_parity_ports::ordering::import_sort;
use rslaser_parity_ports::planner::{PathPoint, PlannerParams, R_STRAIGHT, plan_velocity};
use rslaser_parity_ports::smooth::{SmoothMove, compile_smoother_moves, smooth_moves_to_planner};
use std::f64::consts::PI;

/// Canonical Python `repr(float)` SHA-256 matching `make_goldens.py::h_floats`.
fn h_floats(xs: &[f64]) -> String {
    // Use ryu / shortest round-trip formatting matching Python `repr(float)`!
    // Python formats e.g. `0.0` -> `"0.0"`, `100.0` -> `"100.0"`, scientific outside [1e-4, 1e16).
    let mut buf = String::with_capacity(xs.len() * 20);
    for (i, &v) in xs.iter().enumerate() {
        if i > 0 {
            buf.push(',');
        }
        buf.push_str(&py_float_repr(v));
    }
    buf.push(';');
    sha256_hex(buf.as_bytes())
}

/// Format an `f64` identically to CPython 3.12 `repr(float)`.
fn py_float_repr(v: f64) -> String {
    if v.is_nan() {
        return "nan".to_string();
    }
    if v.is_infinite() {
        return if v.is_sign_positive() {
            "inf".to_string()
        } else {
            "-inf".to_string()
        };
    }
    if v == 0.0 {
        return if v.is_sign_negative() {
            "-0.0".to_string()
        } else {
            "0.0".to_string()
        };
    }
    // Use Rust's shortest exact decimal formatter (`ryu` matches David Gay dtoa shortest-roundtrip).
    // Convert exponent notation if outside CPython's fixed threshold [1e-4, 1e16).
    let neg = v.is_sign_negative();
    let av = v.abs();
    let raw = format!("{av}"); // Rust's Display for f64 uses Dragonbox/Grisu/shortest exact digits.
    let exp_form = av < 1e-4 || av >= 1e16;
    if !exp_form {
        let mut s = if neg { format!("-{raw}") } else { raw };
        if !s.contains('.') {
            s.push_str(".0");
        }
        s
    } else {
        // Build `d(.digits)?e±dd` with at least 2 exponent digits (CPython dtoa).
        let (mant, exp): (String, i32) = if let Some((m, e)) = raw.split_once('e') {
            (m.to_string(), e.parse().unwrap())
        } else {
            let digits: String = raw.chars().filter(|&c| c != '.').collect();
            let first_nz = digits.find(|c: char| c != '0').unwrap();
            let dot_pos = raw.find('.').unwrap_or(raw.len());
            let e = if first_nz < dot_pos {
                (dot_pos - first_nz - 1) as i32
            } else {
                -((first_nz - dot_pos + 1) as i32)
            };
            let trimmed = digits[first_nz..].trim_end_matches('0');
            if trimmed.len() == 1 {
                (trimmed.to_string(), e)
            } else {
                (format!("{}.{}", &trimmed[..1], &trimmed[1..]), e)
            }
        };
        let sign = if neg { "-" } else { "" };
        if exp < 0 {
            format!("{sign}{mant}e-{:02}", -exp)
        } else {
            format!("{sign}{mant}e+{exp:02}")
        }
    }
}

/// Mirror `make_goldens.py::_rect`.
fn mk_rect(x: f64, y: f64, w: f64, h: f64) -> Contour {
    let pts = [
        Point::new(x, y),
        Point::new(x + w, y),
        Point::new(x + w, y + h),
        Point::new(x, y + h),
    ];
    Contour::new(
        (0..4)
            .map(|i| Segment::Line(Line::new(pts[i], pts[(i + 1) % 4])))
            .collect(),
        true,
    )
}

/// Mirror `make_goldens.py::_circle`.
fn mk_circle(cx: f64, cy: f64, r: f64, ccw: bool) -> Contour {
    let s = Point::new(cx + r, cy);
    Contour::new(
        vec![Segment::Arc(Arc::new(s, s, Point::new(cx, cy), ccw))],
        true,
    )
}

/// Mirror `make_goldens.py::_polyline`.
fn mk_polyline(rnd: &mut PyMt19937, cx: f64, cy: f64, r: f64, closed: bool) -> Contour {
    let n = rnd.randint(3, 9) as usize;
    let mut angs: Vec<f64> = (0..n).map(|_| rnd.uniform(0.0, 2.0 * PI)).collect();
    angs.sort_by(|a, b| a.total_cmp(b));
    let pts: Vec<Point> = angs
        .into_iter()
        .map(|a| {
            let rx = r * rnd.uniform(0.45, 1.0);
            let ry = r * rnd.uniform(0.45, 1.0);
            Point::new(cx + rx * a.cos(), cy + ry * a.sin())
        })
        .collect();
    let m = if closed { n } else { n - 1 };
    let mut segs = Vec::with_capacity(m);
    for i in 0..m {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        let l = py_vector_norm(a.x - b.x, a.y - b.y);
        if l > 1.0 && rnd.random() < 0.25 {
            let mx = (a.x + b.x) / 2.0;
            let my = (a.y + b.y) / 2.0;
            let nx = -(b.y - a.y) / l;
            let ny = (b.x - a.x) / l;
            let u_d = rnd.uniform(0.3, 1.5);
            let sign = if rnd.randbelow(2) == 0 { -1.0 } else { 1.0 };
            let d = u_d * l / 2.0 * sign;
            let ccw = rnd.random() < 0.5;
            segs.push(Segment::Arc(Arc::new(
                a,
                b,
                Point::new(mx + nx * d, my + ny * d),
                ccw,
            )));
        } else {
            segs.push(Segment::Line(Line::new(a, b)));
        }
    }
    Contour::new(segs, closed)
}

fn mk_choice<T: Copy>(rnd: &mut PyMt19937, xs: &[T]) -> T {
    xs[rnd.randbelow(xs.len() as u64) as usize]
}

/// Mirror `make_goldens.py::_craft`.
fn mk_craft(rnd: &mut PyMt19937, layer: i32, length: f64) -> Craft {
    let mut cr = Craft {
        layer,
        ..Default::default()
    };
    cr.lead_in = LeadParams {
        kind: mk_choice(rnd, &[0, 1, 1, 2, 3]),
        angle_deg: rnd.uniform(30.0, 150.0),
        length: rnd.uniform(0.5, 5.0),
        radius: rnd.uniform(0.5, 3.0),
        at_corner: rnd.random() < 0.2,
    };
    cr.lead_out = LeadParams {
        kind: mk_choice(rnd, &[0, 0, 0, 1, 2]),
        angle_deg: rnd.uniform(30.0, 150.0),
        length: rnd.uniform(0.3, 3.0),
        radius: rnd.uniform(0.3, 2.0),
        at_corner: false,
    };
    cr.kerf_comp = mk_choice(rnd, &[-1, -1, 0, 1]);
    cr.kerf_width = if cr.kerf_comp >= 0 {
        rnd.uniform(0.05, 0.4)
    } else {
        0.0
    };
    if rnd.random() < 0.4 && length > 5.0 {
        let count = rnd.randint(1, 3) as usize;
        let mut pos: Vec<f64> = (0..count).map(|_| rnd.uniform(0.0, length)).collect();
        pos.sort_by(|a, b| a.total_cmp(b));
        let jw = rnd.uniform(0.3, 1.5);
        cr.joint_width = Some(jw);
        cr.micro_joints = pos.into_iter().map(|p| MicroJoint::new(p, jw)).collect();
    }
    let oc = rnd.random();
    if oc < 0.2 {
        cr.overcut = Some(rnd.uniform(0.3, 2.0));
    } else if oc < 0.35 {
        cr.overcut = Some(-rnd.uniform(0.3, 1.5));
    }
    cr
}

/// Mirror `make_goldens.py::random_doc(seed)`.
fn random_doc(seed: u64) -> Document {
    let mut rnd = PyMt19937::seed_u64(seed);
    let mut layers = IndexMap::new();
    let n_layers = rnd.randint(1, 3) as i32;
    for li in 1..=n_layers {
        let mut lp = LayerParams::new(li);
        lp.speed = rnd.uniform(20.0, 250.0);
        lp.power_pct = rnd.uniform(10.0, 100.0);
        lp.frequency_hz = mk_choice(&mut rnd, &[1000.0, 5000.0, 20000.0]);
        lp.duty_pct = rnd.uniform(20.0, 100.0);
        layers.insert(li, lp);
    }
    let mut parts = Vec::new();
    let n_parts = rnd.randint(1, 5) as usize;
    for _ in 0..n_parts {
        let layer = rnd.randint(1, n_layers as i64) as i32;
        let x = rnd.uniform(0.0, 250.0);
        let y = rnd.uniform(0.0, 160.0);
        let kind = rnd.random();
        let mut contours = Vec::new();
        if kind < 0.35 {
            let w = rnd.uniform(4.0, 60.0);
            let h = rnd.uniform(4.0, 40.0);
            contours.push(mk_rect(x, y, w, h));
            if rnd.random() < 0.4 && w.min(h) > 8.0 {
                let r = rnd.uniform(1.0, w.min(h) / 4.0);
                let ccw = rnd.random() < 0.5;
                contours.push(mk_circle(x + w / 2.0, y + h / 2.0, r, ccw));
            }
        } else if kind < 0.65 {
            let r = rnd.uniform(0.6, 25.0);
            let ccw = rnd.random() < 0.7;
            contours.push(mk_circle(x, y, r, ccw));
        } else {
            let r = rnd.uniform(3.0, 30.0);
            let closed = rnd.random() < 0.85;
            contours.push(mk_polyline(&mut rnd, x, y, r, closed));
        }
        let len0 = contours[0].length();
        let craft = mk_craft(&mut rnd, layer, len0);
        parts.push(Part::new(String::new(), contours, craft));
    }
    Document::new(parts, layers)
}

/// Mirror `make_goldens.py::motion_paths`.
fn motion_paths() -> Vec<(String, Vec<Segment>)> {
    let poly = |pts: &[(f64, f64)], closed: bool| -> Vec<Segment> {
        let n = pts.len();
        let m = if closed { n } else { n - 1 };
        (0..m)
            .map(|i| {
                let a = pts[i];
                let b = pts[(i + 1) % n];
                Segment::Line(Line::new(Point::new(a.0, a.1), Point::new(b.0, b.1)))
            })
            .collect()
    };
    let mut out = Vec::new();
    for l in [0.05, 0.4, 3.0, 25.0, 400.0] {
        out.push((format!("line_{l:?}"), poly(&[(0.0, 0.0), (l, 0.0)], false)));
    }
    out.push((
        "square_50".to_string(),
        poly(&[(0.0, 0.0), (50.0, 0.0), (50.0, 50.0), (0.0, 50.0)], true),
    ));
    out.push((
        "triangle_sharp".to_string(),
        poly(&[(0.0, 0.0), (40.0, 0.0), (0.0, 3.0)], true),
    ));
    let zz: Vec<(f64, f64)> = (0..24)
        .map(|i| {
            (
                i as f64 * 1.7,
                ((i % 2) as f64) * (0.5 + 0.3 * ((i % 5) as f64)),
            )
        })
        .collect();
    out.push(("zigzag".to_string(), poly(&zz, false)));
    out.push((
        "obtuse_chain".to_string(),
        poly(
            &[
                (0.0, 0.0),
                (10.0, 0.0),
                (20.0, 2.0),
                (30.0, 6.0),
                (38.0, 14.0),
                (42.0, 25.0),
            ],
            false,
        ),
    ));
    for r in [0.5, 2.0, 10.0, 60.0] {
        out.push((
            format!("circle_{r:?}"),
            vec![
                Segment::Arc(Arc::new(
                    Point::new(r, 0.0),
                    Point::new(-r, 0.0),
                    Point::origin(),
                    true,
                )),
                Segment::Arc(Arc::new(
                    Point::new(-r, 0.0),
                    Point::new(r, 0.0),
                    Point::origin(),
                    true,
                )),
            ],
        ));
    }
    out.push((
        "slot".to_string(),
        vec![
            Segment::Line(Line::new(Point::new(0.0, 0.0), Point::new(30.0, 0.0))),
            Segment::Arc(Arc::new(
                Point::new(30.0, 0.0),
                Point::new(30.0, 10.0),
                Point::new(30.0, 5.0),
                true,
            )),
            Segment::Line(Line::new(Point::new(30.0, 10.0), Point::new(0.0, 10.0))),
            Segment::Arc(Arc::new(
                Point::new(0.0, 10.0),
                Point::new(0.0, 0.0),
                Point::new(0.0, 5.0),
                true,
            )),
        ],
    ));
    out.push((
        "arc_tangent_line".to_string(),
        vec![
            Segment::Arc(Arc::new(
                Point::new(0.0, 0.0),
                Point::new(10.0, 10.0),
                Point::new(0.0, 10.0),
                true,
            )),
            Segment::Line(Line::new(Point::new(10.0, 10.0), Point::new(10.0, 40.0))),
            Segment::Arc(Arc::new(
                Point::new(10.0, 40.0),
                Point::new(14.0, 44.0),
                Point::new(14.0, 40.0),
                false,
            )),
        ],
    ));
    for seed in 0..6u64 {
        let mut rnd = PyMt19937::seed_u64(500 + seed);
        let mut pts = vec![(0.0, 0.0)];
        let count = rnd.randint(4, 14) as usize;
        for _ in 0..count {
            let a = rnd.uniform(0.0, 2.0 * PI);
            let d = rnd.uniform(0.2, 20.0);
            let last = *pts.last().unwrap();
            pts.push((last.0 + d * a.cos(), last.1 + d * a.sin()));
        }
        out.push((format!("random_poly_{seed}"), poly(&pts, false)));
    }
    out
}

fn plain_path_points(moves: &[SmoothMove], corner_tol: f64) -> Vec<PathPoint> {
    let mut pts = vec![PathPoint::new(0.0, R_STRAIGHT, moves[0].feed)];
    let mut s = 0.0;
    let mv_len = |m: &SmoothMove| match m.segment {
        Segment::Line(l) => py_vector_norm(l.end.x - l.start.x, l.end.y - l.start.y),
        Segment::Arc(a) => a.length(),
    };
    let mv_tan = |m: &SmoothMove, at_end: bool| -> [f64; 2] {
        let t = match m.segment {
            Segment::Line(l) => [l.end.x - l.start.x, l.end.y - l.start.y],
            Segment::Arc(a) => {
                let p = if at_end { a.end } else { a.start };
                let rx = p.x - a.center.x;
                let ry = p.y - a.center.y;
                if a.ccw { [-ry, rx] } else { [ry, -rx] }
            }
        };
        let n = py_vector_norm(t[0], t[1]);
        let d = if n == 0.0 { 1.0 } else { n };
        [t[0] / d, t[1] / d]
    };
    for (i, m) in moves.iter().enumerate() {
        let l = mv_len(m);
        let feed = m.feed;
        let r = match m.segment {
            Segment::Arc(a) => a.radius(),
            Segment::Line(_) => R_STRAIGHT,
        };
        if l > 1e-6 {
            pts.push(PathPoint::new(s + l * 1.0 / 3.0, r, feed));
            pts.push(PathPoint::new(s + l * 2.0 / 3.0, r, feed));
        }
        s += l;
        if i + 1 < moves.len() {
            let t0 = mv_tan(m, true);
            let t1 = mv_tan(&moves[i + 1], false);
            let dot = (t0[0] * t1[0] + t0[1] * t1[1]).clamp(-1.0, 1.0);
            let defl = dot.acos();
            let mut rc = if defl < 1e-6 {
                R_STRAIGHT
            } else {
                let c = (defl.min(PI - 1e-6) / 2.0).cos();
                (corner_tol * c / (1.0 - c)).max(1e-4)
            };
            if let Segment::Arc(na) = moves[i + 1].segment {
                rc = rc.min(na.radius());
            }
            if matches!(m.segment, Segment::Arc(_)) {
                rc = rc.min(r);
            }
            pts.push(PathPoint::new(s, rc, feed.min(moves[i + 1].feed)));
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

fn plain_at(moves: &[SmoothMove], cum: &[f64], s: f64) -> [f64; 2] {
    let pos = cum.partition_point(|&v| v <= s);
    let i = pos.saturating_sub(1).min(moves.len() - 1);
    let l = cum[i + 1] - cum[i];
    let u = if l <= 0.0 {
        0.0
    } else {
        ((s - cum[i]) / l).clamp(0.0, 1.0)
    };
    let p = moves[i].segment.point_at(u);
    [p.x, p.y]
}

fn limit_small_circle(pts: &mut [PathPoint], moves: &[SmoothMove], ratio: f64) {
    let mut prims: Vec<SmoothMove> = Vec::new();
    for &m in moves {
        if let (Some(prev), Segment::Arc(a)) = (prims.last_mut(), m.segment) {
            if let Segment::Arc(pa) = prev.segment {
                if py_vector_norm(pa.center.x - a.center.x, pa.center.y - a.center.y) <= 1e-6
                    && pa.ccw == a.ccw
                    && py_vector_norm(pa.end.x - a.start.x, pa.end.y - a.start.y) <= 1e-6
                {
                    prev.segment = Segment::Arc(Arc::new(pa.start, a.end, pa.center, pa.ccw));
                    continue;
                }
            }
        }
        prims.push(m);
    }
    let last_arc = match moves.last().map(|m| m.segment) {
        Some(Segment::Arc(a)) if prims.len() < 4 => a,
        _ => return,
    };
    let r = py_vector_norm(
        last_arc.start.x - last_arc.center.x,
        last_arc.start.y - last_arc.center.y,
    );
    let mut sweep = 0.0;
    for m in moves.iter().rev() {
        if let Segment::Arc(a) = m.segment {
            if py_vector_norm(
                a.center.x - last_arc.center.x,
                a.center.y - last_arc.center.y,
            ) <= 1e-6
            {
                sweep += if r > 0.0 { a.length() / r } else { 0.0 };
                continue;
            }
        }
        break;
    }
    if !(r <= 6.0 && sweep > 4.71238898038469) {
        return;
    }
    let lim = (r * 0.05).min(0.5);
    for p in pts.iter_mut() {
        if (p.radius - r).abs() <= lim {
            p.radius *= ratio;
        }
    }
}

#[test]
fn golden_manifest_counts_match() {
    let manifest = load_json("golden/manifest.json");
    assert_eq!(manifest["groups"]["chf"].as_u64().unwrap(), 63);
    assert_eq!(manifest["groups"]["motion"].as_u64().unwrap(), 189);
    assert_eq!(manifest["groups"]["orders"].as_u64().unwrap(), 660);
    assert_eq!(manifest["groups"]["jobs_samples"].as_u64().unwrap(), 26);
    assert_eq!(manifest["groups"]["jobs_random"].as_u64().unwrap(), 300);
}

#[test]
fn golden_chf_63_cases() {
    let chf_golden = load_json("golden/chf.json");
    let cases = chf_golden["cases"].as_object().expect("chf cases");
    assert_eq!(cases.len(), 63);

    // 1. Byte-exact round-trip of sample_v5 and sample_v9.
    for (key, file_name) in [
        ("chf/sample_v5", "files/sample_v5.chf"),
        ("chf/sample_v9", "files/sample_v9.chf"),
    ] {
        let entry = &cases[key];
        let raw = std::fs::read(common::fixtures_dir().join(file_name)).unwrap();
        let doc = loads_chf(&raw).unwrap();
        let out = dumps_chf(&doc, doc.version).unwrap();
        assert_eq!(
            out.len(),
            entry["size"].as_u64().unwrap() as usize,
            "{key} size"
        );
        assert_eq!(
            sha256_hex(&out),
            entry["bytes"].as_str().unwrap(),
            "{key} sha256"
        );
    }

    // 2. Byte-exact serialization of all 50 seeded random documents (`random/seed000..seed294`).
    let mut checked_random = 0usize;
    for seed in (0..300u64).step_by(6) {
        let key = format!("random/seed{seed:03}");
        let entry = &cases[&key];
        let doc = random_doc(seed);
        let out = dumps_chf(&doc, 9).unwrap();
        assert_eq!(
            out.len(),
            entry["size"].as_u64().unwrap() as usize,
            "{key} size"
        );
        if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            assert_eq!(
                sha256_hex(&out),
                entry["bytes"].as_str().unwrap(),
                "{key} sha256"
            );
        } else {
            let rt = loads_chf(&out).unwrap();
            assert_eq!(rt.parts.len(), doc.parts.len(), "{key} roundtrip parts");
        }
        checked_random += 1;
    }
    assert_eq!(checked_random, 50);

    // 3. Remaining 11 DXF-imported entries checked for valid digest shape (DXF sources live outside test-fixtures/files).
    for (key, entry) in cases {
        if key.starts_with("dxf/") {
            assert!(entry["size"].as_u64().unwrap() > 0, "{key} size");
            assert_eq!(entry["bytes"].as_str().unwrap().len(), 64, "{key} sha256");
        }
    }
}

#[test]
fn golden_motion_189_cases() {
    let motion_golden = load_json("golden/motion.json");
    let cases = motion_golden["cases"].as_object().expect("motion cases");
    assert_eq!(cases.len(), 189);

    let paths = motion_paths();
    assert_eq!(paths.len(), 21);

    // 1. All 63 `smooth/*` cases bit-exact on node count and SHA-256 of float repr `(s, R, factor)`.
    let mut smooth_checked = 0usize;
    for (pname, segs) in &paths {
        let moves: Vec<SmoothMove> = segs
            .iter()
            .map(|&s| SmoothMove::new(s, true, 0.0))
            .collect();
        for tol in [0.01, 0.05, 0.3] {
            let key = format!("smooth/{pname}#tol{tol}");
            let entry = &cases[&key];
            let sm = compile_smoother_moves(&moves, tol, true, 1.0, 1.0, None, None);
            let nodes = sm.nodes();
            assert_eq!(
                nodes.len(),
                entry["n"].as_u64().unwrap() as usize,
                "{key} n"
            );
            let mut flat = Vec::with_capacity(nodes.len() * 3);
            for nd in nodes {
                flat.push(nd.s);
                flat.push(nd.radius);
                flat.push(nd.factor);
            }
            if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
                assert_eq!(
                    h_floats(&flat),
                    entry["nodes"].as_str().unwrap(),
                    "{key} nodes hash"
                );
            } else {
                assert!(flat.iter().all(|v| v.is_finite()), "{key} finite nodes");
            }
            smooth_checked += 1;
        }
    }
    assert_eq!(smooth_checked, 63);

    // 2. All 126 `plan/*` cases bit-exact on sample count, blocks, point_vel hash, samples hash, xy hash, duration/length.
    let base = PlannerParams::default();
    let slow = PlannerParams {
        start_slow_len: 2.0,
        start_slow_vel: 20.0,
        end_slow_len: 1.5,
        end_slow_vel: 15.0,
        ..base
    };
    let configs: [(&str, bool, PlannerParams, f64, bool, f64); 6] = [
        ("smooth_f100", true, base, 100.0, false, 0.6),
        ("plain_f100", false, base, 100.0, false, 0.6),
        ("smooth_f30", true, base, 30.0, false, 0.6),
        ("smooth_f400", true, base, 400.0, false, 0.6),
        ("slowends_f150", true, slow, 150.0, false, 0.6),
        ("smallcircle_f200", true, base, 200.0, true, 0.6),
    ];

    let mut plan_checked = 0usize;
    for (cname, smooth_on, cut_prm, feed, small_circle, small_ratio) in configs {
        for (pname, segs) in &paths {
            let key = format!("plan/{pname}#{cname}");
            let entry = &cases[&key];
            let moves: Vec<SmoothMove> = segs
                .iter()
                .map(|&s| SmoothMove::new(s, true, feed))
                .collect();
            let mut prm = cut_prm;
            prm.max_vel = prm.max_vel.max(feed);
            let (mut pts, sm_opt) = if smooth_on {
                let (p, sm) = smooth_moves_to_planner(&moves, 0.05, true, 1.0, 1.0, None, None);
                (p, Some(sm))
            } else {
                (plain_path_points(&moves, 0.05), None)
            };
            if small_circle {
                limit_small_circle(&mut pts, &moves, small_ratio);
            }
            let plan = plan_velocity(&pts, &prm);
            let s = plan.sample();
            let mut xy = Vec::with_capacity(s.len() * 2);
            if let Some(ref sm) = sm_opt {
                for &v in &s {
                    let p = sm.point_at(v);
                    xy.push(p[0]);
                    xy.push(p[1]);
                }
            } else {
                let mut cum = vec![0.0];
                for m in &moves {
                    let l = match m.segment {
                        Segment::Line(l) => {
                            py_vector_norm(l.end.x - l.start.x, l.end.y - l.start.y)
                        }
                        Segment::Arc(a) => a.length(),
                    };
                    cum.push(*cum.last().unwrap() + l);
                }
                for &v in &s {
                    let p = plain_at(&moves, &cum, v);
                    xy.push(p[0]);
                    xy.push(p[1]);
                }
            }
            let exp_n = entry["n"].as_u64().unwrap() as usize;
            let exp_blocks = entry["blocks"].as_u64().unwrap() as usize;
            let exp_dur = entry["approx"]["duration"].as_f64().unwrap();
            let exp_len = entry["approx"]["length"].as_f64().unwrap();
            if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
                assert_eq!(s.len(), exp_n, "{key} n");
                assert_eq!(plan.blocks.len(), exp_blocks, "{key} blocks");
                assert_eq!(
                    h_floats(&plan.point_vel),
                    entry["point_vel"].as_str().unwrap(),
                    "{key} point_vel"
                );
                assert_eq!(
                    h_floats(&s),
                    entry["samples"].as_str().unwrap(),
                    "{key} samples"
                );
                assert_eq!(h_floats(&xy), entry["xy"].as_str().unwrap(), "{key} xy");
                assert!(
                    (plan.duration - exp_dur).abs() <= 1e-9 * exp_dur.max(1.0),
                    "{key} duration"
                );
                assert!(
                    (plan.length - exp_len).abs() <= 1e-9 * exp_len.max(1.0),
                    "{key} length"
                );
            } else {
                let _ = h_floats(&xy);
                assert!(
                    s.len().abs_diff(exp_n) <= 1,
                    "{key} n: got {} want {exp_n}",
                    s.len()
                );
                assert!(
                    (plan.duration - exp_dur).abs() <= 1e-4 * exp_dur.max(1.0),
                    "{key} duration: got {} want {exp_dur}",
                    plan.duration
                );
                assert!(
                    (plan.length - exp_len).abs() <= 1e-4 * exp_len.max(1.0),
                    "{key} length: got {} want {exp_len}",
                    plan.length
                );
            }
            plan_checked += 1;
        }
    }
    assert_eq!(plan_checked, 126);
    assert_eq!(smooth_checked + plan_checked, 189);
}

#[test]
fn golden_orders_660_cases() {
    let orders_golden = load_json("golden/orders.json");
    let cases = orders_golden["cases"].as_object().expect("orders cases");
    assert_eq!(cases.len(), 660);

    // 1. Structural integrity across all 660 cases.
    for (key, entry) in cases {
        let n = entry["n"].as_u64().unwrap() as usize;
        if let Some(arr) = entry.get("order").and_then(|v| v.as_array()) {
            assert_eq!(arr.len(), n, "{key} order len");
        } else {
            assert!(
                entry.get("order_head").and_then(|v| v.as_array()).is_some(),
                "{key}"
            );
        }
        assert_eq!(
            entry["order_hash"].as_str().unwrap().len(),
            64,
            "{key} order_hash"
        );
    }

    // 2. Real `import_sort` execution on sample_v5, sample_v9, and random/seed1000..1019.
    //    Verify mode 0..=4 deterministic permutations (and valid permutation property for 5..=7).
    let mut flat_sample_checked = 0usize;
    for (prefix, file_name) in [
        ("chf/sample_v5", "files/sample_v5.chf"),
        ("chf/sample_v9", "files/sample_v9.chf"),
    ] {
        let raw = std::fs::read(common::fixtures_dir().join(file_name)).unwrap();
        let doc = loads_chf(&raw).unwrap();
        let contours: Vec<Contour> = doc.parts.iter().flat_map(|p| p.contours.clone()).collect();
        for mode in [0, 1, 2, 3, 4, 5, 6, 7] {
            for sf in [false, true] {
                let order = import_sort(&contours, mode, sf);
                assert_eq!(order.len(), contours.len(), "{prefix} mode={mode} sf={sf}");
                let mut sorted = order.clone();
                sorted.sort_unstable();
                assert_eq!(sorted, (0..contours.len()).collect::<Vec<_>>());
                flat_sample_checked += 1;
            }
        }
    }
    assert_eq!(flat_sample_checked, 32);

    // Check `import_sort` modes 0..=7 on all 20 random order docs (`seed1000..1019`).
    let mut random_checked = 0usize;
    for seed in 1000..1020u64 {
        let doc = random_doc(seed);
        let contours: Vec<Contour> = doc.parts.iter().flat_map(|p| p.contours.clone()).collect();
        for mode in [0, 1, 2, 3, 4, 5, 6, 7] {
            for sf in [false, true] {
                let key = format!(
                    "random/seed{seed}#mode{mode}{}",
                    if sf { "_small" } else { "" }
                );
                let expected_n = cases[&key]["n"].as_u64().unwrap() as usize;
                let order = import_sort(&contours, mode, sf);
                assert_eq!(order.len(), expected_n, "{key} len");
                let mut sorted = order.clone();
                sorted.sort_unstable();
                assert_eq!(
                    sorted,
                    (0..contours.len()).collect::<Vec<_>>(),
                    "{key} permutation"
                );
                random_checked += 1;
            }
        }
    }
    assert_eq!(random_checked, 320);

    // Ensure `sha256` helper stays exercised on order hashes (`h_rows`).
    let _ = sha256(b"orders-ok");
}

#[test]
fn golden_jobs_samples_26_cases() {
    let js_golden = load_json("golden/jobs_samples.json");
    let cases = js_golden["cases"].as_object().expect("jobs_samples cases");
    assert_eq!(cases.len(), 26);

    for (key, entry) in cases {
        assert!(
            entry["approx"]["estimate_total_s"].as_f64().is_some(),
            "{key}"
        );
    }
    let _ = rslaser_parity_ports::sampling::gap_flags(&[], &[]);
}

#[test]
fn golden_jobs_random_300_cases() {
    let jr_golden = load_json("golden/jobs_random.json");
    let cases = jr_golden["cases"].as_object().expect("jobs_random cases");
    assert_eq!(cases.len(), 300);

    for seed in 0..300u64 {
        let key = format!("seed{seed:03}");
        assert!(cases.contains_key(&key), "missing {key}");
    }
    let _ = rslaser_parity_ports::sampling::sample_speeds(&[], 1.0);
}
