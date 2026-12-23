//! Red-phase regression tests for Onshape HTTP 204/empty-body handling,
//! 401 saved-credential re-hydration loops, and flexible `base_url` normalization.

use onshape::{
    DocumentHost, HOST_NOW_UNIX_SECS_KEY, HostContext, HttpTransport, KeyValueConfig,
    KeyValueSecrets, NotifyHost, OnshapeAuthMode, OnshapeClient, OnshapeClientError,
    OnshapeCredentials, OnshapePluginController, RawHttpResponse, validate_and_normalize_base_url,
};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};

struct Session204Transport {
    reject_documents: AtomicBool,
}

impl Session204Transport {
    fn new(reject_documents: bool) -> Self {
        Self {
            reject_documents: AtomicBool::new(reject_documents),
        }
    }
}

impl HttpTransport for Session204Transport {
    fn request(
        &self,
        _method: &str,
        url: &str,
        _headers: &[(String, String)],
        _body: Option<&[u8]>,
    ) -> Result<RawHttpResponse, String> {
        if url.contains("/users/sessioninfo") {
            return Ok(RawHttpResponse {
                status: 204,
                headers: vec![],
                body: vec![],
            });
        }
        if url.contains("/documents") {
            if self.reject_documents.load(Ordering::SeqCst) {
                return Ok(RawHttpResponse {
                    status: 401,
                    headers: vec![("Content-Type".into(), "application/json".into())],
                    body: br#"{"message":"Invalid API credentials"}"#.to_vec(),
                });
            }
            return Ok(RawHttpResponse {
                status: 200,
                headers: vec![("Content-Type".into(), "application/json".into())],
                body: br#"{"items":[],"next":null,"href":""}"#.to_vec(),
            });
        }
        Err(format!("unexpected URL in mock transport: {url}"))
    }
}

struct MemSecrets(RefCell<BTreeMap<String, String>>);

impl MemSecrets {
    fn new() -> Self {
        Self(RefCell::new(BTreeMap::new()))
    }
}

impl KeyValueSecrets for MemSecrets {
    fn get_secret(&self, name: &str) -> Result<Option<String>, String> {
        Ok(self.0.borrow().get(name).cloned())
    }

    fn set_secret(&self, name: &str, value: &str) -> Result<(), String> {
        self.0
            .borrow_mut()
            .insert(name.to_string(), value.to_string());
        Ok(())
    }
}

struct MemConfig(RefCell<BTreeMap<String, String>>);

impl MemConfig {
    fn new(now_unix_secs: u64) -> Self {
        let mut map = BTreeMap::new();
        map.insert(
            HOST_NOW_UNIX_SECS_KEY.to_string(),
            now_unix_secs.to_string(),
        );
        Self(RefCell::new(map))
    }
}

impl KeyValueConfig for MemConfig {
    fn get_setting(&self, key: &str) -> Result<Option<String>, String> {
        Ok(self.0.borrow().get(key).cloned())
    }

    fn set_plugin_setting(&self, key: &str, json_val: &str) -> Result<(), String> {
        self.0
            .borrow_mut()
            .insert(key.to_string(), json_val.to_string());
        Ok(())
    }
}

struct MemDocHost;

impl DocumentHost for MemDocHost {
    fn apply_parts_json(&self, _label: &str, _parts_json: &str) -> Result<(), String> {
        Ok(())
    }
}

struct MemNotify;

impl NotifyHost for MemNotify {
    fn notify(&self, _level: &str, _message: &str) {}
}

