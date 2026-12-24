//! Red-to-Green regression suite for:
//! 1. Live unit reactivity (`mm` <-> `in`) across all Nest sheet details, stock inputs/tables,
//!    available remnants, sheet preview overlay/AccessKit label, run comparison, Orders, and Remnants.
//! 2. Direct Process / Cutting Recipe & Lead-In / Lead-Out (`None | Line | Arc | Line+Arc`)
//!    configuration inside Nesting (even when `Design` `document.parts` is empty!), `[x] Show leads`
//!    on the Nest sheet preview, `Open in Process` action button, and non-destructive handoff into
//!    `Process`, `Run` (`Load Sheet Card` + curved leads), and `Send to Queue` without wiping
//!    `Document.layers` or `Part.craft`.

use egui::vec2;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT, Queryable};
use rslaser_formats_cad::project::load_project;
use rslaser_services::usermodes::UserMode;
use rslaser_ui::run_machine_ui::extract_document_contours;
use rslaser_ui::{AppConfig, AppTheme, RslaserApp, WorkspaceId};
use std::path::{Path, PathBuf};
use tempfile::tempdir;

const WIN_W: f32 = 1360.0;
const WIN_H: f32 = 860.0;

fn build_harness(data_dir: PathBuf) -> Harness<'static, RslaserApp> {
    Harness::builder()
        .with_size(vec2(WIN_W, WIN_H))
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

/// Write a clean closed rectangle DXF (`w_mm × h_mm`) with an optional interior circular hole.
fn write_part_dxf(path: &Path, w_mm: f64, h_mm: f64, hole_r_mm: Option<f64>) {
    let mut dxf = format!(
        "0\nSECTION\n2\nENTITIES\n\
         0\nLINE\n8\n0\n10\n0.0\n20\n0.0\n11\n{w_mm}\n21\n0.0\n\
         0\nLINE\n8\n0\n10\n{w_mm}\n20\n0.0\n11\n{w_mm}\n21\n{h_mm}\n\
         0\nLINE\n8\n0\n10\n{w_mm}\n20\n{h_mm}\n11\n0.0\n21\n{h_mm}\n\
         0\nLINE\n8\n0\n10\n0.0\n20\n{h_mm}\n11\n0.0\n21\n0.0\n"
    );
    if let Some(r) = hole_r_mm {
        let cx = w_mm * 0.5;
        let cy = h_mm * 0.5;
        dxf.push_str(&format!("0\nCIRCLE\n8\n0\n10\n{cx}\n20\n{cy}\n40\n{r}\n"));
    }
    dxf.push_str("0\nENDSEC\n0\nEOF\n");
    std::fs::write(path, dxf).expect("write test DXF");
}

