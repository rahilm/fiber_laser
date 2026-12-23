//! Application shell chrome: 10-menu bar, `TopBar`, left workspace rail, `Ctrl+K` fuzzy
//! `CommandPalette`, Classic 12-tab `Ribbon`, `DockPolicy` half-screen `683×875` folding,
//! 4 themes (`Light`/`Dark`/`HighContrast`/`System`) + Okabe-Ito, and live 11-lang + RTL
//! support keeping machine XYZ readouts strictly LTR (`U+200E`).

use crate::commands_catalog::{self, RibbonTabSpec};
use crate::workspaces::WorkspaceId;
use egui::{
    Align, Color32, CornerRadius, Key, Layout, Margin, RichText, Role, Stroke, Vec2, WidgetInfo,
    vec2,
};
use rslaser_i18n::LANGUAGES;
use rslaser_services::usermodes::UserMode;
use serde::{Deserialize, Serialize};

pub const MENU_NAMES: [&str; 10] = [
    "File", "Edit", "Draw", "Arrange", "CAM", "Nest", "Machine", "View", "Tools", "Help",
];

pub const CANVAS_MIN: f32 = 260.0;
pub const CANVAS_COMFORT: f32 = 480.0;
pub const CANVAS_FOLD: f32 = 400.0;
const WORKSPACE_RAIL_WIDTH: f32 = 68.0;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppTheme {
    Light,
    #[default]
    Dark,
    HighContrast,
    System,
}

