//! Dialogs and guided wizards: 13-page `SettingsDialog` (all 1,219 settings),
//! 6 hardware `WizardDialog`s (with red `Abort -> safe_halt` & simulator dry-run rig),
//! `BitmapDialog`, `ImportReviewDialog`, `PluginManagerDialog`, and offline
//! Markdown `HelpBrowser` with full-text search.

use crate::commands_catalog::{self, SETTINGS_PAGES};
use crate::safety_chrome::STOP_RED_FILL;
use crate::widgets::{CurvePlot, OutlineView};
use egui::{Align, Color32, Layout, RichText, Role, WidgetInfo, vec2};
use mlaser_services::usermodes::UserMode;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WizardKind {
    Commissioning,
    EdgeSeek,
    FollowerCal,
    FocusHome,
    LaserTest,
    SettingsImport,
}

impl WizardKind {
    pub const ALL: [Self; 6] = [
        Self::Commissioning,
        Self::EdgeSeek,
        Self::FollowerCal,
        Self::FocusHome,
        Self::LaserTest,
        Self::SettingsImport,
    ];

    pub const fn title(self) -> &'static str {
        match self {
            Self::Commissioning => "Commissioning checklist",
            Self::EdgeSeek => "Edge seek",
            Self::FollowerCal => "Follower calibration",
            Self::FocusHome => "Focus homing",
            Self::LaserTest => "Laser test",
            Self::SettingsImport => "Settings import",
        }
    }

    pub fn steps(self) -> &'static [&'static str] {
        match self {
            Self::Commissioning => &[
                "1. Safety & E-stop verification",
                "2. Axis direction & limits check",
                "3. Home switch verification",
                "4. Sign-off summary",
            ],
            Self::EdgeSeek => &[
                "1. Parameters & start point",
                "2. Probe sheet edges",
                "3. Inspect sheet angle & origin",
                "4. Apply offset",
            ],
            Self::FollowerCal => &[
                "1. Nozzle & capacitance check",
                "2. Sweep height curve",
                "3. Review curve quality",
                "4. Save calibration",
            ],
            Self::FocusHome => &[
                "1. Auto-focus head type",
                "2. Reference sweep",
                "3. Zero offset confirmation",
            ],
            Self::LaserTest => &[
                "1. Safety glasses & beam path",
                "2. Pulse power & duration",
                "3. Execute test pulse",
                "4. Record result",
            ],
            Self::SettingsImport => &[
                "1. Select vendor XML/INI directory",
                "2. Review mapped parameters",
                "3. Apply imported settings",
            ],
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SettingsDialog {
    pub open: bool,
    pub active_page: usize,
    pub search: String,
}

impl SettingsDialog {
    pub fn show(&mut self, ctx: &egui::Context, mode: UserMode) -> Option<bool> {
        if !self.open {
            return None;
        }
        let mut closed_with_apply = None;
        let schema = commands_catalog::config_schema();
        let q = self.search.trim().to_ascii_lowercase();

        egui::Window::new("Settings / Preferences (1,219 settings)")
            .collapsible(false)
            .resizable(true)
            .default_size(vec2(760.0, 500.0))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.search)
                            .hint_text("Search all 1,219 settings by key, label, or section…")
                            .desired_width((ui.available_width() - 180.0).max(160.0)),
                    );
                    if mode == UserMode::Operator {
                        ui.label(
                            RichText::new("Operator: read-only except General/Units/Display")
                                .small()
                                .color(Color32::from_rgb(0xE6, 0x9F, 0x00)),
                        );
                    }
                });
                ui.separator();

                let wide = ui.available_width() >= 520.0;
                if !wide {
                    let page_combo = egui::ComboBox::from_id_salt("settings_page_dropdown")
                        .selected_text(
                            SETTINGS_PAGES[self.active_page.min(SETTINGS_PAGES.len() - 1)],
                        )
                        .show_ui(ui, |ui| {
                            for (i, page) in SETTINGS_PAGES.iter().enumerate() {
                                if ui.selectable_label(self.active_page == i, *page).clicked() {
                                    self.active_page = i;
                                }
                            }
                        });
                    page_combo
                        .response
                        .widget_info(|| WidgetInfo::labeled(Role::ComboBox, true, "Settings page"));
                }

                ui.horizontal_top(|ui| {
                    if wide {
                        ui.vertical(|ui| {
                            ui.set_width(172.0);
                            for (i, page) in SETTINGS_PAGES.iter().enumerate() {
                                if ui.selectable_label(self.active_page == i, *page).clicked() {
                                    self.active_page = i;
                                }
                            }
                        });
                        ui.separator();
                    }

                    ui.vertical(|ui| {
                        let page_name =
                            SETTINGS_PAGES[self.active_page.min(SETTINGS_PAGES.len() - 1)];
                        ui.heading(page_name);
                        let editable = mode != UserMode::Operator || self.active_page <= 2;

                        let entries: Vec<_> = schema
                            .iter()
                            .filter(|e| {
                                if !q.is_empty() {
                                    e.key.to_ascii_lowercase().contains(&q)
                                        || e.label.to_ascii_lowercase().contains(&q)
                                        || e.section.to_ascii_lowercase().contains(&q)
                                } else {
                                    commands_catalog::settings_page_index(&e.section, &e.home)
                                        == self.active_page
                                }
                            })
                            .take(120)
                            .collect();

                        ui.label(
                            RichText::new(format!(
                                "Showing {} entries (page total from {} schema settings)",
                                entries.len(),
                                schema.len()
                            ))
                            .small()
                            .weak(),
                        );

                        egui::ScrollArea::vertical()
                            .max_height(320.0)
                            .show(ui, |ui| {
                                egui::Grid::new("settings_schema_grid")
                                    .num_columns(4)
                                    .striped(true)
                                    .spacing(vec2(10.0, 4.0))
                                    .show(ui, |ui| {
                                        for entry in entries {
                                            ui.label(RichText::new(&entry.key).monospace().small());
                                            ui.label(&entry.label);
                                            let val_str = entry.default.to_string();
                                            ui.add_enabled(
                                                editable,
                                                egui::Label::new(
                                                    RichText::new(val_str).monospace(),
                                                ),
                                            );
                                            ui.label(RichText::new(&entry.unit).small().weak());
                                            ui.end_row();
                                        }
                                    });
                            });
                    });
                });

                ui.separator();
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("OK").clicked() {
                        closed_with_apply = Some(true);
                        self.open = false;
                    }
                    if ui.button("Apply").clicked() {
                        closed_with_apply = Some(true);
                    }
                    if ui.button("Cancel").clicked() {
                        closed_with_apply = Some(false);
                        self.open = false;
                    }
                });
            });

        closed_with_apply
    }
}

