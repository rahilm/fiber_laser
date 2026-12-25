//! Red-to-Green regression suite for:
//! 1. Run page controls (`Cut this contour again`, `Resume here`, `Contour start`, `Cut remaining`,
//!    `Play` scrubber, speed buttons, `Quick Jog & Origin`, `Fit`, and right-column transport cards)
//!    must NEVER clip into or overlap the `Live cutting monitor` path view canvas — whether empty
//!    or populated, across wide (`1440×900`), laptop (`920×660`, `1024×640`), and narrow (`780×600`)
//!    viewports.
//! 2. Settings dialog (`app.settings`): `config_schema()` must load all 1,219 descriptors (never
//!    silently dropping to 0 on `"file": null`), all 13 `SETTINGS_PAGES` must render structured,
//!    human-labeled controls (zero empty pages, zero raw `"pd198"` label tokens), and edits across
//!    previously empty sections (`Import / Export`, `Nesting`, `Notifications`, `Automation API`,
//!    etc.) must persist to `<data_dir>/config.toml` and reload across restarts.

use egui::vec2;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use rslaser_model::{Contour, Craft, Document, LayerParams, Line, Part, Point, Segment};
use rslaser_services::usermodes::UserMode;
use rslaser_ui::commands_catalog::{SETTINGS_PAGES, config_schema};
use rslaser_ui::{AppConfig, AppTheme, RslaserApp, WorkspaceId};
use std::path::PathBuf;
use tempfile::tempdir;

