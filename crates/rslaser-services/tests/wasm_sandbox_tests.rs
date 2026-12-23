//! Security & capability-isolation TDD tests for the `wasmtime 52.0` WIT plugin sandbox.

use rslaser_services::wasm_plugins::{
    DEFAULT_FUEL_LIMIT, Permissions, PluginError, PluginHostPolicy, WasmHostState, WasmSandbox,
    host_matches, is_reserved_command_id, parse_manifest, valid_host_pattern, validate_manifest,
    verify_rsplugin_zip,
};
use serde_json::json;
use tempfile::tempdir;

#[test]
fn manifest_parser_validates_host_patterns_and_reserved_commands() {
    let toml_text = r#"
[plugin]
id = "shop_erp"
name = "Shop ERP"
version = "1.0.0"
entry = "shop_erp.wasm"
api = "3"
rslaser = ">=0.1"
summary = "Syncs work orders over HTTPS"

[permissions]
network = ["erp.example.com", "*.cdn.example.com"]
orders = true
secrets = false
document = false
machine = false
"#;
    let manifest = parse_manifest(toml_text).unwrap();
    validate_manifest(&manifest).unwrap();
    assert_eq!(manifest.id, "shop_erp");
    assert!(manifest.permissions.orders);
    assert!(!manifest.permissions.machine);

    assert!(valid_host_pattern("erp.example.com"));
    assert!(valid_host_pattern("*.cdn.example.com"));
    assert!(!valid_host_pattern("https://erp.example.com"));
    assert!(host_matches("assets.cdn.example.com", "*.cdn.example.com"));
    assert!(!host_matches("cdn.example.com", "*.cdn.example.com"));

    assert!(is_reserved_command_id("run.start"));
    assert!(is_reserved_command_id("shell.quit"));
    assert!(is_reserved_command_id("workspace.run"));
    assert!(!is_reserved_command_id("erp.sync"));
}

#[test]
fn config_writes_confined_strictly_to_plugin_id_prefix() {
    let mut state = WasmHostState::new(PluginHostPolicy {
        plugin_id: "acme".into(),
        ..Default::default()
    });
    state
        .set_plugin_setting("plugin.acme.endpoint", r#""https://acme.example.com""#)
        .unwrap();
    assert_eq!(
        state.config_values.get("plugin.acme.endpoint"),
        Some(&json!("https://acme.example.com"))
    );

    for forbidden in [
        "safety.require_homed",
        "plugins.authority",
        "plugins.allowlist",
        "plugin.other.key",
    ] {
        let err = state.set_plugin_setting(forbidden, "true").unwrap_err();
        assert!(
            matches!(err, PluginError::PermissionDenied(_)),
            "expected deny for {forbidden}"
        );
    }
    assert!(
        state
            .audit_log
            .iter()
            .any(|e| !e.allowed && e.interface == "host-config")
    );
}

#[test]
fn secrets_and_http_enforce_capabilities_https_and_host_allowlist() {
    let mut denied = WasmHostState::new(PluginHostPolicy {
        plugin_id: "viewer".into(),
        permissions: Permissions::default(),
        ..Default::default()
    });
    assert!(matches!(
        denied.get_secret("api_key"),
        Err(PluginError::PermissionDenied(_))
    ));
    assert!(matches!(
        denied.set_secret("api_key", "xyz"),
        Err(PluginError::PermissionDenied(_))
    ));
    assert!(matches!(
        denied.check_http_url("https://api.example.com/v1"),
        Err(PluginError::PermissionDenied(_) | PluginError::NetworkBlocked(_))
    ));

    let mut allowed = WasmHostState::new(PluginHostPolicy {
        plugin_id: "sync".into(),
        permissions: Permissions {
            network: vec!["api.example.com".into()],
            secrets: true,
            ..Default::default()
        },
        granted_hosts: vec!["api.example.com".into()],
        ..Default::default()
    });
    allowed.set_secret("api_key", "s3cr3t").unwrap();
    assert_eq!(
        allowed.get_secret("api_key").unwrap().as_deref(),
        Some("s3cr3t")
    );
    allowed
        .check_http_url("https://api.example.com/v1/orders")
        .unwrap();
    // Plain HTTP rejected for non-loopback.
    assert!(matches!(
        allowed.check_http_url("http://api.example.com/v1/orders"),
        Err(PluginError::NetworkBlocked(_))
    ));
    // URL embedded credentials forbidden.
    assert!(matches!(
        allowed.check_http_url("https://user:pass@api.example.com/"),
        Err(PluginError::NetworkBlocked(_))
    ));
    // Unlisted host blocked.
    assert!(matches!(
        allowed.check_http_url("https://evil.example.org/steal"),
        Err(PluginError::NetworkBlocked(_))
    ));
}

#[test]
fn document_mutations_require_permission_and_reject_when_job_active() {
    let mut state = WasmHostState::new(PluginHostPolicy {
        plugin_id: "cad".into(),
        permissions: Permissions {
            document: true,
            ..Default::default()
        },
        job_active: true,
        ..Default::default()
    });
    assert!(matches!(
        state.apply_parts_json("update", "[]"),
        Err(PluginError::JobActiveLocked(_))
    ));

    state.policy.job_active = false;
    state.apply_parts_json("update", "[]").unwrap();

    state.policy.permissions.document = false;
    assert!(matches!(
        state.apply_parts_json("update", "[]"),
        Err(PluginError::PermissionDenied(_))
    ));
}

#[test]
fn privileged_machine_action_requires_both_manifest_and_service_authority() {
    let mut only_manifest = WasmHostState::new(PluginHostPolicy {
        plugin_id: "ctrl".into(),
        permissions: Permissions {
            machine: true,
            ..Default::default()
        },
        service_machine_authority: false,
        ..Default::default()
    });
    assert!(matches!(
        only_manifest.request_privileged_action("arm", "{}"),
        Err(PluginError::PermissionDenied(_))
    ));

    let mut only_authority = WasmHostState::new(PluginHostPolicy {
        plugin_id: "ctrl".into(),
        permissions: Permissions {
            machine: false,
            ..Default::default()
        },
        service_machine_authority: true,
        ..Default::default()
    });
    assert!(matches!(
        only_authority.request_privileged_action("arm", "{}"),
        Err(PluginError::PermissionDenied(_))
    ));

    let mut both = WasmHostState::new(PluginHostPolicy {
        plugin_id: "ctrl".into(),
        permissions: Permissions {
            machine: true,
            ..Default::default()
        },
        service_machine_authority: true,
        ..Default::default()
    });
    assert!(both.request_privileged_action("arm", "{}").is_ok());
}

#[test]
fn wasmtime_fuel_limit_traps_infinite_loop() {
    let sandbox = WasmSandbox::new(50_000.min(DEFAULT_FUEL_LIMIT)).unwrap();
    let infinite_wat = r#"
        (module
            (func (export "spin")
                (loop $l
                    br $l
                )
            )
        )
    "#;
    let err = sandbox.run_wat_with_fuel(infinite_wat, "spin").unwrap_err();
    assert!(matches!(err, PluginError::FuelExhausted));
}

#[test]
fn rsplugin_zip_rejects_missing_or_tampered_archive() {
    let dir = tempdir().unwrap();
    let bad = dir.path().join("bad.rsplugin");
    std::fs::write(&bad, b"not a zip archive").unwrap();
    assert!(verify_rsplugin_zip(&bad, &[]).is_err());
}
