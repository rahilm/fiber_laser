//! Bit-exact parity math, motion, emitter, ManuEncoder, and CPython MT19937 vector tests.

mod common;

use common::{assert_bits_eq, f64_from_rec, load_json};
use indexmap::IndexMap;
use rslaser_model::{Arc, LayerParams, Line, Point, Segment, py312_fsum};
use rslaser_parity_ports::cpython_math::py_vector_norm;
use rslaser_parity_ports::crtmath;
use rslaser_parity_ports::curvetable::{CurveTable, nurbs_eval, on_length};
use rslaser_parity_ports::manu::{ManuEncoder, ManuProcessConfig};
use rslaser_parity_ports::modern_motion::{Ruckig1DRequest, plan_ruckig_1d};
use rslaser_parity_ports::msvc_rand::MsvcRand;
use rslaser_parity_ports::planner::{PathPoint, PlannerParams, plan_velocity};
use rslaser_parity_ports::profile::scurve_profile;
use rslaser_parity_ports::sampling::{Emitter, MachineParams};
use rslaser_parity_ports::smooth::smooth_nodes;
use rslaser_parity_ports::{
    MODERN_DXF_PROFILE, MODERN_ORTOOLS_PROFILE, MODERN_RUCKIG_PROFILE, ORIGINAL_PROFILE,
    ProfileChoice, SlotKind, active_profile, list_profiles, with_profile,
};
use rslaser_protocol::ManuItem;

#[test]
fn py_mt19937_matches_cpython_vectors() {
    let doc = load_json("golden/py_mt19937_vectors.json");
    let table = doc["mt19937"].as_object().expect("mt19937 map");
    assert_eq!(table.len(), 8);

    for (seed_str, entry) in table {
        let seed: u64 = seed_str.parse().unwrap();

        // 1. First 32 random() draws bit-for-bit.
        let mut rng = common::py_mt19937::PyMt19937::seed_u64(seed);
        let r32 = entry["random_32"].as_array().unwrap();
        assert_eq!(r32.len(), 32);
        for (i, rec) in r32.iter().enumerate() {
            let got = rng.random();
            assert_bits_eq(got, rec, &format!("seed={seed} random[{i}]"));
        }

        // 2. randint(a, b) sequences from fresh Random(seed).
        for (pair_str, expected_vals) in entry["randint"].as_object().unwrap() {
            let (a_s, b_s) = pair_str.split_once(',').unwrap();
            let a: i64 = a_s.parse().unwrap();
            let b: i64 = b_s.parse().unwrap();
            let mut rr = common::py_mt19937::PyMt19937::seed_u64(seed);
            for (i, ev) in expected_vals.as_array().unwrap().iter().enumerate() {
                assert_eq!(
                    rr.randint(a, b),
                    ev.as_i64().unwrap(),
                    "seed={seed} randint({a},{b})[{i}]"
                );
            }
        }

        // 3. uniform(a, b) sequences from fresh Random(seed) bit-for-bit.
        for (pair_str, expected_vals) in entry["uniform"].as_object().unwrap() {
            let (a_s, b_s) = pair_str.split_once(',').unwrap();
            let a: f64 = a_s.parse().unwrap();
            let b: f64 = b_s.parse().unwrap();
            let mut rr = common::py_mt19937::PyMt19937::seed_u64(seed);
            for (i, rec) in expected_vals.as_array().unwrap().iter().enumerate() {
                assert_bits_eq(
                    rr.uniform(a, b),
                    rec,
                    &format!("seed={seed} uniform({a},{b})[{i}]"),
                );
            }
        }
    }
}

#[test]
fn py_mt19937_random_doc_snapshots_present() {
    let doc = load_json("golden/py_mt19937_vectors.json");
    let rdocs = doc["random_docs"].as_object().expect("random_docs map");
    for s in ["0", "1", "2", "257", "299"] {
        assert!(rdocs.contains_key(s), "missing random_docs[{s}]");
    }
}

