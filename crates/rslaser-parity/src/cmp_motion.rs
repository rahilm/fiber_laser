//! `MotionCtrl.dll` vs `rslaser_parity_ports::{interp, planner}`.

use crate::{
    ParityContext, ParityResult, Status, fmt_f64, json_f64, json_f64_vec, max_abs_diff, winpath,
};
use anyhow::{Result, bail};
use rslaser_parity_ports::interp::{arc_interp_norm, seg_interp_norm, seg_interp_time};
use rslaser_parity_ports::planner::{PathPoint, PlannerParams, plan_velocity_with_mode};
use serde_json::json;
use std::f64::consts::PI;

const SEG_TOL: f64 = 1e-6;
const TIME_TOL_MS: f64 = 1e-2;
const PLAN_S_TOL: f64 = 1e-3;
const PLAN_T_TOL: f64 = 1e-3;

// (L, vmax, vs, ve, acc, jerk, period_ms, mode)
pub const SEG_CASES: &[(f64, f64, f64, f64, f64, f64, f64, i32)] = &[
    (10.0, 100.0, 0.0, 0.0, 1000.0, 10000.0, 1.0, 2),
    (100.0, 200.0, 0.0, 0.0, 2000.0, 32000.0, 1.0, 2),
    (100.0, 200.0, 50.0, 20.0, 2000.0, 32000.0, 1.0, 2),
    (100.0, 200.0, 20.0, 50.0, 2000.0, 32000.0, 1.0, 2),
    (2.0, 300.0, 0.0, 0.0, 3000.0, 50000.0, 1.0, 2),
    (0.5, 100.0, 0.0, 80.0, 1000.0, 10000.0, 1.0, 2),
    (50.0, 150.0, 150.0, 150.0, 1500.0, 20000.0, 1.0, 2),
    (30.0, 120.0, 0.0, 0.0, 800.0, 6000.0, 0.5, 2),
    (30.0, 120.0, 0.0, 0.0, 800.0, 6000.0, 2.0, 2),
    (100.0, 200.0, 0.0, 0.0, 2000.0, 32000.0, 1.0, 0),
    (100.0, 200.0, 50.0, 20.0, 2000.0, 32000.0, 1.0, 1),
    (1.0, 200.0, 0.0, 0.0, 2000.0, 32000.0, 1.0, 1),
    (0.5, 100.0, 0.0, 80.0, 1000.0, 10000.0, 1.0, 1),
    (5e-5, 100.0, 0.0, 0.0, 1000.0, 10000.0, 1.0, 2),
    (10.0, 100.0, 0.0, 0.0, 2.0, 10000.0, 1.0, 2),
    (10.0, 300.0, 400.0, 0.0, 2000.0, 20000.0, 1.0, 2),
];

// (a0, a1, R, vmax, vs, ve, accX, accY, jerkX, jerkY, period_ms, mode)
pub fn arc_cases() -> Vec<(f64, f64, f64, f64, f64, f64, f64, f64, f64, f64, f64, i32)> {
    vec![
        (
            0.0, 1.5, 20.0, 100.0, 0.0, 0.0, 1000.0, 1000.0, 10000.0, 10000.0, 1.0, 2,
        ),
        (
            0.0,
            2.0 * PI,
            10.0,
            150.0,
            0.0,
            0.0,
            2000.0,
            1500.0,
            30000.0,
            20000.0,
            1.0,
            2,
        ),
        (
            0.0, 1.5, 20.0, 100.0, 0.0, 0.0, 1000.0, 1000.0, 10000.0, 10000.0, 1.0, 1,
        ),
        (
            0.0,
            2.0 * PI,
            10.0,
            150.0,
            0.0,
            0.0,
            2000.0,
            1500.0,
            30000.0,
            20000.0,
            1.0,
            1,
        ),
        (
            0.3, -2.0, 50.0, 200.0, 20.0, 10.0, 2000.0, 2000.0, 30000.0, 30000.0, 1.0, 1,
        ),
        (
            0.0, 0.01, 2.0, 100.0, 10.0, 10.0, 1000.0, 1000.0, 10000.0, 10000.0, 1.0, 1,
        ),
        (
            0.0, PI, 1.0, 200.0, 0.0, 0.0, 3000.0, 3000.0, 50000.0, 50000.0, 1.0, 1,
        ),
    ]
}

pub fn pts_line(l: f64, n: usize, feed: f64) -> Vec<PathPoint> {
    (0..n)
        .map(|i| PathPoint {
            s: l * (i as f64) / ((n - 1) as f64),
            radius: 1e9,
            feed,
            limit: 1e9,
            factor: 1.0,
        })
        .collect()
}

