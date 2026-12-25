//! Application shell chrome: 10-menu hierarchical bar (exact Python `menu_spec.py`
//! taxonomy), `TopBar`, role-hiding SVG `WorkspaceRail`, adaptive contextual
//! `WorkspaceToolbar` (`fit_toolbar`), `Ctrl+K` fuzzy `CommandPalette` with starred recents,
//! Classic 12-tab `Ribbon` with `File` corner menu / framed groups / 3-row grids / split
//! dropdowns, bottom `StatusBar`, `DockPolicy` half-screen `683×875` folding, 19+ semantic
//! `ThemeTokens` across 4 themes (`Light`/`Dark`/`HighContrast`/`System`) + Okabe-Ito, and
//! live 11-lang + RTL support keeping machine XYZ readouts strictly LTR (`U+200E`).

use crate::commands_catalog::{self, MenuNode, RibbonButtonSpec, RibbonTabSpec};
use crate::icons;
use crate::workspaces::WorkspaceId;
use egui::{
    Align, Color32, CornerRadius, FontId, Key, Layout, Margin, Rect, RichText, Role, Stroke, Ui,
    WidgetInfo, pos2, vec2,
};
use rslaser_canvas::colors::{COLORBLIND_DARK_HEX, Rgba};
use rslaser_i18n::LANGUAGES;
use rslaser_machine::SafetyState;
use rslaser_services::units::Units;
use rslaser_services::usermodes::UserMode;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::PathBuf;

/// Exact Python `rslaser/ui/shell/menu_spec.py` 10-menu taxonomy.
pub const MENU_NAMES: [&str; 10] = [
    "File",
    "Edit",
    "View",
    "Draw",
    "Process",
    "Workspace",
    "Machine",
    "Tools",
    "Window",
    "Help",
];

/// Spacing grid (logical px) matching Python `rslaser/ui/style.py`.
pub const SP0: f32 = 0.0;
pub const SP1: f32 = 4.0;
pub const SP2: f32 = 8.0;
pub const SP3: f32 = 16.0;
pub const SP4: f32 = 24.0;
pub const SP5: f32 = 32.0;

/// Icon sizes (logical px) matching Python `rslaser/ui/style.py`.
pub const ICON_S: f32 = 16.0;
pub const ICON_M: f32 = 20.0;
pub const ICON_L: f32 = 28.0;

/// Minimum control target heights (logical px) matching Python `rslaser/ui/style.py`.
pub const TARGET: f32 = 32.0;
pub const TARGET_TOUCH: f32 = 44.0;
pub const TARGET_RUN: f32 = 56.0;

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

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::HighContrast => "high_contrast",
            Self::System => "system",
        }
    }
}

/// Complete semantic UI token set matching Python `rslaser/ui/shell/theme.py` `THEMES`
/// (19+ core roles plus chrome/focus/control borders).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeTokens {
    pub danger: Color32,
    pub on_danger: Color32,
    pub danger_fill: Color32,
    pub warning: Color32,
    pub warning_fill: Color32,
    pub on_warning: Color32,
    pub info: Color32,
    pub info_fill: Color32,
    pub on_info: Color32,
    pub success: Color32,
    pub success_fill: Color32,
    pub on_success: Color32,
    pub window: Color32,
    pub base: Color32,
    pub alt_base: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub button: Color32,
    pub button_text: Color32,
    pub border: Color32,
    pub control_border: Color32,
    pub accent: Color32,
    pub accent_text: Color32,
    pub tooltip: Color32,
    pub tooltip_text: Color32,
    pub disabled: Color32,
    pub rail: Color32,
    pub rail_checked: Color32,
    pub topbar: Color32,
    pub focus: Color32,
    pub link: Color32,
    pub placeholder: Color32,
}

fn c_hex(hex: &str) -> Color32 {
    Rgba::from_hex(hex).to_color32()
}

impl ThemeTokens {
    /// Resolve concrete tokens for `Light`, `Dark`, or `HighContrast` (`System` resolves
    /// to `Dark` when no `egui::Context` is supplied).
    pub fn for_theme(theme: AppTheme) -> Self {
        match theme {
            AppTheme::Light => Self {
                danger: c_hex("#c62828"),
                on_danger: c_hex("#ffffff"),
                danger_fill: c_hex("#c62828"),
                warning: c_hex("#9a4a06"),
                warning_fill: c_hex("#fff4e5"),
                on_warning: c_hex("#7a3a04"),
                info: c_hex("#1b5fc1"),
                info_fill: c_hex("#e8f0fc"),
                on_info: c_hex("#123f80"),
                success: c_hex("#2f7d32"),
                success_fill: c_hex("#e8f5e9"),
                on_success: c_hex("#1e5420"),
                window: c_hex("#f3f4f6"),
                base: c_hex("#ffffff"),
                alt_base: c_hex("#f6f7f9"),
                text: c_hex("#1d2127"),
                muted: c_hex("#59616d"),
                button: c_hex("#e8eaee"),
                button_text: c_hex("#1d2127"),
                border: c_hex("#c4c9d1"),
                control_border: c_hex("#7d8590"),
                accent: c_hex("#1b5fc1"),
                accent_text: c_hex("#ffffff"),
                tooltip: c_hex("#ffffe8"),
                tooltip_text: c_hex("#1d2127"),
                disabled: c_hex("#737a85"),
                rail: c_hex("#e4e7ec"),
                rail_checked: c_hex("#ffffff"),
                topbar: c_hex("#ffffff"),
                focus: c_hex("#1b5fc1"),
                link: c_hex("#1b5fc1"),
                placeholder: c_hex("#6b7280"),
            },
            AppTheme::Dark | AppTheme::System => Self {
                danger: c_hex("#ef5350"),
                on_danger: c_hex("#ffffff"),
                danger_fill: c_hex("#c62828"),
                warning: c_hex("#f59e0b"),
                warning_fill: c_hex("#3a2a10"),
                on_warning: c_hex("#ffd089"),
                info: c_hex("#7fb0ff"),
                info_fill: c_hex("#16243a"),
                on_info: c_hex("#cfe0ff"),
                success: c_hex("#66bb6a"),
                success_fill: c_hex("#163a1a"),
                on_success: c_hex("#c8e6c9"),
                window: c_hex("#1f2226"),
                base: c_hex("#16181b"),
                alt_base: c_hex("#1c1f23"),
                text: c_hex("#e6e8eb"),
                muted: c_hex("#a3aab4"),
                button: c_hex("#2b2f35"),
                button_text: c_hex("#e6e8eb"),
                border: c_hex("#3d434b"),
                control_border: c_hex("#747c87"),
                accent: c_hex("#4d8ff0"),
                accent_text: c_hex("#0b0d10"),
                tooltip: c_hex("#2b2f35"),
                tooltip_text: c_hex("#e6e8eb"),
                disabled: c_hex("#7f8690"),
                rail: c_hex("#181a1d"),
                rail_checked: c_hex("#2f343b"),
                topbar: c_hex("#181a1d"),
                focus: c_hex("#7fb0ff"),
                link: c_hex("#7fb0ff"),
                placeholder: c_hex("#8b929c"),
            },
            AppTheme::HighContrast => Self {
                danger: c_hex("#ff5252"),
                on_danger: c_hex("#ffffff"),
                danger_fill: c_hex("#c62828"),
                warning: c_hex("#ffd400"),
                warning_fill: c_hex("#000000"),
                on_warning: c_hex("#ffd400"),
                info: c_hex("#00e5ff"),
                info_fill: c_hex("#000000"),
                on_info: c_hex("#00e5ff"),
                success: c_hex("#69f0ae"),
                success_fill: c_hex("#000000"),
                on_success: c_hex("#69f0ae"),
                window: Color32::BLACK,
                base: Color32::BLACK,
                alt_base: c_hex("#0a0a0a"),
                text: Color32::WHITE,
                muted: Color32::WHITE,
                button: Color32::BLACK,
                button_text: Color32::WHITE,
                border: Color32::WHITE,
                control_border: Color32::WHITE,
                accent: c_hex("#ffd400"),
                accent_text: Color32::BLACK,
                tooltip: Color32::BLACK,
                tooltip_text: Color32::WHITE,
                disabled: c_hex("#b0b0b0"),
                rail: Color32::BLACK,
                rail_checked: c_hex("#ffd400"),
                topbar: Color32::BLACK,
                focus: c_hex("#00e5ff"),
                link: c_hex("#00e5ff"),
                placeholder: c_hex("#d0d0d0"),
            },
        }
    }

    pub fn role_color(self, role: &str) -> Color32 {
        match role {
            "danger" => self.danger,
            "on_danger" => self.on_danger,
            "danger_fill" => self.danger_fill,
            "warning" => self.warning,
            "warning_fill" => self.warning_fill,
            "on_warning" => self.on_warning,
            "info" => self.info,
            "info_fill" => self.info_fill,
            "on_info" => self.on_info,
            "success" => self.success,
            "success_fill" => self.success_fill,
            "on_success" => self.on_success,
            "muted" => self.muted,
            "text" => self.text,
            "window" => self.window,
            "base" => self.base,
            "border" => self.border,
            "accent" => self.accent,
            "accent_text" => self.accent_text,
            _ => self.text,
        }
    }
}

/// Resolve `AppTheme::System` honoring `RSLASER_HIGH_CONTRAST` env override (`1`/`true`/`yes`/`on`).
pub fn effective_theme(ctx: &egui::Context, theme: AppTheme) -> AppTheme {
    match theme {
        AppTheme::System => {
            if let Ok(raw) = std::env::var("RSLASER_HIGH_CONTRAST") {
                let norm = raw.trim().to_ascii_lowercase();
                if matches!(norm.as_str(), "1" | "true" | "yes" | "on") {
                    return AppTheme::HighContrast;
                }
                if matches!(norm.as_str(), "0" | "false" | "no" | "off") {
                    return match ctx.theme() {
                        egui::Theme::Light => AppTheme::Light,
                        egui::Theme::Dark => AppTheme::Dark,
                    };
                }
            }
            match ctx.theme() {
                egui::Theme::Light => AppTheme::Light,
                egui::Theme::Dark => AppTheme::Dark,
            }
        }
        other => other,
    }
}

