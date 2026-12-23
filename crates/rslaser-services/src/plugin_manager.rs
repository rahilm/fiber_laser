//! Downloadable external add-on `PluginManager` with unified Wasm (`wasmtime 52.0`)
//! and `native-ipc` (stdio JSONL) worker hosts (`plugins/PROTOCOL.md`).
//!
//! Core `rslaser` contains zero product-specific add-on logic: add-ons are fetched from
//! `rslaser-plugin-index.json`, verified (size, outer SHA-256, archive integrity, and
//! optional Ed25519 signature), installed with `enabled = false` by default, and run on
//! dedicated background OS threads only when explicitly enabled by the user.

use crate::plugin_ui::RichUiPanelSpec;
use crate::wasm_plugins::{
    DEFAULT_FUEL_LIMIT, MAX_HTTP_REDIRECTS, Permissions, PluginError, PluginHostEffect,
    PluginHostPolicy, PluginManifest, WasmHostState, WasmSandbox, build_http_agent,
    is_loopback_host, is_reserved_command_id, is_safe_relative_path, is_valid_plugin_id,
    parse_url_parts, parse_verifying_key_hex, resolve_redirect_url, sha256_hex,
    verify_rsplugin_bytes, wit,
};
use arc_swap::ArcSwap;
use crossbeam_channel::{Receiver, Sender, unbounded};
use ed25519_dalek::VerifyingKey;
use indexmap::IndexMap;
use parking_lot::{Mutex, RwLock};
use rslaser_machine::MachineApi;
use rslaser_notify::secrets::SecretStore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Cursor, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tempfile::NamedTempFile;
use zip::ZipArchive;

pub const DEFAULT_PLUGIN_REPO_URL: &str =
    "https://github.com/rahilm/fiber_laser/releases/latest/download/rslaser-plugin-index.json";
pub const MAX_INDEX_BYTES: u64 = 4 * 1024 * 1024;
pub const MAX_BUNDLE_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_EXTRACTED_BYTES: u64 = 128 * 1024 * 1024;
pub const PENDANT_WATCHDOG_TIMEOUT_MS: u64 = 350;
const PENDANT_WATCHDOG_TICK: Duration = Duration::from_millis(50);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(60);
const WORKER_FUEL_LIMIT: u64 = 200_000_000;
const SHUTDOWN_WAIT_TIMEOUT: Duration = Duration::from_millis(500);

fn default_runtime() -> String {
    "wasm".to_string()
}

fn default_platform() -> String {
    "any".to_string()
}

fn default_repositories() -> Vec<String> {
    vec![DEFAULT_PLUGIN_REPO_URL.to_string()]
}

/// Canonical host platform identifier matching `plugins/PROTOCOL.md` §1.
pub fn current_host_platform() -> &'static str {
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "linux-x86_64"
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "linux-aarch64"
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        "windows-x86_64"
    } else if cfg!(all(target_os = "windows", target_arch = "aarch64")) {
        "windows-aarch64"
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "macos-aarch64"
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        "macos-x86_64"
    } else {
        "unknown"
    }
}

/// True when `platform` is universal (`"any"` / empty) or matches [`current_host_platform`].
pub fn platform_matches(platform: &str) -> bool {
    let p = platform.trim();
    p.is_empty() || p == "any" || p == current_host_platform()
}

fn current_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn parse_version_tuple(version: &str) -> Vec<u64> {
    version
        .split(['.', '-', '+'])
        .map(|part| part.parse::<u64>().unwrap_or(0))
        .collect()
}

/// Repository index document (`rslaser-plugin-index.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginIndex {
    pub format: String,
    pub version: u32,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub plugins: Vec<IndexPlugin>,
}

/// Grouped plugin entry inside `rslaser-plugin-index.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexPlugin {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub homepage: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub authors: Vec<String>,
    #[serde(default)]
    pub license: Option<String>,
    #[serde(default)]
    pub versions: Vec<IndexVersion>,
}

/// Single release artifact inside [`IndexPlugin::versions`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexVersion {
    pub version: String,
    #[serde(default = "default_runtime")]
    pub runtime: String,
    #[serde(default = "default_platform")]
    pub platform: String,
    pub url: String,
    pub sha256: String,
    pub size: u64,
    pub api: String,
    pub rslaser: String,
    pub entry: String,
    #[serde(default)]
    pub permissions: Permissions,
    #[serde(default)]
    pub signature_ed25519_pubkey: Option<String>,
    #[serde(default)]
    pub published: Option<String>,
}

/// Platform-filtered catalog entry exposed by [`PluginManager::catalog`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogPluginEntry {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub repo_url: String,
    pub homepage: Option<String>,
    pub source: Option<String>,
    pub authors: Vec<String>,
    pub license: Option<String>,
    pub selected_version: IndexVersion,
    pub compatible_versions: Vec<IndexVersion>,
    pub resolved_url: String,
}

/// Installed plugin metadata persisted in `<plugins_dir>/installed.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledPluginRecord {
    pub manifest: PluginManifest,
    pub wasm_or_entry_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_sha256: Option<String>,
    pub install_dir: PathBuf,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub accepted_permissions: Permissions,
    #[serde(default)]
    pub granted_hosts: Vec<String>,
    #[serde(default)]
    pub signature_verified: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct InstalledStateFile {
    #[serde(default = "default_repositories")]
    repositories: Vec<String>,
    #[serde(default)]
    installed: IndexMap<String, InstalledPluginRecord>,
}

impl Default for InstalledStateFile {
    fn default() -> Self {
        Self {
            repositories: default_repositories(),
            installed: IndexMap::new(),
        }
    }
}

/// Machine status snapshot pushed to active `native-ipc` pendant add-ons.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendantMachineStatus {
    pub connected: bool,
    pub faulted: bool,
    pub armed: bool,
    pub homed: bool,
    pub require_homed: bool,
    pub job_busy: bool,
    pub red_light_on: bool,
}

/// Zero-emission host motion sink for `native-ipc` plugins with `permissions.pendant = true`.
/// Intentionally exposes NO arm, shutter, or laser-emission methods.
pub trait PendantHostSink: Send + Sync {
    fn jog_start(&self, axis: &str, dir: i32, fast: bool);
    fn jog_stop(&self, axis: Option<&str>);
    fn jog_keepalive(&self);
    fn jog_step(&self, axis: &str, dir: i32, step_mm: f64, fast: bool);
    fn emergency_stop(&self, reason: &str);
    fn pause_job(&self);
    fn set_red_light(&self, on: bool) -> Result<(), String>;
    fn home_xy(&self);
}

/// Default no-op sink used when no [`MachineApi`] handle is attached.
#[derive(Debug, Default)]
pub struct NoopPendantSink;

impl PendantHostSink for NoopPendantSink {
    fn jog_start(&self, _axis: &str, _dir: i32, _fast: bool) {}
    fn jog_stop(&self, _axis: Option<&str>) {}
    fn jog_keepalive(&self) {}
    fn jog_step(&self, _axis: &str, _dir: i32, _step_mm: f64, _fast: bool) {}
    fn emergency_stop(&self, _reason: &str) {}
    fn pause_job(&self) {}
    fn set_red_light(&self, _on: bool) -> Result<(), String> {
        Ok(())
    }
    fn home_xy(&self) {}
}

/// Optional UI callback invoked immediately when a pendant requests emergency stop.
pub type EmergencyStopHook = Arc<dyn Fn(&str) + Send + Sync>;

/// Zero-emission [`PendantHostSink`] backed by [`rslaser_machine::MachineApi`].
pub struct MachineApiPendantSink {
    machine: Arc<dyn MachineApi>,
    on_estop: Option<EmergencyStopHook>,
}

impl MachineApiPendantSink {
    pub fn new(machine: Arc<dyn MachineApi>) -> Self {
        Self {
            machine,
            on_estop: None,
        }
    }

    pub fn with_estop_hook(mut self, hook: EmergencyStopHook) -> Self {
        self.on_estop = Some(hook);
        self
    }
}

impl PendantHostSink for MachineApiPendantSink {
    fn jog_start(&self, axis: &str, dir: i32, fast: bool) {
        self.machine.jog_start(axis, dir, fast);
    }

    fn jog_stop(&self, axis: Option<&str>) {
        self.machine.jog_stop(axis);
    }

    fn jog_keepalive(&self) {
        self.machine.jog_keepalive();
    }

    fn jog_step(&self, axis: &str, dir: i32, step_mm: f64, fast: bool) {
        self.machine.jog_step(axis, dir, step_mm, fast);
    }

    fn emergency_stop(&self, reason: &str) {
        self.machine.safe_halt(reason);
        if let Some(hook) = &self.on_estop {
            hook(reason);
        }
    }

    fn pause_job(&self) {
        self.machine.pause();
    }

    fn set_red_light(&self, on: bool) -> Result<(), String> {
        self.machine.set_output("red_light", on)
    }

    fn home_xy(&self) {
        self.machine.home("XY");
    }
}

/// Serializable command metadata matching both WIT and `native-ipc` `describe` responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandMetaDto {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub min_mode: String,
    #[serde(default)]
    pub checkable: bool,
    #[serde(default)]
    pub workspace: Option<String>,
}

/// Serializable workspace metadata matching both WIT and `native-ipc` `describe` responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceMetaDto {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub order: u32,
    #[serde(default)]
    pub min_mode: String,
    #[serde(default)]
    pub slot: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

/// Unified metadata record returned by both Wasm and `native-ipc` plugins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginMetadataDto {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub api_version: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub commands: Vec<CommandMetaDto>,
    #[serde(default)]
    pub workspaces: Vec<WorkspaceMetaDto>,
}

