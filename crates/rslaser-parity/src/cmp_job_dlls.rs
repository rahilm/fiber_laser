//! Live Wine verification of `cad_job_harness.exe` (`CADModule` job pipeline)
//! and `job_mainapp_harness.exe` (`MainApp.exe` job-builder sequences).

use crate::{ParityContext, ParityResult, Status, json_f64_vec, winpath};
use anyhow::{Result, bail};
use rslaser_parity_ports::sampling::SpeedCurve;
use serde_json::{Value, json};

/// Run `cad_job_harness.exe` live under Wine: contour body loading, primitive list,
/// `CInterpMrg` velocity/sample generation, and duty/frequency speed-curve lookup tables
/// compared against `rslaser_parity_ports::curvetable`.
pub fn run_cad_job(ctx: &mut ParityContext) -> Result<Vec<ParityResult>> {
    let dll = winpath(&ctx.orig_dir.join("Module").join("CADModule.dll"));
    let bodies_dir = ctx.out_dir.join("job").join("bodies");
    let body_path = bodies_dir.join("c000.txt");
    if !body_path.exists() {
        return Ok(vec![ParityResult::skip(
            "CADModule.job",
            "c000.txt",
            format!("missing {}", body_path.display()),
        )]);
    }

    let speeds = [0.0, 5.0, 10.0, 25.0, 50.0, 75.0, 100.0, 150.0];
    let speed_str = speeds
        .iter()
        .map(|s| format!("{s}"))
        .collect::<Vec<_>>()
        .join(" ");
    let p_nodes = [(0i32, 20i32), (50, 60), (100, 100)];
    let f_nodes = [(0i32, 20i32), (50, 60), (100, 100)];
    let pn_str = p_nodes
        .iter()
        .map(|(x, y)| format!("{x} {y}"))
        .collect::<Vec<_>>()
        .join(" ");
    let fn_str = f_nodes
        .iter()
        .map(|(x, y)| format!("{x} {y}"))
        .collect::<Vec<_>>()
        .join(" ");

    let lines = [
        format!("load {} 9", winpath(&body_path)),
        "info".to_string(),
        "prims".to_string(),
        "interp 2000 0.125 0.05 200 0 1 0 200 0 200 0.05 0 1 0 0".to_string(),
        format!(
            "curve 100 1 80 {} {pn_str} 1 5000 {} {fn_str}",
            p_nodes.len(),
            f_nodes.len()
        ),
        format!("duty {speed_str}"),
        format!("freq {speed_str}"),
    ];

    let res = ctx.run_harness("cad_job_harness.exe", &[dll], &(lines.join("\n") + "\n"))?;
    if res.len() != 1 + lines.len() {
        bail!(
            "cad_job_harness returned {} lines for {} expected",
            res.len(),
            1 + lines.len()
        );
    }
    let load = &res[1];
    let prims = &res[3];
    let interp = &res[4];
    let dll_duty: Vec<u8> = res[6]
        .get("v")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|x| x.as_u64().unwrap_or(0) as u8).collect())
        .unwrap_or_default();
    let dll_freq: Vec<u16> = res[7]
        .get("v")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|x| x.as_u64().unwrap_or(0) as u16).collect())
        .unwrap_or_default();

    let load_ok = load.get("ok").and_then(Value::as_i64) == Some(1);
    let n_prims = prims.get("n").and_then(Value::as_i64).unwrap_or(0);
    let s_vec = json_f64_vec(interp.get("s"));

    // Compare SpeedCurve lookup table directly against CADModule.dll 0x101049c0/0x10103030/0x10103120.
    // Nodes are (speed_pct, value_pct); base duty=80, base freq=5000, cut_speed=100.
    let duty_curve = SpeedCurve {
        speeds: p_nodes.iter().map(|&(x, _)| x as f64).collect(),
        values: p_nodes.iter().map(|&(_, y)| (y as f64) * 0.80).collect(),
    };
    let freq_curve = SpeedCurve {
        speeds: f_nodes.iter().map(|&(x, _)| x as f64).collect(),
        values: f_nodes.iter().map(|&(_, y)| (y as f64) * 50.0).collect(),
    };
    let rust_duty: Vec<u8> = speeds
        .iter()
        .map(|&v| duty_curve.eval(v).round_ties_even().clamp(0.0, 255.0) as u8)
        .collect();
    let rust_freq: Vec<u16> = speeds
        .iter()
        .map(|&v| freq_curve.eval(v).round_ties_even().clamp(0.0, 65535.0) as u16)
        .collect();

    Ok(vec![
        ParityResult::new(
            "CADModule.job: body load & CInterpMrg",
            "c000.txt (load + prims + interp)",
            if load_ok && n_prims > 0 && !s_vec.is_empty() {
                Status::Match
            } else {
                Status::Differ
            },
            "loads ok, prims > 0, non-empty samples",
            json!({
                "load_ok": load_ok,
                "n_prims": n_prims,
                "interp_rc": interp.get("rc"),
                "n_samples": s_vec.len(),
                "total": interp.get("total"),
            }),
        ),
        ParityResult::new(
            "CADModule job: duty/freq vs speed",
            "SpeedCurve power+freq linear tables",
            if dll_duty == rust_duty && dll_freq == rust_freq {
                Status::Match
            } else {
                Status::Differ
            },
            "exact u8 duty and u16 freq per speed",
            json!({
                "dll_duty": dll_duty,
                "rust_duty": rust_duty,
                "dll_freq": dll_freq,
                "rust_freq": rust_freq,
            }),
        )
        .with_responsible(if dll_duty == rust_duty && dll_freq == rust_freq {
            ""
        } else {
            "rslaser-parity-ports::curvetable::CurveTable"
        }),
    ])
}