/// Infer the active `AppTheme` directly from `ctx.global_style().visuals` so theme-aware
/// widgets (`StateBanner`, `RunBar`, `StatusBar`, `ClassicRibbon`) follow live switches
/// with zero extra plumbing.
pub fn current_theme_from_ctx(ctx: &egui::Context) -> AppTheme {
    ctx.data(|d| d.get_temp::<AppTheme>(egui::Id::unique("rslaser_active_theme")))
        .unwrap_or_else(|| {
            let v = ctx.global_style().visuals.clone();
            if v.window_fill == Color32::BLACK && v.panel_fill == Color32::BLACK {
                AppTheme::HighContrast
            } else if v.dark_mode {
                AppTheme::Dark
            } else {
                AppTheme::Light
            }
        })
}

/// Verbatim port of Python `rslaser/ui/shell/theme.py` `STATE_TOKENS`: returns `(fill, text)`
/// meeting WCAG AA (`>= 5.4:1`, mostly AAA `>= 7:1`) across `Light`, `Dark`, and `HighContrast`.
pub fn state_tokens(theme: AppTheme, kind: &str) -> (Color32, Color32) {
    match theme {
        AppTheme::Light => match kind {
            "READY" | "DISARMED" | "DRY-RUN" | "HOLD" | "NOT-HOMED" => {
                (c_hex("#e3e7ed"), c_hex("#1d2127"))
            }
            "SIMULATOR" => (c_hex("#5b3cc4"), Color32::WHITE),
            "OFFLINE" => (c_hex("#c9ced6"), c_hex("#1d2127")),
            "RUNNING" => (c_hex("#3d4450"), Color32::WHITE),
            "ARMED" => (c_hex("#f5b400"), c_hex("#1d2127")),
            "ALARM" | "E-STOP" => (c_hex("#c62828"), Color32::WHITE),
            "FAULT" => (c_hex("#7f0000"), Color32::WHITE),
            _ => (c_hex("#c9ced6"), c_hex("#1d2127")),
        },
        AppTheme::Dark | AppTheme::System => match kind {
            "READY" | "DISARMED" | "DRY-RUN" | "HOLD" | "NOT-HOMED" => {
                (c_hex("#353a42"), c_hex("#e6e8eb"))
            }
            "SIMULATOR" => (c_hex("#b9a8ff"), Color32::BLACK),
            "OFFLINE" => (c_hex("#2a2e34"), c_hex("#c4c9d1")),
            "RUNNING" => (c_hex("#4b5568"), Color32::WHITE),
            "ARMED" => (c_hex("#ffb300"), Color32::BLACK),
            "ALARM" | "E-STOP" => (c_hex("#c62828"), Color32::WHITE),
            "FAULT" => (c_hex("#8e0000"), Color32::WHITE),
            _ => (c_hex("#2a2e34"), c_hex("#c4c9d1")),
        },
        AppTheme::HighContrast => match kind {
            "READY" | "DISARMED" | "DRY-RUN" | "HOLD" | "NOT-HOMED" => {
                (Color32::BLACK, Color32::WHITE)
            }
            "SIMULATOR" => (c_hex("#d0c4ff"), Color32::BLACK),
            "OFFLINE" => (Color32::BLACK, c_hex("#d0d0d0")),
            "RUNNING" => (Color32::WHITE, Color32::BLACK),
            "ARMED" => (c_hex("#ffd400"), Color32::BLACK),
            "ALARM" | "E-STOP" => (c_hex("#d50000"), Color32::WHITE),
            "FAULT" => (c_hex("#7f0000"), Color32::WHITE),
            _ => (Color32::BLACK, c_hex("#d0d0d0")),
        },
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

/// Dark-safe Okabe-Ito 8-color palette matching `rslaser_canvas::colors::COLORBLIND_DARK_HEX`
/// (bluish green, sky blue, reddish purple, yellow, blue, orange, vermillion, grey) — every
/// entry meets >= 3.69:1 WCAG contrast on `#16181b` and >= 3.90:1 on `#0f1216`.
pub fn okabe_ito_palette() -> [egui::Color32; 8] {
    [
        c_hex(COLORBLIND_DARK_HEX[0]), // #009966 bluish green
        c_hex(COLORBLIND_DARK_HEX[1]), // #55bbee sky blue
        c_hex(COLORBLIND_DARK_HEX[2]), // #cc77aa reddish purple
        c_hex(COLORBLIND_DARK_HEX[3]), // #eedd33 yellow
        c_hex(COLORBLIND_DARK_HEX[4]), // #0077bb blue
        c_hex(COLORBLIND_DARK_HEX[7]), // #dd9922 orange
        c_hex(COLORBLIND_DARK_HEX[8]), // #bb5500 vermillion
        c_hex(COLORBLIND_DARK_HEX[9]), // #bbbbaa grey
    ]
}

/// Apply one of the 4 WCAG-verified themes matching `rslaser/ui/shell/theme.py`.
pub fn apply_theme(ctx: &egui::Context, theme: AppTheme) {
    let effective = effective_theme(ctx, theme);
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique("rslaser_active_theme"), effective));
    let tokens = ThemeTokens::for_theme(effective);

    let mut visuals = match effective {
        AppTheme::Light => {
            let mut v = egui::Visuals::light();
            v.panel_fill = tokens.window;
            v.window_fill = tokens.window;
            v.extreme_bg_color = tokens.base;
            v.faint_bg_color = tokens.alt_base;
            v.override_text_color = None;
            v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, tokens.text);
            v.widgets.inactive.fg_stroke = Stroke::new(1.0, tokens.text);
            v.widgets.hovered.fg_stroke = Stroke::new(1.0, tokens.text);
            v.widgets.active.fg_stroke = Stroke::new(1.0, tokens.text);
            v.selection.bg_fill = tokens.accent;
            v.selection.stroke = Stroke::new(1.0, tokens.accent_text);
            v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, tokens.control_border);
            v.widgets.inactive.bg_fill = tokens.button;
            v.widgets.inactive.bg_stroke = Stroke::new(1.0, tokens.control_border);
            v.widgets.hovered.bg_stroke = Stroke::new(1.5, tokens.focus);
            v.hyperlink_color = tokens.link;
            v
        }
        AppTheme::Dark | AppTheme::System => {
            let mut v = egui::Visuals::dark();
            v.panel_fill = tokens.window;
            v.window_fill = tokens.base; // #16181b
            v.extreme_bg_color = Color32::from_rgb(0x16, 0x18, 0x1B); // #16181b
            v.faint_bg_color = tokens.alt_base;
            v.override_text_color = None;
            v.widgets.noninteractive.fg_stroke = Stroke::new(1.0, tokens.text);
            v.widgets.inactive.fg_stroke = Stroke::new(1.0, tokens.text);
            v.widgets.hovered.fg_stroke = Stroke::new(1.0, tokens.text);
            v.widgets.active.fg_stroke = Stroke::new(1.0, tokens.text);
            v.selection.bg_fill = tokens.accent;
            v.selection.stroke = Stroke::new(1.0, tokens.accent_text);
            v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, tokens.border);
            v.widgets.inactive.bg_fill = tokens.button;
            v.widgets.inactive.bg_stroke = Stroke::new(1.0, tokens.control_border);
            v.widgets.hovered.bg_stroke = Stroke::new(1.5, tokens.focus);
            v.hyperlink_color = tokens.link;
            v
        }
        AppTheme::HighContrast => {
            let mut v = egui::Visuals::dark();
            v.panel_fill = Color32::BLACK;
            v.window_fill = Color32::BLACK;
            v.extreme_bg_color = Color32::BLACK;
            v.faint_bg_color = tokens.alt_base;
            v.override_text_color = None;
            v.widgets.noninteractive.fg_stroke = Stroke::new(1.5, Color32::WHITE);
            v.selection.bg_fill = tokens.accent;
            v.selection.stroke = Stroke::new(2.0, Color32::BLACK);
            v.widgets.noninteractive.bg_stroke = Stroke::new(1.5, Color32::WHITE);
            v.widgets.inactive.bg_fill = Color32::BLACK;
            v.widgets.inactive.bg_stroke = Stroke::new(1.5, Color32::WHITE);
            v.widgets.inactive.fg_stroke = Stroke::new(1.5, Color32::WHITE);
            v.widgets.hovered.bg_fill = Color32::from_rgb(0x1E, 0x1E, 0x1E);
            v.widgets.hovered.bg_stroke = Stroke::new(2.0, tokens.focus);
            v.widgets.active.bg_fill = tokens.accent;
            v.widgets.active.fg_stroke = Stroke::new(2.0, Color32::BLACK);
            v.hyperlink_color = tokens.link;
            v
        }
    };
    visuals.window_corner_radius = CornerRadius::same(6);
    ctx.set_visuals(visuals);
}

/// Format machine XYZ coordinate readout wrapped in LTR isolate (`U+200E` + `U+2066..U+2069`)
/// so negative coordinates never visually reorder under RTL UI (e.g. Arabic).
pub fn format_machine_coord_ltr(axis: &str, mm: f64, rtl: bool) -> String {
    format_machine_coord_ltr_unit(axis, mm, "mm", 1, rtl)
}

