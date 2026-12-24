//! Generic host UI for downloadable external `.rsplugin` add-ons (WASM sandbox & native IPC).
//!
//! Renders the Plugin Manager modal (`Installed Add-ons` / `Available Add-ons (Download)`),
//! dynamic host slot pills/buttons, and unified `RichUiPanelSpec` JSON panels (`plugins/PROTOCOL.md`)
//! with zero product-specific add-on code inside core `rslaser-ui`.

use crate::safety_chrome::STOP_RED_FILL;
use crate::shell::{ThemeTokens, current_theme_from_ctx};
use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Layout, Pos2, RichText, Role, Sense, Stroke,
    StrokeKind, WidgetInfo, pos2, vec2,
};
use parking_lot::Mutex;
use rslaser_machine::{MachineApi, SafetyState};
use rslaser_model::Part;
use rslaser_notify::secrets::{KeyringBackend, SecretStore};
use rslaser_services::plugin_manager::{
    ActiveSlotContribution, CatalogPluginEntry, InstalledPluginRecord, PendantHostSink,
    PluginManager,
};
use rslaser_services::plugin_ui::{
    ContourJsonDto, RichUiPanelSpec, UiActionButtonSpec, UiBadgeSpec, UiElementJson,
    UiFieldKindJson, UiFormFieldSpec, UiImagePngSpec, UiTableSpec, UiVectorPreviewSpec,
    UiXyPadGaugeSpec,
};
use rslaser_services::wasm_plugins::Permissions;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

static EPHEMERAL_SEQ: AtomicU64 = AtomicU64::new(1);

/// In-memory keyring backend for headless/test sessions so `~/.config/rslaser` is never touched.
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

/// Resolve the default desktop configuration directory (`~/.config/rslaser` or `%APPDATA%\rslaser`).
pub fn default_config_dir() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("rslaser");
    }
    #[cfg(windows)]
    if let Some(appdata) = std::env::var_os("APPDATA")
        && !appdata.is_empty()
    {
        return PathBuf::from(appdata).join("rslaser");
    }
    if let Some(home) = std::env::var_os("HOME")
        && !home.is_empty()
    {
        return PathBuf::from(home).join(".config").join("rslaser");
    }
    PathBuf::from(".rslaser")
}

/// Default persistent desktop directory for downloaded `.rsplugin` add-ons.
pub fn default_plugins_dir() -> PathBuf {
    default_config_dir().join("plugins")
}

/// Open the persistent desktop `SecretStore` (OS keyring with atomic `0600` file fallback).
pub fn open_persistent_secret_store() -> Arc<SecretStore> {
    let dir = default_config_dir();
    let _ = std::fs::create_dir_all(&dir);
    Arc::new(SecretStore::new(dir.join("secrets.json"), true))
}

/// Create an isolated in-memory `SecretStore` for headless/test sessions.
pub fn create_ephemeral_secret_store() -> Arc<SecretStore> {
    Arc::new(SecretStore::with_keyring_backend(
        std::env::temp_dir().join("rslaser-ephemeral-unused-secrets.json"),
        Arc::new(InMemoryKeyringBackend::default()),
    ))
}

/// Return a unique temp directory for isolated headless/test `PluginManager` runs.
pub fn create_ephemeral_plugins_dir() -> PathBuf {
    let seq = EPHEMERAL_SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "rslaser-ephemeral-plugins-{}-{seq}",
        std::process::id()
    ))
}

/// Lock-free safety/motion bridge shared between `RslaserApp` and [`AppPendantSink`].
#[derive(Default)]
pub struct AppPendantBridge {
    estop_seq: AtomicU64,
    motion_seq: AtomicU64,
    last_estop_reason: Mutex<Option<String>>,
}

impl AppPendantBridge {
    pub fn record_estop(&self, reason: &str) {
        *self.last_estop_reason.lock() = Some(reason.to_string());
        self.estop_seq.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_motion(&self) {
        self.motion_seq.fetch_add(1, Ordering::Relaxed);
    }

    pub fn estop_seq(&self) -> u64 {
        self.estop_seq.load(Ordering::Relaxed)
    }

    pub fn motion_seq(&self) -> u64 {
        self.motion_seq.load(Ordering::Relaxed)
    }

    pub fn take_estop_reason(&self) -> Option<String> {
        self.last_estop_reason.lock().take()
    }
}

/// Zero-emission [`PendantHostSink`] forwarding pendant add-on motion/E-stop commands to
/// `MachineApi` and surfacing emergency halts to `RslaserApp`.
pub struct AppPendantSink {
    machine: Arc<dyn MachineApi>,
    bridge: Arc<AppPendantBridge>,
}

impl AppPendantSink {
    pub fn new(machine: Arc<dyn MachineApi>, bridge: Arc<AppPendantBridge>) -> Self {
        Self { machine, bridge }
    }
}

impl PendantHostSink for AppPendantSink {
    fn jog_start(&self, axis: &str, dir: i32, fast: bool) {
        self.machine.jog_start(axis, dir, fast);
        self.bridge.record_motion();
    }

    fn jog_stop(&self, axis: Option<&str>) {
        self.machine.jog_stop(axis);
        self.bridge.record_motion();
    }

    fn jog_keepalive(&self) {
        self.machine.jog_keepalive();
    }

    fn jog_step(&self, axis: &str, dir: i32, step_mm: f64, fast: bool) {
        self.machine.jog_step(axis, dir, step_mm, fast);
        self.bridge.record_motion();
    }

    fn emergency_stop(&self, reason: &str) {
        self.machine.safe_halt(reason);
        self.machine.stop(false);
        self.bridge.record_estop(reason);
    }

    fn pause_job(&self) {
        self.machine.pause();
    }

    fn set_red_light(&self, on: bool) -> Result<(), String> {
        // Hardcoded non-emission output only.
        self.machine.set_output("red_light", on)
    }

    fn home_xy(&self) {
        self.machine.home("XY");
        self.bridge.record_motion();
    }
}

/// Build a [`rslaser_services::plugin_manager::PendantMachineStatus`] from app safety & machine state.
pub fn build_pendant_machine_status(
    safety_state: &SafetyState,
    machine: &Arc<dyn MachineApi>,
) -> rslaser_services::plugin_manager::PendantMachineStatus {
    let snap = machine.snapshot();
    let job_busy = machine.job_active()
        || matches!(
            safety_state,
            SafetyState::Running { .. } | SafetyState::Paused { .. }
        );
    rslaser_services::plugin_manager::PendantMachineStatus {
        connected: snap.connected && safety_state.is_connected(),
        faulted: safety_state.is_faulted() || !snap.fault.is_empty(),
        armed: safety_state.is_armed(),
        homed: snap.homed,
        require_homed: machine.require_homed(),
        job_busy,
        red_light_on: snap.outputs.get("red_light").copied().unwrap_or(false),
    }
}

/// UI actions bubbled from the Plugin Manager modal or dynamic slot widgets back to `RslaserApp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginUiAction {
    OpenWorkspace {
        plugin_id: String,
        workspace_id: String,
    },
    BrowseLocalBundle,
    Log(String),
}

/// Host UI state supporting the Plugin Manager modal and generic `RichUiPanelSpec` rendering.
#[derive(Default)]
pub struct PluginHostUiState {
    pub manager_tab: usize,
    pub repo_url_draft: String,
    pub local_bundle_path: String,
    pub status_message: Option<String>,
    pub error_message: Option<String>,
    form_values: BTreeMap<(String, String), BTreeMap<String, Value>>,
    last_panel_fields: BTreeMap<(String, String), BTreeMap<String, Value>>,
    last_panel_ptrs: BTreeMap<(String, String), usize>,
    png_textures: BTreeMap<String, egui::TextureHandle>,
}