#[derive(Debug, Clone)]
pub struct WizardDialog {
    pub kind: WizardKind,
    pub step_index: usize,
    pub open: bool,
}

impl WizardDialog {
    /// Returns `true` if the user clicked the red **Abort** button (MUST trigger `safe_halt`).
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        simulator_mode: bool,
        curve_plot: &CurvePlot,
        outline_view: &mut OutlineView,
    ) -> bool {
        if !self.open {
            return false;
        }
        let mut abort_clicked = false;
        let steps = self.kind.steps();
        if self.step_index >= steps.len() {
            self.step_index = steps.len().saturating_sub(1);
        }

        egui::Window::new(format!("Wizard — {}", self.kind.title()))
            .collapsible(false)
            .resizable(true)
            .default_size(vec2(560.0, 420.0))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(steps[self.step_index]).strong());
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let rig = if simulator_mode {
                            "Simulator dry-run rig"
                        } else {
                            "Live hardware"
                        };
                        ui.label(RichText::new(rig).small().weak());
                    });
                });
                ui.add(
                    egui::ProgressBar::new(
                        (self.step_index + 1) as f32 / steps.len().max(1) as f32,
                    )
                    .show_percentage(),
                );
                ui.separator();

                match self.kind {
                    WizardKind::FollowerCal => {
                        curve_plot.show(ui);
                    }
                    WizardKind::EdgeSeek => {
                        outline_view.show(ui);
                        ui.label("Probe points recorded across X/Y sheet edges.");
                    }
                    WizardKind::Commissioning => {
                        ui.label("Verify E-stop circuit, axis polarity, soft limits, and homing sensors.");
                    }
                    WizardKind::FocusHome => {
                        ui.label("Sweeping capacitive/auto-focus sensor reference position.");
                    }
                    WizardKind::LaserTest => {
                        ui.label("Ensure laser safety glasses are worn and enclosure interlocks are closed.");
                    }
                    WizardKind::SettingsImport => {
                        ui.label("Maps vendor HardPara.xml / SoftPara.xml / Lang/*.txt files into typed config.");
                    }
                }

                ui.add_space(12.0);
                ui.separator();
                ui.horizontal(|ui| {
                    let abort_btn = egui::Button::new(
                        RichText::new("Abort").strong().color(Color32::WHITE),
                    )
                    .fill(STOP_RED_FILL)
                    .min_size(vec2(88.0, 34.0));
                    let resp = ui.add(abort_btn);
                    resp.widget_info(|| {
                        WidgetInfo::labeled(Role::Button, true, "Abort wizard and safe halt")
                    });
                    if resp.clicked() {
                        abort_clicked = true;
                        self.open = false;
                    }

                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let is_last = self.step_index + 1 >= steps.len();
                        if ui
                            .button(if is_last { "Finish" } else { "Next →" })
                            .clicked()
                        {
                            if is_last {
                                self.open = false;
                            } else {
                                self.step_index += 1;
                            }
                        }
                        if ui
                            .add_enabled(self.step_index > 0, egui::Button::new("← Back"))
                            .clicked()
                        {
                            self.step_index -= 1;
                        }
                    });
                });
            });

        abort_clicked
    }
}