/// Unit-aware LTR-isolated machine coordinate readout formatter.
pub fn format_machine_coord_ltr_unit(
    axis: &str,
    value: f64,
    unit: &str,
    decimals: usize,
    rtl: bool,
) -> String {
    let base = format!("{axis}: {value:+.decimals$} {unit}");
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

// -------------------------------------------------------------------------
// Fuzzy Subsequence Command Search (port of Python `services/command_search.py`)
// -------------------------------------------------------------------------

fn is_word_boundary(chars: &[char], idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    let prev = chars[idx - 1];
    let cur = chars[idx];
    !prev.is_alphanumeric() || (prev.is_lowercase() && cur.is_uppercase())
}

/// Dynamic-programming subsequence fuzzy scorer matching Python `command_search.score()`.
/// Returns `(score, matched_char_positions)` where `score == 0.0` means no match.
pub fn fuzzy_score(query: &str, text: &str) -> (f64, Vec<usize>) {
    let q_chars: Vec<char> = query
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(|c| c.to_lowercase())
        .collect();
    if q_chars.is_empty() {
        return (1.0, Vec::new());
    }
    let orig_chars: Vec<char> = text.chars().collect();
    let t_chars: Vec<char> = text.chars().flat_map(|c| c.to_lowercase()).collect();
    let same_len = t_chars.len() == orig_chars.len();
    let n = q_chars.len();
    let m = t_chars.len();
    if n > m {
        return (0.0, Vec::new());
    }

    let neg = f64::NEG_INFINITY;
    let bonus: Vec<f64> = (0..m)
        .map(|j| {
            let b = if same_len {
                is_word_boundary(&orig_chars, j)
            } else {
                is_word_boundary(&t_chars, j)
            };
            if b { 3.0 } else { 1.0 }
        })
        .collect();

    let mut prev: Vec<f64> = (0..m)
        .map(|j| {
            if t_chars[j] == q_chars[0] {
                bonus[j]
            } else {
                neg
            }
        })
        .collect();
    let mut back: Vec<Vec<isize>> = vec![vec![-1; m]];

    for i in 1..n {
        let mut cur = vec![neg; m];
        let mut bk = vec![-1isize; m];
        let mut run_best = neg;
        let mut run_k: isize = -1;
        for j in 0..m {
            if j >= 2 && prev[j - 2] != neg {
                let v = prev[j - 2] + 0.05 * ((j - 1) as f64);
                if v > run_best {
                    run_best = v;
                    run_k = (j - 2) as isize;
                }
            }
            if t_chars[j] != q_chars[i] {
                continue;
            }
            let mut best = neg;
            let mut k: isize = -1;
            if j >= 1 && prev[j - 1] != neg {
                best = prev[j - 1] + 1.5;
                k = (j - 1) as isize;
            }
            if run_best != neg {
                let v = run_best - 0.05 * (j as f64);
                if v > best {
                    best = v;
                    k = run_k;
                }
            }
            if k >= 0 {
                cur[j] = best + bonus[j];
                bk[j] = k;
            }
        }
        back.push(bk);
        prev = cur;
    }

    let mut j_end = 0usize;
    let mut best = neg;
    for (j, &val) in prev.iter().enumerate() {
        if val > best {
            best = val;
            j_end = j;
        }
    }
    if best == neg {
        return (0.0, Vec::new());
    }

    let mut pos = vec![j_end];
    for i in (1..n).rev() {
        let p = back[i][*pos.last().unwrap()];
        if p < 0 {
            break;
        }
        pos.push(p as usize);
    }
    pos.reverse();

    let q_str: String = q_chars.iter().collect();
    let t_str: String = t_chars.iter().collect();
    if t_str.starts_with(&q_str) {
        best += 3.0;
    } else if t_str.contains(&q_str) {
        best += 1.5;
    }
    best -= 0.01 * (m as f64);
    (best.max(0.01), if same_len { pos } else { Vec::new() })
}

#[derive(Debug, Clone, Default)]
pub struct CommandPalette {
    pub open: bool,
    pub query: String,
    pub selected_index: usize,
    pub recent_commands: Vec<String>,
    last_query: String,
}

impl CommandPalette {
    pub fn record_recent(&mut self, cmd_id: &str) {
        self.recent_commands.retain(|c| c != cmd_id);
        self.recent_commands.insert(0, cmd_id.to_string());
        self.recent_commands.truncate(12);
    }

    pub fn show(&mut self, ctx: &egui::Context, mode: UserMode) -> Option<String> {
        if !self.open {
            return None;
        }

        let mut triggered = None;
        let mut close_now = false;

        if self.query != self.last_query {
            self.selected_index = 0;
            self.last_query = self.query.clone();
        }

        let q = self.query.trim();
        let mut ranked: Vec<(&commands_catalog::CatalogCommand, f64, bool, usize)> = Vec::new();
        for cmd in commands_catalog::all_commands() {
            if !mode.allows(cmd.min_mode) {
                continue;
            }
            let recent_pos = self.recent_commands.iter().position(|r| r == &cmd.id);
            let is_recent = recent_pos.is_some();
            if q.is_empty() {
                ranked.push((cmd, 1.0, is_recent, recent_pos.unwrap_or(usize::MAX)));
                continue;
            }
            let (s_label, _) = fuzzy_score(q, &cmd.label);
            let (s_id, _) = fuzzy_score(q, &cmd.id);
            let (s_ws, _) = if cmd.placement.workspace.is_empty() {
                (0.0, Vec::new())
            } else {
                let (s, p) = fuzzy_score(q, &cmd.placement.workspace);
                (s * 0.5, p)
            };
            let (s_owner, _) = fuzzy_score(q, &cmd.owner);
            let mut best = s_label.max(s_id * 0.9).max(s_ws).max(s_owner * 0.4);
            if best <= 0.0 {
                continue;
            }
            if let Some(rp) = recent_pos {
                best += 4.0 - 0.1 * (rp.min(30) as f64);
            }
            ranked.push((cmd, best, is_recent, recent_pos.unwrap_or(usize::MAX)));
        }

        if q.is_empty() {
            ranked.sort_by(|a, b| {
                (!a.2)
                    .cmp(&(!b.2))
                    .then_with(|| a.3.cmp(&b.3))
                    .then_with(|| a.0.label.to_lowercase().cmp(&b.0.label.to_lowercase()))
            });
        } else {
            ranked.sort_by(|a, b| {
                b.1.total_cmp(&a.1)
                    .then_with(|| a.0.label.to_lowercase().cmp(&b.0.label.to_lowercase()))
            });
        }
        ranked.truncate(60);

        if self.selected_index >= ranked.len() && !ranked.is_empty() {
            self.selected_index = ranked.len() - 1;
        }

        if ctx.input(|i| i.key_pressed(Key::ArrowDown)) && !ranked.is_empty() {
            self.selected_index = (self.selected_index + 1).min(ranked.len() - 1);
        }
        if ctx.input(|i| i.key_pressed(Key::ArrowUp)) && self.selected_index > 0 {
            self.selected_index -= 1;
        }
        if ctx.input(|i| i.key_pressed(Key::Enter)) {
            if let Some((cmd, _, _, _)) = ranked.get(self.selected_index) {
                triggered = Some(cmd.id.clone());
                self.record_recent(&cmd.id);
                close_now = true;
            }
        }

        let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ctx));

        egui::Window::new("Command Palette (Ctrl+K)")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_TOP, vec2(0.0, 96.0))
            .fixed_size(vec2(560.0, 400.0))
            .show(ctx, |ui| {
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut self.query)
                        .hint_text("Search 350 commands (fuzzy, e.g. 'krf', 'frm', 'dxf')…")
                        .desired_width(f32::INFINITY),
                );
                if edit.changed() {
                    self.selected_index = 0;
                    self.last_query = self.query.clone();
                }
                if !edit.has_focus() {
                    edit.request_focus();
                }

                ui.separator();
                egui::ScrollArea::vertical()
                    .max_height(300.0)
                    .show(ui, |ui| {
                        for (idx, (cmd, _score, is_recent, _)) in ranked.iter().enumerate() {
                            let selected = idx == self.selected_index;
                            let star = if *is_recent { "* " } else { "" };
                            let right_meta = if cmd.shortcut.is_empty() {
                                cmd.id.clone()
                            } else {
                                format!("{}  {}", cmd.id, cmd.shortcut)
                            };
                            let icon_name = if *is_recent {
                                "star"
                            } else {
                                icons::command_icon_name(&cmd.id).unwrap_or("arrow-right")
                            };
                            let tint = if *is_recent {
                                tokens.warning
                            } else {
                                ui.visuals().text_color()
                            };
                            let row_h = 26.0;
                            let (row_rect, resp) = ui.allocate_exact_size(
                                vec2(ui.available_width(), row_h),
                                egui::Sense::click(),
                            );
                            let acc = format!("{star}{} ({})", cmd.label, cmd.id);
                            resp.widget_info(move || {
                                WidgetInfo::labeled(Role::Button, true, acc.clone())
                            });
                            if ui.is_rect_visible(row_rect) {
                                if selected || resp.hovered() {
                                    let bg = if selected {
                                        ui.visuals().selection.bg_fill.gamma_multiply(0.32)
                                    } else {
                                        ui.visuals().widgets.hovered.bg_fill
                                    };
                                    ui.painter()
                                        .rect_filled(row_rect, CornerRadius::same(4), bg);
                                }
                                let icon_rect = Rect::from_center_size(
                                    pos2(row_rect.min.x + 14.0, row_rect.center().y),
                                    vec2(ICON_S, ICON_S),
                                );
                                icons::paint_icon_at(
                                    ui.ctx(),
                                    ui.painter(),
                                    icon_rect,
                                    icon_name,
                                    tint,
                                );
                                let text_col = ui.visuals().text_color();
                                let left_text = format!("{star}{}", cmd.label);
                                let left_g = ui.painter().layout_no_wrap(
                                    left_text,
                                    FontId::proportional(13.0),
                                    text_col,
                                );
                                ui.painter().galley(
                                    pos2(
                                        row_rect.min.x + 28.0,
                                        row_rect.center().y - left_g.size().y * 0.5,
                                    ),
                                    left_g,
                                    text_col,
                                );
                                let right_g = ui.painter().layout_no_wrap(
                                    right_meta,
                                    FontId::monospace(11.0),
                                    tokens.muted,
                                );
                                ui.painter().galley(
                                    pos2(
                                        row_rect.max.x - right_g.size().x - 8.0,
                                        row_rect.center().y - right_g.size().y * 0.5,
                                    ),
                                    right_g,
                                    tokens.muted,
                                );
                            }
                            if resp.clicked() {
                                triggered = Some(cmd.id.clone());
                                self.record_recent(&cmd.id);
                                close_now = true;
                            }
                        }
                        if ranked.is_empty() {
                            ui.label(
                                RichText::new(format!(
                                    "No command matches '{}'",
                                    self.query.trim()
                                ))
                                .weak(),
                            );
                        }
                    });

                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!("{} command(s) matched", ranked.len()))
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
    pub recent_files: Vec<String>,
    pub undo_label: Option<String>,
    pub redo_label: Option<String>,
    pub active_theme: Option<AppTheme>,
    pub show_classic_ribbon: bool,
    pub panel_states: Vec<(String, String, bool)>,
    pub pending_open_recent: Option<PathBuf>,
    pub checked_commands: BTreeSet<String>,
    pub active_tool_cmd: Option<String>,
}

impl MenuBar {
    pub fn show(&mut self, ui: &mut egui::Ui, mode: UserMode) -> Option<String> {
        let recent = self.recent_files.clone();
        let undo = self.undo_label.clone();
        let theme = self.active_theme;
        self.show_with_context(ui, mode, theme, &recent, undo.as_deref())
    }

