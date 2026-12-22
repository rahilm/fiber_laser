//! One-time Onshape authentication, persistent `SecretStore` + `ConfigService` session,
//! REST v6 document/part browser, and automatic clean largest-face 2D DXF preview modal
//! for the `Nest` workspace.

use crate::dialogs_wizards::ActiveModal;
use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Layout, Pos2, Rect, RichText, Role, Sense,
    Stroke, StrokeKind, WidgetInfo, pos2, vec2,
};
use mlaser_model::{Part, Segment};
use mlaser_notify::secrets::{KeyringBackend, SecretStore};
use mlaser_plugin_onshape::{
    DEFAULT_API_VERSION, DEFAULT_BASE_URL, DocFilter, DocumentDetail, DocumentItem, ElementInfo,
    FaceSelectionMode, OnshapeAuthMode, OnshapeClientBuilder, OnshapeCredentialStore,
    OnshapeCredentials, OnshapePartPreview, OnshapeResourceRef, OnshapeService, OnshapeSessionInfo,
    OnshapeWorkerEvent, OnshapeWorkerHandle, OnshapeWorkerRequest, OnshapeWorkspaceAction,
    OnshapeWorkspaceState, PartSummary, VersionInfo, WorkspaceInfo, WvmType,
    parse_document_url_with_options,
};
use mlaser_services::config::ConfigService;
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::f64::consts::TAU;
use std::path::PathBuf;
use std::sync::Arc;

/// Pure in-memory `KeyringBackend` used for ephemeral/headless test runs so unit tests never
/// pollute `~/.config/mlaser/` or the host OS keyring.
#[derive(Default)]
struct InMemoryKeyringBackend {
    map: Mutex<BTreeMap<(String, String), String>>,
}

impl KeyringBackend for InMemoryKeyringBackend {
    fn get_password(&self, service: &str, name: &str) -> Result<Option<String>, String> {
        Ok(self
            .map
            .lock()
            .get(&(service.to_string(), name.to_string()))
            .cloned())
    }

    fn set_password(&self, service: &str, name: &str, value: &str) -> Result<(), String> {
        self.map
            .lock()
            .insert((service.to_string(), name.to_string()), value.to_string());
        Ok(())
    }

    fn delete_password(&self, service: &str, name: &str) -> Result<(), String> {
        self.map
            .lock()
            .remove(&(service.to_string(), name.to_string()));
        Ok(())
    }
}

/// Resolve the default desktop configuration directory (`~/.config/mlaser` on Unix,
/// `%APPDATA%/mlaser` on Windows).
pub fn default_config_dir() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("mlaser");
    }
    #[cfg(windows)]
    if let Some(appdata) = std::env::var_os("APPDATA")
        && !appdata.is_empty()
    {
        return PathBuf::from(appdata).join("mlaser");
    }
    if let Some(home) = std::env::var_os("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home).join(".config").join("mlaser");
    }
    PathBuf::from(".mlaser")
}

/// Open persistent desktop `SecretStore` (OS keyring + atomic `0600` file fallback) and
/// `ConfigService` backed by `<config_dir>/onshape_config.json`.
pub fn open_persistent_onshape_stores() -> (Arc<SecretStore>, ConfigService, PathBuf) {
    let dir = default_config_dir();
    let _ = std::fs::create_dir_all(&dir);
    let secrets = Arc::new(SecretStore::new(dir.join("secrets.json"), true));
    let cfg_path = dir.join("onshape_config.json");
    let mut cfg = ConfigService::new("params");
    cfg.register_onshape_defaults();
    if cfg_path.exists() {
        let _ = cfg.load_json(&cfg_path);
    }
    (secrets, cfg, cfg_path)
}

/// Create an isolated in-memory `SecretStore` so headless tests never touch `~/.config`.
pub fn create_ephemeral_secret_store() -> Arc<SecretStore> {
    let backend = Arc::new(InMemoryKeyringBackend::default());
    Arc::new(SecretStore::with_keyring_backend(
        std::env::temp_dir().join("mlaser-ephemeral-unused-secrets.json"),
        backend,
    ))
}

/// Actions bubbled from the Onshape login/browser UI back to `MlaserApp`.
#[derive(Debug, Clone)]
pub enum OnshapeUiAction {
    TransitionModal(ActiveModal),
    CloseModal,
    AddToNesting {
        preview: Box<OnshapePartPreview>,
        quantity: usize,
        allow_rotations: bool,
    },
    CopyToMain {
        preview: Box<OnshapePartPreview>,
    },
    Log(String),
}

/// Complete UI state for the Onshape one-time login, REST v6 file browser, and
/// automatic largest-face clean DXF preview.
pub struct OnshapeUiState {
    cred_store: OnshapeCredentialStore,
    config_service: ConfigService,
    config_path: Option<PathBuf>,
    allow_insecure_localhost: bool,
    default_base_url: String,
    service: OnshapeService,
    worker: Option<OnshapeWorkerHandle>,

    pub workspace: OnshapeWorkspaceState,
    pub signed_in: bool,

    // One-time login form state
    pub login_access_key: String,
    pub login_secret_key: String,
    pub login_base_url: String,
    pub login_auth_mode: OnshapeAuthMode,
    pub login_error: Option<String>,
    pub login_busy: bool,
    pub show_advanced: bool,

    // File browser state
    pub doc_filter: DocFilter,
    pub search_query: String,
    pub url_input: String,
    pub documents: Vec<DocumentItem>,
    pub next_offset: Option<usize>,
    pub documents_loaded: bool,
    pub documents_loading: bool,

    pub open_doc: Option<DocumentDetail>,
    pub workspaces: Vec<WorkspaceInfo>,
    pub versions: Vec<VersionInfo>,
    pub active_wvm_key: String,
    pub elements: Vec<ElementInfo>,
    pub active_element_id: String,
    pub parts: Vec<PartSummary>,
    pub selected_part_id: Option<String>,
    pending_direct_resource: Option<OnshapeResourceRef>,

    // Preview & import controls
    pub preview: Option<OnshapePartPreview>,
    pub preview_loading: bool,
    preview_req_seq: u64,
    pending_preview_req: Option<u64>,
    pub show_shaded_view: bool,
    shaded_tex: Option<(String, egui::TextureHandle)>,
    pub import_qty: usize,
    pub allow_rotations: bool,

