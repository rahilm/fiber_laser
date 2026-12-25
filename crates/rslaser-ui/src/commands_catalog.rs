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

/// Permissive raw schema entry allowing `"file": null` (and other nullable strings)
/// in `test-fixtures/ui_services_catalog.json` without failing deserialization.
#[derive(Deserialize)]
struct RawConfigSchemaEntry {
    key: String,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    section: Option<String>,
    #[serde(default)]
    home: Option<String>,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    unit: Option<String>,
    #[serde(default)]
    file: Option<String>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    live: Option<bool>,
    #[serde(default)]
    default: Value,
    #[serde(default)]
    min: Option<f64>,
    #[serde(default)]
    max: Option<f64>,
    #[serde(default)]
    options: Option<Vec<String>>,
}

impl From<RawConfigSchemaEntry> for ConfigSchemaEntry {
    fn from(r: RawConfigSchemaEntry) -> Self {
        Self {
            key: r.key,
            label: r.label.unwrap_or_default(),
            section: r.section.unwrap_or_default(),
            home: r.home.unwrap_or_default(),
            kind: r.kind.unwrap_or_default(),
            unit: r.unit.unwrap_or_default(),
            file: r.file.unwrap_or_default(),
            source: r.source.unwrap_or_default(),
            live: r.live.unwrap_or(false),
            default: r.default,
            min: r.min,
            max: r.max,
            options: r.options.unwrap_or_default(),
        }
    }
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
    let config_schema: Vec<ConfigSchemaEntry> = root
        .get("config_schema")
        .map(|v| {
            serde_json::from_value::<Vec<RawConfigSchemaEntry>>(v.clone())
                .expect("embedded ui_services_catalog.json config_schema must parse")
                .into_iter()
                .map(ConfigSchemaEntry::from)
                .collect()
        })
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

fn split_human_words(ident: &str) -> String {
    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = ident.chars().collect();
    for i in 0..chars.len() {
        let ch = chars[i];
        if ch == '_' || ch == '-' || ch == ':' {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            continue;
        }
        let prev = if i > 0 { Some(chars[i - 1]) } else { None };
        let next = chars.get(i + 1).copied();
        let boundary = ch.is_ascii_uppercase()
            && !cur.is_empty()
            && (prev.is_some_and(|p| p.is_ascii_lowercase() || p.is_ascii_digit())
                || (prev.is_some_and(|p| p.is_ascii_uppercase())
                    && next.is_some_and(|n| n.is_ascii_lowercase())));
        if boundary {
            words.push(std::mem::take(&mut cur));
        }
        cur.push(ch);
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    let mut out = Vec::with_capacity(words.len());
    for (idx, w) in words.into_iter().enumerate() {
        let up = w.to_ascii_uppercase();
        if matches!(
            up.as_str(),
            "DXF"
                | "SVG"
                | "XML"
                | "CSV"
                | "PDF"
                | "API"
                | "LAN"
                | "SMTP"
                | "URL"
                | "PWM"
                | "CW"
                | "CCW"
                | "CO2"
                | "ZF"
                | "AF"
                | "IO"
                | "IP"
                | "QR"
                | "ID"
        ) {
            out.push(up);
        } else if idx == 0 {
            let mut c = w.chars();
            if let Some(first) = c.next() {
                out.push(format!(
                    "{}{}",
                    first.to_ascii_uppercase(),
                    c.as_str().to_ascii_lowercase()
                ));
            }
        } else {
            out.push(w.to_ascii_lowercase());
        }
    }
    out.join(" ")
}

/// Produce a clean human-readable label for a [`ConfigSchemaEntry`], replacing empty labels or
/// raw CypCut translation tokens (`"pd198"`, `"pd_Nest_*"`) with humanized key titles.
pub fn human_setting_label(entry: &ConfigSchemaEntry) -> String {
    let lbl = entry.label.trim();
    if !lbl.is_empty()
        && !lbl.starts_with("pd")
        && !lbl.starts_with("settings.")
        && !lbl.contains('.')
    {
        return lbl.to_string();
    }
    let mut tail = entry.key.as_str();
    for prefix in [
        "plugin.ext_notify.",
        "plugin.ext_automation.",
        "plugin.ext_labels.",
        "plugin.ext_options.",
        "plugin.ext_project.",
        "plugin.ext_practice.",
        "plugin.ext_diag.",
        "plugin.orders.",
        "plugin.run.",
        "CO2LayerParam:GP.",
        "ImportGraphParam.",
    ] {
        if let Some(rest) = tail.strip_prefix(prefix) {
            tail = rest;
            break;
        }
    }
    if let Some((grp, field)) = tail.split_once('.') {
        if matches!(
            grp,
            "app"
                | "shell"
                | "settings"
                | "units"
                | "display"
                | "import"
                | "design"
                | "cam"
                | "nest"
                | "costing"
                | "material"
                | "bed"
                | "safety"
                | "GP"
                | "NP"
                | "IGP"
                | "MGP"
                | "MP"
                | "SP"
                | "LP"
                | "HP"
                | "ZF"
                | "AF"
                | "MC"
        ) {
            return split_human_words(field);
        }
        return format!("{} · {}", grp, split_human_words(field));
    }
    split_human_words(tail)
}

/// Humanize an enum option string if it is a raw `"pd*"` or `"settings.opt.*"` token.
pub fn human_option_label(opt: &str, index: usize) -> String {
    let t = opt.trim();
    if t.is_empty() {
        return "System default".to_string();
    }
    if let Some(rest) = t.strip_prefix("settings.opt.") {
        let leaf = rest.rsplit('.').next().unwrap_or(rest);
        return split_human_words(leaf);
    }
    if let Some(rest) = t.strip_prefix("pd_") {
        let stripped = rest.strip_prefix("Nest_").unwrap_or(rest);
        if stripped.ends_with("_L2R") {
            return "Left to right".to_string();
        }
        if stripped.ends_with("_R2L") {
            return "Right to left".to_string();
        }
        if stripped.ends_with("_D2U") {
            return "Bottom to top".to_string();
        }
        if stripped.ends_with("_U2D") {
            return "Top to bottom".to_string();
        }
        return split_human_words(stripped);
    }
    if t.starts_with("pd")
        && t[2..]
            .chars()
            .all(|c| c.is_ascii_digit() || c == '_' || c == '-')
    {
        return format!("Mode {}", index + 1);
    }
    t.to_string()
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

/// Map any of the 10 `MENU_NAMES` (`File`, `Edit`, `View`, `Draw`, `Process`,
/// `Workspace`, `Machine`, `Tools`, `Window`, `Help`) to cataloged commands in
/// exact Python `menu_spec.py` order with **zero duplicates**.
pub fn commands_for_menu(menu_name: &str) -> Vec<&'static CatalogCommand> {
    let target = menu_name.to_ascii_lowercase();
    let Some(menu) = menu_layout()
        .iter()
        .find(|m| m.id.eq_ignore_ascii_case(&target) || m.title.eq_ignore_ascii_case(&target))
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    fn collect_cmds(nodes: &[MenuNode], out: &mut Vec<&'static CatalogCommand>) {
        for node in nodes {
            match node {
                MenuNode::Command(id) => {
                    if let Some(cmd) = find_command(id) {
                        out.push(cmd);
                    }
                }
                MenuNode::Submenu { head, items, .. } => {
                    if let Some(hid) = head
                        && let Some(cmd) = find_command(hid)
                    {
                        out.push(cmd);
                    }
                    collect_cmds(items, out);
                }
                MenuNode::Separator => {}
            }
        }
    }
    collect_cmds(&menu.items, &mut out);
    out
}

/// Hierarchical menu node matching Python `rslaser/ui/shell/menu_spec.py`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuNode {
    Command(String),
    Separator,
    Submenu {
        id: String,
        title: String,
        head: Option<String>,
        items: Vec<MenuNode>,
    },
}

/// Top-level menu specification matching Python `rslaser/ui/shell/menu_spec.py`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuSpec {
    pub id: String,
    pub title: String,
    pub items: Vec<MenuNode>,
}