impl PluginHostUiState {
    pub fn new(initial_repo_url: String) -> Self {
        Self {
            manager_tab: 0,
            repo_url_draft: initial_repo_url,
            local_bundle_path: String::new(),
            status_message: None,
            error_message: None,
            form_values: BTreeMap::new(),
            last_panel_fields: BTreeMap::new(),
            last_panel_ptrs: BTreeMap::new(),
            png_textures: BTreeMap::new(),
        }
    }

    pub fn clear_workspace_cache(&mut self, plugin_id: &str) {
        self.form_values.retain(|(pid, _), _| pid != plugin_id);
        self.last_panel_fields
            .retain(|(pid, _), _| pid != plugin_id);
        self.last_panel_ptrs.retain(|(pid, _), _| pid != plugin_id);
        let prefix = format!("{plugin_id}::");
        self.png_textures.retain(|k, _| !k.starts_with(&prefix));
    }

    fn sync_panel_fields(
        &mut self,
        ctx: &egui::Context,
        plugin_id: &str,
        workspace_id: &str,
        panel: &Arc<RichUiPanelSpec>,
    ) {
        let key = (plugin_id.to_string(), workspace_id.to_string());
        let ptr = Arc::as_ptr(panel) as usize;
        let panel_changed = self.last_panel_ptrs.get(&key).copied() != Some(ptr);
        self.last_panel_ptrs.insert(key.clone(), ptr);

        let values = self.form_values.entry(key.clone()).or_default();
        let prev_panel = self.last_panel_fields.entry(key).or_default();
        for el in panel.left_elements.iter().chain(panel.elements.iter()) {
            if let UiElementJson::FormField(field) = el {
                let incoming = field_initial_json_value(field);
                let fid_egui =
                    egui::Id::unique(("plugin_field", plugin_id, workspace_id, &field.id));
                let focused = ctx.memory(|m| m.has_focus(fid_egui));
                let is_immediate = matches!(
                    field.kind,
                    UiFieldKindJson::Toggle(_) | UiFieldKindJson::Choice(_)
                );
                let changed_by_plugin = prev_panel.get(&field.id) != Some(&incoming);
                let should_seed = !values.contains_key(&field.id)
                    || (panel_changed && changed_by_plugin && (is_immediate || !focused));
                if should_seed {
                    values.insert(field.id.clone(), incoming.clone());
                }
                if panel_changed {
                    prev_panel.insert(field.id.clone(), incoming);
                }
            }
        }
    }
}

fn field_initial_json_value(field: &UiFormFieldSpec) -> Value {
    match &field.kind {
        UiFieldKindJson::Text(default)
        | UiFieldKindJson::Multiline(default)
        | UiFieldKindJson::Secret(default) => {
            if !field.value.is_empty() {
                Value::String(field.value.clone())
            } else {
                Value::String(default.clone())
            }
        }
        UiFieldKindJson::Number(default) => {
            if let Ok(n) = field.value.trim().parse::<f64>()
                && n.is_finite()
            {
                json!(n)
            } else if default.is_finite() {
                json!(*default)
            } else {
                json!(0.0)
            }
        }
        UiFieldKindJson::Toggle(default) => {
            let trimmed = field.value.trim().to_ascii_lowercase();
            let b = match trimmed.as_str() {
                "true" | "1" | "yes" | "on" => true,
                "false" | "0" | "no" | "off" => false,
                _ => *default,
            };
            Value::Bool(b)
        }
        UiFieldKindJson::Choice(options) => {
            if !field.value.is_empty() {
                Value::String(field.value.clone())
            } else {
                Value::String(options.first().cloned().unwrap_or_default())
            }
        }
    }
}

fn value_as_display_string(val: Option<&Value>, fallback: &str) -> String {
    match val {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => fallback.to_string(),
    }
}

fn value_as_bool(val: Option<&Value>, fallback: bool) -> bool {
    match val {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => true,
            "false" | "0" | "no" | "off" => false,
            _ => fallback,
        },
        _ => fallback,
    }
}

/// Format a concise human-readable summary of declared manifest permissions.
pub fn permissions_summary(perms: &Permissions) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !perms.network.is_empty() {
        parts.push(format!("network({})", perms.network.join(", ")));
    }
    if perms.files {
        parts.push("files".to_string());
    }
    if perms.document {
        parts.push("document".to_string());
    }
    if perms.orders {
        parts.push("orders".to_string());
    }
    if perms.queue {
        parts.push("queue".to_string());
    }
    if perms.machine {
        parts.push("machine".to_string());
    }
    if perms.secrets {
        parts.push("secrets".to_string());
    }
    if perms.pendant {
        parts.push("pendant (zero-emission)".to_string());
    }
    if parts.is_empty() {
        "none".to_string()
    } else {
        parts.join(", ")
    }
}

fn runtime_badge_label(runtime: &str) -> &'static str {
    match runtime {
        "native-ipc" => "Native IPC",
        _ => "WASM Sandbox",
    }
}

/// Render the Plugin Manager modal with `Installed Add-ons` and `Available Add-ons (Download)` tabs.
/// Returns `(still_open, actions)`.
pub fn render_plugin_manager_modal(
    ctx: &egui::Context,
    ui_state: &mut PluginHostUiState,
    mgr: &mut PluginManager,
) -> (bool, Vec<PluginUiAction>) {
    let mut open = true;
    let mut actions = Vec::new();
    if ui_state.repo_url_draft.is_empty()
        && let Some(first) = mgr.repositories().first()
    {
        ui_state.repo_url_draft = first.clone();
    }

    let screen = ctx.content_rect().size();
    let max_sz = vec2(
        (screen.x - 48.0).clamp(480.0, 960.0),
        (screen.y - 64.0).clamp(360.0, 680.0),
    );
    let min_sz = vec2(520.0_f32.min(max_sz.x), 360.0_f32.min(max_sz.y));
    let def_sz = vec2(720.0_f32.min(max_sz.x), 480.0_f32.min(max_sz.y));

    let mut close_clicked = false;
    egui::Window::new("Plugin Manager — Downloadable Add-ons")
        .collapsible(false)
        .resizable(true)
        .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
        .default_size(def_sz)
        .min_size(min_sz)
        .max_size(max_sz)
        .open(&mut open)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                if ui
                    .selectable_label(ui_state.manager_tab == 0, "Installed Add-ons")
                    .clicked()
                {
                    ui_state.manager_tab = 0;
                }
                if ui
                    .selectable_label(ui_state.manager_tab == 1, "Available Add-ons (Download)")
                    .clicked()
                {
                    ui_state.manager_tab = 1;
                }
            });
            ui.separator();

            let body_h = (def_sz.y - 108.0).clamp(240.0, (max_sz.y - 108.0).max(240.0));
            let body_w = ui.available_width();
            ui.allocate_ui_with_layout(vec2(body_w, body_h), Layout::top_down(Align::Min), |ui| {
                let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
                if let Some(ref msg) = ui_state.status_message {
                    ui.label(RichText::new(msg).small().color(tokens.success));
                }
                if let Some(ref err) = ui_state.error_message {
                    ui.label(RichText::new(err).small().color(tokens.danger));
                }

                if ui_state.manager_tab == 0 {
                    show_installed_addons_tab(ui, ui_state, mgr, &mut actions);
                } else {
                    show_available_addons_tab(ui, ui_state, mgr, &mut actions);
                }
            });

            if show_close_footer(ui) {
                close_clicked = true;
            }
        });
    if close_clicked {
        open = false;
    }

    (open, actions)
}

