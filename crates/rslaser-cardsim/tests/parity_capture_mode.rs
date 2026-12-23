//! Integration tests for `rslaser-cardsim --parity-capture-dir` (`capture_sim.py` drop-in mode).

use clap::Parser;
use rslaser_cardsim::{CardSimArgs, start_cardsim_service};
use rslaser_protocol::Func;
use rslaser_protocol::frames::{self as F, Request};
use serde_json::Value;
use std::io::Write;
use std::net::{TcpStream, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

fn read_jsonl(path: &std::path::Path) -> Vec<Value> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn wait_for_lines(path: &std::path::Path, min_count: usize) -> Vec<Value> {
    for _ in 0..80 {
        if path.exists() {
            let rows = read_jsonl(path);
            if rows.len() >= min_count {
                return rows;
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    read_jsonl(path)
}

#[test]
fn cli_parses_parity_capture_flags() {
    let args = CardSimArgs::parse_from([
        "rslaser-cardsim",
        "--port",
        "502",
        "--parity-capture-dir",
        "/tmp/parity-cap",
        "--control-port",
        "5021",
        "--sink-udp-ports",
        "1999,1888",
        "--sink-tcp-ports",
        "11001",
    ]);
    assert_eq!(args.port, 502);
    assert_eq!(args.control_port, 5021);
    assert_eq!(
        args.parity_capture_dir.as_deref().unwrap(),
        std::path::Path::new("/tmp/parity-cap")
    );
    assert_eq!(args.parsed_sink_udp_ports().unwrap(), vec![1999, 1888]);
    assert_eq!(args.parsed_sink_tcp_ports().unwrap(), vec![11001]);
}

#[test]
fn parity_capture_dir_logs_card_frames_sinks_and_control_udp() {
    let dir = tempfile::tempdir().unwrap();
    let outdir = dir.path().join("capture");
    let args = CardSimArgs {
        host: "127.0.0.1".into(),
        port: 0,
        parity_capture_dir: Some(outdir.clone()),
        control_port: 0,
        sink_udp_ports: "0,0".into(),
        sink_tcp_ports: "0".into(),
        homed: true,
        ..CardSimArgs::default()
    };
    let stop = Arc::new(AtomicBool::new(false));
    let svc = start_cardsim_service(&args, stop, None).unwrap();
    let card_port = svc.card_port;
    let ctrl_port = svc.control_port.expect("control UDP socket bound");
    assert_eq!(svc.udp_sink_ports.len(), 2);
    assert_eq!(svc.tcp_sink_ports.len(), 1);

    // 1. Simulated MainApp.exe UDP card requests (hello + status read)
    let card_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    card_sock
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let hello = Request {
        func: Func::Write as u8,
        addr: F::REG_CONTROL,
        count: 1,
        values: vec![F::CONTROL_HELLO],
        tid: 1,
    };
    let hello_raw = F::encode_request_tx(&hello).unwrap();
    card_sock
        .send_to(&hello_raw, ("127.0.0.1", card_port))
        .unwrap();
    let mut buf = [0u8; 4096];
    let (n, _) = card_sock.recv_from(&mut buf).unwrap();
    let hello_rep = F::decode_response(&buf[..n], Some(1)).unwrap();
    assert!(!hello_rep.is_exception());

    let status_req = Request {
        func: Func::Read as u8,
        addr: F::REG_STATUS_RO,
        count: 2,
        values: Vec::new(),
        tid: 2,
    };
    let status_raw = F::encode_request_tx(&status_req).unwrap();
    card_sock
        .send_to(&status_raw, ("127.0.0.1", card_port))
        .unwrap();
    let (n, _) = card_sock.recv_from(&mut buf).unwrap();
    let status_rep = F::decode_response(&buf[..n], Some(2)).unwrap();
    assert_eq!(status_rep.values[1], 20177);

    // 2. UDP peripheral sinks
    let sink_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    let sink_peer_port = sink_sock.local_addr().unwrap().port();
    let (udp_name0, udp_port0) = &svc.udp_sink_ports[0];
    let udp_payload = b"\xde\xad\xbe\xef";
    sink_sock
        .send_to(udp_payload, ("127.0.0.1", *udp_port0))
        .unwrap();

    // 3. TCP peripheral sink
    let (tcp_name0, tcp_port0) = &svc.tcp_sink_ports[0];
    {
        let mut stream = TcpStream::connect(("127.0.0.1", *tcp_port0)).unwrap();
        stream.write_all(b"LASER?").unwrap();
        stream.flush().unwrap();
    }

    // 4. Control UDP JSON commands (`idle`, `state`, invalid op)
    let ctrl_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
    ctrl_sock
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();

    ctrl_sock
        .send_to(
            br#"{"op":"idle","timeout_ms":1000}"#,
            ("127.0.0.1", ctrl_port),
        )
        .unwrap();
    let (n, _) = ctrl_sock.recv_from(&mut buf).unwrap();
    let idle_resp: Value = serde_json::from_slice(&buf[..n]).unwrap();
    assert_eq!(idle_resp["ok"], true);
    assert_eq!(idle_resp["idle"], true);

    ctrl_sock
        .send_to(br#"{"op":"state"}"#, ("127.0.0.1", ctrl_port))
        .unwrap();
    let (n, _) = ctrl_sock.recv_from(&mut buf).unwrap();
    let state_resp: Value = serde_json::from_slice(&buf[..n]).unwrap();
    assert_eq!(state_resp["ok"], true);
    assert_eq!(state_resp["port"], card_port);
    assert_eq!(state_resp["requests"], 2);
    assert_eq!(state_resp["control"], F::CONTROL_HELLO);
    assert_eq!(state_resp["axes"].as_array().unwrap().len(), F::N_AXES);
    assert_eq!(state_resp["axes"][0]["homed"], true);

    ctrl_sock
        .send_to(br#"{"op":"bogus"}"#, ("127.0.0.1", ctrl_port))
        .unwrap();
    let (n, _) = ctrl_sock.recv_from(&mut buf).unwrap();
    let err_resp: Value = serde_json::from_slice(&buf[..n]).unwrap();
    assert_eq!(err_resp["ok"], false);

    // Wait for sink JSONL flushes before stopping
    let card_rows = wait_for_lines(&outdir.join("card_frames.jsonl"), 2);
    let udp_rows = wait_for_lines(&outdir.join(format!("{udp_name0}.jsonl")), 1);
    let tcp_rows = wait_for_lines(&outdir.join(format!("{tcp_name0}.jsonl")), 2);

    svc.stop();

    // Verify `card_frames.jsonl` schema matches capture_sim.py: {"t": ..., "rx": "<hex>", "tx": "<hex>"}
    assert_eq!(card_rows.len(), 2);
    assert!(card_rows[0]["t"].as_f64().unwrap() > 1_000_000_000.0);
    assert_eq!(
        card_rows[0]["rx"].as_str().unwrap(),
        hello_raw
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    assert_eq!(
        card_rows[1]["rx"].as_str().unwrap(),
        status_raw
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    let tx1_hex = card_rows[1]["tx"].as_str().unwrap();
    let tx1: Vec<u8> = (0..tx1_hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&tx1_hex[i..i + 2], 16).unwrap())
        .collect();
    assert_eq!(F::decode_response(&tx1, Some(2)).unwrap().values[1], 20177);

    // Verify UDP sink log schema
    assert_eq!(udp_rows.len(), 1);
    assert_eq!(udp_rows[0]["port"], *udp_port0);
    assert_eq!(udp_rows[0]["peer"], sink_peer_port);
    assert_eq!(udp_rows[0]["rx"], "deadbeef");
    assert!(udp_rows[0]["t"].is_f64());

    // Verify TCP sink log schema
    assert_eq!(tcp_rows.len(), 2);
    assert_eq!(tcp_rows[0]["port"], *tcp_port0);
    assert_eq!(tcp_rows[0]["event"], "connect");
    assert!(tcp_rows[0]["peer"].is_u64());
    assert_eq!(tcp_rows[1]["port"], *tcp_port0);
    assert_eq!(tcp_rows[1]["rx"], "4c415345523f");
}
