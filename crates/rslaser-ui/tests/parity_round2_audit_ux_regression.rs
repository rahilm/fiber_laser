//! Round-2 Red-phase UI/UX, run lifecycle, command alias/checked-ID, Nest selection,
//! `craft.mj_explode`, and modal shortcut-isolation regression suite for `rslaser-ui`.

use egui::{Event, Key, Modifiers, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use rslaser_machine::SafetyState;
use rslaser_model::{
    Arc as GeomArc, Contour, Craft, Document, LayerParams, Line, Part, Point, Segment,
};
use rslaser_services::usermodes::UserMode;
use rslaser_ui::{ActiveModal, AppConfig, AppTheme, RslaserApp, WorkspaceId};
use std::f64::consts::PI;
use std::path::PathBuf;
use std::time::Duration;
use tempfile::tempdir;

const WIN_SIZE: egui::Vec2 = vec2(1400.0, 900.0);

fn ctrl_mod() -> Modifiers {
    Modifiers {
        alt: false,
        ctrl: true,
        shift: false,
        mac_cmd: false,
        command: true,
    }
}

fn build_harness(data_dir: PathBuf, user_mode: UserMode) -> Harness<'static, RslaserApp> {
    Harness::builder()
        .with_size(WIN_SIZE)
        .build_eframe(move |cc| {
            RslaserApp::from_creation_context(
                cc,
                AppConfig {
                    theme: AppTheme::Dark,
                    user_mode,
                    demo_mode: false,
                    simulator_mode: true,
                    data_dir: Some(data_dir),
                    restore_enabled_plugins: false,
                    ..AppConfig::default()
                },
            )
        })
}

fn rect_contour(x: f64, y: f64, w: f64, h: f64) -> Contour {
    Contour::new(
        vec![
            Segment::Line(Line::new(Point::new(x, y), Point::new(x + w, y))),
            Segment::Line(Line::new(Point::new(x + w, y), Point::new(x + w, y + h))),
            Segment::Line(Line::new(Point::new(x + w, y + h), Point::new(x, y + h))),
            Segment::Line(Line::new(Point::new(x, y + h), Point::new(x, y))),
        ],
        true,
    )
}

fn circle_contour(cx: f64, cy: f64, r: f64) -> Contour {
    let arc = GeomArc::from_center_radius_angles(Point::new(cx, cy), r, 0.0, 2.0 * PI);
    Contour::new(vec![Segment::Arc(arc)], true)
}

fn rect_part(name: &str, x: f64, y: f64, w: f64, h: f64, layer: i32) -> Part {
    let mut craft = Craft::default();
    craft.layer = layer;
    let mut part = Part::new(name, vec![rect_contour(x, y, w, h)], craft);
    part.layer = Some(layer);
    part
}

fn plate_with_holes_doc(w: f64, h: f64, hole_r: f64, speed_mm_s: f64) -> Document {
    let mut doc = Document::default();
    let mut layer = LayerParams::default();
    layer.index = 0;
    layer.speed = speed_mm_s;
    doc.layers.insert(0, layer);

    let mut contours = vec![rect_contour(0.0, 0.0, w, h)];
    let dx = w * 0.25;
    let dy = h * 0.30;
    for &(cx, cy) in &[(dx, dy), (w - dx, dy), (w - dx, h - dy), (dx, h - dy)] {
        contours.push(circle_contour(cx, cy, hole_r));
    }
    let mut craft = Craft::default();
    craft.layer = 0;
    let mut part = Part::new("Plate4Holes", contours, craft);
    part.layer = Some(0);
    doc.parts.push(part);
    doc
}

fn load_doc_and_sync(harness: &mut Harness<'static, RslaserApp>, doc: Document) {
    {
        let app = harness.state_mut();
        *app.document_mut() = doc;
        app.sync_document_to_scene();
    }
    harness.run_steps(2);
}

