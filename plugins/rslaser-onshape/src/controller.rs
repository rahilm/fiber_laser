//! Standalone `OnshapePluginController` driving the full `RichUiPanelSpec` flow
//! (one-time login -> split-pane file browser -> clean largest-face DXF preview -> Add to Nesting),
//! matching `plugins/PROTOCOL.md` §§2–4. Works identically on Wasm and native unit tests.

use crate::auth::{
    KeyValueConfig, KeyValueSecrets, OnshapeAuthMode, OnshapeCredentials, OnshapeSessionInfo,
    clear_credentials, current_unix_secs, host_entropy_seed, load_saved_credentials,
    save_credentials,
};
use crate::client::{
    DocFilter, DocumentItem, ElementInfo, HttpTransport, OnshapeClient, OnshapeClientError,
    OnshapeResourceRef, PartSummary, VersionInfo, WorkspaceInfo, WvmType, parse_document_url,
    parse_document_url_with_options,
};
use crate::geometry::{FaceSelectionMode, extract_profile_with_options};
use crate::materials::MaterialMap;
use crate::preview::{OnshapePartPreview, build_part_preview};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const PLUGIN_ID: &str = "onshape";
pub const WORKSPACE_ID: &str = "ws_onshape";
pub const CMD_IMPORT: &str = "plugin.onshape.import";
pub const CMD_SIGN_OUT: &str = "plugin.onshape.sign_out";
const MAX_PREVIEW_CACHE_ENTRIES: usize = 16;

/// Abstract document/nesting sink (`host-document` on Wasm, recorder in tests).
pub trait DocumentHost {
    fn apply_parts_json(&self, label: &str, parts_json: &str) -> Result<(), String>;
}

/// Abstract UI notification sink (`host-ui` on Wasm, recorder in tests).
pub trait NotifyHost {
    fn notify(&self, level: &str, message: &str);
}

/// Combined host capabilities passed into [`OnshapePluginController`].
pub struct HostContext<'a> {
    pub http: &'a dyn HttpTransport,
    pub secrets: &'a dyn KeyValueSecrets,
    pub config: &'a dyn KeyValueConfig,
    pub document: &'a dyn DocumentHost,
    pub notify: &'a dyn NotifyHost,
    pub allow_localhost: bool,
}

#[derive(Debug, Clone)]
struct ActiveDocumentState {
    id: String,
    name: String,
    workspaces: Vec<WorkspaceInfo>,
    versions: Vec<VersionInfo>,
    selected_wvm_label: String,
    wvm_type: WvmType,
    wvm_id: String,
    elements: Vec<ElementInfo>,
    selected_element_label: String,
    selected_element_id: String,
    parts: Vec<PartSummary>,
    selected_part_id: String,
    configuration: String,
    link_document_id: String,
}

impl ActiveDocumentState {
    fn wvm_choices(&self) -> Vec<(String, WvmType, String)> {
        let mut out = Vec::new();
        for w in &self.workspaces {
            out.push((
                format!("Workspace: {}", w.name),
                WvmType::Workspace,
                w.id.clone(),
            ));
        }
        for v in self.versions.iter().rev() {
            out.push((
                format!("Version: {}", v.name),
                WvmType::Version,
                v.id.clone(),
            ));
        }
        if out.is_empty() && !self.wvm_id.is_empty() {
            let prefix = match self.wvm_type {
                WvmType::Workspace => "Workspace",
                WvmType::Version => "Version",
                WvmType::Microversion => "Microversion",
            };
            out.push((
                format!("{prefix}: {}", self.wvm_id),
                self.wvm_type,
                self.wvm_id.clone(),
            ));
        }
        out
    }

    fn element_choices(&self) -> Vec<(String, String)> {
        self.elements
            .iter()
            .map(|e| (e.name.clone(), e.id.clone()))
            .collect()
    }

    fn resource_ref(&self) -> OnshapeResourceRef {
        let mut r = OnshapeResourceRef::new(
            &self.id,
            self.wvm_type,
            &self.wvm_id,
            &self.selected_element_id,
        );
        if !self.configuration.is_empty() {
            r = r.with_configuration(&self.configuration);
        }
        if !self.link_document_id.is_empty() {
            r = r.with_link_document(&self.link_document_id);
        }
        r
    }
}

/// Pure-Rust stateful controller implementing the full Onshape add-on UX.
pub struct OnshapePluginController {
    // Active authenticated session (loaded automatically from host stores)
    creds: Option<OnshapeCredentials>,
    session: Option<OnshapeSessionInfo>,
    session_rejected: bool,

    // One-time login form drafts
    draft_access_key: String,
    draft_secret_key: String,
    draft_base_url: String,
    draft_auth_mode: OnshapeAuthMode,

    // Browser state
    active_filter: DocFilter,
    search_query: String,
    url_jump: String,
    documents: Vec<DocumentItem>,
    docs_next_offset: Option<usize>,
    docs_loaded_once: bool,
    active_doc: Option<ActiveDocumentState>,

    // Selected part preview & import controls
    face_mode: FaceSelectionMode,
    active_preview: Option<OnshapePartPreview>,
    preview_cache: BTreeMap<String, OnshapePartPreview>,
    quantity: u32,
    allow_rotations: bool,

    // Feedback
    last_error: Option<String>,
    status_note: Option<String>,
}

impl Default for OnshapePluginController {
    fn default() -> Self {
        Self::new()
    }
}