#[test]
fn parity_profile_registry_defaults_and_switching() {
    let names = list_profiles();
    for expected in [
        ORIGINAL_PROFILE,
        MODERN_DXF_PROFILE,
        MODERN_ORTOOLS_PROFILE,
        MODERN_RUCKIG_PROFILE,
    ] {
        assert!(
            names.contains(&expected.to_string()),
            "missing profile {expected}"
        );
    }
    assert_eq!(active_profile().name, ORIGINAL_PROFILE);
    let slot = with_profile(MODERN_RUCKIG_PROFILE, || {
        active_profile().slot(SlotKind::Motion)
    })
    .unwrap();
    assert_eq!(slot, ProfileChoice::ModernRuckig);
    assert_eq!(active_profile().name, ORIGINAL_PROFILE);
}

#[test]
fn crtmath_acos_atan_atan2_hypot_bit_exact() {
    let data = load_json("parity_math_vectors.json");
    let cm = &data["crtmath"];

    for (i, row) in cm["acos"].as_array().unwrap().iter().enumerate() {
        let x = f64_from_rec(&row["x"]);
        assert_bits_eq(crtmath::acos(x), &row["crt"], &format!("acos[{i}] x={x:?}"));
    }
    for (i, row) in cm["atan"].as_array().unwrap().iter().enumerate() {
        let x = f64_from_rec(&row["x"]);
        assert_bits_eq(crtmath::atan(x), &row["crt"], &format!("atan[{i}] x={x:?}"));
    }
    for (i, row) in cm["atan2"].as_array().unwrap().iter().enumerate() {
        let y = f64_from_rec(&row["y"]);
        let x = f64_from_rec(&row["x"]);
        assert_bits_eq(
            crtmath::atan2(y, x),
            &row["crt"],
            &format!("atan2[{i}] y={y:?} x={x:?}"),
        );
    }
    for (i, row) in cm["hypot"].as_array().unwrap().iter().enumerate() {
        let x = f64_from_rec(&row["x"]);
        let y = f64_from_rec(&row["y"]);
        assert_bits_eq(
            crtmath::hypot(x, y),
            &row["crt"],
            &format!("hypot[{i}] x={x:?} y={y:?}"),
        );
    }

    // Exact 90-degree symmetric corner (steps == 23 at 2 deg/step).
    let c90 = &cm["corner_90_deg"];
    let c_pi4 = f64_from_rec(&c90["cos_pi_over_4"]);
    let turn = crtmath::acos(c_pi4);
    assert_bits_eq(turn, &c90["acos_cos_pi4_crt"], "corner_90 acos(cos(pi/4))");
    let steps = (turn / 2.0_f64.to_radians() + 0.5) as i64;
    assert_eq!(steps, c90["steps_2deg_crt"].as_i64().unwrap());
    assert_eq!(steps, 23);
}

#[test]
fn cpython_hypot_bit_exact_including_24_ulp_diffs_vs_crtmath() {
    let data = load_json("parity_math_vectors.json");
    let ch = &data["cpython_hypot"];

    for (i, row) in ch["step_samples"].as_array().unwrap().iter().enumerate() {
        let x = f64_from_rec(&row["x"]);
        let y = f64_from_rec(&row["y"]);
        assert_bits_eq(
            py_vector_norm(x, y),
            &row["py_math"],
            &format!("step_samples[{i}] ({x}, {y})"),
        );
        assert_bits_eq(
            crtmath::hypot(x, y),
            &row["crt"],
            &format!("step_samples_crt[{i}] ({x}, {y})"),
        );
    }

    for (i, row) in ch["extremes"].as_array().unwrap().iter().enumerate() {
        let x = f64_from_rec(&row["x"]);
        let y = f64_from_rec(&row["y"]);
        assert_bits_eq(
            py_vector_norm(x, y),
            &row["py_math"],
            &format!("extremes[{i}]"),
        );
    }

    let diffs = ch["ulp_diff_step_pairs"].as_array().unwrap();
    assert_eq!(diffs.len(), 24);
    for (i, row) in diffs.iter().enumerate() {
        let x = f64_from_rec(&row["x"]);
        let y = f64_from_rec(&row["y"]);
        let got_py = py_vector_norm(x, y);
        let got_crt = crtmath::hypot(x, y);
        assert_bits_eq(got_py, &row["py_math"], &format!("ulp_diff[{i}] py_math"));
        assert_bits_eq(got_crt, &row["crt"], &format!("ulp_diff[{i}] crt"));
        assert_ne!(
            got_py.to_bits(),
            got_crt.to_bits(),
            "pair {i} must differ by ULP"
        );
    }
}

