use clap::Parser;
use rslaser_services::usermodes::UserMode;
use rslaser_ui::{
    AppConfig, AppTheme, RslaserApp, WorkspaceId, all_commands, default_app_data_dir,
    is_half_screen_folded, load_app_window_icon, ribbon_tabs,
};

#[derive(Debug, Parser)]
#[command(name = "rslaser", version, about = "Pure-Rust rslaser operator GUI")]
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
    /// Persistent data directory for config.toml, technology DB, orders, remnants, queue, and reports
    #[arg(long)]
    data_dir: Option<std::path::PathBuf>,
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
    let secret_store = rslaser_ui::open_persistent_secret_store();
    let plugins_dir = rslaser_ui::default_plugins_dir();
    let data_dir = if args.data_dir.is_none() && !args.smoke_test {
        let dir = default_app_data_dir();
        let _ = std::fs::create_dir_all(&dir);
        Some(dir)
    } else {
        args.data_dir
    };
    let cfg = AppConfig {
        language: args.lang,
        rtl_override: args.rtl,
        theme: parse_theme(&args.theme),
        user_mode: UserMode::parse(&args.mode),
        use_classic_ribbon: args.classic,
        simulator_mode,
        demo_mode: args.demo,
        data_dir,
        plugins_dir: Some(plugins_dir),
        secret_store: Some(secret_store),
        restore_enabled_plugins: !args.smoke_test,
        enable_native_os_dialogs: !args.smoke_test,
        ..AppConfig::default()
    };

    if args.smoke_test {
        let mut app = RslaserApp::new(cfg).with_laser_off(args.laser_off);
        let cmds = all_commands();
        assert_eq!(cmds.len(), 350, "expected 350 cataloged commands");
        assert_eq!(ribbon_tabs().len(), 12, "expected 12 Classic Ribbon tabs");
        assert!(is_half_screen_folded(683.0, 875.0));
        for ws in WorkspaceId::ALL {
            app.set_workspace(ws);
        }
        println!(
            "rslaser smoke-test OK: {} commands, {} ribbon tabs, {} workspaces, mode={}",
            cmds.len(),
            ribbon_tabs().len(),
            WorkspaceId::ALL.len(),
            app.shell.user_mode.as_str()
        );
        return Ok(());
    }

    let laser_off = args.laser_off;
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("rslaser")
        .with_app_id("io.github.rslaser")
        .with_inner_size([1440.0, 900.0])
        .with_min_inner_size([683.0, 540.0]);
    if let Some(icon) = load_app_window_icon() {
        viewport = viewport.with_icon(std::sync::Arc::new(icon));
    }
    let options = eframe::NativeOptions {
        viewport,
        ..eframe::NativeOptions::default()
    };
    eframe::run_native(
        "rslaser",
        options,
        Box::new(move |cc| {
            let mut app = RslaserApp::new(cfg.clone()).with_laser_off(laser_off);
            rslaser_ui::apply_theme(&cc.egui_ctx, app.shell.theme);
            app.set_language(cfg.language.clone(), cfg.rtl_override);
            app.install_native_macos_menu();
            Ok(Box::new(app))
        }),
    )
}
