//! Red-to-Green regression suite for Multi-Machine Abstraction & Machine-Aware UX:
//! 1. **Unmistakable Active-Machine Visibility**: The currently active machine (`Fiber Laser (FSCUT)`
//!    vs `Bench G-Code Laser`) is prominently displayed in persistent shell chrome across every
//!    workspace (`Design`, `Process`, `Nest`, `Run`, `Machine` Tabs 0–5) and inside every wizard.
//! 2. **Startup & Persistent Profile Restoration (`config.toml` + `machines.toml`)**: Switching or
//!    editing/adding a machine profile persists across restarts instead of snapping back to `fscut-main`.
//! 3. **Cross-Workspace Machine Envelope & Capability Adaptation**:
//!    - `Design` canvas `table_size_mm` updates live to the selected machine's `work_area_mm`
//!      (`3000×1500 mm` on `fscut-main` -> `600×400 mm` on `grbl-bench`).
//!    - `StatusBar` shows `ZF:` on `fscut-main` (`supports_height_follower == true`) and hides
//!      `ZF:` on `grbl-bench` (`supports_height_follower == false`).
//!    - `Run` warns clearly when a loaded drawing exceeds the active machine's work area.
//! 4. **Driver-Specific Connection Config, Monitors, Parameters & Settings**:
//!    - `Machine -> Tab 0 (Connection)` adapts transport fields between Ethernet UDP/TCP (`fscut`)
//!      and Serial USB / Baud / `$32` Laser Mode (`grblhal`) and syncs `Endpoint URI` on switch.
//!    - `Machine -> Tab 3 (Monitors)` hides `ZF (Follower)`, `AF (Autofocus)`, and `EC (EtherCAT)`
//!      on `grbl-bench` while rendering 3-axis GRBL controller & interlock status.
//!    - `Machine -> Tab 4 (Parameters)` renders the 1,129 FSCUT parameters on `fscut-main`, and
//!      switches dynamically to GRBL `$$` settings (`$30`, `$32`, `$100`, `$110`, `$120`, `$130`)
//!      on `grbl-bench` with zero CypCut `ZFParam`/`ECParam` leakage.
//!    - `Settings -> Machine connection` exposes a real machine profile selector that switches the
//!      active machine on `OK`/`Apply`, and `Settings -> Advanced` adapts controller registers to
//!      the selected driver.
//! 5. **Capability-Aware & Machine-Adapted Wizards**:
//!    - `Machine -> Tab 2 (Guided setup)` disables unsupported hardware wizards (`Edge seek`,
//!      `Follower calibration`, `Focus homing`) and hides `Capacitive Edge-Seek Modes` on `grbl-bench`.
//!    - `WizardDialog` displays the active target machine name, adapts `Commissioning` steps to
//!      the machine, and blocks motion execution if an unsupported wizard is opened directly.

use egui::vec2;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use rslaser_model::{Contour, Craft, Document, Line, Part, Point, Segment};
use rslaser_services::usermodes::UserMode;
use rslaser_ui::{AppConfig, AppTheme, RslaserApp, WorkspaceId};
use std::path::PathBuf;
use tempfile::tempdir;

fn build_harness(data_dir: PathBuf, mode: UserMode) -> Harness<'static, RslaserApp> {
    Harness::builder()
        .with_size(vec2(1360.0, 860.0))
        .build_eframe(move |cc| {
            RslaserApp::from_creation_context(
                cc,
                AppConfig {
                    theme: AppTheme::Dark,
                    user_mode: mode,
                    demo_mode: false,
                    simulator_mode: true,
                    enable_native_os_dialogs: false,
                    data_dir: Some(data_dir),
                    plugins_dir: None,
                    restore_enabled_plugins: false,
                    ..AppConfig::default()
                },
            )
        })
}

fn all_visible_text(harness: &Harness<'static, RslaserApp>) -> String {
    let mut out = Vec::new();
    for node in harness.query_all_by_label_contains("") {
        if let Some(lbl) = node.accesskit_node().label() {
            out.push(lbl.to_string());
        }
        if let Some(val) = node.value() {
            out.push(val);
        }
    }
    out.join("\n")
}

fn large_sheet_part_doc() -> Document {
    let mut doc = Document::default();
    let rect = Contour::new(
        vec![
            Segment::Line(Line::new(Point::new(0.0, 0.0), Point::new(1200.0, 0.0))),
            Segment::Line(Line::new(
                Point::new(1200.0, 0.0),
                Point::new(1200.0, 800.0),
            )),
            Segment::Line(Line::new(Point::new(1200.0, 800.0), Point::new(0.0, 800.0))),
            Segment::Line(Line::new(Point::new(0.0, 800.0), Point::new(0.0, 0.0))),
        ],
        true,
    );
    doc.parts.push(Part::new(
        "Oversize_Panel_1200x800",
        vec![rect],
        Craft::default(),
    ));
    doc
}