#[test]
fn py312_fsum_matches_cpython_vectors() {
    let data = load_json("parity_math_vectors.json");
    let fs = &data["py312_fsum"];
    for row in fs["sequences"].as_array().unwrap() {
        let name = row["name"].as_str().unwrap();
        let xs: Vec<f64> = row["xs"]
            .as_array()
            .unwrap()
            .iter()
            .map(f64_from_rec)
            .collect();
        assert_bits_eq(py312_fsum(xs), &row["py312_sum"], &format!("seq {name}"));
    }
    for (i, row) in fs["first_random_contour_ulp_diffs"]
        .as_array()
        .unwrap()
        .iter()
        .enumerate()
    {
        let lens: Vec<f64> = row["seg_lengths"]
            .as_array()
            .unwrap()
            .iter()
            .map(f64_from_rec)
            .collect();
        assert_bits_eq(
            py312_fsum(lens),
            &row["py312_sum"],
            &format!("contour_diff[{i}]"),
        );
    }
}

#[test]
fn msvc_rand_matches_all_seed_sequences() {
    let data = load_json("parity_math_vectors.json");
    for (seed_str, expected) in data["msvc_rand"].as_object().unwrap() {
        let seed: u32 = seed_str.parse().unwrap();
        let mut rng = MsvcRand::new(seed);
        for (i, ev) in expected.as_array().unwrap().iter().enumerate() {
            assert_eq!(
                rng.rand(),
                ev.as_i64().unwrap() as i32,
                "msvc seed={seed} idx={i}"
            );
        }
    }
}

#[test]
fn curvetable_nurbs_eval_and_on_length_bit_exact() {
    let data = load_json("parity_math_vectors.json");
    let ct_sec = &data["curvetable"];

    for row in ct_sec["on_length"].as_array().unwrap() {
        let x = row["x"].as_f64().unwrap();
        let y = row["y"].as_f64().unwrap();
        let z = row["z"].as_f64().unwrap();
        assert_bits_eq(
            on_length(x, y, z),
            &row["on_length"],
            &format!("on_length({x},{y},{z})"),
        );
    }

    for curve in ct_sec["curves"].as_array().unwrap() {
        let name = curve["name"].as_str().unwrap();
        let ctrl: Vec<[f64; 2]> = curve["ctrl"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| [p[0].as_f64().unwrap(), p[1].as_f64().unwrap()])
            .collect();
        let knots: Vec<f64> = curve["knots"]
            .as_array()
            .unwrap()
            .iter()
            .map(|k| k.as_f64().unwrap())
            .collect();
        let u0 = curve["u0"].as_f64().unwrap();
        let u1 = curve["u1"].as_f64().unwrap();
        let ct = CurveTable::build(&ctrl, &knots, u0, u1, 0.0);
        assert_eq!(
            ct.recs.len(),
            curve["records_count"].as_u64().unwrap() as usize,
            "{name} recs"
        );
        assert_bits_eq(ct.total, &curve["total"], &format!("{name} total"));
        assert_bits_eq(ct.length, &curve["length"], &format!("{name} length"));

        for (ri, rrec) in curve["records_head"].as_array().unwrap().iter().enumerate() {
            if let Some(s) = rrec.get("s") {
                assert_bits_eq(ct.recs[ri].s, s, &format!("{name} rec[{ri}].s"));
            }
            if let Some(u) = rrec.get("u") {
                assert_bits_eq(ct.recs[ri].u, u, &format!("{name} rec[{ri}].u"));
            }
        }

        for ev in curve["nurbs_eval"].as_array().unwrap() {
            let t = f64_from_rec(&ev["t"]);
            let got = nurbs_eval(&ctrl, &knots, t, 2);
            let exp_ders = ev["ders"].as_array().unwrap();
            assert_eq!(got.len(), exp_ders.len(), "{name} nurbs_eval({t}) len");
            for (di, dv) in exp_ders.iter().enumerate() {
                assert_bits_eq(got[di][0], &dv[0], &format!("{name} der[{di}].x at t={t}"));
                assert_bits_eq(got[di][1], &dv[1], &format!("{name} der[{di}].y at t={t}"));
            }
        }
    }
}