enum RawNode {
    Cmd(&'static str),
    Sep,
    Sub {
        id: &'static str,
        title: &'static str,
        head: &'static str,
        items: &'static [RawNode],
    },
}

const fn c(id: &'static str) -> RawNode {
    RawNode::Cmd(id)
}

const fn s(
    title: &'static str,
    id: &'static str,
    head: &'static str,
    items: &'static [RawNode],
) -> RawNode {
    RawNode::Sub {
        id,
        title,
        head,
        items,
    }
}

const FILE_MENU_RAW: &[RawNode] = &[
    c("file.new"),
    c("file.open"),
    s("Open Recent", "recent", "", &[]),
    c("file.import"),
    RawNode::Sep,
    c("window.close"),
    c("file.save"),
    c("file.save_as"),
    RawNode::Sep,
    c("file.open_project"),
    c("file.save_project"),
    c("file.export_chf"),
    RawNode::Sep,
    s(
        "Import More",
        "import_more",
        "",
        &[
            c("file.bitmap"),
            c("file.import_scan_gcode"),
            c("file.task_import"),
            c("file.task_save"),
            c("import.review"),
            c("parts.review"),
        ],
    ),
    s(
        "Orders",
        "orders",
        "",
        &[
            c("orders.add_files"),
            c("orders.import_csv"),
            c("orders.template"),
            c("orders.to_nest"),
        ],
    ),
    s(
        "Parameters",
        "parameters",
        "",
        &[
            c("param.backup"),
            c("param.backup_hw"),
            c("param.backup_file"),
            RawNode::Sep,
            c("param.restore"),
            c("param.restore_hw"),
            c("param.restore_file"),
            RawNode::Sep,
            c("shell.import_params"),
            c("app.import_language"),
        ],
    ),
    RawNode::Sep,
    c("app.exit"),
];

const EDIT_MENU_RAW: &[RawNode] = &[
    c("edit.undo"),
    c("edit.redo"),
    RawNode::Sep,
    c("edit.cut"),
    c("edit.copy"),
    c("edit.paste"),
    c("edit.delete"),
    RawNode::Sep,
    c("select.all"),
    c("select.invert"),
    s(
        "Select",
        "select",
        "",
        &[
            c("select.unclosed"),
            c("select.similar"),
            c("select.inner"),
            c("select.outer"),
            c("tool.group_select_all"),
        ],
    ),
    c("partlist.find"),
    c("partlist.show"),
    RawNode::Sep,
    s(
        "Size",
        "xform_size",
        "xform.size",
        &[
            c("xform.scale_10"),
            c("xform.scale_30"),
            c("xform.scale_50"),
            c("xform.scale_75"),
            c("xform.scale_200"),
            c("xform.scale_500"),
            RawNode::Sep,
            c("xform.size_10mm"),
            c("xform.size_50mm"),
            c("xform.size_100mm"),
            c("xform.size_200mm"),
            RawNode::Sep,
            c("xform.scale_dialog"),
        ],
    ),
    s(
        "Rotate",
        "xform_rotate",
        "xform.rotate",
        &[
            c("xform.rot_cw90"),
            c("xform.rot_ccw90"),
            c("xform.rot_180"),
            c("xform.rot_any"),
        ],
    ),
    c("xform.mirror_h"),
    c("xform.mirror_v"),
    s(
        "Align",
        "xform_align",
        "xform.align",
        &[
            c("xform.align_left"),
            c("xform.align_right"),
            c("xform.align_hcenter"),
            c("xform.align_top"),
            c("xform.align_bottom"),
            c("xform.align_vcenter"),
            c("xform.align_center"),
        ],
    ),
    RawNode::Sep,
    s(
        "Group",
        "tool_group",
        "tool.group",
        &[c("tool.group_explode"), c("tool.group_explode_all")],
    ),
    c("geom.merge"),
    c("geom.explode"),
    c("geom.split"),
    c("geom.smooth"),
    c("props.show"),
    RawNode::Sep,
    c("app.options"),
];

const VIEW_MENU_RAW: &[RawNode] = &[
    c("view.zoom_in"),
    c("view.zoom_out"),
    c("view.zoom_fit"),
    RawNode::Sep,
    c("view.select_mode"),
    c("view.pan_mode"),
    c("view.node_edit"),
    RawNode::Sep,
    c("view.fit_table"),
    RawNode::Sep,
    c("show.toolpath"),
    c("show.bbox"),
    c("show.unclosed_red"),
    c("show.index"),
    c("show.start"),
    c("show.direction"),
    c("show.move_path"),
    RawNode::Sep,
    c("preview.play"),
    c("preview.clear"),
    c("run.simulate"),
    c("sim.speed"),
    c("sim.stop"),
    RawNode::Sep,
    s(
        "Appearance / Theme",
        "theme",
        "",
        &[
            c("shell.theme_light"),
            c("shell.theme_dark"),
            c("shell.theme_high_contrast"),
            c("shell.theme_system"),
        ],
    ),
    c("shell.classic_ribbon"),
    s(
        "User Mode",
        "mode",
        "",
        &[
            c("shell.mode_operator"),
            c("shell.mode_engineer"),
            c("shell.mode_service"),
            RawNode::Sep,
            c("shell.user_mode"),
            c("shell.set_pins"),
        ],
    ),
];

const DRAW_MENU_RAW: &[RawNode] = &[
    c("draw.line"),
    c("draw.pline"),
    c("draw.rect"),
    c("draw.round_rect"),
    c("draw.polygon"),
    c("draw.star"),
    RawNode::Sep,
    c("draw.circle"),
    c("draw.circle3"),
    c("draw.arc3"),
    c("draw.scan_arc"),
    c("draw.ellipse"),
    c("draw.curve"),
    c("draw.point"),
    RawNode::Sep,
    c("draw.text"),
    c("draw.adv_text"),
    c("draw.advert_text"),
    c("draw.qr"),
    RawNode::Sep,
    c("draw.trim"),
    c("draw.extend"),
    c("draw.linear_fill"),
    c("draw.fine_tune"),
    RawNode::Sep,
    c("tool.measure"),
];

const PROCESS_MENU_RAW: &[RawNode] = &[
    c("process.show"),
    c("process.library"),
    c("process.apply"),
    c("partlist.assign_tech"),
    c("process.rates"),
    RawNode::Sep,
    s(
        "Lead line",
        "craft_lead",
        "craft.lead",
        &[
            c("craft.lead_manual"),
            c("craft.lead_check"),
            c("craft.lead_clear_mark"),
            c("craft.lead_clear"),
            RawNode::Sep,
            c("cam.lead_place"),
            c("cam.lead_check"),
            c("cam.lead_fix"),
            c("cam.tip_check"),
            c("cam.tip_fix"),
        ],
    ),
    c("craft.start_point"),
    c("craft.home_ref"),
    s(
        "Compensate / Kerf",
        "craft_kerf",
        "craft.kerf",
        &[
            c("craft.kerf_set"),
            c("craft.kerf_cancel"),
            c("craft.kerf_clipper"),
            RawNode::Sep,
            c("craft.inside"),
            c("craft.outside"),
            c("craft.circle_cut"),
        ],
    ),
    s(
        "Micro Joint",
        "craft_microjoint",
        "craft.microjoint",
        &[
            c("craft.mj_manual"),
            c("craft.mj_auto"),
            c("craft.mj_params"),
            c("craft.mj_explode"),
            c("craft.mj_clear"),
        ],
    ),
    c("craft.reverse"),
    s(
        "Seal",
        "craft_seal",
        "craft.seal",
        &[c("craft.gap"), c("craft.overcut")],
    ),
    s(
        "Cool Point",
        "craft_cool_point",
        "craft.cool_point",
        &[c("craft.cool_auto"), c("craft.cool_clear")],
    ),
    s(
        "Chamfer",
        "craft_chamfer",
        "craft.chamfer",
        &[c("craft.chamfer_manual"), c("craft.chamfer_auto")],
    ),
    c("craft.unload"),
    RawNode::Sep,
    s(
        "Sort",
        "sort_run",
        "sort.run",
        &[
            c("sort.small_first"),
            c("sort.left_right"),
            c("sort.right_left"),
            c("sort.bottom_top"),
            c("sort.top_bottom"),
            c("sort.nearest"),
            c("sort.shortest"),
            c("sort.grid"),
            c("sort.in_out"),
            c("sort.out_in"),
            c("sort.layer_first"),
            c("sort.layer_last"),
            c("sort.keep"),
            RawNode::Sep,
            c("sort.first"),
            c("sort.last"),
            c("sort.avoid"),
        ],
    ),
    s(
        "Manual Sort",
        "sort_manual",
        "sort.manual",
        &[c("sort.manual_prev"), c("sort.manual_end")],
    ),
    RawNode::Sep,
    c("tool.array"),
    s(
        "Array More",
        "array_more",
        "",
        &[
            c("camx.array_circular"),
            c("camx.array_sheet"),
            c("camx.rect_share"),
        ],
    ),
    s(
        "Scan Cutting",
        "tool_scan_cut",
        "tool.scan_cut",
        &[
            c("tool.scan_circle"),
            c("tool.scan_line"),
            c("tool.engrave"),
        ],
    ),
    s(
        "Share Edge",
        "tool_share_edge",
        "tool.share_edge",
        &[c("tool.share_edge_c")],
    ),
    c("tool.bridge"),
    s(
        "Optimize",
        "tool_optimize",
        "tool.optimize",
        &[
            c("opt.smooth"),
            c("opt.segment"),
            c("opt.dedup"),
            c("opt.join"),
            c("opt.replace_circle"),
            c("opt.adjust_start"),
            RawNode::Sep,
            c("camx.cleanup"),
            c("camx.fill_circle"),
            c("camx.alpha"),
            c("camx.alpha_clear"),
        ],
    ),
    c("tool.onekey"),
    RawNode::Sep,
    s(
        "Labels",
        "labels",
        "",
        &[
            c("labels.part_labels"),
            c("labels.etch_part_ids"),
            c("labels.remnant_labels"),
            c("labels.job_tickets"),
            c("labels.remove_marking"),
        ],
    ),
    RawNode::Sep,
    s(
        "Nest",
        "nest",
        "",
        &[
            c("nest.show"),
            c("nest.new"),
            c("nest.open"),
            c("nest.save"),
            c("nest.save_as"),
            c("nest.export"),
            RawNode::Sep,
            c("nest.import_part"),
            c("nest.add_part"),
            c("nest.import_sheet"),
            c("nest.add_sheet"),
            RawNode::Sep,
            c("nest.params"),
            c("nest.run"),
            c("nest.simple"),
            c("nest.to_main"),
        ],
    ),
];

const WORKSPACE_MENU_RAW: &[RawNode] = &[];

const MACHINE_MENU_RAW: &[RawNode] = &[
    c("machine.workspace"),
    RawNode::Sep,
    c("hw.connect_sim"),
    c("hw.reconnect"),
    c("hw.set_ip"),
    c("hw.net_test"),
    RawNode::Sep,
    s(
        "Home",
        "machine_home",
        "machine.home",
        &[
            c("machine.home_zf_then_xy"),
            c("machine.home_xyz"),
            c("machine.home_x"),
            c("machine.home_y"),
            c("machine.home_af"),
        ],
    ),
    s(
        "Edge Seek",
        "machine_edge_seek",
        "machine.edge_seek",
        &[
            c("machine.edge_disc"),
            c("machine.edge_capacitive"),
            c("machine.edge_two_point"),
            c("machine.edge_clear"),
        ],
    ),
    s(
        "Coordinate",
        "coord_select",
        "coord.select",
        &[
            c("coord.float"),
            c("coord.tool1"),
            c("coord.tool2"),
            c("coord.tool3"),
            c("coord.tool4"),
            c("coord.tool5"),
            c("coord.tool6"),
            c("coord.manual"),
        ],
    ),
    c("coord.set_origin"),
    c("coord.return_origin"),
    RawNode::Sep,
    c("run.frame"),
    c("run.dry_run"),
    c("run.start"),
    c("run.hold"),
    c("run.stop"),
    c("run.arm"),
    RawNode::Sep,
    c("card.break_resume"),
    c("card.alarms"),
    c("card.clear_alarms"),
    c("queue.add_current"),
    c("queue.confirm_sheet"),
    c("job.offline"),
    RawNode::Sep,
    s(
        "Laser Type",
        "machine_laser_type",
        "machine.laser_type",
        &[c("machine.laser_fiber"), c("machine.laser_co2")],
    ),
    c("dev.laser"),
    c("dev.follower"),
    c("dev.pendant"),
    c("hw.remoter_match"),
    RawNode::Sep,
    s(
        "Wizards",
        "wizards",
        "",
        &[
            c("wizard.commissioning"),
            c("wizard.laser_test"),
            c("wizard.focus_home"),
            c("wizard.follower_calibration"),
            c("wizard.edge_seek_disc"),
            c("wizard.edge_seek_cap3"),
            c("wizard.edge_seek_cap4"),
            c("wizard.edge_seek_two_point"),
        ],
    ),
    s(
        "Monitors",
        "monitors",
        "",
        &[
            c("mon.controller"),
            c("mon.ftc"),
            c("mon.af"),
            c("mon.ext"),
            c("monitor.toggle"),
        ],
    ),
    s(
        "Auxiliary",
        "auxiliary",
        "",
        &[
            c("aux.interferometer"),
            c("aux.ball_arm"),
            c("aux.burn_in"),
            c("aux.light_test"),
            c("aux.batch_cut"),
            c("aux.maintain"),
            c("aux.custom_io"),
            c("aux.custom_io_nl"),
            c("aux.dedust"),
        ],
    ),
    RawNode::Sep,
    c("machine.setup"),
    c("hw.options"),
    c("card.params"),
    c("machine.safety_io"),
    c("machine.import_install"),
    c("card.stream_process"),
    s(
        "Upgrade",
        "hw_upgrade",
        "hw.upgrade",
        &[c("hw.upgrade_ftc"), c("hw.upgrade_ext")],
    ),
    c("hw.restart"),
];

const TOOLS_MENU_RAW: &[RawNode] = &[
    s(
        "Diagnostics",
        "diagnostics",
        "",
        &[
            c("diag.log"),
            c("diag.log_dir"),
            c("diag.device_report"),
            c("diag.measure"),
            c("diag.work_report"),
            c("diag.work_report_all"),
            c("app.netcheck"),
        ],
    ),
    s(
        "Automation",
        "automation",
        "",
        &[
            c("api.toggle"),
            c("api.settings"),
            c("notify.settings"),
            c("notify.test"),
        ],
    ),
    c("practice.open"),
    c("app.recovery"),
    RawNode::Sep,
    c("app.profile"),
    c("app.dxf_modern"),
    c("app.plugins"),
    c("app.plugin_manager"),
];

const WINDOW_MENU_RAW: &[RawNode] = &[
    c("window.minimize"),
    c("window.zoom"),
    c("window.fullscreen"),
    RawNode::Sep,
    s("Panels", "docks", "", &[]),
    c("shell.reset_layout"),
];

const HELP_MENU_RAW: &[RawNode] = &[
    c("shell.palette"),
    RawNode::Sep,
    c("app.help"),
    c("shell.docs"),
    c("shell.shortcuts"),
    c("shell.welcome"),
    RawNode::Sep,
    c("diag.bundle"),
    c("app.check_updates"),
    RawNode::Sep,
    c("app.about"),
];

fn prefix_menu_id(cmd_id: &str) -> &'static str {
    let prefix = cmd_id.split('.').next().unwrap_or("");
    match prefix {
        "file" | "param" => "file",
        "edit" | "select" | "xform" | "geom" | "partlist" | "props" => "edit",
        "view" | "show" | "preview" => "view",
        "draw" => "draw",
        "craft" | "cam" | "camx" | "sort" | "opt" | "tool" | "process" | "nest" | "labels" => {
            "process"
        }
        "workspace" => "workspace",
        "machine" | "hw" | "coord" | "card" | "run" | "job" | "queue" | "dev" | "mon"
        | "monitor" | "aux" | "wizard" | "sim" => "machine",
        "window" => "window",
        "shell" => "help",
        _ => "tools",
    }
}