#[derive(Debug, Clone)]
pub struct BitmapDialog {
    pub open: bool,
    pub dither_mode: String,
    pub dpi: f64,
}

impl Default for BitmapDialog {
    fn default() -> Self {
        Self {
            open: false,
            dither_mode: "Floyd-Steinberg".to_string(),
            dpi: 300.0,
        }
    }
}

impl BitmapDialog {
    pub fn show(&mut self, ctx: &egui::Context) {
        if !self.open {
            return;
        }
        egui::Window::new("Bitmap Engraving Settings")
            .collapsible(false)
            .default_size(vec2(380.0, 240.0))
            .show(ctx, |ui| {
                egui::ComboBox::from_label("Dither mode")
                    .selected_text(&self.dither_mode)
                    .show_ui(ui, |ui| {
                        for m in [
                            "Threshold",
                            "Floyd-Steinberg",
                            "Jarvis-Judice-Ninke",
                            "Atkinson",
                            "Halftone",
                        ] {
                            ui.selectable_value(&mut self.dither_mode, m.to_string(), m);
                        }
                    });
                ui.add(
                    egui::DragValue::new(&mut self.dpi)
                        .range(72.0..=1200.0)
                        .suffix(" DPI"),
                );
                ui.separator();
                if ui.button("Close").clicked() {
                    self.open = false;
                }
            });
    }
}

#[derive(Debug, Clone, Default)]
pub struct ImportReviewDialog {
    pub open: bool,
    pub findings_count: usize,
}

impl ImportReviewDialog {
    pub fn show(&mut self, ctx: &egui::Context) {
        if !self.open {
            return;
        }
        egui::Window::new("DXF Import Repair Review")
            .collapsible(false)
            .default_size(vec2(460.0, 280.0))
            .show(ctx, |ui| {
                ui.label(format!("{} geometry findings detected.", self.findings_count));
                ui.label("Auto-repair options: close micro-gaps, remove duplicate segments, convert splines.");
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("Accept & Import").clicked() {
                        self.open = false;
                    }
                    if ui.button("Cancel").clicked() {
                        self.open = false;
                    }
                });
            });
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginManagerAction {
    OpenOnshape,
    OpenGamepad,
}

