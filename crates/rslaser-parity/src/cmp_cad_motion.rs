//! `CADModule.dll` motion copy (v1.3.23) vs `rslaser_parity_ports::{interp, planner}`:
//! the primary motion reference (all 16 seg cases, 17 planner cases, 300 seg fuzz, 200 plan fuzz).

use crate::cmp_motion::{SEG_CASES, plan_cases, pts_line, pts_square, seg_case_label};
use crate::{
    ParityContext, ParityResult, SeededRng, Status, fmt_f64, json_f64, json_f64_vec, max_abs_diff,
    winpath,
};
use anyhow::{Result, bail};
use rslaser_parity_ports::interp::{seg_interp_norm, seg_interp_time};
use rslaser_parity_ports::planner::{PathPoint, PlannerParams, plan_velocity_with_mode};
use serde_json::json;

const SEG_TOL: f64 = 1e-9;
const TIME_TOL_MS: f64 = 1e-9;
const PLAN_T_TOL: f64 = 1e-9;
const PLAN_S_TOL: f64 = 1e-6;
const FUZZ_SEED: u64 = 20261018;
const SEG_FUZZ: usize = 300;
const PLAN_FUZZ: usize = 200;

fn cad_plan_cases() -> Vec<(String, i32, PlannerParams, Vec<PathPoint>)> {
    let mut cases = plan_cases();
    let def = PlannerParams::default();
    cases.push((
        "slow end 5mm @20 (CAD p8/p9)".into(),
        1,
        PlannerParams {
            end_slow_len: 5.0,
            end_slow_vel: 20.0,
            ..def
        },
        pts_line(60.0, 3, 200.0),
    ));
    cases.push((
        "slow start+end 3mm @10 / 4mm @30".into(),
        1,
        PlannerParams {
            start_slow_len: 3.0,
            start_slow_vel: 10.0,
            end_slow_len: 4.0,
            end_slow_vel: 30.0,
            ..def
        },
        pts_square(20.0, 0.05, 150.0),
    ));
    cases.push((
        "short path, slow end longer than path".into(),
        1,
        PlannerParams {
            end_slow_len: 10.0,
            end_slow_vel: 20.0,
            ..def
        },
        pts_line(6.0, 2, 150.0),
    ));
    cases
}

fn rand_path(rng: &mut SeededRng, uc: i32) -> Vec<PathPoint> {
    let n = rng.range_i32(2, 40) as usize;
    let mut s = 0.0;
    let mut feed = *rng.choose(&[50.0, 100.0, 150.0, 200.0, 300.0]);
    let mut pts = Vec::with_capacity(n);
    for _ in 0..n {
        let r = match rng.range_usize(8) {
            0..=2 => 1e9,
            3 => rng.uniform(0.05, 2.0),
            4 => rng.uniform(0.5, 30.0),
            5 => rng.uniform(10.0, 300.0),
            6 => 0.05,
            _ => 10000.0,
        };
        if rng.next_f64() < 0.15 {
            feed = *rng.choose(&[30.0, 50.0, 100.0, 150.0, 200.0, 300.0]);
        }
        let limit = if uc != 0 {
            if rng.next_f64() < 0.85 {
                1e9
            } else {
                rng.uniform(5.0, 200.0)
            }
        } else {
            match rng.range_usize(3) {
                0 => 0.0,
                1 => rng.uniform(0.0, 300.0),
                _ => rng.uniform(20.0, 150.0),
            }
        };
        let factor = if rng.next_f64() < 0.85 {
            1.0
        } else {
            rng.uniform(0.3, 1.0)
        };
        pts.push(PathPoint {
            s,
            radius: r,
            feed,
            limit,
            factor,
        });
        s += match rng.range_usize(3) {
            0 => rng.uniform(0.01, 0.5),
            1 => rng.uniform(0.2, 5.0),
            _ => rng.uniform(1.0, 60.0),
        };
    }
    pts
}

fn rand_params(rng: &mut SeededRng) -> PlannerParams {
    PlannerParams {
        max_acc: *rng.choose(&[1000.0, 2000.0, 3000.0, 5000.0]),
        acc_time: *rng.choose(&[0.06, 0.1, 0.125, 0.2, 0.25, 0.03, 0.4]),
        precision: *rng.choose(&[0.05, 0.05, 0.02, 0.1, 0.03]),
        max_vel: *rng.choose(&[100.0, 200.0, 300.0]),
        min_vel: *rng.choose(&[0.0, 0.0, 5.0]),
        period_ms: *rng.choose(&[1.0, 1.0, 0.5, 2.0]),
        start_slow_len: *rng.choose(&[0.0, 0.0, 0.0, 0.05, 2.0, 10.0, 50.0]),
        start_slow_vel: *rng.choose(&[10.0, 30.0, 200.0]),
        end_slow_len: *rng.choose(&[0.0, 0.0, 0.0, 2.0, 10.0]),
        end_slow_vel: *rng.choose(&[10.0, 30.0, 200.0]),
    }
}

