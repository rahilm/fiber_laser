//! `NCModule.dll` parity:
//! 1. `CExtModbus` (`nc_harness.exe`) byte-exact encode/decode vs `rslaser_protocol::frames`.
//! 2. `FUN_10043c20` (`nc_job_harness.exe`) `ManuItem` -> FIFO frames vs `rslaser_parity_ports::manu::ManuEncoder`.

use crate::{ParityContext, ParityResult, SeededRng, Status, hex_decode, hex_encode, winpath};
use anyhow::{Result, bail};
use indexmap::IndexMap;
use rslaser_model::LayerParams;
use rslaser_parity_ports::manu::{ManuEncoder, ManuProcessConfig};
use rslaser_protocol::frames::{self as F, Request, Response};
use rslaser_protocol::manu::{
    CLS_AFTER_GRADUAL, CLS_DWELL_3002, CLS_FINAL_LIFT, CLS_FIX_HEIGHT, CLS_FOLLOW, CLS_LIFT,
    CLS_MARKER, CLS_MOTION, CLS_PEAK, CLS_PIERCE_END, CLS_PIERCE_START, CLS_PRE_JUMP, CLS_SYS,
    CLS_WAIT_ZF, ManuItem,
};
use serde_json::{Value, json};

fn enc_cases() -> Vec<(String, u16, Vec<i64>)> {
    let mut rng = SeededRng::new(3);
    let mut c = vec![
        (
            "read 18 regs @10000 (log 13:34:44)".into(),
            0x02be,
            vec![0x30, 10000, 18],
        ),
        (
            "read 2 regs @1000 (checkMCStatus)".into(),
            1,
            vec![0x30, 1000, 2],
        ),
        ("read 26 regs @50000".into(), 2, vec![0x30, 50000, 26]),
        ("write 100 := 8888".into(), 5, vec![0x40, 100, 1, 8888]),
        (
            "write 101 := [9999,2,1,1] (output on)".into(),
            7,
            vec![0x40, 101, 4, 9999, 2, 1, 1],
        ),
        (
            "write 103 := 2 (start FIFO)".into(),
            0xffff,
            vec![0x40, 103, 1, 2],
        ),
        (
            "write negative values".into(),
            300,
            vec![0x40, 101, 3, -1, -123456, 0x7fffffff],
        ),
        ("bytes 0x20".into(), 9, vec![0x20, 0, 3, 1, 2, 3]),
        ("bytes 0x21".into(), 10, vec![0x21, 0, 2, 0xab, 0xcd]),
        ("bytes-at 0x26".into(), 11, vec![0x26, 500, 2, 7, 8]),
        ("count mismatch (rc 2)".into(), 12, vec![0x40, 100, 3, 1, 2]),
        ("too few words (rc 1)".into(), 13, vec![0x30, 1]),
    ];
    for (k, n) in [1usize, 7, 60, 300].into_iter().enumerate() {
        let mut words = vec![0x40i64, 102, (n + 1) as i64, (k + 1) as i64];
        for _ in 0..n {
            words.push((rng.next_u64() as i32) as i64);
        }
        c.push((format!("FIFO frame 102, {n} words"), 100 + k as u16, words));
    }
    for _ in 0..20 {
        let tid = (rng.next_u64() % 65536) as u16;
        let n = rng.range_i32(1, 39) as usize;
        let addr = (rng.next_u64() % 70000) as i64;
        let mut words = vec![0x40i64, addr, n as i64];
        for _ in 0..n {
            words.push((rng.next_u64() as i32) as i64);
        }
        c.push((format!("random write tid={tid} n={n}"), tid, words));
    }
    c
}

