//! Red-phase regression tests for Wasm host HTTP 307 redirect handling on
//! Onshape HMAC-signed requests and 0-byte persistence JSON resilience.

use rslaser_services::intake::IntakeStore;
use rslaser_services::orders::OrderBook;
use rslaser_services::plugin_manager::PluginManager;
use rslaser_services::queue::JobQueue;
use rslaser_services::remnants::RemnantLibrary;
use rslaser_services::wasm_plugins::wit::rslaser::plugin::host_http::Host as _;
use rslaser_services::wasm_plugins::{Permissions, PluginHostPolicy, WasmHostState};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tempfile::tempdir;

#[derive(Debug, Clone)]
struct RecordedRequest {
    request_line: String,
    headers: Vec<(String, String)>,
}

#[test]
fn wasm_host_http_passes_307_to_onshape_hmac_caller_for_resigning() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
    let addr = listener.local_addr().expect("listener local_addr");
    let port = addr.port();
    let expected_location = format!("http://127.0.0.1:{port}/api/v6/documents/m/micro1");

    let recorded: Arc<Mutex<Vec<RecordedRequest>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded_srv = Arc::clone(&recorded);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_srv = Arc::clone(&stop);
    let location_srv = expected_location.clone();

    let server = std::thread::spawn(move || {
        while let Ok((mut stream, _)) = listener.accept() {
            if stop_srv.load(Ordering::Acquire) {
                break;
            }
            let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
                continue;
            }
            let request_line = request_line.trim_end().to_string();
            let mut headers = Vec::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" || line == "\n" {
                    break;
                }
                if let Some((k, v)) = line.split_once(':') {
                    headers.push((k.trim().to_string(), v.trim().to_string()));
                }
            }
            let is_initial = request_line.contains("/api/v6/documents/w/ws1");
            recorded_srv.lock().unwrap().push(RecordedRequest {
                request_line,
                headers,
            });
            let response = if is_initial {
                format!(
                    "HTTP/1.1 307 Temporary Redirect\r\nLocation: {location_srv}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
            } else {
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}"
                    .to_string()
            };
            let _ = stream.write_all(response.as_bytes());
        }
    });

    let mut state = WasmHostState::new(PluginHostPolicy {
        plugin_id: "onshape".into(),
        permissions: Permissions {
            network: vec!["127.0.0.1".into()],
            ..Default::default()
        },
        granted_hosts: vec!["127.0.0.1".into()],
        ..Default::default()
    });

    let start_url = format!("http://127.0.0.1:{port}/api/v6/documents/w/ws1");
    let res = state.request(
        "GET".into(),
        start_url,
        vec![
            ("On-Nonce".into(), "NONCE_INITIAL_012345".into()),
            ("Date".into(), "Wed, 23 Dec 2026 18:00:00 GMT".into()),
            ("Authorization".into(), "On AK_TEST:STALE_SIG_FOR_W".into()),
            ("Accept".into(), "application/json".into()),
        ],
        None,
    );

    // Wake and stop the loopback listener before asserting so failure never leaks a thread.
    stop.store(true, Ordering::Release);
    let _ = TcpStream::connect(addr);
    server.join().expect("join loopback server");

    let resp = res.expect("host-http request should succeed");
    let reqs = recorded.lock().unwrap();
    let req_summary: Vec<String> = reqs
        .iter()
        .map(|r| {
            let hdrs = r
                .headers
                .iter()
                .map(|(k, v)| format!("{k}: {v}"))
                .collect::<Vec<_>>()
                .join(", ");
            format!("{} [{hdrs}]", r.request_line)
        })
        .collect();
    assert_eq!(
        resp.status,
        307,
        "Onshape HMAC request must receive 307 so the guest can re-sign the redirect target; host followed redirect internally and made {} request(s): {}",
        reqs.len(),
        req_summary.join(" -> ")
    );
    let loc = resp
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("location"))
        .map(|(_, v)| v.as_str());
    assert_eq!(
        loc,
        Some(expected_location.as_str()),
        "307 response must preserve Location header for guest re-signing"
    );
    assert_eq!(
        reqs.len(),
        1,
        "host must not replay the stale /w/ws1 HMAC signature to /m/micro1"
    );
}

#[test]
fn zero_byte_orders_remnants_queue_and_installed_json_open_cleanly_without_bad_quarantine() {
    let dir = tempdir().expect("create temp data_dir");
    let data_dir = dir.path();
    let prod_dir = data_dir.join("production");
    std::fs::create_dir_all(&prod_dir).expect("create production dir");

    for name in ["orders.json", "remnants.json", "queue.json", "pending.json"] {
        std::fs::write(prod_dir.join(name), b"").expect("create 0-byte json file");
    }
    let plugins_dir = data_dir.join("plugins");
    std::fs::create_dir_all(&plugins_dir).expect("create plugins dir");
    std::fs::write(plugins_dir.join("installed.json"), b"").expect("create 0-byte installed.json");

    let orders = OrderBook::open_for_data_dir(data_dir).expect("open 0-byte orders.json");
    let remnants = RemnantLibrary::open(data_dir).expect("open 0-byte remnants.json");
    let queue = JobQueue::open(data_dir).expect("open 0-byte queue.json");
    let intake = IntakeStore::open(data_dir).expect("open 0-byte pending.json");
    let _pm = PluginManager::new(&plugins_dir);

    let mut failures = Vec::new();
    for (label, err, bad_path) in [
        (
            "orders.json",
            orders.load_error(),
            prod_dir.join("orders.json.bad"),
        ),
        (
            "remnants.json",
            remnants.load_error(),
            prod_dir.join("remnants.json.bad"),
        ),
        (
            "queue.json",
            queue.load_error(),
            prod_dir.join("queue.json.bad"),
        ),
        (
            "pending.json",
            intake.load_error(),
            prod_dir.join("pending.json.bad"),
        ),
    ] {
        if let Some(e) = err {
            failures.push(format!("{label}: unexpected load_error = {e}"));
        }
        if bad_path.exists() {
            failures.push(format!(
                "{label}: unexpectedly quarantined to {}",
                bad_path.display()
            ));
        }
    }
    if plugins_dir.join("installed.json.bad").exists() {
        failures.push("installed.json: unexpectedly quarantined to .bad".to_string());
    }

    assert!(
        failures.is_empty(),
        "0-byte JSON files must open cleanly without load_error or .bad quarantine:\n{}",
        failures.join("\n")
    );
}