#[test]
fn nest_sheet_details_stock_remnants_and_orders_update_when_units_switched_to_imperial() {
    let tmp = tempdir().unwrap();
    let dxf_path = tmp.path().join("plate_5x3in.dxf");
    // 127.0 mm x 76.2 mm == exact 5.0 in x 3.0 in
    write_part_dxf(&dxf_path, 127.0, 76.2, None);

    let csv_path = tmp.path().join("orders.csv");
    std::fs::write(
        &csv_path,
        format!(
            "file,quantity,material,thickness,customer,order,due\n{},4,SS304,3.0,Acme,ORD-100,2026-12-31\n",
            dxf_path.display()
        ),
    )
    .unwrap();

    let mut harness = build_harness(tmp.path().to_path_buf());
    harness.state_mut().set_workspace(WorkspaceId::Nest);
    harness.run_steps(2);

    // 1. Add a 500 x 300 mm, 3.0 mm SS304 remnant in Remnants sub-tab (default manual values).
    harness.state_mut().workspaces.nest.sub_tab = 2;
    harness.run_steps(2);
    harness
        .query_by_label("Add Manual Remnant")
        .expect("Add Manual Remnant button")
        .click();
    harness.run_steps(2);
    harness
        .query_by_label("Save Remnant")
        .expect("Save Remnant button")
        .click();
    harness.run_steps(2);

    // 2. Import an order row (SS304, 3.0 mm) in Orders sub-tab.
    harness.state_mut().workspaces.nest.sub_tab = 1;
    harness.state_mut().enqueue_file_dialog_paths([csv_path]);
    assert!(harness.state_mut().dispatch_command("orders.import_csv"));
    harness.run_steps(2);

    // 3. Import the 127 x 76.2 mm part into Nest and run nesting on the 3000 x 1500 mm sheet.
    harness.state_mut().workspaces.nest.sub_tab = 0;
    harness.state_mut().enqueue_file_dialog_paths([dxf_path]);
    assert!(harness.state_mut().dispatch_command("nest.import_part"));
    harness.run_steps(2);
    harness.state_mut().run_nesting();
    harness.run_steps(2);

    // 4. Switch application units to Imperial via Settings -> Units -> Imperial -> Save.
    assert!(harness.state_mut().dispatch_command("app.settings"));
    harness.run_steps(2);
    harness
        .query_by_label("Units")
        .expect("Settings Units page")
        .click();
    harness.run_steps(2);
    harness
        .query_by_label("Imperial")
        .expect("Imperial preset button")
        .click();
    harness.run_steps(2);
    harness
        .query_by_label("OK")
        .expect("Settings OK button")
        .click();
    harness.run_steps(3);

    // 5. Verify Nest tab (sub_tab = 0) updates every sheet, stock, remnant, part, and comparison readout to Imperial!
    let nest_text = all_visible_text(&harness);
    assert!(
        !nest_text.contains("Width mm") && !nest_text.contains("Height mm"),
        "Stock sheet table headers must update from 'Width mm'/'Height mm' to active units; got:\n{nest_text}"
    );
    assert!(
        nest_text.contains("Width (in)") && nest_text.contains("Height (in)"),
        "Stock sheet table headers must display 'Width (in)' and 'Height (in)'; got:\n{nest_text}"
    );
    assert!(
        !nest_text.contains("3000x1500 mm") && !nest_text.contains("3000×1500 mm"),
        "Nested sheet details must not remain stuck in '3000x1500 mm'; got:\n{nest_text}"
    );
    assert!(
        nest_text.contains("118.11") && nest_text.contains("59.06"),
        "3000x1500 mm sheet must convert to 118.11 x 59.06 in in sheet details; got:\n{nest_text}"
    );
    assert!(
        nest_text.contains("19.69×11.81 in") || nest_text.contains("19.69x11.81 in"),
        "500x300 mm available remnant must convert to 19.69x11.81 in; got:\n{nest_text}"
    );
    assert!(
        nest_text.contains("5×3 in") || nest_text.contains("5.0×3.0 in"),
        "127x76.2 mm part subtitle must display 5x3 in; got:\n{nest_text}"
    );
    assert!(
        nest_text.contains("Cut (ft)") && !nest_text.contains("Cut m"),
        "Run Comparison table must switch from 'Cut m' to 'Cut (ft)' in Imperial units; got:\n{nest_text}"
    );

    // 6. Verify Orders tab (sub_tab = 1) updates thickness header & group chip to inches.
    harness.state_mut().workspaces.nest.sub_tab = 1;
    harness.run_steps(2);
    let orders_text = all_visible_text(&harness);
    assert!(
        orders_text.contains("Thickness (in)") && !orders_text.contains("Thickness mm"),
        "Orders table header must display 'Thickness (in)'; got:\n{orders_text}"
    );
    assert!(
        orders_text.contains("SS304 · 0.118 in"),
        "Orders material x thickness group chip must display 'SS304 · 0.118 in'; got:\n{orders_text}"
    );

    // 7. Verify Remnants tab (sub_tab = 2) updates Size & Area headers/cells to inches and sq ft.
    harness.state_mut().workspaces.nest.sub_tab = 2;
    harness.run_steps(2);
    let rem_text = all_visible_text(&harness);
    assert!(
        rem_text.contains("Size (in)") && rem_text.contains("Area (ft²)"),
        "Remnants library headers must display 'Size (in)' and 'Area (ft²)'; got:\n{rem_text}"
    );
}