    pub fn show_with_context(
        &mut self,
        ui: &mut egui::Ui,
        mode: UserMode,
        active_theme: Option<AppTheme>,
        recent_files: &[String],
        undo_label: Option<&str>,
    ) -> Option<String> {
        self.pending_open_recent = None;
        let mut clicked_cmd = None;
        let layout = commands_catalog::menu_layout();
        let active_th = active_theme.unwrap_or_else(|| current_theme_from_ctx(ui.ctx()));

        egui::containers::menu::MenuBar::new().ui(ui, |ui| {
            for menu in layout {
                if !commands_catalog::commands_for_menu(&menu.title)
                    .iter()
                    .any(|cmd| mode.allows(cmd.min_mode))
                {
                    continue;
                }
                ui.menu_button(&menu.title, |ui| {
                    ui.set_min_width(220.0);
                    egui::ScrollArea::vertical()
                        .max_height(460.0)
                        .show(ui, |ui| {
                            self.render_menu_nodes(
                                ui,
                                &menu.items,
                                mode,
                                active_th,
                                recent_files,
                                undo_label,
                                &mut clicked_cmd,
                            );
                        });
                });
            }
        });
        clicked_cmd
    }

    #[allow(clippy::too_many_arguments)]
    fn render_menu_nodes(
        &mut self,
        ui: &mut egui::Ui,
        nodes: &[MenuNode],
        mode: UserMode,
        active_theme: AppTheme,
        recent_files: &[String],
        undo_label: Option<&str>,
        clicked_cmd: &mut Option<String>,
    ) {
        let text_col = ui.visuals().text_color();
        for node in nodes {
            match node {
                MenuNode::Separator => {
                    ui.separator();
                }
                MenuNode::Command(id) => {
                    self.render_menu_command(
                        ui,
                        id,
                        mode,
                        active_theme,
                        undo_label,
                        text_col,
                        clicked_cmd,
                    );
                }
                MenuNode::Submenu {
                    id,
                    title,
                    head,
                    items,
                } => {
                    ui.menu_button(title, |ui| {
                        if id == "recent" {
                            if recent_files.is_empty() {
                                ui.add_enabled(false, egui::Button::new("No recent files"));
                            } else {
                                for path in recent_files {
                                    let name = std::path::Path::new(path)
                                        .file_name()
                                        .and_then(|s| s.to_str())
                                        .unwrap_or(path.as_str());
                                    if icons::menu_row_button(
                                        ui,
                                        "file-text",
                                        ICON_S,
                                        name,
                                        "",
                                        text_col,
                                        180.0,
                                        false,
                                    )
                                    .on_hover_text(path)
                                    .clicked()
                                    {
                                        self.pending_open_recent = Some(PathBuf::from(path));
                                        *clicked_cmd = Some(format!("open_recent:{path}"));
                                        ui.close();
                                    }
                                }
                            }
                            return;
                        }
                        if id == "docks" {
                            let tokens = ThemeTokens::for_theme(active_theme);
                            if self.panel_states.is_empty() {
                                for (pid, plabel) in [
                                    ("partlist.show", "Part list"),
                                    ("props.show", "Properties"),
                                    ("diag.log", "Log"),
                                ] {
                                    let checked = self.checked_commands.contains(pid);
                                    let icon_name = if checked { "circle-check" } else { "point" };
                                    let tint = if checked { tokens.accent } else { text_col };
                                    if icons::menu_row_button(
                                        ui, icon_name, ICON_S, plabel, "", tint, 180.0, checked,
                                    )
                                    .clicked()
                                    {
                                        *clicked_cmd = Some(pid.to_string());
                                        ui.close();
                                    }
                                }
                            } else {
                                let states = self.panel_states.clone();
                                for (pid, plabel, visible) in states {
                                    let icon_name = if visible { "circle-check" } else { "point" };
                                    let tint = if visible { tokens.accent } else { text_col };
                                    if icons::menu_row_button(
                                        ui, icon_name, ICON_S, &plabel, "", tint, 180.0, visible,
                                    )
                                    .clicked()
                                    {
                                        *clicked_cmd = Some(pid);
                                        ui.close();
                                    }
                                }
                            }
                            return;
                        }
                        if let Some(h) = head {
                            self.render_menu_command(
                                ui,
                                h,
                                mode,
                                active_theme,
                                undo_label,
                                text_col,
                                clicked_cmd,
                            );
                            if !items.is_empty() {
                                ui.separator();
                            }
                        }
                        self.render_menu_nodes(
                            ui,
                            items,
                            mode,
                            active_theme,
                            recent_files,
                            undo_label,
                            clicked_cmd,
                        );
                    });
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_menu_command(
        &self,
        ui: &mut egui::Ui,
        id: &str,
        mode: UserMode,
        active_theme: AppTheme,
        undo_label: Option<&str>,
        text_col: Color32,
        clicked_cmd: &mut Option<String>,
    ) {
        let Some(cmd) = commands_catalog::find_command(id) else {
            return;
        };
        let reason = disabled_reason(mode, cmd.min_mode);
        let allowed = reason.is_none();
        let is_checked = match id {
            "shell.theme_light" => active_theme == AppTheme::Light,
            "shell.theme_dark" => active_theme == AppTheme::Dark,
            "shell.theme_high_contrast" => active_theme == AppTheme::HighContrast,
            "shell.theme_system" => active_theme == AppTheme::System,
            "shell.classic_ribbon" => {
                self.show_classic_ribbon || self.checked_commands.contains(id)
            }
            _ => self.checked_commands.contains(id) || self.active_tool_cmd.as_deref() == Some(id),
        };
        let label = if id == "edit.undo"
            && let Some(step) = undo_label
            && !step.is_empty()
        {
            format!("Undo {step}")
        } else if id == "edit.redo"
            && let Some(step) = self.redo_label.as_deref()
            && !step.is_empty()
        {
            format!("Redo {step}")
        } else {
            cmd.label.clone()
        };
        let icon_name = if is_checked {
            "circle-check"
        } else {
            icons::command_icon_name(id).unwrap_or("point")
        };
        let tint = if is_checked {
            ThemeTokens::for_theme(active_theme).accent
        } else {
            text_col
        };
        let resp = ui.add_enabled_ui(allowed, |ui| {
            icons::menu_row_button(
                ui,
                icon_name,
                ICON_S,
                &label,
                &cmd.shortcut,
                tint,
                216.0,
                is_checked,
            )
        });
        let inner = resp.inner;
        if let Some(r) = reason {
            inner.on_disabled_hover_text(r);
        } else if inner.clicked() {
            *clicked_cmd = Some(cmd.id.clone());
            ui.close();
        }
    }
}

#[derive(Debug, Clone)]
pub struct TopBar {
    pub title: String,
    pub use_classic_ribbon: bool,
    pub dirty: bool,
    pub active_machine_id: String,
    pub active_machine_name: String,
    pub active_machine_badge: String,
    pub active_machine_bed: String,
    pub machine_connected: bool,
    pub machine_switch_locked: bool,
    pub machine_choices: Vec<(String, String, String)>, // (id, name, detail)
}

impl Default for TopBar {
    fn default() -> Self {
        Self {
            title: String::new(),
            use_classic_ribbon: false,
            dirty: false,
            active_machine_id: "fscut-main".to_string(),
            active_machine_name: "Fiber Laser (FSCUT)".to_string(),
            active_machine_badge: "FSCUT".to_string(),
            active_machine_bed: "3000×1500 mm".to_string(),
            machine_connected: false,
            machine_switch_locked: false,
            machine_choices: vec![(
                "fscut-main".to_string(),
                "Fiber Laser (FSCUT)".to_string(),
                "FSCUT · 3000×1500 mm".to_string(),
            )],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TopBarAction {
    OpenPalette,
    SwitchUserMode(UserMode),
    SwitchTheme(AppTheme),
    SwitchLanguage(String),
    ToggleRtl,
    ToggleClassicRibbon,
    SwitchMachineProfile(String),
    OpenMachineConfig,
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
        self.show_with_context(ui, mode, theme, language, rtl, dirty, None, false, 0)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show_with_context(
        &mut self,
        ui: &mut egui::Ui,
        mode: UserMode,
        theme: AppTheme,
        language: &str,
        rtl: bool,
        dirty: bool,
        safety_state: Option<&SafetyState>,
        simulator: bool,
        unconfigured_interlocks: usize,
    ) -> Option<TopBarAction> {
        let _ = rtl;
        self.dirty = dirty;
        let mut action = None;
        let eff = effective_theme(ui.ctx(), theme);
        let tokens = ThemeTokens::for_theme(eff);
        let avail_w = ui.available_width();
        let compact = avail_w < 1100.0;
        let switch_locked = self.machine_switch_locked
            || safety_state.is_some_and(|st| {
                matches!(
                    st,
                    SafetyState::Armed { .. }
                        | SafetyState::Running { .. }
                        | SafetyState::Paused { .. }
                )
            });

        ui.allocate_ui_with_layout(
            vec2(avail_w, 34.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing = vec2(SP2, 0.0);

                // File icon + filename + " *" dirty marker
                icons::show_icon(ui, "file-text", ICON_S, tokens.muted);
                let title_text = if dirty {
                    format!("{} *", self.title)
                } else {
                    self.title.clone()
                };
                let max_title_w = if compact { 120.0 } else { 220.0 };
                ui.scope(|ui| {
                    ui.set_max_width(max_title_w);
                    ui.add(
                        egui::Label::new(RichText::new(title_text).strong().size(13.5)).truncate(),
                    );
                });
                ui.separator();

                // Search trigger with Tabler SVG icon
                let search_resp = icons::icon_text_button(
                    ui,
                    "zoom-in",
                    ICON_S,
                    if compact {
                        "Search"
                    } else {
                        "Commands   Ctrl+K"
                    },
                    tokens.text,
                    vec2(if compact { 88.0 } else { 190.0 }, 26.0),
                    Some(tokens.base),
                    Some(Stroke::new(1.0, tokens.control_border)),
                    false,
                )
                .on_hover_text("Open fuzzy command palette across all 350 commands (Ctrl+K)");
                search_resp.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, true, "Open command palette")
                });
                if search_resp.clicked() {
                    action = Some(TopBarAction::OpenPalette);
                }

                ui.separator();

                // Prominent Active Machine Switcher ComboBox
                let machine_icon = if self.machine_connected {
                    "plug-connected"
                } else if simulator {
                    "device-desktop"
                } else {
                    "cpu"
                };
                let machine_icon_col = if self.machine_connected {
                    tokens.success
                } else {
                    tokens.accent
                };
                icons::show_icon(ui, machine_icon, ICON_S, machine_icon_col);

                let machine_name_disp = if self.active_machine_name.trim().is_empty() {
                    "Fiber Laser (FSCUT)".to_string()
                } else {
                    self.active_machine_name.clone()
                };
                let bed_disp = format_bed_for_live_unit(ui.ctx(), &self.active_machine_bed);
                let selected_machine_text = if compact {
                    machine_name_disp.clone()
                } else if !self.active_machine_badge.trim().is_empty() && !bed_disp.is_empty() {
                    format!(
                        "{} · {} ({})",
                        machine_name_disp, self.active_machine_badge, bed_disp
                    )
                } else if !self.active_machine_badge.trim().is_empty() {
                    format!("{} ({})", machine_name_disp, self.active_machine_badge)
                } else {
                    machine_name_disp.clone()
                };

                let right_reserve = 252.0
                    + if unconfigured_interlocks > 0 {
                        if compact { 52.0 } else { 156.0 }
                    } else {
                        0.0
                    };
                let max_machine_combo_w = (ui.available_width() - right_reserve).max(108.0);
                let target_combo_w = if compact {
                    188.0_f32.min(max_machine_combo_w)
                } else {
                    286.0_f32.min(max_machine_combo_w)
                };

                let machine_cb = egui::ComboBox::from_id_salt("topbar_machine_combo")
                    .selected_text(RichText::new(&selected_machine_text).strong())
                    .width(target_combo_w)
                    .truncate()
                    .show_ui(ui, |ui| {
                        ui.set_min_width(240.0);
                        if switch_locked {
                            ui.label(
                                RichText::new("Disarm / stop active job to switch machine")
                                    .small()
                                    .strong()
                                    .color(tokens.warning),
                            );
                            ui.separator();
                        }
                        if self.machine_choices.is_empty() {
                            let id = self.active_machine_id.clone();
                            let resp = ui
                                .add_enabled_ui(!switch_locked, |ui| {
                                    ui.selectable_label(true, &machine_name_disp)
                                })
                                .inner
                                .on_disabled_hover_text(
                                    "Disarm / stop active job to switch machine",
                                );
                            if !switch_locked && resp.clicked() {
                                action = Some(TopBarAction::SwitchMachineProfile(id));
                            }
                        } else {
                            for (id, name, detail) in &self.machine_choices {
                                let is_active = *id == self.active_machine_id;
                                let row_text = if detail.trim().is_empty() {
                                    name.clone()
                                } else {
                                    format!("{name}  ({detail})")
                                };
                                let resp = ui
                                    .add_enabled_ui(!switch_locked, |ui| {
                                        ui.selectable_label(is_active, row_text)
                                    })
                                    .inner
                                    .on_disabled_hover_text(
                                        "Disarm / stop active job to switch machine",
                                    );
                                if !switch_locked && resp.clicked() {
                                    action = Some(TopBarAction::SwitchMachineProfile(id.clone()));
                                }
                            }
                        }
                        ui.separator();
                        if ui.button("Configure Machine...").clicked() {
                            action = Some(TopBarAction::OpenMachineConfig);
                            ui.close();
                        }
                    });
                let machine_a11y = format!("Active machine: {machine_name_disp}");
                machine_cb.response.widget_info(move || {
                    WidgetInfo::labeled(Role::ComboBox, true, machine_a11y.clone())
                });

                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.spacing_mut().item_spacing = vec2(SP2, 0.0);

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
                                    action =
                                        Some(TopBarAction::SwitchLanguage(lang.code.to_string()));
                                }
                            }
                        });
                    lang_resp.response.widget_info(|| {
                        WidgetInfo::labeled(Role::ComboBox, true, "Language selector")
                    });

                    // UserMode switcher (Operator / Engineer / Service)
                    let mode_resp = egui::ComboBox::from_id_salt("topbar_mode_combo")
                        .selected_text(format!("Mode: {}", mode.as_str()))
                        .width(114.0)
                        .show_ui(ui, |ui| {
                            for candidate in
                                [UserMode::Operator, UserMode::Engineer, UserMode::Service]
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

                    // Interlocks chip (neutral outlined pill with SVG alert-triangle icon)
                    if unconfigured_interlocks > 0 {
                        let text = if compact {
                            unconfigured_interlocks.to_string()
                        } else {
                            format!("Interlocks: {unconfigured_interlocks} unset")
                        };
                        let resp = icons::icon_text_button(
                            ui,
                            icons::state_icon_name("interlock").unwrap_or("alert-triangle"),
                            ICON_S,
                            text,
                            tokens.text,
                            vec2(0.0, 24.0),
                            Some(tokens.base),
                            Some(Stroke::new(1.0, tokens.muted)),
                            false,
                        )
                        .on_hover_text("Open Safety I/O configuration");
                        if resp.clicked() {
                            action = Some(TopBarAction::Command("machine.safety_io".to_string()));
                        }
                    }
                });
            },
        );
        action
    }
}