fn dec_cases() -> Vec<(String, u16, String)> {
    let mut rng = SeededRng::new(5);
    let resp_hex = |r: &Response| hex_encode(&F::encode_response_rx(r).unwrap());
    let mut c = vec![
        (
            "exception 0xb0 code 2 (log 13:34:44)".into(),
            0x02be,
            "02bed045000300b002".into(),
        ),
        ("short frame (rc 2)".into(), 1, "0001000000".into()),
        (
            "wrong tid (rc 4)".into(),
            2,
            resp_hex(&Response {
                func: 0x40,
                tid: 3,
                addr: 101,
                count: 4,
                values: vec![],
                exception: None,
                data: None,
            }),
        ),
        ("read reply length mismatch (rc 5)".into(), 4, {
            let h = resp_hex(&Response {
                func: 0x30,
                tid: 4,
                addr: 1000,
                count: 2,
                values: vec![1, 2],
                exception: None,
                data: None,
            });
            h[..h.len() - 4].to_string()
        }),
        ("bytes reply length mismatch (rc 6)".into(), 6, {
            let h = resp_hex(&Response {
                func: 0x20,
                tid: 6,
                addr: 0,
                count: 3,
                values: vec![1, 2, 3],
                exception: None,
                data: None,
            });
            h[..h.len() - 2].to_string()
        }),
        (
            "write reply".into(),
            7,
            resp_hex(&Response {
                func: 0x40,
                tid: 7,
                addr: 101,
                count: 4,
                values: vec![],
                exception: None,
                data: None,
            }),
        ),
        (
            "bytes-at reply".into(),
            8,
            resp_hex(&Response {
                func: 0x26,
                tid: 8,
                addr: 500,
                count: 2,
                values: vec![],
                exception: None,
                data: None,
            }),
        ),
        (
            "bytes reply".into(),
            9,
            resp_hex(&Response {
                func: 0x20,
                tid: 9,
                addr: 0,
                count: 3,
                values: vec![7, 8, 9],
                exception: None,
                data: None,
            }),
        ),
        ("unknown func 0x55".into(), 10, "000a00000003005507".into()),
        (
            "bytes2 0x21 reply (default branch)".into(),
            11,
            "000b000000070021030007080b".into(),
        ),
        (
            "exception 0xc0 code 4".into(),
            12,
            "000c0000000300c004".into(),
        ),
        (
            "exception 0xa6 code 1".into(),
            13,
            "000d0000000300a601".into(),
        ),
    ];
    for (k, n) in [0usize, 1, 18, 36, 144].into_iter().enumerate() {
        let vals: Vec<u32> = (0..n).map(|_| rng.next_u64() as u32).collect();
        let tid = (rng.next_u64() % 65536) as u16;
        c.push((
            format!("read reply {n} regs"),
            tid,
            resp_hex(&Response {
                func: 0x30,
                tid,
                addr: 1000 + k as u32,
                count: n as u16,
                values: vals,
                exception: None,
                data: None,
            }),
        ));
    }
    c
}

pub fn run_modbus(ctx: &mut ParityContext) -> Result<Vec<ParityResult>> {
    let ec = enc_cases();
    let dc = dec_cases();
    let dll = winpath(&ctx.orig_dir.join("Module").join("NCModule.dll"));
    let mut lines = Vec::with_capacity(ec.len() + dc.len());
    for (_, tid, words) in &ec {
        let ws = words
            .iter()
            .map(|w| w.to_string())
            .collect::<Vec<_>>()
            .join(" ");
        lines.push(format!("enc {tid} {ws}"));
    }
    for (_, tid, hx) in &dc {
        lines.push(format!("dec {tid} {hx}"));
    }
    let res = ctx.run_harness("nc_harness.exe", &[dll], &(lines.join("\n") + "\n"))?;
    if res.len() != 1 + ec.len() + dc.len() {
        bail!(
            "nc_harness returned {} lines for {} expected",
            res.len(),
            1 + ec.len() + dc.len()
        );
    }
    let eres = &res[1..1 + ec.len()];
    let dres = &res[1 + ec.len()..];
    let mut out = Vec::new();

    for ((name, tid, hx), d) in dc.iter().zip(dres.iter()) {
        let bytes = hex_decode(hx)?;
        let (rust_data, rust_rc) = match F::decode_response(&bytes, Some(*tid)) {
            Ok(resp) => (resp.as_data(), 0i64),
            Err(e) => (Vec::new(), e.code as i64),
        };
        let dll_rc = d.get("rc").and_then(Value::as_i64).unwrap_or(-1);
        let dll_data: Vec<u32> = d
            .get("data")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(|v| v.as_u64().unwrap_or(0) as u32).collect())
            .unwrap_or_default();
        let ok = dll_rc == rust_rc && (rust_rc != 0 || dll_data == rust_data);
        out.push(
            ParityResult::new(
                "NCModule.CExtModbus.decode",
                name.clone(),
                if ok { Status::Match } else { Status::Differ },
                "same vector<int> Data / same error code",
                json!({
                    "dll_rc": dll_rc,
                    "rust_rc": rust_rc,
                    "dll": dll_data.iter().take(8).collect::<Vec<_>>(),
                    "rust": rust_data.iter().take(8).collect::<Vec<_>>(),
                }),
            )
            .with_responsible(if ok {
                ""
            } else {
                "rslaser-protocol::frames::decode_response"
            }),
        );
    }

    for ((name, tid, words), d) in ec.iter().zip(eres.iter()) {
        let func = words[0] as u8;
        let addr = if matches!(func, 0x20 | 0x21) {
            0
        } else {
            words.get(1).copied().unwrap_or(0) as u32
        };
        let count = words.get(2).copied().unwrap_or(0) as u16;
        let values: Vec<u32> = if words.len() > 3 {
            words[3..].iter().map(|&w| w as u32).collect()
        } else {
            Vec::new()
        };
        let (rust_hex, rust_rc) = if words.len() < 3 {
            (None, 1i64)
        } else {
            let req = Request {
                func,
                addr,
                count,
                values,
                tid: *tid,
            };
            match F::encode_request_tx(&req) {
                Ok(frame) => (Some(hex_encode(&frame)), 0i64),
                Err(e) => (None, e.code as i64),
            }
        };
        let dll_rc = d.get("rc").and_then(Value::as_i64).unwrap_or(-1);
        let dll_hex = d
            .get("frame")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let ok = (dll_rc == 0 && rust_rc == 0 && dll_hex == rust_hex.as_deref())
            || (dll_rc != 0 && rust_hex.is_none() && dll_rc == rust_rc);
        out.push(
            ParityResult::new(
                "NCModule.CExtModbus.encode",
                name.clone(),
                if ok { Status::Match } else { Status::Differ },
                "byte-identical frame / same error code",
                json!({
                    "dll_rc": dll_rc,
                    "rust_rc": rust_rc,
                    "dll": dll_hex.unwrap_or("").chars().take(64).collect::<String>(),
                    "rust": rust_hex.as_deref().unwrap_or("").chars().take(64).collect::<String>(),
                }),
            )
            .with_responsible(if ok {
                ""
            } else {
                "rslaser-protocol::frames::encode_request"
            }),
        );
    }

    Ok(out)
}

