use anyhow::Result;
use clap::Parser;
use rslaser_parity::{ParityContext, run_suite, summarize, write_report};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "rslaser-parity",
    about = "Pure-Rust Wine DLL & captured MainApp.exe parity verification suite"
)]
struct Args {
    /// Path to the read-only `parity/` directory.
    #[arg(long)]
    parity_dir: Option<PathBuf>,
    /// Output directory for `results.json` and `RUST_WINE_PARITY_REPORT.md`.
    #[arg(long)]
    out_dir: Option<PathBuf>,
    /// Optional subset of areas to run (default: all).
    #[arg(long, value_delimiter = ',')]
    areas: Vec<String>,
    /// Skip live Wine harness execution (app-level checks only).
    #[arg(long)]
    skip_wine: bool,
}

fn main() -> Result<()> {
    let args = Args::parse();
    let parity_dir = args
        .parity_dir
        .unwrap_or_else(ParityContext::default_parity_dir);
    let out_dir = args.out_dir.unwrap_or_else(ParityContext::default_out_dir);
    let mut ctx = ParityContext::new(parity_dir, args.skip_wine);
    let (results, timing) = run_suite(&mut ctx, &args.areas);
    let (total, _) = summarize(&results);
    let (json_path, md_path) = write_report(&out_dir, &results, &timing)?;
    println!(
        "{} -> {} & {}",
        serde_json::to_string(&total)?,
        json_path.display(),
        md_path.display()
    );
    Ok(())
}