    pub error_banner: Option<String>,
    pending_transition: Option<ActiveModal>,
    pending_logs: Vec<String>,
}

impl OnshapeUiState {
    pub fn new(
        secret_store: Option<Arc<SecretStore>>,
        config_service: Option<ConfigService>,
        config_path: Option<PathBuf>,
        allow_insecure_localhost: bool,
        default_base_url: Option<String>,
    ) -> Self {
        let secrets = secret_store.unwrap_or_else(create_ephemeral_secret_store);
        let cred_store = OnshapeCredentialStore::new(secrets);
        let mut cfg = config_service.unwrap_or_else(|| ConfigService::new("params"));
        cfg.register_onshape_defaults();

        let base_url = default_base_url
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_string());

        let service = OnshapeService::new();
        let mut workspace = OnshapeWorkspaceState::default();
        let mut signed_in = false;

        // Auto-restore saved one-time credentials on startup.
        if cred_store.has_saved_credentials()
            && let Some(creds) = cred_store.load(&cfg)
            && let Ok(client) = OnshapeClientBuilder::new(creds)
                .allow_insecure_localhost_for_tests(allow_insecure_localhost)
                .build()
        {
            service.set_client(Some(client));
            signed_in = true;
            if let Some((name, email)) = cred_store.saved_session_label(&cfg) {
                workspace.apply(OnshapeWorkspaceAction::SetSession(Some(
                    OnshapeSessionInfo {
                        user_id: String::new(),
                        name,
                        email,
                        company_name: String::new(),
                    },
                )));
            } else {
                workspace.connected = true;
                workspace.status_message = "Connected (saved credentials)".to_string();
            }
        }

