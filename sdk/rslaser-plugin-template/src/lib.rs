//! Parametric 6-panel finger-joint laser box generator plugin for rslaser Plugin API v3.
//!
//! Compiles to a zero-WASI WebAssembly Component (`wasm32-unknown-unknown` +
//! `rsplugin-packer` ComponentEncoder) implementing `world rslaser-plugin`.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod box_geom;

#[cfg(all(target_arch = "wasm32", not(test)))]
mod guest_runtime {
    use alloc::format;
    use alloc::string::{String, ToString};
    use alloc::vec;
    use alloc::vec::Vec;
    use core::panic::PanicInfo;

    use crate::box_geom::{BoxParams, GeneratedBox, build_panel_json_spec, generate_box_parts};

    #[global_allocator]
    static ALLOC: dlmalloc::GlobalDlmalloc = dlmalloc::GlobalDlmalloc;

    #[panic_handler]
    fn panic(_info: &PanicInfo<'_>) -> ! {
        core::arch::wasm32::unreachable()
    }

    wit_bindgen::generate!({
        path: "wit/rslaser-plugin.wit",
        world: "rslaser-plugin",
    });

    use rslaser::plugin::host_config;
    use rslaser::plugin::host_document;
    use rslaser::plugin::host_machine;
    use rslaser::plugin::host_secrets;
    use rslaser::plugin::host_shop;
    use rslaser::plugin::host_ui;
    use rslaser::plugin::types::{
        CommandMetadata, OrderRow, PluginError, UiActionButton, UiColumnPriority, UiElement,
        UiFieldKind, UiFormField, UiNotification, UiNotificationLevel, UiPanelSpec,
        UiProgressBanner, UiTableColumn, UiTableRow, UiTableSpec, WorkspaceMetadata,
    };

    const PLUGIN_ID: &str = "box_maker";
    const WORKSPACE_ID: &str = "ws_box_maker";
    const CMD_GENERATE: &str = "plugin.box_maker.generate";
    const CMD_DIAGNOSTICS: &str = "plugin.box_maker.diagnostics";
    const CMD_RESET: &str = "plugin.box_maker.reset_defaults";

    fn fmt_plugin_error(err: PluginError) -> String {
        match err {
            PluginError::PermissionDenied(m) => format!("permission-denied: {m}"),
            PluginError::JobActiveLocked(m) => format!("job-active-locked: {m}"),
            PluginError::InvalidInput(m) => format!("invalid-input: {m}"),
            PluginError::NetworkBlocked(m) => format!("network-blocked: {m}"),
            PluginError::RateLimited(m) => format!("rate-limited: {m}"),
            PluginError::Internal(m) => format!("internal: {m}"),
        }
    }

    fn load_params_with_overrides(override_json: &str) -> Result<(BoxParams, bool), String> {
        let mut params = BoxParams::default();
        let mut defaults_applied = false;
        if let Ok(raw) = host_config::get_setting("plugin.box_maker.defaults") {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && trimmed != "null" {
                params.merge_json(trimmed)?;
                defaults_applied = true;
            }
        }
        params.merge_json(override_json)?;
        params.validate()?;
        Ok((params, defaults_applied))
    }