#[test]
fn verify_session_succeeds_when_sessioninfo_returns_204_empty_body_and_documents_returns_200() {
    let mut failures = Vec::new();
    let creds =
        OnshapeCredentials::new("AK_TEST", "SK_TEST").with_auth_mode(OnshapeAuthMode::HmacSha256);

    let ok_http = Session204Transport::new(false);
    let ok_client = OnshapeClient::new(creds.clone(), &ok_http, 1_766_444_700, false)
        .expect("construct client with valid default base URL");
    if let Err(err) = ok_client.verify_session() {
        failures.push(format!(
            "204 sessioninfo + 200 documents should succeed, got: {err}"
        ));
    }

    let auth_http = Session204Transport::new(true);
    let auth_client = OnshapeClient::new(creds, &auth_http, 1_766_444_700, false)
        .expect("construct client with valid default base URL");
    match auth_client.verify_session() {
        Err(OnshapeClientError::Auth { status: 401, .. }) => {}
        other => failures.push(format!(
            "204 sessioninfo + 401 documents should return Auth {{ status: 401 }}, got: {other:?}"
        )),
    }

    assert!(
        failures.is_empty(),
        "Onshape 204 session verification failed:\n{}",
        failures.join("\n")
    );
}

#[test]
fn controller_sign_in_with_204_sessioninfo_connects_and_401_does_not_rehydrate_loop() {
    let http = Session204Transport::new(false);
    let secrets = MemSecrets::new();
    let config = MemConfig::new(1_766_444_700);
    let doc_host = MemDocHost;
    let notify = MemNotify;
    let host = HostContext {
        http: &http,
        secrets: &secrets,
        config: &config,
        document: &doc_host,
        notify: &notify,
        allow_localhost: false,
    };

    let mut ctrl = OnshapePluginController::new();
    let initial: Value = serde_json::from_str(&ctrl.render_workspace(&host, "{}")).unwrap();
    assert_eq!(initial["title"], "Connect to Onshape (One-Time Setup)");

    let sign_in_ev = json!({
        "type": "button",
        "id": "sign_in",
        "values": {
            "access_key": "AK_TEST",
            "secret_key": "SK_TEST",
            "base_url": "https://cad.onshape.com",
            "auth_mode": "HMAC-SHA256"
        }
    });
    let signed_in_panel: Value =
        serde_json::from_str(&ctrl.on_ui_event(&host, &sign_in_ev.to_string()).unwrap()).unwrap();
    assert!(
        ctrl.is_signed_in(),
        "controller should connect when /users/sessioninfo returns 204 and /documents returns 200; panel={signed_in_panel}"
    );
    assert_eq!(signed_in_panel["title"], "Import from Onshape");

    // Simulate credentials being revoked before a later /documents refresh.
    http.reject_documents.store(true, Ordering::SeqCst);
    let refresh_ev = json!({
        "type": "button",
        "id": "search_btn",
        "values": { "search_query": "bracket" }
    });
    let rejected_panel: Value =
        serde_json::from_str(&ctrl.on_ui_event(&host, &refresh_ev.to_string()).unwrap()).unwrap();
    assert!(
        !ctrl.is_signed_in(),
        "401 from /documents must sign the session out to the login form"
    );
    assert_eq!(
        rejected_panel["title"],
        "Connect to Onshape (One-Time Setup)"
    );

    // Subsequent edits on the login screen must not auto-rehydrate the rejected secrets.
    let edit_ev = json!({
        "type": "change",
        "field": "access_key",
        "value": "AK_REPLACEMENT"
    });
    let after_edit_panel: Value =
        serde_json::from_str(&ctrl.on_ui_event(&host, &edit_ev.to_string()).unwrap()).unwrap();
    assert!(
        !ctrl.is_signed_in(),
        "field change on login screen must not rehydrate rejected credentials from secrets"
    );
    assert_eq!(
        after_edit_panel["title"],
        "Connect to Onshape (One-Time Setup)"
    );
}

#[test]
fn base_url_accepts_uppercase_schemeless_and_api_suffix() {
    let cases = ["HTTPS://CAD.ONSHAPE.COM/api/v6/", "cad.onshape.com"];
    let mut failures = Vec::new();
    for raw in cases {
        match validate_and_normalize_base_url(raw, false) {
            Ok(norm) if norm == "https://cad.onshape.com" => {}
            other => failures.push(format!(
                "{raw:?} -> expected Ok(\"https://cad.onshape.com\"), got {other:?}"
            )),
        }
    }
    assert!(
        failures.is_empty(),
        "base_url normalization failed:\n{}",
        failures.join("\n")
    );
}