#[derive(Debug, Clone, Default)]
pub struct WorkspaceRail {
    pub active: WorkspaceId,
}

impl WorkspaceRail {
    /// Render role-filtered workspace buttons with bundled Tabler SVG icons.
    /// Workspaces above `mode` are **hidden completely** (never rendered disabled or locked).
    pub fn show(&mut self, ui: &mut egui::Ui, mode: UserMode) -> Option<WorkspaceId> {
        let mut chosen = None;
        let icon_only = ui.available_width() < 56.0 || ui.available_height() < 380.0;
        let compact_h = ui.available_height() < 520.0;
        let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));

        ui.vertical_centered(|ui| {
            ui.spacing_mut().item_spacing = vec2(0.0, 6.0);
            for (idx, ws) in WorkspaceId::ALL.iter().enumerate() {
                if !mode.allows(ws.min_mode()) {
                    continue;
                }
                let active = self.active == *ws;
                let icon_name = icons::workspace_icon_name(*ws);
                let tint = if active { tokens.accent } else { tokens.text };
                let acc_label = format!("{} workspace (Ctrl+{})", ws.title(), idx + 1);
                let resp = if icon_only {
                    icons::icon_only_button(
                        ui,
                        icon_name,
                        ICON_M,
                        &acc_label,
                        tint,
                        vec2(40.0, 38.0),
                        active,
                    )
                } else {
                    icons::icon_under_label_button(
                        ui,
                        icon_name,
                        if compact_h { ICON_M } else { 22.0 },
                        ws.title(),
                        &acc_label,
                        tint,
                        vec2(58.0, if compact_h { 44.0 } else { 52.0 }),
                        active,
                        false,
                        10.5,
                    )
                };
                if resp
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

/// Contextual toolbar item rendered inside `WorkspaceToolbar`.
#[derive(Debug, Clone, Copy)]
pub struct WorkspaceToolbarItem {
    pub cmd: &'static str,
    pub label: &'static str,
    pub icon: &'static str,
    pub primary: bool,
}

/// Adaptive contextual toolbar (`fit_toolbar`) that progressively sheds non-primary
/// text labels into icon-only buttons on narrow viewports before wrapping.
#[derive(Debug, Clone, Default)]
pub struct WorkspaceToolbar {
    pub checked_commands: BTreeSet<String>,
    pub undo_label: Option<String>,
    pub redo_label: Option<String>,
    pub active_tool_cmd: Option<String>,
}

impl WorkspaceToolbar {
    pub fn items_for(ws: WorkspaceId) -> &'static [WorkspaceToolbarItem] {
        match ws {
            WorkspaceId::Design => &[
                WorkspaceToolbarItem {
                    cmd: "file.open",
                    label: "Open",
                    icon: "folder-open",
                    primary: true,
                },
                WorkspaceToolbarItem {
                    cmd: "file.import",
                    label: "Import",
                    icon: "file-import",
                    primary: true,
                },
                WorkspaceToolbarItem {
                    cmd: "file.save",
                    label: "Save",
                    icon: "device-floppy",
                    primary: true,
                },
                WorkspaceToolbarItem {
                    cmd: "edit.undo",
                    label: "Undo",
                    icon: "arrow-back-up",
                    primary: false,
                },
                WorkspaceToolbarItem {
                    cmd: "edit.redo",
                    label: "Redo",
                    icon: "arrow-forward-up",
                    primary: false,
                },
                WorkspaceToolbarItem {
                    cmd: "view.zoom_fit",
                    label: "Fit",
                    icon: "zoom-reset",
                    primary: false,
                },
                WorkspaceToolbarItem {
                    cmd: "draw.line",
                    label: "Line",
                    icon: "line",
                    primary: false,
                },
                WorkspaceToolbarItem {
                    cmd: "draw.rect",
                    label: "Rect",
                    icon: "square",
                    primary: false,
                },
                WorkspaceToolbarItem {
                    cmd: "draw.circle",
                    label: "Circle",
                    icon: "circle",
                    primary: false,
                },
            ],
            WorkspaceId::Process => &[
                WorkspaceToolbarItem {
                    cmd: "process.apply",
                    label: "Apply",
                    icon: "checks",
                    primary: true,
                },
                WorkspaceToolbarItem {
                    cmd: "craft.lead",
                    label: "Leads",
                    icon: "arrow-ramp-right",
                    primary: true,
                },
                WorkspaceToolbarItem {
                    cmd: "craft.kerf",
                    label: "Kerf",
                    icon: "brackets-contain",
                    primary: false,
                },
                WorkspaceToolbarItem {
                    cmd: "craft.microjoint",
                    label: "Micro-joint",
                    icon: "link",
                    primary: false,
                },
                WorkspaceToolbarItem {
                    cmd: "sort.run",
                    label: "Sort",
                    icon: "arrows-sort",
                    primary: false,
                },
            ],
            WorkspaceId::Nest => &[
                WorkspaceToolbarItem {
                    cmd: "nest.import_part",
                    label: "Import part",
                    icon: "puzzle",
                    primary: true,
                },
                WorkspaceToolbarItem {
                    cmd: "nest.add_sheet",
                    label: "Add sheet",
                    icon: "square-plus",
                    primary: false,
                },
                WorkspaceToolbarItem {
                    cmd: "nest.run",
                    label: "Nest",
                    icon: "layout-board-split",
                    primary: true,
                },
                WorkspaceToolbarItem {
                    cmd: "nest.to_main",
                    label: "Apply to Design",
                    icon: "transfer-in",
                    primary: false,
                },
            ],
            WorkspaceId::Run => &[
                WorkspaceToolbarItem {
                    cmd: "run.frame",
                    label: "Frame",
                    icon: "frame",
                    primary: true,
                },
                WorkspaceToolbarItem {
                    cmd: "run.dry_run",
                    label: "Dry run",
                    icon: "route",
                    primary: true,
                },
                WorkspaceToolbarItem {
                    cmd: "preview.play",
                    label: "Preview",
                    icon: "player-play",
                    primary: false,
                },
            ],
            WorkspaceId::Report => &[
                WorkspaceToolbarItem {
                    cmd: "diag.work_report",
                    label: "Work report",
                    icon: "report-analytics",
                    primary: true,
                },
                WorkspaceToolbarItem {
                    cmd: "diag.device_report",
                    label: "Device report",
                    icon: "report",
                    primary: false,
                },
            ],
            WorkspaceId::Machine => &[
                WorkspaceToolbarItem {
                    cmd: "machine.home",
                    label: "Home",
                    icon: "home",
                    primary: true,
                },
                WorkspaceToolbarItem {
                    cmd: "machine.edge_seek",
                    label: "Edge seek",
                    icon: "radar-2",
                    primary: false,
                },
                WorkspaceToolbarItem {
                    cmd: "hw.reconnect",
                    label: "Reconnect",
                    icon: "plug-connected",
                    primary: false,
                },
                WorkspaceToolbarItem {
                    cmd: "machine.safety_io",
                    label: "Safety I/O",
                    icon: "alert-triangle",
                    primary: false,
                },
            ],
        }
    }

    /// Adaptive fit decision: returns `(show_label_for_item[i])` minimizing label shedding.
    pub fn fit_toolbar(items: &[WorkspaceToolbarItem], avail_width: f32) -> Vec<bool> {
        let est_full: f32 = items
            .iter()
            .map(|it| 36.0 + (it.label.len() as f32) * 7.2 + 8.0)
            .sum();
        if est_full <= avail_width {
            return vec![true; items.len()];
        }
        let est_primary_only: f32 = items
            .iter()
            .map(|it| {
                if it.primary {
                    36.0 + (it.label.len() as f32) * 7.2 + 8.0
                } else {
                    34.0
                }
            })
            .sum();
        if est_primary_only <= avail_width {
            return items.iter().map(|it| it.primary).collect();
        }
        vec![false; items.len()]
    }

    pub fn show(&self, ui: &mut egui::Ui, ws: WorkspaceId, mode: UserMode) -> Option<String> {
        let items = Self::items_for(ws);
        let show_labels = Self::fit_toolbar(items, ui.available_width());
        let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
        let mut clicked = None;

        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(SP1, SP1);
            for (item, show_lbl) in items.iter().zip(show_labels) {
                let reason = commands_catalog::find_command(item.cmd)
                    .and_then(|c| disabled_reason(mode, c.min_mode));
                let allowed = reason.is_none();
                let is_active = self.active_tool_cmd.as_deref() == Some(item.cmd)
                    || self.checked_commands.contains(item.cmd);
                let tint = if is_active {
                    tokens.accent
                } else {
                    tokens.text
                };
                let tooltip = if item.cmd == "edit.undo"
                    && let Some(step) = self.undo_label.as_deref()
                    && !step.is_empty()
                {
                    format!("Undo {step}")
                } else if item.cmd == "edit.redo"
                    && let Some(step) = self.redo_label.as_deref()
                    && !step.is_empty()
                {
                    format!("Redo {step}")
                } else {
                    item.label.to_string()
                };
                let resp = ui
                    .add_enabled_ui(allowed, |ui| {
                        if show_lbl {
                            icons::icon_text_button(
                                ui,
                                item.icon,
                                ICON_S,
                                item.label,
                                tint,
                                vec2(0.0, TARGET - 4.0),
                                None,
                                None,
                                is_active,
                            )
                        } else {
                            icons::icon_only_button(
                                ui,
                                item.icon,
                                ICON_S,
                                item.label,
                                tint,
                                vec2(30.0, TARGET - 4.0),
                                is_active,
                            )
                        }
                    })
                    .inner;
                if let Some(r) = reason {
                    resp.on_disabled_hover_text(r);
                } else if resp.on_hover_text(tooltip).clicked() {
                    clicked = Some(item.cmd.to_string());
                }
            }
        });
        clicked
    }
}

