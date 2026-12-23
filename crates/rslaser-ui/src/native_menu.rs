//! Native macOS system menu bar (`NSMenu` / `NSApplication`) and cross-platform menu model.
//!
//! The platform-neutral [`MacMenuBarSpec`] model is compiled and unit-tested on all OSes.
//! On macOS (`#[cfg(target_os = "macos")]`), [`NativeMenuController`] builds and installs a
//! real AppKit `NSMenu` bar using `objc2 0.6.5` + `objc2-app-kit 0.3.2` (100% pure Rust, zero
//! C++ dependencies), syncs `NSApplication::setAppearance` to match [`AppTheme`], and forwards
//! menu activations over a `crossbeam_channel` drained once per frame.

use crate::commands_catalog::{self, MenuNode};
use crate::shell::{AppTheme, disabled_reason};
use rslaser_services::usermodes::UserMode;
use std::collections::BTreeSet;
use std::path::PathBuf;

/// User action emitted by the native macOS `NSMenu` bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NativeMenuEvent {
    Command(String),
    OpenRecent(PathBuf),
    ClearRecent,
}

/// Snapshot of shell state used to build and fingerprint-cache the native menu bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeMenuSyncState {
    pub user_mode: UserMode,
    pub theme: AppTheme,
    pub classic_ribbon: bool,
    pub undo_label: Option<String>,
    pub redo_label: Option<String>,
    pub recent_files: Vec<PathBuf>,
    pub checked_commands: BTreeSet<String>,
    pub panel_states: Vec<(String, String, bool)>,
}

impl Default for NativeMenuSyncState {
    fn default() -> Self {
        Self {
            user_mode: UserMode::Engineer,
            theme: AppTheme::Dark,
            classic_ribbon: false,
            undo_label: None,
            redo_label: None,
            recent_files: Vec::new(),
            checked_commands: BTreeSet::new(),
            panel_states: Vec::new(),
        }
    }
}

/// macOS `NSEventModifierFlags` representation for the testable menu model.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MacModifiers {
    pub command: bool,
    pub shift: bool,
    pub option: bool,
    pub control: bool,
}

/// macOS `NSMenuItem` key equivalent (`key` string + modifier mask).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacKeyEquivalent {
    pub key: String,
    pub modifiers: MacModifiers,
}

/// Special AppKit menu roles registered with `NSApplication`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MacMenuRole {
    #[default]
    None,
    Services,
    Windows,
    Help,
}

/// Standard macOS application-hide actions dispatched via the AppKit responder chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacSystemAction {
    Hide,
    HideOthers,
    ShowAll,
}

/// Single entry inside a [`MacTopLevelMenuSpec`] or nested submenu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacMenuItemSpec {
    Separator,
    Action {
        title: String,
        event: Option<NativeMenuEvent>,
        key_equivalent: Option<MacKeyEquivalent>,
        enabled: bool,
        checked: bool,
        system_action: Option<MacSystemAction>,
    },
    Submenu {
        title: String,
        role: MacMenuRole,
        items: Vec<MacMenuItemSpec>,
    },
}

/// Top-level menu specification for the macOS menu bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacTopLevelMenuSpec {
    pub id: String,
    pub title: String,
    pub hidden: bool,
    pub role: MacMenuRole,
    pub items: Vec<MacMenuItemSpec>,
}

/// Complete cross-platform specification of the native macOS menu bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacMenuBarSpec {
    pub app_menu: MacTopLevelMenuSpec,
    pub menus: Vec<MacTopLevelMenuSpec>,
}

/// Commands relocated into the `rslaser` application menu so they are never duplicated
/// in `File`, `Edit`, `Tools`, or `Help`.
fn is_relocated_to_app_menu(cmd_id: &str) -> bool {
    matches!(
        cmd_id,
        "app.about" | "app.options" | "app.settings" | "app.exit"
    )
}

