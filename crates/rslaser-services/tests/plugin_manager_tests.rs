//! Integration tests for downloadable add-on `PluginManager`, unified Wasm + `native-ipc`
//! worker runtimes, fail-closed pendant safety, `RichUiPanelSpec`, and `WasmHostState` hooks.

use ed25519_dalek::{Signer, SigningKey};
use parking_lot::Mutex;
use rslaser_model::Segment;
use rslaser_notify::secrets::SecretStore;
use rslaser_services::plugin_manager::{
    PendantHostSink, PendantMachineStatus, PluginManager, current_host_platform,
};
use rslaser_services::wasm_plugins::{
    Permissions, PluginError, PluginHostEffect, PluginHostPolicy, WasmHostState,
    wit::rslaser::plugin::host_config::Host as _,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::tempdir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root")
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex_encode(&h.finalize())
}

fn sha256_b64url_nopad(bytes: &[u8]) -> String {
    const TBL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut h = Sha256::new();
    h.update(bytes);
    let digest = h.finalize();
    let mut out = String::with_capacity(43);
    for chunk in digest.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TBL[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TBL[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TBL[((triple >> 6) & 0x3F) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TBL[(triple & 0x3F) as usize] as char);
        }
    }
    out
}

#[derive(Default)]
struct RecordingPendantSink {
    events: Mutex<Vec<String>>,
}

impl RecordingPendantSink {
    fn snapshot(&self) -> Vec<String> {
        self.events.lock().clone()
    }
}

impl PendantHostSink for RecordingPendantSink {
    fn jog_start(&self, axis: &str, dir: i32, fast: bool) {
        self.events
            .lock()
            .push(format!("jog_start:{axis}:{dir}:{fast}"));
    }

    fn jog_stop(&self, axis: Option<&str>) {
        self.events
            .lock()
            .push(format!("jog_stop:{}", axis.unwrap_or("ALL")));
    }

    fn jog_keepalive(&self) {
        self.events.lock().push("jog_keepalive".to_string());
    }

    fn jog_step(&self, axis: &str, dir: i32, step_mm: f64, fast: bool) {
        self.events
            .lock()
            .push(format!("jog_step:{axis}:{dir}:{step_mm}:{fast}"));
    }

    fn emergency_stop(&self, reason: &str) {
        self.events.lock().push(format!("estop:{reason}"));
    }

    fn pause_job(&self) {
        self.events.lock().push("pause_job".to_string());
    }

    fn set_red_light(&self, on: bool) -> Result<(), String> {
        self.events.lock().push(format!("red_light:{on}"));
        Ok(())
    }

    fn home_xy(&self) {
        self.events.lock().push("home_xy".to_string());
    }
}

fn build_mock_native_addon_binary() -> Vec<u8> {
    let src = r#"use std::io::{BufRead, Write};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn send_line(s: &str) {
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    let _ = out.write_all(s.as_bytes());
    let _ = out.write_all(b"\n");
    let _ = out.flush();
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 32);
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

fn make_panel(pill: &str) -> String {
    format!(
        "{{\"title\":\"Mock Pendant\",\"subtitle\":\"Ready\",\"status_pill\":\"{}\",\"close_modal\":false,\"elements\":[{{\"heading\":\"MPG\"}},{{\"xy_pad_gauge\":{{\"id\":\"stick\",\"label\":\"Left Stick\",\"x\":0.0,\"y\":0.0,\"inner_deadzone\":0.18,\"outer_saturation\":0.95,\"curved_output\":0.0,\"dpad\":[0,0],\"status\":\"NEUTRAL\"}}}},{{\"action_button\":{{\"id\":\"jog_x\",\"label\":\"Jog X\",\"enabled\":true,\"primary\":true}}}}]}}",
        json_escape(pill)
    )
}

fn extract_str<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let pat = format!("\"{key}\":");
    let rest = line.split_once(&pat)?.1.trim_start();
    let after_quote = rest.strip_prefix('"')?;
    let end = after_quote.find('"')?;
    Some(&after_quote[..end])
}