impl From<wit::rslaser::plugin::types::PluginMetadata> for PluginMetadataDto {
    fn from(m: wit::rslaser::plugin::types::PluginMetadata) -> Self {
        Self {
            id: m.id,
            name: m.name,
            version: m.version,
            api_version: m.api_version,
            summary: m.summary,
            commands: m
                .commands
                .into_iter()
                .map(|c| CommandMetaDto {
                    id: c.id,
                    label: c.label,
                    min_mode: c.min_mode,
                    checkable: c.checkable,
                    workspace: c.workspace,
                })
                .collect(),
            workspaces: m
                .workspaces
                .into_iter()
                .map(|w| WorkspaceMetaDto {
                    id: w.id,
                    title: w.title,
                    icon: w.icon,
                    order: w.order,
                    min_mode: w.min_mode,
                    slot: w.slot,
                    description: w.description,
                })
                .collect(),
        }
    }
}

/// Dynamic UI slot contribution from an enabled plugin.
#[derive(Debug, Clone)]
pub struct ActiveSlotContribution {
    pub plugin_id: String,
    pub plugin_name: String,
    pub plugin_version: String,
    pub runtime: String,
    pub workspace: WorkspaceMetaDto,
    pub status_pill: Option<String>,
    pub busy: bool,
    pub last_error: Option<String>,
}

type RepaintCallback = Arc<dyn Fn() + Send + Sync>;

struct ActiveWorkerShared {
    runtime: String,
    metadata: RwLock<Option<PluginMetadataDto>>,
    panels: ArcSwap<IndexMap<String, Arc<RichUiPanelSpec>>>,
    status_pills: ArcSwap<IndexMap<String, String>>,
    busy: AtomicBool,
    last_error: RwLock<Option<String>>,
    effects_tx: Sender<PluginHostEffect>,
    repaint_cb: Arc<RwLock<Option<RepaintCallback>>>,
    jog_active: AtomicBool,
    last_alive_ms: AtomicU64,
    shutdown_flag: AtomicBool,
}

impl ActiveWorkerShared {
    fn new(
        runtime: String,
        effects_tx: Sender<PluginHostEffect>,
        repaint_cb: Arc<RwLock<Option<RepaintCallback>>>,
    ) -> Self {
        Self {
            runtime,
            metadata: RwLock::new(None),
            panels: ArcSwap::from_pointee(IndexMap::new()),
            status_pills: ArcSwap::from_pointee(IndexMap::new()),
            busy: AtomicBool::new(false),
            last_error: RwLock::new(None),
            effects_tx,
            repaint_cb,
            jog_active: AtomicBool::new(false),
            last_alive_ms: AtomicU64::new(current_unix_ms()),
            shutdown_flag: AtomicBool::new(false),
        }
    }

    fn notify_repaint(&self) {
        if let Some(cb) = self.repaint_cb.read().clone() {
            cb();
        }
    }

    fn set_error(&self, msg: impl Into<String>) {
        *self.last_error.write() = Some(msg.into());
    }

    fn clear_error(&self) {
        *self.last_error.write() = None;
    }

    fn store_panel(&self, workspace_id: &str, panel: RichUiPanelSpec) {
        let pill = panel.status_pill.clone();
        let panel_arc = Arc::new(panel);
        self.panels.rcu(|current| {
            let mut next = (**current).clone();
            next.insert(workspace_id.to_string(), Arc::clone(&panel_arc));
            next
        });
        if let Some(p) = pill {
            self.status_pills.rcu(|current| {
                let mut next = (**current).clone();
                next.insert(workspace_id.to_string(), p.clone());
                next
            });
        } else {
            self.status_pills.rcu(|current| {
                if !current.contains_key(workspace_id) {
                    return (**current).clone();
                }
                let mut next = (**current).clone();
                next.shift_remove(workspace_id);
                next
            });
        }
    }

    fn latest_panel(&self, workspace_id: &str) -> Option<Arc<RichUiPanelSpec>> {
        self.panels.load().get(workspace_id).cloned()
    }

    fn status_pill(&self, workspace_id: &str) -> Option<String> {
        self.status_pills.load().get(workspace_id).cloned()
    }
}

struct BusyGuard<'a>(&'a AtomicBool);

impl<'a> BusyGuard<'a> {
    fn acquire(flag: &'a AtomicBool) -> Self {
        flag.store(true, Ordering::Release);
        Self(flag)
    }
}

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

enum WasmCmd {
    RenderWorkspace {
        workspace_id: String,
        state_json: String,
    },
    UiEvent {
        workspace_id: String,
        event_json: String,
    },
    InvokeCommand {
        cmd_id: String,
        args_json: String,
    },
    SetJobActive(bool),
    Shutdown,
}

struct WasmPluginWorker {
    shared: Arc<ActiveWorkerShared>,
    cmd_tx: Sender<WasmCmd>,
    join: Option<JoinHandle<()>>,
}

impl WasmPluginWorker {
    fn start(
        record: &InstalledPluginRecord,
        settings_file: PathBuf,
        secret_store: Arc<SecretStore>,
        effects_tx: Sender<PluginHostEffect>,
        repaint_cb: Arc<RwLock<Option<RepaintCallback>>>,
    ) -> Result<Self, PluginError> {
        let entry_path = record.install_dir.join(&record.manifest.entry);
        let component_bytes = fs::read(&entry_path).map_err(|e| {
            PluginError::Package(format!(
                "failed reading Wasm component '{}': {e}",
                entry_path.display()
            ))
        })?;
        let shared = Arc::new(ActiveWorkerShared::new(
            record.manifest.runtime.clone(),
            effects_tx,
            repaint_cb,
        ));
        let (cmd_tx, cmd_rx) = unbounded::<WasmCmd>();
        let (ready_tx, ready_rx) = unbounded::<Result<PluginMetadataDto, PluginError>>();

        let plugin_id = record.manifest.id.clone();
        let policy = PluginHostPolicy {
            plugin_id: plugin_id.clone(),
            permissions: record.accepted_permissions.clone(),
            granted_hosts: record.granted_hosts.clone(),
            service_machine_authority: false,
            job_active: false,
        };
        let worker_shared = Arc::clone(&shared);
        let join = thread::Builder::new()
            .name(format!("rsplugin-wasm-{plugin_id}"))
            .spawn(move || {
                let sandbox = match WasmSandbox::new(WORKER_FUEL_LIMIT.max(DEFAULT_FUEL_LIMIT)) {
                    Ok(s) => s,
                    Err(e) => {
                        let _ = ready_tx.send(Err(e));
                        return;
                    }
                };
                let mut host_state = WasmHostState::new(policy);
                host_state.secret_store = Some(secret_store);
                host_state.settings_file = Some(settings_file);
                host_state.load_settings_file();

                let (mut store, bindings, meta_wit) =
                    match sandbox.instantiate_live(&component_bytes, host_state) {
                        Ok(res) => res,
                        Err(e) => {
                            worker_shared.set_error(e.to_string());
                            let _ = ready_tx.send(Err(e));
                            return;
                        }
                    };
                let meta: PluginMetadataDto = meta_wit.into();
                *worker_shared.metadata.write() = Some(meta.clone());
                let _ = ready_tx.send(Ok(meta.clone()));

                // Activate and perform initial workspace renders off the caller thread.
                {
                    let _busy = BusyGuard::acquire(&worker_shared.busy);
                    let _ = store.set_fuel(sandbox.fuel_limit());
                    match bindings.call_on_activate(&mut store) {
                        Ok(Ok(())) => worker_shared.clear_error(),
                        Ok(Err(e)) => worker_shared.set_error(format!("on-activate failed: {e}")),
                        Err(e) => worker_shared.set_error(format!("on-activate trap: {e}")),
                    }
                    forward_wasm_effects(&mut store, &worker_shared.effects_tx);
                    for ws in &meta.workspaces {
                        let _ = store.set_fuel(sandbox.fuel_limit());
                        match bindings.call_render_workspace(&mut store, &ws.id, "{}") {
                            Ok(Ok(json_str)) => {
                                if let Some(spec) = RichUiPanelSpec::try_parse_panel_json(&json_str)
                                {
                                    worker_shared.store_panel(&ws.id, spec);
                                }
                            }
                            Ok(Err(e)) => {
                                worker_shared.set_error(format!("render '{}' failed: {e}", ws.id));
                            }
                            Err(e) => {
                                worker_shared.set_error(format!("render '{}' trap: {e}", ws.id));
                            }
                        }
                        forward_wasm_effects(&mut store, &worker_shared.effects_tx);
                    }
                    worker_shared.notify_repaint();
                }

                while let Ok(cmd) = cmd_rx.recv() {
                    match cmd {
                        WasmCmd::RenderWorkspace {
                            workspace_id,
                            state_json,
                        } => {
                            let _busy = BusyGuard::acquire(&worker_shared.busy);
                            let _ = store.set_fuel(sandbox.fuel_limit());
                            match bindings.call_render_workspace(
                                &mut store,
                                &workspace_id,
                                &state_json,
                            ) {
                                Ok(Ok(json_str)) => {
                                    if let Some(spec) =
                                        RichUiPanelSpec::try_parse_panel_json(&json_str)
                                    {
                                        worker_shared.store_panel(&workspace_id, spec);
                                    }
                                    worker_shared.clear_error();
                                }
                                Ok(Err(e)) => worker_shared.set_error(e),
                                Err(e) => worker_shared.set_error(format!("wasm trap: {e}")),
                            }
                            forward_wasm_effects(&mut store, &worker_shared.effects_tx);
                            worker_shared.notify_repaint();
                        }
                        WasmCmd::UiEvent {
                            workspace_id,
                            event_json,
                        } => {
                            let _busy = BusyGuard::acquire(&worker_shared.busy);
                            let _ = store.set_fuel(sandbox.fuel_limit());
                            match bindings.call_on_ui_event(&mut store, &workspace_id, &event_json)
                            {
                                Ok(Ok(json_str)) => {
                                    if let Some(spec) =
                                        RichUiPanelSpec::try_parse_panel_json(&json_str)
                                    {
                                        worker_shared.store_panel(&workspace_id, spec);
                                    }
                                    worker_shared.clear_error();
                                }
                                Ok(Err(e)) => worker_shared.set_error(e),
                                Err(e) => worker_shared.set_error(format!("wasm trap: {e}")),
                            }
                            forward_wasm_effects(&mut store, &worker_shared.effects_tx);
                            worker_shared.notify_repaint();
                        }
                        WasmCmd::InvokeCommand { cmd_id, args_json } => {
                            let _busy = BusyGuard::acquire(&worker_shared.busy);
                            let _ = store.set_fuel(sandbox.fuel_limit());
                            match bindings.call_invoke_command(&mut store, &cmd_id, &args_json) {
                                Ok(Ok(_)) => worker_shared.clear_error(),
                                Ok(Err(e)) => worker_shared.set_error(e),
                                Err(e) => worker_shared.set_error(format!("wasm trap: {e}")),
                            }
                            forward_wasm_effects(&mut store, &worker_shared.effects_tx);
                            worker_shared.notify_repaint();
                        }
                        WasmCmd::SetJobActive(active) => {
                            store.data_mut().policy.job_active = active;
                        }
                        WasmCmd::Shutdown => break,
                    }
                }
            })
            .map_err(|e| PluginError::Runtime(format!("spawn wasm worker failed: {e}")))?;

        match ready_rx.recv_timeout(HANDSHAKE_TIMEOUT) {
            Ok(Ok(_meta)) => Ok(Self {
                shared,
                cmd_tx,
                join: Some(join),
            }),
            Ok(Err(e)) => {
                let _ = join.join();
                Err(e)
            }
            Err(_) => {
                let _ = cmd_tx.send(WasmCmd::Shutdown);
                let _ = join.join();
                Err(PluginError::Runtime(format!(
                    "wasm plugin '{}' describe() timed out",
                    record.manifest.id
                )))
            }
        }
    }