#[test]
fn active_machine_is_clearly_visible_across_all_workspaces_and_adapts_bed_and_statusbar() {
    let tmp = tempdir().unwrap();
    let mut harness = build_harness(tmp.path().to_path_buf(), UserMode::Engineer);
    harness.run_steps(3);

    // Default machine: Fiber Laser (FSCUT) with 3000x1500 bed and ZF height follower
    assert_eq!(harness.state().active_profile_id(), "fscut-main");
    assert_eq!(
        harness.state().canvas().scene.options.table_size_mm,
        [3000.0, 1500.0]
    );
    for ws in [
        WorkspaceId::Design,
        WorkspaceId::Process,
        WorkspaceId::Nest,
        WorkspaceId::Run,
    ] {
        harness.state_mut().set_workspace(ws);
        harness.run_steps(2);
        let txt = all_visible_text(&harness);
        assert!(
            txt.contains("Fiber Laser (FSCUT)"),
            "Active machine 'Fiber Laser (FSCUT)' must be clearly visible on {ws:?} workspace; got:\n{txt}"
        );
    }
    let fscut_run_txt = all_visible_text(&harness);
    assert!(
        fscut_run_txt.to_ascii_lowercase().contains("zf:"),
        "StatusBar on fscut-main must display ZF height follower status"
    );

    // Switch to Bench G-Code Laser (grbl-bench, 600x400 mm, no height follower)
    assert!(harness.state_mut().switch_machine_profile("grbl-bench"));
    harness.run_steps(3);

    assert_eq!(
        harness.state().canvas().scene.options.table_size_mm,
        [600.0, 400.0],
        "Switching to grbl-bench must update Design canvas table_size_mm to 600x400 mm"
    );
    assert_eq!(
        harness.state().active_capabilities().work_envelope_mm.1,
        [600.0, 400.0, 80.0],
        "grbl-bench active_capabilities must reflect 600x400x80 mm envelope (not cloned 1500x3000 FSCUT)"
    );

    for ws in [
        WorkspaceId::Design,
        WorkspaceId::Process,
        WorkspaceId::Nest,
        WorkspaceId::Run,
    ] {
        harness.state_mut().set_workspace(ws);
        harness.run_steps(2);
        let txt = all_visible_text(&harness);
        assert!(
            txt.contains("Bench G-Code Laser"),
            "Active machine 'Bench G-Code Laser' must be clearly visible on {ws:?} workspace; got:\n{txt}"
        );
        assert!(
            !txt.to_ascii_lowercase().contains("zf:"),
            "StatusBar on grbl-bench (no height follower) must NOT show FSCUT 'ZF:' chip on {ws:?}"
        );
    }

    // Load a 1200x800 mm part while grbl-bench (600x400 mm) is active and verify Run warns clearly!
    *harness.state_mut().document_mut() = large_sheet_part_doc();
    harness.state_mut().sync_document_to_scene();
    harness.state_mut().set_workspace(WorkspaceId::Run);
    harness.run_steps(3);
    let run_txt = all_visible_text(&harness);
    assert!(
        run_txt.contains("600")
            && run_txt.contains("400")
            && run_txt.to_ascii_lowercase().contains("exceed"),
        "Run cockpit must warn when drawing bounds (1200x800) exceed active machine bed (600x400); got:\n{run_txt}"
    );
}

#[test]
fn machine_profile_selection_and_edits_persist_across_restart() {
    let tmp = tempdir().unwrap();
    let dir = tmp.path().to_path_buf();

    {
        let mut harness = build_harness(dir.clone(), UserMode::Service);
        assert!(harness.state_mut().switch_machine_profile("grbl-bench"));
        harness.run_steps(2);
    }

    // Restarting RslaserApp on the same data_dir MUST restore grbl-bench (not reset to fscut-main!)
    let mut harness2 = build_harness(dir, UserMode::Service);
    harness2.run_steps(2);
    assert_eq!(
        harness2.state().active_profile_id(),
        "grbl-bench",
        "Restarting RslaserApp must restore persisted active_profile_id 'grbl-bench' from config.toml/machines.toml"
    );
    assert_eq!(
        harness2.state().canvas().scene.options.table_size_mm,
        [600.0, 400.0]
    );
}

