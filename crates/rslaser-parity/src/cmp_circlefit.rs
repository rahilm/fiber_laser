//! `CircleFitDLL.dll` `CCircleFit::mainFit` vs `rslaser_parity_ports::circlefit::fit_arcs_with_params`.

use crate::{
    ParityContext, ParityResult, SeededRng, Status, fmt_f64, hausdorff, json_f64, sample_arc,
    sample_line, sample_point_list, sample_segments, winpath,
};
use anyhow::{Result, bail};
use rslaser_model::{Point, Segment};
use rslaser_parity_ports::circlefit::{FitParams, fit_arcs_with_params};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::f64::consts::PI;

const ANG: f64 = PI / 10.0;
const GEOM_TOL: f64 = 0.04;

fn circle_pts(r: f64, n: usize, cx: f64, cy: f64, a0: f64, sweep: f64) -> Vec<Point> {
    (0..=n)
        .map(|i| {
            let a = a0 + sweep * (i as f64) / (n as f64);
            Point::new(cx + r * a.cos(), cy + r * a.sin())
        })
        .collect()
}

fn cases() -> Vec<(String, Vec<Point>, f64)> {
    let mut rng = SeededRng::new(7);
    let mut c = Vec::new();
    c.push((
        "circle R10, 72 pts".into(),
        circle_pts(10.0, 72, 0.0, 0.0, 0.0, 2.0 * PI),
        0.02,
    ));
    c.push((
        "circle R10, 36 pts (sagitta 0.038 > Err)".into(),
        circle_pts(10.0, 36, 0.0, 0.0, 0.0, 2.0 * PI),
        0.02,
    ));
    c.push((
        "circle R50, 180 pts".into(),
        circle_pts(50.0, 180, 5.0, -3.0, 0.0, 2.0 * PI),
        0.02,
    ));
    c.push((
        "half circle R20 open, 60 pts".into(),
        circle_pts(20.0, 60, 0.0, 0.0, 0.0, PI),
        0.02,
    ));
    c.push((
        "quarter arc R5, 30 pts".into(),
        circle_pts(5.0, 30, 0.0, 0.0, 0.0, PI / 2.0),
        0.02,
    ));

    let mut lal = vec![
        Point::new(0.0, 0.0),
        Point::new(5.0, 0.0),
        Point::new(10.0, 0.0),
    ];
    for i in 1..=40 {
        let t = PI * (i as f64) / 40.0;
        lal.push(Point::new(10.0 + 5.0 * t.sin(), 5.0 - 5.0 * t.cos()));
    }
    lal.push(Point::new(5.0, 10.0));
    lal.push(Point::new(0.0, 10.0));
    c.push(("line+arc+line".into(), lal, 0.02));

    c.push((
        "square 20 (corners)".into(),
        vec![
            Point::new(0.0, 0.0),
            Point::new(10.0, 0.0),
            Point::new(20.0, 0.0),
            Point::new(20.0, 10.0),
            Point::new(20.0, 20.0),
            Point::new(10.0, 20.0),
            Point::new(0.0, 20.0),
            Point::new(0.0, 10.0),
            Point::new(0.0, 0.0),
        ],
        0.02,
    ));

    let sine: Vec<Point> = (0..=120)
        .map(|i| {
            let t = (i as f64) / 120.0 * 2.0 * PI;
            Point::new(t * 10.0, 8.0 * t.sin())
        })
        .collect();
    c.push(("sine wave 1 period, 121 pts".into(), sine.clone(), 0.02));
    c.push(("sine wave Err 0.1".into(), sine, 0.1));

    let ell: Vec<Point> = (0..=120)
        .map(|i| {
            let t = 2.0 * PI * (i as f64) / 120.0;
            Point::new(30.0 * t.cos(), 15.0 * t.sin())
        })
        .collect();
    c.push(("ellipse 30x15, 120 pts".into(), ell, 0.02));

    let mut noisy: Vec<Point> = circle_pts(8.0, 64, 0.0, 0.0, 0.0, 2.0 * PI)
        .into_iter()
        .map(|p| {
            Point::new(
                p.x + rng.uniform(-0.004, 0.004),
                p.y + rng.uniform(-0.004, 0.004),
            )
        })
        .collect();
    let p0 = noisy[0];
    *noisy.last_mut().unwrap() = p0;
    c.push(("noisy circle R8 +-0.004".into(), noisy, 0.02));

    let mut rr = Vec::new();
    for (cx, cy, a) in [
        (18.0, 2.0, -PI / 2.0),
        (18.0, 8.0, 0.0),
        (2.0, 8.0, PI / 2.0),
        (2.0, 2.0, PI),
    ] {
        for i in 0..=12 {
            let ang = a + (PI / 2.0) * (i as f64) / 12.0;
            rr.push(Point::new(cx + 2.0 * ang.cos(), cy + 2.0 * ang.sin()));
        }
    }
    rr.push(rr[0]);
    c.push(("rounded rectangle 20x10 r2".into(), rr, 0.02));

    let spiral: Vec<Point> = (0..200)
        .map(|i| {
            let t = (i as f64) * 0.05;
            Point::new((2.0 + 0.3 * t) * t.cos(), (2.0 + 0.3 * t) * t.sin())
        })
        .collect();
    c.push(("spiral".into(), spiral, 0.02));
    c
}

fn arc_sweep(cx: f64, cy: f64, r: f64, a0: f64, a1: f64, poly: &[[f64; 2]]) -> f64 {
    let ccw = (a1 - a0).rem_euclid(2.0 * PI);
    let cw = ccw - 2.0 * PI;
    let mut best = (f64::INFINITY, ccw);
    for sw in [ccw, cw] {
        let mx = cx + r * (a0 + sw / 2.0).cos();
        let my = cy + r * (a0 + sw / 2.0).sin();
        let d = poly
            .iter()
            .map(|q| (mx - q[0]).hypot(my - q[1]))
            .fold(f64::INFINITY, f64::min);
        if d < best.0 {
            best = (d, sw);
        }
    }
    best.1
}