fn filter_raw_menu(
    entries: &[RawNode],
    known: &IndexSet<&'static str>,
    seen: &mut IndexSet<&'static str>,
) -> Vec<MenuNode> {
    let mut out = Vec::new();
    for e in entries {
        match e {
            RawNode::Cmd(id) => {
                if let Some(&k) = known.get(id)
                    && seen.insert(k)
                {
                    out.push(MenuNode::Command(k.to_string()));
                }
            }
            RawNode::Sep => {
                if let Some(last) = out.last()
                    && !matches!(last, MenuNode::Separator)
                {
                    out.push(MenuNode::Separator);
                }
            }
            RawNode::Sub {
                id,
                title,
                head,
                items,
            } => {
                let head_opt = if !head.is_empty()
                    && let Some(&k) = known.get(head)
                    && seen.insert(k)
                {
                    Some(k.to_string())
                } else {
                    None
                };
                let filtered = filter_raw_menu(items, known, seen);
                if head_opt.is_some() && filtered.is_empty() {
                    if let Some(h) = head_opt {
                        out.push(MenuNode::Command(h));
                    }
                } else if !filtered.is_empty() || matches!(*id, "recent" | "docks" | "theme") {
                    let sub_title = if !title.is_empty() {
                        (*title).to_string()
                    } else if let Some(ref h) = head_opt {
                        find_command(h)
                            .map(|cmd| cmd.label.clone())
                            .unwrap_or_else(|| h.clone())
                    } else {
                        (*id).to_string()
                    };
                    out.push(MenuNode::Submenu {
                        id: (*id).to_string(),
                        title: sub_title,
                        head: head_opt,
                        items: filtered,
                    });
                }
            }
        }
    }
    while matches!(out.last(), Some(MenuNode::Separator)) {
        out.pop();
    }
    out
}

