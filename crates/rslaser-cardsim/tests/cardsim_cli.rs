//! Tests for `rslaser-cardsim` CLI flags and `--capture-jsonl` parity capture output.

use clap::Parser;
use rslaser_cardsim::{CardSimArgs, run_cardsim};
use rslaser_protocol::frames::{self as F, Request};
use std::net::UdpSocket;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[test]
fn cli_parses_all_flags() {
    let args = CardSimArgs::parse_from([
        "rslaser-cardsim",
        "--host",
        "127.0.0.1",
        "--port",
        "0",
        "--pessimistic",
        "--duplicate-fifo",
        "dedupe",
        "--capture-jsonl",
        "/tmp/cap.jsonl",
        "--homed",
        "--onboard-zf",
    ]);
    let cfg = args.to_sim_config().unwrap();
    assert!(cfg.pessimistic);
    assert!(cfg.homed);
    assert!(cfg.onboard_zf);
    assert_eq!(cfg.duplicate_fifo.as_str(), "dedupe");
    assert_eq!(args.control_port, 5020);
    assert_eq!(args.parsed_sink_udp_ports().unwrap(), vec![999, 888, 666]);
    assert_eq!(args.parsed_sink_tcp_ports().unwrap(), vec![10001, 9001]);
}

#[test]
fn run_cardsim_captures_jsonl_frames_over_udp() {
    let dir = tempfile::tempdir().unwrap();
    let cap_path = dir.path().join("capture.jsonl");
    let args = CardSimArgs {
        host: "127.0.0.1".into(),
        port: 0,
        tcp: false,
        pessimistic: true,
        duplicate_fifo: "accept-twice".into(),
        capture_jsonl: Some(cap_path.clone()),
        homed: true,
        onboard_zf: false,
        ..CardSimArgs::default()
    };
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = std::sync::mpsc::channel();
    let sim = run_cardsim(
        &args,
        stop.clone(),
        Some(Box::new(move |port| {
            let _ = tx.send(port);
        })),
    )
    .unwrap();
    let port = rx.recv_timeout(Duration::from_secs(3)).unwrap();
    let sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    sock.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let req = Request {
        func: rslaser_protocol::Func::Read as u8,
        addr: F::REG_STATUS_RO,
        count: 2,
        values: Vec::new(),
        tid: 7,
    };
    let raw = F::encode_request_tx(&req).unwrap();
    sock.send_to(&raw, ("127.0.0.1", port)).unwrap();
    let mut buf = [0u8; 256];
    let (n, _) = sock.recv_from(&mut buf).unwrap();
    let resp = F::decode_response(&buf[..n], Some(7)).unwrap();
    assert_eq!(resp.values[1], 20177);

    stop.store(true, Ordering::SeqCst);
    sim.stop();
    let text = std::fs::read_to_string(&cap_path).unwrap();
    let lines: Vec<serde_json::Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(lines.len() >= 2);
    assert_eq!(lines[0]["dir"], "rx");
    assert_eq!(lines[1]["dir"], "tx");
}