fn press_key(harness: &mut Harness<'static, RslaserApp>, key: Key, modifiers: Modifiers) {
    harness.input_mut().events.push(Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers,
    });
    harness.run_steps(1);
    harness.input_mut().events.push(Event::Key {
        key,
        physical_key: None,
        pressed: false,
        repeat: false,
        modifiers,
    });
    harness.run_steps(1);
}

fn all_visible_labels(harness: &Harness<'static, RslaserApp>) -> String {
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

fn click_last_button(harness: &mut Harness<'static, RslaserApp>, label: &str) {
    let nodes: Vec<_> = harness.query_all_by_label(label).collect();
    let btn = nodes
        .into_iter()
        .last()
        .unwrap_or_else(|| panic!("expected button labeled '{label}'"));
    btn.click();
    harness.run_steps(2);
}

fn assert_no_unknown_command_logs(app: &RslaserApp) {
    let bad: Vec<&String> = app
        .log_lines()
        .iter()
        .filter(|l| l.contains("Unknown command"))
        .collect();
    assert!(
        bad.is_empty(),
        "unexpected Unknown command log entries: {bad:?}"
    );
}

fn dist_xy(a: [f64; 3], b: [f64; 3]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
}

#[test]
fn run_cockpit_dry_run_hold_and_resume_button_completes_without_unknown_command() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    load_doc_and_sync(&mut harness, plate_with_holes_doc(100.0, 60.0, 5.0, 30.0));
    harness.state_mut().set_workspace(WorkspaceId::Run);
    harness.run_steps(2);

    click_last_button(&mut harness, "Dry Run");
    std::thread::sleep(Duration::from_millis(180));
    harness.run_steps(2);
    assert!(matches!(
        harness.state().safety.safety_state,
        SafetyState::Running { armed: false }
    ));

    click_last_button(&mut harness, "Hold");
    harness.run_steps(2);
    assert!(
        matches!(
            harness.state().safety.safety_state,
            SafetyState::Paused { .. }
        ),
        "Hold must enter SafetyState::Paused, got {:?}",
        harness.state().safety.safety_state
    );
    let paused_xyz = harness.state().head_xyz_mm();

    click_last_button(&mut harness, "Resume");
    harness.run_steps(2);
    assert_no_unknown_command_logs(harness.state());
    assert!(
        matches!(
            harness.state().safety.safety_state,
            SafetyState::Running { armed: false }
        ),
        "Resume button must transition back to Running {{ armed: false }}, got {:?}",
        harness.state().safety.safety_state
    );
    assert!(
        harness.state().machine_controller().job_active(),
        "machine_controller.job_active() must be true after Resume"
    );

    std::thread::sleep(Duration::from_millis(250));
    harness.run_steps(2);
    let resumed_xyz = harness.state().head_xyz_mm();
    assert!(
        dist_xy(paused_xyz, resumed_xyz) > 0.5,
        "head must advance after clicking Resume (paused={paused_xyz:?}, resumed={resumed_xyz:?})"
    );
}