    fn shutdown(&mut self) {
        self.shared.shutdown_flag.store(true, Ordering::SeqCst);
        let _ = self.cmd_tx.send(WasmCmd::Shutdown);
        if let Some(h) = self.join.take() {
            let _ = h.join();
        }
    }
}

fn forward_wasm_effects(store: &mut wasmtime::Store<WasmHostState>, tx: &Sender<PluginHostEffect>) {
    for eff in store.data_mut().drain_effects() {
        let _ = tx.send(eff);
    }
}

enum NativeWriteCmd {
    Line(Value),
    Shutdown,
}

struct NativeIpcWorker {
    shared: Arc<ActiveWorkerShared>,
    pendant_allowed: bool,
    pendant_sink: Arc<dyn PendantHostSink>,
    write_tx: Sender<NativeWriteCmd>,
    watchdog_stop_tx: Option<Sender<()>>,
    next_req_id: AtomicU64,
    pending_panel_ws: Arc<Mutex<IndexMap<u64, String>>>,
    child: Arc<Mutex<Option<Child>>>,
    writer_join: Option<JoinHandle<()>>,
    reader_join: Option<JoinHandle<()>>,
    stderr_join: Option<JoinHandle<()>>,
    watchdog_join: Option<JoinHandle<()>>,
}

fn is_valid_pendant_axis(axis: &str) -> bool {
    matches!(axis, "X" | "Y" | "Z" | "W")
}

fn load_plugin_settings_map(path: &Path, plugin_id: &str) -> IndexMap<String, Value> {
    let mut out = IndexMap::new();
    let Ok(text) = fs::read_to_string(path) else {
        return out;
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text) else {
        return out;
    };
    let prefix = format!("plugin.{plugin_id}.");
    for (k, v) in map {
        if k.starts_with(&prefix) {
            out.insert(k, v);
        }
    }
    out
}

fn persist_plugin_settings_map(
    path: &Path,
    plugin_id: &str,
    map: &IndexMap<String, Value>,
) -> Result<(), PluginError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let prefix = format!("plugin.{plugin_id}.");
    let mut obj = serde_json::Map::new();
    for (k, v) in map {
        if k.starts_with(&prefix) {
            obj.insert(k.clone(), v.clone());
        }
    }
    let bytes = serde_json::to_vec_pretty(&Value::Object(obj))
        .map_err(|e| PluginError::Runtime(format!("settings serialization failed: {e}")))?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(&bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| PluginError::Io(e.error))?;
    Ok(())
}

fn dispatch_pendant_cmd(
    cmd: &Value,
    sink: &Arc<dyn PendantHostSink>,
    shared: &ActiveWorkerShared,
) -> Result<(), String> {
    let kind = cmd
        .get("kind")
        .and_then(Value::as_str)
        .ok_or_else(|| "pendant_cmd missing 'kind'".to_string())?;
    match kind {
        "jog_start" => {
            let axis = cmd
                .get("axis")
                .and_then(Value::as_str)
                .ok_or_else(|| "jog_start missing axis".to_string())?;
            if !is_valid_pendant_axis(axis) {
                return Err(format!("invalid jog axis '{axis}'"));
            }
            let dir = cmd
                .get("direction")
                .and_then(Value::as_i64)
                .ok_or_else(|| "jog_start missing direction".to_string())?;
            if dir != 1 && dir != -1 {
                return Err(format!("invalid jog direction '{dir}'"));
            }
            let fast = cmd.get("fast").and_then(Value::as_bool).unwrap_or(false);
            shared.jog_active.store(true, Ordering::Release);
            shared
                .last_alive_ms
                .store(current_unix_ms(), Ordering::Release);
            sink.jog_start(axis, dir as i32, fast);
            Ok(())
        }
        "jog_stop" => {
            let axis = match cmd.get("axis") {
                None | Some(Value::Null) => None,
                Some(Value::String(s)) if is_valid_pendant_axis(s) => Some(s.as_str()),
                Some(other) => return Err(format!("invalid jog_stop axis '{other}'")),
            };
            if axis.is_none() {
                shared.jog_active.store(false, Ordering::Release);
            }
            sink.jog_stop(axis);
            Ok(())
        }
        "jog_keepalive" => {
            shared
                .last_alive_ms
                .store(current_unix_ms(), Ordering::Release);
            sink.jog_keepalive();
            Ok(())
        }
        "jog_step" => {
            let axis = cmd
                .get("axis")
                .and_then(Value::as_str)
                .ok_or_else(|| "jog_step missing axis".to_string())?;
            if !is_valid_pendant_axis(axis) {
                return Err(format!("invalid jog_step axis '{axis}'"));
            }
            let dir = cmd
                .get("direction")
                .and_then(Value::as_i64)
                .ok_or_else(|| "jog_step missing direction".to_string())?;
            if dir != 1 && dir != -1 {
                return Err(format!("invalid jog_step direction '{dir}'"));
            }
            let step_mm = cmd
                .get("step_mm")
                .and_then(Value::as_f64)
                .ok_or_else(|| "jog_step missing step_mm".to_string())?;
            if !step_mm.is_finite() || step_mm <= 0.0 {
                return Err(format!("invalid jog_step step_mm '{step_mm}'"));
            }
            let fast = cmd.get("fast").and_then(Value::as_bool).unwrap_or(false);
            sink.jog_step(axis, dir as i32, step_mm, fast);
            Ok(())
        }
        "emergency_stop" => {
            let reason = cmd
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("pendant emergency stop");
            shared.jog_active.store(false, Ordering::Release);
            sink.emergency_stop(reason);
            Ok(())
        }
        "pause_job" => {
            sink.pause_job();
            Ok(())
        }
        "set_red_light" => {
            let on = cmd
                .get("on")
                .and_then(Value::as_bool)
                .ok_or_else(|| "set_red_light missing boolean 'on'".to_string())?;
            sink.set_red_light(on)
        }
        "home_xy" => {
            sink.home_xy();
            Ok(())
        }
        other => Err(format!(
            "refused unsupported/non-pendant command kind '{other}'"
        )),
    }
}