/// Convert a catalog shortcut string (e.g. `"Ctrl+Shift+S"`, `"F1"`, `"Del"`, `"Ctrl+,"`)
/// into a macOS `NSMenuItem` key equivalent (`Ctrl` -> `Command`, `Alt` -> `Option`).
pub fn shortcut_to_mac_key(shortcut: &str) -> Option<MacKeyEquivalent> {
    let trimmed = shortcut.trim();
    if trimmed.is_empty() {
        return None;
    }

    let mut modifiers = MacModifiers::default();
    let mut key: Option<String> = None;

    for raw_part in trimmed.split('+') {
        let part = raw_part.trim();
        let lower = part.to_ascii_lowercase();
        match lower.as_str() {
            "ctrl" | "control" | "cmd" | "command" => modifiers.command = true,
            "shift" => modifiers.shift = true,
            "alt" | "option" => modifiers.option = true,
            "del" | "delete" | "backspace" => key = Some("\u{0008}".to_string()),
            "esc" | "escape" => key = Some("\u{001b}".to_string()),
            "enter" | "return" => key = Some("\r".to_string()),
            "space" => key = Some(" ".to_string()),
            "tab" => key = Some("\t".to_string()),
            "home" => key = Some("\u{f729}".to_string()),
            "end" => key = Some("\u{f72b}".to_string()),
            "pgup" | "pageup" => key = Some("\u{f72c}".to_string()),
            "pgdn" | "pagedown" => key = Some("\u{f72d}".to_string()),
            "f1" => key = Some("\u{f704}".to_string()),
            "f2" => key = Some("\u{f705}".to_string()),
            "f3" => key = Some("\u{f706}".to_string()),
            "f4" => key = Some("\u{f707}".to_string()),
            "f5" => key = Some("\u{f708}".to_string()),
            "f6" => key = Some("\u{f709}".to_string()),
            "f7" => key = Some("\u{f70a}".to_string()),
            "f8" => key = Some("\u{f70b}".to_string()),
            "f9" => key = Some("\u{f70c}".to_string()),
            "f10" => key = Some("\u{f70d}".to_string()),
            "f11" => key = Some("\u{f70e}".to_string()),
            "f12" => key = Some("\u{f70f}".to_string()),
            "," | "." | "=" | "-" => key = Some(part.to_string()),
            "" => {
                // Handle literal "+" encoded in strings like "Ctrl++".
                key = Some("+".to_string());
            }
            s if s.len() == 1 && s.as_bytes()[0].is_ascii_alphanumeric() => {
                key = Some(s.to_string());
            }
            _ => {}
        }
    }

    key.map(|k| MacKeyEquivalent { key: k, modifiers })
}

fn push_separator_dedup(out: &mut Vec<MacMenuItemSpec>) {
    if !out.is_empty() && !matches!(out.last(), Some(MacMenuItemSpec::Separator)) {
        out.push(MacMenuItemSpec::Separator);
    }
}

fn trim_trailing_separators(out: &mut Vec<MacMenuItemSpec>) {
    while matches!(out.last(), Some(MacMenuItemSpec::Separator)) {
        out.pop();
    }
}

fn build_app_menu(state: &NativeMenuSyncState) -> MacTopLevelMenuSpec {
    let about_enabled = commands_catalog::find_command("app.about")
        .is_none_or(|c| disabled_reason(state.user_mode, c.min_mode).is_none());
    let options_enabled = commands_catalog::find_command("app.options")
        .is_none_or(|c| disabled_reason(state.user_mode, c.min_mode).is_none());
    let exit_enabled = commands_catalog::find_command("app.exit")
        .is_none_or(|c| disabled_reason(state.user_mode, c.min_mode).is_none());

    let cmd = |c| MacModifiers {
        command: c,
        shift: false,
        option: false,
        control: false,
    };
    let opt_cmd = MacModifiers {
        command: true,
        shift: false,
        option: true,
        control: false,
    };

    MacTopLevelMenuSpec {
        id: "app".to_string(),
        title: "rslaser".to_string(),
        hidden: false,
        role: MacMenuRole::None,
        items: vec![
            MacMenuItemSpec::Action {
                title: "About rslaser".to_string(),
                event: Some(NativeMenuEvent::Command("app.about".to_string())),
                key_equivalent: None,
                enabled: about_enabled,
                checked: false,
                system_action: None,
            },
            MacMenuItemSpec::Separator,
            MacMenuItemSpec::Action {
                title: "Settings…".to_string(),
                event: Some(NativeMenuEvent::Command("app.options".to_string())),
                key_equivalent: Some(MacKeyEquivalent {
                    key: ",".to_string(),
                    modifiers: cmd(true),
                }),
                enabled: options_enabled,
                checked: false,
                system_action: None,
            },
            MacMenuItemSpec::Separator,
            MacMenuItemSpec::Submenu {
                title: "Services".to_string(),
                role: MacMenuRole::Services,
                items: Vec::new(),
            },
            MacMenuItemSpec::Separator,
            MacMenuItemSpec::Action {
                title: "Hide rslaser".to_string(),
                event: None,
                key_equivalent: Some(MacKeyEquivalent {
                    key: "h".to_string(),
                    modifiers: cmd(true),
                }),
                enabled: true,
                checked: false,
                system_action: Some(MacSystemAction::Hide),
            },
            MacMenuItemSpec::Action {
                title: "Hide Others".to_string(),
                event: None,
                key_equivalent: Some(MacKeyEquivalent {
                    key: "h".to_string(),
                    modifiers: opt_cmd,
                }),
                enabled: true,
                checked: false,
                system_action: Some(MacSystemAction::HideOthers),
            },
            MacMenuItemSpec::Action {
                title: "Show All".to_string(),
                event: None,
                key_equivalent: None,
                enabled: true,
                checked: false,
                system_action: Some(MacSystemAction::ShowAll),
            },
            MacMenuItemSpec::Separator,
            MacMenuItemSpec::Action {
                title: "Quit rslaser".to_string(),
                event: Some(NativeMenuEvent::Command("app.exit".to_string())),
                key_equivalent: Some(MacKeyEquivalent {
                    key: "q".to_string(),
                    modifiers: cmd(true),
                }),
                enabled: exit_enabled,
                checked: false,
                system_action: None,
            },
        ],
    }
}