impl AppTheme {
    pub const ALL: [Self; 4] = [Self::Light, Self::Dark, Self::HighContrast, Self::System];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Light => "Light",
            Self::Dark => "Dark",
            Self::HighContrast => "High contrast",
            Self::System => "System",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DockFoldState {
    pub side_folded: bool,
    pub bottom_folded: bool,
    pub toolbar_overflow_menu: bool,
}

/// Responsive dock sizing policy matching `rebuild/rslaser/ui/shell/dock_policy.py`.
#[derive(Debug, Clone)]
pub struct DockPolicy {
    pub left_width_px: f32,
    pub right_width_px: f32,
    pub bottom_height_px: f32,
    pub user_arranged: bool,
    pub fold_state: DockFoldState,
}

impl Default for DockPolicy {
    fn default() -> Self {
        Self {
            left_width_px: 260.0,
            right_width_px: 300.0,
            bottom_height_px: 180.0,
            user_arranged: false,
            fold_state: DockFoldState {
                side_folded: false,
                bottom_folded: false,
                toolbar_overflow_menu: false,
            },
        }
    }
}

impl DockPolicy {
    pub fn evaluate(&mut self, viewport_w: f32, viewport_h: f32) -> DockFoldState {
        let remaining =
            viewport_w - self.left_width_px - self.right_width_px - WORKSPACE_RAIL_WIDTH;
        let side_folded = !self.user_arranged && remaining < CANVAS_FOLD;
        let bottom_folded = !self.user_arranged && (viewport_h < 680.0 || side_folded);
        let toolbar_overflow_menu = side_folded || viewport_w < 960.0;
        let state = DockFoldState {
            side_folded,
            bottom_folded,
            toolbar_overflow_menu,
        };
        self.fold_state = state;
        state
    }
}

pub fn is_half_screen_folded(viewport_w: f32, viewport_h: f32) -> bool {
    let mut policy = DockPolicy::default();
    policy.evaluate(viewport_w, viewport_h).side_folded
}

pub fn okabe_ito_palette() -> [egui::Color32; 8] {
    [
        egui::Color32::from_rgb(0x00, 0x00, 0x00),
        egui::Color32::from_rgb(0xE6, 0x9F, 0x00),
        egui::Color32::from_rgb(0x56, 0xB4, 0xE9),
        egui::Color32::from_rgb(0x00, 0x9E, 0x73),
        egui::Color32::from_rgb(0xF0, 0xE4, 0x42),
        egui::Color32::from_rgb(0x00, 0x72, 0xB2),
        egui::Color32::from_rgb(0xD5, 0x5E, 0x00),
        egui::Color32::from_rgb(0xCC, 0x79, 0xA7),
    ]
}

/// Apply one of the 4 WCAG-verified themes matching `rebuild/rslaser/ui/shell/theme.py`.
pub fn apply_theme(ctx: &egui::Context, theme: AppTheme) {
    let effective = match theme {
        AppTheme::System => match ctx.theme() {
            egui::Theme::Light => AppTheme::Light,
            egui::Theme::Dark => AppTheme::Dark,
        },
        other => other,
    };

    let mut visuals = match effective {
        AppTheme::Light => {
            let mut v = egui::Visuals::light();
            v.panel_fill = Color32::from_rgb(0xF3, 0xF4, 0xF6);
            v.window_fill = Color32::from_rgb(0xFF, 0xFF, 0xFF);
            v.extreme_bg_color = Color32::from_rgb(0xFF, 0xFF, 0xFF);
            v.faint_bg_color = Color32::from_rgb(0xF6, 0xF7, 0xF9);
            v.override_text_color = Some(Color32::from_rgb(0x1D, 0x21, 0x27));
            v.selection.bg_fill = Color32::from_rgb(0x1B, 0x5F, 0xC1);
            v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
            v.widgets.noninteractive.bg_stroke =
                Stroke::new(1.0, Color32::from_rgb(0x7D, 0x85, 0x90));
            v.widgets.inactive.bg_fill = Color32::from_rgb(0xE8, 0xEA, 0xEE);
            v.widgets.inactive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(0x7D, 0x85, 0x90));
            v.widgets.hovered.bg_stroke = Stroke::new(1.5, Color32::from_rgb(0x1B, 0x5F, 0xC1));
            v.hyperlink_color = Color32::from_rgb(0x1B, 0x5F, 0xC1);
            v
        }
        AppTheme::Dark | AppTheme::System => {
            let mut v = egui::Visuals::dark();
            v.panel_fill = Color32::from_rgb(0x1F, 0x22, 0x26);
            v.window_fill = Color32::from_rgb(0x16, 0x18, 0x1B);
            v.extreme_bg_color = Color32::from_rgb(0x12, 0x14, 0x17);
            v.faint_bg_color = Color32::from_rgb(0x1C, 0x1F, 0x23);
            v.override_text_color = Some(Color32::from_rgb(0xE6, 0xE8, 0xEB));
            v.selection.bg_fill = Color32::from_rgb(0x4D, 0x8F, 0xF0);
            v.selection.stroke = Stroke::new(1.0, Color32::from_rgb(0x0B, 0x0D, 0x10));
            v.widgets.noninteractive.bg_stroke =
                Stroke::new(1.0, Color32::from_rgb(0x3D, 0x43, 0x4B));
            v.widgets.inactive.bg_fill = Color32::from_rgb(0x2B, 0x2F, 0x35);
            v.widgets.inactive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(0x74, 0x7C, 0x87));
            v.widgets.hovered.bg_stroke = Stroke::new(1.5, Color32::from_rgb(0x7F, 0xB0, 0xFF));
            v.hyperlink_color = Color32::from_rgb(0x7F, 0xB0, 0xFF);
            v
        }
        AppTheme::HighContrast => {
            // "Safety glasses": pure black, crisp white >= 3:1 borders, amber accent, cyan focus
            let mut v = egui::Visuals::dark();
            v.panel_fill = Color32::BLACK;
            v.window_fill = Color32::BLACK;
            v.extreme_bg_color = Color32::BLACK;
            v.faint_bg_color = Color32::from_rgb(0x0A, 0x0A, 0x0A);
            v.override_text_color = Some(Color32::WHITE);
            v.selection.bg_fill = Color32::from_rgb(0xFF, 0xD4, 0x00);
            v.selection.stroke = Stroke::new(2.0, Color32::BLACK);
            v.widgets.noninteractive.bg_stroke = Stroke::new(1.5, Color32::WHITE);
            v.widgets.inactive.bg_fill = Color32::BLACK;
            v.widgets.inactive.bg_stroke = Stroke::new(1.5, Color32::WHITE);
            v.widgets.inactive.fg_stroke = Stroke::new(1.5, Color32::WHITE);
            v.widgets.hovered.bg_fill = Color32::from_rgb(0x1E, 0x1E, 0x1E);
            v.widgets.hovered.bg_stroke = Stroke::new(2.0, Color32::from_rgb(0x00, 0xE5, 0xFF));
            v.widgets.active.bg_fill = Color32::from_rgb(0xFF, 0xD4, 0x00);
            v.widgets.active.fg_stroke = Stroke::new(2.0, Color32::BLACK);
            v.hyperlink_color = Color32::from_rgb(0x00, 0xE5, 0xFF);
            v
        }
    };
    visuals.window_corner_radius = CornerRadius::same(6);
    ctx.set_visuals(visuals);
}