    fn build_wit_panel(
        params: &BoxParams,
        generated: &GeneratedBox,
        machine_state: &str,
        job_active: bool,
    ) -> UiPanelSpec {
        let rows: Vec<UiTableRow> = generated
            .summaries
            .iter()
            .map(|s| UiTableRow {
                id: s.id.clone(),
                cells: vec![
                    s.label.clone(),
                    format!("{:.1}", s.width_mm),
                    format!("{:.1}", s.height_mm),
                    format!("{}", s.fingers),
                    format!("{:.1}", s.perimeter_mm),
                    format!("{:.2}", s.area_mm2 / 100.0),
                ],
                selected: false,
            })
            .collect();

        let banner = if job_active {
            UiProgressBanner {
                message: "Document edits locked while a laser job is active".to_string(),
                fraction: None,
                cancellable: false,
            }
        } else {
            UiProgressBanner {
                message: format!(
                    "Ready ({} panels, {:.2} cm^2, machine={machine_state})",
                    generated.summaries.len(),
                    generated.total_area_mm2 / 100.0
                ),
                fraction: Some(1.0),
                cancellable: false,
            }
        };

        UiPanelSpec {
            title: "Box Maker".to_string(),
            elements: vec![
                UiElement::Heading("Parametric Finger-Joint Box Maker".to_string()),
                UiElement::Paragraph(format!(
                    "Outer {:.1} x {:.1} x {:.1} mm | {} ({:.1} mm) | Kerf {:.2} mm | {} fingers",
                    params.width_mm,
                    params.depth_mm,
                    params.height_mm,
                    params.material,
                    params.thickness_mm,
                    params.kerf_mm,
                    params.finger_count
                )),
                UiElement::Progress(banner),
                UiElement::FormField(UiFormField {
                    id: "width_mm".to_string(),
                    label: "Width (mm)".to_string(),
                    kind: UiFieldKind::Number(params.width_mm),
                    value: format!("{:.1}", params.width_mm),
                    enabled: true,
                }),
                UiElement::FormField(UiFormField {
                    id: "depth_mm".to_string(),
                    label: "Depth (mm)".to_string(),
                    kind: UiFieldKind::Number(params.depth_mm),
                    value: format!("{:.1}", params.depth_mm),
                    enabled: true,
                }),
                UiElement::FormField(UiFormField {
                    id: "height_mm".to_string(),
                    label: "Height (mm)".to_string(),
                    kind: UiFieldKind::Number(params.height_mm),
                    value: format!("{:.1}", params.height_mm),
                    enabled: true,
                }),
                UiElement::FormField(UiFormField {
                    id: "thickness_mm".to_string(),
                    label: "Sheet Thickness (mm)".to_string(),
                    kind: UiFieldKind::Number(params.thickness_mm),
                    value: format!("{:.2}", params.thickness_mm),
                    enabled: true,
                }),
                UiElement::FormField(UiFormField {
                    id: "finger_count".to_string(),
                    label: "Fingers per Edge (odd)".to_string(),
                    kind: UiFieldKind::Number(params.finger_count as f64),
                    value: format!("{}", params.finger_count),
                    enabled: true,
                }),
                UiElement::FormField(UiFormField {
                    id: "kerf_mm".to_string(),
                    label: "Kerf Compensation (mm)".to_string(),
                    kind: UiFieldKind::Number(params.kerf_mm),
                    value: format!("{:.2}", params.kerf_mm),
                    enabled: true,
                }),
                UiElement::FormField(UiFormField {
                    id: "material".to_string(),
                    label: "Material".to_string(),
                    kind: UiFieldKind::Choice(vec![
                        "Birch Plywood".to_string(),
                        "Acrylic".to_string(),
                        "MDF".to_string(),
                        "Stainless 304".to_string(),
                    ]),
                    value: params.material.clone(),
                    enabled: true,
                }),
                UiElement::FormField(UiFormField {
                    id: "order_reference".to_string(),
                    label: "Order Reference".to_string(),
                    kind: UiFieldKind::Text(params.order_reference.clone()),
                    value: params.order_reference.clone(),
                    enabled: true,
                }),
                UiElement::FormField(UiFormField {
                    id: "quantity".to_string(),
                    label: "Box Quantity".to_string(),
                    kind: UiFieldKind::Number(params.quantity as f64),
                    value: format!("{}", params.quantity),
                    enabled: true,
                }),
                UiElement::FormField(UiFormField {
                    id: "open_top".to_string(),
                    label: "Open Top".to_string(),
                    kind: UiFieldKind::Toggle(params.open_top),
                    value: if params.open_top { "true" } else { "false" }.to_string(),
                    enabled: true,
                }),
                UiElement::Separator,
                UiElement::Table(UiTableSpec {
                    id: "parts_preview".to_string(),
                    columns: vec![
                        UiTableColumn {
                            id: "panel".to_string(),
                            label: "Panel".to_string(),
                            priority: UiColumnPriority::Primary,
                            width_px: Some(96),
                        },
                        UiTableColumn {
                            id: "width".to_string(),
                            label: "W (mm)".to_string(),
                            priority: UiColumnPriority::Primary,
                            width_px: Some(72),
                        },
                        UiTableColumn {
                            id: "height".to_string(),
                            label: "H (mm)".to_string(),
                            priority: UiColumnPriority::Primary,
                            width_px: Some(72),
                        },
                        UiTableColumn {
                            id: "fingers".to_string(),
                            label: "Fingers".to_string(),
                            priority: UiColumnPriority::Secondary,
                            width_px: Some(64),
                        },
                        UiTableColumn {
                            id: "perim".to_string(),
                            label: "Perim (mm)".to_string(),
                            priority: UiColumnPriority::Compact,
                            width_px: Some(88),
                        },
                        UiTableColumn {
                            id: "area".to_string(),
                            label: "Area (cm^2)".to_string(),
                            priority: UiColumnPriority::Compact,
                            width_px: Some(88),
                        },
                    ],
                    rows,
                    total_rows: generated.summaries.len() as u32,
                    empty_text: Some("No panels computed".to_string()),
                }),
                UiElement::ActionButton(UiActionButton {
                    id: "generate".to_string(),
                    label: "Generate 6 Panels".to_string(),
                    enabled: !job_active,
                    primary: true,
                }),
                UiElement::ActionButton(UiActionButton {
                    id: "submit_orders".to_string(),
                    label: "Submit Order Rows".to_string(),
                    enabled: true,
                    primary: false,
                }),
                UiElement::ActionButton(UiActionButton {
                    id: "reset".to_string(),
                    label: "Reset Defaults".to_string(),
                    enabled: true,
                    primary: false,
                }),
            ],
        }
    }