#[derive(Debug, Clone)]
pub struct ClassicRibbon {
    pub visible: bool,
    pub active_tab: usize,
    pub tabs: Vec<RibbonTabSpec>,
    pub checked_commands: BTreeSet<String>,
    pub undo_label: Option<String>,
    pub redo_label: Option<String>,
    pub active_tool_cmd: Option<String>,
    pub active_machine_label: String,
}

impl Default for ClassicRibbon {
    fn default() -> Self {
        Self {
            visible: false,
            active_tab: 0,
            tabs: Vec::new(),
            checked_commands: BTreeSet::new(),
            undo_label: None,
            redo_label: None,
            active_tool_cmd: None,
            active_machine_label: "Fiber Laser (FSCUT)".to_string(),
        }
    }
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

        let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
        let mut clicked = None;

        egui::Frame::new()
            .fill(tokens.alt_base)
            .stroke(Stroke::new(1.0, tokens.border))
            .inner_margin(Margin::symmetric(8, 4))
            .show(ui, |ui| {
                // Tab header strip: File corner menu button + 12 tabs + Modern UI exit button
                let strip_w = ui.available_width();
                ui.allocate_ui_with_layout(
                    vec2(strip_w, 26.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing = vec2(SP1, 0.0);
                        let file_btn = ui.menu_button(
                            RichText::new("File v").strong().color(tokens.text),
                            |ui| {
                                ui.set_min_width(200.0);
                                self.render_file_corner_menu(ui, mode, tokens.text, &mut clicked);
                            },
                        );
                        file_btn.response.on_hover_text("File menu");

                        ui.separator();

                        for (idx, tab) in self.tabs.iter().enumerate() {
                            if ui
                                .selectable_label(idx == self.active_tab, &tab.title)
                                .clicked()
                            {
                                self.active_tab = idx;
                            }
                        }

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if ui
                                .small_button("Modern UI")
                                .on_hover_text("Return to modern workspace rail & toolbar")
                                .clicked()
                            {
                                self.visible = false;
                                clicked = Some("shell.classic_ribbon".to_string());
                            }
                            if !self.active_machine_label.trim().is_empty() {
                                let mach_lbl = self.active_machine_label.trim().to_string();
                                let mach_btn = icons::icon_text_button(
                                    ui,
                                    "cpu",
                                    14.0,
                                    RichText::new(&mach_lbl).size(11.5).strong(),
                                    tokens.text,
                                    vec2(0.0, 22.0),
                                    Some(tokens.window),
                                    Some(Stroke::new(1.0, tokens.control_border)),
                                    false,
                                )
                                .on_hover_text("Active machine — click to open Machine workspace");
                                let mach_a11y = format!("Active machine: {mach_lbl}");
                                mach_btn.widget_info(move || {
                                    WidgetInfo::labeled(Role::Button, true, mach_a11y.clone())
                                });
                                if mach_btn.clicked() {
                                    clicked = Some("workspace.machine".to_string());
                                }
                            }
                        });
                    },
                );
                ui.separator();

