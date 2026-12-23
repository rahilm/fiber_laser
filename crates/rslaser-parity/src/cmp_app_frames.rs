//! App-level card traffic parity: `out/app_startup/capture/card_frames.jsonl`
//! vs `rslaser_protocol::frames`, `rslaser_controller::simulator::CardSimulator`,
//! and `rslaser_supervisor::startup::default_fast_map`.

use crate::{ParityContext, ParityResult, Status, hex_decode, hex_encode};
use rslaser_controller::simulator::{CardSimulator, CardSimulatorConfig};
use rslaser_protocol::frames as F;
use rslaser_supervisor::startup::default_fast_map;
use serde_json::{Value, json};
use std::collections::BTreeMap;

const POLL_READS: &[(u8, u32, u16)] = &[
    (0x30, 1000, 36),
    (0x30, 2000, 50),
    (0x30, 50200, 100),
    (0x30, 50000, 26),
    (0x30, 60001, 120),
];
const LICENCE_REGS: &[u32] = &[59500];

pub fn load_jsonl(path: &std::path::Path) -> Vec<Value> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .collect()
}

pub fn run(ctx: &ParityContext) -> Vec<ParityResult> {
    let cap = ctx
        .out_dir
        .join("app_startup")
        .join("capture")
        .join("card_frames.jsonl");
    if !cap.exists() {
        return vec![ParityResult::skip(
            "MainApp card traffic",
            "startup",
            format!("missing {}", cap.display()),
        )];
    }
    let rows = load_jsonl(&cap);
    let mut out = Vec::new();

    let mut bad_codec: Vec<Value> = Vec::new();
    let mut cap_exc: BTreeMap<String, Value> = BTreeMap::new();
    let mut replay_exc: BTreeMap<String, Value> = BTreeMap::new();
    let mut startup_reqs = Vec::new();
    let mut fast_map_req: Option<Vec<u32>> = None;

    let sim = CardSimulator::new(CardSimulatorConfig::default());

    for r in &rows {
        let Some(rx_hex) = r.get("rx").and_then(Value::as_str) else {
            continue;
        };
        let Ok(raw) = hex_decode(rx_hex) else {
            bad_codec.push(json!({ "rx": rx_hex, "err": "bad hex" }));
            continue;
        };
        let q = match F::decode_request(&raw) {
            Ok(q) => q,
            Err(e) => {
                bad_codec.push(json!({ "rx": &rx_hex[..rx_hex.len().min(60)], "err": e.message }));
                continue;
            }
        };
        match F::encode_request_tx(&q) {
            Ok(again) => {
                let again_hex = hex_encode(&again);
                if again_hex != rx_hex {
                    bad_codec.push(json!({
                        "rx": &rx_hex[..rx_hex.len().min(60)],
                        "reencoded": &again_hex[..again_hex.len().min(60)],
                    }));
                }
            }
            Err(e) => {
                bad_codec.push(json!({ "rx": &rx_hex[..rx_hex.len().min(60)], "err": e.message }))
            }
        }

        let k_str = format!("func {:#x} addr {} count {}", q.func, q.addr, q.count);
        if let Some(tx_hex) = r.get("tx").and_then(Value::as_str) {
            match hex_decode(tx_hex)
                .ok()
                .and_then(|b| F::decode_response(&b, None).ok())
            {
                Some(rep) if rep.is_exception() => {
                    cap_exc.entry(k_str.clone()).or_insert_with(|| {
                        json!({ "exc": rep.exception, "vals": q.values.iter().take(6).collect::<Vec<_>>() })
                    });
                }
                None => {
                    cap_exc
                        .entry(k_str.clone())
                        .or_insert_with(|| json!({ "err": "decode_response failed" }));
                }
                _ => {}
            }
        } else {
            cap_exc
                .entry(k_str.clone())
                .or_insert_with(|| json!({ "err": "no reply" }));
        }

        match sim.handle(&raw) {
            None => {
                replay_exc
                    .entry(k_str.clone())
                    .or_insert_with(|| json!({ "err": "no reply" }));
            }
            Some(rep_bytes) => match F::decode_response(&rep_bytes, Some(q.tid)) {
                Ok(rep) if rep.is_exception() => {
                    replay_exc.entry(k_str.clone()).or_insert_with(|| {
                        json!({ "exc": rep.exception, "vals": q.values.iter().take(6).collect::<Vec<_>>() })
                    });
                }
                Err(e) => {
                    replay_exc
                        .entry(k_str.clone())
                        .or_insert_with(|| json!({ "err": e.message }));
                }
                _ => {}
            },
        }

        if q.func == 0x40 && q.addr == 60000 && fast_map_req.is_none() {
            fast_map_req = Some(q.values.clone());
        }
        startup_reqs.push(q);
    }

    let codec_ok = bad_codec.is_empty();
    out.push(
        ParityResult::new(
            "frames codec on MainApp traffic",
            format!("{} startup requests", rows.len()),
            if codec_ok {
                Status::Match
            } else {
                Status::Differ
            },
            "decode_request + encode_request_tx reproduce every captured frame byte-for-byte",
            json!({
                "requests": rows.len(),
                "mismatches": bad_codec.iter().take(5).collect::<Vec<_>>(),
            }),
        )
        .with_responsible(if codec_ok {
            ""
        } else {
            "rslaser-protocol::frames"
        }),
    );

    let sim_ok = cap_exc.is_empty() && replay_exc.is_empty();
    out.push(
        ParityResult::new(
            "simulator vs MainApp requests",
            "replies to original startup traffic",
            if sim_ok {
                Status::Match
            } else {
                Status::Differ
            },
            "no exception or missing replies (recorded & replayed through CardSimulator)",
            json!({
                "recorded_exceptions": cap_exc,
                "replay_exceptions": replay_exc,
            }),
        )
        .with_responsible(if sim_ok {
            ""
        } else {
            "rslaser-controller::simulator::CardSimulator"
        }),
    );

    // Check startup window up to servo-info read (REG 63000), excluding polls and licence reg 59500.
    let mut window = Vec::new();
    let mut saw_63000 = false;
    for q in &startup_reqs {
        if POLL_READS.contains(&(q.func, q.addr, q.count)) || LICENCE_REGS.contains(&q.addr) {
            continue;
        }
        window.push((q.func, q.addr, q.count));
        if q.func == 0x30 && q.addr == 63000 {
            saw_63000 = true;
            break;
        }
    }
    let expected_map = rslaser_supervisor::startup::pack_fast_map(&default_fast_map());
    let fast_map_ok = fast_map_req
        .as_deref()
        .is_some_and(|w| w == expected_map.as_slice());

    out.push(
        ParityResult::new(
            "startup handshake",
            "MainApp startup window & fast-status map",
            if saw_63000 && fast_map_ok {
                Status::Match
            } else {
                Status::Differ
            },
            "reached servo-info read (63000) and fast-status map (60000) matches default_fast_map",
            json!({
                "startup_window_len": window.len(),
                "saw_servo_info_63000": saw_63000,
                "fast_map_match": fast_map_ok,
                "expected_map_words": expected_map.len(),
                "actual_map_words": fast_map_req.as_ref().map(Vec::len),
            }),
        )
        .with_note("59500 (hardware challenge) is a licence gate, intentionally omitted")
        .with_responsible(if saw_63000 && fast_map_ok {
            ""
        } else {
            "rslaser-supervisor::startup"
        }),
    );

    out
}