    fn build_order_rows(params: &BoxParams, generated: &GeneratedBox) -> Vec<OrderRow> {
        generated
            .summaries
            .iter()
            .map(|s| OrderRow {
                reference: params.order_reference.clone(),
                name: format!("{} Panel ({:.1}x{:.1}mm)", s.label, s.width_mm, s.height_mm),
                material: params.material.clone(),
                thickness_mm: params.thickness_mm,
                quantity: params.quantity,
                file_name: Some(format!("{}.json", s.id)),
                note: Some(format!(
                    "finger_count={}, kerf_mm={:.2}",
                    s.fingers, params.kerf_mm
                )),
            })
            .collect()
    }

    #[derive(serde::Serialize)]
    struct GenerateResponse<'a> {
        plugin_id: &'static str,
        panel_count: usize,
        orders_submitted: u32,
        defaults_applied: bool,
        technology: Option<String>,
        machine_state: String,
        machine_job_active: bool,
        params: &'a BoxParams,
        summaries: &'a [crate::box_geom::PanelSummary],
        total_perimeter_mm: f64,
        total_area_mm2: f64,
        parts: &'a [crate::box_geom::PartDto],
    }

    fn run_generate(override_json: &str) -> Result<String, String> {
        let (params, defaults_applied) = load_params_with_overrides(override_json)?;
        let generated = generate_box_parts(&params)?;

        let params_json = serde_json::to_string(&params)
            .map_err(|e| format!("internal: serializing params failed: {e}"))?;
        host_config::set_plugin_setting("plugin.box_maker.last_params", &params_json)
            .map_err(fmt_plugin_error)?;

        let tech = host_shop::lookup_technology(&params.material, params.thickness_mm)
            .map_err(fmt_plugin_error)?;
        let _doc_snapshot = host_document::get_document_json().map_err(fmt_plugin_error)?;

        let parts_json = serde_json::to_string(&generated.parts)
            .map_err(|e| format!("internal: serializing parts failed: {e}"))?;
        host_document::apply_parts_json("box_maker: 6 finger-joint panels", &parts_json)
            .map_err(fmt_plugin_error)?;

        let orders_submitted = if params.submit_orders {
            let rows = build_order_rows(&params, &generated);
            host_shop::submit_orders(&rows).map_err(fmt_plugin_error)?
        } else {
            0
        };

        let status = host_machine::get_status();
        let _ = host_ui::set_progress(
            WORKSPACE_ID,
            Some(&UiProgressBanner {
                message: format!(
                    "Generated {} box panels ({:.1}x{:.1}x{:.1} mm)",
                    generated.parts.len(),
                    params.width_mm,
                    params.depth_mm,
                    params.height_mm
                ),
                fraction: Some(1.0),
                cancellable: false,
            }),
        );
        let _ = host_ui::notify(&UiNotification {
            level: UiNotificationLevel::Info,
            message: format!(
                "Box Maker generated {} panels and submitted {} order rows",
                generated.parts.len(),
                orders_submitted
            ),
        });

        let response = GenerateResponse {
            plugin_id: PLUGIN_ID,
            panel_count: generated.parts.len(),
            orders_submitted,
            defaults_applied,
            technology: tech,
            machine_state: status.state,
            machine_job_active: status.job_active,
            params: &params,
            summaries: &generated.summaries,
            total_perimeter_mm: generated.total_perimeter_mm,
            total_area_mm2: generated.total_area_mm2,
            parts: &generated.parts,
        };
        serde_json::to_string(&response)
            .map_err(|e| format!("internal: serializing response failed: {e}"))
    }

    fn run_diagnostics(args_json: &str) -> Result<String, String> {
        let val: serde_json::Value = if args_json.trim().is_empty() {
            serde_json::json!({})
        } else {
            serde_json::from_str(args_json)
                .map_err(|e| format!("invalid-input: diagnostics JSON: {e}"))?
        };
        let status = host_machine::get_status();
        let mut out = serde_json::Map::new();
        out.insert("machine_state".to_string(), serde_json::json!(status.state));
        out.insert(
            "job_active".to_string(),
            serde_json::json!(status.job_active),
        );

        if val
            .get("probe_machine")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            let res = host_machine::request_privileged_action("arm", "{}");
            out.insert(
                "machine_privileged".to_string(),
                match res {
                    Ok(v) => serde_json::json!({ "ok": v }),
                    Err(e) => serde_json::json!({ "err": fmt_plugin_error(e) }),
                },
            );
        }
        if val
            .get("probe_secrets")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            let res = host_secrets::get_secret("api_key");
            out.insert(
                "secrets_read".to_string(),
                match res {
                    Ok(v) => serde_json::json!({ "ok": v }),
                    Err(e) => serde_json::json!({ "err": fmt_plugin_error(e) }),
                },
            );
        }
        if val
            .get("probe_config_escape")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            let res = host_config::set_plugin_setting("plugins.authority", "true");
            out.insert(
                "config_escape".to_string(),
                match res {
                    Ok(()) => serde_json::json!({ "ok": true }),
                    Err(e) => serde_json::json!({ "err": fmt_plugin_error(e) }),
                },
            );
        }

        serde_json::to_string(&serde_json::Value::Object(out))
            .map_err(|e| format!("internal: serializing diagnostics failed: {e}"))
    }

    struct BoxMaker;

    impl Guest for BoxMaker {
        fn describe() -> PluginMetadata {
            PluginMetadata {
                id: PLUGIN_ID.to_string(),
                name: "Box Maker".to_string(),
                version: "0.1.0".to_string(),
                api_version: "3.0.0".to_string(),
                summary: "Parametric 6-panel finger-joint laser box generator".to_string(),
                commands: vec![
                    CommandMetadata {
                        id: CMD_GENERATE.to_string(),
                        label: "Generate Finger-Joint Box".to_string(),
                        min_mode: "operator".to_string(),
                        checkable: false,
                        workspace: Some(WORKSPACE_ID.to_string()),
                    },
                    CommandMetadata {
                        id: CMD_DIAGNOSTICS.to_string(),
                        label: "Box Maker Capability Diagnostics".to_string(),
                        min_mode: "operator".to_string(),
                        checkable: false,
                        workspace: Some(WORKSPACE_ID.to_string()),
                    },
                    CommandMetadata {
                        id: CMD_RESET.to_string(),
                        label: "Reset Box Maker Defaults".to_string(),
                        min_mode: "operator".to_string(),
                        checkable: false,
                        workspace: Some(WORKSPACE_ID.to_string()),
                    },
                ],
                workspaces: vec![WorkspaceMetadata {
                    id: WORKSPACE_ID.to_string(),
                    title: "Box Maker".to_string(),
                    icon: Some("icon.svg".to_string()),
                    order: 100,
                    min_mode: "operator".to_string(),
                    slot: Some("side".to_string()),
                    description: Some(
                        "Generate parametric 6-panel finger-joint laser-cut boxes".to_string(),
                    ),
                }],
            }
        }

        fn on_activate() -> Result<(), String> {
            let (params, _) = load_params_with_overrides("")?;
            let generated = generate_box_parts(&params)?;
            let status = host_machine::get_status();
            let panel = build_wit_panel(&params, &generated, &status.state, status.job_active);
            host_ui::render_panel(WORKSPACE_ID, &panel).map_err(fmt_plugin_error)?;
            host_ui::notify(&UiNotification {
                level: UiNotificationLevel::Info,
                message: "Box Maker v0.1.0 ready".to_string(),
            })
            .map_err(fmt_plugin_error)?;
            Ok(())
        }

        fn invoke_command(cmd_id: String, args_json: String) -> Result<String, String> {
            match cmd_id.as_str() {
                CMD_GENERATE => run_generate(&args_json),
                CMD_DIAGNOSTICS => run_diagnostics(&args_json),
                CMD_RESET => {
                    let defaults = BoxParams::default();
                    let json = serde_json::to_string(&defaults)
                        .map_err(|e| format!("internal: serializing defaults failed: {e}"))?;
                    host_config::set_plugin_setting("plugin.box_maker.last_params", &json)
                        .map_err(fmt_plugin_error)?;
                    let _ = host_ui::notify(&UiNotification {
                        level: UiNotificationLevel::Info,
                        message: "Box Maker defaults restored".to_string(),
                    });
                    Ok(json)
                }
                other => Err(format!("invalid-input: unknown command '{other}'")),
            }
        }

        fn render_workspace(workspace_id: String, state_json: String) -> Result<String, String> {
            let (params, _) = load_params_with_overrides(&state_json)?;
            let generated = generate_box_parts(&params)?;
            let status = host_machine::get_status();
            let wit_panel = build_wit_panel(&params, &generated, &status.state, status.job_active);
            host_ui::render_panel(&workspace_id, &wit_panel).map_err(fmt_plugin_error)?;
            let spec_json =
                build_panel_json_spec(&params, &generated, &status.state, status.job_active);
            serde_json::to_string(&spec_json)
                .map_err(|e| format!("internal: serializing panel spec failed: {e}"))
        }

        fn on_ui_event(workspace_id: String, event_json: String) -> Result<String, String> {
            let val: serde_json::Value = serde_json::from_str(&event_json)
                .map_err(|e| format!("invalid-input: invalid event JSON: {e}"))?;
            let action_id = val
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let values_str = val.get("values").map(|v| v.to_string()).unwrap_or_default();

            match action_id.as_str() {
                "generate" => run_generate(&values_str),
                "submit_orders" => {
                    let (params, _) = load_params_with_overrides(&values_str)?;
                    let generated = generate_box_parts(&params)?;
                    let rows = build_order_rows(&params, &generated);
                    let added = host_shop::submit_orders(&rows).map_err(fmt_plugin_error)?;
                    let _ = host_ui::notify(&UiNotification {
                        level: UiNotificationLevel::Info,
                        message: format!("Submitted {added} box panel order rows"),
                    });
                    Ok(serde_json::json!({
                        "action": "submit_orders",
                        "orders_submitted": added,
                    })
                    .to_string())
                }
                "reset" => {
                    let defaults = BoxParams::default();
                    let generated = generate_box_parts(&defaults)?;
                    let status = host_machine::get_status();
                    let defaults_json =
                        serde_json::to_string(&defaults).map_err(|e| format!("internal: {e}"))?;
                    host_config::set_plugin_setting("plugin.box_maker.last_params", &defaults_json)
                        .map_err(fmt_plugin_error)?;
                    let wit_panel =
                        build_wit_panel(&defaults, &generated, &status.state, status.job_active);
                    host_ui::render_panel(&workspace_id, &wit_panel).map_err(fmt_plugin_error)?;
                    Ok(serde_json::json!({
                        "action": "reset",
                        "params": defaults,
                    })
                    .to_string())
                }
                _ => {
                    // Field change or preview update event: re-render with merged values.
                    let (mut params, _) = load_params_with_overrides(&values_str)?;
                    if let (Some(field_id), Some(field_val)) =
                        (val.get("field").and_then(|v| v.as_str()), val.get("value"))
                    {
                        let mut patch = serde_json::Map::new();
                        patch.insert(field_id.to_string(), field_val.clone());
                        params.merge_json(&serde_json::Value::Object(patch).to_string())?;
                        params.validate()?;
                    }
                    let generated = generate_box_parts(&params)?;
                    let status = host_machine::get_status();
                    let wit_panel =
                        build_wit_panel(&params, &generated, &status.state, status.job_active);
                    host_ui::render_panel(&workspace_id, &wit_panel).map_err(fmt_plugin_error)?;
                    Ok(serde_json::json!({
                        "action": "refresh",
                        "panel_count": generated.parts.len(),
                        "params": params,
                    })
                    .to_string())
                }
            }
        }
    }

    export!(BoxMaker);
}

