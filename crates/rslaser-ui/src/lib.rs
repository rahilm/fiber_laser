//! `rslaser-ui`: pure-Rust `egui` / `eframe 0.38` operator shell for `rslaser`,
//! featuring ISA-101 safety chrome, global `Esc`/`F12` emergency halt, `Space` one-way
//! hold, `JogPad` 100 ms dead-man keepalive, `HoldToFireButton` 0.5 s hold, all 350
//! cataloged commands, 6 workspaces, Classic Ribbon, `DockPolicy` half-screen folding,
//! 4 themes + Okabe-Ito, live 11-language + RTL i18n with LTR-isolated XYZ readouts,
//! and headless `egui_kittest` support.

pub mod app;
pub mod commands_catalog;
pub mod design_ui;
pub mod dialogs_wizards;
pub mod file_dialog;
pub mod icons;
pub mod native_menu;
pub mod nest_orders_report_ui;
pub mod plugin_host_ui;
pub mod process_ui;
pub mod run_machine_ui;
pub mod safety_chrome;
pub mod shell;
pub mod widgets;
pub mod workspaces;

pub use app::{AppConfig, RslaserApp, default_app_data_dir, load_app_window_icon};
pub use commands_catalog::{
    CatalogCommand, CatalogIntegrityReport, CommandPlacement, EXPECTED_COMMAND_COUNT,
    EXPECTED_RIBBON_TABS, FileMenuItem, RibbonButtonSpec, RibbonTabSpec, all_commands, file_menu,
    find_command, load_catalog_from_json, register_all_commands, ribbon_tabs,
    verify_catalog_integrity,
};
pub use dialogs_wizards::{
    ActiveModal, BitmapDialog, DialogState, HelpBrowser, ImportReviewDialog, LeadLinesAction,
    LeadLinesDialog, PluginManagerDialog, SettingsDialog, WizardDialog, WizardKind,
};
pub use file_dialog::{FileBrowserModal, FileDialogController, FileDialogMode, FileFilter};
pub use native_menu::{NativeMenuController, NativeMenuEvent, NativeMenuSyncState};
pub use plugin_host_ui::{
    AppPendantBridge, AppPendantSink, PluginHostUiState, PluginUiAction,
    build_pendant_machine_status, create_ephemeral_plugins_dir, create_ephemeral_secret_store,
    default_config_dir, default_plugins_dir, open_persistent_secret_store, permissions_summary,
    render_plugin_manager_modal, render_plugin_panel_inline, render_plugin_workspace_modal,
    show_slot_contribution_pill,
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
    DesignWorkspace, MachineConnectionView, MachineWorkspace, NestWorkspace, ProcessWorkspace,
    ReportWorkspace, RunWorkspace, WorkspaceId, WorkspacesState,
};