impl OnshapePluginController {
    pub fn new() -> Self {
        Self {
            creds: None,
            session: None,
            session_rejected: false,
            draft_access_key: String::new(),
            draft_secret_key: String::new(),
            draft_base_url: crate::auth::DEFAULT_BASE_URL.to_string(),
            draft_auth_mode: OnshapeAuthMode::HmacSha256,
            active_filter: DocFilter::Recent,
            search_query: String::new(),
            url_jump: String::new(),
            documents: Vec::new(),
            docs_next_offset: None,
            docs_loaded_once: false,
            active_doc: None,
            face_mode: FaceSelectionMode::LargestFace,
            active_preview: None,
            preview_cache: BTreeMap::new(),
            quantity: 1,
            allow_rotations: true,
            last_error: None,
            status_note: None,
        }
    }

    pub fn is_signed_in(&self) -> bool {
        self.creds.is_some()
    }

    pub fn active_preview(&self) -> Option<&OnshapePartPreview> {
        self.active_preview.as_ref()
    }

    fn make_client<'a>(
        creds: OnshapeCredentials,
        host: &'a HostContext<'a>,
    ) -> Result<OnshapeClient<'a, dyn HttpTransport + 'a>, OnshapeClientError> {
        let now = current_unix_secs(host.config);
        let seed = host_entropy_seed(host.config);
        OnshapeClient::new(creds, host.http, now, host.allow_localhost)
            .map(|c| c.with_entropy_seed(seed))
    }

    fn handle_client_error(&mut self, err: OnshapeClientError) {
        match err {
            OnshapeClientError::Auth { status, message } => {
                self.last_error = Some(format!("Session rejected ({status}): {message}"));
                self.creds = None;
                self.session = None;
                self.session_rejected = true;
            }
            other => {
                self.last_error = Some(other.to_string());
            }
        }
    }

    /// Ensure saved credentials from `host-secrets` / `host-config` are loaded automatically.
    fn hydrate_saved_session(&mut self, host: &HostContext<'_>) {
        if self.creds.is_some() || self.session_rejected {
            return;
        }
        if let Some((creds, meta)) = load_saved_credentials(host.secrets, host.config) {
            self.draft_base_url = creds.base_url.clone();
            self.draft_auth_mode = creds.auth_mode;
            self.session = Some(OnshapeSessionInfo {
                user_id: String::new(),
                name: meta.user_name,
                email: meta.user_email,
                company_name: String::new(),
            });
            self.creds = Some(creds);
        }
    }

    /// Render the current workspace screen (Login if unauthenticated, else split-pane Browser).
    pub fn render_workspace(&mut self, host: &HostContext<'_>, _state_json: &str) -> String {
        self.hydrate_saved_session(host);
        if self.creds.is_some() && !self.docs_loaded_once && self.active_doc.is_none() {
            let _ = self.fetch_documents(host, false);
        }
        self.build_panel_json(false).to_string()
    }

    /// Handle a `PROTOCOL.md` §3 UI event and return the updated `RichUiPanelSpec` JSON.
    pub fn on_ui_event(
        &mut self,
        host: &HostContext<'_>,
        event_json: &str,
    ) -> Result<String, String> {
        self.hydrate_saved_session(host);
        let val: Value = serde_json::from_str(event_json)
            .map_err(|e| format!("invalid-input: malformed event JSON: {e}"))?;
        let etype = val.get("type").and_then(Value::as_str).unwrap_or("");
        self.sync_values_from_event(&val);

        let mut close_modal = false;
        match etype {
            "button" => {
                let id = val.get("id").and_then(Value::as_str).unwrap_or("");
                close_modal = self.handle_button(host, id);
            }
            "row_select" => {
                let table_id = val.get("table_id").and_then(Value::as_str).unwrap_or("");
                let row_id = val.get("row_id").and_then(Value::as_str).unwrap_or("");
                self.handle_row_select(host, table_id, row_id);
            }
            "change" => {
                let field = val.get("field").and_then(Value::as_str).unwrap_or("");
                let value = val.get("value");
                self.handle_field_change(host, field, value);
            }
            _ => {}
        }

        Ok(self.build_panel_json(close_modal).to_string())
    }

    /// Sign out and wipe saved credentials from `host-secrets` and `host-config`.
    pub fn sign_out(&mut self, host: &HostContext<'_>) {
        let clear_err = clear_credentials(host.secrets, host.config).err();
        self.creds = None;
        self.session = None;
        self.session_rejected = false;
        self.draft_access_key.clear();
        self.draft_secret_key.clear();
        self.documents.clear();
        self.docs_next_offset = None;
        self.docs_loaded_once = false;
        self.active_doc = None;
        self.active_preview = None;
        self.preview_cache.clear();
        self.last_error = clear_err.map(|e| format!("Failed to clear saved credentials: {e}"));
        self.status_note = Some("Signed out of Onshape".to_string());
    }

    fn apply_form_value(&mut self, k: &str, v: &Value) {
        match k {
            "access_key" => {
                if let Some(s) = v.as_str() {
                    self.draft_access_key = s.trim().to_string();
                }
            }
            "secret_key" => {
                if let Some(s) = v.as_str() {
                    self.draft_secret_key = s.trim().to_string();
                }
            }
            "base_url" => {
                if let Some(s) = v.as_str() {
                    let trimmed = s.trim();
                    self.draft_base_url = if trimmed.is_empty() {
                        crate::auth::DEFAULT_BASE_URL.to_string()
                    } else {
                        trimmed.to_string()
                    };
                }
            }
            "auth_mode" => {
                if let Some(s) = v.as_str() {
                    self.draft_auth_mode = OnshapeAuthMode::parse(s);
                }
            }
            "search_query" => {
                if let Some(s) = v.as_str() {
                    self.search_query = s.to_string();
                }
            }
            "url_jump" => {
                if let Some(s) = v.as_str() {
                    self.url_jump = s.trim().to_string();
                }
            }
            "quantity" => {
                if let Some(n) = v.as_f64()
                    && n.is_finite()
                {
                    self.quantity = (n.round_ties_even() as i64).clamp(1, 10_000) as u32;
                } else if let Some(s) = v.as_str()
                    && let Ok(n) = s.trim().parse::<f64>()
                    && n.is_finite()
                {
                    self.quantity = (n.round_ties_even() as i64).clamp(1, 10_000) as u32;
                }
            }
            "allow_rotations" => {
                if let Some(b) = v.as_bool() {
                    self.allow_rotations = b;
                } else if let Some(s) = v.as_str() {
                    self.allow_rotations =
                        matches!(s.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes");
                }
            }
            _ => {}
        }
    }

    fn sync_values_from_event(&mut self, val: &Value) {
        if let Some(obj) = val.get("values").and_then(Value::as_object) {
            for (k, v) in obj {
                self.apply_form_value(k, v);
            }
        }
        if let (Some(f), Some(v)) = (val.get("field").and_then(Value::as_str), val.get("value")) {
            self.apply_form_value(f, v);
        }
    }

    fn handle_button(&mut self, host: &HostContext<'_>, id: &str) -> bool {
        self.last_error = None;
        self.status_note = None;
        match id {
            "sign_in" => {
                self.handle_sign_in(host);
            }
            "sign_out" => {
                self.sign_out(host);
                host.notify.notify("info", "Signed out of Onshape");
            }
            "filter_recent" => self.switch_filter(host, DocFilter::Recent),
            "filter_my" => self.switch_filter(host, DocFilter::MyDocuments),
            "filter_created" => self.switch_filter(host, DocFilter::CreatedByMe),
            "filter_shared" => self.switch_filter(host, DocFilter::SharedWithMe),
            "filter_public" => self.switch_filter(host, DocFilter::Public),
            "search_btn" => {
                self.active_doc = None;
                self.active_preview = None;
                let _ = self.fetch_documents(host, false);
            }
            "docs_more" => {
                let _ = self.fetch_documents(host, true);
            }
            "url_go_btn" => {
                self.handle_open_url(host);
            }
            "back_docs" => {
                self.active_doc = None;
                self.active_preview = None;
                if !self.docs_loaded_once {
                    let _ = self.fetch_documents(host, false);
                }
            }
            "add_to_nesting" => {
                return self.handle_send_to_nesting(host);
            }
            "copy_to_main" => {
                return self.handle_copy_to_main(host);
            }
            _ => {}
        }
        false
    }

    fn handle_field_change(&mut self, host: &HostContext<'_>, field: &str, value: Option<&Value>) {
        let Some(v_str) = value.and_then(Value::as_str) else {
            return;
        };
        match field {
            "wvm_choice" => {
                if let Some(mut doc) = self.active_doc.take() {
                    if let Some((_, wvm_type, wvm_id)) = doc
                        .wvm_choices()
                        .into_iter()
                        .find(|(lbl, _, _)| lbl == v_str)
                    {
                        doc.wvm_type = wvm_type;
                        doc.wvm_id = wvm_id;
                        doc.selected_wvm_label = v_str.to_string();
                        doc.selected_part_id.clear();
                        self.active_preview = None;
                        self.load_doc_elements(host, &mut doc);
                    }
                    let auto_part = doc
                        .parts
                        .iter()
                        .find(|p| p.is_solid && !p.is_hidden && !p.is_standard_content)
                        .cloned();
                    let solid_count = doc
                        .parts
                        .iter()
                        .filter(|p| p.is_solid && !p.is_hidden && !p.is_standard_content)
                        .count();
                    self.active_doc = Some(doc);
                    if solid_count == 1
                        && let Some(p) = auto_part
                    {
                        self.load_part_preview(host, &p.part_id);
                    }
                }
            }
            "element_choice" => {
                if let Some(mut doc) = self.active_doc.take() {
                    if let Some((_, eid)) = doc
                        .element_choices()
                        .into_iter()
                        .find(|(lbl, _)| lbl == v_str)
                    {
                        doc.selected_element_id = eid;
                        doc.selected_element_label = v_str.to_string();
                        doc.selected_part_id.clear();
                        self.active_preview = None;
                        self.load_element_parts(host, &mut doc);
                    }
                    let auto_part = doc
                        .parts
                        .iter()
                        .find(|p| p.is_solid && !p.is_hidden && !p.is_standard_content)
                        .cloned();
                    let solid_count = doc
                        .parts
                        .iter()
                        .filter(|p| p.is_solid && !p.is_hidden && !p.is_standard_content)
                        .count();
                    self.active_doc = Some(doc);
                    if solid_count == 1
                        && let Some(p) = auto_part
                    {
                        self.load_part_preview(host, &p.part_id);
                    }
                }
            }
            "face_override" => {
                if v_str.starts_with("Auto:") {
                    self.face_mode = FaceSelectionMode::LargestFace;
                } else if let Some(fid) = self.active_preview.as_ref().and_then(|p| {
                    p.profile
                        .available_faces
                        .iter()
                        .find(|f| face_option_label(f) == v_str)
                        .map(|f| f.face_id.clone())
                }) {
                    self.face_mode = FaceSelectionMode::OverrideFaceId(fid);
                }
                if let Some(pid) = self
                    .active_doc
                    .as_ref()
                    .map(|d| d.selected_part_id.clone())
                    .filter(|s| !s.is_empty())
                {
                    self.load_part_preview(host, &pid);
                }
            }
            _ => {}
        }
    }

    fn handle_row_select(&mut self, host: &HostContext<'_>, table_id: &str, row_id: &str) {
        self.last_error = None;
        match table_id {
            "documents_table" => {
                if let Some(doc) = self.documents.iter().find(|d| d.id == row_id) {
                    if doc.is_container {
                        self.last_error = Some(format!(
                            "'{}' is a folder. Open a document directly or paste its URL above.",
                            doc.name
                        ));
                        return;
                    }
                    let doc_name = doc.name.clone();
                    self.open_document(host, row_id, &doc_name, None, None, None);
                } else {
                    self.open_document(host, row_id, row_id, None, None, None);
                }
            }
            "parts_table" => {
                self.face_mode = FaceSelectionMode::LargestFace;
                self.load_part_preview(host, row_id);
            }
            _ => {}
        }
    }

    fn switch_filter(&mut self, host: &HostContext<'_>, filter: DocFilter) {
        self.active_filter = filter;
        self.active_doc = None;
        self.active_preview = None;
        let _ = self.fetch_documents(host, false);
    }

    fn handle_sign_in(&mut self, host: &HostContext<'_>) {
        self.session_rejected = false;
        if self.draft_access_key.is_empty() || self.draft_secret_key.is_empty() {
            self.last_error =
                Some("Enter both your Onshape Access Key and Secret Key.".to_string());
            return;
        }
        let mut creds = OnshapeCredentials::new(&self.draft_access_key, &self.draft_secret_key)
            .with_base_url(&self.draft_base_url)
            .with_auth_mode(self.draft_auth_mode);
        let client = match Self::make_client(creds.clone(), host) {
            Ok(c) => c,
            Err(e) => {
                self.last_error = Some(e.to_string());
                return;
            }
        };
        creds.base_url = client.base_url().to_string();
        self.draft_base_url = creds.base_url.clone();
        let session = match client.verify_session() {
            Ok(s) => s,
            Err(e) => {
                self.last_error = Some(e.to_string());
                return;
            }
        };
        if let Err(e) = save_credentials(host.secrets, host.config, &creds, &session) {
            self.last_error = Some(format!("Failed to persist credentials: {e}"));
            return;
        }
        self.creds = Some(creds);
        self.session = Some(session.clone());
        self.draft_secret_key.clear();
        self.status_note = Some(format!("Signed in as {}", session.display_label()));
        host.notify.notify(
            "info",
            &format!("Connected to Onshape as {}", session.display_label()),
        );
        let _ = self.fetch_documents(host, false);
    }

    fn fetch_documents(&mut self, host: &HostContext<'_>, append: bool) -> Result<(), ()> {
        let Some(creds) = self.creds.clone() else {
            return Err(());
        };
        let client = match Self::make_client(creds, host) {
            Ok(c) => c,
            Err(e) => {
                self.last_error = Some(e.to_string());
                return Err(());
            }
        };
        let offset = if append {
            self.docs_next_offset.unwrap_or(self.documents.len())
        } else {
            0
        };
        match client.list_documents(self.active_filter, &self.search_query, offset, 20) {
            Ok(page) => {
                if append {
                    self.documents.extend(page.items);
                } else {
                    self.documents = page.items;
                }
                self.docs_next_offset = page.next_offset;
                self.docs_loaded_once = true;
                Ok(())
            }
            Err(e) => {
                self.handle_client_error(e);
                Err(())
            }
        }
    }

    fn handle_open_url(&mut self, host: &HostContext<'_>) {
        let url = self.url_jump.trim().to_string();
        if url.is_empty() {
            self.last_error = Some("Paste an Onshape document URL first.".to_string());
            return;
        }
        let parsed = if host.allow_localhost {
            parse_document_url_with_options(&url, true)
        } else {
            parse_document_url(&url)
        };
        match parsed {
            Ok(res) => {
                let target_part = res.part_id.clone();
                let target_elem = if res.element_id.is_empty() {
                    None
                } else {
                    Some(res.element_id.clone())
                };
                self.open_document(
                    host,
                    &res.document_id,
                    &res.document_id,
                    Some((res.wvm_type, res.wvm_id)),
                    target_elem,
                    Some((res.configuration, res.link_document_id)),
                );
                if let Some(pid) = target_part {
                    self.load_part_preview(host, &pid);
                }
            }
            Err(e) => {
                self.last_error = Some(e.to_string());
            }
        }
    }

    fn open_document(
        &mut self,
        host: &HostContext<'_>,
        doc_id: &str,
        fallback_name: &str,
        explicit_wvm: Option<(WvmType, String)>,
        explicit_elem: Option<String>,
        cfg_link: Option<(String, String)>,
    ) {
        let Some(creds) = self.creds.clone() else {
            return;
        };
        let client = match Self::make_client(creds, host) {
            Ok(c) => c,
            Err(e) => {
                self.last_error = Some(e.to_string());
                return;
            }
        };
        let mut first_err: Option<OnshapeClientError> = None;
        let detail = match client.get_document(doc_id) {
            Ok(d) => Some(d),
            Err(e) => {
                first_err = Some(e);
                None
            }
        };
        let name = detail
            .as_ref()
            .map(|d| d.name.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| fallback_name.to_string());
        let workspaces = match client.list_workspaces(doc_id) {
            Ok(w) => w,
            Err(e) => {
                if first_err.is_none() || matches!(e, OnshapeClientError::Auth { .. }) {
                    first_err = Some(e);
                }
                Vec::new()
            }
        };
        let versions = match client.list_versions(doc_id) {
            Ok(v) => v,
            Err(e) => {
                if first_err.is_none() || matches!(e, OnshapeClientError::Auth { .. }) {
                    first_err = Some(e);
                }
                Vec::new()
            }
        };
        let (wvm_type, wvm_id) = explicit_wvm.unwrap_or_else(|| {
            if let Some(dw) = detail
                .as_ref()
                .map(|d| d.default_workspace_id.clone())
                .filter(|s| !s.is_empty())
            {
                (WvmType::Workspace, dw)
            } else if let Some(w) = workspaces.first() {
                (WvmType::Workspace, w.id.clone())
            } else if let Some(v) = versions.last() {
                (WvmType::Version, v.id.clone())
            } else {
                (WvmType::Workspace, String::new())
            }
        });
        if wvm_id.is_empty() {
            if let Some(err) = first_err {
                self.handle_client_error(err);
            } else {
                self.last_error = Some(format!(
                    "Document '{name}' has no accessible workspace or version."
                ));
            }
            return;
        }
        let (configuration, link_document_id) = cfg_link.unwrap_or_default();
        let mut state = ActiveDocumentState {
            id: doc_id.to_string(),
            name,
            workspaces,
            versions,
            selected_wvm_label: String::new(),
            wvm_type,
            wvm_id: wvm_id.clone(),
            elements: Vec::new(),
            selected_element_label: String::new(),
            selected_element_id: explicit_elem.unwrap_or_default(),
            parts: Vec::new(),
            selected_part_id: String::new(),
            configuration,
            link_document_id,
        };
        if let Some((lbl, _, _)) = state
            .wvm_choices()
            .into_iter()
            .find(|(_, t, id)| *t == wvm_type && *id == wvm_id)
        {
            state.selected_wvm_label = lbl;
        }
        self.active_preview = None;
        self.load_doc_elements(host, &mut state);

        let solid_parts: Vec<PartSummary> = state
            .parts
            .iter()
            .filter(|p| p.is_solid && !p.is_hidden && !p.is_standard_content)
            .cloned()
            .collect();
        self.active_doc = Some(state);
        if solid_parts.len() == 1 {
            self.load_part_preview(host, &solid_parts[0].part_id);
        }
    }

    fn load_doc_elements(&mut self, host: &HostContext<'_>, doc: &mut ActiveDocumentState) {
        let Some(creds) = self.creds.clone() else {
            return;
        };
        let Ok(client) = Self::make_client(creds, host) else {
            return;
        };
        let res = doc.resource_ref();
        match client.list_elements(&res, "PARTSTUDIO") {
            Ok(elems) => {
                doc.elements = elems;
                if doc.selected_element_id.is_empty()
                    && let Some(first) = doc.elements.first()
                {
                    doc.selected_element_id = first.id.clone();
                    doc.selected_element_label = first.name.clone();
                } else if let Some(hit) = doc
                    .elements
                    .iter()
                    .find(|e| e.id == doc.selected_element_id)
                {
                    doc.selected_element_label = hit.name.clone();
                } else if let Some(first) = doc.elements.first() {
                    doc.selected_element_id = first.id.clone();
                    doc.selected_element_label = first.name.clone();
                }
                self.load_element_parts(host, doc);
            }
            Err(e) => {
                self.handle_client_error(e);
                doc.elements.clear();
                doc.parts.clear();
            }
        }
    }

    fn load_element_parts(&mut self, host: &HostContext<'_>, doc: &mut ActiveDocumentState) {
        if doc.selected_element_id.is_empty() {
            doc.parts.clear();
            return;
        }
        let Some(creds) = self.creds.clone() else {
            return;
        };
        let Ok(client) = Self::make_client(creds, host) else {
            return;
        };
        let res = doc.resource_ref();
        match client.list_parts(&res) {
            Ok(parts) => {
                doc.parts = parts;
            }
            Err(e) => {
                self.handle_client_error(e);
                doc.parts.clear();
            }
        }
    }

    fn load_part_preview(&mut self, host: &HostContext<'_>, part_id: &str) {
        let Some(creds) = self.creds.clone() else {
            return;
        };
        let Some(doc) = self.active_doc.as_mut() else {
            return;
        };
        let part = doc
            .parts
            .iter()
            .find(|p| p.part_id == part_id)
            .cloned()
            .unwrap_or_else(|| PartSummary {
                part_id: part_id.to_string(),
                name: part_id.to_string(),
                is_solid: true,
                ..Default::default()
            });
        doc.selected_part_id = part.part_id.clone();
        let res = doc.resource_ref();
        let mode_key = match &self.face_mode {
            FaceSelectionMode::LargestFace => "largest".to_string(),
            FaceSelectionMode::SideWithFeatures => "features".to_string(),
            FaceSelectionMode::OverrideFaceId(id) => format!("ov:{id}"),
        };
        let cache_key = format!("{}|{mode_key}", res.stable_key(&part.part_id));
        if let Some(hit) = self.preview_cache.get(&cache_key).cloned() {
            self.active_preview = Some(hit);
            return;
        }

        let client = match Self::make_client(creds, host) {
            Ok(c) => c,
            Err(e) => {
                self.last_error = Some(e.to_string());
                return;
            }
        };
        let bodies = match client.fetch_part_bodies(&res, &part.part_id) {
            Ok(b) => b,
            Err(e) => {
                self.handle_client_error(e);
                return;
            }
        };
        let mut profile =
            match extract_profile_with_options(&bodies, &part.part_id, &self.face_mode, None, None)
            {
                Ok(p) => p,
                Err(e) => {
                    self.last_error = Some(e.to_string());
                    return;
                }
            };
        let mut tess_map = None;
        if !profile.need_tessellation.is_empty()
            && let Ok(t) = client.fetch_tessellated_edges(
                &res,
                &part.part_id,
                &profile.need_tessellation,
                0.02,
            )
            && !t.is_empty()
        {
            tess_map = Some(t);
            if let Ok(p2) = extract_profile_with_options(
                &bodies,
                &part.part_id,
                &self.face_mode,
                tess_map.as_ref(),
                None,
            ) {
                profile = p2;
            }
        }
        if let Ok(Some(vol)) = client.fetch_mass_properties(&res, &part.part_id)
            && let Ok(p2) = extract_profile_with_options(
                &bodies,
                &part.part_id,
                &self.face_mode,
                tess_map.as_ref(),
                Some(vol),
            )
        {
            profile = p2;
        }
        let shaded_png = client
            .fetch_part_thumbnail_png(&res, &part.part_id, 160)
            .ok()
            .flatten();

        let mat_map = MaterialMap::new();
        match build_part_preview(res, part, profile, shaded_png, &mat_map, &[]) {
            Ok(preview) => {
                if !self.preview_cache.contains_key(&cache_key) {
                    while self.preview_cache.len() >= MAX_PREVIEW_CACHE_ENTRIES {
                        let Some(oldest) = self.preview_cache.keys().next().cloned() else {
                            break;
                        };
                        self.preview_cache.remove(&oldest);
                    }
                }
                self.preview_cache.insert(cache_key, preview.clone());
                self.active_preview = Some(preview);
            }
            Err(e) => {
                self.last_error = Some(e.to_string());
            }
        }
    }

    fn handle_send_to_nesting(&mut self, host: &HostContext<'_>) -> bool {
        let Some(ref preview) = self.active_preview else {
            self.last_error = Some("Select a solid part to preview first.".to_string());
            return false;
        };
        let qty = self.quantity.max(1);
        let payload = json!({
            "target": "nest",
            "name": preview.part_dto.name,
            "quantity": qty,
            "allow_rotations": self.allow_rotations,
            "parts": [preview.part_dto],
        });
        let payload_str = payload.to_string();
        match host.document.apply_parts_json("nest:add", &payload_str) {
            Ok(()) => {
                host.notify.notify(
                    "info",
                    &format!(
                        "Added {qty}× {} (clean largest-face DXF) to Nesting",
                        preview.part_dto.name
                    ),
                );
                true
            }
            Err(e) => {
                self.last_error = Some(e);
                false
            }
        }
    }

    fn handle_copy_to_main(&mut self, host: &HostContext<'_>) -> bool {
        let Some(ref preview) = self.active_preview else {
            self.last_error = Some("Select a solid part to preview first.".to_string());
            return false;
        };
        let payload = json!({
            "target": "document",
            "parts": [preview.part_dto],
        });
        let label = format!("onshape:{}", preview.part_dto.name);
        match host.document.apply_parts_json(&label, &payload.to_string()) {
            Ok(()) => {
                host.notify.notify(
                    "info",
                    &format!("Copied {} to Main Drawing", preview.part_dto.name),
                );
                true
            }
            Err(e) => {
                self.last_error = Some(e);
                false
            }
        }
    }

    /// Build the unified `PROTOCOL.md` §3 `RichUiPanelSpec` JSON value.
    pub fn build_panel_json(&self, close_modal: bool) -> Value {
        if self.creds.is_none() {
            return self.build_login_panel(close_modal);
        }
        self.build_browser_panel(close_modal)
    }

    fn build_login_panel(&self, close_modal: bool) -> Value {
        let mut elements = vec![
            json!({"heading": "Onshape API Credentials"}),
            json!({"paragraph": "Create read-only API keys at dev-portal.onshape.com -> API keys. Keys are stored once in the OS keyring / 0600 secret store."}),
        ];
        if let Some(ref err) = self.last_error {
            elements.push(json!({
                "badge": {
                    "tone": "danger",
                    "label": "Connection Failed",
                    "detail": err
                }
            }));
        }
        elements.push(json!({
            "form_field": {
                "id": "access_key",
                "label": "Access Key",
                "kind": {"text": ""},
                "value": self.draft_access_key,
                "enabled": true
            }
        }));
        elements.push(json!({
            "form_field": {
                "id": "secret_key",
                "label": "Secret Key",
                "kind": {"secret": ""},
                "value": self.draft_secret_key,
                "enabled": true
            }
        }));
        elements.push(json!({
            "form_field": {
                "id": "base_url",
                "label": "Server URL",
                "kind": {"text": ""},
                "value": self.draft_base_url,
                "enabled": true
            }
        }));
        elements.push(json!({
            "form_field": {
                "id": "auth_mode",
                "label": "Auth Scheme",
                "kind": {"choice": ["HMAC-SHA256", "Basic"]},
                "value": self.draft_auth_mode.label(),
                "enabled": true
            }
        }));
        elements.push("separator".into());
        elements.push(json!({
            "action_button": {
                "id": "sign_in",
                "label": "Sign In & Connect",
                "enabled": true,
                "primary": true,
                "danger": false
            }
        }));
        json!({
            "title": "Connect to Onshape (One-Time Setup)",
            "subtitle": "Credentials are verified via Onshape API and remembered across sessions",
            "status_pill": "Onshape: Signed out",
            "close_modal": close_modal,
            "left_elements": [],
            "elements": elements
        })
    }

    fn build_browser_panel(&self, close_modal: bool) -> Value {
        let session_label = self
            .session
            .as_ref()
            .map(OnshapeSessionInfo::display_label)
            .unwrap_or_else(|| "Connected".to_string());

        let mut left = Vec::new();
        let mut filter_btns: Vec<Value> = [
            (DocFilter::Recent, "filter_recent"),
            (DocFilter::MyDocuments, "filter_my"),
            (DocFilter::CreatedByMe, "filter_created"),
            (DocFilter::SharedWithMe, "filter_shared"),
            (DocFilter::Public, "filter_public"),
        ]
        .into_iter()
        .map(|(f, bid)| {
            json!({
                "id": bid,
                "label": f.label(),
                "enabled": true,
                "primary": self.active_filter == f,
                "danger": false
            })
        })
        .collect();
        filter_btns.push(json!({
            "id": "sign_out",
            "label": "Sign Out",
            "enabled": true,
            "primary": false,
            "danger": true
        }));
        left.push(json!({"button_row": filter_btns}));
        left.push(json!({
            "form_field": {
                "id": "search_query",
                "label": "Search Documents",
                "kind": {"text": ""},
                "value": self.search_query,
                "enabled": true
            }
        }));
        left.push(json!({
            "form_field": {
                "id": "url_jump",
                "label": "Paste Onshape URL",
                "kind": {"text": ""},
                "value": self.url_jump,
                "enabled": true
            }
        }));
        left.push(json!({
            "button_row": [
                {"id": "search_btn", "label": "Search / Refresh", "enabled": true, "primary": true, "danger": false},
                {"id": "url_go_btn", "label": "Open URL", "enabled": true, "primary": false, "danger": false}
            ]
        }));
        left.push("separator".into());

        if let Some(ref doc) = self.active_doc {
            left.push(json!({
                "action_button": {
                    "id": "back_docs",
                    "label": "< All Documents",
                    "enabled": true,
                    "primary": false,
                    "danger": false
                }
            }));
            left.push(json!({"heading": doc.name}));
            let wvm_labels: Vec<String> =
                doc.wvm_choices().into_iter().map(|(l, _, _)| l).collect();
            if !wvm_labels.is_empty() {
                left.push(json!({
                    "form_field": {
                        "id": "wvm_choice",
                        "label": "Workspace / Version",
                        "kind": {"choice": wvm_labels},
                        "value": doc.selected_wvm_label,
                        "enabled": true
                    }
                }));
            }
            let elem_labels: Vec<String> =
                doc.element_choices().into_iter().map(|(l, _)| l).collect();
            if !elem_labels.is_empty() {
                left.push(json!({
                    "form_field": {
                        "id": "element_choice",
                        "label": "Part Studio",
                        "kind": {"choice": elem_labels},
                        "value": doc.selected_element_label,
                        "enabled": true
                    }
                }));
            }
            let part_rows: Vec<Value> = doc
                .parts
                .iter()
                .filter(|p| !p.is_hidden && !p.is_standard_content)
                .map(|p| {
                    let mat = p.material.as_deref().unwrap_or("");
                    json!({
                        "id": p.part_id,
                        "cells": [p.name, mat],
                        "selected": p.part_id == doc.selected_part_id
                    })
                })
                .collect();
            let total = part_rows.len();
            left.push(json!({
                "table": {
                    "id": "parts_table",
                    "columns": [
                        {"id": "part", "label": "Part", "priority": "primary", "width_px": null},
                        {"id": "material", "label": "Material", "priority": "secondary", "width_px": null}
                    ],
                    "rows": part_rows,
                    "total_rows": total,
                    "empty_text": "No solid parts in this Part Studio",
                    "row_selectable": true
                }
            }));
        } else {
            let doc_rows: Vec<Value> = self
                .documents
                .iter()
                .map(|d| {
                    let label = if d.is_container {
                        format!("[folder] {}", d.name)
                    } else {
                        d.name.clone()
                    };
                    json!({
                        "id": d.id,
                        "cells": [label, d.owner_name],
                        "selected": false
                    })
                })
                .collect();
            let total = doc_rows.len();
            left.push(json!({
                "table": {
                    "id": "documents_table",
                    "columns": [
                        {"id": "document", "label": "Document", "priority": "primary", "width_px": null},
                        {"id": "owner", "label": "Owner", "priority": "secondary", "width_px": null}
                    ],
                    "rows": doc_rows,
                    "total_rows": total,
                    "empty_text": "No Onshape documents found",
                    "row_selectable": true
                }
            }));
            if self.docs_next_offset.is_some() {
                left.push(json!({
                    "action_button": {
                        "id": "docs_more",
                        "label": "Load More",
                        "enabled": true,
                        "primary": false,
                        "danger": false
                    }
                }));
            }
        }

        // Right pane: clean largest-face preview & import controls
        let mut right = Vec::new();
        if let Some(ref err) = self.last_error {
            right.push(json!({
                "badge": {"tone": "danger", "label": "Onshape Error", "detail": err}
            }));
        }
        if let Some(ref preview) = self.active_preview {
            right.push(json!({"heading": preview.part_dto.name}));
            let detail = if preview.sanitize_report.total_stripped() == 0 {
                "0 center marks / extra features".to_string()
            } else {
                format!(
                    "{} extra feature(s) stripped",
                    preview.sanitize_report.total_stripped()
                )
            };
            let tone = if preview.feature_free_verified {
                "safe"
            } else {
                "warn"
            };
            right.push(json!({
                "badge": {
                    "tone": tone,
                    "label": "Clean Largest-Area Face DXF",
                    "detail": detail
                }
            }));
            let thick_s = preview
                .detected_thickness_mm
                .map(|t| format!("{t:.2} mm ({})", preview.thickness_source.label()))
                .unwrap_or_else(|| "thickness n/a".to_string());
            let mat_s = if preview.material_label.is_empty() {
                "unassigned"
            } else {
                &preview.material_label
            };
            let caption = format!(
                "{:.1} × {:.1} mm · {} · {:.0} mm² · {}",
                preview.profile.width_mm,
                preview.profile.height_mm,
                thick_s,
                preview.profile.face_area_mm2,
                mat_s
            );
            right.push(json!({
                "vector_preview": {
                    "id": "cut_preview",
                    "contours": preview.part_dto.contours,
                    "width_mm": preview.profile.width_mm,
                    "height_mm": preview.profile.height_mm,
                    "hole_count": preview.profile.hole_count,
                    "badge": format!("{} · 0 extra features", preview.profile.choice_reason),
                    "caption": caption
                }
            }));
            if let Some(ref png) = preview.shaded_png {
                right.push(json!({
                    "image_png_base64": {
                        "id": "shaded_thumb",
                        "data_b64": BASE64.encode(png),
                        "caption": "3D Shaded View"
                    }
                }));
            }
            if preview.profile.available_faces.len() > 1 {
                let mut face_opts = vec!["Auto: Largest planar face".to_string()];
                for f in &preview.profile.available_faces {
                    face_opts.push(face_option_label(f));
                }
                let cur_face = match &self.face_mode {
                    FaceSelectionMode::OverrideFaceId(id) => preview
                        .profile
                        .available_faces
                        .iter()
                        .find(|f| f.face_id == *id)
                        .map(face_option_label)
                        .unwrap_or_else(|| face_opts[0].clone()),
                    _ => face_opts[0].clone(),
                };
                right.push(json!({
                    "form_field": {
                        "id": "face_override",
                        "label": "Face Selection",
                        "kind": {"choice": face_opts},
                        "value": cur_face,
                        "enabled": true
                    }
                }));
            }
            for warn in &preview.warnings {
                right.push(json!({
                    "badge": {"tone": "warn", "label": "Note", "detail": warn}
                }));
            }
            right.push("separator".into());
            right.push(json!({
                "form_field": {
                    "id": "quantity",
                    "label": "Quantity",
                    "kind": {"number": self.quantity as f64},
                    "value": self.quantity.to_string(),
                    "enabled": true
                }
            }));
            right.push(json!({
                "form_field": {
                    "id": "allow_rotations",
                    "label": "Allow Rotations in Nest",
                    "kind": {"toggle": self.allow_rotations},
                    "value": if self.allow_rotations { "true" } else { "false" },
                    "enabled": true
                }
            }));
            right.push(json!({
                "button_row": [
                    {"id": "add_to_nesting", "label": "Add to Nesting", "enabled": true, "primary": true, "danger": false},
                    {"id": "copy_to_main", "label": "Copy to Main Drawing", "enabled": true, "primary": false, "danger": false}
                ]
            }));
        } else {
            right.push(json!({"heading": "Select a Part to Preview"}));
            right.push(json!({
                "paragraph": "Choose a document and Part Studio on the left. Selecting a solid part automatically extracts the clean DXF of its largest surface-area planar face (zero center marks, bend lines, sketches, or construction geometry)."
            }));
            if let Some(ref note) = self.status_note {
                right.push(json!({"badge": {"tone": "info", "label": "Status", "detail": note}}));
            }
        }

        json!({
            "title": "Import from Onshape",
            "subtitle": format!("Signed in as {session_label}"),
            "status_pill": format!("Onshape: {session_label}"),
            "close_modal": close_modal,
            "left_elements": left,
            "elements": right
        })
    }
}

fn face_option_label(f: &crate::geometry::PlanarFaceCandidate) -> String {
    format!("{} — {:.0} mm² ({})", f.label, f.area_mm2, f.face_id)
}