#[derive(Debug, Clone, Default)]
pub struct PluginManagerDialog {
    pub open: bool,
    pub installed_ids: Vec<String>,
}

impl PluginManagerDialog {
    pub fn show(&mut self, ctx: &egui::Context) -> Option<PluginManagerAction> {
        self.show_with_status(ctx, "Disconnected", "No controller")
    }

    pub fn show_with_status(
        &mut self,
        ctx: &egui::Context,
        onshape_status: &str,
        gamepad_status: &str,
    ) -> Option<PluginManagerAction> {
        if !self.open {
            return None;
        }
        let mut action = None;
        egui::Window::new("Plugin Manager (Native & Wasmtime 52.0 Sandbox)")
            .collapsible(false)
            .default_size(vec2(540.0, 360.0))
            .show(ctx, |ui| {
                ui.strong("Built-in native plugins:");
                egui::Grid::new("native_plugins_grid")
                    .num_columns(3)
                    .striped(true)
                    .spacing(vec2(12.0, 6.0))
                    .show(ui, |ui| {
                        ui.label(RichText::new("mlaser-plugin-onshape").monospace());
                        ui.label(RichText::new(onshape_status).small().weak());
                        if ui.button("Open Onshape…").clicked() {
                            action = Some(PluginManagerAction::OpenOnshape);
                            self.open = false;
                        }
                        ui.end_row();

                        ui.label(RichText::new("mlaser-plugin-gamepad").monospace());
                        ui.label(RichText::new(gamepad_status).small().weak());
                        if ui.button("Configure MPG Pendant…").clicked() {
                            action = Some(PluginManagerAction::OpenGamepad);
                            self.open = false;
                        }
                        ui.end_row();
                    });

                ui.add_space(8.0);
                ui.separator();
                ui.strong("Wasmtime 52.0 sandboxed plugins:");
                if self.installed_ids.is_empty() {
                    for id in [
                        "ext_automation",
                        "ext_diag",
                        "ext_notify",
                        "ext_process",
                        "orders",
                    ] {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(id).monospace());
                            ui.label(RichText::new("sandboxed").small().weak());
                        });
                    }
                } else {
                    for id in &self.installed_ids {
                        ui.label(RichText::new(id).monospace());
                    }
                }
                ui.separator();
                if ui.button("Close").clicked() {
                    self.open = false;
                }
            });
        action
    }
}

#[derive(Debug, Clone)]
pub struct HelpBrowser {
    pub open: bool,
    pub active_topic: String,
    pub markdown_source: String,
}

impl Default for HelpBrowser {
    fn default() -> Self {
        Self {
            open: false,
            active_topic: "Safety".to_string(),
            markdown_source: HELP_TOPICS[0].1.to_string(),
        }
    }
}

const HELP_TOPICS: [(&str, &str); 5] = [
    (
        "Safety",
        "# Safety & Emergency Stop\n- Press Esc or F12 anywhere (even inside open dialogs) for immediate safe_halt.\n- Press Space while cutting for one-way Hold (never resumes).\n- Hold-to-fire requires 0.5 s continuous hold while ARMED.\n- Jog dead-man releases immediately on pointer up, touch cancel, or focus loss.",
    ),
    (
        "Workspaces",
        "# Workspaces\n- Ctrl+1 Design: CAD/CAM canvas, 13 draw tools, 7 craft picks.\n- Ctrl+2 Process: 164-parameter GP.* recipe editor & costing.\n- Ctrl+3 Nest: Sheet nesting, orders, Onshape import & plugin tabs.\n- Ctrl+4 Run: Exclusive touch-first cutting cockpit.\n- Ctrl+5 Report: KPI tiles, 30-day chart, CSV & A4 PDF export.\n- Ctrl+6 Machine: Connection, JogPad, 6 wizards, monitors, hardware settings.",
    ),
    (
        "Shortcuts",
        "# Keyboard Shortcuts\n- Ctrl+K: Fuzzy Command Palette (350 commands)\n- Ctrl+1..6: Switch workspace\n- F5: Start / Frame guard (F6), Shift+F6 Dry run\n- Esc / F12: Emergency safe_halt\n- Space: One-way Hold during active job",
    ),
    (
        "Units",
        "# Units & Expressions\nInternal state stays in canonical metric (mm, mm/s, bar).\nAccepts fractions (1/8\"), feet/inches (2'6\"), comma decimals (3,2 mm), and aliases.",
    ),
    (
        "Wizards",
        "# Guided Hardware Wizards\n- Commissioning checklist\n- Edge seek\n- Follower calibration\n- Focus homing\n- Laser test\n- Settings import",
    ),
];

