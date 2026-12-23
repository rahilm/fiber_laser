//! Focused tests for Wave 2 Onshape client, auth, controller, and native TLS fixes.

use onshape::{
    DocumentHost, HOST_NOW_UNIX_SECS_KEY, HOST_RANDOM_HEX_KEY, HostContext, HttpTransport,
    KeyValueConfig, KeyValueSecrets, NotifyHost, OnshapeAuthError, OnshapeAuthMode, OnshapeClient,
    OnshapeClientError, OnshapeCredentials, OnshapePluginController, OnshapeResourceRef,
    RawHttpResponse, UreqTransport, WvmType, clear_credentials, generate_nonce_seeded,
    host_entropy_seed, load_saved_credentials, validate_and_normalize_base_url,
};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Mutex;

struct FailingSecrets;

impl KeyValueSecrets for FailingSecrets {
    fn get_secret(&self, _name: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    fn set_secret(&self, _name: &str, _value: &str) -> Result<(), String> {
        Err("keyring unavailable".to_string())
    }
}

struct SpacedSecrets(RefCell<BTreeMap<String, String>>);

impl KeyValueSecrets for SpacedSecrets {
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
    fn new() -> Self {
        let mut m = BTreeMap::new();
        m.insert(HOST_NOW_UNIX_SECS_KEY.to_string(), "1766444700".to_string());
        Self(RefCell::new(m))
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

struct NoopDoc;
impl DocumentHost for NoopDoc {
    fn apply_parts_json(&self, _label: &str, _parts_json: &str) -> Result<(), String> {
        Ok(())
    }
}

struct NoopNotify;
impl NotifyHost for NoopNotify {
    fn notify(&self, _level: &str, _message: &str) {}
}

struct ScriptedTransport {
    requests: Mutex<Vec<(String, Vec<(String, String)>)>>,
    handler: Box<dyn Fn(&str, &[(String, String)], usize) -> RawHttpResponse>,
}

impl ScriptedTransport {
    fn new(
        handler: impl Fn(&str, &[(String, String)], usize) -> RawHttpResponse + 'static,
    ) -> Self {
        Self {
            requests: Mutex::new(Vec::new()),
            handler: Box::new(handler),
        }
    }
}

impl HttpTransport for ScriptedTransport {
    fn request(
        &self,
        _method: &str,
        url: &str,
        headers: &[(String, String)],
        _body: Option<&[u8]>,
    ) -> Result<RawHttpResponse, String> {
        let mut reqs = self.requests.lock().unwrap();
        let idx = reqs.len();
        reqs.push((url.to_string(), headers.to_vec()));
        drop(reqs);
        Ok((self.handler)(url, headers, idx))
    }
}

#[test]
fn ureq_transport_constructs_with_ring_provider() {
    let _transport = UreqTransport::default();
}

#[test]
fn base_url_rejects_document_links_with_helpful_message_and_normalizes_api_suffixes() {
    assert_eq!(
        validate_and_normalize_base_url("cad.onshape.com/api/v6/", false).unwrap(),
        "https://cad.onshape.com"
    );
    assert_eq!(
        validate_and_normalize_base_url("HTTPS://CAD.ONSHAPE.COM/api", false).unwrap(),
        "https://cad.onshape.com"
    );
    assert!(validate_and_normalize_base_url("http://cad.onshape.com", false).is_err());

    let doc_err = validate_and_normalize_base_url(
        "https://cad.onshape.com/documents/abc/w/def/e/ghi?configuration=default",
        false,
    )
    .unwrap_err();
    assert!(
        doc_err.to_string().contains("Paste Onshape URL"),
        "unexpected error: {doc_err}"
    );
}

#[test]
fn manual_redirect_header_relative_and_query_redirects_and_empty_html_guards() {
    let creds =
        OnshapeCredentials::new("AK_TEST", "SK_TEST").with_auth_mode(OnshapeAuthMode::HmacSha256);

    // 1. Relative and query-only redirects + X-Rslaser-Manual-Redirect header.
    let http = ScriptedTransport::new(|_url, _hdrs, idx| match idx {
        0 => RawHttpResponse {
            status: 307,
            headers: vec![("Location".into(), "documents?offset=10&limit=5".into())],
            body: vec![],
        },
        1 => RawHttpResponse {
            status: 302,
            headers: vec![("Location".into(), "?offset=20&limit=5".into())],
            body: vec![],
        },
        _ => RawHttpResponse {
            status: 200,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: br#"{"items":[],"next":null,"href":""}"#.to_vec(),
        },
    });
    let client = OnshapeClient::new(creds.clone(), &http, 1_766_444_700, false)
        .unwrap()
        .with_entropy_seed("deadbeef");
    let page = client
        .list_documents(onshape::DocFilter::Recent, "", 0, 5)
        .unwrap();
    assert!(page.items.is_empty());
    let reqs = http.requests.lock().unwrap();
    assert_eq!(reqs.len(), 3);
    assert_eq!(
        reqs[1].0,
        "https://cad.onshape.com/api/v6/documents?offset=10&limit=5"
    );
    assert_eq!(
        reqs[2].0,
        "https://cad.onshape.com/api/v6/documents?offset=20&limit=5"
    );
    for (_, hdrs) in reqs.iter() {
        assert!(
            hdrs.iter()
                .any(|(k, v)| k == "X-Rslaser-Manual-Redirect" && v == "1")
        );
    }

    // 2. Empty 204 on mandatory JSON endpoint returns Http error (not EOF json error).
    let empty_http = ScriptedTransport::new(|_u, _h, _i| RawHttpResponse {
        status: 204,
        headers: vec![],
        body: vec![],
    });
    let empty_client =
        OnshapeClient::new(creds.clone(), &empty_http, 1_766_444_700, false).unwrap();
    match empty_client.list_documents(onshape::DocFilter::Recent, "", 0, 5) {
        Err(OnshapeClientError::Http { status: 204, .. }) => {}
        other => panic!("expected Http 204 error, got {other:?}"),
    }

    // 3. HTML page with HTTP 200 returns descriptive Http error.
    let html_http = ScriptedTransport::new(|_u, _h, _i| RawHttpResponse {
        status: 200,
        headers: vec![("Content-Type".into(), "text/html".into())],
        body: b"<html><body>Sign in</body></html>".to_vec(),
    });
    let html_client = OnshapeClient::new(creds, &html_http, 1_766_444_700, false).unwrap();
    match html_client.list_documents(onshape::DocFilter::Recent, "", 0, 5) {
        Err(OnshapeClientError::Http {
            status: 200,
            message,
        }) => {
            assert!(message.contains("HTML"), "unexpected message: {message}");
        }
        other => panic!("expected Http HTML error, got {other:?}"),
    }
}

#[test]
fn tessellated_edges_are_batched_in_chunks_of_64() {
    let creds = OnshapeCredentials::new("AK", "SK").with_auth_mode(OnshapeAuthMode::Basic);
    let http = ScriptedTransport::new(|url, _hdrs, _idx| {
        let query = url.split_once('?').map(|(_, q)| q).unwrap_or("");
        let mut edges = Vec::new();
        for pair in query.split('&') {
            if let Some(eid) = pair.strip_prefix("edgeId=") {
                edges.push(json!({
                    "id": eid,
                    "vertices": [[0.0, 0.0, 0.0], [0.01, 0.0, 0.0]]
                }));
            }
        }
        RawHttpResponse {
            status: 200,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: json!({"bodies": [{"edges": edges}]})
                .to_string()
                .into_bytes(),
        }
    });
    let client = OnshapeClient::new(creds, &http, 1_766_444_700, false).unwrap();
    let res = OnshapeResourceRef::new("doc1", WvmType::Workspace, "ws1", "el1");
    let edge_ids: Vec<String> = (0..130).map(|i| format!("E{i:03}")).collect();
    let map = client
        .fetch_tessellated_edges(&res, "P1", &edge_ids, 0.02)
        .unwrap();
    assert_eq!(map.len(), 130);
    assert_eq!(http.requests.lock().unwrap().len(), 3);
}

#[test]
fn auth_trims_secrets_propagates_clear_errors_and_reads_entropy_seed() {
    let mut map = BTreeMap::new();
    map.insert("access_key".to_string(), "  AK_TRIM  ".to_string());
    map.insert("secret_key".to_string(), "\nSK_TRIM\t".to_string());
    let secrets = SpacedSecrets(RefCell::new(map));
    let config = MemConfig::new();
    config
        .0
        .borrow_mut()
        .insert(HOST_RANDOM_HEX_KEY.to_string(), "\"abcd1234\"".to_string());
    assert_eq!(host_entropy_seed(&config), "abcd1234");
    let (creds, _) = load_saved_credentials(&secrets, &config).unwrap();
    assert_eq!(creds.access_key, "AK_TRIM");
    assert_eq!(creds.secret_key, "SK_TRIM");

    let n1 = generate_nonce_seeded(100, "GET:/api/v6/documents", "AK_A", "seed1");
    let n2 = generate_nonce_seeded(100, "GET:/api/v6/documents", "AK_B", "seed2");
    assert_eq!(n1.len(), 25);
    assert_eq!(n2.len(), 25);
    assert_ne!(n1, n2);

    let err = clear_credentials(&FailingSecrets, &config).unwrap_err();
    assert!(matches!(err, OnshapeAuthError::Secret(_)));
}

#[test]
fn controller_resets_empty_base_url_blocks_folder_open_and_surfaces_open_document_failure() {
    let http = ScriptedTransport::new(|url, _hdrs, _idx| {
        if url.contains("/users/sessioninfo") {
            return RawHttpResponse {
                status: 204,
                headers: vec![],
                body: vec![],
            };
        }
        if url.contains("/documents?") {
            return RawHttpResponse {
                status: 200,
                headers: vec![("Content-Type".into(), "application/json".into())],
                body: json!({
                    "items": [
                        {
                            "id": "folder1",
                            "name": "Projects",
                            "isContainer": true,
                            "jsonType": "folder"
                        },
                        {
                            "id": "doc_broken",
                            "name": "Broken Doc",
                            "isContainer": false,
                            "jsonType": "document"
                        }
                    ]
                })
                .to_string()
                .into_bytes(),
            };
        }
        RawHttpResponse {
            status: 500,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: br#"{"message":"server boom"}"#.to_vec(),
        }
    });
    let secrets = SpacedSecrets(RefCell::new(BTreeMap::new()));
    let config = MemConfig::new();
    let doc = NoopDoc;
    let notify = NoopNotify;
    let host = HostContext {
        http: &http,
        secrets: &secrets,
        config: &config,
        document: &doc,
        notify: &notify,
        allow_localhost: false,
    };

    let mut ctrl = OnshapePluginController::new();
    let cleared = json!({"type": "change", "field": "base_url", "value": "   "});
    let panel: Value =
        serde_json::from_str(&ctrl.on_ui_event(&host, &cleared.to_string()).unwrap()).unwrap();
    let base_val = panel["elements"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|e| e.get("form_field").filter(|f| f["id"] == "base_url"))
        .unwrap()["value"]
        .as_str()
        .unwrap();
    assert_eq!(base_val, "https://cad.onshape.com");

    let sign_in = json!({
        "type": "button",
        "id": "sign_in",
        "values": {
            "access_key": "AK",
            "secret_key": "SK",
            "base_url": "https://cad.onshape.com",
            "auth_mode": "HMAC-SHA256"
        }
    });
    let _ = ctrl.on_ui_event(&host, &sign_in.to_string()).unwrap();
    assert!(ctrl.is_signed_in());

    let reqs_before_folder = http.requests.lock().unwrap().len();
    let click_folder =
        json!({"type": "row_select", "table_id": "documents_table", "row_id": "folder1"});
    let folder_panel: Value =
        serde_json::from_str(&ctrl.on_ui_event(&host, &click_folder.to_string()).unwrap()).unwrap();
    assert_eq!(http.requests.lock().unwrap().len(), reqs_before_folder);
    assert!(folder_panel.to_string().contains("is a folder"));

    let click_broken =
        json!({"type": "row_select", "table_id": "documents_table", "row_id": "doc_broken"});
    let broken_panel: Value =
        serde_json::from_str(&ctrl.on_ui_event(&host, &click_broken.to_string()).unwrap()).unwrap();
    assert!(broken_panel.to_string().contains("server boom"));
}