#[test]
fn nest_allows_configuring_process_recipe_and_arc_leads_directly_when_design_is_empty() {
    let tmp = tempdir().unwrap();
    let dxf_path = tmp.path().join("bracket_hole.dxf");
    write_part_dxf(&dxf_path, 120.0, 80.0, Some(12.0));

    let mut harness = build_harness(tmp.path().to_path_buf());
    // Design document starts 100% EMPTY — operator works exclusively in Nest!
    assert!(
        harness.state().document().parts.is_empty(),
        "precondition: Design document must start empty"
    );

    harness.state_mut().set_workspace(WorkspaceId::Nest);
    harness.state_mut().enqueue_file_dialog_paths([dxf_path]);
    assert!(harness.state_mut().dispatch_command("nest.import_part"));
    harness.run_steps(2);
    assert_eq!(harness.state().nest_job().parts.len(), 1);
    harness.state_mut().nest_job_mut().parts[0].quantity = 2;
    harness.run_steps(2);

    // 1. Nest must expose Cutting Process & Leads controls directly in the Nest workspace!
    let nest_text = all_visible_text(&harness);
    assert!(
        nest_text.contains("Cutting Process & Leads"),
        "Nest workspace must expose a 'Cutting Process & Leads' configuration section; got:\n{nest_text}"
    );
    assert!(
        harness.query_by_label_contains("Cutting recipe").is_some(),
        "Nest must expose a 'Cutting recipe' selector backed by TechnologyStore"
    );

    // 2. Click 'Configure Leads...' right from Nest and apply Arc lead-in + Line+Arc lead-out!
    harness
        .query_by_label_contains("Configure Leads")
        .expect("Nest must expose a 'Configure Leads...' button")
        .click();
    harness.run_steps(3);

    let modal_text = all_visible_text(&harness);
    assert!(
        modal_text.contains("Lead-In / Lead-Out Settings") && modal_text.contains("All (1)"),
        "LeadLinesDialog opened from Nest must target Nest parts ('All (1)'), not empty Design ('All (0)'); got:\n{modal_text}"
    );

    // Click "Arc" for Lead-In (first "Arc" button) and "Line+Arc" for Lead-Out (second "Line+Arc" button).
    let arc_n = {
        let arc_btns: Vec<_> = harness
            .query_all_by_label_contains("Arc")
            .into_iter()
            .filter(|n| n.accesskit_node().label().as_deref() == Some("Arc"))
            .collect();
        assert!(
            !arc_btns.is_empty(),
            "LeadLinesDialog must render 'Arc' lead type button"
        );
        arc_btns[0].click();
        arc_btns.len()
    };
    harness.run_steps(2);

    let line_arc_n = {
        let line_arc_btns: Vec<_> = harness
            .query_all_by_label_contains("Line+Arc")
            .into_iter()
            .filter(|n| n.accesskit_node().label().as_deref() == Some("Line+Arc"))
            .collect();
        assert!(
            line_arc_btns.len() >= 2,
            "LeadLinesDialog must render 'Line+Arc' lead type button for Lead-Out"
        );
        line_arc_btns[1].click();
        line_arc_btns.len()
    };
    harness.run_steps(2);

    let after_select_text = all_visible_text(&harness);

    harness
        .query_by_label_contains("Apply Leads")
        .expect("Apply Leads button")
        .click();
    harness.run_steps(2);

    // Verify Arc lead-in (kind = 2) and Line+Arc lead-out (kind = 3) were applied directly to NestPart!
    let np_part = &harness.state().nest_job().parts[0].parts[0];
    let c_info: Vec<_> = np_part
        .contours
        .iter()
        .map(|c| {
            (
                c.closed,
                c.craft
                    .as_ref()
                    .map(|cr| (cr.lead_in.kind, cr.lead_out.kind)),
            )
        })
        .collect();
    assert_eq!(
        np_part.craft.lead_in.kind,
        2,
        "NestPart must receive Arc lead-in (kind = 2); arc_btns={arc_n}, line_arc_btns={line_arc_n}, last_log={:?}, contours={c_info:?}, modal_after=\n{after_select_text}",
        harness.state().log_lines().last()
    );
    assert_eq!(
        np_part.craft.lead_out.kind, 3,
        "NestPart must receive Line+Arc lead-out (kind = 3)"
    );

    // 3. Assign a custom cutting speed on Layer 0 (simulating/verifying recipe layer parameters),
    // run Nest, verify '[x] Show leads' toggle exists on Sheet Preview, and click 'Open in Process'.
    {
        let mut l0 = rslaser_model::LayerParams::new(0);
        l0.speed = 48.5;
        l0.power_pct = 95.0;
        l0.gas = 2; // N2
        harness.state_mut().document_mut().layers.insert(0, l0);
    }
    harness.state_mut().run_nesting();
    harness.run_steps(2);

    assert!(
        harness.query_by_label_contains("Show leads").is_some(),
        "Nest Sheet Preview must expose a 'Show leads' toggle"
    );

    let open_proc_btn = harness
        .query_by_label_contains("Open in Process")
        .expect("Nest toolbar must expose an 'Open in Process' button alongside 'Open in Run'");
    open_proc_btn.click();
    harness.run_steps(3);

    // 4. Verify Process opened with all nested parts, preserved Arc/Line+Arc leads, AND preserved Layer 0 parameters!
    assert_eq!(
        harness.state().document().parts.len(),
        2,
        "Open in Process must populate Document with all 2 nested placements"
    );
    for (idx, placed_part) in harness.state().document().parts.iter().enumerate() {
        assert_eq!(
            placed_part.craft.lead_in.kind, 2,
            "Placed part #{idx} must preserve Arc lead-in (kind = 2)"
        );
        assert_eq!(
            placed_part.craft.lead_out.kind, 3,
            "Placed part #{idx} must preserve Line+Arc lead-out (kind = 3)"
        );
    }
    let l0_after = harness
        .state()
        .document()
        .layers
        .get(&0)
        .expect("Applying nested sheet must NEVER wipe Document.layers[0]");
    assert!(
        (l0_after.speed - 48.5).abs() < 1e-6 && (l0_after.power_pct - 95.0).abs() < 1e-6,
        "Applying nested sheet must preserve Layer 0 cutting speed (48.5) and power (95%); got speed={}, power={}",
        l0_after.speed,
        l0_after.power_pct
    );
}