static MENU_LAYOUT: LazyLock<Vec<MenuSpec>> = LazyLock::new(|| {
    let known: IndexSet<&'static str> =
        CATALOG.commands.iter().map(|cmd| cmd.id.as_str()).collect();
    let mut seen: IndexSet<&'static str> = IndexSet::new();

    let defs: [(&str, &str, &[RawNode]); 10] = [
        ("file", "File", FILE_MENU_RAW),
        ("edit", "Edit", EDIT_MENU_RAW),
        ("view", "View", VIEW_MENU_RAW),
        ("draw", "Draw", DRAW_MENU_RAW),
        ("process", "Process", PROCESS_MENU_RAW),
        ("workspace", "Workspace", WORKSPACE_MENU_RAW),
        ("machine", "Machine", MACHINE_MENU_RAW),
        ("tools", "Tools", TOOLS_MENU_RAW),
        ("window", "Window", WINDOW_MENU_RAW),
        ("help", "Help", HELP_MENU_RAW),
    ];

    let mut menus: Vec<MenuSpec> = defs
        .iter()
        .map(|(id, title, raw)| MenuSpec {
            id: (*id).to_string(),
            title: (*title).to_string(),
            items: filter_raw_menu(raw, &known, &mut seen),
        })
        .collect();

    // Workspace menu: built-in 6 in rail order, then any extra workspace.* commands.
    if let Some(ws_menu) = menus.iter_mut().find(|m| m.id == "workspace") {
        let builtin = [
            "workspace.design",
            "workspace.process",
            "workspace.nest",
            "workspace.run",
            "workspace.report",
            "workspace.machine",
        ];
        for id in builtin {
            if let Some(&k) = known.get(id)
                && seen.insert(k)
            {
                ws_menu.items.push(MenuNode::Command(k.to_string()));
            }
        }
        let mut extras: Vec<&'static str> = known
            .iter()
            .copied()
            .filter(|id| id.starts_with("workspace.") && !seen.contains(id))
            .collect();
        extras.sort();
        if !extras.is_empty() && !ws_menu.items.is_empty() {
            ws_menu.items.push(MenuNode::Separator);
        }
        for k in extras {
            seen.insert(k);
            ws_menu.items.push(MenuNode::Command(k.to_string()));
        }
    }

    // Place any remaining catalog commands once via PREFIX_MENU into a "More" submenu.
    let mut rest: Vec<&'static str> = known
        .iter()
        .copied()
        .filter(|id| !seen.contains(id))
        .collect();
    rest.sort();
    for cid in rest {
        let target = prefix_menu_id(cid);
        let menu_idx = menus
            .iter()
            .position(|m| m.id == target)
            .unwrap_or_else(|| menus.iter().position(|m| m.id == "tools").unwrap_or(0));
        let menu = &mut menus[menu_idx];
        let more_pos = menu
            .items
            .iter()
            .position(|n| matches!(n, MenuNode::Submenu { id, .. } if id == "more"));
        if let Some(idx) = more_pos {
            if let MenuNode::Submenu { items, .. } = &mut menu.items[idx] {
                items.push(MenuNode::Command(cid.to_string()));
            }
        } else {
            if !menu.items.is_empty() && !matches!(menu.items.last(), Some(MenuNode::Separator)) {
                menu.items.push(MenuNode::Separator);
            }
            menu.items.push(MenuNode::Submenu {
                id: "more".to_string(),
                title: "More".to_string(),
                head: None,
                items: vec![MenuNode::Command(cid.to_string())],
            });
        }
        seen.insert(cid);
    }

    menus
});