fn is_command_checked(id: &str, state: &NativeMenuSyncState) -> bool {
    match id {
        "shell.theme_light" => state.theme == AppTheme::Light,
        "shell.theme_dark" => state.theme == AppTheme::Dark,
        "shell.theme_high_contrast" => state.theme == AppTheme::HighContrast,
        "shell.theme_system" => state.theme == AppTheme::System,
        "shell.classic_ribbon" => state.classic_ribbon || state.checked_commands.contains(id),
        _ => state.checked_commands.contains(id),
    }
}

fn build_command_item(id: &str, state: &NativeMenuSyncState) -> Option<MacMenuItemSpec> {
    if is_relocated_to_app_menu(id) {
        return None;
    }
    let cmd = commands_catalog::find_command(id)?;
    let title = if id == "edit.undo"
        && let Some(step) = state.undo_label.as_deref()
        && !step.is_empty()
    {
        format!("Undo {step}")
    } else if id == "edit.redo"
        && let Some(step) = state.redo_label.as_deref()
        && !step.is_empty()
    {
        format!("Redo {step}")
    } else {
        cmd.label.clone()
    };
    let enabled = disabled_reason(state.user_mode, cmd.min_mode).is_none();
    let checked = is_command_checked(id, state);
    let key_equivalent = shortcut_to_mac_key(&cmd.shortcut);

    Some(MacMenuItemSpec::Action {
        title,
        event: Some(NativeMenuEvent::Command(cmd.id.clone())),
        key_equivalent,
        enabled,
        checked,
        system_action: None,
    })
}

fn build_recent_submenu(state: &NativeMenuSyncState) -> Vec<MacMenuItemSpec> {
    if state.recent_files.is_empty() {
        return vec![MacMenuItemSpec::Action {
            title: "No Recent Files".to_string(),
            event: None,
            key_equivalent: None,
            enabled: false,
            checked: false,
            system_action: None,
        }];
    }

    let mut items = Vec::with_capacity(state.recent_files.len() + 2);
    for path in &state.recent_files {
        let title = path
            .file_name()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| path.display().to_string());
        items.push(MacMenuItemSpec::Action {
            title,
            event: Some(NativeMenuEvent::OpenRecent(path.clone())),
            key_equivalent: None,
            enabled: true,
            checked: false,
            system_action: None,
        });
    }
    items.push(MacMenuItemSpec::Separator);
    items.push(MacMenuItemSpec::Action {
        title: "Clear Menu".to_string(),
        event: Some(NativeMenuEvent::ClearRecent),
        key_equivalent: None,
        enabled: true,
        checked: false,
        system_action: None,
    });
    items
}

fn build_panels_submenu(state: &NativeMenuSyncState) -> Vec<MacMenuItemSpec> {
    if state.panel_states.is_empty() {
        return [
            ("partlist.show", "Part list"),
            ("props.show", "Properties"),
            ("diag.log", "Log"),
        ]
        .into_iter()
        .map(|(pid, label)| {
            let enabled = commands_catalog::find_command(pid)
                .is_none_or(|c| disabled_reason(state.user_mode, c.min_mode).is_none());
            MacMenuItemSpec::Action {
                title: label.to_string(),
                event: Some(NativeMenuEvent::Command(pid.to_string())),
                key_equivalent: None,
                enabled,
                checked: state.checked_commands.contains(pid),
                system_action: None,
            }
        })
        .collect();
    }

    state
        .panel_states
        .iter()
        .map(|(pid, label, visible)| {
            let enabled = commands_catalog::find_command(pid)
                .is_none_or(|c| disabled_reason(state.user_mode, c.min_mode).is_none());
            MacMenuItemSpec::Action {
                title: label.clone(),
                event: Some(NativeMenuEvent::Command(pid.clone())),
                key_equivalent: None,
                enabled,
                checked: *visible,
                system_action: None,
            }
        })
        .collect()
}