/// Format machine XYZ coordinate readout wrapped in LTR isolate (`U+200E` + `U+2066..U+2069`)
/// so negative coordinates never visually reorder under RTL UI (e.g. Arabic).
pub fn format_machine_coord_ltr(axis: &str, mm: f64, rtl: bool) -> String {
    let base = format!("{axis}: {mm:+.1} mm");
    if rtl {
        format!("\u{200E}\u{2066}{base}\u{2069}\u{200E}")
    } else {
        base
    }
}

/// Returns a human-readable reason if `required` mode prevents `active` from running a command.
pub fn disabled_reason(active: UserMode, required: UserMode) -> Option<String> {
    if active.allows(required) {
        None
    } else {
        Some(format!(
            "Requires {} mode (active: {})",
            required.as_str(),
            active.as_str()
        ))
    }
}

#[derive(Debug, Clone, Default)]
pub struct CommandPalette {
    pub open: bool,
    pub query: String,
    pub selected_index: usize,
}

impl CommandPalette {
    pub fn show(&mut self, ctx: &egui::Context, mode: UserMode) -> Option<String> {
        if !self.open {
            return None;
        }

        let mut triggered = None;
        let mut close_now = false;

        let q = self.query.trim().to_ascii_lowercase();
        let matches: Vec<_> = commands_catalog::all_commands()
            .iter()
            .filter(|cmd| {
                q.is_empty()
                    || cmd.id.to_ascii_lowercase().contains(&q)
                    || cmd.label.to_ascii_lowercase().contains(&q)
                    || cmd.owner.to_ascii_lowercase().contains(&q)
                    || cmd.placement.workspace.to_ascii_lowercase().contains(&q)
            })
            .take(40)
            .collect();

        if self.selected_index >= matches.len() && !matches.is_empty() {
            self.selected_index = matches.len() - 1;
        }

        if ctx.input(|i| i.key_pressed(Key::ArrowDown)) && !matches.is_empty() {
            self.selected_index = (self.selected_index + 1).min(matches.len() - 1);
        }
        if ctx.input(|i| i.key_pressed(Key::ArrowUp)) && self.selected_index > 0 {
            self.selected_index -= 1;
        }
        if ctx.input(|i| i.key_pressed(Key::Enter)) {
            if let Some(cmd) = matches.get(self.selected_index) {
                if mode.allows(cmd.min_mode) {
                    triggered = Some(cmd.id.clone());
                    close_now = true;
                }
            }
        }

        egui::Window::new("Command Palette (Ctrl+K)")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_TOP, vec2(0.0, 96.0))
            .fixed_size(vec2(540.0, 380.0))
            .show(ctx, |ui| {
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut self.query)
                        .hint_text("Search 350 commands by label, ID, or workspace…")
                        .desired_width(f32::INFINITY),
                );
                if edit.changed() {
                    self.selected_index = 0;
                }
                edit.request_focus();

