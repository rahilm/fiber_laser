//! End-to-end integration test loading the real compiled zero-WASI Rust
//! WebAssembly Component `.rsplugin` bundle (`rslaser-box-maker-0.1.0.rsplugin`)
//! into `rslaser-services`'s `wasmtime 52.0` sandbox.

use ed25519_dalek::{SigningKey, VerifyingKey};
use rslaser_services::wasm_plugins::{
    DEFAULT_FUEL_LIMIT, PluginError, PluginHostPolicy, WasmHostState, WasmSandbox,
    verify_rsplugin_zip, wit,
};
use serde_json::Value;
use std::io::{Read, Write};
use std::path::PathBuf;
use tempfile::tempdir;
use wasmtime::Store;
use wasmtime::component::{Component, HasSelf, Linker};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("workspace root")
}

fn fixture_rsplugin_path() -> PathBuf {
    repo_root().join("test-fixtures/files/rslaser-box-maker-0.1.0.rsplugin")
}

fn fixture_pubkey_path() -> PathBuf {
    repo_root().join("sdk/dist/rslaser-box-maker.pub")
}

fn decode_hex_32(text: &str) -> [u8; 32] {
    let s = text.trim();
    assert_eq!(s.len(), 64, "expected 64-char hex Ed25519 public key");
    let mut out = [0u8; 32];
    for (i, chunk) in s.as_bytes().chunks_exact(2).enumerate() {
        let hi = (chunk[0] as char).to_digit(16).expect("hex digit") as u8;
        let lo = (chunk[1] as char).to_digit(16).expect("hex digit") as u8;
        out[i] = (hi << 4) | lo;
    }
    out
}

fn load_fixture_pubkey() -> VerifyingKey {
    let text = std::fs::read_to_string(fixture_pubkey_path()).expect("read fixture pubkey");
    VerifyingKey::from_bytes(&decode_hex_32(&text)).expect("valid Ed25519 verifying key")
}

fn extract_entry_bytes(zip_path: &std::path::Path, entry_name: &str) -> Vec<u8> {
    let file = std::fs::File::open(zip_path).expect("open rsplugin");
    let mut archive = ZipArchive::new(file).expect("read zip");
    let mut entry = archive.by_name(entry_name).expect("find wasm entry");
    let mut buf = Vec::new();
    entry.read_to_end(&mut buf).expect("read wasm entry");
    buf
}

fn instantiate_live(
    sandbox: &WasmSandbox,
    component_bytes: &[u8],
    host_state: WasmHostState,
) -> (Store<WasmHostState>, wit::RslaserPlugin) {
    let component = Component::new(sandbox.engine(), component_bytes)
        .unwrap_or_else(|e| panic!("Component::new failed: {e:#}"));
    let mut linker = Linker::<WasmHostState>::new(sandbox.engine());
    wit::RslaserPlugin::add_to_linker::<_, HasSelf<_>>(&mut linker, |state| state)
        .expect("add WIT host interfaces to linker");
    let mut store = Store::new(sandbox.engine(), host_state);
    store
        .set_fuel(sandbox.fuel_limit())
        .expect("set fuel budget");
    let bindings = wit::RslaserPlugin::instantiate(&mut store, &component, &linker)
        .unwrap_or_else(|e| panic!("RslaserPlugin::instantiate failed: {e:#}"));
    (store, bindings)
}

#[test]
fn template_wit_matches_host_wit_byte_for_byte() {
    let host_wit = std::fs::read(repo_root().join("wit/rslaser-plugin.wit")).unwrap();
    let sdk_wit =
        std::fs::read(repo_root().join("sdk/rslaser-plugin-template/wit/rslaser-plugin.wit"))
            .unwrap();
    assert_eq!(
        host_wit, sdk_wit,
        "SDK copy of rslaser-plugin.wit drifted from host WIT"
    );
}