impl HelpBrowser {
    pub fn show(&mut self, ctx: &egui::Context) {
        if !self.open {
            return;
        }
        let search_id = egui::Id::unique("help_browser_search_query");
        let mut query = ctx.data_mut(|d| d.get_temp::<String>(search_id).unwrap_or_default());

        egui::Window::new("Offline Help Browser")
            .collapsible(false)
            .resizable(true)
            .default_size(vec2(640.0, 440.0))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Search:");
                    ui.add(
                        egui::TextEdit::singleline(&mut query)
                            .hint_text("Full-text search across offline help topics…")
                            .desired_width((ui.available_width() - 80.0).max(160.0)),
                    );
                });
                ui.separator();

                let q = query.trim().to_ascii_lowercase();
                let visible_topics: Vec<_> = HELP_TOPICS
                    .iter()
                    .filter(|(title, body)| {
                        q.is_empty()
                            || title.to_ascii_lowercase().contains(&q)
                            || body.to_ascii_lowercase().contains(&q)
                    })
                    .copied()
                    .collect();

                ui.horizontal_top(|ui| {
                    ui.vertical(|ui| {
                        ui.set_width(148.0);
                        for (title, body) in &visible_topics {
                            if ui
                                .selectable_label(self.active_topic == *title, *title)
                                .clicked()
                            {
                                self.active_topic = (*title).to_string();
                                self.markdown_source = (*body).to_string();
                            }
                        }
                        if visible_topics.is_empty() {
                            ui.label(RichText::new("No matching topics").small().weak());
                        }
                    });
                    ui.separator();
                    ui.vertical(|ui| {
                        egui::ScrollArea::vertical()
                            .max_height(310.0)
                            .show(ui, |ui| {
                                for line in self.markdown_source.lines() {
                                    if let Some(h) = line.strip_prefix("# ") {
                                        ui.heading(h);
                                    } else if !q.is_empty()
                                        && line.to_ascii_lowercase().contains(&q)
                                    {
                                        ui.label(
                                            RichText::new(line)
                                                .strong()
                                                .color(Color32::from_rgb(0xFF, 0xD4, 0x00)),
                                        );
                                    } else {
                                        ui.label(line);
                                    }
                                }
                            });
                    });
                });
                ui.separator();
                if ui.button("Close").clicked() {
                    self.open = false;
                }
            });

        ctx.data_mut(|d| d.insert_temp(search_id, query));
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveModal {
    None,
    Settings,
    Wizard(WizardKind),
    Bitmap,
    ImportReview,
    PluginManager,
    Help,
    OnshapeLogin,
    OnshapeBrowser,
    GamepadPendant,
}

#[derive(Debug, Clone)]
pub struct DialogState {
    pub active_modal: ActiveModal,
    pub settings: SettingsDialog,
    pub wizards: Vec<WizardDialog>,
    pub bitmap: BitmapDialog,
    pub import_review: ImportReviewDialog,
    pub plugins: PluginManagerDialog,
    pub help: HelpBrowser,
}

impl Default for DialogState {
    fn default() -> Self {
        Self {
            active_modal: ActiveModal::None,
            settings: SettingsDialog::default(),
            wizards: WizardKind::ALL
                .iter()
                .map(|&kind| WizardDialog {
                    kind,
                    step_index: 0,
                    open: false,
                })
                .collect(),
            bitmap: BitmapDialog::default(),
            import_review: ImportReviewDialog::default(),
            plugins: PluginManagerDialog::default(),
            help: HelpBrowser::default(),
        }
    }
}