// --------------------------------------------------------------------------- FUN_10043c20 FIFO packer

fn step_item(dx: i32, dy: i32, duty: u8, freq: u16, power: u16) -> ManuItem {
    ManuItem {
        cls: CLS_MOTION,
        a: dx,
        b: dy,
        power,
        c: 0,
        w10: 0,
        duty,
        freq,
        value: 1,
    }
}

fn sys_item(sub: i32, b: i32, freq: u16, duty: u8, value: i32) -> ManuItem {
    ManuItem {
        cls: CLS_SYS,
        a: sub,
        b,
        power: 0xFFFF,
        c: 0,
        w10: 0,
        duty,
        freq,
        value,
    }
}

fn item_line(it: &ManuItem) -> String {
    format!(
        "item {} {} {} {} {} {} {} {} {}",
        it.a, it.b, it.power, it.c, it.w10, it.duty, it.freq, it.cls, it.value
    )
}

fn default_layer() -> LayerParams {
    let mut lp = LayerParams::new(1);
    lp.speed = 100.0;
    lp.power_pct = 80.0;
    lp.frequency_hz = 3000.0;
    lp.duty_pct = 60.0;
    lp.gas = 1;
    lp.gas_pressure = 8.0;
    lp.cut_height = 1.2;
    lp
}

fn setup_lines(cfg: &ManuProcessConfig, dry: bool) -> Vec<String> {
    // Struct offsets from parity/compare/cmp_job_nc.py & rslaser_params.json
    vec![
        "reset".into(),
        format!("cfg 4870 i32 {}", cfg.zf_type), // ZF.ZFType
        format!("cfg 4980 i32 {}", cfg.af_type), // AF.AFType
        format!("cfg 4878 f64 {}", cfg.zf_follow_speed), // ZF.ZFFollowSpeed
        format!("cfg 4880 f64 {}", cfg.zf_up_speed), // ZF.ZFUpSpeed
        format!("cfg 4890 f64 {}", cfg.zf_dock_height), // ZF.ZFDockHeight
        format!("cfg 4847 u8 {}", u8::from(dry)),
        format!("cfg 4a51 u8 1"),
        format!("cfg 4ad8 i32 {}", cfg.af_axis),
        format!("cfg bc28 i32 1000"),
        format!("cfg bbd0 i32 4"),
        format!("cfg 4a4c i32 {}", cfg.laser_type),
        format!("cfg 4a50 i32 {}", cfg.laser_control),
        format!("cfg 4a54 i32 {}", cfg.laser_da_port),
        "cfg 483c i32 0".into(),
        "vm 860 i32 20000".into(),
        "vm 864 i32 20000".into(),
        "vm 868 i32 20000".into(),
        "vm 1190 i32 50".into(),
        "vm 3c u8 1".into(),
        "vm 3e u8 1".into(),
    ]
}