        Self {
            cred_store,
            config_service: cfg,
            config_path,
            allow_insecure_localhost,
            default_base_url: base_url.clone(),
            service,
            worker: None,
            workspace,
            signed_in,
            login_access_key: String::new(),
            login_secret_key: String::new(),
            login_base_url: base_url,
            login_auth_mode: OnshapeAuthMode::HmacSha256,
            login_error: None,
            login_busy: false,
            show_advanced: false,
            doc_filter: DocFilter::Recent,
            search_query: String::new(),
            url_input: String::new(),
            documents: Vec::new(),
            next_offset: None,
            documents_loaded: false,
            documents_loading: false,
            open_doc: None,
            workspaces: Vec::new(),
            versions: Vec::new(),
            active_wvm_key: String::new(),
            elements: Vec::new(),
            active_element_id: String::new(),
            parts: Vec::new(),
            selected_part_id: None,
            pending_direct_resource: None,
            preview: None,
            preview_loading: false,
            preview_req_seq: 0,
            pending_preview_req: None,
            show_shaded_view: false,
            shaded_tex: None,
            import_qty: 1,
            allow_rotations: true,
            error_banner: None,
            pending_transition: None,
            pending_logs: Vec::new(),
        }
    }

    fn ensure_worker(&mut self) -> &OnshapeWorkerHandle {
        if self.worker.is_none() {
            self.worker = Some(self.service.start_worker());
        }
        self.worker.as_ref().expect("worker initialized")
    }

    fn persist_config(&self) {
        if let Some(ref path) = self.config_path {
            let _ = self.config_service.save_json(path);
        }
    }

    pub fn is_signed_in(&self) -> bool {
        self.signed_in && self.service.has_client()
    }

    pub fn has_saved_credentials(&self) -> bool {
        self.cred_store.has_saved_credentials()
    }

    pub fn signed_in_label(&self) -> String {
        if let Some(ref s) = self.workspace.session {
            s.display_label()
        } else if self.is_signed_in() {
            "Connected".to_string()
        } else {
            "Not signed in".to_string()
        }
    }

    pub fn config_service(&self) -> &ConfigService {
        &self.config_service
    }

    /// Entry point for `"Import from Onshape…"`: skips login when credentials are already saved.
    pub fn open_import_flow(&mut self) -> ActiveModal {
        if !self.is_signed_in()
            && self.cred_store.has_saved_credentials()
            && let Some(creds) = self.cred_store.load(&self.config_service)
            && let Ok(client) = OnshapeClientBuilder::new(creds)
                .allow_insecure_localhost_for_tests(self.allow_insecure_localhost)
                .build()
        {
            self.service.set_client(Some(client));
            self.signed_in = true;
            if let Some((name, email)) = self.cred_store.saved_session_label(&self.config_service) {
                self.workspace
                    .apply(OnshapeWorkspaceAction::SetSession(Some(
                        OnshapeSessionInfo {
                            user_id: String::new(),
                            name,
                            email,
                            company_name: String::new(),
                        },
                    )));
            }
        }

        if self.is_signed_in() {
            if !self.documents_loaded && !self.documents_loading && self.open_doc.is_none() {
                self.request_list_documents(false);
            }
            ActiveModal::OnshapeBrowser
        } else {
            self.login_error = None;
            ActiveModal::OnshapeLogin
        }
    }

    pub fn request_list_documents(&mut self, append: bool) {
        let offset = if append {
            self.next_offset.unwrap_or(0)
        } else {
            0
        };
        let filter = self.doc_filter;
        let query = self.search_query.clone();
        self.documents_loading = true;
        self.error_banner = None;
        self.ensure_worker()
            .send(OnshapeWorkerRequest::ListDocuments {
                filter,
                query,
                offset,
                limit: 20,
                append,
            });
    }

    pub fn request_open_document(&mut self, document_id: String) {
        self.open_doc = None;
        self.workspaces.clear();
        self.versions.clear();
        self.active_wvm_key.clear();
        self.elements.clear();
        self.active_element_id.clear();
        self.parts.clear();
        self.selected_part_id = None;
        self.preview = None;
        self.preview_loading = false;
        self.shaded_tex = None;
        self.error_banner = None;
        self.ensure_worker()
            .send(OnshapeWorkerRequest::OpenDocument { document_id });
    }

    fn current_wvm(&self) -> Option<(WvmType, String)> {
        if let Some(id) = self.active_wvm_key.strip_prefix("w:") {
            return Some((WvmType::Workspace, id.to_string()));
        }
        if let Some(id) = self.active_wvm_key.strip_prefix("v:") {
            return Some((WvmType::Version, id.to_string()));
        }
        if let Some(id) = self.active_wvm_key.strip_prefix("m:") {
            return Some((WvmType::Microversion, id.to_string()));
        }
        None
    }

    fn current_resource(&self, element_id: &str) -> Option<OnshapeResourceRef> {
        let doc = self.open_doc.as_ref()?;
        let (wvm_type, wvm_id) = self.current_wvm()?;
        let mut res = OnshapeResourceRef::new(&doc.id, wvm_type, wvm_id, element_id);
        if let Some(ref direct) = self.pending_direct_resource
            && direct.document_id == doc.id
            && !direct.configuration.is_empty()
        {
            res.configuration = direct.configuration.clone();
            res.link_document_id = direct.link_document_id.clone();
        }
        Some(res)
    }

    fn request_list_elements(&mut self) {
        let Some(doc) = self.open_doc.as_ref() else {
            return;
        };
        let Some((wvm_type, wvm_id)) = self.current_wvm() else {
            return;
        };
        let res = OnshapeResourceRef::new(&doc.id, wvm_type, wvm_id, "");
        self.elements.clear();
        self.active_element_id.clear();
        self.parts.clear();
        self.selected_part_id = None;
        self.preview = None;
        self.shaded_tex = None;
        self.ensure_worker()
            .send(OnshapeWorkerRequest::ListElements { resource: res });
    }

    fn request_list_parts(&mut self, element_id: String) {
        let Some(res) = self.current_resource(&element_id) else {
            return;
        };
        self.active_element_id = element_id;
        self.parts.clear();
        self.selected_part_id = None;
        self.preview = None;
        self.preview_loading = false;
        self.shaded_tex = None;
        self.workspace.active_resource = Some(res.clone());
        self.ensure_worker()
            .send(OnshapeWorkerRequest::ListParts { resource: res });
    }

    /// Trigger immediate automatic largest-surface-area clean DXF preview for `part`.
    pub fn select_part_and_preview(&mut self, part: PartSummary) {
        if !part.is_solid {
            self.error_banner = Some(format!(
                "'{}' is not a SOLID body (sheet/wire/mesh parts cannot be laser-cut).",
                part.name
            ));
            return;
        }
        let Some(res) = self.current_resource(&self.active_element_id) else {
            return;
        };
        self.selected_part_id = Some(part.part_id.clone());
        self.shaded_tex = None;
        self.show_shaded_view = false;
        self.error_banner = None;

        // Instant LRU cache hit check before spawning HTTP work.
        let face_mode = FaceSelectionMode::LargestFace;
        if let Some(hit) = self.service.cached_preview(&res, &part.part_id, &face_mode) {
            self.preview = Some(hit);
            self.preview_loading = false;
            self.pending_preview_req = None;
            return;
        }

        self.preview_req_seq = self.preview_req_seq.wrapping_add(1);
        let req_id = self.preview_req_seq;
        self.pending_preview_req = Some(req_id);
        self.preview_loading = true;
        self.preview = None;
        self.ensure_worker()
            .send(OnshapeWorkerRequest::FetchPreview {
                request_id: req_id,
                resource: res,
                part,
                face_mode,
                fetch_thumbnail: true,
            });
    }

    fn sign_out(&mut self) -> Vec<OnshapeUiAction> {
        let _ = self.cred_store.sign_out(&mut self.config_service);
        self.persist_config();
        self.service.clear_client();
        if let Some(ref w) = self.worker {
            w.send(OnshapeWorkerRequest::SignOut);
        }
        self.signed_in = false;
        self.workspace
            .apply(OnshapeWorkspaceAction::SetSession(None));
        self.documents.clear();
        self.next_offset = None;
        self.documents_loaded = false;
        self.documents_loading = false;
        self.open_doc = None;
        self.workspaces.clear();
        self.versions.clear();
        self.active_wvm_key.clear();
        self.elements.clear();
        self.active_element_id.clear();
        self.parts.clear();
        self.selected_part_id = None;
        self.preview = None;
        self.preview_loading = false;
        self.shaded_tex = None;
        self.error_banner = None;
        self.login_error = None;
        self.login_secret_key.clear();
        vec![
            OnshapeUiAction::Log("Signed out of Onshape; saved API keys cleared.".to_string()),
            OnshapeUiAction::TransitionModal(ActiveModal::OnshapeLogin),
        ]
    }

    fn submit_login(&mut self) {
        let ak = self.login_access_key.trim().to_string();
        let sk = self.login_secret_key.trim().to_string();
        if ak.is_empty() || sk.is_empty() {
            self.login_error = Some("Access Key and Secret Key are both required.".to_string());
            return;
        }
        let base_url = if self.login_base_url.trim().is_empty() {
            self.default_base_url.clone()
        } else {
            self.login_base_url.trim().to_string()
        };
        let creds = OnshapeCredentials::new(ak, sk)
            .with_base_url(base_url)
            .with_api_version(DEFAULT_API_VERSION)
            .with_auth_mode(self.login_auth_mode);
        let allow_localhost = self.allow_insecure_localhost;
        self.login_busy = true;
        self.login_error = None;
        self.ensure_worker()
            .send(OnshapeWorkerRequest::VerifyLogin {
                creds,
                allow_localhost,
            });
    }

    fn go_to_url(&mut self) {
        let raw = self.url_input.trim().to_string();
        if raw.is_empty() {
            return;
        }
        match parse_document_url_with_options(&raw, self.allow_insecure_localhost) {
            Ok(parsed) => {
                let doc_id = parsed.document_id.clone();
                self.pending_direct_resource = Some(parsed);
                self.request_open_document(doc_id);
            }
            Err(e) => {
                self.error_banner = Some(format!("Invalid Onshape URL: {e}"));
            }
        }
    }

    /// Poll background worker events and emit modal transitions / logs.
    pub fn poll_worker(&mut self) -> Vec<OnshapeUiAction> {
        let mut actions = Vec::new();
        if let Some(modal) = self.pending_transition.take() {
            actions.push(OnshapeUiAction::TransitionModal(modal));
        }
        for log in self.pending_logs.drain(..) {
            actions.push(OnshapeUiAction::Log(log));
        }
        let events = match self.worker.as_ref() {
            Some(w) => w.poll_events(),
            None => return actions,
        };
        for evt in events {
            match evt {
                OnshapeWorkerEvent::LoginVerified { session, creds } => {
                    self.login_busy = false;
                    self.login_error = None;
                    if let Err(e) = self.cred_store.save(&creds, &mut self.config_service) {
                        self.login_error = Some(format!("Failed to save credentials: {e}"));
                        continue;
                    }
                    let _ = self
                        .cred_store
                        .save_session_metadata(&session, &mut self.config_service);
                    self.persist_config();
                    self.signed_in = true;
                    self.login_secret_key.clear();
                    let label = session.display_label();
                    self.workspace
                        .apply(OnshapeWorkspaceAction::SetSession(Some(session)));
                    actions.push(OnshapeUiAction::Log(format!(
                        "Onshape signed in as {label} (credentials saved for future sessions)."
                    )));
                    actions.push(OnshapeUiAction::TransitionModal(
                        ActiveModal::OnshapeBrowser,
                    ));
                    self.request_list_documents(false);
                }
                OnshapeWorkerEvent::LoginFailed { message } => {
                    self.login_busy = false;
                    self.login_error = Some(message);
                }
                OnshapeWorkerEvent::SignedOut => {
                    self.signed_in = false;
                }
                OnshapeWorkerEvent::DocumentsLoaded { page, append } => {
                    self.documents_loading = false;
                    self.documents_loaded = true;
                    if append {
                        self.documents.extend(page.items);
                    } else {
                        self.documents = page.items;
                    }
                    self.next_offset = page.next_offset;
                }
                OnshapeWorkerEvent::DocumentOpened {
                    detail,
                    workspaces,
                    versions,
                } => {
                    let chosen_key = if let Some(ref direct) = self.pending_direct_resource
                        && direct.document_id == detail.id
                        && !direct.wvm_id.is_empty()
                    {
                        format!("{}:{}", direct.wvm_type.as_str(), direct.wvm_id)
                    } else if !detail.default_workspace_id.is_empty() {
                        format!("w:{}", detail.default_workspace_id)
                    } else if let Some(ws) = workspaces.first() {
                        format!("w:{}", ws.id)
                    } else if let Some(ver) = versions.first() {
                        format!("v:{}", ver.id)
                    } else {
                        String::new()
                    };
                    self.workspace.document_name = detail.name.clone();
                    self.open_doc = Some(detail);
                    self.workspaces = workspaces;
                    self.versions = versions;
                    self.active_wvm_key = chosen_key;
                    if !self.active_wvm_key.is_empty() {
                        self.request_list_elements();
                    }
                }
                OnshapeWorkerEvent::ElementsLoaded { elements, .. } => {
                    let direct_eid = self
                        .pending_direct_resource
                        .as_ref()
                        .filter(|d| !d.element_id.is_empty())
                        .map(|d| d.element_id.clone());
                    let chosen_eid = direct_eid
                        .filter(|eid| elements.iter().any(|e| e.id == *eid))
                        .or_else(|| {
                            elements
                                .iter()
                                .find(|e| e.element_type.eq_ignore_ascii_case("PARTSTUDIO"))
                                .map(|e| e.id.clone())
                        });
                    self.elements = elements;
                    if let Some(eid) = chosen_eid {
                        self.request_list_parts(eid);
                    }
                }
                OnshapeWorkerEvent::PartsLoaded { parts, .. } => {
                    let direct_pid = self.pending_direct_resource.take().and_then(|d| d.part_id);
                    self.workspace.parts = parts.clone();
                    self.parts = parts;
                    if let Some(pid) = direct_pid
                        && let Some(part) = self.parts.iter().find(|p| p.part_id == pid).cloned()
                    {
                        self.select_part_and_preview(part);
                    }
                }
                OnshapeWorkerEvent::PreviewReady {
                    request_id,
                    preview,
                } => {
                    if self.pending_preview_req.is_some_and(|p| p > request_id) {
                        continue;
                    }
                    self.preview_loading = false;
                    self.pending_preview_req = None;
                    self.shaded_tex = None;
                    self.workspace.active_preview = Some((*preview).clone());
                    self.preview = Some(*preview);
                }
                OnshapeWorkerEvent::DxfExported { path, .. } => {
                    actions.push(OnshapeUiAction::Log(format!(
                        "Exported clean Onshape DXF to {}",
                        path.display()
                    )));
                }
                OnshapeWorkerEvent::Error { context, message } => {
                    self.documents_loading = false;
                    self.preview_loading = false;
                    self.error_banner = Some(format!("{context}: {message}"));
                }
            }
        }
        actions
    }

    /// Render the One-Time Setup Login Modal (`ActiveModal::OnshapeLogin`).
    pub fn show_login_modal(&mut self, ctx: &egui::Context) -> (bool, Vec<OnshapeUiAction>) {
        let mut open = true;
        let mut actions = Vec::new();
        egui::Window::new("Onshape Sign In (One-Time Setup)")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
            .default_size(vec2(440.0, 320.0))
            .open(&mut open)
            .show(ctx, |ui| {
                ui.label(
                    "Connect your Onshape account once. Credentials are stored securely in the OS \
                     keyring (or atomic 0600 fallback) so future Nesting imports skip login.",
                );
                ui.add_space(8.0);

                egui::Grid::new("onshape_login_grid")
                    .num_columns(2)
                    .spacing(vec2(10.0, 8.0))
                    .show(ui, |ui| {
                        ui.label("Access Key:");
                        let ak = ui.add(
                            egui::TextEdit::singleline(&mut self.login_access_key)
                                .hint_text("Onshape API Access Key")
                                .desired_width(260.0),
                        );
                        ak.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Access Key"));
                        ui.end_row();

                        ui.label("Secret Key:");
                        let sk = ui.add(
                            egui::TextEdit::singleline(&mut self.login_secret_key)
                                .password(true)
                                .hint_text("Onshape API Secret Key")
                                .desired_width(260.0),
                        );
                        sk.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Secret Key"));
                        ui.end_row();
                    });

                ui.add_space(6.0);
                egui::CollapsingHeader::new("Advanced")
                    .default_open(self.show_advanced)
                    .show(ui, |ui| {
                        egui::Grid::new("onshape_login_adv_grid")
                            .num_columns(2)
                            .spacing(vec2(10.0, 6.0))
                            .show(ui, |ui| {
                                ui.label("Base URL:");
                                let bu = ui.add(
                                    egui::TextEdit::singleline(&mut self.login_base_url)
                                        .desired_width(240.0),
                                );
                                bu.widget_info(|| {
                                    WidgetInfo::labeled(Role::TextInput, true, "Base URL")
                                });
                                ui.end_row();

                                ui.label("Auth Mode:");
                                let combo = egui::ComboBox::from_id_salt("onshape_auth_mode_combo")
                                    .selected_text(match self.login_auth_mode {
                                        OnshapeAuthMode::HmacSha256 => "HMAC-SHA256 (Recommended)",
                                        OnshapeAuthMode::Basic => "Basic",
                                    })
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(
                                            &mut self.login_auth_mode,
                                            OnshapeAuthMode::HmacSha256,
                                            "HMAC-SHA256 (Recommended)",
                                        );
                                        ui.selectable_value(
                                            &mut self.login_auth_mode,
                                            OnshapeAuthMode::Basic,
                                            "Basic",
                                        );
                                    });
                                combo.response.widget_info(|| {
                                    WidgetInfo::labeled(Role::ComboBox, true, "Auth Mode")
                                });
                                ui.end_row();
                            });
                    });

                if let Some(ref err) = self.login_error {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(err)
                            .color(Color32::from_rgb(0xEF, 0x53, 0x50))
                            .small(),
                    );
                }

                ui.add_space(10.0);
                ui.separator();
                ui.horizontal(|ui| {
                    if self.login_busy {
                        ui.spinner();
                        ui.label("Verifying credentials…");
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let btn = egui::Button::new(RichText::new("Sign In & Connect").strong());
                        let resp = ui.add_enabled(!self.login_busy, btn);
                        resp.widget_info(|| {
                            WidgetInfo::labeled(Role::Button, !self.login_busy, "Sign In & Connect")
                        });
                        if resp.clicked() {
                            self.submit_login();
                        }
                        if ui.button("Cancel").clicked() {
                            actions.push(OnshapeUiAction::CloseModal);
                        }
                    });
                });
            });
        (open, actions)
    }

    /// Render the Onshape File Browser Modal (`ActiveModal::OnshapeBrowser`).
    pub fn show_browser_modal(&mut self, ctx: &egui::Context) -> (bool, Vec<OnshapeUiAction>) {
        let mut open = true;
        let mut actions = Vec::new();
        egui::Window::new("Import from Onshape — File Browser & Clean DXF Preview")
            .collapsible(false)
            .resizable(true)
            .default_size(vec2(960.0, 620.0))
            .open(&mut open)
            .show(ctx, |ui| {
                actions.extend(self.show_browser_contents(ui, ctx));
            });
        (open, actions)
    }

    /// Render the inline Onshape view inside Nesting's `Onshape` tab (`sub_tab == 2`).
    pub fn show_inline_panel(&mut self, ui: &mut egui::Ui) -> Vec<OnshapeUiAction> {
        let ctx = ui.ctx().clone();
        if !self.is_signed_in() {
            let mut actions = Vec::new();
            ui.heading("Onshape CAD Import");
            ui.label(
                "One-time setup required. Sign in once with your Onshape API keys to browse \
                 documents and automatically import clean largest-face DXF profiles into Nesting.",
            );
            ui.add_space(6.0);
            let btn = ui.button("Import from Onshape…");
            btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Import from Onshape…"));
            if btn.clicked() {
                let target = self.open_import_flow();
                actions.push(OnshapeUiAction::TransitionModal(target));
            }
            return actions;
        }
        if !self.documents_loaded && !self.documents_loading && self.open_doc.is_none() {
            self.request_list_documents(false);
        }
        self.show_browser_contents(ui, &ctx)
    }

    fn show_browser_contents(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
    ) -> Vec<OnshapeUiAction> {
        let mut actions = Vec::new();

        // Top bar: account badge, sign out, filter tabs, search, paste URL
        ui.horizontal_wrapped(|ui| {
            egui::Frame::new()
                .fill(Color32::from_rgb(0x1B, 0x5E, 0x20))
                .corner_radius(CornerRadius::same(4))
                .inner_margin(egui::Margin::symmetric(8, 3))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(format!("Signed in: {}", self.signed_in_label()))
                            .small()
                            .strong()
                            .color(Color32::WHITE),
                    );
                });
            let so_btn = ui.button("Sign Out");
            so_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Sign Out"));
            if so_btn.clicked() {
                actions.extend(self.sign_out());
                return;
            }
            ui.separator();
            ui.label("Paste URL:");
            let url_edit = ui.add(
                egui::TextEdit::singleline(&mut self.url_input)
                    .hint_text("https://cad.onshape.com/documents/…")
                    .desired_width(240.0),
            );
            url_edit.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Paste URL"));
            if ui.button("Go").clicked() {
                self.go_to_url();
            }
        });

        ui.horizontal_wrapped(|ui| {
            for filter in DocFilter::ALL {
                if ui
                    .selectable_label(self.doc_filter == filter, filter.label())
                    .clicked()
                    && self.doc_filter != filter
                {
                    self.doc_filter = filter;
                    self.open_doc = None;
                    self.request_list_documents(false);
                }
            }
            ui.separator();
            let search = ui.add(
                egui::TextEdit::singleline(&mut self.search_query)
                    .hint_text("Search documents…")
                    .desired_width(160.0),
            );
            search.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Search documents"));
            if ui.button("Search").clicked() || ui.button("Refresh").clicked() {
                self.open_doc = None;
                self.request_list_documents(false);
            }
        });

        if let Some(ref err) = self.error_banner {
            ui.label(
                RichText::new(err)
                    .small()
                    .color(Color32::from_rgb(0xEF, 0x53, 0x50)),
            );
        }
        ui.separator();

        let total_w = ui.available_width();
        let left_w = (total_w * 0.42).clamp(260.0, 400.0);
        let pane_h = ui.available_height().max(320.0);

        ui.horizontal_top(|ui| {
            // Left pane: Document / Part Studio / Part Browser
            ui.vertical(|ui| {
                ui.set_width(left_w);
                ui.set_min_height(pane_h);
                self.show_left_browser_pane(ui);
            });
            ui.separator();
            // Right pane: Automatic Clean Largest-Face DXF Preview
            ui.vertical(|ui| {
                ui.set_min_height(pane_h);
                actions.extend(self.show_right_preview_pane(ui, ctx));
            });
        });

        actions
    }

    fn show_left_browser_pane(&mut self, ui: &mut egui::Ui) {
        if let Some(doc) = self.open_doc.clone() {
            ui.horizontal_wrapped(|ui| {
                if ui.button("< All Documents").clicked() {
                    self.open_doc = None;
                    self.parts.clear();
                    self.elements.clear();
                    self.selected_part_id = None;
                    self.preview = None;
                    self.shaded_tex = None;
                    return;
                }
                ui.label(RichText::new(format!("/ {}", doc.name)).strong());
            });

            // Workspace / Version dropdown
            let mut wvm_changed = false;
            let current_wvm_label = self
                .workspaces
                .iter()
                .find(|w| format!("w:{}", w.id) == self.active_wvm_key)
                .map(|w| format!("Workspace: {}", w.name))
                .or_else(|| {
                    self.versions
                        .iter()
                        .find(|v| format!("v:{}", v.id) == self.active_wvm_key)
                        .map(|v| format!("Version: {}", v.name))
                })
                .unwrap_or_else(|| self.active_wvm_key.clone());

            egui::ComboBox::from_id_salt("onshape_wvm_selector")
                .selected_text(current_wvm_label)
                .show_ui(ui, |ui| {
                    for w in &self.workspaces {
                        let key = format!("w:{}", w.id);
                        if ui
                            .selectable_label(
                                self.active_wvm_key == key,
                                format!("Workspace: {}", w.name),
                            )
                            .clicked()
                            && self.active_wvm_key != key
                        {
                            self.active_wvm_key = key;
                            wvm_changed = true;
                        }
                    }
                    for v in &self.versions {
                        let key = format!("v:{}", v.id);
                        if ui
                            .selectable_label(
                                self.active_wvm_key == key,
                                format!("Version: {}", v.name),
                            )
                            .clicked()
                            && self.active_wvm_key != key
                        {
                            self.active_wvm_key = key;
                            wvm_changed = true;
                        }
                    }
                });
            if wvm_changed {
                self.request_list_elements();
            }

            ui.separator();
            ui.strong("Part Studios");
            let mut picked_element: Option<String> = None;
            ui.horizontal_wrapped(|ui| {
                let studios: Vec<&ElementInfo> = self
                    .elements
                    .iter()
                    .filter(|e| e.element_type.eq_ignore_ascii_case("PARTSTUDIO"))
                    .collect();
                if studios.is_empty() {
                    ui.label(RichText::new("Loading Part Studios…").small().weak());
                } else {
                    for el in studios {
                        if ui
                            .selectable_label(self.active_element_id == el.id, &el.name)
                            .clicked()
                            && self.active_element_id != el.id
                        {
                            picked_element = Some(el.id.clone());
                        }
                    }
                }
            });
            if let Some(eid) = picked_element {
                self.request_list_parts(eid);
            }

            ui.separator();
            ui.strong("Parts (click to extract largest clean face)");
            let mut picked_part: Option<PartSummary> = None;
            egui::ScrollArea::vertical()
                .id_salt("onshape_parts_scroll")
                .max_height(340.0)
                .show(ui, |ui| {
                    if self.parts.is_empty() {
                        ui.label(RichText::new("No parts loaded yet.").small().weak());
                    }
                    for part in &self.parts {
                        let selected = self.selected_part_id.as_deref() == Some(&part.part_id);
                        let badge = if part.is_solid { "SOLID" } else { "NON-SOLID" };
                        let mat = part.material.as_deref().unwrap_or("Unspecified material");
                        let label = format!("[{badge}] {} — {mat}", part.name);
                        let resp = ui.selectable_label(selected, label);
                        if resp.clicked() {
                            picked_part = Some(part.clone());
                        }
                    }
                });
            if let Some(p) = picked_part {
                self.select_part_and_preview(p);
            }
        } else {
            ui.horizontal(|ui| {
                ui.strong("Documents");
                if self.documents_loading {
                    ui.spinner();
                }
            });
            let mut picked_doc_id: Option<String> = None;
            egui::ScrollArea::vertical()
                .id_salt("onshape_docs_scroll")
                .max_height(380.0)
                .show(ui, |ui| {
                    if self.documents.is_empty() && !self.documents_loading {
                        ui.label(RichText::new("No documents found.").small().weak());
                    }
                    for item in &self.documents {
                        egui::Frame::group(ui.style()).show(ui, |ui| {
                            let resp =
                                ui.selectable_label(false, RichText::new(&item.name).strong());
                            if resp.clicked() {
                                picked_doc_id = Some(item.id.clone());
                            }
                            let owner = if item.owner_name.is_empty() {
                                "Onshape"
                            } else {
                                &item.owner_name
                            };
                            ui.label(RichText::new(format!("Owner: {owner}")).small().weak());
                        });
                    }
                });
            if self.next_offset.is_some()
                && !self.documents_loading
                && ui.button("Load More…").clicked()
            {
                self.request_list_documents(true);
            }
            if let Some(doc_id) = picked_doc_id {
                self.request_open_document(doc_id);
            }
        }
    }

    fn show_right_preview_pane(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &egui::Context,
    ) -> Vec<OnshapeUiAction> {
        let mut actions = Vec::new();
        ui.strong("Automatic Clean Largest-Face DXF Preview");

        if self.preview_loading {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Extracting largest surface-area planar face & sanitizing DXF…");
            });
            return actions;
        }

        let Some(preview) = self.preview.clone() else {
            ui.label(
                RichText::new(
                    "Select a SOLID part on the left. mlaser will automatically select the \
                     largest surface-area planar face with zero center marks or extra drafting features.",
                )
                .weak(),
            );
            return actions;
        };

        // Optional toggle between default 2D vector cut profile and shaded thumbnail
        if preview.shaded_png.is_some() {
            ui.horizontal(|ui| {
                if ui
                    .selectable_label(!self.show_shaded_view, "2D Cut Profile")
                    .clicked()
                {
                    self.show_shaded_view = false;
                }
                if ui
                    .selectable_label(self.show_shaded_view, "Shaded View")
                    .clicked()
                {
                    self.show_shaded_view = true;
                }
            });
        }

        if self.show_shaded_view
            && let Some(ref png_bytes) = preview.shaded_png
        {
            let key = format!(
                "{}:{}",
                preview.resource.stable_key(&preview.part_summary.part_id),
                preview.profile.chosen_face_id
            );
            if self.shaded_tex.as_ref().is_none_or(|(k, _)| k != &key) {
                if let Ok(pixmap) = tiny_skia::Pixmap::decode_png(png_bytes) {
                    let w = pixmap.width() as usize;
                    let h = pixmap.height() as usize;
                    // tiny-skia stores premultiplied RGBA; convert to straight RGBA.
                    let mut rgba = Vec::with_capacity(w * h * 4);
                    for px in pixmap.pixels() {
                        let c = px.demultiply();
                        rgba.push(c.red());
                        rgba.push(c.green());
                        rgba.push(c.blue());
                        rgba.push(c.alpha());
                    }
                    let img = egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba);
                    let tex = ctx.load_texture(
                        format!("onshape_shaded_{key}"),
                        img,
                        egui::TextureOptions::LINEAR,
                    );
                    self.shaded_tex = Some((key.clone(), tex));
                }
            }
            if let Some((_, ref tex)) = self.shaded_tex {
                ui.image(egui::load::SizedTexture::new(tex.id(), vec2(260.0, 200.0)));
            } else {
                ui.label(
                    RichText::new(format!(
                        "Shaded PNG received ({} bytes) — showing clean 2D vector profile instead.",
                        png_bytes.len()
                    ))
                    .small()
                    .weak(),
                );
                draw_clean_profile_preview(
                    ui,
                    &preview.model_part,
                    &preview.part_summary.name,
                    preview.profile.width_mm,
                    preview.profile.height_mm,
                );
            }
        } else {
            draw_clean_profile_preview(
                ui,
                &preview.model_part,
                &preview.part_summary.name,
                preview.profile.width_mm,
                preview.profile.height_mm,
            );
        }

        ui.add_space(6.0);
        // Verification badges
        ui.horizontal_wrapped(|ui| {
            badge(
                ui,
                "Largest Surface-Area Planar Face Selected",
                Color32::from_rgb(0x15, 0x65, 0xC0),
                Color32::WHITE,
            );
            if preview.feature_free_verified {
                badge(
                    ui,
                    "Clean Cut DXF · 0 Center Marks / Extra Features",
                    Color32::from_rgb(0x1B, 0x5E, 0x20),
                    Color32::WHITE,
                );
            } else {
                badge(
                    ui,
                    &format!(
                        "Sanitized ({} stripped)",
                        preview.sanitize_report.total_stripped()
                    ),
                    Color32::from_rgb(0xE6, 0x9F, 0x00),
                    Color32::BLACK,
                );
            }
        });

        let thickness_str = preview
            .detected_thickness_mm
            .map(|t| format!("{t:.2} mm ({})", preview.thickness_source.label()))
            .unwrap_or_else(|| "Unknown".to_string());
        let mat = if preview.material_label.is_empty() {
            "Unspecified"
        } else {
            &preview.material_label
        };

        egui::Grid::new("onshape_preview_meta_grid")
            .num_columns(2)
            .spacing(vec2(12.0, 3.0))
            .show(ui, |ui| {
                ui.label("Part:");
                ui.label(RichText::new(&preview.part_summary.name).strong());
                ui.end_row();
                ui.label("Selected face:");
                ui.label(format!(
                    "{} ({:.1} mm²)",
                    preview.profile.chosen_face_id, preview.profile.face_area_mm2
                ));
                ui.end_row();
                ui.label("Dimensions:");
                ui.label(format!(
                    "{:.2} × {:.2} mm · {} hole(s)",
                    preview.profile.width_mm, preview.profile.height_mm, preview.profile.hole_count
                ));
                ui.end_row();
                ui.label("Thickness:");
                ui.label(thickness_str);
                ui.end_row();
                ui.label("Material:");
                ui.label(mat);
                ui.end_row();
                if preview.sanitize_report.total_stripped() > 0 {
                    ui.label("Sanitized:");
                    ui.label(format!(
                        "{} center marks, {} non-cut, {} layers",
                        preview.sanitize_report.stripped_center_marks,
                        preview.sanitize_report.stripped_non_cut_entities,
                        preview.sanitize_report.stripped_layers
                    ));
                    ui.end_row();
                }
            });

        for w in &preview.warnings {
            ui.label(
                RichText::new(format!("Note: {w}"))
                    .small()
                    .color(Color32::from_rgb(0xE6, 0x9F, 0x00)),
            );
        }

        ui.add_space(6.0);
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label("Quantity:");
            ui.add(egui::DragValue::new(&mut self.import_qty).range(1..=1000));
            ui.checkbox(&mut self.allow_rotations, "Allow rotations (90° steps)");
        });
        ui.horizontal(|ui| {
            let add_btn = egui::Button::new(
                RichText::new("Add to Nesting")
                    .strong()
                    .color(Color32::WHITE),
            )
            .fill(Color32::from_rgb(0x00, 0x79, 0x6B))
            .min_size(vec2(140.0, 34.0));
            let add_resp = ui.add(add_btn);
            add_resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Add to Nesting"));
            if add_resp.clicked() {
                actions.push(OnshapeUiAction::AddToNesting {
                    preview: Box::new(preview.clone()),
                    quantity: self.import_qty.max(1),
                    allow_rotations: self.allow_rotations,
                });
            }

            let copy_resp = ui.button("Copy to Main Drawing");
            copy_resp
                .widget_info(|| WidgetInfo::labeled(Role::Button, true, "Copy to Main Drawing"));
            if copy_resp.clicked() {
                actions.push(OnshapeUiAction::CopyToMain {
                    preview: Box::new(preview),
                });
            }
        });

        actions
    }
}

