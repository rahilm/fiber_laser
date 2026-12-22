//! Red-Green TDD UI & safety-chrome test suite for `mlaser-ui` using `egui_kittest::Harness`.

use egui::Key;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use mlaser_machine::SafetyState;
use mlaser_services::commands::CommandRegistry;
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
use serde_json::Value;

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