fn show_installed_addons_tab(
    ui: &mut egui::Ui,
    ui_state: &mut PluginHostUiState,
    mgr: &mut PluginManager,
    actions: &mut Vec<PluginUiAction>,
) {
    let installed: Vec<InstalledPluginRecord> = mgr.installed();
    if installed.is_empty() {
        ui.add_space(12.0);
        ui.label(
            "No add-ons installed. Switch to 'Available Add-ons (Download)' to browse and install extensions.",
        );
        return;
    }

    let nest_contribs = mgr.nest_import_providers();
    let pendant_contribs = mgr.pendant_contributions();
    let general_contribs = mgr.general_workspaces();
    let list_max_h = (ui.available_height() - 48.0).clamp(160.0, 520.0);

    egui::ScrollArea::vertical()
        .id_salt("installed_addons_scroll")
        .max_height(list_max_h)
        .show(ui, |ui| {
            for rec in installed {
                let pid = rec.manifest.id.clone();
                let name = rec.manifest.name.clone();
                let first_ws = nest_contribs
                    .iter()
                    .chain(pendant_contribs.iter())
                    .chain(general_contribs.iter())
                    .find(|c| c.plugin_id == pid)
                    .map(|c| c.workspace.id.clone());

                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(&name);
                        ui.label(
                            RichText::new(format!("{pid} v{}", rec.manifest.version))
                                .monospace()
                                .small(),
                        );
                        small_badge(
                            ui,
                            runtime_badge_label(&rec.manifest.runtime),
                            Color32::from_rgb(0x15, 0x65, 0xC0),
                            Color32::WHITE,
                        );
                        if rec.enabled {
                            small_badge(
                                ui,
                                "Enabled",
                                Color32::from_rgb(0x1B, 0x5E, 0x20),
                                Color32::WHITE,
                            );
                        } else {
                            small_badge(
                                ui,
                                "Disabled",
                                Color32::from_rgb(0x45, 0x5A, 0x64),
                                Color32::WHITE,
                            );
                        }
                        if rec.signature_verified {
                            small_badge(
                                ui,
                                "Signed",
                                Color32::from_rgb(0x00, 0x79, 0x6B),
                                Color32::WHITE,
                            );
                        }
                    });
                    if !rec.manifest.summary.is_empty() {
                        ui.label(RichText::new(&rec.manifest.summary).small().weak());
                    }
                    ui.label(
                        RichText::new(format!(
                            "Permissions: {}",
                            permissions_summary(&rec.accepted_permissions)
                        ))
                        .small()
                        .weak(),
                    );
                    if let Some(err) = mgr.last_plugin_error(&pid) {
                        let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
                        ui.label(
                            RichText::new(format!("Runtime error: {err}"))
                                .small()
                                .color(tokens.danger),
                        );
                    }
                    ui.horizontal_wrapped(|ui| {
                        if rec.enabled {
                            let disable_lbl = format!("Disable {name}");
                            let resp =
                                ui.add(egui::Button::new(&disable_lbl).min_size(vec2(0.0, 28.0)));
                            resp.widget_info({
                                let l = disable_lbl.clone();
                                move || WidgetInfo::labeled(Role::Button, true, l.clone())
                            });
                            if resp.clicked() {
                                match mgr.set_enabled(&pid, false) {
                                    Ok(()) => {
                                        ui_state.clear_workspace_cache(&pid);
                                        ui_state.error_message = None;
                                        let msg = format!("Disabled add-on '{name}'.");
                                        ui_state.status_message = Some(msg.clone());
                                        actions.push(PluginUiAction::Log(msg));
                                    }
                                    Err(e) => {
                                        ui_state.error_message =
                                            Some(format!("Disable failed: {e}"));
                                    }
                                }
                            }
                            if let Some(ws_id) = first_ws {
                                let open_lbl = format!("Open {name}");
                                let oresp =
                                    ui.add(egui::Button::new(&open_lbl).min_size(vec2(0.0, 28.0)));
                                oresp.widget_info({
                                    let l = open_lbl.clone();
                                    move || WidgetInfo::labeled(Role::Button, true, l.clone())
                                });
                                if oresp.clicked() {
                                    mgr.request_render(&pid, &ws_id, "{}");
                                    actions.push(PluginUiAction::OpenWorkspace {
                                        plugin_id: pid.clone(),
                                        workspace_id: ws_id,
                                    });
                                }
                            }
                        } else {
                            let enable_lbl = format!("Enable {name}");
                            let resp =
                                ui.add(egui::Button::new(&enable_lbl).min_size(vec2(0.0, 28.0)));
                            resp.widget_info({
                                let l = enable_lbl.clone();
                                move || WidgetInfo::labeled(Role::Button, true, l.clone())
                            });
                            if resp.clicked() {
                                match mgr.set_enabled(&pid, true) {
                                    Ok(()) => {
                                        ui_state.error_message = None;
                                        let msg = format!("Enabled add-on '{name}'.");
                                        ui_state.status_message = Some(msg.clone());
                                        actions.push(PluginUiAction::Log(msg));
                                    }
                                    Err(e) => {
                                        ui_state.error_message =
                                            Some(format!("Enable failed: {e}"));
                                    }
                                }
                            }
                        }

                        if let Some(update_entry) = mgr.available_update(&pid) {
                            let upd_ver = update_entry.selected_version.version.clone();
                            let upd_lbl = format!("Update to v{upd_ver}");
                            let upd_resp =
                                ui.add(egui::Button::new(&upd_lbl).min_size(vec2(0.0, 28.0)));
                            upd_resp.widget_info({
                                let l = upd_lbl.clone();
                                move || WidgetInfo::labeled(Role::Button, true, l.clone())
                            });
                            if upd_resp.clicked() {
                                match mgr.download_and_install(&pid, None) {
                                    Ok(updated) => {
                                        ui_state.clear_workspace_cache(&pid);
                                        ui_state.error_message = None;
                                        let msg = format!(
                                            "Updated '{}' to v{} (kept enabled state: {}).",
                                            updated.manifest.name,
                                            updated.manifest.version,
                                            if updated.enabled {
                                                "enabled"
                                            } else {
                                                "disabled"
                                            }
                                        );
                                        ui_state.status_message = Some(msg.clone());
                                        actions.push(PluginUiAction::Log(msg));
                                    }
                                    Err(e) => {
                                        ui_state.error_message =
                                            Some(format!("Update failed: {e}"));
                                    }
                                }
                            }
                        }

                        let uninstall_lbl = format!("Uninstall {name}");
                        let uresp =
                            ui.add(egui::Button::new(&uninstall_lbl).min_size(vec2(0.0, 28.0)));
                        uresp.widget_info({
                            let l = uninstall_lbl.clone();
                            move || WidgetInfo::labeled(Role::Button, true, l.clone())
                        });
                        if uresp.clicked() {
                            match mgr.uninstall(&pid) {
                                Ok(()) => {
                                    ui_state.clear_workspace_cache(&pid);
                                    ui_state.error_message = None;
                                    let msg = format!("Uninstalled add-on '{name}'.");
                                    ui_state.status_message = Some(msg.clone());
                                    actions.push(PluginUiAction::Log(msg));
                                }
                                Err(e) => {
                                    ui_state.error_message = Some(format!("Uninstall failed: {e}"));
                                }
                            }
                        }
                    });
                });
                ui.add_space(4.0);
            }
        });
}