pub fn pts_square(side: f64, corner_r: f64, feed: f64) -> Vec<PathPoint> {
    let mut pts = Vec::new();
    let mut s = 0.0;
    for k in 0..4 {
        pts.push(PathPoint {
            s,
            radius: if k > 0 { corner_r } else { 1e9 },
            feed,
            limit: 1e9,
            factor: 1.0,
        });
        pts.push(PathPoint {
            s: s + side / 2.0,
            radius: 1e9,
            feed,
            limit: 1e9,
            factor: 1.0,
        });
        s += side;
    }
    pts.push(PathPoint {
        s,
        radius: 1e9,
        feed,
        limit: 1e9,
        factor: 1.0,
    });
    pts
}

fn pts_circle(r: f64, n: usize, feed: f64) -> Vec<PathPoint> {
    let l = 2.0 * PI * r;
    (0..=n)
        .map(|i| PathPoint {
            s: l * (i as f64) / (n as f64),
            radius: r,
            feed,
            limit: 1e9,
            factor: 1.0,
        })
        .collect()
}

fn pts_mixed() -> Vec<PathPoint> {
    vec![
        PathPoint {
            s: 0.0,
            radius: 1e9,
            feed: 200.0,
            limit: 1e9,
            factor: 1.0,
        },
        PathPoint {
            s: 40.0,
            radius: 1e9,
            feed: 200.0,
            limit: 1e9,
            factor: 1.0,
        },
        PathPoint {
            s: 41.0,
            radius: 1.0,
            feed: 200.0,
            limit: 1e9,
            factor: 1.0,
        },
        PathPoint {
            s: 42.0,
            radius: 1.0,
            feed: 200.0,
            limit: 1e9,
            factor: 1.0,
        },
        PathPoint {
            s: 60.0,
            radius: 1e9,
            feed: 200.0,
            limit: 1e9,
            factor: 1.0,
        },
        PathPoint {
            s: 70.0,
            radius: 1e9,
            feed: 50.0,
            limit: 1e9,
            factor: 1.0,
        },
        PathPoint {
            s: 80.0,
            radius: 1e9,
            feed: 50.0,
            limit: 1e9,
            factor: 0.5,
        },
        PathPoint {
            s: 120.0,
            radius: 1e9,
            feed: 200.0,
            limit: 1e9,
            factor: 1.0,
        },
    ]
}

fn pts_limits() -> Vec<PathPoint> {
    vec![
        PathPoint {
            s: 0.0,
            radius: 1e9,
            feed: 200.0,
            limit: 1e9,
            factor: 1.0,
        },
        PathPoint {
            s: 20.0,
            radius: 1e9,
            feed: 200.0,
            limit: 30.0,
            factor: 1.0,
        },
        PathPoint {
            s: 40.0,
            radius: 1e9,
            feed: 200.0,
            limit: 1e9,
            factor: 1.0,
        },
        PathPoint {
            s: 60.0,
            radius: 1e9,
            feed: 200.0,
            limit: 80.0,
            factor: 1.0,
        },
        PathPoint {
            s: 100.0,
            radius: 1e9,
            feed: 200.0,
            limit: 1e9,
            factor: 1.0,
        },
    ]
}

pub fn plan_cases() -> Vec<(String, i32, PlannerParams, Vec<PathPoint>)> {
    let def = PlannerParams::default();
    vec![
        (
            "line 100mm feed 100".into(),
            1,
            def,
            pts_line(100.0, 2, 100.0),
        ),
        (
            "line 100mm 5 pts feed 200".into(),
            1,
            def,
            pts_line(100.0, 5, 200.0),
        ),
        (
            "line 3mm (vmax not reached)".into(),
            1,
            def,
            pts_line(3.0, 2, 200.0),
        ),
        (
            "square 50 corners R=0.05".into(),
            1,
            def,
            pts_square(50.0, 0.05, 150.0),
        ),
        (
            "square 50 corners R=0.5 acc 5000 T 0.06".into(),
            1,
            PlannerParams {
                max_acc: 5000.0,
                acc_time: 0.06,
                max_vel: 300.0,
                ..def
            },
            pts_square(50.0, 0.5, 300.0),
        ),
        ("circle R5".into(), 1, def, pts_circle(5.0, 24, 200.0)),
        (
            "circle R1 precision 0.1".into(),
            1,
            PlannerParams {
                precision: 0.1,
                ..def
            },
            pts_circle(1.0, 24, 200.0),
        ),
        (
            "circle R20 precision 0.02".into(),
            1,
            PlannerParams {
                precision: 0.02,
                ..def
            },
            pts_circle(20.0, 36, 200.0),
        ),
        ("mixed feeds/factor".into(), 1, def, pts_mixed()),
        (
            "start slow 5mm @10".into(),
            1,
            PlannerParams {
                start_slow_len: 5.0,
                start_slow_vel: 10.0,
                ..def
            },
            pts_line(50.0, 3, 150.0),
        ),
        (
            "use_curvature=0 limits (1e9 at ends)".into(),
            0,
            def,
            pts_limits(),
        ),
        (
            "use_curvature=0 realistic limits".into(),
            0,
            def,
            vec![
                PathPoint {
                    s: 0.0,
                    radius: 1e9,
                    feed: 200.0,
                    limit: 0.0,
                    factor: 1.0,
                },
                PathPoint {
                    s: 20.0,
                    radius: 1e9,
                    feed: 200.0,
                    limit: 30.0,
                    factor: 1.0,
                },
                PathPoint {
                    s: 40.0,
                    radius: 1e9,
                    feed: 200.0,
                    limit: 150.0,
                    factor: 1.0,
                },
                PathPoint {
                    s: 60.0,
                    radius: 1e9,
                    feed: 200.0,
                    limit: 80.0,
                    factor: 1.0,
                },
                PathPoint {
                    s: 100.0,
                    radius: 1e9,
                    feed: 200.0,
                    limit: 0.0,
                    factor: 1.0,
                },
            ],
        ),
        (
            "min_vel 20 square".into(),
            1,
            PlannerParams {
                min_vel: 20.0,
                ..def
            },
            pts_square(50.0, 0.05, 150.0),
        ),
        (
            "acc_time clamp 0.5".into(),
            1,
            PlannerParams {
                acc_time: 0.5,
                ..def
            },
            pts_line(100.0, 2, 200.0),
        ),
    ]
}

