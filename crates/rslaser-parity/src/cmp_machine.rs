//! App-level machine operation parity: `out/app_machine/capture/card_frames.jsonl` +
//! `timeline.json` decoded via `rslaser_protocol::frames` and replayed through `CardSimulator`.

use crate::cmp_app_frames::load_jsonl;
use crate::{ParityContext, ParityResult, Status, hex_decode, hex_encode, s32};
use indexmap::IndexMap;
use rslaser_controller::simulator::{CardSimulator, CardSimulatorConfig};
use rslaser_protocol::frames as F;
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
const REFUSED: &[&str] = &[
    "frame 边框",
    "dry run 空走",
    "start 开始",
    "breakpoint 断点定位",
];
const AREA: &str = "MainApp machine operations";

fn keep(q: &F::Request) -> bool {
    !POLL_READS.contains(&(q.func, q.addr, q.count)) && !LICENCE_REGS.contains(&q.addr)
}

fn fmt_req(q: &F::Request) -> String {
    let vals: Vec<i32> = q.values.iter().take(6).map(|&v| s32(v)).collect();
    format!("{:#x} {} x{} {:?}", q.func, q.addr, q.count, vals)
}

pub fn run(ctx: &ParityContext) -> Vec<ParityResult> {
    let cap_dir = ctx.out_dir.join("app_machine");
    let frames_path = cap_dir.join("capture").join("card_frames.jsonl");
    let timeline_path = cap_dir.join("timeline.json");
    if !frames_path.exists() || !timeline_path.exists() {
        return vec![ParityResult::skip(
            AREA,
            "machine_ops",
            format!("missing {} or timeline.json", frames_path.display()),
        )];
    }

    let rows = load_jsonl(&frames_path);
    let timeline: Vec<Value> = std::fs::read_to_string(&timeline_path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();

    let sim = CardSimulator::new(CardSimulatorConfig {
        homed: false,
        ..CardSimulatorConfig::default()
    });

    let mut bad_codec: Vec<Value> = Vec::new();
    let mut replay_exc: BTreeMap<String, Value> = BTreeMap::new();
    let mut timed_reqs: Vec<(f64, F::Request)> = Vec::new();
    let mut fifo_hits: Vec<String> = Vec::new();

    for r in &rows {
        let t = r.get("t").and_then(Value::as_f64).unwrap_or(0.0);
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
        if let Ok(again) = F::encode_request_tx(&q) {
            let ah = hex_encode(&again);
            if ah != rx_hex {
                bad_codec.push(json!({ "rx": &rx_hex[..rx_hex.len().min(60)], "reencoded": &ah[..ah.len().min(60)] }));
            }
        } else {
            bad_codec
                .push(json!({ "rx": &rx_hex[..rx_hex.len().min(60)], "err": "reencode failed" }));
        }

        let k_str = format!("func {:#x} addr {} count {}", q.func, q.addr, q.count);
        match sim.handle(&raw) {
            None => {
                replay_exc
                    .entry(k_str)
                    .or_insert_with(|| json!({ "err": "no reply" }));
            }
            Some(rep_bytes) => match F::decode_response(&rep_bytes, Some(q.tid)) {
                Ok(rep) if rep.is_exception() => {
                    replay_exc.entry(k_str).or_insert_with(|| {
                        json!({ "exc": rep.exception, "vals": q.values.iter().take(6).collect::<Vec<_>>() })
                    });
                }
                Err(e) => {
                    replay_exc
                        .entry(k_str)
                        .or_insert_with(|| json!({ "err": e.message }));
                }
                _ => {}
            },
        }

        if q.func == 0x40 && (q.addr == 102 || (q.addr == 103 && q.values.first() == Some(&2))) {
            fifo_hits.push(fmt_req(&q));
        }
        timed_reqs.push((t, q));
    }

    let mut out = vec![
        ParityResult::new(
            AREA,
            format!("frames codec ({} machine requests)", rows.len()),
            if bad_codec.is_empty() {
                Status::Match
            } else {
                Status::Differ
            },
            "byte-identical decode + re-encode of every MainApp machine packet",
            json!({
                "requests": rows.len(),
                "mismatches": bad_codec.iter().take(5).collect::<Vec<_>>(),
            }),
        )
        .with_responsible(if bad_codec.is_empty() {
            ""
        } else {
            "rslaser-protocol::frames"
        }),
        ParityResult::new(
            AREA,
            "CardSimulator replay (all machine operations)",
            if replay_exc.is_empty() {
                Status::Match
            } else {
                Status::Differ
            },
            "zero exception or missing replies replaying real MainApp machine traffic",
            json!({
                "requests_replayed": timed_reqs.len(),
                "replay_exceptions": replay_exc,
            }),
        )
        .with_responsible(if replay_exc.is_empty() {
            ""
        } else {
            "rslaser-controller::simulator::CardSimulator"
        }),
    ];

    // Parse timeline marks `[t_abs_start, t_abs_end]`
    let mut marks: IndexMap<String, (Option<f64>, Option<f64>)> = IndexMap::new();
    for ev in &timeline {
        let Some(what) = ev.get("what").and_then(Value::as_array) else {
            continue;
        };
        if what.len() < 2 || what[0].as_str() != Some("mark") {
            continue;
        }
        let Some(lab) = what[1].as_str() else {
            continue;
        };
        let t_abs = ev.get("t_abs").and_then(Value::as_f64);
        if let Some(base) = lab.strip_prefix("end ") {
            marks.entry(base.to_string()).or_insert((None, None)).1 = t_abs;
        } else {
            marks.entry(lab.to_string()).or_insert((None, None)).0 = t_abs;
        }
    }

    for &lab in REFUSED {
        if let Some(&(t0, t1)) = marks.get(lab) {
            let start = t0.unwrap_or(0.0);
            let end = t1.unwrap_or(f64::INFINITY);
            let seg: Vec<String> = timed_reqs
                .iter()
                .filter(|(t, q)| *t >= start && *t < end && keep(q))
                .map(|(_, q)| fmt_req(q))
                .collect();
            if seg.is_empty() && fifo_hits.is_empty() {
                out.push(ParityResult::skip(
                    AREA,
                    lab,
                    "refused by original (licence gate): 0 non-poll frames, 0 FIFO traffic",
                ));
            } else {
                out.push(ParityResult::new(
                    AREA,
                    lab,
                    Status::Error,
                    "0 FIFO/command traffic expected",
                    json!({ "segment": seg, "fifo": fifo_hits }),
                ));
            }
        }
    }

    // Summarize non-refused timeline action segments (verifying clean protocol decode & replay).
    let mut action_summary = serde_json::Map::new();
    for (lab, &(t0, t1)) in &marks {
        if REFUSED.contains(&lab.as_str()) {
            continue;
        }
        let Some(start) = t0 else { continue };
        let end = t1.unwrap_or(f64::INFINITY);
        let cmds: Vec<String> = timed_reqs
            .iter()
            .filter(|(t, q)| *t >= start && *t < end && keep(q))
            .map(|(_, q)| fmt_req(q))
            .collect();
        action_summary.insert(lab.clone(), json!(cmds.len()));
    }
    out.push(ParityResult::new(
        AREA,
        format!("timeline action windows ({} actions)", action_summary.len()),
        if !action_summary.is_empty() && replay_exc.is_empty() && bad_codec.is_empty() {
            Status::Match
        } else {
            Status::Differ
        },
        "all marked machine actions decoded & replayed cleanly",
        json!({ "actions_non_poll_counts": action_summary }),
    ));

    out
}