fn badge(ui: &mut egui::Ui, text: &str, fill: Color32, fg: Color32) {
    egui::Frame::new()
        .fill(fill)
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(7, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).small().strong().color(fg));
        });
}

/// Tessellate a [`mlaser_model::Part`]'s lines and arcs into crisp 2D polylines with zero
/// center marks or construction geometry.
fn part_polylines(part: &Part) -> (Vec<(Vec<[f64; 2]>, bool)>, [f64; 4]) {
    let mut polys = Vec::new();
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;

    for c in &part.contours {
        let mut pts: Vec<[f64; 2]> = Vec::new();
        for seg in &c.segments {
            match seg {
                Segment::Line(l) => {
                    let s = [l.start.x, l.start.y];
                    let e = [l.end.x, l.end.y];
                    if pts.is_empty() {
                        pts.push(s);
                    }
                    pts.push(e);
                }
                Segment::Arc(a) => {
                    let dx0 = a.start.x - a.center.x;
                    let dy0 = a.start.y - a.center.y;
                    let r = (dx0 * dx0 + dy0 * dy0).sqrt().max(a.radius());
                    let a0 = dy0.atan2(dx0);
                    let dx1 = a.end.x - a.center.x;
                    let dy1 = a.end.y - a.center.y;
                    let a1 = dy1.atan2(dx1);
                    let full_circle = (dx0 - dx1).abs() < 1e-6 && (dy0 - dy1).abs() < 1e-6;
                    let sweep = if full_circle {
                        if a.ccw { TAU } else { -TAU }
                    } else if a.ccw {
                        let mut d = a1 - a0;
                        if d <= 0.0 {
                            d += TAU;
                        }
                        d
                    } else {
                        let mut d = a1 - a0;
                        if d >= 0.0 {
                            d -= TAU;
                        }
                        d
                    };
                    let steps = ((sweep.abs() / (TAU / 48.0)).ceil() as usize).clamp(4, 64);
                    if pts.is_empty() {
                        pts.push([a.start.x, a.start.y]);
                    }
                    for i in 1..=steps {
                        let ang = a0 + sweep * (i as f64 / steps as f64);
                        pts.push([a.center.x + r * ang.cos(), a.center.y + r * ang.sin()]);
                    }
                }
            }
        }
        for &[x, y] in &pts {
            if x < min_x {
                min_x = x;
            }
            if y < min_y {
                min_y = y;
            }
            if x > max_x {
                max_x = x;
            }
            if y > max_y {
                max_y = y;
            }
        }
        if pts.len() >= 2 {
            polys.push((pts, c.closed));
        }
    }

    if !min_x.is_finite() {
        return (polys, [0.0, 0.0, 1.0, 1.0]);
    }
    (polys, [min_x, min_y, max_x, max_y])
}