impl NativeIpcWorker {
    fn start(
        record: &InstalledPluginRecord,
        settings_file: PathBuf,
        extra_env: &IndexMap<String, String>,
        pendant_sink: Arc<dyn PendantHostSink>,
        effects_tx: Sender<PluginHostEffect>,
        repaint_cb: Arc<RwLock<Option<RepaintCallback>>>,
        initial_status: Option<PendantMachineStatus>,
    ) -> Result<Self, PluginError> {
        let exe_path = record.install_dir.join(&record.manifest.entry);
        if !exe_path.is_file() {
            return Err(PluginError::Package(format!(
                "native-ipc binary missing: '{}'",
                exe_path.display()
            )));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(meta) = fs::metadata(&exe_path) {
                let mode = meta.permissions().mode();
                if mode & 0o111 == 0 {
                    let _ =
                        fs::set_permissions(&exe_path, fs::Permissions::from_mode(mode | 0o755));
                }
            }
        }

        let mut cmd = Command::new(&exe_path);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .current_dir(&record.install_dir);
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().map_err(|e| {
            PluginError::Runtime(format!(
                "failed spawning native-ipc add-on '{}': {e}",
                exe_path.display()
            ))
        })?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| PluginError::Runtime("missing child stdin".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| PluginError::Runtime("missing child stdout".to_string()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| PluginError::Runtime("missing child stderr".to_string()))?;

        let plugin_id = record.manifest.id.clone();
        let pendant_allowed = record.accepted_permissions.pendant;
        let shared = Arc::new(ActiveWorkerShared::new(
            record.manifest.runtime.clone(),
            effects_tx,
            repaint_cb,
        ));
        let settings_map = Arc::new(Mutex::new(load_plugin_settings_map(
            &settings_file,
            &plugin_id,
        )));
        let pending_reqs: Arc<Mutex<IndexMap<u64, Sender<Value>>>> =
            Arc::new(Mutex::new(IndexMap::new()));
        let pending_panel_ws: Arc<Mutex<IndexMap<u64, String>>> =
            Arc::new(Mutex::new(IndexMap::new()));
        let last_stderr: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

        // Writer thread (keeps GUI thread non-blocking).
        let (write_tx, write_rx) = unbounded::<NativeWriteCmd>();
        let writer_shared = Arc::clone(&shared);
        let writer_join = thread::Builder::new()
            .name(format!("rsplugin-ipc-tx-{plugin_id}"))
            .spawn(move || {
                while let Ok(msg) = write_rx.recv() {
                    match msg {
                        NativeWriteCmd::Line(val) => {
                            let Ok(mut line) = serde_json::to_string(&val) else {
                                continue;
                            };
                            line.push('\n');
                            if let Err(e) = stdin
                                .write_all(line.as_bytes())
                                .and_then(|()| stdin.flush())
                            {
                                if !writer_shared.shutdown_flag.load(Ordering::Acquire) {
                                    writer_shared.set_error(format!("ipc write failed: {e}"));
                                }
                                break;
                            }
                        }
                        NativeWriteCmd::Shutdown => {
                            let _ = stdin.write_all(b"{\"op\":\"shutdown\"}\n");
                            let _ = stdin.flush();
                            break;
                        }
                    }
                }
                drop(stdin);
            })
            .map_err(|e| PluginError::Runtime(format!("spawn ipc writer failed: {e}")))?;

        // Stderr drain thread.
        let stderr_tail = Arc::clone(&last_stderr);
        let stderr_join = thread::Builder::new()
            .name(format!("rsplugin-ipc-err-{plugin_id}"))
            .spawn(move || {
                let reader = BufReader::new(stderr);
                for line in reader.lines().map_while(Result::ok) {
                    let trimmed = line.trim();
                    if !trimmed.is_empty() {
                        let clipped: String = trimmed.chars().take(256).collect();
                        *stderr_tail.lock() = Some(clipped);
                    }
                }
            })
            .map_err(|e| PluginError::Runtime(format!("spawn ipc stderr failed: {e}")))?;

        // Stdout reader thread.
        let r_shared = Arc::clone(&shared);
        let r_plugin_id = plugin_id.clone();
        let r_settings = Arc::clone(&settings_map);
        let r_settings_file = settings_file.clone();
        let r_pending = Arc::clone(&pending_reqs);
        let r_panel_ws = Arc::clone(&pending_panel_ws);
        let r_sink = Arc::clone(&pendant_sink);
        let r_stderr = Arc::clone(&last_stderr);
        let reader_join = thread::Builder::new()
            .name(format!("rsplugin-ipc-rx-{plugin_id}"))
            .spawn(move || {
                let reader = BufReader::new(stdout);
                for line in reader.lines() {
                    let Ok(line) = line else {
                        break;
                    };
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    let msg: Value = match serde_json::from_str(trimmed) {
                        Ok(v) => v,
                        Err(e) => {
                            r_shared.set_error(format!("invalid jsonl from addon: {e}"));
                            continue;
                        }
                    };
                    r_shared
                        .last_alive_ms
                        .store(current_unix_ms(), Ordering::Release);
                    let op = msg.get("op").and_then(Value::as_str).unwrap_or("");
                    match op {
                        "heartbeat" => {}
                        "response" => {
                            if let Some(req_id) = msg.get("req_id").and_then(Value::as_u64) {
                                let waiter = r_pending.lock().shift_remove(&req_id);
                                let ws_opt = r_panel_ws.lock().shift_remove(&req_id);
                                if let Some(tx) = waiter {
                                    let _ = tx.send(msg.clone());
                                }
                                if let Some(ws_id) = ws_opt {
                                    if msg.get("ok").and_then(Value::as_bool) == Some(true) {
                                        if let Some(result_json) =
                                            msg.get("result_json").and_then(Value::as_str)
                                            && let Some(spec) =
                                                RichUiPanelSpec::try_parse_panel_json(result_json)
                                        {
                                            r_shared.store_panel(&ws_id, spec);
                                            r_shared.clear_error();
                                        }
                                    } else if let Some(err) =
                                        msg.get("error").and_then(Value::as_str)
                                    {
                                        r_shared.set_error(err.to_string());
                                    }
                                    r_shared.notify_repaint();
                                }
                            }
                        }
                        "panel_push" => {
                            if let (Some(ws_id), Some(panel_val)) = (
                                msg.get("workspace_id").and_then(Value::as_str),
                                msg.get("panel"),
                            ) {
                                match serde_json::from_value::<RichUiPanelSpec>(panel_val.clone()) {
                                    Ok(spec) => r_shared.store_panel(ws_id, spec),
                                    Err(e) => {
                                        r_shared.set_error(format!("invalid panel_push: {e}"));
                                    }
                                }
                                r_shared.notify_repaint();
                            }
                        }
                        "save_setting" => {
                            let Some(key) = msg.get("key").and_then(Value::as_str) else {
                                r_shared.set_error("save_setting missing 'key'");
                                continue;
                            };
                            let prefix = format!("plugin.{r_plugin_id}.");
                            let suffix = key.strip_prefix(&prefix);
                            if suffix.is_none_or(|s| s.is_empty() || s.contains("..")) {
                                r_shared.set_error(format!(
                                    "denied save_setting outside '{prefix}*' for '{key}'"
                                ));
                                continue;
                            }
                            let val = msg.get("value").cloned().unwrap_or(Value::Null);
                            let mut guard = r_settings.lock();
                            guard.insert(key.to_string(), val);
                            if let Err(e) =
                                persist_plugin_settings_map(&r_settings_file, &r_plugin_id, &guard)
                            {
                                r_shared.set_error(format!("save_setting persist failed: {e}"));
                            }
                        }
                        "pendant_cmd" => {
                            if !pendant_allowed {
                                r_shared
                                    .set_error("denied pendant_cmd: permissions.pendant is false");
                                continue;
                            }
                            let Some(cmd_val) = msg.get("cmd") else {
                                r_shared.set_error("pendant_cmd missing 'cmd'");
                                continue;
                            };
                            if let Err(e) = dispatch_pendant_cmd(cmd_val, &r_sink, &r_shared) {
                                r_shared.set_error(e);
                            }
                        }
                        other => {
                            r_shared.set_error(format!("unknown addon op '{other}'"));
                        }
                    }
                }

                // Child stdout closed (exited or crashed). Fail closed for pendants!
                let was_jogging = r_shared.jog_active.swap(false, Ordering::SeqCst);
                let shutting_down = r_shared.shutdown_flag.load(Ordering::Acquire);
                if pendant_allowed && (was_jogging || !shutting_down) {
                    r_sink.jog_stop(None);
                }
                if !shutting_down {
                    let detail = r_stderr
                        .lock()
                        .clone()
                        .unwrap_or_else(|| "addon exited unexpectedly".to_string());
                    r_shared.set_error(detail);
                }
                r_pending.lock().clear();
                r_panel_ws.lock().clear();
            })
            .map_err(|e| PluginError::Runtime(format!("spawn ipc reader failed: {e}")))?;

        // Fail-closed watchdog thread for pendant add-ons.
        let (watchdog_stop_tx, watchdog_join) = if pendant_allowed {
            let (stop_tx, stop_rx) = unbounded::<()>();
            let w_shared = Arc::clone(&shared);
            let w_sink = Arc::clone(&pendant_sink);
            let handle = thread::Builder::new()
                .name(format!("rsplugin-ipc-wdg-{plugin_id}"))
                .spawn(move || {
                    loop {
                        match stop_rx.recv_timeout(PENDANT_WATCHDOG_TICK) {
                            Ok(()) | Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
                            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                                if w_shared.jog_active.load(Ordering::Acquire) {
                                    let elapsed = current_unix_ms()
                                        .saturating_sub(w_shared.last_alive_ms.load(Ordering::Acquire));
                                    if elapsed > PENDANT_WATCHDOG_TIMEOUT_MS
                                        && w_shared.jog_active.swap(false, Ordering::SeqCst)
                                    {
                                        w_sink.jog_stop(None);
                                        w_shared.set_error(format!(
                                            "pendant watchdog halted jog: heartbeat timeout ({elapsed} ms)"
                                        ));
                                    }
                                }
                            }
                        }
                    }
                })
                .map_err(|e| PluginError::Runtime(format!("spawn ipc watchdog failed: {e}")))?;
            (Some(stop_tx), Some(handle))
        } else {
            (None, None)
        };

        let worker = Self {
            shared,
            pendant_allowed,
            pendant_sink,
            write_tx,
            watchdog_stop_tx,
            next_req_id: AtomicU64::new(1),
            pending_panel_ws,
            child: Arc::new(Mutex::new(Some(child))),
            writer_join: Some(writer_join),
            reader_join: Some(reader_join),
            stderr_join: Some(stderr_join),
            watchdog_join,
        };

        // Handshake: init -> describe -> activate -> initial render_workspace.
        let settings_obj: serde_json::Map<String, Value> = settings_map
            .lock()
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let _ = worker.write_tx.send(NativeWriteCmd::Line(json!({
            "op": "init",
            "plugin_id": plugin_id,
            "settings": Value::Object(settings_obj),
        })));

        let describe_id = worker.next_req_id.fetch_add(1, Ordering::Relaxed);
        let (desc_tx, desc_rx) = unbounded::<Value>();
        pending_reqs.lock().insert(describe_id, desc_tx);
        let _ = worker.write_tx.send(NativeWriteCmd::Line(json!({
            "op": "describe",
            "req_id": describe_id,
        })));

        let desc_resp = match desc_rx.recv_timeout(HANDSHAKE_TIMEOUT) {
            Ok(v) => v,
            Err(_) => {
                pending_reqs.lock().shift_remove(&describe_id);
                let mut w = worker;
                w.shutdown();
                return Err(PluginError::Runtime(format!(
                    "native-ipc plugin '{plugin_id}' describe timed out"
                )));
            }
        };
        if desc_resp.get("ok").and_then(Value::as_bool) != Some(true) {
            let err = desc_resp
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("describe returned ok=false")
                .to_string();
            let mut w = worker;
            w.shutdown();
            return Err(PluginError::Runtime(err));
        }
        let meta_val = desc_resp
            .get("metadata")
            .cloned()
            .ok_or_else(|| PluginError::Runtime("describe response missing 'metadata'".into()))?;
        let meta: PluginMetadataDto = match serde_json::from_value(meta_val) {
            Ok(m) => m,
            Err(e) => {
                let mut w = worker;
                w.shutdown();
                return Err(PluginError::Runtime(format!(
                    "invalid metadata from native-ipc addon: {e}"
                )));
            }
        };
        for c in &meta.commands {
            if is_reserved_command_id(&c.id) {
                let mut w = worker;
                w.shutdown();
                return Err(PluginError::Manifest(vec![format!(
                    "plugin command '{}' uses a reserved core prefix",
                    c.id
                )]));
            }
        }
        *worker.shared.metadata.write() = Some(meta.clone());

        let act_id = worker.next_req_id.fetch_add(1, Ordering::Relaxed);
        let _ = worker.write_tx.send(NativeWriteCmd::Line(json!({
            "op": "activate",
            "req_id": act_id,
        })));
        if let Some(status) = initial_status {
            worker.push_machine_status(&status);
        }
        for ws in &meta.workspaces {
            worker.request_render(&ws.id, "{}");
        }
        Ok(worker)
    }

