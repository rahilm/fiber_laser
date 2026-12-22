use clap::Parser;
use mlaser_services::usermodes::UserMode;
use mlaser_ui::{
    AppConfig, AppTheme, MlaserApp, WorkspaceId, all_commands, is_half_screen_folded, ribbon_tabs,
};

#[derive(Debug, Parser)]
#[command(name = "mlaser", version, about = "Pure-Rust mlaser operator GUI")]
struct Args {
    /// Launch with demo geometry loaded in simulator mode
    #[arg(long)]
    demo: bool,
    /// Use in-process card simulator backend
    #[arg(long, default_value_t = true)]
    sim: bool,
    /// Use fake controller stub backend
    #[arg(long)]
    fake: bool,
    /// Connect to real hardware motion controller
    #[arg(long)]
    real: bool,
    /// Force laser emission locked off for safe testing
    #[arg(long)]
    laser_off: bool,
    /// Show the 12-tab Classic Ribbon toolbar
    #[arg(long, alias = "classic-ribbon")]
    classic: bool,
    /// Starting user mode: operator, engineer, or service
    #[arg(long, default_value = "engineer")]
    mode: String,
    /// UI theme: light, dark, high_contrast, or system
    #[arg(long, default_value = "dark")]
    theme: String,
    /// UI language code (en, zh, ru, de, es, pt, fr, it, pl, vi, tr)
    #[arg(long, default_value = "en")]
    lang: String,
    /// Force RTL layout (keeping machine XYZ strictly LTR)
    #[arg(long)]
    rtl: bool,
    /// Run headless self-check verifying 350 commands, 6 workspaces, 12 ribbon tabs, and exit 0
    #[arg(long)]
    smoke_test: bool,
}

fn parse_theme(s: &str) -> AppTheme {
    match s.trim().to_ascii_lowercase().as_str() {
        "light" => AppTheme::Light,
        "high_contrast" | "high-contrast" | "hc" => AppTheme::HighContrast,
        "system" => AppTheme::System,
        _ => AppTheme::Dark,
    }
}

fn main() -> eframe::Result<()> {
    let args = Args::parse();
    let simulator_mode = if args.real {
        false
    } else {
        args.sim || args.demo || args.fake
    };
    let (secret_store, config_service, cfg_path) = mlaser_ui::open_persistent_onshape_stores();
    let cfg = AppConfig {
        language: args.lang,
        rtl_override: args.rtl,
        theme: parse_theme(&args.theme),
        user_mode: UserMode::parse(&args.mode),
        use_classic_ribbon: args.classic,
        simulator_mode,
        secret_store: Some(secret_store),
        config_service: Some(config_service),
        onshape_config_path: Some(cfg_path),
        start_native_gamepad: !args.smoke_test,
        ..AppConfig::default()
    };

    if args.smoke_test {
        let mut app = MlaserApp::new(cfg).with_laser_off(args.laser_off);
        let cmds = all_commands();
        assert_eq!(cmds.len(), 350, "expected 350 cataloged commands");
        assert_eq!(ribbon_tabs().len(), 12, "expected 12 Classic Ribbon tabs");
        assert!(is_half_screen_folded(683.0, 875.0));
        for ws in WorkspaceId::ALL {
            app.set_workspace(ws);
        }
        println!(
            "mlaser smoke-test OK: {} commands, {} ribbon tabs, {} workspaces, mode={}",
            cmds.len(),
            ribbon_tabs().len(),
            WorkspaceId::ALL.len(),
            app.shell.user_mode.as_str()
        );
        return Ok(());
    }

    let laser_off = args.laser_off;
    let options = eframe::NativeOptions::default();
    eframe::run_native(
        "mlaser",
        options,
        Box::new(move |cc| {
            let mut app = MlaserApp::new(cfg.clone()).with_laser_off(laser_off);
            mlaser_ui::apply_theme(&cc.egui_ctx, app.shell.theme);
            app.set_language(cfg.language.clone(), cfg.rtl_override);
            Ok(Box::new(app))
        }),
    )
}
