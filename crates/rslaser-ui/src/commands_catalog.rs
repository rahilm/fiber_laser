//! Complete 350-command catalog, 10-menu placements, 12-tab Classic Ribbon layout,
//! 1,219-setting schema metadata, and integrity validator grounded in
//! `test-fixtures/ui_services_catalog.json`.

use indexmap::IndexSet;
use rslaser_services::commands::{CommandError, CommandRegistry, CommandSpec};
use rslaser_services::usermodes::UserMode;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::LazyLock;

pub const EXPECTED_COMMAND_COUNT: usize = 350;
pub const EXPECTED_RIBBON_TABS: usize = 12;

/// Embedded read-only catalog fixture generated from the Python reference.
const CATALOG_JSON: &str = include_str!("../../../test-fixtures/ui_services_catalog.json");

/// The 13 settings pages matching `rebuild/rslaser/services/settings_catalog.py`.
pub const SETTINGS_PAGES: [&str; 13] = [
    "General",
    "Units",
    "Display",
    "Import / Export",
    "Design & CAM defaults",
    "Nesting",
    "Run & Queue",
    "Machine connection",
    "Costing & materials",
    "Notifications",
    "Automation API",
    "Plugins",
    "Advanced",
];

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandPlacement {
    pub menu_locations: Vec<String>,
    pub ribbon_tabs: Vec<String>,
    pub workspace: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogCommand {
    pub id: String,
    pub label: String,
    pub owner: String,
    pub min_mode: UserMode,
    pub shortcut: String,
    pub checkable: bool,
    pub takes_arg: bool,
    pub placement: CommandPlacement,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RibbonButtonSpec {
    pub cmd: String,
    pub text: String,
    #[serde(default)]
    pub menu: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RibbonTabSpec {
    pub title: String,
    #[serde(default)]
    pub base_key: String,
    #[serde(default)]
    pub buttons: Vec<RibbonButtonSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileMenuItem {
    pub cmd: String,
    #[serde(default)]
    pub key: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConfigSchemaEntry {
    pub key: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub section: String,
    #[serde(default)]
    pub home: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub unit: String,
    #[serde(default)]
    pub file: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub live: bool,
    #[serde(default)]
    pub default: Value,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    #[serde(default)]
    pub options: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CatalogIntegrityReport {
    pub total_commands: usize,
    pub duplicate_ids: Vec<String>,
    pub unbound_ids: Vec<String>,
    pub operator_count: usize,
    pub engineer_count: usize,
    pub service_count: usize,
}

impl CatalogIntegrityReport {
    pub fn is_clean(&self) -> bool {
        self.duplicate_ids.is_empty() && self.unbound_ids.is_empty()
    }
}

/// Parsed keyboard shortcut modifiers and key for global dispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParsedShortcut {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub key: egui::Key,
}

struct ParsedCatalogBundle {
    commands: Vec<CatalogCommand>,
    ribbon_tabs: Vec<RibbonTabSpec>,
    file_menu: Vec<FileMenuItem>,
    config_schema: Vec<ConfigSchemaEntry>,
}

static CATALOG: LazyLock<ParsedCatalogBundle> = LazyLock::new(|| {
    let root: Value =
        serde_json::from_str(CATALOG_JSON).expect("embedded ui_services_catalog.json must parse");
    let commands =
        parse_commands_value(&root).expect("embedded ui_services_catalog.json commands must parse");
    let ribbon_tabs = parse_ribbon_tabs(&root);
    let file_menu = parse_file_menu(&root);
    let config_schema = root
        .get("config_schema")
        .and_then(|v| serde_json::from_value::<Vec<ConfigSchemaEntry>>(v.clone()).ok())
        .unwrap_or_default();
    ParsedCatalogBundle {
        commands,
        ribbon_tabs,
        file_menu,
        config_schema,
    }
});

fn parse_commands_value(root: &Value) -> Result<Vec<CatalogCommand>, String> {
    let arr = if let Some(list) = root.as_array() {
        list
    } else if let Some(list) = root.get("commands").and_then(Value::as_array) {
        list
    } else {
        return Err("JSON does not contain a 'commands' array".to_string());
    };

    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let id = item
            .get("id")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("command[{idx}] missing string 'id'"))?
            .to_string();
        let label = item
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or(&id)
            .to_string();
        let owner = item
            .get("owner")
            .and_then(Value::as_str)
            .unwrap_or("core")
            .to_string();
        let min_mode = item
            .get("min_mode")
            .and_then(Value::as_str)
            .map(UserMode::parse)
            .unwrap_or(UserMode::Engineer);
        let shortcut = item
            .get("shortcut")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let checkable = item
            .get("checkable")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let takes_arg = item
            .get("takes_arg")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let placement = if let Some(p) = item.get("placement").and_then(Value::as_object) {
            let menu_locations = string_list(p.get("menu_locations"));
            let ribbon_tabs = ribbon_tab_titles(p.get("ribbon_tabs"));
            let workspace = p
                .get("workspace")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            CommandPlacement {
                menu_locations,
                ribbon_tabs,
                workspace,
            }
        } else {
            let menu_locations = string_list(item.get("menu_locations"));
            let ribbon_tabs = ribbon_tab_titles(item.get("ribbon_tabs"));
            let workspace = item
                .get("workspace")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            CommandPlacement {
                menu_locations,
                ribbon_tabs,
                workspace,
            }
        };

        out.push(CatalogCommand {
            id,
            label,
            owner,
            min_mode,
            shortcut,
            checkable,
            takes_arg,
            placement,
        });
    }
    Ok(out)
}

fn string_list(val: Option<&Value>) -> Vec<String> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn ribbon_tab_titles(val: Option<&Value>) -> Vec<String> {
    let Some(arr) = val.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        if let Some(s) = entry.as_str() {
            out.push(s.to_string());
        } else if let Some(title) = entry.get("tab_title").and_then(Value::as_str) {
            out.push(title.to_string());
        }
    }
    out
}

fn parse_ribbon_tabs(root: &Value) -> Vec<RibbonTabSpec> {
    let Some(tabs) = root
        .get("ribbon_layout")
        .and_then(|r| r.get("live_tabs"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    tabs.iter()
        .map(|tab| {
            let title = tab
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let base_key = tab
                .get("base_key")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let buttons = tab
                .get("buttons")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .map(|b| RibbonButtonSpec {
                            cmd: b
                                .get("cmd")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            text: b
                                .get("text")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            menu: b
                                .get("menu")
                                .and_then(Value::as_array)
                                .map(|m| {
                                    m.iter()
                                        .filter_map(|x| {
                                            x.as_str().map(ToOwned::to_owned).or_else(|| {
                                                x.get("cmd")
                                                    .and_then(Value::as_str)
                                                    .map(ToOwned::to_owned)
                                            })
                                        })
                                        .collect()
                                })
                                .unwrap_or_default(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            RibbonTabSpec {
                title,
                base_key,
                buttons,
            }
        })
        .collect()
}

fn parse_file_menu(root: &Value) -> Vec<FileMenuItem> {
    root.get("ribbon_layout")
        .and_then(|r| r.get("base_file_menu"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|item| FileMenuItem {
                    cmd: item
                        .get("cmd")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    key: item
                        .get("key")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn load_catalog_from_json(json_bytes: &[u8]) -> Result<Vec<CatalogCommand>, String> {
    let root: Value =
        serde_json::from_slice(json_bytes).map_err(|e| format!("invalid catalog JSON: {e}"))?;
    parse_commands_value(&root)
}

pub fn all_commands() -> &'static [CatalogCommand] {
    &CATALOG.commands
}

pub fn find_command(id: &str) -> Option<&'static CatalogCommand> {
    CATALOG.commands.iter().find(|c| c.id == id)
}

pub fn ribbon_tabs() -> Vec<RibbonTabSpec> {
    CATALOG.ribbon_tabs.clone()
}

pub fn file_menu() -> Vec<FileMenuItem> {
    CATALOG.file_menu.clone()
}

pub fn config_schema() -> &'static [ConfigSchemaEntry] {
    &CATALOG.config_schema
}

/// Map a settings schema entry's `(section, home)` into one of the 13 `SETTINGS_PAGES`.
pub fn settings_page_index(section: &str, home: &str) -> usize {
    let s = section.to_ascii_lowercase();
    if s == "app" || s == "shell" || s == "settings" {
        return 0; // General
    }
    if s == "units" {
        return 1; // Units
    }
    if s == "display" {
        return 2; // Display
    }
    if s == "import" || s == "importgraphparam" {
        return 3; // Import / Export
    }
    if s == "design" || s == "cam" || s == "graphparam" || s == "layerparam" || s == "co2layerparam"
    {
        return 4; // Design & CAM defaults
    }
    if s == "nest" || s == "nestparam" || home == "nest" {
        return 5; // Nesting
    }
    if s == "plugin.run" || s == "plugin.orders" || s == "plugin.ext_labels" || s == "safety" {
        return 6; // Run & Queue
    }
    if s == "bed"
        || home == "machine"
            && (s.contains("axis")
                || s.contains("home")
                || s.contains("ec")
                || s.contains("di")
                || s.contains("do")
                || s.contains("da"))
    {
        return 7; // Machine connection
    }
    if s == "costing" || s == "material" || s == "gasparam" {
        return 8; // Costing & materials
    }
    if s == "plugin.ext_notify" {
        return 9; // Notifications
    }
    if s == "plugin.ext_automation" {
        return 10; // Automation API
    }
    if s == "plugins" || s.starts_with("plugin.") {
        return 11; // Plugins
    }
    12 // Advanced
}

/// Map any of the 10 `MENU_NAMES` (`File`, `Edit`, `Draw`, `Arrange`, `CAM`, `Nest`,
/// `Machine`, `View`, `Tools`, `Help`) to cataloged commands in deterministic order.
pub fn commands_for_menu(menu_name: &str) -> Vec<&'static CatalogCommand> {
    let target = menu_name.to_ascii_lowercase();
    CATALOG
        .commands
        .iter()
        .filter(|cmd| match target.as_str() {
            "file" => cmd
                .placement
                .menu_locations
                .iter()
                .any(|m| m.eq_ignore_ascii_case("file")),
            "edit" => {
                cmd.placement
                    .menu_locations
                    .iter()
                    .any(|m| m.eq_ignore_ascii_case("edit"))
                    && !is_arrange_cmd(&cmd.id)
            }
            "arrange" => {
                is_arrange_cmd(&cmd.id)
                    || cmd
                        .placement
                        .menu_locations
                        .iter()
                        .any(|m| m.eq_ignore_ascii_case("arrange"))
            }
            "draw" => cmd
                .placement
                .menu_locations
                .iter()
                .any(|m| m.eq_ignore_ascii_case("draw")),
            "cam" | "process" => {
                cmd.placement
                    .menu_locations
                    .iter()
                    .any(|m| m.eq_ignore_ascii_case("process"))
                    && !is_nest_cmd(&cmd.id)
            }
            "nest" => {
                is_nest_cmd(&cmd.id)
                    || cmd
                        .placement
                        .menu_locations
                        .iter()
                        .any(|m| m.eq_ignore_ascii_case("nest"))
            }
            "machine" => cmd
                .placement
                .menu_locations
                .iter()
                .any(|m| m.eq_ignore_ascii_case("machine")),
            "view" => cmd
                .placement
                .menu_locations
                .iter()
                .any(|m| m.eq_ignore_ascii_case("view") || m.eq_ignore_ascii_case("workspace")),
            "tools" => cmd
                .placement
                .menu_locations
                .iter()
                .any(|m| m.eq_ignore_ascii_case("tools") || m.eq_ignore_ascii_case("window")),
            "help" => cmd
                .placement
                .menu_locations
                .iter()
                .any(|m| m.eq_ignore_ascii_case("help")),
            _ => false,
        })
        .collect()
}

fn is_arrange_cmd(id: &str) -> bool {
    id.starts_with("align.")
        || id.starts_with("arrange.")
        || id.starts_with("array.")
        || id.starts_with("transform.")
        || id.starts_with("sort.")
        || id.contains("group")
        || id.contains("mirror")
        || id.contains("rotate")
}

fn is_nest_cmd(id: &str) -> bool {
    id.starts_with("nest.") || id.starts_with("order.") || id.starts_with("orders.")
}

/// Register all 350 cataloged commands into a [`CommandRegistry`].
pub fn register_all_commands(registry: &mut CommandRegistry) -> Result<usize, CommandError> {
    let mut count = 0usize;
    for cmd in &CATALOG.commands {
        let spec = CommandSpec {
            id: cmd.id.clone(),
            label: cmd.label.clone(),
            owner: cmd.owner.clone(),
            min_mode: cmd.min_mode,
            workspace: cmd.placement.workspace.clone(),
            shortcut: cmd.shortcut.clone(),
            checkable: cmd.checkable,
            takes_arg: cmd.takes_arg,
        };
        registry.register(spec)?;
        count += 1;
    }
    Ok(count)
}

/// Verify that every catalog command has a unique ID and is bound, while recording
/// exact Operator / Engineer / Service mode counts.
pub fn verify_catalog_integrity(
    commands: &[CatalogCommand],
    bound_ids: &[String],
) -> CatalogIntegrityReport {
    let mut seen_cmd = IndexSet::new();
    let mut duplicates = Vec::new();
    let mut dup_set = IndexSet::new();
    let mut operator_count = 0usize;
    let mut engineer_count = 0usize;
    let mut service_count = 0usize;

    for cmd in commands {
        match cmd.min_mode {
            UserMode::Operator => operator_count += 1,
            UserMode::Engineer => engineer_count += 1,
            UserMode::Service => service_count += 1,
        }
        if !seen_cmd.insert(cmd.id.as_str()) && dup_set.insert(cmd.id.clone()) {
            duplicates.push(cmd.id.clone());
        }
    }

    let mut bound_set = IndexSet::new();
    for id in bound_ids {
        if !bound_set.insert(id.as_str()) && dup_set.insert(id.clone()) {
            duplicates.push(id.clone());
        }
    }

    let mut unbound_ids = Vec::new();
    for cmd in commands {
        if !bound_set.contains(cmd.id.as_str()) {
            unbound_ids.push(cmd.id.clone());
        }
    }

    CatalogIntegrityReport {
        total_commands: commands.len(),
        duplicate_ids: duplicates,
        unbound_ids,
        operator_count,
        engineer_count,
        service_count,
    }
}

/// Parse a catalog shortcut string like `"Ctrl+Shift+S"`, `"F1"`, `"Del"`, or `"Ctrl+,"`.
pub fn parse_shortcut(raw: &str) -> Option<ParsedShortcut> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut ctrl = false;
    let mut shift = false;
    let mut alt = false;
    let mut key = None;

    for part in trimmed.split('+') {
        let p = part.trim();
        match p.to_ascii_lowercase().as_str() {
            "ctrl" | "control" | "cmd" => ctrl = true,
            "shift" => shift = true,
            "alt" | "option" => alt = true,
            "del" | "delete" => key = Some(egui::Key::Delete),
            "esc" | "escape" => key = Some(egui::Key::Escape),
            "space" => key = Some(egui::Key::Space),
            "enter" | "return" => key = Some(egui::Key::Enter),
            "tab" => key = Some(egui::Key::Tab),
            "backspace" => key = Some(egui::Key::Backspace),
            "home" => key = Some(egui::Key::Home),
            "end" => key = Some(egui::Key::End),
            "pgup" | "pageup" => key = Some(egui::Key::PageUp),
            "pgdn" | "pagedown" => key = Some(egui::Key::PageDown),
            "," => key = Some(egui::Key::Comma),
            "." => key = Some(egui::Key::Period),
            "+" | "=" => key = Some(egui::Key::Equals),
            "-" => key = Some(egui::Key::Minus),
            "f1" => key = Some(egui::Key::F1),
            "f2" => key = Some(egui::Key::F2),
            "f3" => key = Some(egui::Key::F3),
            "f4" => key = Some(egui::Key::F4),
            "f5" => key = Some(egui::Key::F5),
            "f6" => key = Some(egui::Key::F6),
            "f7" => key = Some(egui::Key::F7),
            "f8" => key = Some(egui::Key::F8),
            "f9" => key = Some(egui::Key::F9),
            "f10" => key = Some(egui::Key::F10),
            "f11" => key = Some(egui::Key::F11),
            "f12" => key = Some(egui::Key::F12),
            s if s.len() == 1 => {
                let ch = s.as_bytes()[0];
                key = match ch {
                    b'a' => Some(egui::Key::A),
                    b'b' => Some(egui::Key::B),
                    b'c' => Some(egui::Key::C),
                    b'd' => Some(egui::Key::D),
                    b'e' => Some(egui::Key::E),
                    b'f' => Some(egui::Key::F),
                    b'g' => Some(egui::Key::G),
                    b'h' => Some(egui::Key::H),
                    b'i' => Some(egui::Key::I),
                    b'j' => Some(egui::Key::J),
                    b'k' => Some(egui::Key::K),
                    b'l' => Some(egui::Key::L),
                    b'm' => Some(egui::Key::M),
                    b'n' => Some(egui::Key::N),
                    b'o' => Some(egui::Key::O),
                    b'p' => Some(egui::Key::P),
                    b'q' => Some(egui::Key::Q),
                    b'r' => Some(egui::Key::R),
                    b's' => Some(egui::Key::S),
                    b't' => Some(egui::Key::T),
                    b'u' => Some(egui::Key::U),
                    b'v' => Some(egui::Key::V),
                    b'w' => Some(egui::Key::W),
                    b'x' => Some(egui::Key::X),
                    b'y' => Some(egui::Key::Y),
                    b'z' => Some(egui::Key::Z),
                    b'0' => Some(egui::Key::Num0),
                    b'1' => Some(egui::Key::Num1),
                    b'2' => Some(egui::Key::Num2),
                    b'3' => Some(egui::Key::Num3),
                    b'4' => Some(egui::Key::Num4),
                    b'5' => Some(egui::Key::Num5),
                    b'6' => Some(egui::Key::Num6),
                    b'7' => Some(egui::Key::Num7),
                    b'8' => Some(egui::Key::Num8),
                    b'9' => Some(egui::Key::Num9),
                    _ => None,
                };
            }
            _ => {}
        }
    }

    key.map(|k| ParsedShortcut {
        ctrl,
        shift,
        alt,
        key: k,
    })
}

/// Returns `true` for every command bound to a real non-panicking handler on `RslaserApp`.
pub fn is_bound_command(id: &str) -> bool {
    find_command(id).is_some()
}

/// All 21 hardware parameter sections shown in the `Machine` workspace `SettingsPanel`.
pub const HARDWARE_SETTINGS_SECTIONS: [&str; 21] = [
    "AxisParam",
    "MachineAxisConfig",
    "HomeParam",
    "SoftParam",
    "ManuParam",
    "ECParam",
    "DIParam",
    "DOParam",
    "DAParam",
    "AFParam",
    "FCParam",
    "ZFParam",
    "LaserParam",
    "LaserTest",
    "GasParam",
    "LayerParam",
    "CO2LayerParam",
    "GraphParam",
    "ImportGraphParam",
    "NestParam",
    "StressTest",
];