    fn request_render(&self, workspace_id: &str, state_json: &str) {
        let req_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
        self.pending_panel_ws
            .lock()
            .insert(req_id, workspace_id.to_string());
        let _ = self.write_tx.send(NativeWriteCmd::Line(json!({
            "op": "render_workspace",
            "req_id": req_id,
            "workspace_id": workspace_id,
            "state_json": state_json,
        })));
    }

    fn send_ui_event(&self, workspace_id: &str, event_json: &str) {
        let req_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
        self.pending_panel_ws
            .lock()
            .insert(req_id, workspace_id.to_string());
        let _ = self.write_tx.send(NativeWriteCmd::Line(json!({
            "op": "ui_event",
            "req_id": req_id,
            "workspace_id": workspace_id,
            "event_json": event_json,
        })));
    }

    fn invoke_command(&self, cmd_id: &str, args_json: &str) {
        let req_id = self.next_req_id.fetch_add(1, Ordering::Relaxed);
        let _ = self.write_tx.send(NativeWriteCmd::Line(json!({
            "op": "invoke_command",
            "req_id": req_id,
            "cmd_id": cmd_id,
            "args_json": args_json,
        })));
    }

    fn push_machine_status(&self, status: &PendantMachineStatus) {
        let _ = self.write_tx.send(NativeWriteCmd::Line(json!({
            "op": "machine_status",
            "connected": status.connected,
            "faulted": status.faulted,
            "armed": status.armed,
            "homed": status.homed,
            "require_homed": status.require_homed,
            "job_busy": status.job_busy,
            "red_light_on": status.red_light_on,
        })));
    }

    fn shutdown(&mut self) {
        self.shared.shutdown_flag.store(true, Ordering::SeqCst);
        if self.pendant_allowed {
            self.shared.jog_active.store(false, Ordering::SeqCst);
            self.pendant_sink.jog_stop(None);
        }
        if let Some(stop_tx) = self.watchdog_stop_tx.take() {
            let _ = stop_tx.send(());
        }
        let _ = self.write_tx.send(NativeWriteCmd::Shutdown);
        if let Some(h) = self.writer_join.take() {
            let _ = h.join();
        }
        if let Some(mut child) = self.child.lock().take() {
            let deadline = Instant::now() + SHUTDOWN_WAIT_TIMEOUT;
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    _ => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        }
        if let Some(h) = self.reader_join.take() {
            let _ = h.join();
        }
        if let Some(h) = self.stderr_join.take() {
            let _ = h.join();
        }
        if let Some(h) = self.watchdog_join.take() {
            let _ = h.join();
        }
    }
}

enum ActiveWorker {
    Wasm(WasmPluginWorker),
    NativeIpc(NativeIpcWorker),
}

impl ActiveWorker {
    fn shared(&self) -> &Arc<ActiveWorkerShared> {
        match self {
            ActiveWorker::Wasm(w) => &w.shared,
            ActiveWorker::NativeIpc(n) => &n.shared,
        }
    }

    fn request_render(&self, workspace_id: &str, state_json: &str) {
        match self {
            ActiveWorker::Wasm(w) => {
                let _ = w.cmd_tx.send(WasmCmd::RenderWorkspace {
                    workspace_id: workspace_id.to_string(),
                    state_json: state_json.to_string(),
                });
            }
            ActiveWorker::NativeIpc(n) => n.request_render(workspace_id, state_json),
        }
    }

    fn send_ui_event(&self, workspace_id: &str, event_json: &str) {
        match self {
            ActiveWorker::Wasm(w) => {
                let _ = w.cmd_tx.send(WasmCmd::UiEvent {
                    workspace_id: workspace_id.to_string(),
                    event_json: event_json.to_string(),
                });
            }
            ActiveWorker::NativeIpc(n) => n.send_ui_event(workspace_id, event_json),
        }
    }

    fn invoke_command(&self, cmd_id: &str, args_json: &str) {
        match self {
            ActiveWorker::Wasm(w) => {
                let _ = w.cmd_tx.send(WasmCmd::InvokeCommand {
                    cmd_id: cmd_id.to_string(),
                    args_json: args_json.to_string(),
                });
            }
            ActiveWorker::NativeIpc(n) => n.invoke_command(cmd_id, args_json),
        }
    }

    fn set_job_active(&self, active: bool) {
        if let ActiveWorker::Wasm(w) = self {
            let _ = w.cmd_tx.send(WasmCmd::SetJobActive(active));
        }
    }

    fn push_machine_status(&self, status: &PendantMachineStatus) {
        if let ActiveWorker::NativeIpc(n) = self {
            n.push_machine_status(status);
        }
    }

    fn shutdown(&mut self) {
        match self {
            ActiveWorker::Wasm(w) => w.shutdown(),
            ActiveWorker::NativeIpc(n) => n.shutdown(),
        }
    }
}

fn file_url_to_path(url: &str) -> Result<PathBuf, PluginError> {
    let rest = url
        .strip_prefix("file://")
        .ok_or_else(|| PluginError::InvalidInput(format!("not a file URL: '{url}'")))?;
    let path_str = if let Some(after_lh) = rest.strip_prefix("localhost") {
        after_lh
    } else {
        rest
    };
    #[cfg(windows)]
    let path_str = {
        let b = path_str.as_bytes();
        if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
            &path_str[1..]
        } else {
            path_str
        }
    };
    Ok(PathBuf::from(path_str))
}

fn resolve_bundle_url(repo_url: &str, bundle_url: &str) -> String {
    let b = bundle_url.trim();
    if b.contains("://") || Path::new(b).is_absolute() {
        return b.to_string();
    }
    if repo_url.starts_with("file://") {
        if let Ok(index_path) = file_url_to_path(repo_url) {
            let base_dir = index_path.parent().unwrap_or_else(|| Path::new("."));
            return base_dir.join(b).to_string_lossy().to_string();
        }
        return b.to_string();
    }
    if !repo_url.contains("://") {
        let base_dir = Path::new(repo_url)
            .parent()
            .unwrap_or_else(|| Path::new("."));
        return base_dir.join(b).to_string_lossy().to_string();
    }
    resolve_redirect_url(repo_url, b)
}

fn fetch_bytes(url: &str, max_bytes: u64) -> Result<Vec<u8>, PluginError> {
    let trimmed = url.trim();
    if trimmed.starts_with("file://") {
        let path = file_url_to_path(trimmed)?;
        let mut buf = Vec::new();
        let file = fs::File::open(&path)?;
        file.take(max_bytes + 1).read_to_end(&mut buf)?;
        if (buf.len() as u64) > max_bytes {
            return Err(PluginError::Package("local file exceeded size cap".into()));
        }
        return Ok(buf);
    }
    if !trimmed.contains("://") {
        let mut buf = Vec::new();
        let file = fs::File::open(trimmed)?;
        file.take(max_bytes + 1).read_to_end(&mut buf)?;
        if (buf.len() as u64) > max_bytes {
            return Err(PluginError::Package("local file exceeded size cap".into()));
        }
        return Ok(buf);
    }

    let agent = build_http_agent();
    let mut current_url = trimmed.to_string();
    for hop in 0..=MAX_HTTP_REDIRECTS {
        let parsed = parse_url_parts(&current_url)?;
        if parsed.has_credentials {
            return Err(PluginError::NetworkBlocked(
                "URL embedded credentials are forbidden".to_string(),
            ));
        }
        match parsed.scheme.as_str() {
            "https" => {}
            "http" if is_loopback_host(&parsed.host) => {}
            other => {
                return Err(PluginError::NetworkBlocked(format!(
                    "scheme '{other}' is blocked; HTTPS required (HTTP only on loopback)"
                )));
            }
        }
        let mut resp = agent
            .get(&current_url)
            .call()
            .map_err(|e| PluginError::NetworkBlocked(e.to_string()))?;
        let status = resp.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            if hop >= MAX_HTTP_REDIRECTS {
                return Err(PluginError::NetworkBlocked(
                    "maximum HTTP redirect limit exceeded".to_string(),
                ));
            }
            let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok()) else {
                return Err(PluginError::NetworkBlocked(
                    "redirect response missing Location header".to_string(),
                ));
            };
            current_url = resolve_redirect_url(&current_url, loc);
            continue;
        }
        if !(200..300).contains(&status) {
            return Err(PluginError::NetworkBlocked(format!(
                "HTTP {status} fetching '{current_url}'"
            )));
        }
        let mut buf = Vec::new();
        resp.body_mut()
            .as_reader()
            .take(max_bytes + 1)
            .read_to_end(&mut buf)?;
        if (buf.len() as u64) > max_bytes {
            return Err(PluginError::NetworkBlocked(format!(
                "download exceeded size cap ({max_bytes} bytes)"
            )));
        }
        return Ok(buf);
    }
    Err(PluginError::NetworkBlocked(
        "maximum HTTP redirect limit exceeded".to_string(),
    ))
}