                // Framed group boxes for the active ribbon tab
                if let Some(tab) = self.tabs.get(self.active_tab) {
                    egui::ScrollArea::horizontal()
                        .id_salt(("ribbon_tab_scroll", self.active_tab))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing = vec2(4.0, 0.0);
                                let group_specs = commands_catalog::ribbon_group_specs(&tab.title);
                                let mut placed = vec![false; tab.buttons.len()];

                                if !group_specs.is_empty() {
                                    for g in group_specs {
                                        let mut entries: Vec<(&RibbonButtonSpec, bool, usize)> =
                                            Vec::new();
                                        for &(cmd_id, large) in g.buttons {
                                            if let Some(idx) =
                                                tab.buttons.iter().position(|b| b.cmd == cmd_id)
                                            {
                                                if !placed[idx] {
                                                    placed[idx] = true;
                                                    entries.push((&tab.buttons[idx], large, idx));
                                                }
                                            }
                                        }
                                        if !entries.is_empty() {
                                            self.render_ribbon_group(
                                                ui,
                                                &tab.title,
                                                g.caption,
                                                &entries,
                                                mode,
                                                &tokens,
                                                &mut clicked,
                                            );
                                        }
                                    }
                                }

                                // Trailing group for ungrouped buttons or tabs without group_specs
                                let mut leftover: Vec<(&RibbonButtonSpec, bool, usize)> =
                                    Vec::new();
                                for (idx, b) in tab.buttons.iter().enumerate() {
                                    if !placed[idx] {
                                        leftover.push((b, true, idx));
                                    }
                                }
                                if !leftover.is_empty() {
                                    let cap = if group_specs.is_empty() {
                                        tab.title.as_str()
                                    } else {
                                        "More"
                                    };
                                    self.render_ribbon_group(
                                        ui,
                                        &tab.title,
                                        cap,
                                        &leftover,
                                        mode,
                                        &tokens,
                                        &mut clicked,
                                    );
                                }
                            });
                        });
                }
            });

        clicked
    }

    fn render_file_corner_menu(
        &self,
        ui: &mut Ui,
        mode: UserMode,
        text_col: Color32,
        clicked: &mut Option<String>,
    ) {
        for item in commands_catalog::file_menu() {
            if item.cmd == "-" {
                ui.separator();
                continue;
            }
            let Some(cmd) = commands_catalog::find_command(&item.cmd) else {
                continue;
            };
            let reason = disabled_reason(mode, cmd.min_mode);
            let icon_name = icons::command_icon_name(&cmd.id).unwrap_or("point");
            let resp = ui
                .add_enabled_ui(reason.is_none(), |ui| {
                    icons::menu_row_button(
                        ui,
                        icon_name,
                        ICON_S,
                        &cmd.label,
                        &cmd.shortcut,
                        text_col,
                        196.0,
                        false,
                    )
                })
                .inner;
            if let Some(r) = reason {
                resp.on_disabled_hover_text(r);
            } else if resp.clicked() {
                *clicked = Some(cmd.id.clone());
                ui.close();
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_ribbon_group(
        &self,
        ui: &mut Ui,
        tab_title: &str,
        caption: &str,
        entries: &[(&RibbonButtonSpec, bool, usize)],
        mode: UserMode,
        tokens: &ThemeTokens,
        clicked: &mut Option<String>,
    ) {
        egui::Frame::new()
            .fill(tokens.window)
            .stroke(Stroke::new(1.0, tokens.border))
            .corner_radius(CornerRadius::same(4))
            .inner_margin(Margin::symmetric(5, 3))
            .show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing = vec2(2.0, 2.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing = vec2(2.0, 0.0);
                        let mut small_batch: Vec<(&RibbonButtonSpec, usize)> = Vec::new();
                        for &(btn, large, idx) in entries {
                            if large {
                                if !small_batch.is_empty() {
                                    self.flush_small_grid(
                                        ui,
                                        tab_title,
                                        &small_batch,
                                        mode,
                                        tokens,
                                        clicked,
                                    );
                                    small_batch.clear();
                                }
                                self.render_large_ribbon_button(
                                    ui, tab_title, btn, idx, mode, tokens, clicked,
                                );
                            } else {
                                small_batch.push((btn, idx));
                            }
                        }
                        if !small_batch.is_empty() {
                            self.flush_small_grid(
                                ui,
                                tab_title,
                                &small_batch,
                                mode,
                                tokens,
                                clicked,
                            );
                        }
                    });
                    // Bottom group caption (do NOT use Layout::top_down(Center) inside horizontal — expands to full width)
                    ui.label(RichText::new(caption).size(10.5).color(tokens.muted));
                });
            });
    }

    #[allow(clippy::too_many_arguments)]
    fn render_large_ribbon_button(
        &self,
        ui: &mut Ui,
        tab_title: &str,
        btn: &RibbonButtonSpec,
        idx: usize,
        mode: UserMode,
        tokens: &ThemeTokens,
        clicked: &mut Option<String>,
    ) {
        let cmd_meta = commands_catalog::find_command(&btn.cmd);
        let reason = cmd_meta.and_then(|c| disabled_reason(mode, c.min_mode));
        let allowed = reason.is_none();
        let label = if btn.text.is_empty() {
            cmd_meta
                .map(|c| c.label.as_str())
                .unwrap_or(btn.cmd.as_str())
        } else {
            btn.text.as_str()
        };
        let is_active = self.active_tool_cmd.as_deref() == Some(btn.cmd.as_str())
            || self.checked_commands.contains(btn.cmd.as_str());
        let icon_name = icons::command_icon_name(&btn.cmd).unwrap_or("point");
        let tint = if is_active {
            tokens.accent
        } else {
            icons::command_color_role(&btn.cmd)
                .map(|r| tokens.role_color(r))
                .unwrap_or(tokens.text)
        };
        let tooltip = if btn.cmd == "edit.undo"
            && let Some(step) = self.undo_label.as_deref()
            && !step.is_empty()
        {
            format!("Undo {step}")
        } else if btn.cmd == "edit.redo"
            && let Some(step) = self.redo_label.as_deref()
            && !step.is_empty()
        {
            format!("Redo {step}")
        } else {
            label.to_string()
        };

        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing = vec2(0.0, 0.0);
            let resp = ui
                .add_enabled_ui(allowed, |ui| {
                    icons::icon_under_label_button(
                        ui,
                        icon_name,
                        32.0,
                        label,
                        label,
                        tint,
                        vec2(52.0, 68.0),
                        is_active,
                        true,
                        10.5,
                    )
                })
                .inner;
            if let Some(ref r) = reason {
                resp.on_disabled_hover_text(r);
            } else if resp.on_hover_text(tooltip).clicked() {
                *clicked = Some(btn.cmd.clone());
            }

            if !btn.menu.is_empty() {
                ui.push_id((tab_title, &btn.cmd, idx, "dd"), |ui| {
                    let dd = ui.menu_button(RichText::new("v").size(10.0), |ui| {
                        self.render_split_menu(ui, &btn.menu, mode, tokens.text, clicked);
                    });
                    let more_lbl = format!("More options for {label}");
                    dd.response.widget_info({
                        let lbl = more_lbl.clone();
                        move || WidgetInfo::labeled(Role::Button, true, lbl.clone())
                    });
                    dd.response.on_hover_text(more_lbl);
                });
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn flush_small_grid(
        &self,
        ui: &mut Ui,
        tab_title: &str,
        small: &[(&RibbonButtonSpec, usize)],
        mode: UserMode,
        tokens: &ThemeTokens,
        clicked: &mut Option<String>,
    ) {
        let cols = small.len().div_ceil(3);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = vec2(2.0, 0.0);
            for col in 0..cols {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing = vec2(0.0, 1.0);
                    for row in 0..3 {
                        let i = col * 3 + row;
                        let Some(&(btn, idx)) = small.get(i) else {
                            continue;
                        };
                        let cmd_meta = commands_catalog::find_command(&btn.cmd);
                        let reason = cmd_meta.and_then(|c| disabled_reason(mode, c.min_mode));
                        let label = if btn.text.is_empty() {
                            cmd_meta
                                .map(|c| c.label.as_str())
                                .unwrap_or(btn.cmd.as_str())
                        } else {
                            btn.text.as_str()
                        };
                        let is_active = self.active_tool_cmd.as_deref() == Some(btn.cmd.as_str())
                            || self.checked_commands.contains(btn.cmd.as_str());
                        let tint = if is_active {
                            tokens.accent
                        } else {
                            tokens.text
                        };
                        let tooltip = if btn.cmd == "edit.undo"
                            && let Some(step) = self.undo_label.as_deref()
                            && !step.is_empty()
                        {
                            format!("Undo {step}")
                        } else if btn.cmd == "edit.redo"
                            && let Some(step) = self.redo_label.as_deref()
                            && !step.is_empty()
                        {
                            format!("Redo {step}")
                        } else {
                            label.to_string()
                        };
                        let icon_name = icons::command_icon_name(&btn.cmd).unwrap_or("point");
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing = vec2(1.0, 0.0);
                            let resp = ui
                                .add_enabled_ui(reason.is_none(), |ui| {
                                    icons::icon_text_button(
                                        ui,
                                        icon_name,
                                        ICON_S,
                                        RichText::new(label).size(11.0),
                                        tint,
                                        vec2(0.0, 22.0),
                                        Some(Color32::TRANSPARENT),
                                        Some(Stroke::NONE),
                                        is_active,
                                    )
                                })
                                .inner;
                            if let Some(ref r) = reason {
                                resp.on_disabled_hover_text(r);
                            } else if resp.on_hover_text(tooltip).clicked() {
                                *clicked = Some(btn.cmd.clone());
                            }
                            if !btn.menu.is_empty() {
                                ui.push_id((tab_title, &btn.cmd, idx, "sdd"), |ui| {
                                    let dd = ui.menu_button(RichText::new("v").size(10.0), |ui| {
                                        self.render_split_menu(
                                            ui,
                                            &btn.menu,
                                            mode,
                                            tokens.text,
                                            clicked,
                                        );
                                    });
                                    let more_lbl = format!("More options for {label}");
                                    dd.response.widget_info({
                                        let lbl = more_lbl.clone();
                                        move || WidgetInfo::labeled(Role::Button, true, lbl.clone())
                                    });
                                    dd.response.on_hover_text(more_lbl);
                                });
                            }
                        });
                    }
                });
            }
        });
    }

    fn render_split_menu(
        &self,
        ui: &mut Ui,
        items: &[String],
        mode: UserMode,
        text_col: Color32,
        clicked: &mut Option<String>,
    ) {
        for sub_id in items {
            let cmd_meta = commands_catalog::find_command(sub_id);
            let reason = cmd_meta.and_then(|c| disabled_reason(mode, c.min_mode));
            let label = cmd_meta
                .map(|c| c.label.as_str())
                .unwrap_or(sub_id.as_str());
            let is_active = self.active_tool_cmd.as_deref() == Some(sub_id.as_str())
                || self.checked_commands.contains(sub_id.as_str());
            let icon_name = if is_active {
                "circle-check"
            } else {
                icons::command_icon_name(sub_id).unwrap_or("point")
            };
            let tint = if is_active {
                ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx())).accent
            } else {
                text_col
            };
            let shortcut = cmd_meta.map(|c| c.shortcut.as_str()).unwrap_or("");
            let resp = ui
                .add_enabled_ui(reason.is_none(), |ui| {
                    icons::menu_row_button(
                        ui, icon_name, ICON_S, label, shortcut, tint, 180.0, is_active,
                    )
                })
                .inner;
            if let Some(r) = reason {
                resp.on_disabled_hover_text(r);
            } else if resp.clicked() {
                *clicked = Some(sub_id.clone());
                ui.close();
            }
        }
    }
}

/// Bottom telemetry status bar matching Python `mainwindow.py` status bar:
/// transient message on the left + 6 right-hand SVG-icon chips with narrow auto-hide.
#[derive(Debug, Clone)]
pub struct StatusBar {
    pub message: String,
    pub motion_state: String,
    pub follower_state: String,
    pub laser_state: String,
    pub head_xyz_mm: [f64; 3],
    pub speed_mm_s: f64,
    pub cursor_xy_mm: Option<[f64; 2]>,
    pub rtl: bool,
    pub length_unit: String,
    pub speed_unit: String,
    pub supports_height_follower: bool,
    pub has_z_axis: bool,
    pub active_machine_tag: String,
}

impl Default for StatusBar {
    fn default() -> Self {
        Self {
            message: "Ready".to_string(),
            motion_state: "IDLE".to_string(),
            follower_state: "OFF".to_string(),
            laser_state: "OFF".to_string(),
            head_xyz_mm: [0.0, 0.0, 0.0],
            speed_mm_s: 0.0,
            cursor_xy_mm: Some([0.0, 0.0]),
            rtl: false,
            length_unit: "mm".to_string(),
            speed_unit: "mm/s".to_string(),
            supports_height_follower: true,
            has_z_axis: true,
            active_machine_tag: String::new(),
        }
    }
}

impl StatusBar {
    pub fn set_units(&mut self, length_unit: &str, speed_unit: &str) {
        self.length_unit = length_unit.to_string();
        self.speed_unit = speed_unit.to_string();
    }

    pub fn format_coord_readout(&self, axis: &str, mm: f64) -> String {
        let unit = if self.length_unit.trim().is_empty() {
            "mm"
        } else {
            self.length_unit.as_str()
        };
        let (val, actual_unit) = match Units::convert(mm, "mm", unit) {
            Ok(v) => (v, unit),
            Err(_) => (mm, "mm"),
        };
        let decimals = length_decimals(actual_unit);
        format_machine_coord_ltr_unit(axis, val, actual_unit, decimals, self.rtl)
    }