#[test]
fn verifies_signed_rsplugin_and_rejects_tampered_or_wrong_key() {
    let pkg = fixture_rsplugin_path();
    let vk = load_fixture_pubkey();

    let verified = verify_rsplugin_zip(&pkg, &[vk]).expect("verify signed rsplugin");
    assert!(verified.signature_verified);
    assert_eq!(verified.manifest.id, "box_maker");
    assert_eq!(verified.manifest.entry, "box_maker.wasm");
    assert_eq!(verified.manifest.api, "3");
    assert!(verified.manifest.permissions.document);
    assert!(verified.manifest.permissions.orders);
    assert!(!verified.manifest.permissions.machine);
    assert!(!verified.manifest.permissions.secrets);
    assert!(verified.manifest.permissions.network.is_empty());

    // Wrong verifying key must fail.
    let wrong_vk = SigningKey::from_bytes(&[0xABu8; 32]).verifying_key();
    assert!(matches!(
        verify_rsplugin_zip(&pkg, &[wrong_vk]),
        Err(PluginError::Signature(_))
    ));

    // Tampering with box_maker.wasm inside a copy must fail verification.
    let dir = tempdir().unwrap();
    let tampered = dir.path().join("tampered.rsplugin");
    {
        let src_file = std::fs::File::open(&pkg).unwrap();
        let mut src = ZipArchive::new(src_file).unwrap();
        let dst_file = std::fs::File::create(&tampered).unwrap();
        let mut dst = ZipWriter::new(dst_file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for i in 0..src.len() {
            let mut e = src.by_index(i).unwrap();
            let name = e.name().unwrap().to_string();
            let mut data = Vec::new();
            e.read_to_end(&mut data).unwrap();
            if name == "box_maker.wasm" {
                let last = data.len() - 1;
                data[last] ^= 0xFF;
            }
            dst.start_file(&name, opts).unwrap();
            dst.write_all(&data).unwrap();
        }
        dst.finish().unwrap();
    }
    assert!(verify_rsplugin_zip(&tampered, &[vk]).is_err());
}

#[test]
fn real_compiled_guest_executes_full_lifecycle_and_enforces_sandbox_policies() {
    let pkg = fixture_rsplugin_path();
    let vk = load_fixture_pubkey();
    let verified = verify_rsplugin_zip(&pkg, &[vk]).expect("verify signed bundle");
    let wasm_bytes = extract_entry_bytes(&pkg, &verified.manifest.entry);

    let sandbox = WasmSandbox::new(DEFAULT_FUEL_LIMIT).expect("create WasmSandbox");

    // 1. Validate via `WasmSandbox::instantiate_component`.
    let initial_meta = sandbox
        .instantiate_component(
            &wasm_bytes,
            WasmHostState::new(PluginHostPolicy {
                plugin_id: verified.manifest.id.clone(),
                permissions: verified.manifest.permissions.clone(),
                ..Default::default()
            }),
        )
        .expect("WasmSandbox::instantiate_component");
    assert_eq!(initial_meta.id, "box_maker");
    assert_eq!(initial_meta.name, "Box Maker");
    assert_eq!(initial_meta.version, "0.1.0");
    assert_eq!(initial_meta.api_version, "3.0.0");
    assert!(
        initial_meta
            .commands
            .iter()
            .any(|c| c.id == "plugin.box_maker.generate")
    );
    assert!(
        initial_meta
            .workspaces
            .iter()
            .any(|w| w.id == "ws_box_maker")
    );

    // 2. Drive full interactive lifecycle with pre-seeded `host-config` defaults.
    let mut host_state = WasmHostState::new(PluginHostPolicy {
        plugin_id: verified.manifest.id.clone(),
        permissions: verified.manifest.permissions.clone(),
        job_active: false,
        service_machine_authority: false,
        ..Default::default()
    });
    host_state.config_values.insert(
        "plugin.box_maker.defaults".to_string(),
        serde_json::json!({
            "width_mm": 150.0,
            "depth_mm": 90.0,
            "height_mm": 70.0,
            "thickness_mm": 3.0,
            "finger_count": 7,
            "kerf_mm": 0.12,
            "material": "Acrylic",
            "order_reference": "PO-BOX-42",
            "quantity": 4
        }),
    );

    let (mut store, bindings) = instantiate_live(&sandbox, &wasm_bytes, host_state);

    // on-activate
    store.set_fuel(sandbox.fuel_limit()).unwrap();
    bindings
        .call_on_activate(&mut store)
        .expect("trap-free on-activate")
        .expect("on-activate ok");
    let activate_fuel = sandbox.fuel_limit() - store.get_fuel().unwrap();
    assert!(store.data().rendered_panels.contains_key("ws_box_maker"));
    assert!(
        store
            .data()
            .notifications
            .iter()
            .any(|m| m.contains("Box Maker"))
    );

    // render-workspace with override width
    store.set_fuel(sandbox.fuel_limit()).unwrap();
    let panel_json = bindings
        .call_render_workspace(&mut store, "ws_box_maker", r#"{"width_mm": 180.0}"#)
        .expect("trap-free render-workspace")
        .expect("render-workspace ok");
    let render_fuel = sandbox.fuel_limit() - store.get_fuel().unwrap();
    let panel: Value = serde_json::from_str(&panel_json).expect("valid panel JSON");
    assert_eq!(panel["title"], "Box Maker");
    let elements = panel["elements"].as_array().expect("elements array");
    let table = elements
        .iter()
        .find_map(|e| e.get("table"))
        .expect("parts_preview table");
    assert_eq!(table["id"], "parts_preview");
    assert_eq!(table["total_rows"], 6);
    assert_eq!(table["rows"].as_array().unwrap().len(), 6);
    let width_field = elements
        .iter()
        .filter_map(|e| e.get("form_field"))
        .find(|f| f["id"] == "width_mm")
        .expect("width_mm form field");
    assert_eq!(width_field["value"], "180.0");

    // on-ui-event: field change refresh
    store.set_fuel(sandbox.fuel_limit()).unwrap();
    let refresh_json = bindings
        .call_on_ui_event(
            &mut store,
            "ws_box_maker",
            r#"{"type":"change","field":"finger_count","value":5}"#,
        )
        .expect("trap-free on-ui-event change")
        .expect("on-ui-event change ok");
    let refresh: Value = serde_json::from_str(&refresh_json).unwrap();
    assert_eq!(refresh["action"], "refresh");
    assert_eq!(refresh["panel_count"], 6);

    // invoke-command("plugin.box_maker.generate") reads host-config, writes last_params,
    // emits 6 closed finger-joint panels to host-document, and submits 6 order rows to host-shop.
    store.set_fuel(sandbox.fuel_limit()).unwrap();
    let gen_json = bindings
        .call_invoke_command(
            &mut store,
            "plugin.box_maker.generate",
            r#"{"kerf_mm": 0.1}"#,
        )
        .expect("trap-free invoke-command")
        .expect("generate ok");
    let generate_fuel = sandbox.fuel_limit() - store.get_fuel().unwrap();
    let generated: Value = serde_json::from_str(&gen_json).expect("valid generate JSON");
    assert_eq!(generated["panel_count"], 6);
    assert_eq!(generated["orders_submitted"], 6);
    assert_eq!(generated["defaults_applied"], true);
    assert_eq!(generated["params"]["width_mm"], 150.0);
    assert_eq!(generated["params"]["material"], "Acrylic");
    assert_eq!(generated["params"]["finger_count"], 7);
    assert_eq!(generated["params"]["kerf_mm"], 0.1);
    assert_eq!(generated["params"]["order_reference"], "PO-BOX-42");
    assert_eq!(generated["params"]["quantity"], 4);

    let parts = generated["parts"].as_array().expect("6 parts");
    assert_eq!(parts.len(), 6);
    for part in parts {
        let contour = &part["contours"][0];
        assert_eq!(contour["closed"], true);
        let segs = contour["segments"].as_array().unwrap();
        assert!(segs.len() >= 12);
        for i in 0..segs.len() {
            let a = &segs[i]["line"]["end"];
            let b = &segs[(i + 1) % segs.len()]["line"]["start"];
            assert!(
                (a["x"].as_f64().unwrap() - b["x"].as_f64().unwrap()).abs() < 1e-9
                    && (a["y"].as_f64().unwrap() - b["y"].as_f64().unwrap()).abs() < 1e-9,
                "contour not closed for {}",
                part["id"]
            );
        }
    }

    assert_eq!(
        store
            .data()
            .config_values
            .get("plugin.box_maker.last_params")
            .and_then(|v| v.get("width_mm"))
            .and_then(Value::as_f64),
        Some(150.0)
    );

    // on-ui-event: generate button click
    store.set_fuel(sandbox.fuel_limit()).unwrap();
    let btn_json = bindings
        .call_on_ui_event(
            &mut store,
            "ws_box_maker",
            r#"{"type":"button","id":"generate","values":{"width_mm":100.0,"depth_mm":60.0,"height_mm":50.0,"finger_count":5,"submit_orders":true}}"#,
        )
        .expect("trap-free button generate")
        .expect("button generate ok");
    let btn: Value = serde_json::from_str(&btn_json).unwrap();
    assert_eq!(btn["panel_count"], 6);
    assert_eq!(btn["orders_submitted"], 6);

    // Security probe: ungranted host-machine, host-secrets, and config namespace escape
    // MUST return permission-denied across the real guest->host boundary.
    store.set_fuel(sandbox.fuel_limit()).unwrap();
    let diag_json = bindings
        .call_invoke_command(
            &mut store,
            "plugin.box_maker.diagnostics",
            r#"{"probe_machine":true,"probe_secrets":true,"probe_config_escape":true}"#,
        )
        .expect("trap-free diagnostics")
        .expect("diagnostics ok");
    let diag_fuel = sandbox.fuel_limit() - store.get_fuel().unwrap();
    println!(
        "fuel per call: activate={activate_fuel}, render={render_fuel}, generate={generate_fuel}, diagnostics={diag_fuel}"
    );
    let diag: Value = serde_json::from_str(&diag_json).unwrap();
    assert!(
        diag["machine_privileged"]["err"]
            .as_str()
            .unwrap()
            .starts_with("permission-denied:"),
        "expected machine permission-denied: {diag}"
    );
    assert!(
        diag["secrets_read"]["err"]
            .as_str()
            .unwrap()
            .starts_with("permission-denied:"),
        "expected secrets permission-denied: {diag}"
    );
    assert!(
        diag["config_escape"]["err"]
            .as_str()
            .unwrap()
            .starts_with("permission-denied:"),
        "expected config permission-denied: {diag}"
    );

    let audit = &store.data().audit_log;
    assert!(
        audit
            .iter()
            .any(|e| e.allowed && e.interface == "host-config" && e.action == "get-setting")
    );
    assert!(
        audit
            .iter()
            .any(|e| e.allowed && e.interface == "host-config" && e.action == "set-plugin-setting")
    );
    assert!(
        audit
            .iter()
            .any(|e| e.allowed && e.interface == "host-document" && e.action == "apply-parts-json")
    );
    assert!(
        audit
            .iter()
            .any(|e| e.allowed && e.interface == "host-shop" && e.action == "submit-orders")
    );
    assert!(
        audit
            .iter()
            .any(|e| !e.allowed && e.interface == "host-machine")
    );
    assert!(
        audit
            .iter()
            .any(|e| !e.allowed && e.interface == "host-secrets")
    );
    assert!(
        audit
            .iter()
            .any(|e| !e.allowed && e.interface == "host-config")
    );

    // 3. Job-active lock check: real guest receives `job-active-locked` from host-document.
    let (mut locked_store, locked_bindings) = instantiate_live(
        &sandbox,
        &wasm_bytes,
        WasmHostState::new(PluginHostPolicy {
            plugin_id: verified.manifest.id.clone(),
            permissions: verified.manifest.permissions.clone(),
            job_active: true,
            ..Default::default()
        }),
    );
    let locked_panel_json = locked_bindings
        .call_render_workspace(&mut locked_store, "ws_box_maker", "{}")
        .expect("trap-free locked render")
        .expect("locked render ok");
    let locked_panel: Value = serde_json::from_str(&locked_panel_json).unwrap();
    let gen_btn = locked_panel["elements"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e.get("action_button"))
        .find(|b| b["id"] == "generate")
        .expect("generate button");
    assert_eq!(gen_btn["enabled"], false);

    let locked_err = locked_bindings
        .call_invoke_command(&mut locked_store, "plugin.box_maker.generate", "{}")
        .expect("trap-free locked generate")
        .expect_err("expected job-active-locked error");
    assert!(
        locked_err.starts_with("job-active-locked:"),
        "expected job-active-locked prefix, got: {locked_err}"
    );
    assert!(
        locked_store.data().audit_log.iter().any(|e| !e.allowed
            && e.interface == "host-document"
            && e.action == "apply-parts-json")
    );

    // 4. Tiny fuel budget traps cleanly with `PluginError::FuelExhausted`.
    let tiny_sandbox = WasmSandbox::new(100).expect("tiny fuel sandbox");
    let fuel_err = tiny_sandbox
        .instantiate_component(
            &wasm_bytes,
            WasmHostState::new(PluginHostPolicy {
                plugin_id: verified.manifest.id,
                permissions: verified.manifest.permissions,
                ..Default::default()
            }),
        )
        .unwrap_err();
    assert!(
        matches!(fuel_err, PluginError::FuelExhausted),
        "expected FuelExhausted, got: {fuel_err:?}"
    );
}
