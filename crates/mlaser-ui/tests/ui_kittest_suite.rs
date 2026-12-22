//! Red-Green TDD UI & safety-chrome test suite for `mlaser-ui` using `egui_kittest::Harness`.

use egui::Key;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use mlaser_machine::SafetyState;
use mlaser_notify::secrets::SecretStore;
use mlaser_plugin_gamepad::{
    ButtonMask, GamepadButton, GamepadMpgConfig, GamepadPendantService, MpgAxis, MpgInterlockState,
    RawGamepadState, VirtualGamepadBackend,
};
use mlaser_services::commands::CommandRegistry;
use mlaser_services::config::ConfigService;
use mlaser_services::units::{QuantityKind, Units};
use mlaser_services::usermodes::UserMode;
use mlaser_ui::{
    ActiveModal, AppConfig, AppTheme, BannerTone, DockPolicy, EXPECTED_COMMAND_COUNT,
    EXPECTED_RIBBON_TABS, HOLD_TO_FIRE_SECS, HoldToFireButton, JOG_KEEPALIVE_MS, JogDirection,
    JogPad, MENU_NAMES, MlaserApp, QuantityInput, RUN_BAR_HEIGHT_PX, SafetyChromeEvent,
    SafetyChromeState, StateBanner, WorkspaceId, format_machine_coord_ltr, is_half_screen_folded,
    load_catalog_from_json, okabe_ito_palette, register_all_commands, ribbon_tabs,
    verify_catalog_integrity,
};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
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

    let mut app = MlaserApp::new(AppConfig {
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
        let mut app = MlaserApp::new(AppConfig::default());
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
            MlaserApp::from_creation_context(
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
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                    let mut buf = [0u8; 8192];
                    let mut total = 0usize;
                    while total < buf.len() {
                        match stream.read(&mut buf[total..]) {
                            Ok(0) => break,
                            Ok(k) => {
                                total += k;
                                if buf[..total].windows(4).any(|w| w == b"\r\n\r\n") {
                                    break;
                                }
                            }
                            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                            Err(_) => break,
                        }
                    }
                    if total == 0 {
                        continue;
                    }
                    let req = String::from_utf8_lossy(&buf[..total]);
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
                    let _ = stream.flush();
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

fn pump_until(harness: &mut Harness<'_, MlaserApp>, pred: impl Fn(&MlaserApp) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        harness.run_steps(2);
        if pred(harness.state()) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!(
        "timed out waiting for async UI state condition (modal={:?}, docs={}, parts={}, has_preview={}, err={:?})",
        harness.state().dialogs.active_modal,
        harness.state().onshape_ui().documents.len(),
        harness.state().onshape_ui().parts.len(),
        harness.state().onshape_ui().preview.is_some(),
        harness.state().onshape_ui().login_error,
    );
}

#[test]
fn onshape_one_time_login_then_browser_largest_face_clean_dxf_into_nesting() {
    let (base_url, stop, srv) = spawn_mock_onshape_server();
    let dir = tempdir().unwrap();
    let secrets = Arc::new(SecretStore::new(dir.path().join("secrets.json"), false));
    let cfg_path = dir.path().join("onshape_config.json");
    let mut cfg_svc = ConfigService::new("params");
    cfg_svc.register_onshape_defaults();

    let app_cfg = AppConfig {
        theme: AppTheme::Dark,
        simulator_mode: true,
        secret_store: Some(Arc::clone(&secrets)),
        config_service: Some(cfg_svc.clone()),
        onshape_config_path: Some(cfg_path.clone()),
        onshape_allow_insecure_localhost: true,
        onshape_default_base_url: Some(base_url.clone()),
        ..AppConfig::default()
    };

    // 1. First launch: no credentials yet -> clicking "Import from Onshape…" opens Login modal.
    {
        let mut harness = Harness::builder()
            .with_size(egui::vec2(1280.0, 900.0))
            .build_eframe(|cc| MlaserApp::from_creation_context(cc, app_cfg.clone()));
        harness.state_mut().set_workspace(WorkspaceId::Nest);
        harness.run();

        harness.get_by_label("Import from Onshape…").click();
        harness.run_steps(2);
        assert_eq!(
            harness.state().dialogs.active_modal,
            ActiveModal::OnshapeLogin
        );

        // Fill API keys & sign in once.
        harness.get_by_label("Access Key").focus();
        harness.get_by_label("Access Key").type_text("TEST_AK_123");
        harness.get_by_label("Secret Key").focus();
        harness.get_by_label("Secret Key").type_text("TEST_SK_456");
        harness.run_steps(1);
        harness.get_by_label("Sign In & Connect").click();

        // Automatically transitions straight into OnshapeBrowser and loads documents.
        pump_until(&mut harness, |app| {
            app.dialogs.active_modal == ActiveModal::OnshapeBrowser
                && !app.onshape_ui().documents.is_empty()
        });
        assert!(secrets.has("onshape.access_key"));
        assert!(secrets.has("onshape.secret_key"));
        assert!(cfg_path.exists());
        let cfg_text = std::fs::read_to_string(&cfg_path).unwrap();
        assert!(!cfg_text.contains("TEST_SK_456"));
        assert!(!cfg_text.contains("TEST_AK_123"));

        // Click document -> wait for parts -> click solid part -> auto largest-face preview.
        harness.get_by_label_contains("Robot Bracket").click();
        pump_until(&mut harness, |app| !app.onshape_ui().parts.is_empty());

        harness.get_by_label_contains("Plate").click();
        pump_until(&mut harness, |app| app.onshape_ui().preview.is_some());

        let preview = harness.state().onshape_ui().preview.as_ref().unwrap();
        assert_eq!(
            preview.profile.chosen_face_id, "F_BOT_CLEAN",
            "must automatically pick the larger un-pocketed face"
        );
        assert_eq!(
            preview.profile.hole_count, 1,
            "blind pocket must be excluded; only the through-hole remains"
        );
        assert!(
            preview.feature_free_verified,
            "clean cut DXF must verify zero center marks or extra drafting features"
        );

        // Add to Nesting and verify real geometry + placement.
        harness.get_by_label("Add to Nesting").click();
        harness.run_steps(2);
        assert_eq!(harness.state().dialogs.active_modal, ActiveModal::None);
        assert_eq!(harness.state().nest_job().parts.len(), 1);
        assert_eq!(harness.state().nest_job().parts[0].name, "Plate");
        let model_part = &harness.state().nest_job().parts[0].parts[0];
        assert_eq!(model_part.contours.len(), 2);
        assert!(model_part.contours.iter().all(|c| c.closed));
        assert_eq!(
            harness.state().nest_job().result.layouts.len(),
            1,
            "nesting produced 0 layouts; logs={:?}, placed={:?}",
            harness.state().log_lines(),
            harness.state().nest_job().result.placed
        );
        assert_eq!(
            harness.state().nest_job().result.layouts[0]
                .placements
                .len(),
            1
        );

        // Esc inside open OnshapeBrowserModal must still halt & close modal.
        harness.state_mut().open_onshape_import();
        harness.run_steps(2);
        assert_eq!(
            harness.state().dialogs.active_modal,
            ActiveModal::OnshapeBrowser
        );
        let halts_before = harness.state().safety.halt_count;
        harness.key_press(Key::Escape);
        harness.run_steps(2);
        assert_eq!(harness.state().dialogs.active_modal, ActiveModal::None);
        assert!(harness.state().safety.halt_count > halts_before);
    }

    // 2. Second launch sharing the same SecretStore + ConfigService: skips login completely!
    {
        let mut cfg_reloaded = ConfigService::new("params");
        cfg_reloaded.register_onshape_defaults();
        cfg_reloaded.load_json(&cfg_path).unwrap();
        let app_cfg2 = AppConfig {
            theme: AppTheme::Dark,
            simulator_mode: true,
            secret_store: Some(Arc::clone(&secrets)),
            config_service: Some(cfg_reloaded),
            onshape_config_path: Some(cfg_path),
            onshape_allow_insecure_localhost: true,
            onshape_default_base_url: Some(base_url),
            ..AppConfig::default()
        };
        let mut harness2 = Harness::builder()
            .with_size(egui::vec2(1280.0, 900.0))
            .build_eframe(|cc| MlaserApp::from_creation_context(cc, app_cfg2));
        harness2.state_mut().set_workspace(WorkspaceId::Nest);
        harness2.run();

        harness2.get_by_label("Import from Onshape…").click();
        harness2.run_steps(2);
        assert_eq!(
            harness2.state().dialogs.active_modal,
            ActiveModal::OnshapeBrowser,
            "second session must skip login completely when credentials are saved"
        );
    }

    stop.store(true, Ordering::Relaxed);
    let _ = srv.join();
}

#[test]
fn gamepad_mpg_pendant_ui_hud_and_virtual_controller_safety_flow() {
    let mut harness = Harness::builder()
        .with_size(egui::vec2(1280.0, 900.0))
        .build_eframe(|cc| {
            MlaserApp::from_creation_context(
                cc,
                AppConfig {
                    theme: AppTheme::Dark,
                    simulator_mode: true,
                    ..AppConfig::default()
                },
            )
        });

    let (backend, handle) = VirtualGamepadBackend::pair();
    let dev_id = handle.connect_default("Test MPG Controller");
    // Start with pre-deflected left stick -> must latch NeutralReturnRequired!
    handle.update_state(dev_id, |st| {
        st.left_x = 0.7;
    });

    let sink = harness.state().gamepad_control_sink();
    let svc = Arc::new(GamepadPendantService::new_manual(
        Box::new(backend),
        sink,
        GamepadMpgConfig::default(),
    ));
    harness.state_mut().set_gamepad_service(Arc::clone(&svc));

    // Open Machine -> Homing & jog tab.
    harness.state_mut().set_workspace(WorkspaceId::Machine);
    harness.state_mut().workspaces.machine.selected_tab = 1;
    harness.run_steps(3);

    let snap = svc.snapshot();
    assert_eq!(snap.active_axis, MpgAxis::Off);
    assert!(
        matches!(snap.interlock, MpgInterlockState::NeutralReturnRequired(_)),
        "pre-deflected stick must latch anti-jump NeutralReturnRequired, got {:?}",
        snap.interlock
    );

    // Center stick, hold LB deadman, select X axis, and emit D-Pad Right rising edge.
    handle.set_state(
        dev_id,
        RawGamepadState {
            left_x: 0.0,
            left_y: 0.0,
            pressed: ButtonMask::EMPTY.with(GamepadButton::LeftBumper),
            ..RawGamepadState::default()
        },
    );
    harness.run_steps(2);
    assert!(matches!(
        svc.snapshot().interlock,
        MpgInterlockState::AxisOff
    ));

    // Select X via West button (with deadman held and stick centered).
    handle.set_state(
        dev_id,
        RawGamepadState {
            pressed: ButtonMask::EMPTY
                .with(GamepadButton::LeftBumper)
                .with(GamepadButton::West),
            ..RawGamepadState::default()
        },
    );
    harness.run_steps(2);
    assert_eq!(svc.snapshot().active_axis, MpgAxis::X);
    assert!(matches!(
        svc.snapshot().interlock,
        MpgInterlockState::Ready {
            axis: MpgAxis::X,
            ..
        }
    ));

    let x_before = harness.state().head_xyz_mm()[0];
    handle.set_state(
        dev_id,
        RawGamepadState {
            dpad_x: 1,
            pressed: ButtonMask::EMPTY.with(GamepadButton::LeftBumper),
            ..RawGamepadState::default()
        },
    );
    harness.run_steps(2);
    let x_after = harness.state().head_xyz_mm()[0];
    assert!(
        (x_after - (x_before + 1.0)).abs() < 1e-6,
        "D-Pad +X step should advance head_xyz_mm[0] by +1.0 mm (before={x_before}, after={x_after})"
    );

    // Open full GamepadPendant modal and verify Esc halts & closes modal.
    harness.get_by_label("MPG Pendant…").click();
    harness.run_steps(2);
    assert_eq!(
        harness.state().dialogs.active_modal,
        ActiveModal::GamepadPendant
    );
    let halts_esc = harness.state().safety.halt_count;
    harness.key_press(Key::Escape);
    harness.run_steps(2);
    assert_eq!(harness.state().dialogs.active_modal, ActiveModal::None);
    assert!(harness.state().safety.halt_count > halts_esc);

    // Clear E-stop latch (release all inputs), re-arm app, then press East (B) WITHOUT Deadman.
    handle.set_state(dev_id, RawGamepadState::default());
    harness.run_steps(2);
    harness.state_mut().safety.safety_state = SafetyState::Armed {
        keep_after_next_job: false,
    };
    let halts_before_b = harness.state().safety.halt_count;
    handle.set_state(
        dev_id,
        RawGamepadState {
            pressed: ButtonMask::EMPTY.with(GamepadButton::East),
            ..RawGamepadState::default()
        },
    );
    harness.run_steps(2);
    assert!(
        harness.state().safety.halt_count > halts_before_b,
        "East (B) without deadman must trigger immediate EmergencyHalt"
    );
    assert_eq!(harness.state().safety.safety_state, SafetyState::Disarmed);
    assert_eq!(svc.snapshot().active_axis, MpgAxis::Off);
    assert!(matches!(
        svc.snapshot().interlock,
        MpgInterlockState::EStopLatched
    ));
}