    pub fn format_cursor_readout(&self, cx_mm: f64, cy_mm: f64) -> String {
        let unit = if self.length_unit.trim().is_empty() {
            "mm"
        } else {
            self.length_unit.as_str()
        };
        let (cx, cy, actual_unit) = match (
            Units::convert(cx_mm, "mm", unit),
            Units::convert(cy_mm, "mm", unit),
        ) {
            (Ok(x), Ok(y)) => (x, y, unit),
            _ => (cx_mm, cy_mm, "mm"),
        };
        let dec = length_decimals(actual_unit);
        format!("Cursor: {cx:.dec$}, {cy:.dec$} {actual_unit}")
    }

    pub fn format_speed_readout(&self) -> String {
        let unit = if self.speed_unit.trim().is_empty() {
            "mm/s"
        } else {
            self.speed_unit.as_str()
        };
        let (val, actual_unit) = match Units::convert(self.speed_mm_s, "mm/s", unit) {
            Ok(v) => (v, unit),
            Err(_) => (self.speed_mm_s, "mm/s"),
        };
        let dec = match actual_unit {
            "mm/s" | "mm/min" => 0,
            "in/min" => 1,
            "in/s" => 2,
            _ => 1,
        };
        format!("{val:.dec$} {actual_unit}")
    }

    pub fn show(&self, ui: &mut egui::Ui) {
        if !self.length_unit.trim().is_empty() {
            ui.ctx().data_mut(|d| {
                d.insert_temp(
                    egui::Id::unique("rslaser_live_length_unit"),
                    self.length_unit.clone(),
                );
            });
        }
        let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
        let w = ui.available_width();
        let show_cursor = w >= 900.0;
        let show_speed = w >= 760.0;
        let show_follower = w >= 640.0 && self.supports_height_follower;
        let show_laser = w >= 560.0;

        let cursor_unit = if self.length_unit.trim().is_empty() {
            "mm"
        } else {
            self.length_unit.as_str()
        };
        let cursor_text = match self.cursor_xy_mm {
            Some([cx, cy]) => self.format_cursor_readout(cx, cy),
            None => format!("Cursor: — , — {cursor_unit}"),
        };

        let xyz_est = if self.has_z_axis {
            216.0_f32
        } else {
            148.0_f32
        };
        let mut right_est = xyz_est + 96.0; // XYZ(or XY) + MC
        if show_cursor {
            right_est += 188.0;
        }
        if show_speed {
            right_est += 100.0;
        }
        if show_laser {
            right_est += 104.0;
        }
        if show_follower {
            right_est += 80.0;
        }

        egui::Frame::new()
            .fill(tokens.window)
            .stroke(Stroke::new(1.0, tokens.border))
            .inner_margin(Margin::symmetric(8, 0))
            .show(ui, |ui| {
                let inner_w = ui.available_width();
                ui.allocate_ui_with_layout(
                    vec2(inner_w, 24.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing = vec2(SP2, 0.0);
                        let msg = if self.message.is_empty() {
                            "Ready"
                        } else {
                            self.message.as_str()
                        };
                        let left_w = (inner_w - right_est - 12.0).max(60.0);
                        ui.allocate_ui_with_layout(
                            vec2(left_w, 24.0),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                if !self.active_machine_tag.trim().is_empty() && w >= 520.0 {
                                    ui.label(
                                        RichText::new(self.active_machine_tag.trim())
                                            .small()
                                            .strong()
                                            .color(tokens.text),
                                    );
                                    ui.separator();
                                }
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(msg).small().color(tokens.muted),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(msg);
                            },
                        );

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing = vec2(10.0, 0.0);

                            if show_cursor {
                                ui.allocate_ui_with_layout(
                                    vec2(160.0, 24.0),
                                    Layout::right_to_left(Align::Center),
                                    |ui| {
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&cursor_text)
                                                    .monospace()
                                                    .small()
                                                    .color(tokens.text),
                                            )
                                            .truncate(),
                                        );
                                    },
                                );
                                icons::show_icon(ui, "crosshair", 14.0, tokens.muted);
                                ui.separator();
                            }

                            // Machine XYZ/XY coordinates (strictly LTR isolated in RTL languages)
                            let y_str = self.format_coord_readout("Y", self.head_xyz_mm[1]);
                            let x_str = self.format_coord_readout("X", self.head_xyz_mm[0]);
                            let coords_text = if self.has_z_axis {
                                let z_str = self.format_coord_readout("Z", self.head_xyz_mm[2]);
                                format!("{x_str}  {y_str}  {z_str}")
                            } else {
                                format!("{x_str}  {y_str}")
                            };
                            ui.label(
                                RichText::new(coords_text)
                                    .monospace()
                                    .small()
                                    .color(tokens.text),
                            );

                            if show_speed {
                                ui.separator();
                                ui.label(
                                    RichText::new(self.format_speed_readout())
                                        .monospace()
                                        .small()
                                        .color(tokens.muted),
                                );
                                icons::show_icon(ui, "gauge", 14.0, tokens.muted);
                            }

                            if show_laser {
                                ui.separator();
                                ui.label(
                                    RichText::new(format!("LASER: {}", self.laser_state))
                                        .small()
                                        .color(tokens.text),
                                );
                                let icon_name = if self.laser_state.eq_ignore_ascii_case("on")
                                    || self.laser_state.eq_ignore_ascii_case("armed")
                                {
                                    "bolt"
                                } else {
                                    "bolt-off"
                                };
                                icons::show_icon(ui, icon_name, 14.0, tokens.muted);
                            }

                            if show_follower {
                                ui.separator();
                                ui.label(
                                    RichText::new(format!("ZF: {}", self.follower_state))
                                        .small()
                                        .color(tokens.text),
                                );
                                icons::show_icon(ui, "arrow-autofit-height", 14.0, tokens.muted);
                            }

                            ui.separator();
                            ui.label(
                                RichText::new(format!("MC: {}", self.motion_state))
                                    .small()
                                    .strong()
                                    .color(tokens.text),
                            );
                            let mc_icon = match self.motion_state.to_ascii_uppercase().as_str() {
                                "RUN" | "RUNNING" => "player-play",
                                "HOLD" | "PAUSED" => "player-pause",
                                "ALARM" | "FAULT" => "alert-triangle",
                                _ => "circle-dot",
                            };
                            icons::show_icon(ui, mc_icon, 14.0, tokens.muted);
                        });
                    },
                );
            });
    }
}

/// Optional dismissible notice strip rendered above the `RunBar` when kept settings exist.
#[derive(Debug, Clone, Default)]
pub struct KeptNotice {
    pub text: String,
    pub dismissed: bool,
}

impl KeptNotice {
    pub fn show(&mut self, ui: &mut egui::Ui) -> bool {
        if self.text.is_empty() || self.dismissed {
            return false;
        }
        let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
        let mut clicked = false;
        egui::Frame::new()
            .fill(tokens.info_fill)
            .stroke(Stroke::new(1.0, tokens.info))
            .inner_margin(Margin::symmetric(10, 4))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    icons::show_icon(ui, "info-circle", ICON_S, tokens.on_info);
                    ui.label(RichText::new(&self.text).small().color(tokens.on_info));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.small_button("Dismiss").clicked() {
                            self.dismissed = true;
                            clicked = true;
                        }
                    });
                });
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
    pub toolbar: WorkspaceToolbar,
    pub ribbon: ClassicRibbon,
    pub status_bar: StatusBar,
    pub palette: CommandPalette,
    pub kept_notice: KeptNotice,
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
                ..Default::default()
            },
            top_bar: TopBar {
                title: "rslaser".to_string(),
                use_classic_ribbon: false,
                dirty: false,
                ..Default::default()
            },
            rail: WorkspaceRail::default(),
            toolbar: WorkspaceToolbar::default(),
            ribbon: ClassicRibbon {
                visible: false,
                active_tab: 0,
                tabs: commands_catalog::ribbon_tabs(),
                ..Default::default()
            },
            status_bar: StatusBar::default(),
            palette: CommandPalette::default(),
            kept_notice: KeptNotice::default(),
        }
    }
}

fn format_bed_for_live_unit(ctx: &egui::Context, raw_bed: &str) -> String {
    let trimmed = raw_bed.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let is_imperial = ctx
        .data(|d| d.get_temp::<String>(egui::Id::unique("rslaser_live_length_unit")))
        .is_some_and(|u| u.eq_ignore_ascii_case("in"));
    if !is_imperial {
        return trimmed.to_string();
    }
    if let Some(dims) = trimmed.strip_suffix("mm").map(str::trim) {
        let parts: Vec<&str> = dims.split(['×', 'x', 'X']).map(str::trim).collect();
        if parts.len() == 2
            && let (Ok(w_mm), Ok(h_mm)) = (parts[0].parse::<f64>(), parts[1].parse::<f64>())
        {
            return format!("{:.2}×{:.2} in", w_mm / 25.4, h_mm / 25.4);
        }
    }
    trimmed.to_string()
}

fn length_decimals(unit: &str) -> usize {
    match unit {
        "in" => 3,
        "ft" => 4,
        "m" => 4,
        "cm" => 2,
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_bar_converts_metric_and_imperial_units_accurately() {
        let mut sb = StatusBar {
            head_xyz_mm: [25.4, -50.8, 0.0],
            speed_mm_s: 50.0,
            cursor_xy_mm: Some([25.4, 12.7]),
            ..Default::default()
        };
        assert_eq!(sb.format_coord_readout("X", 25.4), "X: +25.4 mm");
        assert_eq!(sb.format_speed_readout(), "50 mm/s");
        assert_eq!(
            sb.format_cursor_readout(25.4, 12.7),
            "Cursor: 25.4, 12.7 mm"
        );

        sb.set_units("in", "mm/min");
        assert_eq!(sb.format_coord_readout("X", 25.4), "X: +1.000 in");
        assert_eq!(sb.format_speed_readout(), "3000 mm/min");
        assert_eq!(
            sb.format_cursor_readout(25.4, 12.7),
            "Cursor: 1.000, 0.500 in"
        );

        sb.set_units("in", "in/min");
        assert_eq!(sb.format_speed_readout(), "118.1 in/min");

        sb.rtl = true;
        let x_rtl = sb.format_coord_readout("X", -25.4);
        assert!(x_rtl.starts_with("\u{200E}\u{2066}") && x_rtl.ends_with("\u{2069}\u{200E}"));
        assert!(x_rtl.contains("X: -1.000 in"));
    }
}