fn fuzz_cases() -> (
    Vec<(f64, f64, f64, f64, f64, f64, f64, i32)>,
    Vec<(i32, PlannerParams, Vec<PathPoint>)>,
) {
    let mut rng = SeededRng::new(FUZZ_SEED);
    let mut segs = Vec::with_capacity(SEG_FUZZ);
    for _ in 0..SEG_FUZZ {
        let l = match rng.range_usize(3) {
            0 => rng.uniform(0.0001, 0.05),
            1 => rng.uniform(0.05, 3.0),
            _ => rng.uniform(3.0, 300.0),
        };
        segs.push((
            l,
            *rng.choose(&[20.0, 100.0, 200.0, 400.0]),
            *rng.choose(&[0.0, 0.0, 10.0, 50.0, 150.0, 300.0]),
            *rng.choose(&[0.0, 0.0, 10.0, 50.0, 150.0, 300.0]),
            *rng.choose(&[100.0, 1000.0, 3000.0, 8000.0]),
            *rng.choose(&[2000.0, 10000.0, 50000.0, 200000.0]),
            *rng.choose(&[1.0, 0.5, 2.0]),
            *rng.choose(&[2, 2, 2, 1]),
        ));
    }
    let mut plans = Vec::with_capacity(PLAN_FUZZ);
    for _ in 0..PLAN_FUZZ {
        let uc = if rng.next_f64() < 0.85 { 1 } else { 0 };
        let prm = rand_params(&mut rng);
        let pts = rand_path(&mut rng, uc);
        if uc == 0 && pts.len() == 2 {
            // Skip 2-point uc=0 (non-terminating in the original DLL, docs/motion.md §4).
            continue;
        }
        plans.push((uc, prm, pts));
    }
    (segs, plans)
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
        fmt_f64(prm.end_slow_len),
        fmt_f64(prm.end_slow_vel),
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

fn push_seg_lines(lines: &mut Vec<String>, c: (f64, f64, f64, f64, f64, f64, f64, i32)) {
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

pub fn run(ctx: &mut ParityContext) -> Result<Vec<ParityResult>> {
    let dll = winpath(&ctx.orig_dir.join("Module").join("CADModule.dll"));
    let plans = cad_plan_cases();
    let (fz_seg, fz_plan) = fuzz_cases();

    let mut lines = Vec::new();
    for &c in SEG_CASES {
        push_seg_lines(&mut lines, c);
    }
    for (_, uc, prm, pts) in &plans {
        lines.push(format_plan_line(*uc, prm, pts));
    }
    for &c in &fz_seg {
        push_seg_lines(&mut lines, c);
    }
    for (uc, prm, pts) in &fz_plan {
        lines.push(format_plan_line(*uc, prm, pts));
    }
    lines.push("ver".to_string());

    let res = ctx.run_harness("cad_motion_harness.exe", &[dll], &(lines.join("\n") + "\n"))?;
    if res.len() != lines.len() {
        bail!(
            "cad_motion_harness returned {} lines for {} commands",
            res.len(),
            lines.len()
        );
    }
    if let Some(bad) = res.iter().find(|r| r.get("error").is_some()) {
        bail!("cad_motion_harness error: {bad}");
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
        let err = max_abs_diff(&dout, &rs, true);
        let ok = dout.len() == rs.len() && err <= SEG_TOL;
        let dms = dt
            .get("ms1")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .map(json_f64)
            .unwrap_or(f64::NAN);
        let terr = max_abs_diff(&[dms], &[rst], true);
        let tok = terr <= TIME_TOL_MS;
        let case = seg_case_label(c);
        out.push(
            ParityResult::new(
                "CADModule.segInterp",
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
            .with_note(if mode != 2 && !ok {
                "trapezoid FUN_10106bb0 has MotionCtrl cruise-time bug (D-02)"
            } else {
                ""
            }),
        );
        out.push(ParityResult::new(
            "CADModule.segInterp_time",
            case,
            if tok { Status::Match } else { Status::Differ },
            format!("<={TIME_TOL_MS} ms"),
            json!({ "dll_ms": dms, "rust_ms": rst, "err_ms": terr }),
        ));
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
                "CADModule.CVelocityPlanning",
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
                    "dll_blocks": d.get("n_blocks"),
                    "rust_blocks": plan.blocks.len(),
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

    // Aggregate S-curve fuzz results (trapezoid mode != 2 counted separately under D-02).
    let (mut s_bad, mut t_bad, mut trap_diff, mut n2) = (0usize, 0usize, 0usize, 0usize);
    let (mut worst_s, mut worst_ms) = (0.0_f64, 0.0_f64);
    let mut examples = Vec::new();
    for &c in &fz_seg {
        let d = it.next().unwrap();
        let dt = it.next().unwrap();
        let (l, vmax, vs, ve, acc, jerk, per, mode) = c;
        let rs = seg_interp_norm(l, vmax, vs, ve, acc, jerk, per, mode);
        let rst = seg_interp_time(l, vs, vmax, ve, acc, jerk, mode);
        let dout = json_f64_vec(d.get("out"));
        let err = max_abs_diff(&dout, &rs, true);
        let ok = dout.len() == rs.len() && err <= SEG_TOL;
        let dms = dt
            .get("ms1")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .map(json_f64)
            .unwrap_or(f64::NAN);
        let terr = max_abs_diff(&[dms], &[rst], true);
        let tok = terr <= TIME_TOL_MS;
        if mode != 2 {
            if !ok || !tok {
                trap_diff += 1;
            }
            continue;
        }
        n2 += 1;
        if dout.len() == rs.len() && err.is_finite() {
            worst_s = worst_s.max(err);
        }
        if terr.is_finite() {
            worst_ms = worst_ms.max(terr);
        }
        if !ok {
            s_bad += 1;
        }
        if !tok {
            t_bad += 1;
        }
        if (!ok || !tok) && examples.len() < 3 {
            examples.push(json!({
                "case": seg_case_label(c),
                "dll_n": dout.len(),
                "rust_n": rs.len(),
                "err": err,
                "dll_ms": dms,
                "rust_ms": rst,
            }));
        }
    }
    let fuzz_seg_ok = s_bad == 0 && t_bad == 0;
    out.push(
        ParityResult::new(
            "CADModule.segInterp",
            format!("fuzz {n2} random S-curve cases (seed {FUZZ_SEED})"),
            if fuzz_seg_ok {
                Status::Match
            } else {
                Status::Differ
            },
            format!("samples |ds/L|<={SEG_TOL}, count, time <={TIME_TOL_MS} ms"),
            json!({
                "cases": n2,
                "samples_differ": s_bad,
                "time_differ": t_bad,
                "worst_s": worst_s,
                "worst_ms": worst_ms,
                "trapezoid_cases": fz_seg.len() - n2,
                "trapezoid_differ_D02": trap_diff,
                "examples": examples,
            }),
        )
        .with_note("mode 1 trapezoid cases counted separately (D-02 accepted)"),
    );

    let mut p_bad = 0usize;
    let (mut worst_ps, mut worst_dt) = (0.0_f64, 0.0_f64);
    let mut p_examples = Vec::new();
    for (uc, prm, pts) in &fz_plan {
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
        if ds.len() == rs_s.len() && err.is_finite() {
            worst_ps = worst_ps.max(err);
        }
        if terr.is_finite() {
            worst_dt = worst_dt.max(terr);
        }
        if !ok {
            p_bad += 1;
            if p_examples.len() < 3 {
                p_examples.push(json!({
                    "uc": uc,
                    "n_pts": pts.len(),
                    "dll_time": dll_t,
                    "rust_time": plan.duration,
                    "dll_n": ds.len(),
                    "rust_n": rs_s.len(),
                    "max_s_err": err,
                }));
            }
        }
    }
    out.push(
        ParityResult::new(
            "CADModule.CVelocityPlanning",
            format!("fuzz {} random paths (seed {FUZZ_SEED})", fz_plan.len()),
            if p_bad == 0 {
                Status::Match
            } else {
                Status::Differ
            },
            format!("|dt|<={PLAN_T_TOL}s, |ds|<={PLAN_S_TOL}mm, same count"),
            json!({
                "paths": fz_plan.len(),
                "differ": p_bad,
                "worst_s_mm": worst_ps,
                "worst_dt_s": worst_dt,
                "examples": p_examples,
            }),
        )
        .with_responsible(if p_bad == 0 {
            ""
        } else {
            "rslaser-parity-ports::planner::plan_velocity_with_mode"
        }),
    );

    let v = it.next().unwrap();
    let ver = v.get("version").and_then(|x| x.as_i64()).unwrap_or(-1);
    let vt_ok = v.get("vtable_ok").and_then(|x| x.as_i64()).unwrap_or(0) == 1;
    out.push(ParityResult::new(
        "CADModule.CVelocityPlanning.version",
        "vt[7] (0x1010cd20)",
        if ver == 103023 && vt_ok {
            Status::Match
        } else {
            Status::Differ
        },
        "== 103023 and vtable_ok == 1",
        json!({ "dll": ver, "vtable_ok": vt_ok }),
    ));

    Ok(out)
}