fn extract_archive_atomic(
    zip_bytes: &[u8],
    install_root: &Path,
    plugin_id: &str,
    manifest: &PluginManifest,
) -> Result<PathBuf, PluginError> {
    let _ = manifest;
    if !is_valid_plugin_id(plugin_id) {
        return Err(PluginError::Manifest(vec![format!(
            "invalid plugin id '{plugin_id}'"
        )]));
    }
    fs::create_dir_all(install_root)?;
    let staging = tempfile::tempdir_in(install_root)?;
    let mut archive = ZipArchive::new(Cursor::new(zip_bytes))
        .map_err(|e| PluginError::Package(format!("invalid zip: {e}")))?;

    let mut total_written: u64 = 0;
    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| PluginError::Package(format!("zip entry error: {e}")))?;
        let name = entry
            .name()
            .map_err(|e| PluginError::Package(format!("invalid zip entry name: {e}")))?
            .to_string();
        if entry.is_dir() {
            let trimmed = name.trim_end_matches('/');
            if !trimmed.is_empty() && !is_safe_relative_path(trimmed) {
                return Err(PluginError::Package(format!(
                    "unsafe directory path in archive: '{name}'"
                )));
            }
            if !trimmed.is_empty() {
                fs::create_dir_all(staging.path().join(trimmed))?;
            }
            continue;
        }
        if !is_safe_relative_path(&name) {
            return Err(PluginError::Package(format!(
                "unsafe path in archive: '{name}'"
            )));
        }
        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode()
            && (mode & 0o170000) == 0o120000
        {
            return Err(PluginError::Package(format!(
                "refusing symlink entry '{name}'"
            )));
        }
        let dest = staging.path().join(&name);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = fs::File::create(&dest)?;
        let mut limited = entry.by_ref().take(MAX_EXTRACTED_BYTES + 1);
        let written = std::io::copy(&mut limited, &mut out)?;
        total_written = total_written.saturating_add(written);
        if total_written > MAX_EXTRACTED_BYTES {
            return Err(PluginError::Package(
                "archive exceeded maximum extracted size".to_string(),
            ));
        }
        out.sync_all()?;
    }

    #[cfg(unix)]
    if manifest.runtime == "native-ipc" {
        use std::os::unix::fs::PermissionsExt;
        let entry_path = staging.path().join(&manifest.entry);
        if entry_path.is_file() {
            fs::set_permissions(&entry_path, fs::Permissions::from_mode(0o755))?;
        }
    }

    let final_dir = install_root.join(plugin_id);
    if final_dir.exists() {
        let backup = install_root.join(format!(".{plugin_id}.old-{}", uuid::Uuid::new_v4()));
        fs::rename(&final_dir, &backup)?;
        match fs::rename(staging.path(), &final_dir) {
            Ok(()) => {
                let _ = fs::remove_dir_all(&backup);
            }
            Err(e) => {
                let _ = fs::rename(&backup, &final_dir);
                return Err(PluginError::Io(e));
            }
        }
    } else {
        fs::rename(staging.path(), &final_dir)?;
    }
    let _ = staging.keep();
    Ok(final_dir)
}

fn quarantine_bad_file(path: &Path) {
    let mut bad = path.as_os_str().to_os_string();
    bad.push(".bad");
    let mut dest = PathBuf::from(bad);
    if dest.exists() {
        let mut alt = path.as_os_str().to_os_string();
        alt.push(format!(".bad.{}", current_unix_ms()));
        dest = PathBuf::from(alt);
    }
    let _ = fs::rename(path, dest);
}

fn fetch_catalog_entries_from_url(repo_url: &str) -> Result<Vec<CatalogPluginEntry>, PluginError> {
    let bytes = fetch_bytes(repo_url, MAX_INDEX_BYTES)?;
    let index: PluginIndex = serde_json::from_slice(&bytes).map_err(|e| {
        PluginError::InvalidInput(format!("invalid plugin index JSON from '{repo_url}': {e}"))
    })?;
    if index.format != "rslaser-plugin-index" {
        return Err(PluginError::InvalidInput(format!(
            "unexpected index format '{}' from '{repo_url}'",
            index.format
        )));
    }
    let mut entries = Vec::new();
    for plugin in index.plugins {
        let mut compat: Vec<IndexVersion> = plugin
            .versions
            .into_iter()
            .filter(|v| platform_matches(&v.platform))
            .collect();
        if compat.is_empty() {
            continue;
        }
        compat.sort_by(|a, b| {
            let a_exact = u8::from(a.platform == current_host_platform());
            let b_exact = u8::from(b.platform == current_host_platform());
            b_exact
                .cmp(&a_exact)
                .then_with(|| parse_version_tuple(&b.version).cmp(&parse_version_tuple(&a.version)))
        });
        let selected = compat[0].clone();
        let resolved_url = resolve_bundle_url(repo_url, &selected.url);
        entries.push(CatalogPluginEntry {
            id: plugin.id,
            name: plugin.name,
            summary: plugin.summary,
            repo_url: repo_url.to_string(),
            homepage: plugin.homepage,
            source: plugin.source,
            authors: plugin.authors,
            license: plugin.license,
            selected_version: selected,
            compatible_versions: compat,
            resolved_url,
        });
    }
    Ok(entries)
}

/// Manages downloadable external `.rsplugin` add-ons across both `wasm` and `native-ipc`
/// runtimes with fail-closed pendant safety and zero core product coupling.
pub struct PluginManager {
    plugins_dir: PathBuf,
    state_path: PathBuf,
    state: InstalledStateFile,
    catalog: Vec<CatalogPluginEntry>,
    trusted_keys: Vec<VerifyingKey>,
    secret_store: Arc<SecretStore>,
    pendant_sink: Arc<dyn PendantHostSink>,
    repaint_cb: Arc<RwLock<Option<RepaintCallback>>>,
    addon_env: IndexMap<String, IndexMap<String, String>>,
    workers: IndexMap<String, ActiveWorker>,
    last_errors: RwLock<IndexMap<String, String>>,
    effects_tx: Sender<PluginHostEffect>,
    effects_rx: Receiver<PluginHostEffect>,
    last_machine_status: RwLock<Option<PendantMachineStatus>>,
}

impl PluginManager {
    pub fn new(plugins_dir: impl AsRef<Path>) -> Self {
        let plugins_dir = plugins_dir.as_ref().to_path_buf();
        let state_path = plugins_dir.join("installed.json");
        let state = if state_path.exists() && !state_path.is_dir() {
            match fs::read_to_string(&state_path) {
                Ok(txt) if txt.trim().is_empty() => InstalledStateFile::default(),
                Ok(txt) => match serde_json::from_str::<InstalledStateFile>(&txt) {
                    Ok(parsed) => parsed,
                    Err(_) => {
                        quarantine_bad_file(&state_path);
                        InstalledStateFile::default()
                    }
                },
                Err(_) => InstalledStateFile::default(),
            }
        } else {
            InstalledStateFile::default()
        };
        let secret_store = Arc::new(SecretStore::new(plugins_dir.join("secrets.json"), false));
        let (effects_tx, effects_rx) = unbounded();
        Self {
            plugins_dir,
            state_path,
            state,
            catalog: Vec::new(),
            trusted_keys: Vec::new(),
            secret_store,
            pendant_sink: Arc::new(NoopPendantSink),
            repaint_cb: Arc::new(RwLock::new(None)),
            addon_env: IndexMap::new(),
            workers: IndexMap::new(),
            last_errors: RwLock::new(IndexMap::new()),
            effects_tx,
            effects_rx,
            last_machine_status: RwLock::new(None),
        }
    }

    pub fn plugins_dir(&self) -> &Path {
        &self.plugins_dir
    }

    pub fn repositories(&self) -> &[String] {
        &self.state.repositories
    }

    pub fn set_repositories(&mut self, repos: Vec<String>) -> Result<(), PluginError> {
        self.state.repositories = repos;
        self.save_state()
    }

    pub fn add_repository(&mut self, repo_url: impl Into<String>) -> Result<(), PluginError> {
        let url = repo_url.into();
        if !self.state.repositories.contains(&url) {
            self.state.repositories.push(url);
            self.save_state()?;
        }
        Ok(())
    }

    pub fn add_trusted_key(&mut self, key: VerifyingKey) {
        self.trusted_keys.push(key);
    }

    pub fn set_secret_store(&mut self, store: Arc<SecretStore>) {
        self.secret_store = store;
    }

    pub fn set_pendant_sink(&mut self, sink: Arc<dyn PendantHostSink>) {
        self.pendant_sink = sink;
    }