#[test]
fn run_cockpit_stop_during_dry_run_allows_immediate_restart_and_armed_cut_and_disarm() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    load_doc_and_sync(&mut harness, plate_with_holes_doc(100.0, 60.0, 5.0, 30.0));
    harness.state_mut().set_workspace(WorkspaceId::Run);
    harness.run_steps(2);

    // Start Dry Run and stop mid-run.
    click_last_button(&mut harness, "Dry Run");
    std::thread::sleep(Duration::from_millis(180));
    harness.run_steps(2);
    assert!(harness.state().machine_controller().job_active());

    click_last_button(&mut harness, "Stop");
    harness.run_steps(2);
    assert_eq!(harness.state().safety.safety_state, SafetyState::Disarmed);
    assert!(!harness.state().machine_controller().job_active());

    // Immediate Dry Run restart must move head and keep job_active() true.
    let restart_start_xyz = harness.state().head_xyz_mm();
    click_last_button(&mut harness, "Dry Run");
    harness.run_steps(2);
    assert!(
        harness.state().machine_controller().job_active(),
        "restarted Dry Run after Stop must activate machine_controller"
    );
    std::thread::sleep(Duration::from_millis(85));
    harness.run_steps(2);
    let restart_early_xyz = harness.state().head_xyz_mm();
    std::thread::sleep(Duration::from_millis(190));
    harness.run_steps(2);
    let restart_mid_xyz = harness.state().head_xyz_mm();
    let moved_dist = dist_xy(restart_start_xyz, restart_early_xyz)
        .max(dist_xy(restart_start_xyz, restart_mid_xyz))
        .max(dist_xy(restart_early_xyz, restart_mid_xyz));
    assert!(
        moved_dist > 0.5,
        "restarted Dry Run must move head (start={restart_start_xyz:?}, early={restart_early_xyz:?}, mid={restart_mid_xyz:?})"
    );

    // Stop, Arm, Disarm via Cockpit button -> must use run.disarm cleanly without Unknown command.
    click_last_button(&mut harness, "Stop");
    harness.run_steps(2);
    assert_eq!(harness.state().safety.safety_state, SafetyState::Disarmed);

    click_last_button(&mut harness, "Arm");
    harness.run_steps(2);
    assert!(
        harness.state().safety.safety_state.is_armed(),
        "Arm button must arm machine"
    );

    click_last_button(&mut harness, "Disarm");
    harness.run_steps(2);
    assert_no_unknown_command_logs(harness.state());
    assert_eq!(
        harness.state().safety.safety_state,
        SafetyState::Disarmed,
        "Disarm button must return SafetyState::Disarmed"
    );

    // Re-arm, confirm sheet, Start Cut -> live armed cut must run.
    click_last_button(&mut harness, "Arm");
    harness.run_steps(2);
    if let Some(btn) = harness.query_by_label("Confirm Sheet") {
        btn.click();
        harness.run_steps(1);
    }
    click_last_button(&mut harness, "Start Cut");
    std::thread::sleep(Duration::from_millis(180));
    harness.run_steps(2);
    assert!(
        matches!(
            harness.state().safety.safety_state,
            SafetyState::Running { armed: true }
        ),
        "Start Cut while armed must enter Running {{ armed: true }}, got {:?}",
        harness.state().safety.safety_state
    );
    assert!(harness.state().machine_controller().job_active());
    assert_no_unknown_command_logs(harness.state());
}

#[test]
fn run_cockpit_clicking_dry_run_while_paused_or_on_empty_doc_never_wedges_ui_in_running() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    harness.state_mut().set_workspace(WorkspaceId::Run);
    harness.run_steps(2);

    // (a) Empty document: clicking Dry Run or Start Cut must never wedge UI in Running.
    click_last_button(&mut harness, "Dry Run");
    harness.run_steps(2);
    assert!(
        harness.state().machine_controller().job_active()
            || !matches!(
                harness.state().safety.safety_state,
                SafetyState::Running { .. }
            ),
        "Empty-doc Dry Run wedged UI in {:?} while controller job_active=false",
        harness.state().safety.safety_state
    );
    let empty_labels = all_visible_labels(&harness).to_lowercase();
    assert!(
        empty_labels.contains("empty")
            || empty_labels.contains("no part")
            || empty_labels.contains("no geometry")
            || empty_labels.contains("nothing")
            || empty_labels.contains("refused")
            || empty_labels.contains("cannot")
            || empty_labels.contains("no contour"),
        "Empty-doc Dry Run must display a visible warning/error message; labels:\n{empty_labels}"
    );

    click_last_button(&mut harness, "Start Cut");
    harness.run_steps(2);
    assert!(
        harness.state().machine_controller().job_active()
            || !matches!(
                harness.state().safety.safety_state,
                SafetyState::Running { .. }
            ),
        "Empty-doc Start Cut wedged UI in {:?} while controller job_active=false",
        harness.state().safety.safety_state
    );

    // (b) While Paused: Dry Run / Frame must either be disabled or cleanly restart motion.
    load_doc_and_sync(&mut harness, plate_with_holes_doc(100.0, 60.0, 5.0, 30.0));
    harness.state_mut().set_workspace(WorkspaceId::Run);
    harness.run_steps(2);

    click_last_button(&mut harness, "Dry Run");
    std::thread::sleep(Duration::from_millis(160));
    harness.run_steps(2);
    click_last_button(&mut harness, "Hold");
    harness.run_steps(2);
    assert!(matches!(
        harness.state().safety.safety_state,
        SafetyState::Paused { .. }
    ));

    if let Some(dry_btn) = harness.query_all_by_label("Dry Run").last() {
        let enabled = !dry_btn.accesskit_node().is_disabled();
        if enabled {
            dry_btn.click();
            harness.run_steps(2);
            let ui_running = matches!(
                harness.state().safety.safety_state,
                SafetyState::Running { .. }
            );
            let ctl_running = matches!(
                harness.state().machine_controller().safety().state,
                SafetyState::Running { .. }
            );
            assert!(
                !ui_running || ctl_running,
                "Clicking Dry Run while Paused wedged UI in {:?} while controller safety is {:?}",
                harness.state().safety.safety_state,
                harness.state().machine_controller().safety().state
            );
        }
    }
}