fn format_plan_line(uc: i32, prm: &PlannerParams, pts: &[PathPoint]) -> String {
    let mut parts = vec![
        "plan".to_string(),
        uc.to_string(),
        fmt_f64(prm.max_acc),
        fmt_f64(prm.acc_time),
        fmt_f64(prm.precision),
        fmt_f64(prm.max_vel),
        fmt_f64(prm.min_vel),
        fmt_f64(prm.period_ms),
        fmt_f64(prm.start_slow_len),
        fmt_f64(prm.start_slow_vel),
        pts.len().to_string(),
    ];
    for q in pts {
        parts.push(fmt_f64(q.s));
        parts.push(fmt_f64(q.radius));
        parts.push(fmt_f64(q.feed));
        parts.push(fmt_f64(q.limit));
        parts.push(fmt_f64(q.factor));
    }
    parts.join(" ")
}

pub fn seg_case_label(c: (f64, f64, f64, f64, f64, f64, f64, i32)) -> String {
    let (l, vmax, vs, ve, acc, jerk, per, mode) = c;
    format!("L={l} vmax={vmax} vs={vs} ve={ve} A={acc} J={jerk} T={per}ms mode={mode}")
}

pub fn run(ctx: &mut ParityContext) -> Result<Vec<ParityResult>> {
    let dll = winpath(&ctx.orig_dir.join("MotionCtrl.dll"));
    let arcs = arc_cases();
    let plans = plan_cases();

    let mut lines = Vec::new();
    for &c in SEG_CASES {
        lines.push(format!(
            "seg {} {} {} {} {} {} {} {}",
            fmt_f64(c.0),
            fmt_f64(c.1),
            fmt_f64(c.2),
            fmt_f64(c.3),
            fmt_f64(c.4),
            fmt_f64(c.5),
            fmt_f64(c.6),
            c.7
        ));
        lines.push(format!(
            "segt {} {} {} {} {} {} {}",
            fmt_f64(c.0),
            fmt_f64(c.1),
            fmt_f64(c.2),
            fmt_f64(c.3),
            fmt_f64(c.4),
            fmt_f64(c.5),
            c.7
        ));
    }
    for &c in &arcs {
        lines.push(format!(
            "arc {} {} {} {} {} {} {} {} {} {} {} {}",
            fmt_f64(c.0),
            fmt_f64(c.1),
            fmt_f64(c.2),
            fmt_f64(c.3),
            fmt_f64(c.4),
            fmt_f64(c.5),
            fmt_f64(c.6),
            fmt_f64(c.7),
            fmt_f64(c.8),
            fmt_f64(c.9),
            fmt_f64(c.10),
            c.11
        ));
    }
    for (_, uc, prm, pts) in &plans {
        lines.push(format_plan_line(*uc, prm, pts));
    }
    lines.push("ver".to_string());

    let res = ctx.run_harness("motion_harness.exe", &[dll], &(lines.join("\n") + "\n"))?;
    if res.len() != lines.len() {
        bail!(
            "motion_harness returned {} lines for {} commands",
            res.len(),
            lines.len()
        );
    }
    let mut it = res.into_iter();
    let mut out = Vec::new();

    for &c in SEG_CASES {
        let d = it.next().unwrap();
        let dt = it.next().unwrap();
        let (l, vmax, vs, ve, acc, jerk, per, mode) = c;
        let rs = seg_interp_norm(l, vmax, vs, ve, acc, jerk, per, mode);
        let rst = seg_interp_time(l, vs, vmax, ve, acc, jerk, mode);
        let dout = json_f64_vec(d.get("out"));
        let err = max_abs_diff(&dout, &rs, false);
        let ok = dout.len() == rs.len() && err <= SEG_TOL;
        let case = seg_case_label(c);
        let note = if !ok && mode != 2 && (json_f64(&dt["ms"]) - rst) > 1.0 {
            "DLL trapezoid FUN_1000f5a0 stores cruise distance in t4 slot (DLL bug)"
        } else {
            ""
        };
        out.push(
            ParityResult::new(
                "MotionCtrl.segInterp",
                case.clone(),
                if ok { Status::Match } else { Status::Differ },
                format!("|ds/L|<={SEG_TOL}, same count"),
                json!({
                    "dll_n": dout.len(),
                    "rust_n": rs.len(),
                    "max_err": err,
                    "dll_rc": d.get("rc"),
                }),
            )
            .with_note(note)
            .with_responsible(if ok {
                ""
            } else {
                "rslaser-parity-ports::profile"
            }),
        );
        let dll_ms = json_f64(&dt["ms"]);
        let terr = (dll_ms - rst).abs();
        let tok = terr <= TIME_TOL_MS;
        out.push(
            ParityResult::new(
                "MotionCtrl.segInterp_time",
                case,
                if tok { Status::Match } else { Status::Differ },
                format!("<={TIME_TOL_MS} ms"),
                json!({ "dll_ms": dll_ms, "rust_ms": rst, "err_ms": terr }),
            )
            .with_responsible(if tok {
                ""
            } else {
                "rslaser-parity-ports::profile"
            }),
        );
    }

    for &c in &arcs {
        let d = it.next().unwrap();
        let rs = arc_interp_norm(c.0, c.1, c.2, c.3, c.4, c.5, c.6, c.7, c.8, c.9, c.10, c.11);
        let dout = json_f64_vec(d.get("out"));
        let err = max_abs_diff(&dout, &rs, false);
        let ok = dout.len() == rs.len() && err <= SEG_TOL;
        let case = format!(
            "a0={:.4} a1={:.4} R={} vmax={} vs={} ve={} acc=({},{}) jerk=({},{}) T={}ms mode={}",
            c.0, c.1, c.2, c.3, c.4, c.5, c.6, c.7, c.8, c.9, c.10, c.11
        );
        out.push(
            ParityResult::new(
                "MotionCtrl.arcInterp",
                case,
                if ok { Status::Match } else { Status::Differ },
                format!("|ds/L|<={SEG_TOL}, same count"),
                json!({ "dll_n": dout.len(), "rust_n": rs.len(), "max_err": err }),
            )
            .with_responsible(if ok {
                ""
            } else {
                "rslaser-parity-ports::interp::arc_interp_norm"
            }),
        );
    }

    for (name, uc, prm, pts) in &plans {
        let d = it.next().unwrap();
        let plan = plan_velocity_with_mode(pts, prm, *uc != 0);
        let rs_s: Vec<f64> = plan
            .sample_with_period(prm.clamped().period_ms)
            .into_iter()
            .map(|x| pts[0].s + x)
            .collect();
        let ds = json_f64_vec(d.get("s"));
        let err = max_abs_diff(&ds, &rs_s, false);
        let dll_t = json_f64(&d["time"]);
        let terr = (dll_t - plan.duration).abs();
        let ok = terr <= PLAN_T_TOL && err <= PLAN_S_TOL && ds.len() == rs_s.len();
        out.push(
            ParityResult::new(
                "MotionCtrl.CVelocityPlanning",
                name.clone(),
                if ok { Status::Match } else { Status::Differ },
                format!("|dt|<={PLAN_T_TOL}s, |ds|<={PLAN_S_TOL}mm, same count"),
                json!({
                    "dll_time": dll_t,
                    "rust_time": plan.duration,
                    "dt": terr,
                    "dll_n": ds.len(),
                    "rust_n": rs_s.len(),
                    "max_s_err": err,
                    "dll_ticks": d.get("ticks"),
                }),
            )
            .with_responsible(if ok {
                ""
            } else {
                "rslaser-parity-ports::planner::plan_velocity_with_mode"
            }),
        );
    }

    let v = it.next().unwrap();
    let ver = v.get("version").and_then(|x| x.as_i64()).unwrap_or(-1);
    out.push(ParityResult::new(
        "MotionCtrl.version",
        "vt[7]",
        if ver == 103023 {
            Status::Match
        } else {
            Status::Differ
        },
        "== 103023",
        json!({ "dll": ver }),
    ));
    Ok(out)
}