fn build_menu_items(nodes: &[MenuNode], state: &NativeMenuSyncState) -> Vec<MacMenuItemSpec> {
    let mut out = Vec::new();
    for node in nodes {
        match node {
            MenuNode::Separator => push_separator_dedup(&mut out),
            MenuNode::Command(id) => {
                if let Some(item) = build_command_item(id, state) {
                    out.push(item);
                }
            }
            MenuNode::Submenu {
                id,
                title,
                head,
                items,
            } => {
                if id == "recent" {
                    out.push(MacMenuItemSpec::Submenu {
                        title: title.clone(),
                        role: MacMenuRole::None,
                        items: build_recent_submenu(state),
                    });
                    continue;
                }
                if id == "docks" {
                    out.push(MacMenuItemSpec::Submenu {
                        title: title.clone(),
                        role: MacMenuRole::None,
                        items: build_panels_submenu(state),
                    });
                    continue;
                }

                let mut sub_items = Vec::new();
                if let Some(head_id) = head
                    && let Some(item) = build_command_item(head_id, state)
                {
                    sub_items.push(item);
                    let rest = build_menu_items(items, state);
                    if !rest.is_empty() {
                        sub_items.push(MacMenuItemSpec::Separator);
                        sub_items.extend(rest);
                    }
                } else {
                    sub_items.extend(build_menu_items(items, state));
                }
                trim_trailing_separators(&mut sub_items);
                if !sub_items.is_empty() {
                    out.push(MacMenuItemSpec::Submenu {
                        title: title.clone(),
                        role: MacMenuRole::None,
                        items: sub_items,
                    });
                }
            }
        }
    }
    trim_trailing_separators(&mut out);
    out
}

/// Build the complete platform-neutral macOS menu bar specification from `state`.
pub fn build_macos_menu_spec(state: &NativeMenuSyncState) -> MacMenuBarSpec {
    let app_menu = build_app_menu(state);
    let menus = commands_catalog::menu_layout()
        .iter()
        .map(|menu| {
            let has_allowed = commands_catalog::commands_for_menu(&menu.title)
                .iter()
                .any(|cmd| state.user_mode.allows(cmd.min_mode));
            let role = match menu.id.as_str() {
                "window" => MacMenuRole::Windows,
                "help" => MacMenuRole::Help,
                _ => MacMenuRole::None,
            };
            let items = build_menu_items(&menu.items, state);
            MacTopLevelMenuSpec {
                id: menu.id.clone(),
                title: menu.title.clone(),
                hidden: !has_allowed,
                role,
                items,
            }
        })
        .collect();
    MacMenuBarSpec { app_menu, menus }
}