                ui.separator();
                egui::ScrollArea::vertical()
                    .max_height(290.0)
                    .show(ui, |ui| {
                        for (idx, cmd) in matches.iter().enumerate() {
                            let reason = disabled_reason(mode, cmd.min_mode);
                            let allowed = reason.is_none();
                            let selected = idx == self.selected_index;
                            let row_text = if cmd.shortcut.is_empty() {
                                format!("{}  [{}]", cmd.label, cmd.id)
                            } else {
                                format!("{}  [{}]  ({})", cmd.label, cmd.id, cmd.shortcut)
                            };
                            let resp = ui
                                .add_enabled(allowed, egui::Button::selectable(selected, row_text));
                            if let Some(r) = reason {
                                resp.on_disabled_hover_text(r);
                            } else if resp.clicked() {
                                triggered = Some(cmd.id.clone());
                                close_now = true;
                            }
                        }
                        if matches.is_empty() {
                            ui.label(RichText::new("No matching commands").weak());
                        }
                    });

                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("{} / 350 commands matched", matches.len()))
                            .small()
                            .weak(),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Close").clicked() {
                            close_now = true;
                        }
                    });
                });
            });

        if close_now {
            self.open = false;
        }
        triggered
    }
}

#[derive(Debug, Clone, Default)]
pub struct MenuBar {
    pub menus: Vec<String>,
}

impl MenuBar {
    pub fn show(&mut self, ui: &mut egui::Ui, mode: UserMode) -> Option<String> {
        let mut clicked_cmd = None;
        egui::containers::menu::MenuBar::new().ui(ui, |ui| {
            for menu_name in MENU_NAMES {
                ui.menu_button(menu_name, |ui| {
                    egui::ScrollArea::vertical()
                        .max_height(420.0)
                        .show(ui, |ui| {
                            let items = commands_catalog::commands_for_menu(menu_name);
                            if items.is_empty() {
                                ui.label(RichText::new("No commands").weak());
                            }
                            for cmd in items {
                                let reason = disabled_reason(mode, cmd.min_mode);
                                let text = if cmd.shortcut.is_empty() {
                                    cmd.label.clone()
                                } else {
                                    format!("{}  {}", cmd.label, cmd.shortcut)
                                };
                                let btn = egui::Button::new(text);
                                let resp = ui.add_enabled(reason.is_none(), btn);
                                if let Some(r) = reason {
                                    resp.on_disabled_hover_text(r);
                                } else if resp.clicked() {
                                    clicked_cmd = Some(cmd.id.clone());
                                    ui.close();
                                }
                            }
                        });
                });
            }
        });
        clicked_cmd
    }
}

#[derive(Debug, Clone, Default)]
pub struct TopBar {
    pub title: String,
    pub use_classic_ribbon: bool,
    pub dirty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TopBarAction {
    OpenPalette,
    SwitchUserMode(UserMode),
    SwitchTheme(AppTheme),
    SwitchLanguage(String),
    ToggleRtl,
    ToggleClassicRibbon,
    Command(String),
}

impl TopBar {
    pub fn show(&mut self, ui: &mut egui::Ui, mode: UserMode) -> Option<String> {
        match self.show_full(ui, mode, AppTheme::Dark, "en", false, self.dirty) {
            Some(TopBarAction::Command(id)) => Some(id),
            _ => None,
        }
    }