fn extract_u64(line: &str, key: &str) -> u64 {
    let pat = format!("\"{key}\":");
    let Some((_, rest)) = line.split_once(&pat) else {
        return 0;
    };
    let digits: String = rest
        .trim_start()
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse::<u64>().unwrap_or(0)
}

fn main() {
    let mode = std::env::var("MOCK_ADDON_MODE").unwrap_or_else(|_| "normal".to_string());
    let stdin = std::io::stdin();
    for line_res in stdin.lock().lines() {
        let Ok(line) = line_res else { break };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let op = extract_str(trimmed, "op").unwrap_or("");
        let req_id = extract_u64(trimmed, "req_id");
        match op {
            "init" => continue,
            "describe" => {
                send_line(&format!(
                    "{{\"op\":\"response\",\"req_id\":{req_id},\"ok\":true,\"metadata\":{{\"id\":\"mock_pendant\",\"name\":\"Mock Pendant\",\"version\":\"0.1.0\",\"api_version\":\"3.0.0\",\"summary\":\"Zero-emission test pendant\",\"commands\":[],\"workspaces\":[{{\"id\":\"ws_pendant\",\"title\":\"MPG Pendant...\",\"icon\":null,\"order\":50,\"min_mode\":\"operator\",\"slot\":\"machine.pendant\",\"description\":\"Test pendant slot\"}}]}}}}"
                ));
            }
            "activate" => {
                send_line(&format!("{{\"op\":\"response\",\"req_id\":{req_id},\"ok\":true}}"));
                send_line("{\"op\":\"save_setting\",\"key\":\"plugin.mock_pendant.step_mm\",\"value\":2.5}");
                send_line("{\"op\":\"save_setting\",\"key\":\"safety.bypass\",\"value\":true}");
                if mode == "hang_on_jog" {
                    send_line("{\"op\":\"pendant_cmd\",\"cmd\":{\"kind\":\"jog_start\",\"axis\":\"X\",\"direction\":1,\"fast\":false}}");
                    std::thread::sleep(Duration::from_secs(2));
                    std::process::exit(0);
                } else if mode == "crash_on_jog" {
                    send_line("{\"op\":\"pendant_cmd\",\"cmd\":{\"kind\":\"jog_start\",\"axis\":\"Y\",\"direction\":-1,\"fast\":true}}");
                    std::process::exit(1);
                }
            }
            "render_workspace" => {
                let panel = make_panel("MPG: X · READY");
                send_line(&format!(
                    "{{\"op\":\"response\",\"req_id\":{req_id},\"ok\":true,\"result_json\":\"{}\"}}",
                    json_escape(&panel)
                ));
            }
            "ui_event" => {
                if trimmed.contains("jog_x") {
                    send_line("{\"op\":\"pendant_cmd\",\"cmd\":{\"kind\":\"jog_start\",\"axis\":\"X\",\"direction\":1,\"fast\":false}}");
                    send_line("{\"op\":\"pendant_cmd\",\"cmd\":{\"kind\":\"jog_keepalive\"}}");
                    send_line("{\"op\":\"pendant_cmd\",\"cmd\":{\"kind\":\"arm\"}}");
                    send_line("{\"op\":\"pendant_cmd\",\"cmd\":{\"kind\":\"emergency_stop\",\"reason\":\"test E-Stop\"}}");
                    let panel = make_panel("MPG: E-STOPPED");
                    send_line(&format!(
                        "{{\"op\":\"panel_push\",\"workspace_id\":\"ws_pendant\",\"panel\":{panel}}}"
                    ));
                }
                let updated = make_panel("MPG: X · UPDATED");
                send_line(&format!(
                    "{{\"op\":\"response\",\"req_id\":{req_id},\"ok\":true,\"result_json\":\"{}\"}}",
                    json_escape(&updated)
                ));
            }
            "machine_status" => {
                let ts_ms = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_millis() as u64;
                send_line(&format!("{{\"op\":\"heartbeat\",\"ts_ms\":{ts_ms}}}"));
            }
            "shutdown" => break,
            _ => {}
        }
    }
}
"#;
    let build_dir = tempdir().expect("tempdir for mock addon compile");
    let src_path = build_dir.path().join("mock_addon.rs");
    let out_path = build_dir
        .path()
        .join(format!("mock_addon{}", std::env::consts::EXE_SUFFIX));
    std::fs::write(&src_path, src).expect("write mock_addon.rs");
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
    let status = std::process::Command::new(rustc)
        .arg("--edition=2021")
        .arg("-O")
        .arg(&src_path)
        .arg("-o")
        .arg(&out_path)
        .status()
        .expect("invoke rustc for mock native-ipc addon");
    assert!(status.success(), "rustc failed compiling mock_addon.rs");
    std::fs::read(&out_path).expect("read compiled mock_addon binary")
}