#[test]
fn run_cockpit_resume_here_and_recut_contour_work_after_stopping_dry_run() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    load_doc_and_sync(&mut harness, plate_with_holes_doc(100.0, 60.0, 5.0, 25.0));
    harness.state_mut().set_workspace(WorkspaceId::Run);
    harness.run_steps(2);

    // Start Dry Run and stop mid-run.
    click_last_button(&mut harness, "Dry Run");
    std::thread::sleep(Duration::from_millis(180));
    harness.run_steps(2);
    assert!(harness.state().machine_controller().job_active());

    click_last_button(&mut harness, "Stop");
    harness.run_steps(2);
    assert_eq!(harness.state().safety.safety_state, SafetyState::Disarmed);
    assert!(!harness.state().machine_controller().job_active());

    // Clicking "Contour start" after Stop must resume motion on both UI and controller.
    click_last_button(&mut harness, "Contour start");
    harness.run_steps(2);
    assert!(
        matches!(
            harness.state().safety.safety_state,
            SafetyState::Running { .. }
        ),
        "Contour start after stopping Dry Run must enter SafetyState::Running, got {:?}",
        harness.state().safety.safety_state
    );
    assert!(
        harness.state().machine_controller().job_active(),
        "Contour start after stopping Dry Run must activate machine_controller"
    );

    // Stop again and click "Cut this contour again" -> motion must actually run.
    click_last_button(&mut harness, "Stop");
    harness.run_steps(2);
    assert!(!harness.state().machine_controller().job_active());

    let recut_start_xyz = harness.state().head_xyz_mm();
    click_last_button(&mut harness, "Cut this contour again");
    harness.run_steps(2);
    assert!(
        harness.state().machine_controller().job_active(),
        "Cut this contour again must start motion on machine_controller"
    );
    std::thread::sleep(Duration::from_millis(200));
    harness.run_steps(2);
    let recut_mid_xyz = harness.state().head_xyz_mm();
    assert!(
        dist_xy(recut_start_xyz, recut_mid_xyz) > 0.5,
        "Cut this contour again must move head (start={recut_start_xyz:?}, mid={recut_mid_xyz:?})"
    );
}