#[test]
fn contour_smoother_nodes_bit_exact() {
    let data = load_json("parity_math_vectors.json");
    let sm = &data["contour_smoother"];

    let cases: [(&str, Vec<Segment>); 4] = [
        (
            "square_90deg",
            vec![
                Segment::Line(Line::new(Point::new(0.0, 0.0), Point::new(50.0, 0.0))),
                Segment::Line(Line::new(Point::new(50.0, 0.0), Point::new(50.0, 50.0))),
                Segment::Line(Line::new(Point::new(50.0, 50.0), Point::new(0.0, 50.0))),
                Segment::Line(Line::new(Point::new(0.0, 50.0), Point::new(0.0, 0.0))),
            ],
        ),
        (
            "triangle_sharp",
            vec![
                Segment::Line(Line::new(Point::new(0.0, 0.0), Point::new(40.0, 0.0))),
                Segment::Line(Line::new(Point::new(40.0, 0.0), Point::new(0.0, 3.0))),
                Segment::Line(Line::new(Point::new(0.0, 3.0), Point::new(0.0, 0.0))),
            ],
        ),
        (
            "zigzag_short_lines",
            (0..12)
                .map(|i| {
                    let y0 = ((i % 2) as f64) * (0.5 + 0.3 * ((i % 5) as f64));
                    let j = i + 1;
                    let y1 = ((j % 2) as f64) * (0.5 + 0.3 * ((j % 5) as f64));
                    Segment::Line(Line::new(
                        Point::new(i as f64 * 1.7, y0),
                        Point::new(j as f64 * 1.7, y1),
                    ))
                })
                .collect(),
        ),
        (
            "arc_tangent_line",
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
        ),
    ];

    for (name, segs) in cases {
        let entry = &sm[name];
        let tol = entry["tol"].as_f64().unwrap();
        let got = smooth_nodes(&segs, tol);
        let exp = entry["nodes"].as_array().unwrap();
        assert_eq!(
            got.len(),
            entry["n_nodes"].as_u64().unwrap() as usize,
            "{name} len"
        );
        for (i, n) in exp.iter().enumerate() {
            if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
                assert_bits_eq(got[i][0], &n[0], &format!("{name}[{i}].s"));
                assert_bits_eq(got[i][1], &n[1], &format!("{name}[{i}].r"));
            } else {
                // Other OS/arch `libm` (`acos`/`atan2`) may differ by 1-2 ULP; near inflection
                // points where curvature k = 1/R -> 0 (`R > 100 mm`), check curvature `|1/got - 1/wr|`.
                let ws = f64_from_rec(&n[0]);
                let wr = f64_from_rec(&n[1]);
                assert!(
                    (got[i][0] - ws).abs() <= 5e-3 * ws.abs().max(1.0),
                    "{name}[{i}].s: got {} want {ws}",
                    got[i][0]
                );
                let gr = got[i][1];
                let r_ok = (gr - wr).abs() <= 5e-3 * wr.abs().max(1.0)
                    || (gr > 0.0 && wr > 0.0 && (1.0 / gr - 1.0 / wr).abs() <= 5e-3);
                assert!(
                    r_ok,
                    "{name}[{i}].r: got {gr} want {wr}",
                    name = name,
                    i = i
                );
            }
        }
    }
}

#[test]
fn scurve_profile_bit_exact() {
    let data = load_json("parity_math_vectors.json");
    for case in data["scurve_profile"].as_array().unwrap() {
        let name = case["name"].as_str().unwrap();
        let inp = &case["inputs"];
        let pr = scurve_profile(
            f64_from_rec(&inp["L"]),
            f64_from_rec(&inp["vs"]),
            f64_from_rec(&inp["vmax"]),
            f64_from_rec(&inp["ve"]),
            f64_from_rec(&inp["A"]),
            f64_from_rec(&inp["J"]),
        );
        let exp = &case["profile"];
        assert_bits_eq(pr.duration(), &exp["duration"], &format!("{name} duration"));
        for (i, tr) in exp["t"].as_array().unwrap().iter().enumerate() {
            assert_bits_eq(pr.t[i], tr, &format!("{name} t[{i}]"));
        }
        for (i, sr) in exp["s"].as_array().unwrap().iter().enumerate() {
            assert_bits_eq(pr.s[i], sr, &format!("{name} s[{i}]"));
        }
        for (si, samp) in case["samples"].as_array().unwrap().iter().enumerate() {
            let t = f64_from_rec(&samp["t"]);
            assert_bits_eq(
                pr.position(t),
                &samp["position"],
                &format!("{name} pos[{si}]"),
            );
            assert_bits_eq(
                pr.velocity(t),
                &samp["velocity"],
                &format!("{name} vel[{si}]"),
            );
        }
    }
}