fn show_available_addons_tab(
    ui: &mut egui::Ui,
    ui_state: &mut PluginHostUiState,
    mgr: &mut PluginManager,
    actions: &mut Vec<PluginUiAction>,
) {
    ui.horizontal(|ui| {
        ui.label("Repository URL:");
        let repo_w = (ui.available_width() - 140.0).clamp(140.0, 420.0);
        let repo_edit = ui.add(
            egui::TextEdit::singleline(&mut ui_state.repo_url_draft)
                .hint_text("https://.../rslaser-plugin-index.json")
                .desired_width(repo_w),
        );
        repo_edit.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Repository URL"));
        let refresh_btn = ui.add(egui::Button::new("Refresh Catalog").min_size(vec2(0.0, 28.0)));
        refresh_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Refresh Catalog"));
        if refresh_btn.clicked() {
            let trimmed = ui_state.repo_url_draft.trim().to_string();
            if !trimmed.is_empty() && mgr.repositories() != [trimmed.as_str()] {
                let _ = mgr.set_repositories(vec![trimmed]);
            }
            match mgr.refresh_catalog() {
                Ok(list) => {
                    ui_state.error_message = None;
                    let msg = format!("Loaded {} compatible add-on(s) from catalog.", list.len());
                    ui_state.status_message = Some(msg.clone());
                    actions.push(PluginUiAction::Log(msg));
                }
                Err(e) => {
                    ui_state.error_message = Some(format!("Catalog refresh failed: {e}"));
                }
            }
        }
    });

    ui.horizontal(|ui| {
        ui.label("Local .rsplugin:");
        let path_w = (ui.available_width() - 210.0).clamp(120.0, 380.0);
        let path_edit = ui.add(
            egui::TextEdit::singleline(&mut ui_state.local_bundle_path)
                .hint_text("/path/to/addon.rsplugin")
                .desired_width(path_w),
        );
        path_edit
            .widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Local .rsplugin Path"));
        let browse_btn = ui.add(egui::Button::new("Browse...").min_size(vec2(0.0, 28.0)));
        browse_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Browse..."));
        if browse_btn.clicked() {
            actions.push(PluginUiAction::BrowseLocalBundle);
        }
        let inst_btn = ui.add(egui::Button::new("Install File").min_size(vec2(0.0, 28.0)));
        inst_btn.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Install File"));
        if inst_btn.clicked() {
            let p = ui_state.local_bundle_path.trim().to_string();
            if !p.is_empty() {
                match mgr.install_from_file(Path::new(&p)) {
                    Ok(rec) => {
                        ui_state.error_message = None;
                        let msg = format!(
                            "Installed '{}' v{} (disabled until enabled).",
                            rec.manifest.name, rec.manifest.version
                        );
                        ui_state.status_message = Some(msg.clone());
                        actions.push(PluginUiAction::Log(msg));
                    }
                    Err(e) => {
                        ui_state.error_message = Some(format!("Install file failed: {e}"));
                    }
                }
            }
        }
    });

    ui.separator();
    let catalog: Vec<CatalogPluginEntry> = mgr.catalog().to_vec();
    if catalog.is_empty() {
        ui.label("Catalog is empty. Click 'Refresh Catalog' to browse downloadable add-ons.");
        return;
    }

    let installed_recs = mgr.installed();
    let installed_ids: Vec<String> = installed_recs
        .iter()
        .map(|r| r.manifest.id.clone())
        .collect();
    let enabled_ids: Vec<String> = installed_recs
        .iter()
        .filter(|r| r.enabled)
        .map(|r| r.manifest.id.clone())
        .collect();
    let list_max_h = (ui.available_height() - 48.0).clamp(160.0, 460.0);

    egui::ScrollArea::vertical()
        .id_salt("available_addons_scroll")
        .max_height(list_max_h)
        .show(ui, |ui| {
            for entry in catalog {
                let is_installed = installed_ids.contains(&entry.id);
                egui::Frame::group(ui.style()).show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(&entry.name);
                        ui.label(
                            RichText::new(format!(
                                "{} v{} ({})",
                                entry.id,
                                entry.selected_version.version,
                                entry.selected_version.platform
                            ))
                            .monospace()
                            .small(),
                        );
                        small_badge(
                            ui,
                            runtime_badge_label(&entry.selected_version.runtime),
                            Color32::from_rgb(0x15, 0x65, 0xC0),
                            Color32::WHITE,
                        );
                        if is_installed {
                            small_badge(
                                ui,
                                "Installed",
                                Color32::from_rgb(0x00, 0x79, 0x6B),
                                Color32::WHITE,
                            );
                        }
                    });
                    if !entry.summary.is_empty() {
                        ui.label(RichText::new(&entry.summary).small().weak());
                    }
                    ui.label(
                        RichText::new(format!(
                            "Permissions: {}",
                            permissions_summary(&entry.selected_version.permissions)
                        ))
                        .small()
                        .weak(),
                    );

                    let dl_lbl = format!("Download {}", entry.name);
                    let dl_btn = ui.add(egui::Button::new(&dl_lbl).min_size(vec2(0.0, 28.0)));
                    dl_btn.widget_info({
                        let l = dl_lbl.clone();
                        move || WidgetInfo::labeled(Role::Button, true, l.clone())
                    });
                    if dl_btn.clicked() {
                        let was_enabled = enabled_ids.contains(&entry.id);
                        match mgr.download_and_install(&entry.id, None) {
                            Ok(rec) => {
                                ui_state.clear_workspace_cache(&entry.id);
                                ui_state.error_message = None;
                                let msg = if rec.enabled || was_enabled {
                                    format!(
                                        "Updated '{}' to v{} (kept enabled state: {}).",
                                        rec.manifest.name,
                                        rec.manifest.version,
                                        if rec.enabled { "enabled" } else { "disabled" }
                                    )
                                } else {
                                    format!(
                                        "Downloaded & installed '{}' v{} (disabled by default).",
                                        rec.manifest.name, rec.manifest.version
                                    )
                                };
                                ui_state.status_message = Some(msg.clone());
                                actions.push(PluginUiAction::Log(msg));
                            }
                            Err(e) => {
                                ui_state.error_message = Some(format!("Download failed: {e}"));
                            }
                        }
                    }
                });
                ui.add_space(4.0);
            }
        });
}

/// Render a compact dynamic slot pill + launch button for an enabled add-on contribution.
/// Returns `true` if the user clicked the launch button.
pub fn show_slot_contribution_pill(ui: &mut egui::Ui, contrib: &ActiveSlotContribution) -> bool {
    let mut clicked = false;
    let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
    egui::Frame::new()
        .fill(ui.visuals().faint_bg_color)
        .stroke(Stroke::new(1.0, tokens.border))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(6, 3))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                if let Some(ref pill) = contrib.status_pill
                    && !pill.is_empty()
                {
                    let tone_fill = if pill.contains("E-STOP") || pill.contains("FAULT") {
                        Color32::from_rgb(0xC6, 0x28, 0x28)
                    } else if pill.contains("HOLD") || pill.contains("CENTER") {
                        Color32::from_rgb(0xF5, 0xB4, 0x00)
                    } else if pill.contains("READY") || pill.contains("JOG") {
                        Color32::from_rgb(0x1B, 0x5E, 0x20)
                    } else {
                        Color32::from_rgb(0x45, 0x5A, 0x64)
                    };
                    let fg = if tone_fill == Color32::from_rgb(0xF5, 0xB4, 0x00) {
                        Color32::BLACK
                    } else {
                        Color32::WHITE
                    };
                    small_badge(ui, pill, tone_fill, fg);
                }
                let label = contrib.workspace.title.clone();
                let resp = ui.small_button(&label);
                resp.widget_info({
                    let l = label.clone();
                    move || WidgetInfo::labeled(Role::Button, true, l.clone())
                });
                if resp.clicked() {
                    clicked = true;
                }
            });
        });
    clicked
}