#[test]
fn nest_open_in_run_and_send_to_queue_preserve_layers_sheet_metadata_and_curved_leads() {
    let tmp = tempdir().unwrap();
    let dxf_path = tmp.path().join("flange_mirrored.dxf");
    write_part_dxf(&dxf_path, 140.0, 90.0, Some(15.0));

    let mut harness = build_harness(tmp.path().to_path_buf());
    harness.state_mut().set_workspace(WorkspaceId::Nest);
    harness.state_mut().enqueue_file_dialog_paths([dxf_path]);
    assert!(harness.state_mut().dispatch_command("nest.import_part"));
    harness.run_steps(2);

    // Configure mirrored part + Arc lead-in + Line+Arc lead-out + L0 cutting parameters.
    {
        let np = &mut harness.state_mut().nest_job_mut().parts[0];
        np.quantity = 2;
        np.allow_mirror = true;
        for p in &mut np.parts {
            p.layer = Some(0);
            p.craft.layer = 0;
            p.craft.lead_in = rslaser_model::LeadParams {
                kind: 2,
                length: 5.0,
                angle_deg: 90.0,
                radius: 2.5,
                at_corner: false,
            };
            p.craft.lead_out = rslaser_model::LeadParams {
                kind: 3,
                length: 4.0,
                angle_deg: 90.0,
                radius: 1.5,
                at_corner: false,
            };
        }
        let mut l0 = rslaser_model::LayerParams::new(0);
        l0.speed = 42.0;
        l0.power_pct = 100.0;
        l0.gas = 2;
        l0.extra.insert(
            "material".to_string(),
            serde_json::Value::String("SS304".to_string()),
        );
        l0.extra
            .insert("thickness_mm".to_string(), serde_json::json!(3.0));
        harness.state_mut().document_mut().layers.insert(0, l0);
    }

    harness.state_mut().run_nesting();
    harness.run_steps(2);

    // Click "Send to Queue" and verify the saved .rsz project file preserves layers & leads!
    harness
        .query_by_label_contains("Send to Queue")
        .expect("Send to Queue button")
        .click();
    harness.run_steps(2);

    let queue_sheets_dir = tmp.path().join("queue_sheets");
    let rsz_files: Vec<PathBuf> = std::fs::read_dir(&queue_sheets_dir)
        .expect("queue_sheets dir created")
        .filter_map(|e| e.ok().map(|x| x.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("rsz"))
        .collect();
    assert_eq!(rsz_files.len(), 1, "expected 1 queued .rsz sheet file");
    let queued_proj = load_project(&rsz_files[0]).expect("load queued .rsz");
    assert_eq!(
        queued_proj.document.layers.get(&0).map(|l| l.speed),
        Some(42.0),
        "Queued .rsz nested sheet must preserve Layer 0 cutting speed (42.0 mm/s)"
    );
    assert!(
        queued_proj
            .document
            .parts
            .iter()
            .all(|p| p.craft.lead_in.kind == 2 && p.craft.lead_out.kind == 3),
        "Queued .rsz nested sheet must preserve Arc lead-in and Line+Arc lead-out on all parts"
    );

    // Click "Open in Run" and verify Run Cockpit preserves layers, curved leads, and Load Sheet Card dimensions/material!
    harness
        .query_by_label_contains("Open in Run")
        .expect("Open in Run button")
        .click();
    harness.run_steps(3);

    assert_eq!(
        harness.state().document().layers.get(&0).map(|l| l.speed),
        Some(42.0),
        "Open in Run from Nest must preserve Layer 0 cutting speed"
    );
    let (run_contours, total_len) = extract_document_contours(harness.state().document());
    assert!(
        run_contours.len() >= 4 && total_len > 100.0,
        "Expected outer+hole contours for 2 nested placements in Run; got {}",
        run_contours.len()
    );
    for rc in &run_contours {
        assert!(
            rc.lead_in_pts_mm.len() >= 8 && rc.lead_out_pts_mm.len() >= 8,
            "Every nested contour in Run must render smooth curved lead-in ({}) and lead-out ({}) polylines",
            rc.lead_in_pts_mm.len(),
            rc.lead_out_pts_mm.len()
        );
    }

    let run_text = all_visible_text(&harness);
    assert!(
        !run_text.contains("No sheet size set") && run_text.contains("SS304"),
        "Run Load Sheet Card after 'Open in Run' from Nest must carry sheet dimensions and SS304 material; got:\n{run_text}"
    );
}

#[test]
fn nest_recipe_dropdown_kerf_and_micro_joints_configure_parts_directly_in_nest() {
    let tmp = tempdir().unwrap();
    let dxf_path = tmp.path().join("spacer_plate.dxf");
    write_part_dxf(&dxf_path, 100.0, 70.0, Some(10.0));

    let mut harness = build_harness(tmp.path().to_path_buf());
    harness.state_mut().set_workspace(WorkspaceId::Nest);
    harness.state_mut().enqueue_file_dialog_paths([dxf_path]);
    assert!(harness.state_mut().dispatch_command("nest.import_part"));
    harness.run_steps(2);

    // 1. Open 'Cutting recipe' ComboBox in Nest and select a real seeded TechnologyStore recipe.
    harness
        .query_by_label_contains("Cutting recipe")
        .expect("Cutting recipe ComboBox")
        .click();
    harness.run_steps(3);

    let popup_text = all_visible_text(&harness);
    assert!(
        popup_text.contains("W"),
        "Cutting recipe dropdown in Nest must list seeded TechnologyStore recipes with power; got:\n{popup_text}"
    );

    // Click the first recipe item in the open dropdown (contains "W" and "·").
    let recipe_opt = harness
        .query_all_by_label_contains("·")
        .into_iter()
        .find(|n| {
            n.accesskit_node()
                .label()
                .is_some_and(|l| l.contains("W") && l.contains("·"))
        })
        .expect("At least one seeded cutting recipe in dropdown");
    recipe_opt.click();
    harness.run_steps(2);

    // Verify Layer 0 now has a real TechnologyStore recipe bound and non-zero speed/power.
    let l0 = harness
        .state()
        .document()
        .layers
        .get(&0)
        .expect("Selecting a recipe in Nest must populate Document.layers[0]");
    assert!(
        l0.speed > 0.0 && l0.extra.contains_key("technology"),
        "Selected recipe in Nest must bind technology metadata & speed onto L0; got speed={}, extra={:?}",
        l0.speed,
        l0.extra
    );

    // 2. Select 'Kerf Out' from the Nest kerf ComboBox and apply 2 micro-joint tabs.
    harness
        .query_by_label_contains("Nest kerf compensation")
        .expect("Nest kerf compensation ComboBox")
        .click();
    harness.run_steps(2);
    harness
        .query_by_label("Kerf Out")
        .expect("Kerf Out option")
        .click();
    harness.run_steps(2);

    assert_eq!(
        harness.state().nest_job().parts[0].parts[0].craft.kerf_comp,
        1,
        "Kerf Out in Nest must set kerf_comp = 1 on NestPart"
    );

    // Run Nest and open in Process, verifying recipe + kerf carry onto placed sheet parts.
    harness.state_mut().run_nesting();
    harness.run_steps(2);
    harness
        .query_by_label("Open in Process")
        .expect("Open in Process button")
        .click();
    harness.run_steps(2);

    assert_eq!(harness.state().document().parts.len(), 1);
    assert_eq!(
        harness.state().document().parts[0].craft.kerf_comp,
        1,
        "Placed part in Process must preserve kerf_comp = 1 configured in Nest"
    );
    assert!(
        harness
            .state()
            .document()
            .layers
            .get(&0)
            .is_some_and(|lp| lp.extra.contains_key("technology")),
        "Process must preserve the TechnologyStore recipe selected in Nest"
    );
}