// -------------------------------------------------------------------------
// macOS AppKit NSMenu backend (pure-Rust objc2 0.6.5 + objc2-app-kit 0.3.2)
// -------------------------------------------------------------------------

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use crossbeam_channel::{Receiver, Sender, unbounded};
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{AnyThread, DefinedClass, MainThreadMarker, define_class, msg_send, sel};
    use objc2_app_kit::{
        NSApp, NSAppearance, NSAppearanceNameAqua, NSAppearanceNameDarkAqua,
        NSControlStateValueOff, NSControlStateValueOn, NSEventModifierFlags, NSMenu, NSMenuItem,
    };
    use objc2_foundation::{NSObject, NSObjectProtocol, NSString};
    use parking_lot::Mutex;

    struct TargetIvars {
        events: Mutex<Vec<NativeMenuEvent>>,
        tx: Sender<NativeMenuEvent>,
    }

    define_class!(
        // SAFETY:
        // - `NSObject` has no subclassing requirements.
        // - `RslaserMenuTarget` does not implement `Drop`.
        #[unsafe(super(NSObject))]
        #[ivars = TargetIvars]
        struct RslaserMenuTarget;

        unsafe impl NSObjectProtocol for RslaserMenuTarget {}

        impl RslaserMenuTarget {
            #[unsafe(method(onMenuItem:))]
            fn on_menu_item(&self, sender: &NSMenuItem) {
                let tag = sender.tag();
                if tag <= 0 {
                    return;
                }
                let idx = (tag - 1) as usize;
                let event = self.ivars().events.lock().get(idx).cloned();
                if let Some(ev) = event {
                    let _ = self.ivars().tx.send(ev);
                }
            }
        }
    );

    impl RslaserMenuTarget {
        fn new(tx: Sender<NativeMenuEvent>) -> Retained<Self> {
            let this = Self::alloc().set_ivars(TargetIvars {
                events: Mutex::new(Vec::new()),
                tx,
            });
            unsafe { msg_send![super(this), init] }
        }
    }

    fn modifier_flags(mods: MacModifiers) -> NSEventModifierFlags {
        let mut flags = NSEventModifierFlags::empty();
        if mods.command {
            flags |= NSEventModifierFlags::Command;
        }
        if mods.shift {
            flags |= NSEventModifierFlags::Shift;
        }
        if mods.option {
            flags |= NSEventModifierFlags::Option;
        }
        if mods.control {
            flags |= NSEventModifierFlags::Control;
        }
        flags
    }

    struct BuiltMenus {
        menubar: Retained<NSMenu>,
        services: Option<Retained<NSMenu>>,
        windows: Option<Retained<NSMenu>>,
        help: Option<Retained<NSMenu>>,
    }

    pub struct NativeMenuController {
        mtm: MainThreadMarker,
        target: Retained<RslaserMenuTarget>,
        rx: Receiver<NativeMenuEvent>,
        last_state: Option<NativeMenuSyncState>,
        last_theme: Option<AppTheme>,
        installed_menu: Option<Retained<NSMenu>>,
    }

    impl NativeMenuController {
        pub fn install() -> Option<Self> {
            let mtm = MainThreadMarker::new()?;
            let (tx, rx) = unbounded();
            let target = RslaserMenuTarget::new(tx);
            let mut controller = Self {
                mtm,
                target,
                rx,
                last_state: None,
                last_theme: None,
                installed_menu: None,
            };
            controller.sync(&NativeMenuSyncState::default());
            Some(controller)
        }

        pub fn is_active(&self) -> bool {
            self.installed_menu.is_some()
        }

        pub fn drain_events(&self) -> Vec<NativeMenuEvent> {
            let mut out = Vec::new();
            while let Ok(ev) = self.rx.try_recv() {
                out.push(ev);
            }
            out
        }

        pub fn sync(&mut self, state: &NativeMenuSyncState) {
            if self.last_state.as_ref() == Some(state) {
                return;
            }
            let spec = build_macos_menu_spec(state);
            let mut tag_events: Vec<NativeMenuEvent> = Vec::new();
            let built = self.build_ns_menubar(&spec, &mut tag_events);
            *self.target.ivars().events.lock() = tag_events;

            let app = NSApp(self.mtm);
            app.setMainMenu(Some(&built.menubar));
            app.setServicesMenu(built.services.as_deref());
            app.setWindowsMenu(built.windows.as_deref());
            app.setHelpMenu(built.help.as_deref());

            if self.last_theme != Some(state.theme) {
                let appearance = match state.theme {
                    AppTheme::Light => {
                        NSAppearance::appearanceNamed(unsafe { NSAppearanceNameAqua })
                    }
                    AppTheme::Dark | AppTheme::HighContrast => {
                        NSAppearance::appearanceNamed(unsafe { NSAppearanceNameDarkAqua })
                    }
                    AppTheme::System => None,
                };
                app.setAppearance(appearance.as_deref());
                self.last_theme = Some(state.theme);
            }

            self.installed_menu = Some(built.menubar);
            self.last_state = Some(state.clone());
        }

        fn build_ns_menubar(
            &self,
            spec: &MacMenuBarSpec,
            tag_events: &mut Vec<NativeMenuEvent>,
        ) -> BuiltMenus {
            let mtm = self.mtm;
            let menubar = NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str("MainMenu"));
            menubar.setAutoenablesItems(false);

            let mut services_menu = None;
            let mut windows_menu = None;
            let mut help_menu = None;

            let all_menus = std::iter::once(&spec.app_menu).chain(spec.menus.iter());
            for top_spec in all_menus {
                let title_ns = NSString::from_str(&top_spec.title);
                let top_item = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        mtm.alloc(),
                        &title_ns,
                        None,
                        &NSString::from_str(""),
                    )
                };
                top_item.setHidden(top_spec.hidden);

                let submenu = NSMenu::initWithTitle(mtm.alloc(), &title_ns);
                submenu.setAutoenablesItems(false);
                self.populate_ns_menu(&submenu, &top_spec.items, tag_events, &mut services_menu);
                menubar.setSubmenu_forItem(Some(&submenu), &top_item);
                menubar.addItem(&top_item);

                match top_spec.role {
                    MacMenuRole::Services => services_menu = Some(submenu),
                    MacMenuRole::Windows => windows_menu = Some(submenu),
                    MacMenuRole::Help => help_menu = Some(submenu),
                    MacMenuRole::None => {}
                }
            }

            BuiltMenus {
                menubar,
                services: services_menu,
                windows: windows_menu,
                help: help_menu,
            }
        }

        fn populate_ns_menu(
            &self,
            menu: &NSMenu,
            items: &[MacMenuItemSpec],
            tag_events: &mut Vec<NativeMenuEvent>,
            services_out: &mut Option<Retained<NSMenu>>,
        ) {
            let mtm = self.mtm;
            let target_any: &AnyObject = self.target.as_ref();

            for item_spec in items {
                match item_spec {
                    MacMenuItemSpec::Separator => {
                        menu.addItem(&NSMenuItem::separatorItem(mtm));
                    }
                    MacMenuItemSpec::Action {
                        title,
                        event,
                        key_equivalent,
                        enabled,
                        checked,
                        system_action,
                    } => {
                        let title_ns = NSString::from_str(title);
                        let key_str = key_equivalent
                            .as_ref()
                            .map(|k| k.key.as_str())
                            .unwrap_or("");
                        let key_ns = NSString::from_str(key_str);

                        let (selector, use_custom_target) = match system_action {
                            Some(MacSystemAction::Hide) => (Some(sel!(hide:)), false),
                            Some(MacSystemAction::HideOthers) => {
                                (Some(sel!(hideOtherApplications:)), false)
                            }
                            Some(MacSystemAction::ShowAll) => {
                                (Some(sel!(unhideAllApplications:)), false)
                            }
                            None if event.is_some() => (Some(sel!(onMenuItem:)), true),
                            None => (None, false),
                        };

                        let ns_item = unsafe {
                            NSMenuItem::initWithTitle_action_keyEquivalent(
                                mtm.alloc(),
                                &title_ns,
                                selector,
                                &key_ns,
                            )
                        };
                        if let Some(ke) = key_equivalent {
                            ns_item.setKeyEquivalentModifierMask(modifier_flags(ke.modifiers));
                        }
                        if use_custom_target && let Some(ev) = event {
                            tag_events.push(ev.clone());
                            // 1-based tags guarantee untagged items (default tag 0) are ignored.
                            ns_item.setTag(tag_events.len() as isize);
                            unsafe {
                                ns_item.setTarget(Some(target_any));
                            }
                        }
                        ns_item.setEnabled(*enabled);
                        ns_item.setState(if *checked {
                            NSControlStateValueOn
                        } else {
                            NSControlStateValueOff
                        });
                        menu.addItem(&ns_item);
                    }
                    MacMenuItemSpec::Submenu { title, role, items } => {
                        let title_ns = NSString::from_str(title);
                        let sub_item = unsafe {
                            NSMenuItem::initWithTitle_action_keyEquivalent(
                                mtm.alloc(),
                                &title_ns,
                                None,
                                &NSString::from_str(""),
                            )
                        };
                        let submenu = NSMenu::initWithTitle(mtm.alloc(), &title_ns);
                        submenu.setAutoenablesItems(false);
                        self.populate_ns_menu(&submenu, items, tag_events, services_out);
                        menu.setSubmenu_forItem(Some(&submenu), &sub_item);
                        menu.addItem(&sub_item);
                        if *role == MacMenuRole::Services {
                            *services_out = Some(submenu);
                        }
                    }
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub use macos::NativeMenuController;

/// No-op cross-platform handle on Linux / Windows so callers stay free of `#[cfg]` branches.
#[cfg(not(target_os = "macos"))]
#[derive(Debug, Default)]
pub struct NativeMenuController;

#[cfg(not(target_os = "macos"))]
impl NativeMenuController {
    pub fn install() -> Option<Self> {
        None
    }

    pub fn sync(&mut self, _state: &NativeMenuSyncState) {}

    pub fn drain_events(&self) -> Vec<NativeMenuEvent> {
        Vec::new()
    }

    pub fn is_active(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find_action<'a>(items: &'a [MacMenuItemSpec], cmd_id: &str) -> Option<&'a MacMenuItemSpec> {
        for item in items {
            match item {
                MacMenuItemSpec::Action {
                    event: Some(NativeMenuEvent::Command(id)),
                    ..
                } if id == cmd_id => return Some(item),
                MacMenuItemSpec::Submenu { items: sub, .. } => {
                    if let Some(found) = find_action(sub, cmd_id) {
                        return Some(found);
                    }
                }
                _ => {}
            }
        }
        None
    }

    fn find_submenu<'a>(
        items: &'a [MacMenuItemSpec],
        title: &str,
    ) -> Option<&'a [MacMenuItemSpec]> {
        for item in items {
            if let MacMenuItemSpec::Submenu {
                title: t, items, ..
            } = item
                && t == title
            {
                return Some(items);
            }
        }
        None
    }

    #[test]
    fn app_menu_contains_standard_items_and_relocates_without_duplicates() {
        let state = NativeMenuSyncState::default();
        let spec = build_macos_menu_spec(&state);

        assert_eq!(spec.app_menu.title, "rslaser");
        assert!(!spec.app_menu.hidden);
        assert_eq!(spec.menus.len(), 10);

        // App menu has About, Settings (Cmd+,), Services, Hide (Cmd+H), Hide Others (Opt+Cmd+H),
        // Show All, and Quit (Cmd+Q).
        assert!(find_action(&spec.app_menu.items, "app.about").is_some());
        match find_action(&spec.app_menu.items, "app.options") {
            Some(MacMenuItemSpec::Action {
                title,
                key_equivalent: Some(ke),
                ..
            }) => {
                assert_eq!(title, "Settings…");
                assert_eq!(ke.key, ",");
                assert!(ke.modifiers.command && !ke.modifiers.option && !ke.modifiers.shift);
            }
            other => panic!("expected Settings… Cmd+, action, got {other:?}"),
        }
        match find_action(&spec.app_menu.items, "app.exit") {
            Some(MacMenuItemSpec::Action {
                key_equivalent: Some(ke),
                ..
            }) => {
                assert_eq!(ke.key, "q");
                assert!(ke.modifiers.command);
            }
            other => panic!("expected Quit Cmd+Q action, got {other:?}"),
        }
        assert!(find_submenu(&spec.app_menu.items, "Services").is_some());

        // Relocated commands must NOT appear anywhere in the 10 standard menus.
        for relocated in ["app.about", "app.options", "app.settings", "app.exit"] {
            for menu in &spec.menus {
                assert!(
                    find_action(&menu.items, relocated).is_none(),
                    "{relocated} must not be duplicated inside top-level menu '{}'",
                    menu.title
                );
            }
        }

        // Window and Help roles are registered.
        assert_eq!(
            spec.menus.iter().find(|m| m.id == "window").unwrap().role,
            MacMenuRole::Windows
        );
        assert_eq!(
            spec.menus.iter().find(|m| m.id == "help").unwrap().role,
            MacMenuRole::Help
        );
    }

    #[test]
    fn shortcuts_map_to_macos_command_option_shift_and_special_keys() {
        let state = NativeMenuSyncState::default();
        let spec = build_macos_menu_spec(&state);

        let file_menu = spec.menus.iter().find(|m| m.id == "file").unwrap();
        match find_action(&file_menu.items, "file.save") {
            Some(MacMenuItemSpec::Action {
                key_equivalent: Some(ke),
                ..
            }) => {
                assert_eq!(ke.key, "s");
                assert!(ke.modifiers.command && !ke.modifiers.shift && !ke.modifiers.option);
            }
            other => panic!("expected Cmd+S for file.save, got {other:?}"),
        }
        match find_action(&file_menu.items, "file.save_as") {
            Some(MacMenuItemSpec::Action {
                key_equivalent: Some(ke),
                ..
            }) => {
                assert_eq!(ke.key, "s");
                assert!(ke.modifiers.command && ke.modifiers.shift);
            }
            other => panic!("expected Cmd+Shift+S for file.save_as, got {other:?}"),
        }

        let edit_menu = spec.menus.iter().find(|m| m.id == "edit").unwrap();
        match find_action(&edit_menu.items, "edit.undo") {
            Some(MacMenuItemSpec::Action {
                key_equivalent: Some(ke),
                ..
            }) => {
                assert_eq!(ke.key, "z");
                assert!(ke.modifiers.command && !ke.modifiers.shift);
            }
            other => panic!("expected Cmd+Z for edit.undo, got {other:?}"),
        }

        let f5 = shortcut_to_mac_key("F5").expect("F5");
        assert_eq!(f5.key, "\u{f708}");
        let del = shortcut_to_mac_key("Del").expect("Del");
        assert_eq!(del.key, "\u{0008}");
        let esc = shortcut_to_mac_key("Esc").expect("Esc");
        assert_eq!(esc.key, "\u{001b}");
        let space = shortcut_to_mac_key("Space").expect("Space");
        assert_eq!(space.key, " ");
        let enter = shortcut_to_mac_key("Enter").expect("Enter");
        assert_eq!(enter.key, "\r");
        let opt = shortcut_to_mac_key("Alt+Shift+R").expect("Alt+Shift+R");
        assert!(opt.modifiers.option && opt.modifiers.shift && !opt.modifiers.command);
        assert_eq!(opt.key, "r");
    }

    #[test]
    fn operator_mode_hides_draw_and_process_menus() {
        let state = NativeMenuSyncState {
            user_mode: UserMode::Operator,
            ..Default::default()
        };
        let spec = build_macos_menu_spec(&state);
        assert!(spec.menus.iter().find(|m| m.id == "draw").unwrap().hidden);
        assert!(
            spec.menus
                .iter()
                .find(|m| m.id == "process")
                .unwrap()
                .hidden
        );
        assert!(!spec.menus.iter().find(|m| m.id == "file").unwrap().hidden);
        assert!(!spec.menus.iter().find(|m| m.id == "help").unwrap().hidden);
    }

    #[test]
    fn recent_files_undo_redo_checkmarks_and_panels_sync_accurately() {
        let p1 = PathBuf::from("/tmp/bracket.rsz");
        let p2 = PathBuf::from("/tmp/flange.rsz");
        let mut checked = BTreeSet::new();
        checked.insert("show.bbox".to_string());
        checked.insert("api.toggle".to_string());

        let state = NativeMenuSyncState {
            user_mode: UserMode::Engineer,
            theme: AppTheme::Light,
            classic_ribbon: true,
            undo_label: Some("Move 1 part".to_string()),
            redo_label: Some("Delete".to_string()),
            recent_files: vec![p1.clone(), p2.clone()],
            checked_commands: checked,
            panel_states: vec![
                ("partlist.show".to_string(), "Part list".to_string(), true),
                ("props.show".to_string(), "Properties".to_string(), false),
            ],
        };
        let spec = build_macos_menu_spec(&state);

        // Open Recent emits OpenRecent(path) + ClearRecent.
        let file_menu = spec.menus.iter().find(|m| m.id == "file").unwrap();
        let recent = find_submenu(&file_menu.items, "Open Recent").expect("Open Recent submenu");
        assert!(matches!(
            &recent[0],
            MacMenuItemSpec::Action {
                title,
                event: Some(NativeMenuEvent::OpenRecent(path)),
                enabled: true,
                ..
            } if title == "bracket.rsz" && path == &p1
        ));
        assert!(matches!(
            &recent[1],
            MacMenuItemSpec::Action {
                title,
                event: Some(NativeMenuEvent::OpenRecent(path)),
                enabled: true,
                ..
            } if title == "flange.rsz" && path == &p2
        ));
        assert!(matches!(
            recent.last(),
            Some(MacMenuItemSpec::Action {
                event: Some(NativeMenuEvent::ClearRecent),
                enabled: true,
                ..
            })
        ));

        // Dynamic Undo / Redo labels.
        let edit_menu = spec.menus.iter().find(|m| m.id == "edit").unwrap();
        assert!(matches!(
            find_action(&edit_menu.items, "edit.undo"),
            Some(MacMenuItemSpec::Action { title, .. }) if title == "Undo Move 1 part"
        ));
        assert!(matches!(
            find_action(&edit_menu.items, "edit.redo"),
            Some(MacMenuItemSpec::Action { title, .. }) if title == "Redo Delete"
        ));

        // Checkmarks for theme, classic ribbon, checked_commands, and panels.
        let view_menu = spec.menus.iter().find(|m| m.id == "view").unwrap();
        assert!(matches!(
            find_action(&view_menu.items, "shell.theme_light"),
            Some(MacMenuItemSpec::Action { checked: true, .. })
        ));
        assert!(matches!(
            find_action(&view_menu.items, "shell.theme_dark"),
            Some(MacMenuItemSpec::Action { checked: false, .. })
        ));
        assert!(matches!(
            find_action(&view_menu.items, "shell.classic_ribbon"),
            Some(MacMenuItemSpec::Action { checked: true, .. })
        ));
        assert!(matches!(
            find_action(&view_menu.items, "show.bbox"),
            Some(MacMenuItemSpec::Action { checked: true, .. })
        ));

        let tools_menu = spec.menus.iter().find(|m| m.id == "tools").unwrap();
        assert!(matches!(
            find_action(&tools_menu.items, "api.toggle"),
            Some(MacMenuItemSpec::Action { checked: true, .. })
        ));

        let window_menu = spec.menus.iter().find(|m| m.id == "window").unwrap();
        let panels = find_submenu(&window_menu.items, "Panels").expect("Panels submenu");
        assert!(matches!(
            find_action(panels, "partlist.show"),
            Some(MacMenuItemSpec::Action { checked: true, .. })
        ));
        assert!(matches!(
            find_action(panels, "props.show"),
            Some(MacMenuItemSpec::Action { checked: false, .. })
        ));
    }
}