/// Render a generic modal window hosting any enabled add-on's `RichUiPanelSpec`.
/// Returns `false` if the modal should close (user closed it or `panel.close_modal == true`).
pub fn render_plugin_workspace_modal(
    ctx: &egui::Context,
    ui_state: &mut PluginHostUiState,
    mgr: &PluginManager,
    plugin_id: &str,
    workspace_id: &str,
) -> bool {
    let panel_opt = mgr.latest_panel(plugin_id, workspace_id);
    if let Some(ref panel) = panel_opt
        && panel.close_modal
    {
        return false;
    }

    let win_title = panel_opt
        .as_ref()
        .map(|p| {
            if p.title.is_empty() {
                plugin_id.to_string()
            } else {
                p.title.clone()
            }
        })
        .unwrap_or_else(|| format!("Add-on: {plugin_id}"));
    let default_size = if panel_opt
        .as_ref()
        .is_some_and(|p| !p.left_elements.is_empty())
    {
        vec2(920.0, 620.0)
    } else {
        vec2(640.0, 520.0)
    };

    let screen = ctx.content_rect().size();
    let max_sz = vec2(
        (screen.x - 48.0).clamp(480.0, 1040.0),
        (screen.y - 64.0).clamp(360.0, 720.0),
    );
    let min_sz = vec2(520.0_f32.min(max_sz.x), 380.0_f32.min(max_sz.y));
    let def_sz = vec2(default_size.x.min(max_sz.x), default_size.y.min(max_sz.y));

    let mut open = true;
    let mut close_clicked = false;
    egui::Window::new(win_title)
        .id(egui::Id::unique((
            "plugin_workspace_modal",
            plugin_id,
            workspace_id,
        )))
        .collapsible(false)
        .resizable(true)
        .anchor(Align2::CENTER_CENTER, vec2(0.0, 0.0))
        .default_size(def_sz)
        .min_size(min_sz)
        .max_size(max_sz)
        .open(&mut open)
        .show(ctx, |ui| {
            render_plugin_panel_contents(ui, ctx, ui_state, mgr, plugin_id, workspace_id, 48.0);
            if show_close_footer(ui) {
                close_clicked = true;
            }
        });
    if close_clicked {
        open = false;
    }
    open
}

/// Render an add-on's `RichUiPanelSpec` inline inside a workspace dock or tab.
pub fn render_plugin_panel_inline(
    ui: &mut egui::Ui,
    ui_state: &mut PluginHostUiState,
    mgr: &PluginManager,
    plugin_id: &str,
    workspace_id: &str,
) {
    let ctx = ui.ctx().clone();
    render_plugin_panel_contents(ui, &ctx, ui_state, mgr, plugin_id, workspace_id, 0.0);
}

fn render_plugin_panel_contents(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    ui_state: &mut PluginHostUiState,
    mgr: &PluginManager,
    plugin_id: &str,
    workspace_id: &str,
    reserve_footer: f32,
) {
    let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ctx));
    let busy = mgr.is_plugin_busy(plugin_id);
    if busy {
        ctx.request_repaint();
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new("Working...").small().weak());
        });
    }
    if let Some(err) = mgr.last_plugin_error(plugin_id) {
        ui.label(
            RichText::new(format!("Error: {err}"))
                .small()
                .color(tokens.danger),
        );
    }

    let Some(panel) = mgr.latest_panel(plugin_id, workspace_id) else {
        ui.label(RichText::new("Loading add-on panel...").weak());
        return;
    };

    ui_state.sync_panel_fields(ctx, plugin_id, workspace_id, &panel);

    if let Some(ref sub) = panel.subtitle
        && !sub.is_empty()
    {
        ui.label(RichText::new(sub).small().weak());
        ui.separator();
    }

    let mut pending_events: Vec<Value> = Vec::new();
    let key = (plugin_id.to_string(), workspace_id.to_string());
    let mut values = ui_state.form_values.remove(&key).unwrap_or_default();
    let body_h = (ui.available_height() - reserve_footer).clamp(160.0, 620.0);

    if !panel.left_elements.is_empty() {
        let total_w = ui.available_width().max(240.0);
        if total_w < 560.0 {
            egui::ScrollArea::vertical()
                .id_salt(("plugin_stack_scroll", plugin_id, workspace_id))
                .auto_shrink([false, false])
                .max_width(total_w)
                .max_height(body_h)
                .show(ui, |ui| {
                    ui.set_max_width((total_w - 14.0).max(120.0));
                    render_element_list(
                        ui,
                        ctx,
                        plugin_id,
                        workspace_id,
                        &panel.left_elements,
                        &mut values,
                        &mut ui_state.png_textures,
                        &mut pending_events,
                    );
                    ui.separator();
                    render_element_list(
                        ui,
                        ctx,
                        plugin_id,
                        workspace_id,
                        &panel.elements,
                        &mut values,
                        &mut ui_state.png_textures,
                        &mut pending_events,
                    );
                });
        } else {
            // Reserve strictly more than `2 * item_spacing.x + separator` (22 px at defaults)
            // so `min_size.x <= total_w` every frame with zero runaway expansion ratchet.
            let overhead = ui.spacing().item_spacing.x * 2.0 + 10.0;
            let usable_w = (total_w - overhead).max(380.0);
            let left_w = (usable_w * 0.42).clamp(200.0, 380.0);
            let right_w = (usable_w - left_w).max(180.0);
            ui.allocate_ui_with_layout(
                vec2(total_w, body_h),
                Layout::left_to_right(Align::TOP),
                |ui| {
                    ui.allocate_ui_with_layout(
                        vec2(left_w, body_h),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.set_max_width(left_w);
                            egui::ScrollArea::vertical()
                                .id_salt(("plugin_left_scroll", plugin_id, workspace_id))
                                .auto_shrink([false, false])
                                .max_width(left_w)
                                .max_height(body_h)
                                .show(ui, |ui| {
                                    ui.set_max_width((left_w - 14.0).max(120.0));
                                    render_element_list(
                                        ui,
                                        ctx,
                                        plugin_id,
                                        workspace_id,
                                        &panel.left_elements,
                                        &mut values,
                                        &mut ui_state.png_textures,
                                        &mut pending_events,
                                    );
                                });
                        },
                    );
                    ui.separator();
                    ui.allocate_ui_with_layout(
                        vec2(right_w, body_h),
                        Layout::top_down(Align::Min),
                        |ui| {
                            ui.set_max_width(right_w);
                            egui::ScrollArea::vertical()
                                .id_salt(("plugin_right_scroll", plugin_id, workspace_id))
                                .auto_shrink([false, false])
                                .max_width(right_w)
                                .max_height(body_h)
                                .show(ui, |ui| {
                                    ui.set_max_width((right_w - 14.0).max(120.0));
                                    render_element_list(
                                        ui,
                                        ctx,
                                        plugin_id,
                                        workspace_id,
                                        &panel.elements,
                                        &mut values,
                                        &mut ui_state.png_textures,
                                        &mut pending_events,
                                    );
                                });
                        },
                    );
                },
            );
        }
    } else {
        let total_w = ui.available_width().max(240.0);
        egui::ScrollArea::vertical()
            .id_salt(("plugin_single_scroll", plugin_id, workspace_id))
            .auto_shrink([false, false])
            .max_width(total_w)
            .max_height(body_h)
            .show(ui, |ui| {
                ui.set_max_width((total_w - 14.0).max(120.0));
                render_element_list(
                    ui,
                    ctx,
                    plugin_id,
                    workspace_id,
                    &panel.elements,
                    &mut values,
                    &mut ui_state.png_textures,
                    &mut pending_events,
                );
            });
    }

    ui_state.form_values.insert(key, values);

    if !pending_events.is_empty() {
        for ev in pending_events {
            if let Ok(text) = serde_json::to_string(&ev) {
                mgr.send_ui_event(plugin_id, workspace_id, &text);
            }
        }
        ctx.request_repaint();
    }
}