    pub fn show_full(
        &mut self,
        ui: &mut egui::Ui,
        mode: UserMode,
        theme: AppTheme,
        language: &str,
        rtl: bool,
        dirty: bool,
    ) -> Option<TopBarAction> {
        self.dirty = dirty;
        let mut action = None;
        ui.horizontal_wrapped(|ui| {
            let title_text = if dirty {
                format!("* {}", self.title)
            } else {
                self.title.clone()
            };
            ui.label(RichText::new(title_text).strong().size(14.0));
            ui.separator();

            let search_btn = ui
                .button("Commands (Ctrl+K)")
                .on_hover_text("Open fuzzy command palette across all 350 commands");
            search_btn
                .widget_info(|| WidgetInfo::labeled(Role::Button, true, "Open command palette"));
            if search_btn.clicked() {
                action = Some(TopBarAction::OpenPalette);
            }

            if ui
                .selectable_label(self.use_classic_ribbon, "Classic Ribbon")
                .clicked()
            {
                self.use_classic_ribbon = !self.use_classic_ribbon;
                action = Some(TopBarAction::ToggleClassicRibbon);
            }

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                // RTL quick toggle
                if ui
                    .selectable_label(rtl, "RTL")
                    .on_hover_text("Toggle right-to-left layout")
                    .clicked()
                {
                    action = Some(TopBarAction::ToggleRtl);
                }

                // 11-language switcher
                let lang_label = LANGUAGES
                    .iter()
                    .find(|l| l.code == language)
                    .map(|l| l.name)
                    .unwrap_or(language);
                let lang_resp = egui::ComboBox::from_id_salt("topbar_lang_combo")
                    .selected_text(lang_label)
                    .width(96.0)
                    .show_ui(ui, |ui| {
                        for lang in LANGUAGES {
                            if ui
                                .selectable_label(lang.code == language, lang.name)
                                .clicked()
                            {
                                action = Some(TopBarAction::SwitchLanguage(lang.code.to_string()));
                            }
                        }
                    });
                lang_resp
                    .response
                    .widget_info(|| WidgetInfo::labeled(Role::ComboBox, true, "Language selector"));

                // 4-theme switcher
                let theme_resp = egui::ComboBox::from_id_salt("topbar_theme_combo")
                    .selected_text(theme.label())
                    .width(102.0)
                    .show_ui(ui, |ui| {
                        for t in AppTheme::ALL {
                            if ui.selectable_label(t == theme, t.label()).clicked() {
                                action = Some(TopBarAction::SwitchTheme(t));
                            }
                        }
                    });
                theme_resp
                    .response
                    .widget_info(|| WidgetInfo::labeled(Role::ComboBox, true, "Theme selector"));

                // UserMode switcher (Operator / Engineer / Service)
                let mode_resp = egui::ComboBox::from_id_salt("topbar_mode_combo")
                    .selected_text(format!("Mode: {}", mode.as_str()))
                    .width(114.0)
                    .show_ui(ui, |ui| {
                        for candidate in [UserMode::Operator, UserMode::Engineer, UserMode::Service]
                        {
                            if ui
                                .selectable_label(candidate == mode, candidate.as_str())
                                .clicked()
                            {
                                action = Some(TopBarAction::SwitchUserMode(candidate));
                            }
                        }
                    });
                mode_resp.response.widget_info(|| {
                    WidgetInfo::labeled(Role::ComboBox, true, "User mode selector")
                });
            });
        });
        action
    }
}

#[derive(Debug, Clone, Default)]
pub struct WorkspaceRail {
    pub active: WorkspaceId,
}

impl WorkspaceRail {
    pub fn show(&mut self, ui: &mut egui::Ui, mode: UserMode) -> Option<WorkspaceId> {
        let mut chosen = None;
        let compact_labels = ui.available_height() < 520.0;
        ui.vertical_centered(|ui| {
            ui.spacing_mut().item_spacing = vec2(0.0, 6.0);
            for (idx, ws) in WorkspaceId::ALL.iter().enumerate() {
                let allowed = mode.allows(ws.min_mode());
                let active = self.active == *ws;
                let glyph = match ws {
                    WorkspaceId::Design => "DES",
                    WorkspaceId::Process => "PRC",
                    WorkspaceId::Nest => "NST",
                    WorkspaceId::Run => "RUN",
                    WorkspaceId::Report => "RPT",
                    WorkspaceId::Machine => "MCH",
                };
                let label = if compact_labels {
                    if allowed {
                        glyph.to_string()
                    } else {
                        "LOCK".to_string()
                    }
                } else if allowed {
                    format!("{glyph}\n{}", ws.title())
                } else {
                    format!("LOCK\n{}", ws.title())
                };
                let btn = egui::Button::new(RichText::new(label).size(11.0))
                    .selected(active)
                    .min_size(Vec2::new(56.0, if compact_labels { 40.0 } else { 48.0 }));
                let resp = ui.add_enabled(allowed, btn);
                let title = format!("{} workspace (Ctrl+{})", ws.title(), idx + 1);
                resp.widget_info(move || WidgetInfo::labeled(Role::Button, allowed, title.clone()));
                if !allowed {
                    resp.on_disabled_hover_text(format!(
                        "{} requires {} mode",
                        ws.title(),
                        ws.min_mode().as_str()
                    ));
                } else if resp
                    .on_hover_text(format!("{} (Ctrl+{})", ws.title(), idx + 1))
                    .clicked()
                {
                    self.active = *ws;
                    chosen = Some(*ws);
                }
            }
        });
        chosen
    }
}