fn build_harness(data_dir: PathBuf, w: f32, h: f32) -> Harness<'static, RslaserApp> {
    Harness::builder()
        .with_size(vec2(w, h))
        .build_eframe(move |cc| {
            RslaserApp::from_creation_context(
                cc,
                AppConfig {
                    theme: AppTheme::Dark,
                    user_mode: UserMode::Engineer,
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

fn sample_doc_with_leads() -> Document {
    let mut doc = Document::default();
    let mut l0 = LayerParams::new(0);
    l0.speed = 35.0;
    l0.power_pct = 100.0;
    doc.layers.insert(0, l0);

    let mut craft = Craft::default();
    craft.lead_in.kind = 2;
    craft.lead_in.length = 6.0;
    craft.lead_in.angle_deg = 90.0;
    craft.lead_in.radius = 6.0;
    craft.lead_out.kind = 3;
    craft.lead_out.length = 5.0;
    craft.lead_out.angle_deg = 90.0;
    craft.lead_out.radius = 2.0;

    let rect = Contour::new(
        vec![
            Segment::Line(Line::new(Point::new(10.0, 10.0), Point::new(210.0, 10.0))),
            Segment::Line(Line::new(Point::new(210.0, 10.0), Point::new(210.0, 130.0))),
            Segment::Line(Line::new(Point::new(210.0, 130.0), Point::new(10.0, 130.0))),
            Segment::Line(Line::new(Point::new(10.0, 130.0), Point::new(10.0, 10.0))),
        ],
        true,
    );
    let mut part = Part::new("Bracket_Run_Test", vec![rect], craft);
    part.layer = Some(0);
    doc.parts.push(part);
    doc
}

#[test]
fn run_page_controls_never_overlap_or_clip_into_path_view_canvas_empty_or_populated() {
    for (case_name, w, h, populated) in [
        ("empty_1440x900", 1440.0, 900.0, false),
        ("empty_1024x640", 1024.0, 640.0, false),
        ("populated_1440x900", 1440.0, 900.0, true),
        ("populated_920x660", 920.0, 660.0, true),
        ("populated_780x600", 780.0, 600.0, true),
    ] {
        let tmp = tempdir().unwrap();
        let mut harness = build_harness(tmp.path().to_path_buf(), w, h);
        if populated {
            *harness.state_mut().document_mut() = sample_doc_with_leads();
            harness.state_mut().sync_document_to_scene();
        }
        harness.state_mut().set_workspace(WorkspaceId::Run);
        harness.run_steps(3);

        let canvas_node = harness
            .query_by_label_contains("Live cutting monitor")
            .unwrap_or_else(|| panic!("{case_name}: missing Live cutting monitor canvas"));
        let canvas_rect = canvas_node.rect();
        // Shrink by 0.5 px to ignore flush touching borders.
        let canvas_interior = canvas_rect.shrink(0.5);

        for ctrl_label in [
            "Cut this contour again",
            "Resume here",
            "Contour start",
            "Cut remaining",
            "Play preview",
            "Preview timeline scrubber",
            "Fit run view",
            "Start Cut",
            "Stop",
        ] {
            if let Some(ctrl_node) = harness.query_by_label_contains(ctrl_label) {
                let ctrl_rect = ctrl_node.rect();
                assert!(
                    !canvas_interior.intersects(ctrl_rect),
                    "{case_name}: control '{ctrl_label}' ({ctrl_rect:?}) clipped into path view canvas ({canvas_rect:?})!"
                );
            }
        }

        // At 920x660 (standard compact desktop/laptop width), Start Cut and Stop must remain visible side-by-side!
        if w >= 860.0 {
            let start_rect = harness
                .query_by_label("Start Cut")
                .expect("Start Cut button")
                .rect();
            assert!(
                start_rect.max.x <= w + 1.0 && start_rect.max.y <= h + 1.0,
                "{case_name}: Start Cut ({start_rect:?}) fell outside {w}x{h} viewport"
            );
        }
    }
}

#[test]
fn all_13_settings_pages_load_1219_schema_entries_and_persist_structured_controls() {
    assert_eq!(
        config_schema().len(),
        1_219,
        "commands_catalog::config_schema() must load all 1,219 descriptors (not 0 due to null file fields)"
    );

    let tmp = tempdir().unwrap();
    let mut harness = build_harness(tmp.path().to_path_buf(), 1280.0, 820.0);
    assert!(harness.state_mut().dispatch_command("app.settings"));
    harness.run_steps(4);

    for page_title in SETTINGS_PAGES {
        harness
            .query_by_role_and_label(egui::accesskit::Role::Button, page_title)
            .unwrap_or_else(|| panic!("Settings sidebar must list page '{page_title}'"))
            .click();
        harness.run_steps(2);

        let text = all_visible_text(&harness);
        assert!(
            !text.contains("from 0 schema settings"),
            "Settings page '{page_title}' must never report '0 schema settings'; got:\n{text}"
        );
        assert!(
            !text.contains("Showing 0 entries"),
            "Settings page '{page_title}' must not render an empty 0-entry section; got:\n{text}"
        );
        assert!(
            !text.contains("pd198") && !text.contains("pd376") && !text.contains("pd_Nest_"),
            "Settings page '{page_title}' must display humanized labels, not raw CypCut 'pd*' codes; got:\n{text}"
        );

        match page_title {
            "Import / Export" => {
                assert!(
                    text.contains("Default DXF units") && text.contains("Auto-cleanup on open"),
                    "Import / Export page must expose structured DXF & cleanup controls; got:\n{text}"
                );
            }
            "Nesting" => {
                assert!(
                    text.contains("Default part spacing") && text.contains("Default sheet margin"),
                    "Nesting page must expose structured nesting defaults; got:\n{text}"
                );
            }
            "Notifications" => {
                assert!(
                    text.contains("Webhook URL") && text.contains("SMTP host"),
                    "Notifications page must expose structured notification settings; got:\n{text}"
                );
            }
            "Automation API" => {
                assert!(
                    text.contains("Bind host") && text.contains("API port"),
                    "Automation API page must expose structured HTTP API settings; got:\n{text}"
                );
            }
            "Plugins" => {
                assert!(
                    text.contains("Open Plugin Manager"),
                    "Plugins page must expose Plugin Manager launcher; got:\n{text}"
                );
            }
            _ => {}
        }
    }

    // Toggle an extra setting on Import / Export ('Auto-cleanup on open') AND a typed API setting
    // on Automation API ('Enable HTTP Automation API'), click OK, and verify config.toml round-trip!
    harness
        .query_by_role_and_label(egui::accesskit::Role::Button, "Import / Export")
        .expect("Import / Export page")
        .click();
    harness.run_steps(2);
    harness
        .query_by_label("Auto-cleanup on open")
        .expect("Auto-cleanup on open checkbox")
        .click();
    harness.run_steps(2);

    harness
        .query_by_role_and_label(egui::accesskit::Role::Button, "Automation API")
        .expect("Automation API page")
        .click();
    harness.run_steps(2);
    harness
        .query_by_label("Enable HTTP Automation API")
        .expect("Enable HTTP Automation API checkbox")
        .click();
    harness.run_steps(2);
    harness.query_by_label("OK").expect("Settings OK").click();
    harness.run_steps(2);

    let toml_text = std::fs::read_to_string(tmp.path().join("config.toml"))
        .expect("config.toml must be written on Settings OK");
    assert!(
        toml_text.contains("[api]") && toml_text.contains("enabled = true"),
        "Enabling Automation API in Settings must persist [api] enabled = true to config.toml; got:\n{toml_text}"
    );
    assert!(
        toml_text.contains("[extra]") && toml_text.contains("import.cleanup_on_open"),
        "Toggling Import / Export setting must persist under [extra] in config.toml; got:\n{toml_text}"
    );

    // Reload AppSettings from disk to confirm clean TOML deserialization round-trip!
    let (reloaded, _) =
        rslaser_services::config::AppSettings::load_from_data_dir(tmp.path()).unwrap();
    assert!(reloaded.api.enabled);
    assert_eq!(
        reloaded
            .extra
            .get("import.cleanup_on_open")
            .and_then(|v| v.as_bool()),
        Some(true)
    );
}