#[allow(clippy::too_many_arguments)]
fn render_element_list(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    plugin_id: &str,
    workspace_id: &str,
    elements: &[UiElementJson],
    values: &mut BTreeMap<String, Value>,
    png_textures: &mut BTreeMap<String, egui::TextureHandle>,
    events: &mut Vec<Value>,
) {
    for el in elements {
        match el {
            UiElementJson::Heading(text) => {
                ui.heading(text);
            }
            UiElementJson::Paragraph(text) => {
                ui.label(text);
            }
            UiElementJson::Separator => {
                ui.separator();
            }
            UiElementJson::Progress(spec) => {
                if let Some(frac) = spec.fraction {
                    ui.add(
                        egui::ProgressBar::new(frac.clamp(0.0, 1.0))
                            .text(&spec.message)
                            .show_percentage(),
                    );
                } else {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(&spec.message);
                    });
                }
            }
            UiElementJson::Badge(spec) => {
                render_badge_element(ui, spec);
            }
            UiElementJson::FormField(field) => {
                render_form_field(ui, plugin_id, workspace_id, field, values, events);
            }
            UiElementJson::ActionButton(btn) => {
                render_action_button(ui, btn, values, events);
            }
            UiElementJson::ButtonRow(btns) => {
                ui.horizontal_wrapped(|ui| {
                    for btn in btns {
                        render_action_button(ui, btn, values, events);
                    }
                });
            }
            UiElementJson::Table(tbl) => {
                render_table_element(ui, plugin_id, workspace_id, tbl, values, events);
            }
            UiElementJson::VectorPreview(vp) => {
                render_vector_preview(ui, vp);
            }
            UiElementJson::XyPadGauge(gauge) => {
                render_xy_pad_gauge(ui, gauge);
            }
            UiElementJson::ImagePngBase64(img) => {
                render_image_png_base64(ui, ctx, plugin_id, workspace_id, img, png_textures);
            }
        }
    }
}

fn render_badge_element(ui: &mut egui::Ui, spec: &UiBadgeSpec) {
    let (fill, fg) = match spec.tone.trim().to_ascii_lowercase().as_str() {
        "safe" => (Color32::from_rgb(0x1B, 0x5E, 0x20), Color32::WHITE),
        "info" => (Color32::from_rgb(0x15, 0x65, 0xC0), Color32::WHITE),
        "warn" | "warning" => (Color32::from_rgb(0xF5, 0xB4, 0x00), Color32::BLACK),
        "danger" | "error" => (STOP_RED_FILL, Color32::WHITE),
        _ => (Color32::from_rgb(0x45, 0x5A, 0x64), Color32::WHITE),
    };
    ui.horizontal_wrapped(|ui| {
        small_badge(ui, &spec.label, fill, fg);
        if let Some(ref detail) = spec.detail
            && !detail.is_empty()
        {
            ui.label(RichText::new(detail).small());
        }
    });
}

fn small_badge(ui: &mut egui::Ui, text: &str, fill: Color32, fg: Color32) {
    egui::Frame::new()
        .fill(fill)
        .corner_radius(CornerRadius::same(3))
        .inner_margin(egui::Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).small().strong().color(fg));
        });
}

fn snapshot_values_json(values: &BTreeMap<String, Value>) -> Value {
    let mut map = serde_json::Map::new();
    for (k, v) in values {
        map.insert(k.clone(), v.clone());
    }
    Value::Object(map)
}

fn render_form_field(
    ui: &mut egui::Ui,
    plugin_id: &str,
    workspace_id: &str,
    field: &UiFormFieldSpec,
    values: &mut BTreeMap<String, Value>,
    events: &mut Vec<Value>,
) {
    let eid = egui::Id::unique(("plugin_field", plugin_id, workspace_id, &field.id));
    let avail_before = ui.available_width();
    match &field.kind {
        UiFieldKindJson::Text(_) | UiFieldKindJson::Secret(_) => {
            let is_secret = matches!(field.kind, UiFieldKindJson::Secret(_));
            let mut text = value_as_display_string(values.get(&field.id), &field.value);
            let mut emit_field = |ui: &mut egui::Ui, text: &mut String, width: f32| {
                let resp = ui.add_enabled(
                    field.enabled,
                    egui::TextEdit::singleline(text)
                        .id(eid)
                        .password(is_secret)
                        .desired_width(width),
                );
                let lbl = field.label.clone();
                let en = field.enabled;
                resp.widget_info(move || WidgetInfo::labeled(Role::TextInput, en, lbl.clone()));
                if resp.changed() {
                    values.insert(field.id.clone(), Value::String(text.clone()));
                }
                if resp.lost_focus() {
                    let pressed_enter = ui.input(|i| i.key_pressed(egui::Key::Enter));
                    events.push(json!({
                        "type": "change",
                        "field": field.id,
                        "value": text.clone(),
                        "values": snapshot_values_json(values),
                    }));
                    if pressed_enter {
                        events.push(json!({
                            "type": "submit",
                            "field": field.id,
                            "value": text.clone(),
                            "values": snapshot_values_json(values),
                        }));
                    }
                }
            };
            if avail_before < 260.0 {
                ui.label(format!("{}:", field.label));
                let input_w = (ui.available_width() - 8.0).clamp(80.0, 210.0);
                emit_field(ui, &mut text, input_w);
            } else {
                ui.horizontal(|ui| {
                    ui.label(format!("{}:", field.label));
                    let input_w = (ui.available_width() - 8.0).clamp(80.0, 210.0);
                    emit_field(ui, &mut text, input_w);
                });
            }
        }
        UiFieldKindJson::Multiline(_) => {
            let mut text = value_as_display_string(values.get(&field.id), &field.value);
            ui.label(format!("{}:", field.label));
            let width = (ui.available_width() - 8.0).clamp(120.0, 340.0);
            let resp = ui.add_enabled(
                field.enabled,
                egui::TextEdit::multiline(&mut text)
                    .id(eid)
                    .desired_rows(3)
                    .desired_width(width),
            );
            let lbl = field.label.clone();
            let en = field.enabled;
            resp.widget_info(move || WidgetInfo::labeled(Role::TextInput, en, lbl.clone()));
            if resp.changed() {
                values.insert(field.id.clone(), Value::String(text.clone()));
            }
            if resp.lost_focus() {
                events.push(json!({
                    "type": "change",
                    "field": field.id,
                    "value": text,
                    "values": snapshot_values_json(values),
                }));
            }
        }
        UiFieldKindJson::Number(_) => {
            let mut text = value_as_display_string(values.get(&field.id), &field.value);
            ui.horizontal(|ui| {
                ui.label(format!("{}:", field.label));
                let input_w = (ui.available_width() - 8.0).clamp(64.0, 110.0);
                let resp = ui.add_enabled(
                    field.enabled,
                    egui::TextEdit::singleline(&mut text)
                        .id(eid)
                        .desired_width(input_w),
                );
                let lbl = field.label.clone();
                let en = field.enabled;
                resp.widget_info(move || WidgetInfo::labeled(Role::TextInput, en, lbl.clone()));
                if resp.changed() {
                    if let Ok(n) = text.trim().parse::<f64>()
                        && n.is_finite()
                    {
                        values.insert(field.id.clone(), json!(n));
                    } else {
                        values.insert(field.id.clone(), Value::String(text.clone()));
                    }
                }
                if resp.lost_focus() {
                    let val_json = values
                        .get(&field.id)
                        .cloned()
                        .unwrap_or_else(|| Value::String(text.clone()));
                    events.push(json!({
                        "type": "change",
                        "field": field.id,
                        "value": val_json,
                        "values": snapshot_values_json(values),
                    }));
                }
            });
        }
        UiFieldKindJson::Toggle(default_b) => {
            let mut checked = value_as_bool(values.get(&field.id), *default_b);
            let resp = ui.add_enabled(
                field.enabled,
                egui::Checkbox::new(&mut checked, &field.label),
            );
            let lbl = field.label.clone();
            let en = field.enabled;
            resp.widget_info(move || WidgetInfo::labeled(Role::CheckBox, en, lbl.clone()));
            if resp.changed() {
                values.insert(field.id.clone(), Value::Bool(checked));
                events.push(json!({
                    "type": "change",
                    "field": field.id,
                    "value": checked,
                    "values": snapshot_values_json(values),
                }));
            }
        }
        UiFieldKindJson::Choice(options) => {
            let fallback = if !field.value.is_empty() {
                field.value.as_str()
            } else {
                options.first().map(String::as_str).unwrap_or("")
            };
            let current = value_as_display_string(values.get(&field.id), fallback);
            let mut next = current.clone();
            ui.horizontal_wrapped(|ui| {
                ui.label(format!("{}:", field.label));
                let combo_w = (ui.available_width() - 8.0).clamp(80.0, 210.0);
                ui.add_enabled_ui(field.enabled, |ui| {
                    let combo = egui::ComboBox::from_id_salt(eid)
                        .width(combo_w)
                        .selected_text(&current)
                        .show_ui(ui, |ui| {
                            for opt in options {
                                if ui.selectable_label(current == *opt, opt).clicked() {
                                    next = opt.clone();
                                }
                            }
                        });
                    let lbl = field.label.clone();
                    let en = field.enabled;
                    combo
                        .response
                        .widget_info(move || WidgetInfo::labeled(Role::ComboBox, en, lbl.clone()));
                });
            });
            if next != current {
                values.insert(field.id.clone(), Value::String(next.clone()));
                events.push(json!({
                    "type": "change",
                    "field": field.id,
                    "value": next,
                    "values": snapshot_values_json(values),
                }));
            }
        }
    }
}

