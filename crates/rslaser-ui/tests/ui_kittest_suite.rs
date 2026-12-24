//! Red-Green TDD UI & safety-chrome test suite for `rslaser-ui` using `egui_kittest::Harness`,
//! including end-to-end download -> install (disabled) -> enable -> use -> disable tests for
//! real external `.rsplugin` add-ons served from a local HTTP repository.

use egui::Key;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use rslaser_machine::SafetyState;
use rslaser_services::commands::CommandRegistry;
use rslaser_services::plugin_manager::current_host_platform;
use rslaser_services::units::{QuantityKind, Units};
use rslaser_services::usermodes::UserMode;
use rslaser_ui::{
    ActiveModal, AppConfig, AppTheme, BannerTone, DockPolicy, EXPECTED_COMMAND_COUNT,
    EXPECTED_RIBBON_TABS, HOLD_TO_FIRE_SECS, HoldToFireButton, JOG_KEEPALIVE_MS, JogDirection,
    JogPad, MENU_NAMES, QuantityInput, RUN_BAR_HEIGHT_PX, RslaserApp, SafetyChromeEvent,
    SafetyChromeState, StateBanner, WorkspaceId, format_machine_coord_ltr, is_half_screen_folded,
    load_catalog_from_json, okabe_ito_palette, register_all_commands, ribbon_tabs,
    verify_catalog_integrity,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tempfile::tempdir;

fn ui_catalog_bytes() -> Vec<u8> {
    std::fs::read("../../test-fixtures/ui_services_catalog.json")
        .expect("ui_services_catalog.json fixture must exist")
}

#[test]
fn all_350_commands_bound_zero_unbound_zero_duplicate() {
    let raw = ui_catalog_bytes();
    let fixture: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(
        fixture["commands"].as_array().unwrap().len(),
        EXPECTED_COMMAND_COUNT
    );

    let cmds = load_catalog_from_json(&raw).unwrap();
    assert_eq!(cmds.len(), 350);

    let mut reg = CommandRegistry::new();
    let registered = register_all_commands(&mut reg).unwrap();
    assert_eq!(registered, 350);
    assert_eq!(reg.len(), 350);

    let bound_ids: Vec<String> = reg.iter().map(|c| c.id.clone()).collect();
    let report = verify_catalog_integrity(&cmds, &bound_ids);
    assert!(
        report.is_clean(),
        "duplicates={:?} unbound={:?}",
        report.duplicate_ids,
        report.unbound_ids
    );
    assert_eq!(report.operator_count, 72);
    assert_eq!(report.engineer_count, 250);
    assert_eq!(report.service_count, 28);
}

#[test]
fn six_workspaces_ten_menus_and_twelve_classic_ribbon_tabs_present() {
    assert_eq!(WorkspaceId::ALL.len(), 6);
    assert_eq!(MENU_NAMES.len(), 10);
    assert!(WorkspaceId::Run.is_exclusive());
    assert!(!WorkspaceId::Design.is_exclusive());

    let tabs = ribbon_tabs();
    assert_eq!(tabs.len(), EXPECTED_RIBBON_TABS);

    let mut app = RslaserApp::new(AppConfig {
        use_classic_ribbon: true,
        ..AppConfig::default()
    });
    for ws in WorkspaceId::ALL {
        app.set_workspace(ws);
        assert_eq!(app.workspaces.active, ws);
        assert_eq!(app.workspaces.run.exclusive_active, ws == WorkspaceId::Run);
    }
    assert!(app.shell.ribbon.visible);
}

#[test]
fn esc_and_f12_trigger_emergency_safe_halt_even_inside_open_modal_dialog() {
    for key in [Key::Escape, Key::F12] {
        let mut app = RslaserApp::new(AppConfig::default());
        app.safety.safety_state = SafetyState::Running { armed: true };
        app.open_modal(ActiveModal::Settings);

        let evt = app.handle_global_shortcut(key, true, true);
        assert!(matches!(evt, Some(SafetyChromeEvent::EmergencyHalt { .. })));
        assert_eq!(app.safety.halt_count, 1);
    }
}

#[test]
fn space_triggers_one_way_hold_only_when_no_text_input_has_focus() {
    let mut safety = SafetyChromeState::default();
    safety.safety_state = SafetyState::Running { armed: true };

    // Inside TextEdit / QuantityInput: Space must NOT steal keystroke or trigger Hold.
    assert!(
        safety
            .process_key_event(Key::Space, true, true, false)
            .is_none()
    );
    assert_eq!(safety.hold_count, 0);

    // Outside text input: Space triggers one-way Hold.
    let evt = safety.process_key_event(Key::Space, true, false, false);
    assert_eq!(evt, Some(SafetyChromeEvent::OneWayHold));
    assert_eq!(safety.hold_count, 1);
}

#[test]
fn jog_pad_enforces_100ms_deadman_keepalive_and_focus_loss_cutoff() {
    assert_eq!(JOG_KEEPALIVE_MS, 100);
    let mut pad = JogPad::default();
    assert_eq!(
        pad.press(JogDirection::PosX, 0),
        SafetyChromeEvent::JogStart(JogDirection::PosX)
    );
    assert_eq!(
        pad.tick(100, true),
        Some(SafetyChromeEvent::JogKeepalive(JogDirection::PosX))
    );
    // Focus loss MUST stop jogging immediately.
    assert_eq!(pad.tick(120, false), Some(SafetyChromeEvent::JogStop));
    assert_eq!(pad.active_dir, None);

    // Explicit release stops jogging cleanly.
    assert_eq!(
        pad.press(JogDirection::NegY, 200),
        SafetyChromeEvent::JogStart(JogDirection::NegY)
    );
    assert_eq!(pad.release(), Some(SafetyChromeEvent::JogStop));
}

#[test]
fn hold_to_fire_button_requires_half_second_armed_hold_and_cuts_on_focus_loss() {
    assert!((HOLD_TO_FIRE_SECS - 0.5).abs() < 1e-9);
    let mut btn = HoldToFireButton {
        armed: false,
        ..Default::default()
    };
    assert!(btn.update(true, true, 0.6).is_none());

    btn.armed = true;
    assert!(btn.update(true, true, 0.2).is_none());
    assert!(!btn.firing);
    assert_eq!(
        btn.update(true, true, 0.35),
        Some(SafetyChromeEvent::FirePulseStart)
    );
    assert!(btn.firing);

    // Focus loss cuts laser pulse immediately.
    assert_eq!(
        btn.update(true, false, 0.01),
        Some(SafetyChromeEvent::FirePulseStop)
    );
    assert!(!btn.firing);
}

#[test]
fn quantity_input_preserves_canonical_mm_across_unit_switch_and_fractions() {
    let mut input = QuantityInput::new("kerf", "Kerf", QuantityKind::Length, 3.175);
    input.set_units(Units::imperial());
    assert!((input.canonical_value() - 3.175).abs() < 1e-12);
    let parsed_frac = input.commit_text("1/8\"").unwrap();
    assert!((parsed_frac - 3.175).abs() < 1e-9);
    let parsed_ft_in = input.commit_text("2'6\"").unwrap();
    assert!((parsed_ft_in - 762.0).abs() < 1e-9);

    // Switching back to metric preserves exact canonical mm.
    input.set_units(Units::metric());
    assert!((input.canonical_value() - 762.0).abs() < 1e-12);
}

#[test]
fn operator_engineer_service_role_filtering_gates_workspaces() {
    assert!(!UserMode::Operator.allows(WorkspaceId::Design.min_mode()));
    assert!(!UserMode::Operator.allows(WorkspaceId::Process.min_mode()));
    assert!(!UserMode::Operator.allows(WorkspaceId::Nest.min_mode()));
    assert!(UserMode::Operator.allows(WorkspaceId::Run.min_mode()));
    assert!(UserMode::Operator.allows(WorkspaceId::Report.min_mode()));
    assert!(UserMode::Operator.allows(WorkspaceId::Machine.min_mode()));
    assert!(UserMode::Engineer.allows(WorkspaceId::Design.min_mode()));
    assert!(UserMode::Service.allows(WorkspaceId::Machine.min_mode()));
}

#[test]
fn half_screen_683x875_folds_docks_and_toolbar_without_horizontal_overflow() {
    let mut policy = DockPolicy::default();
    let folded = policy.evaluate(683.0, 875.0);
    assert!(folded.side_folded);
    assert!(folded.toolbar_overflow_menu);
    assert!(is_half_screen_folded(683.0, 875.0));

    let wide = policy.evaluate(1600.0, 960.0);
    assert!(!wide.side_folded);
    assert!(!is_half_screen_folded(1600.0, 960.0));
}

#[test]
fn rtl_keeps_machine_xyz_coordinates_strictly_ltr_isolated() {
    let x_rtl = format_machine_coord_ltr("X", -125.4, true);
    assert!(
        x_rtl.contains('\u{200E}'),
        "RTL readout must include LRM isolate: {x_rtl:?}"
    );
    assert!(x_rtl.contains("125.4"));
    assert_eq!(okabe_ito_palette().len(), 8);
    assert_eq!(RUN_BAR_HEIGHT_PX, 56.0);
}

#[test]
fn state_banner_maps_safety_states_to_isa_101_tones_and_accesskit_labels() {
    let armed = StateBanner::from_safety_state(&SafetyState::Armed {
        keep_after_next_job: false,
    });
    assert_eq!(armed.tone, BannerTone::ArmedDanger);
    assert!(!armed.accessible_label.is_empty());

    let disarmed = StateBanner::from_safety_state(&SafetyState::Disarmed);
    assert_eq!(disarmed.tone, BannerTone::SafeDisarmed);
    assert!(!disarmed.accessible_label.is_empty());
}

#[test]
fn kittest_harness_renders_app_and_exposes_accesskit_safety_labels() {
    let mut harness = Harness::builder()
        .with_size(egui::vec2(1280.0, 800.0))
        .build_eframe(|cc| {
            RslaserApp::from_creation_context(
                cc,
                AppConfig {
                    theme: AppTheme::Dark,
                    simulator_mode: true,
                    ..AppConfig::default()
                },
            )
        });
    harness.run();
    // Expect StateBanner + Emergency Stop button to be discoverable via AccessKit.
    let _ = harness.get_by_label("Stop");
}

// =========================================================================
// Downloadable external add-on end-to-end tests (.rsplugin repository)
// =========================================================================

fn addon_repo_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("RSLASER_PREBUILT_ADDON_REPO")
        && !dir.is_empty()
    {
        return PathBuf::from(dir);
    }
    let cached = PathBuf::from("/home/dev/scratch/rslaser/target-addon-repo");
    if cached.join("rslaser-plugin-index.json").is_file() {
        return cached;
    }
    static BUILT_REPO: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    BUILT_REPO
        .get_or_init(|| {
            let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
            let out = std::env::temp_dir().join(format!("rslaser-test-addons-{}", std::process::id()));
            std::fs::create_dir_all(&out).unwrap();
            let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());
            let ext = std::env::consts::EXE_SUFFIX;
            let platform = current_host_platform();

            assert!(
                std::process::Command::new(&cargo)
                    .env_remove("CARGO_TARGET_DIR")
                    .args([
                        "build",
                        "--manifest-path",
                        root.join("plugins/rslaser-onshape/Cargo.toml").to_str().unwrap(),
                        "--target",
                        "wasm32-unknown-unknown",
                        "--release",
                    ])
                    .status()
                    .unwrap()
                    .success()
            );
            assert!(
                std::process::Command::new(&cargo)
                    .env_remove("CARGO_TARGET_DIR")
                    .args([
                        "build",
                        "--manifest-path",
                        root.join("plugins/rslaser-gamepad/Cargo.toml").to_str().unwrap(),
                        "--release",
                    ])
                    .status()
                    .unwrap()
                    .success()
            );
            assert!(
                std::process::Command::new(&cargo)
                    .env_remove("CARGO_TARGET_DIR")
                    .args([
                        "build",
                        "--manifest-path",
                        root.join("sdk/rsplugin-packer/Cargo.toml").to_str().unwrap(),
                        "--release",
                    ])
                    .status()
                    .unwrap()
                    .success()
            );

            let packer = root
                .join("sdk/rsplugin-packer/target/release")
                .join(format!("rsplugin-packer{ext}"));
            let onshape_out = out.join("rslaser-onshape-0.2.0.rsplugin");
            let gamepad_out = out.join(format!("rslaser-gamepad-0.2.0-{platform}.rsplugin"));
            let gamepad_bin = root
                .join("plugins/rslaser-gamepad/target/release")
                .join(format!("rslaser-gamepad-addon{ext}"));

            assert!(
                std::process::Command::new(&packer)
                    .args([
                        "pack",
                        "--manifest",
                        root.join("plugins/rslaser-onshape/rslaser-plugin.toml").to_str().unwrap(),
                        "--wasm",
                        root.join("plugins/rslaser-onshape/target/wasm32-unknown-unknown/release/onshape.wasm")
                            .to_str()
                            .unwrap(),
                        "--wit",
                        root.join("wit/rslaser-plugin.wit").to_str().unwrap(),
                        "--icon",
                        root.join("plugins/rslaser-onshape/icon.svg").to_str().unwrap(),
                        "--output",
                        onshape_out.to_str().unwrap(),
                    ])
                    .status()
                    .unwrap()
                    .success()
            );
            assert!(
                std::process::Command::new(&packer)
                    .args([
                        "pack-native",
                        "--manifest",
                        root.join("plugins/rslaser-gamepad/rslaser-plugin.toml").to_str().unwrap(),
                        "--binary",
                        gamepad_bin.to_str().unwrap(),
                        "--entry-name",
                        &format!("rslaser-gamepad-addon{ext}"),
                        "--platform",
                        platform,
                        "--icon",
                        root.join("plugins/rslaser-gamepad/icon.svg").to_str().unwrap(),
                        "--output",
                        gamepad_out.to_str().unwrap(),
                    ])
                    .status()
                    .unwrap()
                    .success()
            );
            assert!(
                std::process::Command::new(&packer)
                    .args([
                        "index",
                        onshape_out.to_str().unwrap(),
                        gamepad_out.to_str().unwrap(),
                        "--output",
                        out.join("rslaser-plugin-index.json").to_str().unwrap(),
                    ])
                    .status()
                    .unwrap()
                    .success()
            );
            out
        })
        .clone()
}