#[test]
fn escape_key_while_paused_triggers_emergency_halt_to_disarmed() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    load_doc_and_sync(&mut harness, plate_with_holes_doc(100.0, 60.0, 5.0, 25.0));
    harness.state_mut().set_workspace(WorkspaceId::Run);
    harness.run_steps(2);

    click_last_button(&mut harness, "Dry Run");
    std::thread::sleep(Duration::from_millis(160));
    harness.run_steps(2);
    assert!(matches!(
        harness.state().safety.safety_state,
        SafetyState::Running { .. }
    ));

    // Space engages one-way Hold -> Paused.
    press_key(&mut harness, Key::Space, Modifiers::NONE);
    assert!(
        matches!(
            harness.state().safety.safety_state,
            SafetyState::Paused { .. }
        ),
        "Space during Dry Run must enter Paused, got {:?}",
        harness.state().safety.safety_state
    );

    // Escape while Paused MUST trigger emergency halt to Disarmed and halt controller.
    press_key(&mut harness, Key::Escape, Modifiers::NONE);
    assert_eq!(
        harness.state().safety.safety_state,
        SafetyState::Disarmed,
        "Escape while Paused must halt to SafetyState::Disarmed"
    );
    assert!(
        !harness.state().machine_controller().job_active(),
        "Escape while Paused must halt machine_controller"
    );
}

#[test]
fn nest_export_all_file_modal_tag_and_command_aliases_and_checked_ids_resolve_cleanly() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);
    let mut doc = Document::default();
    let p1 = rect_part("UnselectedA", 0.0, 0.0, 50.0, 30.0, 0);
    let p2 = rect_part("UnselectedB", 80.0, 0.0, 40.0, 40.0, 0);
    doc.parts.push(p1);
    doc.parts.push(p2);
    load_doc_and_sync(&mut harness, doc);

    // Legacy command alias "view.fit" must resolve cleanly to "view.zoom_fit".
    assert!(
        harness.state_mut().dispatch_command("view.fit"),
        "dispatch_command(\"view.fit\") must resolve via resolve_command_alias"
    );
    assert_no_unknown_command_logs(harness.state());

    // Checked/active command IDs must match the canonical 350-command catalog IDs.
    {
        let app = harness.state_mut();
        app.canvas_mut().scene.options.unclosed_red = true;
        app.set_theme(AppTheme::HighContrast);
        assert!(app.dispatch_command("draw.trim"));
    }
    harness.run_steps(2);
    assert_no_unknown_command_logs(harness.state());

    let app = harness.state();
    assert!(
        app.shell
            .menu_bar
            .checked_commands
            .contains("show.unclosed_red"),
        "expected 'show.unclosed_red' in checked_commands, got {:?}",
        app.shell.menu_bar.checked_commands
    );
    assert!(
        app.shell
            .menu_bar
            .checked_commands
            .contains("shell.theme_high_contrast"),
        "expected 'shell.theme_high_contrast' in checked_commands, got {:?}",
        app.shell.menu_bar.checked_commands
    );
    assert_eq!(
        app.shell.menu_bar.active_tool_cmd.as_deref(),
        Some("draw.trim"),
        "expected active_tool_cmd == Some(\"draw.trim\"), got {:?}",
        app.shell.menu_bar.active_tool_cmd
    );

    // AddFromDesign with "Only selected" checked and 0 selected parts must NOT add all parts.
    harness.state_mut().set_workspace(WorkspaceId::Nest);
    harness.run_steps(2);
    let only_sel = harness
        .query_by_label("Only selected")
        .expect("Nest toolbar must expose 'Only selected' checkbox");
    only_sel.click();
    harness.run_steps(1);
    let add_btn = harness
        .query_by_label("Add from Design")
        .expect("Nest toolbar must expose 'Add from Design' button");
    add_btn.click();
    harness.run_steps(2);
    assert!(
        harness.state().nest_job().parts.is_empty(),
        "AddFromDesign with only_selected=true and 0 selected parts must add 0 parts, got {}",
        harness.state().nest_job().parts.len()
    );
}