/// Run `job_mainapp_harness.exe` live under Wine: map `MainApp.exe` and invoke its
/// job-builder functions (`sync`, `dly`, `loff`, `lon`, `goff`) to verify live harness parity.
pub fn run_mainapp_job(ctx: &mut ParityContext) -> Result<Vec<ParityResult>> {
    let exe = winpath(&ctx.orig_dir.join("MainApp.exe"));
    let dlldir = winpath(&ctx.orig_dir);

    let stdin = [
        "tmpl",
        "c 0x164 i32 -1",
        "c 0x163 u8 1",
        "sync 1",
        "sync 0",
        "dly 250 0",
        "lon 5000 60 1",
        "loff",
        "goff",
    ]
    .join("\n")
        + "\n";

    let res = ctx.run_harness("job_mainapp_harness.exe", &[exe, dlldir], &stdin)?;
    if res.len() < 6 {
        bail!(
            "job_mainapp_harness returned {} lines (expected >= 6)",
            res.len()
        );
    }
    if let Some(err) = res.iter().find(|r| r.get("error").is_some()) {
        bail!("job_mainapp_harness error: {err}");
    }

    let get_items = |cmd: &str| -> Vec<Vec<u64>> {
        res.iter()
            .find(|r| r.get("cmd").and_then(Value::as_str) == Some(cmd))
            .and_then(|r| r.get("items"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .map(|it| {
                        it.as_array()
                            .map(|w| w.iter().map(|v| v.as_u64().unwrap_or(0)).collect())
                            .unwrap_or_default()
                    })
                    .collect()
            })
            .unwrap_or_default()
    };

    // Each ManuItem is 7 u32 words: [a, b, power, c, (duty<<16)|w10, (cls<<16)|freq, value]
    let sync_items = get_items("sync");
    let dly_items = get_items("dly");
    let lon_items = get_items("lon");
    let loff_items = get_items("loff");

    let dly_ok = dly_items.len() == 1
        && dly_items[0].len() == 7
        && dly_items[0][0] == rslaser_protocol::manu::SUB_DELAY as u64
        && ((dly_items[0][5] >> 16) & 0xFF) == 1 // CLS_SYS
        && dly_items[0][6] == 250;
    let sync_ok = sync_items.len() == 1
        && sync_items[0].len() == 7
        && sync_items[0][0] == rslaser_protocol::manu::SUB_LASER_SYNC as u64
        && sync_items[0][1] == 1
        && ((sync_items[0][5] >> 16) & 0xFF) == 1; // CLS_SYS
    let lon_ok = !lon_items.is_empty()
        && lon_items.iter().any(|w| {
            w.len() == 7
                && ((w[5] >> 16) & 0xFF) == 1
                && (w[5] & 0xFFFF) == 5000
                && ((w[4] >> 16) & 0xFF) == 60
        });
    let loff_ok = !loff_items.is_empty();

    Ok(vec![
        ParityResult::new(
            "MainApp.job_builder.sequences",
            "live MainApp.exe harness (sync/dly/lon/loff/goff)",
            if sync_ok && dly_ok && lon_ok && loff_ok {
                Status::Match
            } else {
                Status::Differ
            },
            "exact ManuItem class/sub-op/freq/duty/delay words",
            json!({
                "sync_ok": sync_ok,
                "dly_ok": dly_ok,
                "lon_ok": lon_ok,
                "loff_ok": loff_ok,
                "dly_items": dly_items,
                "sync_items": sync_items,
                "lon_items": lon_items,
            }),
        )
        .with_note("MainApp.exe image mapped and invoked live under temporary Wine overlay"),
    ])
}