    /// Register a callback invoked from background Wasm/IPC worker threads whenever
    /// a panel updates or a command finishes so GUI hosts can repaint immediately.
    pub fn set_repaint_callback(&mut self, cb: Arc<dyn Fn() + Send + Sync>) {
        *self.repaint_cb.write() = Some(cb);
    }

    /// Return the matching cached catalog entry when a newer version (or changed bundle
    /// SHA-256 at the same version) is available for `plugin_id`.
    pub fn available_update(&self, plugin_id: &str) -> Option<CatalogPluginEntry> {
        let inst = self.state.installed.get(plugin_id)?;
        let cat = self.catalog.iter().find(|c| c.id == plugin_id)?;
        let inst_ver = parse_version_tuple(&inst.manifest.version);
        let cat_ver = parse_version_tuple(&cat.selected_version.version);
        if cat_ver > inst_ver {
            return Some(cat.clone());
        }
        if cat_ver == inst_ver
            && let Some(ref installed_bundle_sha) = inst.bundle_sha256
            && !installed_bundle_sha.eq_ignore_ascii_case(&cat.selected_version.sha256)
        {
            return Some(cat.clone());
        }
        None
    }

    /// Fetch and parse a single repository index without modifying saved repositories
    /// or `installed.json`.
    pub fn fetch_catalog_from_url(
        &self,
        repo_url: &str,
    ) -> Result<Vec<CatalogPluginEntry>, PluginError> {
        fetch_catalog_entries_from_url(repo_url)
    }

    /// Configure an extra environment variable passed when launching a `native-ipc` add-on
    /// (e.g. for mock HID/test rigs).
    pub fn set_addon_env(
        &mut self,
        plugin_id: &str,
        key: impl Into<String>,
        value: impl Into<String>,
    ) {
        self.addon_env
            .entry(plugin_id.to_string())
            .or_default()
            .insert(key.into(), value.into());
    }

    fn save_state(&self) -> Result<(), PluginError> {
        fs::create_dir_all(&self.plugins_dir)?;
        let bytes = serde_json::to_vec_pretty(&self.state)
            .map_err(|e| PluginError::Runtime(format!("installed.json serialize failed: {e}")))?;
        let mut tmp = NamedTempFile::new_in(&self.plugins_dir)?;
        tmp.write_all(&bytes)?;
        tmp.as_file().sync_all()?;
        tmp.persist(&self.state_path)
            .map_err(|e| PluginError::Io(e.error))?;
        Ok(())
    }

    fn settings_file_for(&self, plugin_id: &str) -> PathBuf {
        self.plugins_dir
            .join("data")
            .join(plugin_id)
            .join("settings.json")
    }

    /// Fetch and parse `rslaser-plugin-index.json` across configured repositories,
    /// filtering versions to those compatible with [`current_host_platform`].
    pub fn refresh_catalog(&mut self) -> Result<Vec<CatalogPluginEntry>, PluginError> {
        let mut entries: IndexMap<String, CatalogPluginEntry> = IndexMap::new();
        let mut last_err: Option<PluginError> = None;
        let mut any_ok = false;

        for repo_url in &self.state.repositories {
            match fetch_catalog_entries_from_url(repo_url) {
                Ok(list) => {
                    any_ok = true;
                    for entry in list {
                        entries.entry(entry.id.clone()).or_insert(entry);
                    }
                }
                Err(e) => {
                    last_err = Some(e);
                }
            }
        }

        if !any_ok && let Some(err) = last_err {
            return Err(err);
        }
        self.catalog = entries.into_values().collect();
        Ok(self.catalog.clone())
    }

    /// Download, verify (size, outer SHA-256, `SHA256SUMS`, `RECORD`, optional Ed25519
    /// signature), and atomically install a plugin from the refreshed catalog.
    /// Installs with `enabled = false` (or preserves `enabled` on update only when
    /// permissions and runtime are unchanged).
    pub fn download_and_install(
        &mut self,
        plugin_id: &str,
        version: Option<&str>,
    ) -> Result<InstalledPluginRecord, PluginError> {
        let entry = self
            .catalog
            .iter()
            .find(|c| c.id == plugin_id)
            .ok_or_else(|| {
                PluginError::InvalidInput(format!("plugin '{plugin_id}' not found in catalog"))
            })?
            .clone();
        self.download_and_install_entry(&entry, version)
    }

    /// Download, verify, and atomically install a specific [`CatalogPluginEntry`]
    /// without mutating configured repositories.
    pub fn download_and_install_entry(
        &mut self,
        entry: &CatalogPluginEntry,
        version: Option<&str>,
    ) -> Result<InstalledPluginRecord, PluginError> {
        let plugin_id = entry.id.as_str();
        let chosen = if let Some(ver) = version {
            entry
                .compatible_versions
                .iter()
                .find(|v| v.version == ver)
                .cloned()
                .ok_or_else(|| {
                    PluginError::InvalidInput(format!(
                        "plugin '{plugin_id}' version '{ver}' not available for platform '{}'",
                        current_host_platform()
                    ))
                })?
        } else {
            entry.selected_version.clone()
        };

        let download_url = resolve_bundle_url(&entry.repo_url, &chosen.url);
        let bytes = fetch_bytes(&download_url, MAX_BUNDLE_BYTES)?;
        if (bytes.len() as u64) != chosen.size {
            return Err(PluginError::Package(format!(
                "downloaded size mismatch for '{plugin_id}': expected {} bytes, got {}",
                chosen.size,
                bytes.len()
            )));
        }
        let actual_sha = sha256_hex(&bytes);
        if !actual_sha.eq_ignore_ascii_case(&chosen.sha256) {
            return Err(PluginError::Package(format!(
                "downloaded SHA-256 mismatch for '{plugin_id}': expected {}, got {actual_sha}",
                chosen.sha256
            )));
        }

        let index_key_vec;
        let verify_keys: &[VerifyingKey] = if !self.trusted_keys.is_empty() {
            &self.trusted_keys
        } else if let Some(pk_hex) = &chosen.signature_ed25519_pubkey {
            index_key_vec = vec![parse_verifying_key_hex(pk_hex)?];
            &index_key_vec
        } else {
            &[]
        };
        let verified = verify_rsplugin_bytes(&bytes, verify_keys)?;
        if verified.manifest.id != entry.id {
            return Err(PluginError::Manifest(vec![format!(
                "manifest id '{}' does not match catalog id '{}'",
                verified.manifest.id, entry.id
            )]));
        }
        if verified.manifest.version != chosen.version {
            return Err(PluginError::Manifest(vec![format!(
                "manifest version '{}' does not match catalog version '{}'",
                verified.manifest.version, chosen.version
            )]));
        }
        if verified.manifest.runtime != chosen.runtime {
            return Err(PluginError::Manifest(vec![format!(
                "manifest runtime '{}' does not match catalog runtime '{}'",
                verified.manifest.runtime, chosen.runtime
            )]));
        }
        if !platform_matches(&verified.manifest.platform) {
            return Err(PluginError::Manifest(vec![format!(
                "plugin platform '{}' is incompatible with host '{}'",
                verified.manifest.platform,
                current_host_platform()
            )]));
        }

        let preserve_enabled = self.state.installed.get(plugin_id).is_some_and(|old| {
            old.enabled
                && old.manifest.permissions == verified.manifest.permissions
                && old.manifest.runtime == verified.manifest.runtime
        });

        // Stop any running worker before replacing extracted binaries on disk.
        self.stop_worker(plugin_id);

        let install_dir = extract_archive_atomic(
            &bytes,
            &self.plugins_dir.join("installed"),
            &verified.manifest.id,
            &verified.manifest,
        )?;
        let granted_hosts = verified.manifest.permissions.network.clone();
        let accepted_permissions = verified.manifest.permissions.clone();
        let mut record = InstalledPluginRecord {
            manifest: verified.manifest,
            wasm_or_entry_sha256: verified.wasm_sha256_hex,
            bundle_sha256: Some(actual_sha),
            install_dir,
            enabled: preserve_enabled,
            accepted_permissions,
            granted_hosts,
            signature_verified: verified.signature_verified,
        };
        self.state
            .installed
            .insert(plugin_id.to_string(), record.clone());
        self.save_state()?;

        if preserve_enabled && let Err(e) = self.start_worker(&record) {
            record.enabled = false;
            if let Some(r) = self.state.installed.get_mut(plugin_id) {
                r.enabled = false;
            }
            self.last_errors
                .write()
                .insert(plugin_id.to_string(), e.to_string());
            let _ = self.save_state();
            return Err(e);
        }
        Ok(record)
    }

    /// Verify and install a local `.rsplugin` bundle with `enabled = false`.
    pub fn install_from_file(&mut self, path: &Path) -> Result<InstalledPluginRecord, PluginError> {
        let bytes = fs::read(path)?;
        let bundle_sha = sha256_hex(&bytes);
        let verified = verify_rsplugin_bytes(&bytes, &self.trusted_keys)?;
        if !platform_matches(&verified.manifest.platform) {
            return Err(PluginError::Manifest(vec![format!(
                "plugin platform '{}' is incompatible with host '{}'",
                verified.manifest.platform,
                current_host_platform()
            )]));
        }
        let id = verified.manifest.id.clone();
        self.stop_worker(&id);
        let install_dir = extract_archive_atomic(
            &bytes,
            &self.plugins_dir.join("installed"),
            &id,
            &verified.manifest,
        )?;
        let record = InstalledPluginRecord {
            accepted_permissions: verified.manifest.permissions.clone(),
            granted_hosts: verified.manifest.permissions.network.clone(),
            manifest: verified.manifest,
            wasm_or_entry_sha256: verified.wasm_sha256_hex,
            bundle_sha256: Some(bundle_sha),
            install_dir,
            enabled: false,
            signature_verified: verified.signature_verified,
        };
        self.state.installed.insert(id, record.clone());
        self.save_state()?;
        Ok(record)
    }