/// Draw a crisp 2D vector cut-profile preview widget directly from `preview.model_part`.
pub fn draw_clean_profile_preview(
    ui: &mut egui::Ui,
    part: &Part,
    part_name: &str,
    width_mm: f64,
    height_mm: f64,
) {
    let size = vec2(ui.available_width().clamp(260.0, 480.0), 210.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    let access_lbl = format!("Clean largest-face DXF preview for {part_name}");
    resp.widget_info(move || WidgetInfo::labeled(Role::Image, true, access_lbl.clone()));

    let p = ui.painter_at(rect);
    p.rect_filled(
        rect,
        CornerRadius::same(5),
        Color32::from_rgb(0x10, 0x14, 0x19),
    );
    p.rect_stroke(
        rect,
        CornerRadius::same(5),
        Stroke::new(1.5, Color32::from_gray(82)),
        StrokeKind::Inside,
    );

    let (polys, [min_x, min_y, max_x, max_y]) = part_polylines(part);
    let bw = (max_x - min_x).max(1e-3);
    let bh = (max_y - min_y).max(1e-3);
    let pad = 28.0_f32;
    let avail_w = (rect.width() - pad * 2.0).max(20.0);
    let avail_h = (rect.height() - pad * 2.0).max(20.0);
    let scale = (avail_w / bw as f32).min(avail_h / bh as f32);
    let drawn_w = bw as f32 * scale;
    let drawn_h = bh as f32 * scale;
    let ox = rect.center().x - drawn_w * 0.5;
    let oy = rect.center().y + drawn_h * 0.5;

    let to_px = |pt: [f64; 2]| -> Pos2 {
        pos2(
            ox + (pt[0] - min_x) as f32 * scale,
            oy - (pt[1] - min_y) as f32 * scale,
        )
    };

    // Draw outer contour (largest bbox area or index 0) and inner through-holes.
    let mut outer_idx = 0usize;
    let mut best_bb_area = -1.0_f64;
    for (idx, (pts, _)) in polys.iter().enumerate() {
        let mut lx0 = f64::INFINITY;
        let mut ly0 = f64::INFINITY;
        let mut lx1 = f64::NEG_INFINITY;
        let mut ly1 = f64::NEG_INFINITY;
        for &[x, y] in pts {
            lx0 = lx0.min(x);
            ly0 = ly0.min(y);
            lx1 = lx1.max(x);
            ly1 = ly1.max(y);
        }
        let area = (lx1 - lx0) * (ly1 - ly0);
        if area > best_bb_area {
            best_bb_area = area;
            outer_idx = idx;
        }
    }

    for (idx, (pts, closed)) in polys.iter().enumerate() {
        let mut screen_pts: Vec<Pos2> = pts.iter().map(|&q| to_px(q)).collect();
        if *closed && screen_pts.len() >= 3 {
            let fill = if idx == outer_idx {
                Color32::from_rgba_unmultiplied(0x00, 0x9E, 0x73, 45)
            } else {
                Color32::from_rgb(0x10, 0x14, 0x19)
            };
            p.add(egui::Shape::convex_polygon(
                screen_pts.clone(),
                fill,
                Stroke::NONE,
            ));
            if screen_pts.first() != screen_pts.last() {
                screen_pts.push(screen_pts[0]);
            }
        }
        let stroke = if idx == outer_idx {
            Stroke::new(2.2, Color32::from_rgb(0x00, 0xE5, 0xB0))
        } else {
            Stroke::new(1.8, Color32::from_rgb(0xFF, 0xB3, 0x00))
        };
        p.add(egui::Shape::line(screen_pts, stroke));
    }

    // Bounding-box dimension labels (no center marks or extraneous geometry inside part!).
    let dim_col = Color32::from_gray(205);
    p.text(
        pos2(rect.center().x, rect.max.y - 10.0),
        Align2::CENTER_CENTER,
        format!("{width_mm:.2} mm"),
        FontId::monospace(10.5),
        dim_col,
    );
    p.text(
        pos2(rect.min.x + 8.0, rect.min.y + 11.0),
        Align2::LEFT_CENTER,
        format!("{height_mm:.2} mm"),
        FontId::monospace(10.5),
        dim_col,
    );
    p.text(
        pos2(rect.max.x - 8.0, rect.min.y + 11.0),
        Align2::RIGHT_CENTER,
        format!("{} loop(s)", polys.len()),
        FontId::monospace(10.0),
        Color32::from_rgb(0x56, 0xB4, 0xE9),
    );
    let _ = Rect::from_min_max(pos2(ox, oy - drawn_h), pos2(ox + drawn_w, oy));
}