fn dll_segments(arr: &[Value], poly: &[[f64; 2]]) -> (Vec<[f64; 2]>, BTreeMap<String, usize>) {
    let mut pts = Vec::new();
    let mut counts: BTreeMap<String, usize> = [("A", 0), ("I", 0), ("L", 0)]
        .into_iter()
        .map(|(k, v)| (k.into(), v))
        .collect();
    for item in arr {
        let Some(rec) = item.as_array() else { continue };
        if rec.len() < 6 {
            continue;
        }
        let kind = rec[0].as_str().unwrap_or("?");
        *counts.entry(kind.to_string()).or_insert(0) += 1;
        let d0 = json_f64(&rec[1]);
        let d1 = json_f64(&rec[2]);
        let d2 = json_f64(&rec[3]);
        let d3 = json_f64(&rec[4]);
        let d4 = json_f64(&rec[5]);
        match kind {
            "L" => pts.extend(sample_line([d0, d1], [d2, d3], 0.05)),
            "A" => {
                let sw = arc_sweep(d0, d1, d2, d3, d4, poly);
                pts.extend(sample_arc(d0, d1, d2, d3, sw, 0.05));
            }
            "I" => pts.extend(sample_arc(d0, d1, d2, 0.0, 2.0 * PI, 0.05)),
            _ => {}
        }
    }
    (pts, counts)
}

fn rust_counts(segs: &[Segment]) -> BTreeMap<String, usize> {
    let mut counts: BTreeMap<String, usize> = [("A", 0), ("I", 0), ("L", 0)]
        .into_iter()
        .map(|(k, v)| (k.into(), v))
        .collect();
    for s in segs {
        match s {
            Segment::Line(_) => *counts.entry("L".into()).or_insert(0) += 1,
            Segment::Arc(a) => {
                let k = if a.start == a.end { "I" } else { "A" };
                *counts.entry(k.into()).or_insert(0) += 1;
            }
        }
    }
    counts
}

pub fn run(ctx: &mut ParityContext) -> Result<Vec<ParityResult>> {
    let cs = cases();
    let dll = winpath(&ctx.orig_dir.join("CircleFitDLL.dll"));
    let mut lines = Vec::with_capacity(cs.len());
    for (_, pts, err) in &cs {
        let mut parts = vec![
            "fit".to_string(),
            fmt_f64(*err),
            fmt_f64(ANG),
            "10".to_string(),
            "5000".to_string(),
            "0".to_string(),
            pts.len().to_string(),
        ];
        for p in pts {
            parts.push(fmt_f64(p.x));
            parts.push(fmt_f64(p.y));
        }
        lines.push(parts.join(" "));
    }

    let res = ctx.run_harness("circlefit_harness.exe", &[dll], &(lines.join("\n") + "\n"))?;
    if res.len() != cs.len() + 1 {
        bail!(
            "circlefit_harness returned {} lines for {} cases + defaults",
            res.len(),
            cs.len()
        );
    }

    let def = &res[0];
    let d_err = json_f64(&def["err"]);
    let d_ang = json_f64(&def["ang"]);
    let d_rmax = json_f64(&def["rmax"]);
    let def_ok = (d_err - 0.02).abs() < 1e-12 && (d_ang - ANG).abs() < 1e-12 && d_rmax == 5000.0;
    let mut out = vec![ParityResult::new(
        "CircleFitDLL.globals",
        "exported defaults",
        if def_ok {
            Status::Match
        } else {
            Status::Differ
        },
        "Err=0.02, Ang=pi/10, Rmax=5000",
        json!({ "err": d_err, "ang": d_ang, "len": json_f64(&def["len"]), "rmax": d_rmax }),
    )];

    for ((name, pts, err), d) in cs.iter().zip(res[1..].iter()) {
        let closed =
            (pts[0].x - pts.last().unwrap().x).hypot(pts[0].y - pts.last().unwrap().y) < 1e-9;
        let poly = sample_point_list(pts, 0.02);
        let arr = d
            .get("out")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let (dpts, dcount) = dll_segments(arr, &poly);
        let fp = FitParams {
            err: *err,
            ang: ANG,
            ..FitParams::default()
        };
        let segs = fit_arcs_with_params(pts, &fp, false);
        let rpts = sample_segments(&segs, 0.05);
        let rcount = rust_counts(&segs);
        let (h1, h2) = hausdorff(&dpts, &rpts);
        let h_max = h1.max(h2);
        let dev_dll = hausdorff(&dpts, &poly).0;
        let dev_rust = hausdorff(&rpts, &poly).0;
        let ok = dcount == rcount && h_max <= GEOM_TOL;
        out.push(
            ParityResult::new(
                "CircleFitDLL.mainFit",
                format!("{name} (Err={err}, n={}, closed={closed})", pts.len()),
                if ok { Status::Match } else { Status::Differ },
                format!("same L/A/I counts; Hausdorff<={GEOM_TOL} mm"),
                json!({
                    "dll_counts": dcount,
                    "rust_counts": rcount,
                    "hausdorff": h_max,
                    "dll_dev_from_polyline": dev_dll,
                    "rust_dev_from_polyline": dev_rust,
                }),
            )
            .with_responsible(if ok {
                ""
            } else {
                "rslaser-parity-ports::circlefit::fit_arcs_with_params"
            }),
        );
    }

    Ok(out)
}