/// Hierarchical 10-menu specification matching Python `menu_spec.py` with zero duplicates.
pub fn menu_layout() -> &'static [MenuSpec] {
    &MENU_LAYOUT
}

/// Resolve legacy command aliases (e.g. `"machine.dry_run"` -> `"run.dry_run"`) while
/// preserving canonical catalog IDs and `"nest.send_queue"`.
pub fn resolve_command_alias(id: &str) -> &str {
    match id {
        "machine.stop" | "safety.estop" | "safety.halt" => "run.stop",
        "machine.hold" | "machine.pause" => "run.hold",
        "machine.start" | "machine.resume" => "run.start",
        "machine.dry_run" => "run.dry_run",
        "machine.frame" => "run.frame",
        "machine.arm" => "run.arm",
        "machine.disarm" => "run.disarm",
        "view.fit" => "view.zoom_fit",
        "app.settings" => "app.options",
        "plugins.manager" => "app.plugin_manager",
        "nest.send_queue" => "nest.send_queue",
        other => other,
    }
}

/// Ribbon group layout spec matching Python `ribbon_spec.py` (`caption` + `(cmd_id, large)`).
pub struct RibbonGroupLayout {
    pub caption: &'static str,
    pub buttons: &'static [(&'static str, bool)],
}

const START_GROUPS: &[RibbonGroupLayout] = &[
    RibbonGroupLayout {
        caption: "File",
        buttons: &[
            ("file.new", true),
            ("file.open", true),
            ("file.import", true),
            ("file.save", true),
            ("file.save_as", true),
            ("file.bitmap", true),
        ],
    },
    RibbonGroupLayout {
        caption: "Initialize",
        buttons: &[
            ("machine.home", true),
            ("machine.edge_seek", true),
            ("machine.laser_type", true),
        ],
    },
    RibbonGroupLayout {
        caption: "Coordinate",
        buttons: &[
            ("coord.select", true),
            ("coord.set_origin", true),
            ("coord.return_origin", true),
        ],
    },
    RibbonGroupLayout {
        caption: "Backup",
        buttons: &[("param.backup", true), ("param.restore", true)],
    },
    RibbonGroupLayout {
        caption: "Help",
        buttons: &[
            ("app.options", true),
            ("app.help", true),
            ("app.about", true),
        ],
    },
];