#[test]
fn plan_velocity_bit_exact() {
    let data = load_json("parity_math_vectors.json");
    let plans = data["plan_velocity"].as_array().unwrap();
    assert_eq!(plans.len(), 2);

    let inputs = [
        (
            vec![
                PathPoint::new(0.0, 1e9, 100.0),
                PathPoint::new(50.0, 0.0, 100.0),
                PathPoint::new(100.0, 0.0, 100.0),
                PathPoint::new(150.0, 0.0, 100.0),
                PathPoint::new(200.0, 1e9, 100.0),
            ],
            PlannerParams::default(),
        ),
        (
            vec![
                PathPoint::new(0.0, 1e9, 150.0),
                PathPoint::new(10.0, 1e9, 150.0),
                PathPoint::new(12.5, 5.0, 150.0),
                PathPoint::new(16.0, 5.0, 150.0),
                PathPoint::new(26.0, 1e9, 150.0),
            ],
            PlannerParams {
                start_slow_len: 2.0,
                start_slow_vel: 20.0,
                end_slow_len: 1.5,
                end_slow_vel: 15.0,
                ..PlannerParams::default()
            },
        ),
    ];

    for (entry, (pts, prm)) in plans.iter().zip(inputs.iter()) {
        let name = entry["name"].as_str().unwrap();
        let pl = plan_velocity(pts, prm);
        assert_bits_eq(pl.duration, &entry["duration"], &format!("{name} duration"));
        assert_bits_eq(pl.length, &entry["length"], &format!("{name} length"));
        assert_eq!(
            pl.blocks.len(),
            entry["n_blocks"].as_u64().unwrap() as usize
        );
        let pv = entry["point_vel"].as_array().unwrap();
        for (i, r) in pv.iter().enumerate() {
            assert_bits_eq(pl.point_vel[i], r, &format!("{name} point_vel[{i}]"));
        }
        let s = pl.sample();
        assert_eq!(s.len(), entry["n_samples"].as_u64().unwrap() as usize);
        for (i, r) in entry["samples_head"].as_array().unwrap().iter().enumerate() {
            assert_bits_eq(s[i], r, &format!("{name} head[{i}]"));
        }
        let tail = entry["samples_tail"].as_array().unwrap();
        for (i, r) in tail.iter().enumerate() {
            assert_bits_eq(s[s.len() - tail.len() + i], r, &format!("{name} tail[{i}]"));
        }
    }
}