fn encode_rust_items(
    items: &[ManuItem],
    cfg: &ManuProcessConfig,
    layers: &IndexMap<i32, LayerParams>,
    dry: bool,
) -> Vec<Vec<Vec<u32>>> {
    let mut enc = ManuEncoder::new(cfg.clone(), layers.clone(), dry, 0.0);
    let mut groups = Vec::with_capacity(items.len());
    let mut stepped = false;
    for it in items {
        if it.cls == CLS_MOTION {
            let w = F::encode_step(it.a as i8, it.b as i8, it.freq, it.duty, it.power)
                .unwrap_or_default();
            groups.push(vec![w]);
            stepped = true;
            continue;
        }
        if stepped {
            enc.prev_cls = 0;
            stepped = false;
        }
        groups.push(enc.encode(it));
    }
    groups
}

pub fn run_fifo_packer(ctx: &mut ParityContext) -> Result<Vec<ParityResult>> {
    let dll = winpath(&ctx.orig_dir.join("Module").join("NCModule.dll"));
    let mut rng = SeededRng::new(20261018);

    let cfg = ManuProcessConfig {
        enabled: true,
        zf_type: 0,
        af_type: 0,
        laser_control: 1,
        ..ManuProcessConfig::default()
    };
    let mut layers = IndexMap::new();
    layers.insert(1, default_layer());

    let mut rand_motion = Vec::with_capacity(600);
    for _ in 0..600 {
        let dx = rng.range_i32(-127, 127);
        let dy = rng.range_i32(-127, 127);
        let duty = *rng.choose(&[0u8, 0, 1, 50, 100, 255]);
        let freq = *rng.choose(&[0u16, 1, 255, 256, 3000, 5000, 20000, 65535]);
        let power = *rng.choose(&[0xFFFFu16, 0, 1234, 0x8000]);
        rand_motion.push(step_item(dx, dy, duty, freq, power));
    }

    let mut sys_batch = vec![step_item(0, 0, 0, 0, 0xFFFF)];
    for (f, d) in [(5000u16, 50u8), (1, 0), (20000, 255), (0, 10)] {
        sys_batch.push(sys_item(1, 0, f, d, 0));
    }
    sys_batch.push(sys_item(2, 0, 1000, 20, 0));
    for (ch, v) in [(0, 5000), (1, 10000), (2, 0)] {
        sys_batch.push(sys_item(3, ch, 0, 0, v));
    }
    for (p, v) in [
        (0, 1),
        (3, 0),
        (9, 1),
        (10, 1),
        (17, 0),
        (25, 1),
        (26, 1),
        (-1, 1),
    ] {
        sys_batch.push(sys_item(4, p, 0, 0, v));
    }
    for v in [0, 1, 250, -5] {
        sys_batch.push(sys_item(5, 0, 0, 0, v));
    }

    let marker_batch = vec![
        step_item(5, -5, 50, 3000, 0xFFFF),
        ManuItem {
            cls: CLS_MARKER,
            value: 1,
            ..ManuItem::default()
        },
        sys_item(5, 0, 0, 0, 10),
        step_item(1, 1, 0, 3000, 0xFFFF),
        ManuItem {
            cls: CLS_DWELL_3002,
            value: 15,
            ..ManuItem::default()
        },
        ManuItem {
            cls: CLS_PIERCE_START,
            value: 1,
            ..ManuItem::default()
        },
        ManuItem {
            cls: CLS_PIERCE_END,
            value: 1,
            ..ManuItem::default()
        },
        ManuItem {
            cls: CLS_WAIT_ZF,
            value: 1,
            ..ManuItem::default()
        },
        ManuItem {
            cls: CLS_FOLLOW,
            value: 1,
            ..ManuItem::default()
        },
        ManuItem {
            cls: CLS_LIFT,
            value: 1,
            ..ManuItem::default()
        },
        ManuItem {
            cls: CLS_FINAL_LIFT,
            value: 1,
            ..ManuItem::default()
        },
        ManuItem {
            cls: CLS_FIX_HEIGHT,
            value: 1,
            ..ManuItem::default()
        },
        ManuItem {
            cls: CLS_PEAK,
            value: 1,
            ..ManuItem::default()
        },
        ManuItem {
            cls: CLS_PRE_JUMP,
            value: 1,
            ..ManuItem::default()
        },
        ManuItem {
            cls: CLS_AFTER_GRADUAL,
            value: 1,
            ..ManuItem::default()
        },
    ];

    let edge_motion = vec![
        (0, 0, 0),
        (1, -1, 50),
        (-1, 1, 50),
        (127, -127, 100),
        (-127, 127, 100),
        (5, 0, 0),
        (-5, 0, 0),
        (0, 0, 30),
        (-3, -3, 255),
        (0, -1, 1),
        (0, 0, 1),
    ]
    .into_iter()
    .map(|(dx, dy, d)| step_item(dx, dy, d, 5000, 0xFFFF))
    .collect::<Vec<_>>();

    let freq_power = vec![
        step_item(3, 4, 0, 0, 0xFFFF),
        step_item(3, 4, 7, 0, 0xFFFF),
        step_item(-3, 4, 7, 0x1234, 0xABCD),
    ];

    let cases: Vec<(&str, Vec<ManuItem>, bool)> = vec![
        ("motion: edge deltas", edge_motion, false),
        (
            "motion: 600 random samples (several frames)",
            rand_motion,
            false,
        ),
        (
            "motion: freq 0 -> 5000, power without duty",
            freq_power,
            false,
        ),
        ("sys: laser/freq/DA/DO/delay", sys_batch, false),
        ("marker & dry-run process classes", marker_batch, true),
    ];

    let mut stdin_lines = Vec::new();
    for (_, items, dry) in &cases {
        stdin_lines.extend(setup_lines(&cfg, *dry));
        for it in items {
            stdin_lines.push(item_line(it));
        }
        stdin_lines.push("run".into());
    }

    let res = ctx.run_harness(
        "nc_job_harness.exe",
        &[dll],
        &(stdin_lines.join("\n") + "\n"),
    )?;
    let runs: Vec<&Value> = res
        .iter()
        .filter(|v| v.get("cmd").and_then(Value::as_str) == Some("run"))
        .collect();
    if runs.len() != cases.len() {
        bail!(
            "nc_job_harness returned {} run lines for {} cases (total lines: {})",
            runs.len(),
            cases.len(),
            res.len()
        );
    }

    let mut out = Vec::new();
    for ((name, items, dry), d) in cases.iter().zip(runs.iter()) {
        let frames_json = d
            .get("frames")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let mut dll_words = Vec::new();
        let mut hdr_ok = true;
        for fr in frames_json {
            let ws: Vec<u32> = fr
                .as_array()
                .map(|a| a.iter().map(|v| v.as_i64().unwrap_or(0) as u32).collect())
                .unwrap_or_default();
            if ws.len() < 4
                || ws[0] != 0x40
                || ws[1] != 0x66
                || ws[3] != 0
                || ws[2] as usize != ws.len() - 3
            {
                hdr_ok = false;
            } else {
                dll_words.extend_from_slice(&ws[4..]);
            }
        }
        let groups = encode_rust_items(items, &cfg, &layers, *dry);
        let rust_words: Vec<u32> = groups
            .iter()
            .flat_map(|g| g.iter())
            .flat_map(|w| w.iter().copied())
            .collect();
        let ok = hdr_ok && dll_words == rust_words;
        let first_diff = dll_words
            .iter()
            .zip(rust_words.iter())
            .position(|(a, b)| a != b);
        out.push(
            ParityResult::new(
                "NCModule.FUN_10043c20 items",
                *name,
                if ok { Status::Match } else { Status::Differ },
                "word-identical FIFO payload items",
                json!({
                    "header_ok": hdr_ok,
                    "dll_frames": frames_json.len(),
                    "dll_words": dll_words.len(),
                    "rust_words": rust_words.len(),
                    "first_diff": first_diff,
                }),
            )
            .with_responsible(if ok {
                ""
            } else {
                "rslaser-parity-ports::manu::ManuEncoder"
            }),
        );
    }

    Ok(out)
}