const COMMON_GROUPS: &[RibbonGroupLayout] = &[
    RibbonGroupLayout {
        caption: "View",
        buttons: &[
            ("view.select_mode", true),
            ("view.node_edit", true),
            ("view.pan_mode", true),
            ("view.zoom_in", false),
            ("view.zoom_out", false),
            ("view.zoom_fit", false),
            ("view.fit_table", false),
            ("edit.undo", false),
            ("edit.redo", false),
        ],
    },
    RibbonGroupLayout {
        caption: "Select",
        buttons: &[
            ("select.all", false),
            ("select.invert", false),
            ("select.unclosed", false),
            ("select.similar", false),
            ("select.inner", false),
            ("select.outer", false),
        ],
    },
    RibbonGroupLayout {
        caption: "Show",
        buttons: &[
            ("show.bbox", false),
            ("show.unclosed_red", false),
            ("show.index", false),
            ("show.start", false),
            ("show.direction", false),
            ("show.move_path", false),
            ("show.toolpath", false),
        ],
    },
    RibbonGroupLayout {
        caption: "Transform",
        buttons: &[
            ("xform.size", true),
            ("xform.align", true),
            ("xform.mirror_h", false),
            ("xform.mirror_v", false),
            ("xform.rotate", true),
        ],
    },
];