#[test]
fn machine_tabs_connection_monitors_and_parameters_adapt_to_selected_machine() {
    let tmp = tempdir().unwrap();
    let mut harness = build_harness(tmp.path().to_path_buf(), UserMode::Service);
    harness.state_mut().set_workspace(WorkspaceId::Machine);
    assert!(harness.state_mut().switch_machine_profile("grbl-bench"));
    harness.run_steps(3);

    // Tab 0 (Connection): must show serial/baud/laser-mode controls & synced serial endpoint (not stale udp://10.1.1.168:502)
    harness.state_mut().workspaces.machine.selected_tab = 0;
    harness.run_steps(2);
    let tab0_txt = all_visible_text(&harness);
    assert!(
        tab0_txt.contains("/dev/ttyUSB0") && tab0_txt.contains("115200"),
        "Machine Connection tab on grbl-bench must display serial port & baud rate; got:\n{tab0_txt}"
    );
    assert!(
        !tab0_txt.contains("udp://10.1.1.168:502"),
        "Machine Connection tab on grbl-bench must not retain stale FSCUT UDP endpoint draft; got:\n{tab0_txt}"
    );

    // Tab 3 (Monitors): must hide unsupported ZF / AF / EC tabs and still show active machine identity
    harness.state_mut().workspaces.machine.selected_tab = 3;
    harness.run_steps(2);
    let tab3_txt = all_visible_text(&harness);
    assert!(
        tab3_txt.contains("Bench G-Code Laser"),
        "Machine Monitors tab must keep active machine header visible; got:\n{tab3_txt}"
    );
    assert!(
        !tab3_txt.contains("ZF (Follower)")
            && !tab3_txt.contains("AF (Autofocus)")
            && !tab3_txt.contains("EC (EtherCAT)"),
        "Machine Monitors tab on grbl-bench must hide FSCUT-only ZF/AF/EC tabs; got:\n{tab3_txt}"
    );

    // Tab 4 (Parameters): must switch from 1,129 CypCut parameters to GRBL $$ settings ($30, $32, $100, $130)
    harness.state_mut().workspaces.machine.selected_tab = 4;
    harness.run_steps(2);
    let tab4_txt = all_visible_text(&harness);
    assert!(
        tab4_txt.contains("$32") && tab4_txt.contains("$100") && tab4_txt.contains("$130"),
        "Machine Parameters tab on grbl-bench must render GRBL $$ parameters ($32, $100, $130); got:\n{tab4_txt}"
    );
    assert!(
        !tab4_txt.contains("A0.EnableType") && !tab4_txt.contains("1,129"),
        "Machine Parameters tab on grbl-bench must NOT display FSCUT 1,129 CypCut parameters; got:\n{tab4_txt}"
    );
}

#[test]
fn guided_wizards_and_settings_dialog_adapt_to_selected_machine_capabilities() {
    let tmp = tempdir().unwrap();
    let mut harness = build_harness(tmp.path().to_path_buf(), UserMode::Engineer);

    // Open Settings -> Machine connection, switch active profile via Settings UI, click OK, and verify live switch!
    assert!(harness.state_mut().dispatch_command("app.settings"));
    harness.run_steps(3);
    harness
        .query_by_role_and_label(egui::accesskit::Role::Button, "Machine connection")
        .expect("Machine connection page")
        .click();
    harness.run_steps(2);
    harness
        .state_mut()
        .dialogs
        .settings
        .draft
        .machine
        .active_profile_id = "grbl-bench".to_string();
    harness.run_steps(2);
    harness.query_by_label("OK").expect("Settings OK").click();
    harness.run_steps(3);
    assert_eq!(
        harness.state().active_profile_id(),
        "grbl-bench",
        "Applying active_profile_id in Settings -> Machine connection must switch the live active machine!"
    );

    // On grbl-bench, Settings -> Advanced must NOT show FSCUT EtherCAT / AFDA registers!
    assert!(harness.state_mut().dispatch_command("app.settings"));
    harness.run_steps(3);
    harness
        .query_by_role_and_label(egui::accesskit::Role::Button, "Advanced")
        .expect("Advanced page")
        .click();
    harness.run_steps(2);
    let adv_txt = all_visible_text(&harness);
    assert!(
        !adv_txt.contains("AFDA.") && !adv_txt.contains("EC.ECAxis"),
        "Settings -> Advanced on grbl-bench must adapt controller registers to GRBL rather than FSCUT AFDA/EC; got:\n{adv_txt}"
    );
    harness
        .query_by_label("Cancel")
        .expect("Settings Cancel")
        .click();
    harness.run_steps(2);

    // Machine -> Tab 2 (Guided setup) on grbl-bench: Capacitive Edge-Seek Modes hidden and Follower calibration disabled
    harness.state_mut().set_workspace(WorkspaceId::Machine);
    harness.state_mut().workspaces.machine.selected_tab = 2;
    harness.run_steps(2);
    let tab2_txt = all_visible_text(&harness);
    assert!(
        !tab2_txt.contains("Capacitive Edge-Seek Modes"),
        "Guided setup on grbl-bench must hide Capacitive Edge-Seek Modes; got:\n{tab2_txt}"
    );
    let follower_btn = harness
        .query_by_label_contains("Follower calibration")
        .expect("Follower calibration card");
    assert!(
        follower_btn.accesskit_node().is_disabled(),
        "Follower calibration card on Guided setup must be disabled when active machine lacks height follower"
    );

    // Commissioning wizard on grbl-bench must clearly display 'Bench G-Code Laser'
    assert!(harness.state_mut().dispatch_command("wizard.commissioning"));
    harness.run_steps(3);
    let wiz_txt = all_visible_text(&harness);
    assert!(
        wiz_txt.contains("Bench G-Code Laser"),
        "Commissioning wizard must clearly display target machine 'Bench G-Code Laser'; got:\n{wiz_txt}"
    );
}