    /// Update allowed network hosts granted to an installed plugin, restarting any active
    /// worker so the updated allowlist takes effect immediately.
    pub fn set_granted_hosts(
        &mut self,
        plugin_id: &str,
        hosts: Vec<String>,
    ) -> Result<(), PluginError> {
        let updated = {
            let rec = self.state.installed.get_mut(plugin_id).ok_or_else(|| {
                PluginError::InvalidInput(format!("plugin '{plugin_id}' not installed"))
            })?;
            rec.granted_hosts = hosts;
            rec.clone()
        };
        self.save_state()?;
        if updated.enabled || self.workers.contains_key(plugin_id) {
            self.start_worker(&updated).inspect_err(|e| {
                self.last_errors
                    .write()
                    .insert(plugin_id.to_string(), e.to_string());
            })?;
        }
        Ok(())
    }

    /// Activate all installed plugins whose persisted `enabled` flag is `true`.
    /// Returns `(plugin_id, error_message)` pairs for any plugin that failed to start.
    pub fn restore_enabled_plugins(&mut self) -> Vec<(String, String)> {
        let to_start: Vec<InstalledPluginRecord> = self
            .state
            .installed
            .values()
            .filter(|r| r.enabled)
            .cloned()
            .collect();
        let mut errors = Vec::new();
        for rec in to_start {
            if !self.workers.contains_key(&rec.manifest.id)
                && let Err(e) = self.start_worker(&rec)
            {
                let msg = e.to_string();
                self.last_errors
                    .write()
                    .insert(rec.manifest.id.clone(), msg.clone());
                errors.push((rec.manifest.id, msg));
            }
        }
        errors
    }

    fn start_worker(&mut self, record: &InstalledPluginRecord) -> Result<(), PluginError> {
        let id = record.manifest.id.clone();
        self.stop_worker(&id);
        let settings_file = self.settings_file_for(&id);
        let worker = match record.manifest.runtime.as_str() {
            "wasm" => ActiveWorker::Wasm(WasmPluginWorker::start(
                record,
                settings_file,
                Arc::clone(&self.secret_store),
                self.effects_tx.clone(),
                Arc::clone(&self.repaint_cb),
            )?),
            "native-ipc" => {
                let env = self.addon_env.get(&id).cloned().unwrap_or_default();
                ActiveWorker::NativeIpc(NativeIpcWorker::start(
                    record,
                    settings_file,
                    &env,
                    Arc::clone(&self.pendant_sink),
                    self.effects_tx.clone(),
                    Arc::clone(&self.repaint_cb),
                    self.last_machine_status.read().clone(),
                )?)
            }
            other => {
                return Err(PluginError::Runtime(format!(
                    "unsupported plugin runtime '{other}'"
                )));
            }
        };
        self.last_errors.write().shift_remove(&id);
        self.workers.insert(id, worker);
        Ok(())
    }

    fn stop_worker(&mut self, plugin_id: &str) {
        if let Some(mut worker) = self.workers.shift_remove(plugin_id) {
            worker.shutdown();
        } else if self
            .state
            .installed
            .get(plugin_id)
            .is_some_and(|r| r.accepted_permissions.pendant)
        {
            // Fail-closed: if a pendant plugin is disabled while no worker is live, still halt.
            self.pendant_sink.jog_stop(None);
        }
    }

    /// Enable or disable an installed add-on. Disabling a pendant plugin immediately calls
    /// `pendant_sink.jog_stop(None)` and tears down the child/worker process.
    pub fn set_enabled(&mut self, plugin_id: &str, enabled: bool) -> Result<(), PluginError> {
        let rec = self
            .state
            .installed
            .get(plugin_id)
            .cloned()
            .ok_or_else(|| {
                PluginError::InvalidInput(format!("plugin '{plugin_id}' is not installed"))
            })?;

        if enabled {
            if !self.workers.contains_key(plugin_id) {
                self.start_worker(&rec)?;
            }
            if let Some(r) = self.state.installed.get_mut(plugin_id) {
                r.enabled = true;
            }
            self.save_state()?;
        } else {
            if rec.accepted_permissions.pendant {
                self.pendant_sink.jog_stop(None);
            }
            self.stop_worker(plugin_id);
            if let Some(r) = self.state.installed.get_mut(plugin_id) {
                r.enabled = false;
            }
            self.last_errors.write().shift_remove(plugin_id);
            self.save_state()?;
        }
        Ok(())
    }

    /// Disable, delete extracted files, and remove an add-on from `installed.json`.
    pub fn uninstall(&mut self, plugin_id: &str) -> Result<(), PluginError> {
        let Some(rec) = self.state.installed.get(plugin_id).cloned() else {
            return Err(PluginError::InvalidInput(format!(
                "plugin '{plugin_id}' is not installed"
            )));
        };
        if rec.accepted_permissions.pendant {
            self.pendant_sink.jog_stop(None);
        }
        self.stop_worker(plugin_id);
        if rec.install_dir.exists() {
            fs::remove_dir_all(&rec.install_dir)?;
        }
        self.state.installed.shift_remove(plugin_id);
        self.last_errors.write().shift_remove(plugin_id);
        self.save_state()
    }

    pub fn catalog(&self) -> &[CatalogPluginEntry] {
        &self.catalog
    }

    pub fn installed(&self) -> Vec<InstalledPluginRecord> {
        self.state.installed.values().cloned().collect()
    }

    fn slot_contributions(
        &self,
        match_fn: impl Fn(Option<&str>) -> bool,
    ) -> Vec<ActiveSlotContribution> {
        let mut out = Vec::new();
        for (plugin_id, worker) in &self.workers {
            let shared = worker.shared();
            let meta_opt = shared.metadata.read().clone();
            let Some(meta) = meta_opt else {
                continue;
            };
            let busy = shared.busy.load(Ordering::Acquire);
            let last_error = shared
                .last_error
                .read()
                .clone()
                .or_else(|| self.last_errors.read().get(plugin_id).cloned());
            for ws in meta.workspaces {
                if match_fn(ws.slot.as_deref()) {
                    let status_pill = shared.status_pill(&ws.id);
                    out.push(ActiveSlotContribution {
                        plugin_id: plugin_id.clone(),
                        plugin_name: meta.name.clone(),
                        plugin_version: meta.version.clone(),
                        runtime: shared.runtime.clone(),
                        workspace: ws,
                        status_pill,
                        busy,
                        last_error: last_error.clone(),
                    });
                }
            }
        }
        out.sort_by(|a, b| {
            a.workspace
                .order
                .cmp(&b.workspace.order)
                .then_with(|| a.plugin_id.cmp(&b.plugin_id))
                .then_with(|| a.workspace.id.cmp(&b.workspace.id))
        });
        out
    }

    /// Enabled add-on workspaces declaring `slot = Some("nest.import")`.
    pub fn nest_import_providers(&self) -> Vec<ActiveSlotContribution> {
        self.slot_contributions(|slot| slot == Some("nest.import"))
    }

    /// Enabled add-on workspaces declaring `slot = Some("machine.pendant")`.
    pub fn pendant_contributions(&self) -> Vec<ActiveSlotContribution> {
        self.slot_contributions(|slot| slot == Some("machine.pendant"))
    }

    /// Enabled add-on workspaces not attached to `nest.import` or `machine.pendant`.
    pub fn general_workspaces(&self) -> Vec<ActiveSlotContribution> {
        self.slot_contributions(|slot| {
            !matches!(slot, Some("nest.import") | Some("machine.pendant"))
        })
    }

    pub fn request_render(&self, plugin_id: &str, workspace_id: &str, state_json: &str) {
        if let Some(worker) = self.workers.get(plugin_id) {
            worker.request_render(workspace_id, state_json);
        }
    }

    pub fn send_ui_event(&self, plugin_id: &str, workspace_id: &str, event_json: &str) {
        if let Some(worker) = self.workers.get(plugin_id) {
            worker.send_ui_event(workspace_id, event_json);
        }
    }

    pub fn invoke_command(&self, plugin_id: &str, cmd_id: &str, args_json: &str) {
        if let Some(worker) = self.workers.get(plugin_id) {
            worker.invoke_command(cmd_id, args_json);
        }
    }

    pub fn latest_panel(
        &self,
        plugin_id: &str,
        workspace_id: &str,
    ) -> Option<Arc<RichUiPanelSpec>> {
        self.workers
            .get(plugin_id)?
            .shared()
            .latest_panel(workspace_id)
    }

    pub fn is_plugin_busy(&self, plugin_id: &str) -> bool {
        self.workers
            .get(plugin_id)
            .is_some_and(|w| w.shared().busy.load(Ordering::Acquire))
    }

    pub fn last_plugin_error(&self, plugin_id: &str) -> Option<String> {
        if let Some(worker) = self.workers.get(plugin_id)
            && let Some(err) = worker.shared().last_error.read().clone()
        {
            return Some(err);
        }
        self.last_errors.read().get(plugin_id).cloned()
    }

    pub fn push_machine_status(&self, status: PendantMachineStatus) {
        *self.last_machine_status.write() = Some(status.clone());
        for worker in self.workers.values() {
            worker.set_job_active(status.job_busy);
            worker.push_machine_status(&status);
        }
    }

    pub fn drain_effects(&self) -> Vec<PluginHostEffect> {
        let mut out = Vec::new();
        while let Ok(eff) = self.effects_rx.try_recv() {
            out.push(eff);
        }
        out
    }
}

impl Drop for PluginManager {
    fn drop(&mut self) {
        let ids: Vec<String> = self.workers.keys().cloned().collect();
        for id in ids {
            if let Some(mut worker) = self.workers.shift_remove(&id) {
                worker.shutdown();
            }
        }
    }
}
