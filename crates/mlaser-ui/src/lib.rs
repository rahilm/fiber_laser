//! `mlaser-ui`: pure-Rust `egui` / `eframe 0.38` operator shell for `mlaser`,
//! featuring ISA-101 safety chrome, global `Esc`/`F12` emergency halt, `Space` one-way
//! hold, `JogPad` 100 ms dead-man keepalive, `HoldToFireButton` 0.5 s hold, all 350
//! cataloged commands, 6 workspaces, Classic Ribbon, `DockPolicy` half-screen folding,
//! 4 themes + Okabe-Ito, live 11-language + RTL i18n with LTR-isolated XYZ readouts,
//! and headless `egui_kittest` support.

pub mod app;
pub mod commands_catalog;
pub mod dialogs_wizards;
pub mod gamepad_ui;
pub mod onshape_ui;
pub mod safety_chrome;
pub mod shell;
pub mod widgets;
pub mod workspaces;

pub use app::{AppConfig, MlaserApp};
pub use commands_catalog::{
    CatalogCommand, CatalogIntegrityReport, CommandPlacement, EXPECTED_COMMAND_COUNT,
    EXPECTED_RIBBON_TABS, FileMenuItem, RibbonButtonSpec, RibbonTabSpec, all_commands, file_menu,
    find_command, load_catalog_from_json, register_all_commands, ribbon_tabs,
    verify_catalog_integrity,
};
pub use dialogs_wizards::{
    ActiveModal, BitmapDialog, DialogState, HelpBrowser, ImportReviewDialog, PluginManagerAction,
    PluginManagerDialog, SettingsDialog, WizardDialog, WizardKind,
};
pub use gamepad_ui::{
    AppGamepadControlSink, AppSafetyBridge, interlock_colors, show_gamepad_body,
    show_gamepad_inline_panel, show_gamepad_modal, show_mpg_status_pill,
};
pub use onshape_ui::{
    OnshapeUiAction, OnshapeUiState, create_ephemeral_secret_store, default_config_dir,
    draw_clean_profile_preview, open_persistent_onshape_stores,
};
pub use safety_chrome::{
    BannerTone, GLOBAL_HALT_KEYS, HOLD_TO_FIRE_SECS, HoldToFireButton, JOG_KEEPALIVE_MS,
    JogDirection, JogPad, MotionKeyGuard, RUN_BAR_HEIGHT_PX, RunBar, RunBarAction,
    SafetyChromeEvent, SafetyChromeState, StateBanner,
};
pub use shell::{
    AppTheme, CANVAS_COMFORT, CANVAS_FOLD, CANVAS_MIN, ClassicRibbon, CommandPalette,
    DockFoldState, DockPolicy, MENU_NAMES, MenuBar, ShellState, TopBar, WorkspaceRail, apply_theme,
    format_machine_coord_ltr, is_half_screen_folded, okabe_ito_palette,
};
pub use widgets::{
    CurvePlot, DayBar, DayChart, InheritedField, LeadDiagram, OutlineNode, OutlineView, PartList,
    PartRow, QuantityInput, RunCanvas, SheetView, TechForm, TechParamEntry, ValueSourceTag,
};
pub use workspaces::{
    DesignWorkspace, MachineWorkspace, NestWorkspace, ProcessWorkspace, ReportWorkspace,
    RunWorkspace, WorkspaceId, WorkspacesState,
};
