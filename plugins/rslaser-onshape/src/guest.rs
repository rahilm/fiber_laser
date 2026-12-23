//! Zero-WASI WebAssembly Component guest runtime implementing `world rslaser-plugin`
//! (`wit/rslaser-plugin.wit`), forwarding all capability-gated I/O to host imports.

use crate::auth::{KeyValueConfig, KeyValueSecrets};
use crate::client::{HttpTransport, RawHttpResponse};
use crate::controller::{
    CMD_IMPORT, CMD_SIGN_OUT, DocumentHost, HostContext, NotifyHost, OnshapePluginController,
    PLUGIN_ID, WORKSPACE_ID,
};
use std::sync::Mutex;

wit_bindgen::generate!({
    path: "wit/rslaser-plugin.wit",
    world: "rslaser-plugin",
});

use rslaser::plugin::host_config;
use rslaser::plugin::host_document;
use rslaser::plugin::host_http;
use rslaser::plugin::host_secrets;
use rslaser::plugin::host_ui;
use rslaser::plugin::types::{
    CommandMetadata, PluginError, UiNotification, UiNotificationLevel, WorkspaceMetadata,
};

fn fmt_err(e: PluginError) -> String {
    match e {
        PluginError::PermissionDenied(m) => format!("permission-denied: {m}"),
        PluginError::JobActiveLocked(m) => format!("job-active-locked: {m}"),
        PluginError::InvalidInput(m) => format!("invalid-input: {m}"),
        PluginError::NetworkBlocked(m) => format!("network-blocked: {m}"),
        PluginError::RateLimited(m) => format!("rate-limited: {m}"),
        PluginError::Internal(m) => format!("internal: {m}"),
    }
}

struct WitHttp;
impl HttpTransport for WitHttp {
    fn request(
        &self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: Option<&[u8]>,
    ) -> Result<RawHttpResponse, String> {
        let hdrs: Vec<(String, String)> = headers.to_vec();
        let resp = host_http::request(method, url, &hdrs, body).map_err(fmt_err)?;
        Ok(RawHttpResponse {
            status: resp.status,
            headers: resp.headers,
            body: resp.body,
        })
    }
}

struct WitSecrets;
impl KeyValueSecrets for WitSecrets {
    fn get_secret(&self, name: &str) -> Result<Option<String>, String> {
        host_secrets::get_secret(name).map_err(fmt_err)
    }

    fn set_secret(&self, name: &str, value: &str) -> Result<(), String> {
        host_secrets::set_secret(name, value).map_err(fmt_err)
    }
}

struct WitConfig;
impl KeyValueConfig for WitConfig {
    fn get_setting(&self, key: &str) -> Result<Option<String>, String> {
        match host_config::get_setting(key) {
            Ok(v) => Ok(Some(v)),
            Err(e) => Err(fmt_err(e)),
        }
    }

    fn set_plugin_setting(&self, key: &str, json_val: &str) -> Result<(), String> {
        host_config::set_plugin_setting(key, json_val).map_err(fmt_err)
    }
}

struct WitDocument;
impl DocumentHost for WitDocument {
    fn apply_parts_json(&self, label: &str, parts_json: &str) -> Result<(), String> {
        host_document::apply_parts_json(label, parts_json).map_err(fmt_err)
    }
}

struct WitNotify;
impl NotifyHost for WitNotify {
    fn notify(&self, level: &str, message: &str) {
        let lvl = match level {
            "warning" | "warn" => UiNotificationLevel::Warning,
            "error" | "err" => UiNotificationLevel::Err,
            _ => UiNotificationLevel::Info,
        };
        let _ = host_ui::notify(&UiNotification {
            level: lvl,
            message: message.to_string(),
        });
    }
}

static CONTROLLER: Mutex<Option<OnshapePluginController>> = Mutex::new(None);

fn with_controller<R>(f: impl FnOnce(&mut OnshapePluginController, &HostContext<'_>) -> R) -> R {
    let http = WitHttp;
    let secrets = WitSecrets;
    let config = WitConfig;
    let document = WitDocument;
    let notify = WitNotify;
    let host = HostContext {
        http: &http,
        secrets: &secrets,
        config: &config,
        document: &document,
        notify: &notify,
        // Loopback HTTP remains capability-gated by the Wasm host (`granted_hosts`).
        allow_localhost: true,
    };
    let mut guard = CONTROLLER.lock().unwrap_or_else(|e| e.into_inner());
    let ctrl = guard.get_or_insert_with(OnshapePluginController::new);
    f(ctrl, &host)
}

struct OnshapeGuest;

impl Guest for OnshapeGuest {
    fn describe() -> PluginMetadata {
        PluginMetadata {
            id: PLUGIN_ID.to_string(),
            name: "Onshape CAD Importer".to_string(),
            version: "0.1.0".to_string(),
            api_version: "3.0.0".to_string(),
            summary: "One-time Onshape login, CAD file browser with 2D preview, and clean largest-face DXF import for Nesting".to_string(),
            commands: vec![
                CommandMetadata {
                    id: CMD_IMPORT.to_string(),
                    label: "Import from Onshape...".to_string(),
                    min_mode: "engineer".to_string(),
                    checkable: false,
                    workspace: Some("nest".to_string()),
                },
                CommandMetadata {
                    id: CMD_SIGN_OUT.to_string(),
                    label: "Sign Out of Onshape".to_string(),
                    min_mode: "engineer".to_string(),
                    checkable: false,
                    workspace: Some("nest".to_string()),
                },
            ],
            workspaces: vec![WorkspaceMetadata {
                id: WORKSPACE_ID.to_string(),
                title: "Import from Onshape...".to_string(),
                icon: Some("icon.svg".to_string()),
                order: 40,
                min_mode: "engineer".to_string(),
                slot: Some("nest.import".to_string()),
                description: Some(
                    "Browse Onshape CAD documents and import clean largest-face cut profiles into Nesting"
                        .to_string(),
                ),
            }],
        }
    }

    fn on_activate() -> Result<(), String> {
        Ok(())
    }

    fn invoke_command(cmd_id: String, args_json: String) -> Result<String, String> {
        match cmd_id.as_str() {
            CMD_IMPORT => Ok(with_controller(|ctrl, host| {
                ctrl.render_workspace(host, &args_json)
            })),
            CMD_SIGN_OUT => Ok(with_controller(|ctrl, host| {
                ctrl.sign_out(host);
                ctrl.build_panel_json(false).to_string()
            })),
            other => Err(format!("invalid-input: unknown command '{other}'")),
        }
    }

    fn render_workspace(_workspace_id: String, state_json: String) -> Result<String, String> {
        Ok(with_controller(|ctrl, host| {
            ctrl.render_workspace(host, &state_json)
        }))
    }

    fn on_ui_event(_workspace_id: String, event_json: String) -> Result<String, String> {
        with_controller(|ctrl, host| ctrl.on_ui_event(host, &event_json))
    }
}

export!(OnshapeGuest);