fn spawn_addon_http_repo() -> (String, Arc<AtomicBool>, std::thread::JoinHandle<()>) {
    let repo_dir = addon_repo_dir();
    let index_name = "rslaser-plugin-index.json";
    let index_bytes = std::fs::read(repo_dir.join(index_name))
        .unwrap_or_else(|e| panic!("missing {}/{index_name}: {e}", repo_dir.display()));
    let mut files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    files.insert(index_name.to_string(), index_bytes);

    let mut has_onshape = false;
    for entry in std::fs::read_dir(&repo_dir).expect("read prebuilt addon repo dir") {
        let entry = entry.expect("dir entry");
        let name = entry.file_name().to_string_lossy().to_string();
        if name.ends_with(".rsplugin") {
            if name.starts_with("rslaser-onshape-") {
                has_onshape = true;
            }
            files.insert(
                name,
                std::fs::read(entry.path()).expect("read prebuilt .rsplugin"),
            );
        }
    }
    assert!(
        has_onshape,
        "missing prebuilt onshape .rsplugin in {}",
        repo_dir.display()
    );

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);

    let handle = std::thread::spawn(move || {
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
                    if let Some(body) = files.get(path) {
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
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    (
        format!("http://127.0.0.1:{port}/{index_name}"),
        stop,
        handle,
    )
}

fn vec3_json(x: f64, y: f64, z: f64) -> Value {
    json!({"x": x, "y": y, "z": z})
}

fn make_plate_with_blind_pocket_and_through_hole() -> Value {
    // 100 x 60 x 3 mm solid plate:
    // - Top (+Z, z=3mm) has a 30x30 mm blind pocket reducing its planar surface area.
    // - Bottom (-Z, z=0mm) is clean full area minus only the single through-hole (r=5 mm).
    let m = 0.001;
    let w = 100.0;
    let h = 60.0;
    let pocket = 30.0;
    let mut vertices = Vec::new();
    let mut edges = Vec::new();
    let mut next_id = 1u32;
    let mut add_line = |a: [f64; 3], b: [f64; 3]| -> String {
        let v1 = format!("V{next_id}");
        next_id += 1;
        let v2 = format!("V{next_id}");
        next_id += 1;
        let eid = format!("E{next_id}");
        next_id += 1;
        vertices.push(json!({"id": v1, "point": vec3_json(a[0] * m, a[1] * m, a[2] * m)}));
        vertices.push(json!({"id": v2, "point": vec3_json(b[0] * m, b[1] * m, b[2] * m)}));
        edges.push(json!({
            "id": eid,
            "vertices": [v1, v2],
            "curve": {"type": "LINE"},
            "geometry": {
                "startPoint": vec3_json(a[0] * m, a[1] * m, a[2] * m),
                "endPoint": vec3_json(b[0] * m, b[1] * m, b[2] * m)
            }
        }));
        eid
    };
    let mut rect_loop = |x0: f64, y0: f64, x1: f64, y1: f64, z: f64, is_outer: bool| -> Value {
        let e1 = add_line([x0, y0, z], [x1, y0, z]);
        let e2 = add_line([x1, y0, z], [x1, y1, z]);
        let e3 = add_line([x1, y1, z], [x0, y1, z]);
        let e4 = add_line([x0, y1, z], [x0, y0, z]);
        json!({
            "isOuter": is_outer,
            "coedges": [{"edgeId": e1}, {"edgeId": e2}, {"edgeId": e3}, {"edgeId": e4}]
        })
    };

    let outer_top = rect_loop(0.0, 0.0, w, h, 3.0, true);
    let pocket_top = rect_loop(10.0, 10.0, 10.0 + pocket, 10.0 + pocket, 3.0, false);
    let pocket_floor = rect_loop(10.0, 10.0, 10.0 + pocket, 10.0 + pocket, 1.5, true);
    let outer_bot = rect_loop(0.0, 0.0, w, h, 0.0, true);

    let r = 5.0;
    let eid_t = format!("E{next_id}");
    next_id += 1;
    let eid_b = format!("E{next_id}");
    edges.push(json!({
        "id": eid_t,
        "vertices": [],
        "curve": {"type": "CIRCLE", "origin": vec3_json(80.0 * m, 30.0 * m, 3.0 * m), "normal": vec3_json(0.0, 0.0, 1.0), "radius": r * m},
        "geometry": {}
    }));
    edges.push(json!({
        "id": eid_b,
        "vertices": [],
        "curve": {"type": "CIRCLE", "origin": vec3_json(80.0 * m, 30.0 * m, 0.0), "normal": vec3_json(0.0, 0.0, -1.0), "radius": r * m},
        "geometry": {}
    }));

    let hole_area_mm2 = std::f64::consts::PI * r * r;
    let pocket_area_mm2 = pocket * pocket;
    let bot_area_m2 = (w * h - hole_area_mm2) * 1e-6;
    let top_area_m2 = (w * h - hole_area_mm2 - pocket_area_mm2) * 1e-6;
    let floor_area_m2 = pocket_area_mm2 * 1e-6;

    json!({
        "bodies": [{
            "id": "P1",
            "type": "SOLID",
            "properties": {"material": {"displayName": "Aluminum 6061 3mm"}},
            "vertices": vertices,
            "edges": edges,
            "faces": [
                {
                    "id": "F_TOP_POCKETED",
                    "area": top_area_m2,
                    "surface": {"type": "PLANE", "origin": vec3_json(0.0, 0.0, 3.0 * m), "normal": vec3_json(0.0, 0.0, 1.0)},
                    "loops": [outer_top, pocket_top, {"isOuter": false, "coedges": [{"edgeId": eid_t}]}]
                },
                {
                    "id": "F_POCKET_FLOOR",
                    "area": floor_area_m2,
                    "surface": {"type": "PLANE", "origin": vec3_json(0.0, 0.0, 1.5 * m), "normal": vec3_json(0.0, 0.0, 1.0)},
                    "loops": [pocket_floor]
                },
                {
                    "id": "F_BOT_CLEAN",
                    "area": bot_area_m2,
                    "surface": {"type": "PLANE", "origin": vec3_json(0.0, 0.0, 0.0), "normal": vec3_json(0.0, 0.0, -1.0)},
                    "loops": [outer_bot, {"isOuter": false, "coedges": [{"edgeId": eid_b}]}]
                }
            ]
        }]
    })
}

fn spawn_mock_onshape_server() -> (String, Arc<AtomicBool>, std::thread::JoinHandle<()>) {
    let body_fixture = make_plate_with_blind_pocket_and_through_hole();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_t = Arc::clone(&stop);

    let handle = std::thread::spawn(move || {
        while !stop_t.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let mut buf = [0u8; 8192];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    if n == 0 {
                        continue;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first = req.lines().next().unwrap_or("");
                    let path_q = first.split_whitespace().nth(1).unwrap_or("/");
                    let (status, resp_body) = if path_q.starts_with("/api/v6/users/sessioninfo") {
                        (
                            "200 OK",
                            json!({"id": "u42", "name": "Ada Lovelace", "email": "ada@example.com"})
                                .to_string(),
                        )
                    } else if path_q.starts_with("/api/v6/documents?") {
                        (
                            "200 OK",
                            json!({
                                "items": [{
                                    "id": "doc1",
                                    "name": "Robot Bracket",
                                    "defaultWorkspace": {"id": "ws1"},
                                    "owner": {"name": "Ada"},
                                    "isContainer": false,
                                    "jsonType": "document"
                                }]
                            })
                            .to_string(),
                        )
                    } else if path_q == "/api/v6/documents/doc1" {
                        (
                            "200 OK",
                            json!({
                                "id": "doc1",
                                "name": "Robot Bracket",
                                "defaultWorkspace": {"id": "ws1", "name": "Main"}
                            })
                            .to_string(),
                        )
                    } else if path_q == "/api/v6/documents/d/doc1/workspaces" {
                        ("200 OK", json!([{"id": "ws1", "name": "Main"}]).to_string())
                    } else if path_q == "/api/v6/documents/d/doc1/versions" {
                        ("200 OK", json!([{"id": "ver1", "name": "V1"}]).to_string())
                    } else if path_q.contains("/currentmicroversion") {
                        ("200 OK", json!({"microversion": "mv1"}).to_string())
                    } else if path_q.contains("/elements") {
                        (
                            "200 OK",
                            json!([{"id": "ps1", "name": "Part Studio 1", "elementType": "PARTSTUDIO"}])
                                .to_string(),
                        )
                    } else if path_q.contains("/bodydetails") {
                        ("200 OK", body_fixture.to_string())
                    } else if path_q.contains("/massproperties") {
                        (
                            "200 OK",
                            json!({"bodies": {"P1": {"volume": [1.7764e-5]}}}).to_string(),
                        )
                    } else if path_q.contains("/shadedviews") {
                        ("200 OK", json!({"images": []}).to_string())
                    } else if path_q.starts_with("/api/v6/parts/d/doc1/") {
                        (
                            "200 OK",
                            json!([{
                                "partId": "P1",
                                "name": "Plate",
                                "bodyType": "solid",
                                "material": {"displayName": "Aluminum 6061 3mm"}
                            }])
                            .to_string(),
                        )
                    } else {
                        ("404 Not Found", json!({"message": "not found"}).to_string())
                    };
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                        resp_body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    (format!("http://{addr}"), stop, handle)
}

fn pump_until_msg(
    harness: &mut Harness<'_, RslaserApp>,
    label: &str,
    pred: impl Fn(&RslaserApp) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        harness.run_steps(2);
        if pred(harness.state()) {
            harness.run_steps(2);
            return;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    panic!(
        "timed out waiting for '{label}'; pm_err={:?}, onshape_panel={:?}, logs={:?}",
        harness
            .state()
            .plugin_manager()
            .last_plugin_error("onshape"),
        harness
            .state()
            .plugin_manager()
            .latest_panel("onshape", "ws_onshape"),
        harness.state().log_lines()
    );
}

fn pump_until(harness: &mut Harness<'_, RslaserApp>, pred: impl Fn(&RslaserApp) -> bool) {
    pump_until_msg(harness, "condition", pred);
}

#[test]
fn core_ships_without_onshape_and_downloads_enables_imports_largest_face_and_disables() {
    let (repo_url, repo_stop, repo_srv) = spawn_addon_http_repo();
    let (onshape_url, os_stop, os_srv) = spawn_mock_onshape_server();
    let plugins_dir = tempdir().unwrap();

    let mut harness = Harness::builder()
        .with_size(egui::vec2(1280.0, 900.0))
        .build_eframe(|cc| {
            RslaserApp::from_creation_context(
                cc,
                AppConfig {
                    theme: AppTheme::Dark,
                    simulator_mode: true,
                    plugins_dir: Some(plugins_dir.path().to_path_buf()),
                    plugin_repo_urls: Some(vec![repo_url.clone()]),
                    ..AppConfig::default()
                },
            )
        });

    // 1. Fresh core app ships with ZERO Onshape button on Nest workspace.
    harness.state_mut().set_workspace(WorkspaceId::Nest);
    harness.run_steps(2);
    assert!(
        harness.query_by_label("Import from Onshape...").is_none(),
        "core must not ship with Onshape import button"
    );

    // 2. Open Plugin Manager -> Available Add-ons -> Refresh Catalog -> Download Onshape.
    harness.state_mut().dispatch_command("app.plugin_manager");
    harness.run_steps(2);
    harness.get_by_label("Available Add-ons (Download)").click();
    harness.run_steps(2);
    harness.get_by_label("Refresh Catalog").click();
    harness.run_steps(2);
    harness
        .get_by_label("Download Onshape CAD Importer")
        .click();
    harness.run_steps(2);

    // Verify downloaded add-on stays DISABLED by default and Nest still has no Onshape button.
    let installed = harness.state().plugin_manager().installed();
    assert_eq!(installed.len(), 1);
    assert_eq!(installed[0].manifest.id, "onshape");
    assert!(!installed[0].enabled);
    assert!(harness.query_by_label("Import from Onshape...").is_none());

    // 3. Grant loopback host for mock server, enable add-on in UI, close Plugin Manager.
    harness
        .state_mut()
        .plugin_manager_mut()
        .set_granted_hosts("onshape", vec!["127.0.0.1".to_string()])
        .unwrap();
    harness.get_by_label("Installed Add-ons").click();
    harness.run_steps(2);
    harness.get_by_label("Enable Onshape CAD Importer").click();
    harness.run_steps(2);
    assert!(
        harness.state().plugin_ui().error_message.is_none(),
        "enable failed: ui_err={:?}, pm_err={:?}, installed={:?}, logs={:?}",
        harness.state().plugin_ui().error_message,
        harness
            .state()
            .plugin_manager()
            .last_plugin_error("onshape"),
        harness.state().plugin_manager().installed(),
        harness.state().log_lines()
    );
    harness.state_mut().close_modal();
    harness.run_steps(2);

    // 4. Button now dynamically appears in Nest! Click -> sign in -> browse -> preview -> nest.
    harness.get_by_label("Import from Onshape...").click();
    pump_until(&mut harness, |app| {
        app.plugin_manager()
            .latest_panel("onshape", "ws_onshape")
            .is_some()
    });

    // Clear default server URL and type mock server URL + keys.
    harness.get_by_label("Access Key").focus();
    harness.get_by_label("Access Key").type_text("TEST_AK_123");
    harness.run_steps(1);
    harness.get_by_label("Secret Key").focus();
    harness.get_by_label("Secret Key").type_text("TEST_SK_456");
    harness.run_steps(1);
    harness.get_by_label("Server URL").focus();
    harness.run_steps(1);
    harness.key_press(Key::End);
    for _ in 0..40 {
        harness.key_press(Key::Backspace);
    }
    harness.run_steps(1);
    harness.get_by_label("Server URL").type_text(&onshape_url);
    harness.run_steps(1);
    harness.get_by_label("Sign In & Connect").click();

    pump_until_msg(&mut harness, "browser panel after sign-in", |app| {
        app.plugin_manager()
            .latest_panel("onshape", "ws_onshape")
            .is_some_and(|p| p.title == "Import from Onshape" && !p.left_elements.is_empty())
    });

    // Select document -> wait for part row -> click solid part -> verify VectorPreview.
    pump_until(&mut harness, |app| {
        app.plugin_manager()
            .latest_panel("onshape", "ws_onshape")
            .is_some_and(|p| format!("{p:?}").contains("Robot Bracket"))
    });
    harness.get_by_label_contains("Robot Bracket").click();

    pump_until(&mut harness, |app| {
        app.plugin_manager()
            .latest_panel("onshape", "ws_onshape")
            .is_some_and(|p| format!("{p:?}").contains("Plate"))
    });
    if harness.query_by_label("Add to Nesting").is_none() {
        harness.get_by_label_contains("Plate").click();
        pump_until(&mut harness, |app| {
            app.plugin_manager()
                .latest_panel("onshape", "ws_onshape")
                .is_some_and(|p| format!("{p:?}").contains("Add to Nesting"))
        });
    }

    // Confirm VectorPreview shows 2 contours (outer + 1 through-hole, blind pocket excluded).
    let panel = harness
        .state()
        .plugin_manager()
        .latest_panel("onshape", "ws_onshape")
        .unwrap();
    let vp_found = panel.elements.iter().any(|el| {
        if let rslaser_services::plugin_ui::UiElementJson::VectorPreview(vp) = el {
            vp.hole_count == 1 && vp.contours.len() == 2
        } else {
            false
        }
    });
    assert!(
        vp_found,
        "expected VectorPreview with hole_count=1 and 2 contours (blind pocket excluded), got {panel:?}"
    );

    // Click Add to Nesting -> modal auto-closes and NestJob receives placed clean part.
    harness.get_by_label("Add to Nesting").click();
    pump_until(&mut harness, |app| {
        app.dialogs.active_modal == ActiveModal::None && app.nest_job().parts.len() == 1
    });
    assert_eq!(harness.state().nest_job().parts.len(), 1);
    assert_eq!(harness.state().nest_job().result.layouts.len(), 1);
    assert_eq!(
        harness.state().nest_job().result.layouts[0]
            .placements
            .len(),
        1
    );

    // 5. Disable add-on -> button immediately disappears from Nest!
    harness.state_mut().dispatch_command("app.plugin_manager");
    harness.run_steps(2);
    harness.get_by_label("Disable Onshape CAD Importer").click();
    harness.run_steps(2);
    harness.state_mut().close_modal();
    harness.run_steps(2);
    assert!(
        harness.query_by_label("Import from Onshape...").is_none(),
        "Onshape import button must disappear immediately after disabling"
    );

    os_stop.store(true, Ordering::Relaxed);
    repo_stop.store(true, Ordering::Relaxed);
    let _ = os_srv.join();
    let _ = repo_srv.join();
}

#[test]
fn core_ships_without_gamepad_and_downloads_enables_drives_mpg_safety_and_disables() {
    let (repo_url, repo_stop, repo_srv) = spawn_addon_http_repo();
    let plugins_dir = tempdir().unwrap();

    // Virtual gamepad TCP server fed directly into the downloaded native-ipc addon executable.
    let vtcp_listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let vtcp_addr = vtcp_listener.local_addr().unwrap().to_string();

    let mut harness = Harness::builder()
        .with_size(egui::vec2(1280.0, 900.0))
        .build_eframe(|cc| {
            RslaserApp::from_creation_context(
                cc,
                AppConfig {
                    theme: AppTheme::Dark,
                    simulator_mode: true,
                    plugins_dir: Some(plugins_dir.path().to_path_buf()),
                    plugin_repo_urls: Some(vec![repo_url.clone()]),
                    ..AppConfig::default()
                },
            )
        });

    // 1. Fresh core app on Machine -> Homing & jog has NO "MPG Pendant..." button.
    harness.state_mut().set_workspace(WorkspaceId::Machine);
    harness.state_mut().workspaces.machine.selected_tab = 1;
    harness.run_steps(2);
    assert!(
        harness.query_by_label("MPG Pendant...").is_none(),
        "core must not ship with MPG Pendant button"
    );

    // 2. Download Gamepad MPG Pendant from local HTTP repo (remains disabled by default).
    harness.state_mut().dispatch_command("app.plugin_manager");
    harness.run_steps(2);
    harness.get_by_label("Available Add-ons (Download)").click();
    harness.run_steps(2);
    harness.get_by_label("Refresh Catalog").click();
    harness.run_steps(2);
    harness.get_by_label("Download Gamepad MPG Pendant").click();
    harness.run_steps(2);

    let installed = harness.state().plugin_manager().installed();
    assert_eq!(installed.len(), 1);
    assert_eq!(installed[0].manifest.id, "gamepad");
    assert!(!installed[0].enabled);

    // 3. Point add-on to virtual TCP rig and enable it via Plugin Manager UI.
    harness.state_mut().plugin_manager_mut().set_addon_env(
        "gamepad",
        "RSLASER_GAMEPAD_VIRTUAL_TCP",
        &vtcp_addr,
    );
    harness.get_by_label("Installed Add-ons").click();
    harness.run_steps(2);
    harness.get_by_label("Enable Gamepad MPG Pendant").click();
    harness.run_steps(2);
    harness.state_mut().close_modal();
    harness.run_steps(2);

    // Accept the addon's virtual TCP connection.
    vtcp_listener.set_nonblocking(false).unwrap();
    let (mut vstream, _) = vtcp_listener.accept().expect("addon connects virtual TCP");
    vstream.set_nodelay(true).unwrap();
    let mut send_vg = |payload: Value| {
        let mut line = serde_json::to_string(&payload).unwrap();
        line.push('\n');
        vstream.write_all(line.as_bytes()).unwrap();
        vstream.flush().unwrap();
    };

    // Wait for dynamic MPG Pendant button + status pill to appear.
    pump_until(&mut harness, |app| {
        !app.plugin_manager().pendant_contributions().is_empty()
    });
    harness.run_steps(2);
    assert!(harness.query_by_label("MPG Pendant...").is_some());

    // 4. Drive virtual controller: connect neutral -> LB + West selects X -> DPadRight steps +1.0 mm.
    send_vg(json!({
        "connect": "Virtual MPG Pad",
        "state": {"buttons": []}
    }));
    std::thread::sleep(Duration::from_millis(80));
    harness.run_steps(2);

    send_vg(json!({
        "state": {"buttons": ["LeftBumper", "West"]}
    }));
    std::thread::sleep(Duration::from_millis(80));
    harness.run_steps(2);

    let x_before = harness.state().head_xyz_mm()[0];
    send_vg(json!({
        "state": {"dpad_x": 1, "buttons": ["LeftBumper"]}
    }));
    pump_until(&mut harness, |app| {
        (app.head_xyz_mm()[0] - (x_before + 1.0)).abs() < 1e-6
    });

    // 5. Press East (B) WITHOUT Deadman -> immediate EmergencyHalt in RslaserApp!
    harness.state_mut().safety.safety_state = SafetyState::Armed {
        keep_after_next_job: false,
    };
    harness.run_steps(1);
    let halts_before = harness.state().safety.halt_count;
    send_vg(json!({
        "state": {"buttons": ["East"]}
    }));
    pump_until(&mut harness, |app| app.safety.halt_count > halts_before);
    assert_eq!(harness.state().safety.safety_state, SafetyState::Disarmed);

    // 6. Disable add-on -> button disappears and child process shuts down cleanly.
    drop(vstream);
    harness.state_mut().dispatch_command("app.plugin_manager");
    harness.run_steps(2);
    harness.get_by_label("Disable Gamepad MPG Pendant").click();
    harness.run_steps(2);
    harness.state_mut().close_modal();
    harness.run_steps(2);
    assert!(
        harness.query_by_label("MPG Pendant...").is_none(),
        "MPG Pendant button must disappear immediately after disabling"
    );
    assert!(
        harness
            .state()
            .plugin_manager()
            .pendant_contributions()
            .is_empty()
    );

    repo_stop.store(true, Ordering::Relaxed);
    let _ = repo_srv.join();
}