#[derive(Debug, Clone, Default)]
pub struct ClassicRibbon {
    pub visible: bool,
    pub active_tab: usize,
    pub tabs: Vec<RibbonTabSpec>,
}

impl ClassicRibbon {
    pub fn ensure_loaded(&mut self) {
        if self.tabs.is_empty() {
            self.tabs = commands_catalog::ribbon_tabs();
        }
    }

    pub fn show(&mut self, ui: &mut egui::Ui, mode: UserMode) -> Option<String> {
        if !self.visible {
            return None;
        }
        self.ensure_loaded();
        if self.tabs.is_empty() {
            return None;
        }
        if self.active_tab >= self.tabs.len() {
            self.active_tab = 0;
        }

        let mut clicked = None;
        egui::Frame::new()
            .fill(ui.visuals().faint_bg_color)
            .stroke(Stroke::new(
                1.0,
                ui.visuals().widgets.noninteractive.bg_stroke.color,
            ))
            .inner_margin(Margin::symmetric(8, 4))
            .show(ui, |ui| {
                // Tab header strip (12 tabs)
                ui.horizontal_wrapped(|ui| {
                    for (idx, tab) in self.tabs.iter().enumerate() {
                        if ui
                            .selectable_label(idx == self.active_tab, &tab.title)
                            .clicked()
                        {
                            self.active_tab = idx;
                        }
                    }
                });
                ui.separator();
                // Buttons of the active ribbon tab
                if let Some(tab) = self.tabs.get(self.active_tab) {
                    ui.horizontal_wrapped(|ui| {
                        for btn in &tab.buttons {
                            let cmd_meta = commands_catalog::find_command(&btn.cmd);
                            let reason = cmd_meta.and_then(|c| disabled_reason(mode, c.min_mode));
                            let label = if btn.text.is_empty() {
                                cmd_meta
                                    .map(|c| c.label.as_str())
                                    .unwrap_or(btn.cmd.as_str())
                            } else {
                                btn.text.as_str()
                            };
                            let resp = ui.add_enabled(reason.is_none(), egui::Button::new(label));
                            if let Some(r) = reason {
                                resp.on_disabled_hover_text(r);
                            } else if resp.clicked() {
                                clicked = Some(btn.cmd.clone());
                            }
                        }
                    });
                }
            });

        clicked
    }
}

#[derive(Debug, Clone)]
pub struct ShellState {
    pub theme: AppTheme,
    pub language: String,
    pub rtl_override: bool,
    pub user_mode: UserMode,
    pub dock_policy: DockPolicy,
    pub menu_bar: MenuBar,
    pub top_bar: TopBar,
    pub rail: WorkspaceRail,
    pub ribbon: ClassicRibbon,
    pub palette: CommandPalette,
}

impl Default for ShellState {
    fn default() -> Self {
        Self {
            theme: AppTheme::Dark,
            language: "en".to_string(),
            rtl_override: false,
            user_mode: UserMode::Engineer,
            dock_policy: DockPolicy::default(),
            menu_bar: MenuBar {
                menus: MENU_NAMES.iter().map(|s| (*s).to_string()).collect(),
            },
            top_bar: TopBar {
                title: "rslaser".to_string(),
                use_classic_ribbon: false,
                dirty: false,
            },
            rail: WorkspaceRail::default(),
            ribbon: ClassicRibbon {
                visible: false,
                active_tab: 0,
                tabs: commands_catalog::ribbon_tabs(),
            },
            palette: CommandPalette::default(),
        }
    }
}