fn render_action_button(
    ui: &mut egui::Ui,
    btn: &UiActionButtonSpec,
    values: &BTreeMap<String, Value>,
    events: &mut Vec<Value>,
) {
    let mut widget = if btn.danger {
        egui::Button::new(RichText::new(&btn.label).strong().color(Color32::WHITE))
            .fill(STOP_RED_FILL)
    } else if btn.primary {
        egui::Button::new(RichText::new(&btn.label).strong().color(Color32::WHITE))
            .fill(Color32::from_rgb(0x00, 0x79, 0x6B))
    } else {
        egui::Button::new(&btn.label)
    };
    let min_sz = if btn.primary || btn.danger {
        vec2(88.0, 28.0)
    } else {
        vec2(0.0, 28.0)
    };
    widget = widget.min_size(min_sz);
    let resp = ui.add_enabled(btn.enabled, widget);
    let lbl = btn.label.clone();
    let en = btn.enabled;
    resp.widget_info(move || WidgetInfo::labeled(Role::Button, en, lbl.clone()));
    if resp.clicked() {
        events.push(json!({
            "type": "button",
            "id": btn.id,
            "values": snapshot_values_json(values),
        }));
    }
}

fn render_table_element(
    ui: &mut egui::Ui,
    plugin_id: &str,
    workspace_id: &str,
    tbl: &UiTableSpec,
    values: &BTreeMap<String, Value>,
    events: &mut Vec<Value>,
) {
    if tbl.rows.is_empty() {
        let empty = tbl.empty_text.as_deref().unwrap_or("No items");
        ui.label(RichText::new(empty).small().weak());
        return;
    }
    let cols = tbl.columns.len().max(1);
    egui::ScrollArea::horizontal()
        .id_salt(("plugin_tbl_hscroll", plugin_id, workspace_id, &tbl.id))
        .show(ui, |ui| {
            egui::Grid::new(("plugin_table", plugin_id, workspace_id, &tbl.id))
                .num_columns(cols)
                .striped(true)
                .spacing(vec2(12.0, 4.0))
                .show(ui, |ui| {
                    for col in &tbl.columns {
                        ui.strong(&col.label);
                    }
                    ui.end_row();
                    for row in &tbl.rows {
                        if tbl.row_selectable {
                            let row_label = if row.cells.is_empty() {
                                row.id.clone()
                            } else {
                                row.cells.join(" - ")
                            };
                            let first_text =
                                row.cells.first().map(String::as_str).unwrap_or(&row.id);
                            let resp = ui.selectable_label(row.selected, first_text);
                            let acc = row_label;
                            resp.widget_info(move || {
                                WidgetInfo::labeled(Role::Button, true, acc.clone())
                            });
                            if resp.clicked() {
                                events.push(json!({
                                    "type": "row_select",
                                    "table_id": tbl.id,
                                    "row_id": row.id,
                                    "values": snapshot_values_json(values),
                                }));
                            }
                            for cell in row.cells.iter().skip(1) {
                                ui.label(cell);
                            }
                        } else {
                            for cell in &row.cells {
                                ui.label(cell);
                            }
                        }
                        ui.end_row();
                    }
                });
        });
}