#[cfg(test)]
mod tests {
    use super::box_geom::*;

    #[test]
    fn generates_six_closed_orthogonal_finger_joint_panels() {
        let params = BoxParams::default();
        let generated = generate_box_parts(&params).unwrap();
        assert_eq!(generated.parts.len(), 6);
        assert_eq!(generated.summaries.len(), 6);
        for part in &generated.parts {
            assert_eq!(part.contours.len(), 1);
            let c = &part.contours[0];
            assert!(c.closed);
            assert!(c.segments.len() >= 12);
            for i in 0..c.segments.len() {
                let SegmentDto::Line(a) = c.segments[i];
                let SegmentDto::Line(b) = c.segments[(i + 1) % c.segments.len()];
                assert!(
                    (a.end.x - b.start.x).abs() < 1e-9 && (a.end.y - b.start.y).abs() < 1e-9,
                    "open contour gap in {}",
                    part.id
                );
                let dx = (a.end.x - a.start.x).abs();
                let dy = (a.end.y - a.start.y).abs();
                assert!(
                    dx < 1e-9 || dy < 1e-9,
                    "non-orthogonal segment in {}",
                    part.id
                );
                assert!(dx > 1e-9 || dy > 1e-9, "zero-length segment in {}", part.id);
            }
        }
        assert!(generated.total_area_mm2 > 0.0);
        assert!(generated.total_perimeter_mm > 0.0);
    }

    #[test]
    fn validates_params_and_merges_partial_json() {
        let mut p = BoxParams::default();
        p.merge_json(r#"{"width_mm": 150.0, "finger_count": 7}"#)
            .unwrap();
        assert_eq!(p.width_mm, 150.0);
        assert_eq!(p.depth_mm, 80.0);
        assert_eq!(p.finger_count, 7);
        p.validate().unwrap();

        let mut bad = BoxParams::default();
        bad.finger_count = 4;
        assert!(bad.validate().is_err());

        let mut tiny = BoxParams::default();
        tiny.width_mm = 10.0;
        tiny.thickness_mm = 3.0;
        assert!(tiny.validate().is_err());
    }

    #[test]
    fn panel_json_spec_has_form_fields_table_and_buttons() {
        let p = BoxParams::default();
        let g = generate_box_parts(&p).unwrap();
        let spec = build_panel_json_spec(&p, &g, "idle", false);
        assert_eq!(spec.title, "Box Maker");
        assert!(spec.elements.iter().any(|e| e.get("table").is_some()));
        assert!(spec.elements.iter().any(|e| e.get("form_field").is_some()));
        assert!(
            spec.elements
                .iter()
                .any(|e| e.get("action_button").is_some())
        );
    }
}