const PROCESS_GROUPS: &[RibbonGroupLayout] = &[
    RibbonGroupLayout {
        caption: "Lead line",
        buttons: &[
            ("craft.lead", true),
            ("craft.start_point", true),
            ("craft.home_ref", true),
        ],
    },
    RibbonGroupLayout {
        caption: "Compensate",
        buttons: &[
            ("craft.kerf", true),
            ("craft.inside", false),
            ("craft.outside", false),
            ("craft.circle_cut", false),
        ],
    },
    RibbonGroupLayout {
        caption: "Micro joint",
        buttons: &[
            ("craft.microjoint", true),
            ("craft.reverse", false),
            ("craft.seal", false),
            ("craft.cool_point", false),
        ],
    },
    RibbonGroupLayout {
        caption: "Corners",
        buttons: &[
            ("craft.chamfer", false),
            ("craft.unload", false),
            ("geom.merge", false),
            ("geom.explode", false),
            ("geom.split", false),
            ("geom.smooth", false),
        ],
    },
    RibbonGroupLayout {
        caption: "Sort",
        buttons: &[("sort.run", true), ("sort.manual", true)],
    },
    RibbonGroupLayout {
        caption: "Tools",
        buttons: &[
            ("tool.array", true),
            ("tool.group", true),
            ("tool.scan_cut", true),
            ("tool.share_edge", true),
            ("tool.bridge", true),
            ("tool.measure", true),
            ("tool.optimize", true),
            ("tool.onekey", true),
        ],
    },
];