fn build_signed_native_rsplugin(
    id: &str,
    platform: &str,
    slot_pendant: bool,
    binary: &[u8],
    signing_key: &SigningKey,
) -> Vec<u8> {
    let entry = format!("{id}-addon{}", std::env::consts::EXE_SUFFIX);
    let manifest = format!(
        r#"[plugin]
id = "{id}"
name = "Mock Pendant"
version = "0.1.0"
entry = "{entry}"
runtime = "native-ipc"
platform = "{platform}"
api = "3"
rslaser = ">=0.1"
summary = "Test native-ipc pendant"

[permissions]
pendant = {slot_pendant}
"#
    );
    let sig = signing_key.sign(binary).to_bytes();
    let sums = format!(
        "{}  rslaser-plugin.toml\n{}  {entry}\n",
        sha256_hex(manifest.as_bytes()),
        sha256_hex(binary)
    );
    let record = format!(
        "rslaser-plugin.toml,sha256={},{}\n{entry},sha256={},{}\n",
        sha256_b64url_nopad(manifest.as_bytes()),
        manifest.len(),
        sha256_b64url_nopad(binary),
        binary.len()
    );
    let mut cursor = std::io::Cursor::new(Vec::new());
    {
        let mut zw = ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        zw.start_file("rslaser-plugin.toml", opts).unwrap();
        zw.write_all(manifest.as_bytes()).unwrap();
        zw.start_file(&entry, opts.unix_permissions(0o755)).unwrap();
        zw.write_all(binary).unwrap();
        zw.start_file("SHA256SUMS", opts).unwrap();
        zw.write_all(sums.as_bytes()).unwrap();
        zw.start_file("RECORD", opts).unwrap();
        zw.write_all(record.as_bytes()).unwrap();
        zw.start_file("SIGNATURE.ed25519", opts).unwrap();
        zw.write_all(&sig).unwrap();
        zw.finish().unwrap();
    }
    cursor.into_inner()
}

fn spawn_http_repo(
    files: Vec<(String, Vec<u8>)>,
) -> (String, Arc<AtomicBool>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let map: std::collections::BTreeMap<String, Vec<u8>> = files.into_iter().collect();

    let handle = thread::spawn(move || {
        while !stop_bg.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let mut reader = BufReader::new(stream.try_clone().unwrap());
                    let mut req_line = String::new();
                    if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
                        continue;
                    }
                    loop {
                        let mut hdr = String::new();
                        if reader.read_line(&mut hdr).unwrap_or(0) == 0
                            || hdr == "\r\n"
                            || hdr == "\n"
                        {
                            break;
                        }
                    }
                    let path = req_line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/")
                        .trim_start_matches('/');
                    if let Some(body) = map.get(path) {
                        let ct = if path.ends_with(".json") {
                            "application/json"
                        } else {
                            "application/octet-stream"
                        };
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        );
                        let _ = stream.write_all(hdr.as_bytes());
                        let _ = stream.write_all(body);
                    } else {
                        let _ = stream.write_all(
                            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                        );
                    }
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    (format!("http://127.0.0.1:{port}"), stop, handle)
}