#[test]
fn emitter_dual_freq_clamp_carry_and_overspeed_bit_exact() {
    let data = load_json("parity_math_vectors.json");
    let emv = &data["emitter"];
    let m = MachineParams {
        pulses_per_mm_x: emv["machine"]["pulses_per_mm_x"].as_f64().unwrap(),
        pulses_per_mm_y: emv["machine"]["pulses_per_mm_y"].as_f64().unwrap(),
        max_step: emv["machine"]["max_step"].as_i64().unwrap() as i32,
        period_ms: 1.0,
    };
    let start = [
        f64_from_rec(&emv["init_pos"][0]),
        f64_from_rec(&emv["init_pos"][1]),
    ];
    let carry = [
        f64_from_rec(&emv["init_carry"][0]),
        f64_from_rec(&emv["init_carry"][1]),
    ];
    let mut em = Emitter::new(m, start, false, carry);
    assert_eq!(em.start_pulses[0], emv["start_pulses"][0].as_i64().unwrap());
    assert_eq!(em.start_pulses[1], emv["start_pulses"][1].as_i64().unwrap());

    for (ci, call) in emv["calls"].as_array().unwrap().iter().enumerate() {
        let inp = &call["input"];
        let before = em.wire.len();
        em.to(
            f64_from_rec(&inp["x"]),
            f64_from_rec(&inp["y"]),
            inp["laser"].as_bool().unwrap(),
            Some(inp["duty"].as_i64().unwrap() as i32),
            Some(inp["freq"].as_i64().unwrap() as i32),
            Some(inp["power"].as_i64().unwrap() as i32),
        );
        let exp_wire: Vec<Vec<u32>> = call["wire_items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| {
                w.as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_u64().unwrap() as u32)
                    .collect()
            })
            .collect();
        assert_eq!(
            &em.wire[before..],
            exp_wire.as_slice(),
            "emitter call[{ci}] wire"
        );
        assert_bits_eq(
            em.carry[0],
            &call["carry_after"][0],
            &format!("call[{ci}] carry[0]"),
        );
        assert_bits_eq(
            em.carry[1],
            &call["carry_after"][1],
            &format!("call[{ci}] carry[1]"),
        );
        assert_eq!(
            em.overspeed,
            call["overspeed_total"].as_u64().unwrap() as usize
        );
    }
    assert_eq!(em.steps, emv["final_steps"].as_u64().unwrap() as usize);
    assert_bits_eq(em.on_len, &emv["final_on_len"], "emitter final_on_len");
}

#[test]
fn manu_encoder_all_17_items_bit_exact() {
    let data = load_json("parity_math_vectors.json");
    let cfg = ManuProcessConfig {
        enabled: true,
        zf_type: 1,
        af_type: 1,
        af_axis: 4,
        zf_follow_speed: 50.0,
        zf_up_speed: 100.0,
        zf_dock_height: 10.0,
        crash_protect: true,
        crash_up_height: 5.0,
        crash_min_height: 1,
        laser_type: 0,
        laser_control: 1,
        laser_da_port: 0,
        do_laser: 1,
    };
    let mut layers = IndexMap::new();
    let mut lp = LayerParams::new(1);
    lp.speed = 100.0;
    lp.power_pct = 80.0;
    lp.frequency_hz = 5000.0;
    lp.duty_pct = 60.0;
    layers.insert(1, lp);

    let mut enc = ManuEncoder::new(cfg, layers, false, 0.0);
    let rows = data["manu_encoder"].as_array().unwrap();
    assert_eq!(rows.len(), 17);
    for row in rows {
        let label = row["cls_name"].as_str().unwrap();
        let it = &row["item"];
        let mi = ManuItem {
            cls: it["cls"].as_u64().unwrap() as u8,
            a: it["a"].as_i64().unwrap() as i32,
            b: it["b"].as_i64().unwrap() as i32,
            power: it["power"].as_u64().unwrap() as u16,
            c: it["c"].as_i64().unwrap() as i32,
            w10: it["w10"].as_u64().unwrap() as u16,
            duty: it["duty"].as_u64().unwrap() as u8,
            freq: it["freq"].as_u64().unwrap() as u16,
            value: it["value"].as_i64().unwrap() as i32,
        };
        let expected: Vec<Vec<u32>> = row["fifo_words"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| {
                w.as_array()
                    .unwrap()
                    .iter()
                    .map(|v| v.as_u64().unwrap() as u32)
                    .collect()
            })
            .collect();
        assert_eq!(enc.encode(&mi), expected, "ManuEncoder {label}");
    }
}

#[test]
fn modern_motion_ruckig_1d_profile_contract() {
    let req = Ruckig1DRequest {
        current_position: 0.0,
        current_velocity: 0.0,
        current_acceleration: 0.0,
        target_position: 50.0,
        target_velocity: 0.0,
        target_acceleration: 0.0,
        max_velocity: 200.0,
        max_acceleration: 2000.0,
        max_jerk: 16_000.0,
        delta_time: 0.001,
    };
    let res = plan_ruckig_1d(&req).expect("rsruckig 1D profile");
    assert!(res.duration > 0.0);
    assert!(!res.positions.is_empty());
    assert!((res.positions.last().copied().unwrap() - 50.0).abs() < 1e-3);
}