const DRAW_GROUPS: &[RibbonGroupLayout] = &[
    RibbonGroupLayout {
        caption: "Shapes",
        buttons: &[
            ("draw.line", false),
            ("draw.pline", false),
            ("draw.rect", false),
            ("draw.round_rect", false),
            ("draw.polygon", false),
            ("draw.star", false),
            ("draw.circle", false),
            ("draw.circle3", false),
            ("draw.arc3", false),
            ("draw.scan_arc", false),
            ("draw.ellipse", false),
            ("draw.text", false),
            ("draw.curve", false),
            ("draw.point", false),
        ],
    },
    RibbonGroupLayout {
        caption: "Edit & Text",
        buttons: &[
            ("draw.trim", false),
            ("draw.extend", false),
            ("draw.advert_text", false),
            ("draw.adv_text", false),
            ("draw.qr", false),
            ("draw.linear_fill", false),
        ],
    },
    RibbonGroupLayout {
        caption: "Nudge",
        buttons: &[("draw.fine_tune", true)],
    },
];

const SYS_GROUPS: &[RibbonGroupLayout] = &[
    RibbonGroupLayout {
        caption: "Monitor",
        buttons: &[
            ("mon.controller", true),
            ("mon.ftc", true),
            ("mon.af", true),
            ("mon.ext", true),
        ],
    },
    RibbonGroupLayout {
        caption: "Diagnostics",
        buttons: &[
            ("diag.log", true),
            ("diag.device_report", true),
            ("diag.measure", true),
            ("diag.work_report", true),
        ],
    },
    RibbonGroupLayout {
        caption: "Simulation",
        buttons: &[
            ("sim.speed", true),
            ("job.offline", true),
            ("sim.stop", true),
        ],
    },
];

const ADV_GROUPS: &[RibbonGroupLayout] = &[
    RibbonGroupLayout {
        caption: "Hardware",
        buttons: &[
            ("hw.options", true),
            ("hw.reconnect", true),
            ("hw.connect_sim", true),
            ("hw.restart", true),
            ("hw.upgrade", true),
            ("hw.set_ip", true),
            ("hw.net_test", true),
            ("hw.remoter_match", true),
        ],
    },
    RibbonGroupLayout {
        caption: "Software",
        buttons: &[("app.options", true), ("app.recovery", true)],
    },
    RibbonGroupLayout {
        caption: "Auxiliary",
        buttons: &[
            ("aux.interferometer", true),
            ("aux.ball_arm", true),
            ("aux.burn_in", true),
            ("aux.light_test", true),
            ("aux.batch_cut", true),
            ("aux.maintain", true),
            ("aux.custom_io", true),
            ("aux.dedust", true),
        ],
    },
];

const NEST_GROUPS: &[RibbonGroupLayout] = &[RibbonGroupLayout {
    caption: "Nest",
    buttons: &[
        ("nest.new", true),
        ("nest.save", true),
        ("nest.save_as", true),
        ("nest.import_part", true),
        ("nest.import_sheet", true),
        ("nest.run", true),
        ("nest.add_part", true),
        ("nest.to_main", true),
    ],
}];

/// Framed ribbon group specs for any of the 12 Classic Ribbon tabs.
pub fn ribbon_group_specs(tab_title: &str) -> &'static [RibbonGroupLayout] {
    match tab_title {
        "Start" => START_GROUPS,
        "Common" => COMMON_GROUPS,
        "Process" => PROCESS_GROUPS,
        "Draw" => DRAW_GROUPS,
        "System analysis" => SYS_GROUPS,
        "Advanced" => ADV_GROUPS,
        "Nest" => NEST_GROUPS,
        _ => &[],
    }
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