#[test]
fn wasm_host_state_supports_now_hook_secret_store_settings_file_and_nest_parts() {
    let dir = tempdir().unwrap();
    let secret_store = Arc::new(SecretStore::new(dir.path().join("secrets.json"), false));
    let settings_file = dir.path().join("data/cad_imp/settings.json");

    let mut state = WasmHostState::new(PluginHostPolicy {
        plugin_id: "cad_imp".into(),
        permissions: Permissions {
            document: true,
            secrets: true,
            ..Default::default()
        },
        ..Default::default()
    });
    state.secret_store = Some(Arc::clone(&secret_store));
    state.settings_file = Some(settings_file.clone());

    let now_str = state
        .get_setting("__host.now_unix_secs".to_string())
        .unwrap();
    let now_val: u64 = now_str.parse().expect("epoch seconds integer string");
    assert!(now_val > 1_700_000_000);

    // SecretStore persistence + delete on empty value.
    state.set_secret("api_key", "super-secret").unwrap();
    assert_eq!(secret_store.get("plugin.cad_imp.api_key"), "super-secret");
    assert_eq!(
        state.get_secret("api_key").unwrap().as_deref(),
        Some("super-secret")
    );
    state.set_secret("api_key", "").unwrap();
    assert_eq!(secret_store.get("plugin.cad_imp.api_key"), "");
    assert_eq!(state.get_secret("api_key").unwrap(), None);

    // Settings persistence to disk + reload into fresh state.
    state
        .set_plugin_setting("plugin.cad_imp.base_url", r#""https://cad.example.com""#)
        .unwrap();
    assert!(settings_file.is_file());
    let mut reloaded = WasmHostState::new(PluginHostPolicy {
        plugin_id: "cad_imp".into(),
        ..Default::default()
    });
    reloaded.settings_file = Some(settings_file);
    reloaded.load_settings_file();
    assert_eq!(
        reloaded.config_values.get("plugin.cad_imp.base_url"),
        Some(&json!("https://cad.example.com"))
    );

    // apply-parts-json nest target + document target + cw->ccw mapping.
    let nest_payload = json!({
        "target": "nest",
        "name": "Bracket",
        "quantity": 3,
        "allow_rotations": false,
        "parts": [{
            "id": "p1",
            "name": "Bracket",
            "layer": 2,
            "contours": [{
                "closed": true,
                "segments": [
                    {"line": {"start": {"x": 0.0, "y": 0.0}, "end": {"x": 20.0, "y": 0.0}}},
                    {"arc": {"start": {"x": 20.0, "y": 0.0}, "end": {"x": 0.0, "y": 0.0}, "center": {"x": 10.0, "y": 0.0}, "cw": true}}
                ]
            }]
        }]
    })
    .to_string();
    state.apply_parts_json("Import", &nest_payload).unwrap();
    state
        .apply_parts_json(
            "DocEdit",
            r#"{"target":"document","parts":[{"id":"d1","name":"Tab","layer":1,"contours":[]}]}"#,
        )
        .unwrap();
    let effects = state.drain_effects();
    assert_eq!(effects.len(), 2);
    match &effects[0] {
        PluginHostEffect::AddNestPart {
            name,
            parts,
            quantity,
            allow_rotations,
            ..
        } => {
            assert_eq!(name, "Bracket");
            assert_eq!(*quantity, 3);
            assert!(!allow_rotations);
            assert_eq!(parts.len(), 1);
            match parts[0].contours[0].segments[1] {
                Segment::Arc(a) => assert!(!a.ccw),
                _ => panic!("expected arc"),
            }
        }
        other => panic!("expected AddNestPart, got {other:?}"),
    }
    assert!(matches!(
        &effects[1],
        PluginHostEffect::ApplyDocumentParts { label, parts, .. }
        if label == "DocEdit" && parts.len() == 1
    ));
}

#[test]
fn plugin_manager_http_repo_wasm_and_native_ipc_full_lifecycle() {
    let dir = tempdir().unwrap();
    let box_pkg_path = repo_root().join("test-fixtures/files/rslaser-box-maker-0.1.0.rsplugin");
    let box_bytes = std::fs::read(&box_pkg_path).unwrap();
    let box_pub = std::fs::read_to_string(repo_root().join("sdk/dist/rslaser-box-maker.pub"))
        .unwrap()
        .trim()
        .to_string();

    let pendant_sk = SigningKey::from_bytes(&[0x55u8; 32]);
    let pendant_pub = hex_encode(pendant_sk.verifying_key().as_bytes());
    let addon_bin = build_mock_native_addon_binary();
    let mock_entry = format!("mock_pendant-addon{}", std::env::consts::EXE_SUFFIX);
    let other_entry = format!("other_only-addon{}", std::env::consts::EXE_SUFFIX);
    let host_plat = current_host_platform();
    let mismatched_plat = if host_plat.starts_with("windows") {
        "linux-x86_64"
    } else {
        "windows-x86_64"
    };

    let pendant_bytes =
        build_signed_native_rsplugin("mock_pendant", host_plat, true, &addon_bin, &pendant_sk);
    let mut tampered_bytes = pendant_bytes.clone();
    let mid = tampered_bytes.len() / 2;
    tampered_bytes[mid] ^= 0xFF;

    let other_plat_bytes =
        build_signed_native_rsplugin("other_only", mismatched_plat, true, &addon_bin, &pendant_sk);

    let index = json!({
        "format": "rslaser-plugin-index",
        "version": 1,
        "name": "Local Test Repo",
        "plugins": [
            {
                "id": "box_maker",
                "name": "Box Maker",
                "summary": "Finger-joint boxes",
                "versions": [{
                    "version": "0.1.0",
                    "runtime": "wasm",
                    "platform": "any",
                    "url": "rslaser-box-maker-0.1.0.rsplugin",
                    "sha256": sha256_hex(&box_bytes),
                    "size": box_bytes.len(),
                    "api": "3",
                    "rslaser": ">=0.1",
                    "entry": "box_maker.wasm",
                    "permissions": {"document": true, "orders": true},
                    "signature_ed25519_pubkey": box_pub
                }]
            },
            {
                "id": "mock_pendant",
                "name": "Mock Pendant",
                "summary": "Zero-emission test pendant",
                "versions": [
                    {
                        "version": "0.1.0",
                        "runtime": "native-ipc",
                        "platform": mismatched_plat,
                        "url": "other-only.rsplugin",
                        "sha256": sha256_hex(&other_plat_bytes),
                        "size": other_plat_bytes.len(),
                        "api": "3",
                        "rslaser": ">=0.1",
                        "entry": other_entry,
                        "permissions": {"pendant": true},
                        "signature_ed25519_pubkey": pendant_pub
                    },
                    {
                        "version": "0.1.0",
                        "runtime": "native-ipc",
                        "platform": host_plat,
                        "url": "mock-pendant.rsplugin",
                        "sha256": sha256_hex(&pendant_bytes),
                        "size": pendant_bytes.len(),
                        "api": "3",
                        "rslaser": ">=0.1",
                        "entry": mock_entry,
                        "permissions": {"pendant": true},
                        "signature_ed25519_pubkey": pendant_pub
                    }
                ]
            },
            {
                "id": "other_only",
                "name": "Wrong Platform Only",
                "summary": "Must be filtered out",
                "versions": [{
                    "version": "0.1.0",
                    "runtime": "native-ipc",
                    "platform": mismatched_plat,
                    "url": "other-only.rsplugin",
                    "sha256": sha256_hex(&other_plat_bytes),
                    "size": other_plat_bytes.len(),
                    "api": "3",
                    "rslaser": ">=0.1",
                    "entry": other_entry,
                    "permissions": {"pendant": true},
                    "signature_ed25519_pubkey": pendant_pub
                }]
            },
            {
                "id": "tampered",
                "name": "Tampered Bundle",
                "summary": "Must be rejected",
                "versions": [{
                    "version": "0.1.0",
                    "runtime": "native-ipc",
                    "platform": host_plat,
                    "url": "tampered.rsplugin",
                    "sha256": sha256_hex(&pendant_bytes),
                    "size": tampered_bytes.len(),
                    "api": "3",
                    "rslaser": ">=0.1",
                    "entry": mock_entry,
                    "permissions": {"pendant": true},
                    "signature_ed25519_pubkey": pendant_pub
                }]
            }
        ]
    });
    let index_bytes = serde_json::to_vec(&index).unwrap();
    let (base_url, stop, server_handle) = spawn_http_repo(vec![
        ("rslaser-plugin-index.json".into(), index_bytes),
        ("rslaser-box-maker-0.1.0.rsplugin".into(), box_bytes),
        ("mock-pendant.rsplugin".into(), pendant_bytes),
        ("other-only.rsplugin".into(), other_plat_bytes),
        ("tampered.rsplugin".into(), tampered_bytes),
    ]);

    let sink = Arc::new(RecordingPendantSink::default());
    let mut mgr = PluginManager::new(dir.path().join("plugins"));
    mgr.set_pendant_sink(sink.clone());
    mgr.set_repositories(vec![format!("{base_url}/rslaser-plugin-index.json")])
        .unwrap();

    // 1. Platform filtering.
    let catalog = mgr.refresh_catalog().unwrap();
    let ids: Vec<&str> = catalog.iter().map(|c| c.id.as_str()).collect();
    assert!(ids.contains(&"box_maker"));
    assert!(ids.contains(&"mock_pendant"));
    assert!(
        !ids.contains(&"other_only"),
        "mismatched platform plugin must be filtered out"
    );
    let pendant_cat = catalog.iter().find(|c| c.id == "mock_pendant").unwrap();
    assert_eq!(pendant_cat.selected_version.platform, host_plat);

    // 2. Tampered download rejected.
    let err = mgr.download_and_install("tampered", None).unwrap_err();
    assert!(matches!(err, PluginError::Package(_)));

    // 3. Verified download installs disabled by default.
    let box_rec = mgr.download_and_install("box_maker", None).unwrap();
    assert!(!box_rec.enabled);
    assert!(box_rec.signature_verified);
    let pen_rec = mgr.download_and_install("mock_pendant", None).unwrap();
    assert!(!pen_rec.enabled);
    assert!(pen_rec.signature_verified);
    assert!(mgr.general_workspaces().is_empty());
    assert!(mgr.pendant_contributions().is_empty());
    assert!(mgr.nest_import_providers().is_empty());

    // 4. Enable signed Wasm box_maker add-on and verify panel + command effects.
    mgr.set_enabled("box_maker", true).unwrap();
    assert_eq!(mgr.general_workspaces().len(), 1);
    let deadline = Instant::now() + Duration::from_secs(3);
    while mgr.latest_panel("box_maker", "ws_box_maker").is_none() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(15));
    }
    let box_panel = mgr
        .latest_panel("box_maker", "ws_box_maker")
        .expect("box_maker rendered initial panel");
    assert_eq!(box_panel.title, "Box Maker");
    mgr.invoke_command("box_maker", "plugin.box_maker.generate", "{}");
    let mut saw_doc = false;
    let mut saw_orders = false;
    let deadline = Instant::now() + Duration::from_secs(3);
    while (!saw_doc || !saw_orders) && Instant::now() < deadline {
        for eff in mgr.drain_effects() {
            match eff {
                PluginHostEffect::ApplyDocumentParts { parts, .. } if parts.len() == 6 => {
                    saw_doc = true;
                }
                PluginHostEffect::SubmitOrders { rows, .. } if rows.len() == 6 => {
                    saw_orders = true;
                }
                _ => {}
            }
        }
        thread::sleep(Duration::from_millis(15));
    }
    assert!(saw_doc, "expected ApplyDocumentParts with 6 box panels");
    assert!(saw_orders, "expected SubmitOrders with 6 order rows");
    let box_settings = dir.path().join("plugins/data/box_maker/settings.json");
    assert!(
        box_settings.is_file(),
        "host-config.set-plugin-setting must persist settings.json"
    );

    // 5. Enable mock native-ipc pendant add-on.
    mgr.set_enabled("mock_pendant", true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    while mgr
        .pendant_contributions()
        .first()
        .and_then(|c| c.status_pill.as_deref())
        .is_none()
        && Instant::now() < deadline
    {
        thread::sleep(Duration::from_millis(15));
    }
    let pendants = mgr.pendant_contributions();
    assert_eq!(pendants.len(), 1);
    assert_eq!(pendants[0].status_pill.as_deref(), Some("MPG: X · READY"));

    mgr.push_machine_status(PendantMachineStatus {
        connected: true,
        homed: true,
        ..Default::default()
    });
    mgr.send_ui_event(
        "mock_pendant",
        "ws_pendant",
        r#"{"type":"button","id":"jog_x","values":{}}"#,
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let evs = sink.snapshot();
        if evs.iter().any(|e| e == "estop:test E-Stop") {
            break;
        }
        thread::sleep(Duration::from_millis(15));
    }
    let evs = sink.snapshot();
    assert!(evs.iter().any(|e| e == "jog_start:X:1:false"));
    assert!(evs.iter().any(|e| e == "jog_keepalive"));
    assert!(evs.iter().any(|e| e == "estop:test E-Stop"));
    assert!(
        !evs.iter().any(|e| e.contains("arm")),
        "zero-emission host must never forward arm"
    );
    let pen_settings_txt =
        std::fs::read_to_string(dir.path().join("plugins/data/mock_pendant/settings.json"))
            .unwrap();
    let pen_settings: Value = serde_json::from_str(&pen_settings_txt).unwrap();
    assert_eq!(pen_settings["plugin.mock_pendant.step_mm"], json!(2.5));
    assert!(
        pen_settings.get("safety.bypass").is_none(),
        "save_setting outside plugin.<id>.* must be denied"
    );

    // 6. Disable immediately calls jog_stop(None) and unloads slot.
    let stops_before = sink
        .snapshot()
        .iter()
        .filter(|e| e.as_str() == "jog_stop:ALL")
        .count();
    mgr.set_enabled("mock_pendant", false).unwrap();
    let stops_after = sink
        .snapshot()
        .iter()
        .filter(|e| e.as_str() == "jog_stop:ALL")
        .count();
    assert!(
        stops_after > stops_before,
        "disabling pendant plugin must immediately call jog_stop(None)"
    );
    assert!(mgr.pendant_contributions().is_empty());

    // 7. Fail-closed watchdog halts jog when pendant hangs without heartbeats (>350 ms).
    let hang_sink = Arc::new(RecordingPendantSink::default());
    mgr.set_pendant_sink(hang_sink.clone());
    mgr.set_addon_env("mock_pendant", "MOCK_ADDON_MODE", "hang_on_jog");
    mgr.set_enabled("mock_pendant", true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        let evs = hang_sink.snapshot();
        if evs.iter().any(|e| e == "jog_start:X:1:false") && evs.iter().any(|e| e == "jog_stop:ALL")
        {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let hang_evs = hang_sink.snapshot();
    assert!(hang_evs.iter().any(|e| e == "jog_start:X:1:false"));
    assert!(
        hang_evs.iter().any(|e| e == "jog_stop:ALL"),
        "watchdog must halt jog after heartbeat timeout: {hang_evs:?}"
    );
    mgr.set_enabled("mock_pendant", false).unwrap();

    // 8. Fail-closed reader halts jog when pendant crashes mid-jog.
    let crash_sink = Arc::new(RecordingPendantSink::default());
    mgr.set_pendant_sink(crash_sink.clone());
    mgr.set_addon_env("mock_pendant", "MOCK_ADDON_MODE", "crash_on_jog");
    mgr.set_enabled("mock_pendant", true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        let evs = crash_sink.snapshot();
        if evs.iter().any(|e| e == "jog_start:Y:-1:true") && evs.iter().any(|e| e == "jog_stop:ALL")
        {
            break;
        }
        thread::sleep(Duration::from_millis(20));
    }
    let crash_evs = crash_sink.snapshot();
    assert!(crash_evs.iter().any(|e| e == "jog_start:Y:-1:true"));
    assert!(
        crash_evs.iter().any(|e| e == "jog_stop:ALL"),
        "crash EOF must trigger fail-closed jog_stop(None): {crash_evs:?}"
    );

    // 9. Uninstall deletes extracted files and clears installed.json.
    mgr.uninstall("mock_pendant").unwrap();
    assert!(!dir.path().join("plugins/installed/mock_pendant").exists());
    assert!(
        !mgr.installed()
            .iter()
            .any(|r| r.manifest.id == "mock_pendant")
    );
    mgr.uninstall("box_maker").unwrap();
    assert!(mgr.installed().is_empty());

    stop.store(true, Ordering::Release);
    server_handle.join().unwrap();
}