fn render_vector_preview(ui: &mut egui::Ui, vp: &UiVectorPreviewSpec) {
    let size = vec2((ui.available_width() - 4.0).clamp(180.0, 480.0), 210.0);
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    let acc_label = vp
        .badge
        .clone()
        .unwrap_or_else(|| format!("Vector preview {}", vp.id));
    resp.widget_info(move || WidgetInfo::labeled(Role::Image, true, acc_label.clone()));

    let p = ui.painter_at(rect);
    let bg = Color32::from_rgb(0x10, 0x14, 0x19);
    p.rect_filled(rect, CornerRadius::same(5), bg);
    p.rect_stroke(
        rect,
        CornerRadius::same(5),
        Stroke::new(1.5, Color32::from_gray(82)),
        StrokeKind::Inside,
    );

    let contours: Vec<rslaser_model::Contour> =
        vp.contours.iter().map(ContourJsonDto::to_model).collect();
    let geom = rslaser_nest::shapes::extract_contour_geometry(&contours, 0.15);

    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for solid in &geom.solids {
        for &[x, y] in &solid.outer {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
        for hole in &solid.holes {
            for &[x, y] in hole {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    for poly in &geom.open_polylines {
        for &[x, y] in poly {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    }

    if min_x.is_finite() {
        let bw = (max_x - min_x).max(1e-3);
        let bh = (max_y - min_y).max(1e-3);
        let pad = 26.0_f32;
        let scale = ((rect.width() - pad * 2.0).max(20.0) / bw as f32)
            .min((rect.height() - pad * 2.0).max(20.0) / bh as f32);
        let drawn_w = bw as f32 * scale;
        let drawn_h = bh as f32 * scale;
        let ox = rect.center().x - drawn_w * 0.5;
        let oy = rect.center().y + drawn_h * 0.5;
        let to_px = |xy: [f64; 2]| -> Pos2 {
            pos2(
                ox + (xy[0] - min_x) as f32 * scale,
                oy - (xy[1] - min_y) as f32 * scale,
            )
        };

        let outer_stroke = Stroke::new(2.2, Color32::from_rgb(0x00, 0xE5, 0xB0));
        let hole_stroke = Stroke::new(1.8, Color32::from_rgb(0xFF, 0xB3, 0x00));
        let open_stroke = Stroke::new(1.6, Color32::from_rgb(0x56, 0xB4, 0xE9));

        for solid in &geom.solids {
            let fill = if solid.depth == 0 {
                Color32::from_rgba_unmultiplied(0x00, 0x9E, 0x73, 45)
            } else {
                Color32::from_rgba_unmultiplied(0x00, 0xB8, 0x8A, 60)
            };
            let (verts, tris) =
                rslaser_nest::shapes::triangulate_ring_with_holes(&solid.outer, &solid.holes);
            if !verts.is_empty() && !tris.is_empty() {
                let mut mesh = egui::Mesh::default();
                mesh.vertices.reserve(verts.len());
                for v in verts {
                    mesh.vertices.push(egui::epaint::Vertex {
                        pos: to_px(v),
                        uv: egui::epaint::WHITE_UV,
                        color: fill,
                    });
                }
                mesh.indices.reserve(tris.len() * 3);
                for t in tris {
                    mesh.indices.push(t[0]);
                    mesh.indices.push(t[1]);
                    mesh.indices.push(t[2]);
                }
                p.add(egui::Shape::mesh(mesh));
            }

            let mut outer_pts: Vec<Pos2> = solid.outer.iter().map(|&q| to_px(q)).collect();
            if outer_pts.len() >= 2 {
                if outer_pts.first() != outer_pts.last() {
                    outer_pts.push(outer_pts[0]);
                }
                p.add(egui::Shape::line(outer_pts, outer_stroke));
            }

            for hole in &solid.holes {
                let mut hole_pts: Vec<Pos2> = hole.iter().map(|&q| to_px(q)).collect();
                if hole_pts.len() >= 2 {
                    if hole_pts.first() != hole_pts.last() {
                        hole_pts.push(hole_pts[0]);
                    }
                    p.add(egui::Shape::line(hole_pts, hole_stroke));
                }
            }
        }

        for poly in &geom.open_polylines {
            let open_pts: Vec<Pos2> = poly.iter().map(|&q| to_px(q)).collect();
            if open_pts.len() >= 2 {
                p.add(egui::Shape::line(open_pts, open_stroke));
            }
        }
    }

    p.text(
        pos2(rect.center().x, rect.max.y - 10.0),
        Align2::CENTER_CENTER,
        format!(
            "{:.1} × {:.1} mm · {} hole(s)",
            vp.width_mm, vp.height_mm, vp.hole_count
        ),
        FontId::monospace(10.0),
        Color32::from_gray(210),
    );
    if let Some(ref b) = vp.badge {
        let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
        ui.label(RichText::new(b).small().color(tokens.success));
    }
    if let Some(ref cap) = vp.caption {
        ui.label(RichText::new(cap).small().weak());
    }
}

fn render_xy_pad_gauge(ui: &mut egui::Ui, g: &UiXyPadGaugeSpec) {
    ui.horizontal_top(|ui| {
        let size = vec2(116.0, 116.0);
        let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
        let lbl = if g.label.is_empty() {
            g.id.clone()
        } else {
            g.label.clone()
        };
        resp.widget_info(move || WidgetInfo::labeled(Role::Image, true, lbl.clone()));

        let p = ui.painter_at(rect);
        p.rect_filled(
            rect,
            CornerRadius::same(4),
            Color32::from_rgb(0x12, 0x16, 0x1C),
        );
        p.rect_stroke(
            rect,
            CornerRadius::same(4),
            Stroke::new(1.0, Color32::from_gray(85)),
            StrokeKind::Inside,
        );
        let c = rect.center();
        let r = rect.width() * 0.43;
        p.line_segment(
            [pos2(rect.min.x + 6.0, c.y), pos2(rect.max.x - 6.0, c.y)],
            Stroke::new(1.0, Color32::from_gray(42)),
        );
        p.line_segment(
            [pos2(c.x, rect.min.y + 6.0), pos2(c.x, rect.max.y - 6.0)],
            Stroke::new(1.0, Color32::from_gray(42)),
        );
        p.circle_stroke(
            c,
            r * (g.outer_saturation as f32).clamp(0.1, 1.0),
            Stroke::new(1.0, Color32::from_rgb(0x56, 0xB4, 0xE9)),
        );
        p.circle_stroke(
            c,
            r * (g.inner_deadzone as f32).clamp(0.02, 0.9),
            Stroke::new(1.0, Color32::from_rgb(0xF5, 0xB4, 0x00)),
        );
        let sx = (g.x as f32).clamp(-1.0, 1.0);
        let sy = (g.y as f32).clamp(-1.0, 1.0);
        let dot = pos2(c.x + sx * r, c.y - sy * r);
        let active = (sx * sx + sy * sy).sqrt() > g.inner_deadzone as f32;
        p.circle_filled(
            dot,
            4.5,
            if active {
                Color32::from_rgb(0x00, 0xE5, 0xB0)
            } else {
                Color32::from_gray(190)
            },
        );

        ui.vertical(|ui| {
            ui.strong(&g.label);
            ui.label(
                RichText::new(format!(
                    "XY: ({:+.2}, {:+.2})  D-Pad: ({:+}, {:+})",
                    g.x, g.y, g.dpad[0], g.dpad[1]
                ))
                .monospace()
                .small(),
            );
            ui.add(
                egui::ProgressBar::new((g.curved_output.abs() as f32).clamp(0.0, 1.0))
                    .desired_width(150.0)
                    .text(format!("Output {:+.2}", g.curved_output)),
            );
            if !g.status.is_empty() {
                ui.label(RichText::new(&g.status).small().weak());
            }
        });
    });
}

fn render_image_png_base64(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    plugin_id: &str,
    workspace_id: &str,
    img: &UiImagePngSpec,
    cache: &mut BTreeMap<String, egui::TextureHandle>,
) {
    if img.data_b64.is_empty() {
        return;
    }
    let hash = simple_fnv64(img.data_b64.as_bytes());
    let cache_key = format!("{plugin_id}::{workspace_id}::{}::{hash:016x}", img.id);
    if !cache.contains_key(&cache_key)
        && let Some(bytes) = decode_base64(&img.data_b64)
        && let Ok(pixmap) = tiny_skia::Pixmap::decode_png(&bytes)
    {
        let w = pixmap.width() as usize;
        let h = pixmap.height() as usize;
        let mut rgba = Vec::with_capacity(w * h * 4);
        for px in pixmap.pixels() {
            let c = px.demultiply();
            rgba.push(c.red());
            rgba.push(c.green());
            rgba.push(c.blue());
            rgba.push(c.alpha());
        }
        let color_img = egui::ColorImage::from_rgba_unmultiplied([w, h], &rgba);
        let tex = ctx.load_texture(cache_key.clone(), color_img, egui::TextureOptions::LINEAR);
        cache.insert(cache_key.clone(), tex);
    }
    if let Some(tex) = cache.get(&cache_key) {
        let tex_size = tex.resolution_vec2();
        let max_w = ui.available_width().clamp(80.0, 320.0);
        let max_h = 200.0_f32;
        let scale = (max_w / tex_size.x.max(1.0))
            .min(max_h / tex_size.y.max(1.0))
            .min(2.0);
        let draw_size = tex_size * scale.max(0.01);
        ui.image(egui::load::SizedTexture::new(tex.id(), draw_size));
        if let Some(ref cap) = img.caption {
            ui.label(RichText::new(cap).small().weak());
        }
    }
}

fn simple_fnv64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Pure-Rust RFC 4648 standard base64 decoder (ignores ASCII whitespace).
fn decode_base64(input: &str) -> Option<Vec<u8>> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if clean.is_empty() {
        return Some(Vec::new());
    }
    if !clean.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for chunk in clean.chunks_exact(4) {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2])?;
            out.push(((b & 0x0F) << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3])?;
                out.push(((c & 0x03) << 6) | d);
            }
        }
    }
    Some(out)
}

/// Convert a [`PluginManager`] effect into a `rslaser_model::Part` list helper if needed.
pub fn normalize_effect_parts(parts: Vec<Part>, base_uid: u64) -> Vec<Part> {
    parts
        .into_iter()
        .enumerate()
        .map(|(i, mut p)| {
            if p.uid == 0 {
                p.uid = base_uid + i as u64;
            }
            p
        })
        .collect()
}

/// Render a generic right-aligned footer close button for modal helpers.
pub fn show_close_footer(ui: &mut egui::Ui) -> bool {
    let mut close = false;
    ui.separator();
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui
                .add(egui::Button::new("Close").min_size(vec2(76.0, 28.0)))
                .clicked()
            {
                close = true;
            }
        });
    });
    close
}