#[test]
fn craft_mj_explode_splits_closed_part_at_microjoint_gaps_with_undo() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);

    let mut doc = Document::default();
    let mut part = rect_part("MjRect", 0.0, 0.0, 100.0, 60.0, 0);
    part.selected = true;
    doc.parts.push(part);
    let orig_len = doc.parts[0].contours[0].length();
    load_doc_and_sync(&mut harness, doc);

    assert!(harness.state_mut().dispatch_command("craft.mj_auto"));
    let mjs = harness.state().document().parts[0]
        .craft
        .micro_joints
        .clone();
    assert!(
        !mjs.is_empty(),
        "craft.mj_auto must place micro-joints on closed 100x60 rect"
    );
    let total_gap_mm: f64 = mjs.iter().map(|m| m.width).sum();
    assert!(total_gap_mm > 0.0);

    assert!(harness.state_mut().dispatch_command("craft.mj_explode"));
    let after = &harness.state().document().parts[0];
    assert!(
        after.contours.len() >= 2,
        "craft.mj_explode must split closed rect into multiple open sub-contours, got {}",
        after.contours.len()
    );
    assert!(
        after.contours.iter().all(|c| !c.closed),
        "exploded sub-contours must all be open"
    );
    let exploded_len: f64 = after.contours.iter().map(Contour::length).sum();
    assert!(
        exploded_len < orig_len - total_gap_mm * 0.5,
        "exploded total length ({exploded_len:.3}) must be reduced by micro-joint gaps (~{total_gap_mm:.3} mm) from original ({orig_len:.3})"
    );
    assert!(
        after.craft.micro_joints.is_empty(),
        "exploded part must clear micro_joints"
    );

    assert!(harness.state_mut().dispatch_command("edit.undo"));
    let undone = &harness.state().document().parts[0];
    assert_eq!(
        undone.contours.len(),
        1,
        "edit.undo must restore the single original contour"
    );
    assert!(
        undone.contours[0].closed,
        "edit.undo must restore the closed flag on the original contour"
    );
}

#[test]
fn modal_open_blocks_background_canvas_delete_and_select_all_while_preserving_esc_halt() {
    let dir = tempdir().unwrap();
    let mut harness = build_harness(dir.path().to_path_buf(), UserMode::Engineer);

    let mut doc = Document::default();
    let mut p1 = rect_part("KeepMe", 10.0, 10.0, 60.0, 40.0, 0);
    p1.selected = true;
    let p2 = rect_part("StayUnselected", 100.0, 10.0, 60.0, 40.0, 0);
    doc.parts.push(p1);
    doc.parts.push(p2);
    load_doc_and_sync(&mut harness, doc);

    // Open Settings modal with selected part on Design canvas.
    harness.state_mut().open_modal(ActiveModal::Settings);
    harness.run_steps(2);

    // Delete key behind open modal must NOT delete selected background part.
    press_key(&mut harness, Key::Delete, Modifiers::NONE);
    assert_eq!(
        harness.state().document().parts.len(),
        2,
        "Key::Delete must NOT delete background Design parts while ActiveModal::Settings is open"
    );

    // Ctrl/Cmd+A behind open modal must NOT select all background parts.
    press_key(&mut harness, Key::A, ctrl_mod());
    assert!(
        !harness.state().document().parts[1].selected,
        "Ctrl/Cmd+A must NOT select background Design parts while ActiveModal::Settings is open"
    );

    // While a job is active and Settings modal is open, Escape MUST still emergency-halt motion.
    harness.state_mut().close_modal();
    harness.run_steps(1);
    harness.state_mut().dispatch_command("run.dry_run");
    harness.run_steps(1);
    assert!(harness.state().machine_controller().job_active());

    harness.state_mut().open_modal(ActiveModal::Settings);
    harness.run_steps(1);
    press_key(&mut harness, Key::Escape, Modifiers::NONE);
    assert_eq!(
        harness.state().safety.safety_state,
        SafetyState::Disarmed,
        "Escape during active job with modal open must still emergency-halt to Disarmed"
    );
    assert!(
        !harness.state().machine_controller().job_active(),
        "Escape during active job with modal open must halt machine_controller"
    );
}
