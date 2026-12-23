//! `clap` CLI definition, structured `--json` envelope, and deterministic exit codes `0..6`.
//!
//! Safety: zero controller, socket, UDP, serial, or HID handles live in this crate.

use clap::{Parser, Subcommand};
use rslaser_cam_nc::cam::{CamParams, build_toolpath};
use rslaser_cam_nc::motion::{MotionConfig, simulate};
use rslaser_cam_nc::nc::{Machine, ProcessConfig, compile_job};
use rslaser_diag_report::bundle::{BundleSources, write_bundle};
use rslaser_formats_cad::chf::{dumps_chf, load_chf};
use rslaser_formats_cad::project::{Project, load_project, save_project_bytes};
use rslaser_io::{
    DxfImportOptions, SvgImportOptions, document_to_gcode, import_dxf, import_svg, parse_gcode,
};
use rslaser_model::{Document, LayerParams, Segment};
use rslaser_nest::apply::apply_nest_result;
use rslaser_nest::jagua_engine::nest_jagua;
use rslaser_nest::project::dumps_nestproj;
use rslaser_nest::{NestJob, NestOptions, NestPart, NestSheet};
use rslaser_services::costing::{CostInput, CostRates, estimate_cost};
use rslaser_services::intake::{IntakeError, IntakeStore};
use rslaser_services::plugin_manager::PluginManager;
use rslaser_services::queue::JobQueue;
use rslaser_services::repair::{FindingKind, RepairOptions, analyze};
use rslaser_services::wasm_plugins::{load_verifying_key_file, verify_rsplugin_zip};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

pub const EXIT_OK: i32 = 0;
pub const EXIT_CHECK: i32 = 1;
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_INPUT: i32 = 3;
pub const EXIT_FAILED: i32 = 4;
pub const EXIT_OUTPUT: i32 = 5;
pub const EXIT_REFUSED: i32 = 6;

const CHF_WRITE_VERSION: i32 = 9;
const MAX_QUEUE_FILE_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Debug, Clone, Parser)]
#[command(
    name = "rslaser-cli",
    version,
    about = "Headless rslaser CAD/CAM automation CLI"
)]
pub struct Cli {
    /// Emit machine-readable JSON envelope (canonical metric units).
    #[arg(long, global = true)]
    pub json: bool,

    /// Optional path to config JSON file.
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,

    /// Display unit system for text output (`metric` or `imperial`).
    #[arg(long, global = true, default_value = "metric")]
    pub units: String,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Clone, Subcommand)]
pub enum Command {
    /// Compile a drawing into toolpaths/frames and report job metrics.
    Compile {
        file: PathBuf,
        #[arg(long)]
        tech: Option<String>,
        #[arg(long)]
        frames: Option<PathBuf>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Estimate cut time, length, pierces, and cost card.
    Estimate {
        file: PathBuf,
        #[arg(long)]
        tech: Option<String>,
    },
    /// Nest parts onto sheets and report utilisation and unplaced parts.
    Nest {
        files: Vec<PathBuf>,
        #[arg(long, default_value_t = 3000.0)]
        sheet_width: f64,
        #[arg(long, default_value_t = 1500.0)]
        sheet_height: f64,
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Run geometry & pre-flight checks on a drawing (exit 1 when check fails).
    Validate {
        file: PathBuf,
        #[arg(long)]
        strict: bool,
    },
    /// Convert a drawing between supported formats (.dxf, .svg, .chf, .rsz, .gcode).
    Convert { input: PathBuf, output: PathBuf },
    /// Manage the operator-approval intake queue.
    Queue {
        #[command(subcommand)]
        action: QueueCommand,
    },
    /// Inspect, verify, and install sandboxed `.rsplugin` packages.
    Plugin {
        #[command(subcommand)]
        action: PluginCommand,
    },
    /// Build a redacted, offline diagnostic bundle ZIP.
    DiagBundle {
        output: PathBuf,
        #[arg(long)]
        include_drawing: Option<PathBuf>,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum QueueCommand {
    Add {
        file: PathBuf,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        intake_dir: Option<PathBuf>,
    },
    List {
        #[arg(long)]
        intake_dir: Option<PathBuf>,
    },
}

#[derive(Debug, Clone, Subcommand)]
pub enum PluginCommand {
    /// List installed add-ons in `plugins_dir`.
    List {
        #[arg(long = "plugins-dir", alias = "plugin-dir")]
        plugins_dir: Option<PathBuf>,
    },
    /// Verify a `.rsplugin` archive's manifest, integrity, and optional Ed25519 signature.
    Verify {
        package: PathBuf,
        #[arg(long)]
        pubkey: Option<PathBuf>,
    },
    /// Refresh and display compatible add-ons from configured repository index URL(s).
    Catalog {
        #[arg(long)]
        repo: Option<String>,
        #[arg(long = "plugins-dir", alias = "plugin-dir")]
        plugins_dir: Option<PathBuf>,
    },
    /// Install an add-on from a local `.rsplugin` file or repository plugin ID.
    Install {
        target: String,
        #[arg(long)]
        repo: Option<String>,
        #[arg(long = "plugins-dir", alias = "plugin-dir")]
        plugins_dir: Option<PathBuf>,
    },
    /// Enable an installed add-on.
    Enable {
        id: String,
        #[arg(long = "plugins-dir", alias = "plugin-dir")]
        plugins_dir: Option<PathBuf>,
    },
    /// Disable an installed add-on.
    Disable {
        id: String,
        #[arg(long = "plugins-dir", alias = "plugin-dir")]
        plugins_dir: Option<PathBuf>,
    },
    /// Uninstall an installed add-on and delete its extracted files.
    Uninstall {
        id: String,
        #[arg(long = "plugins-dir", alias = "plugin-dir")]
        plugins_dir: Option<PathBuf>,
    },
}

/// Stable JSON envelope emitted by `rslaser-cli --json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CliEnvelope {
    pub ok: bool,
    pub command: String,
    pub exit_code: i32,
    pub data: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
}

/// Outcome returned by [`run_cli`] without calling `std::process::exit`.
#[derive(Debug, Clone, PartialEq)]
pub struct CliOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
    pub envelope: Option<CliEnvelope>,
}

struct CliErr {
    exit_code: i32,
    code: &'static str,
    message: String,
}

impl CliErr {
    fn new(exit_code: i32, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            exit_code,
            code,
            message: message.into(),
        }
    }
}

pub fn parse_cli<I, T>(args: I) -> Result<Cli, clap::Error>
where
    I: IntoIterator<Item = T>,
    T: Into<std::ffi::OsString> + Clone,
{
    Cli::try_parse_from(args)
}

fn command_name(cmd: &Command) -> &'static str {
    match cmd {
        Command::Compile { .. } => "compile",
        Command::Estimate { .. } => "estimate",
        Command::Nest { .. } => "nest",
        Command::Validate { .. } => "validate",
        Command::Convert { .. } => "convert",
        Command::Queue { action } => match action {
            QueueCommand::Add { .. } => "queue add",
            QueueCommand::List { .. } => "queue list",
        },
        Command::Plugin { action } => match action {
            PluginCommand::List { .. } => "plugin list",
            PluginCommand::Verify { .. } => "plugin verify",
            PluginCommand::Catalog { .. } => "plugin catalog",
            PluginCommand::Install { .. } => "plugin install",
            PluginCommand::Enable { .. } => "plugin enable",
            PluginCommand::Disable { .. } => "plugin disable",
            PluginCommand::Uninstall { .. } => "plugin uninstall",
        },
        Command::DiagBundle { .. } => "diag-bundle",
    }
}

fn guess_command_from_args(args: &[&str]) -> String {
    for &arg in args.iter().skip(1) {
        if !arg.starts_with('-') {
            return arg.to_string();
        }
    }
    String::new()
}

fn make_output(
    command: &str,
    exit_code: i32,
    data: Value,
    text: String,
    err: Option<(&str, String)>,
    as_json: bool,
) -> CliOutput {
    let ok = exit_code == EXIT_OK;
    let envelope = CliEnvelope {
        ok,
        command: command.to_string(),
        exit_code,
        data,
        error: err.as_ref().map(|(_, m)| m.clone()),
        error_code: err.as_ref().map(|(c, _)| (*c).to_string()),
    };
    if as_json {
        let mut stdout = serde_json::to_string(&envelope).unwrap_or_else(|_| "{}".into());
        stdout.push('\n');
        CliOutput {
            exit_code,
            stdout,
            stderr: String::new(),
            envelope: Some(envelope),
        }
    } else if let Some((_, msg)) = err {
        CliOutput {
            exit_code,
            stdout: String::new(),
            stderr: format!("rslaser-cli: {msg}\n"),
            envelope: Some(envelope),
        }
    } else {
        let mut stdout = text;
        if !stdout.ends_with('\n') {
            stdout.push('\n');
        }
        CliOutput {
            exit_code,
            stdout,
            stderr: String::new(),
            envelope: Some(envelope),
        }
    }
}

fn ext_lower(path: &Path) -> String {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

fn doc_ensure_layers(doc: &mut Document) {
    if doc.layers.is_empty() {
        doc.layers.insert(1, LayerParams::new(1));
    }
    for part in &mut doc.parts {
        let layer_id = part.craft.layer;
        doc.layers
            .entry(layer_id)
            .or_insert_with(|| LayerParams::new(layer_id));
    }
}

fn doc_counts(doc: &Document) -> (usize, usize) {
    let parts = doc.parts.len();
    let contours = doc.parts.iter().map(|p| p.contours.len()).sum();
    (parts, contours)
}

fn doc_bounds_json(doc: &Document) -> Value {
    let b = doc.bbox();
    if b.is_empty() {
        Value::Null
    } else {
        json!([b.min_x(), b.min_y(), b.max_x(), b.max_y()])
    }
}

fn fmt_len(mm: f64, units: &str) -> String {
    if units.eq_ignore_ascii_case("imperial") {
        format!("{:.3} in", mm / 25.4)
    } else {
        format!("{mm:.2} mm")
    }
}

fn load_document(path: &Path) -> Result<Document, CliErr> {
    if !path.is_file() {
        return Err(CliErr::new(
            EXIT_INPUT,
            "not_found",
            format!("{}: file not found", path.display()),
        ));
    }
    let ext = ext_lower(path);
    let mut doc = match ext.as_str() {
        "dxf" => import_dxf(path, &DxfImportOptions::default()).map_err(|e| {
            CliErr::new(EXIT_INPUT, "dxf_error", format!("{}: {e}", path.display()))
        })?,
        "svg" => import_svg(path, &SvgImportOptions::default()).map_err(|e| {
            CliErr::new(EXIT_INPUT, "svg_error", format!("{}: {e}", path.display()))
        })?,
        "gcode" | "nc" | "tap" | "cnc" => {
            let text = std::fs::read_to_string(path).map_err(|e| {
                CliErr::new(EXIT_INPUT, "unreadable", format!("{}: {e}", path.display()))
            })?;
            parse_gcode(&text).map_err(|e| {
                CliErr::new(
                    EXIT_INPUT,
                    "gcode_error",
                    format!("{}: {e}", path.display()),
                )
            })?
        }
        "chf" => load_chf(path).map_err(|e| {
            CliErr::new(EXIT_INPUT, "chf_error", format!("{}: {e}", path.display()))
        })?,
        "rsz" => load_project(path).map(|p| p.document).map_err(|e| {
            CliErr::new(EXIT_INPUT, "rsz_error", format!("{}: {e}", path.display()))
        })?,
        other => {
            return Err(CliErr::new(
                EXIT_INPUT,
                "unsupported_format",
                format!("{}: unsupported input format '.{other}'", path.display()),
            ));
        }
    };
    doc_ensure_layers(&mut doc);
    Ok(doc)
}

fn export_doc_dxf(doc: &Document) -> String {
    let b = doc.bbox();
    let (x0, y0, x1, y1) = if b.is_empty() {
        (0.0, 0.0, 0.0, 0.0)
    } else {
        (b.min_x(), b.min_y(), b.max_x(), b.max_y())
    };
    let mut out = String::with_capacity(4096);
    let mut handle: u32 = 0x10;
    let mut next_h = || {
        let h = handle;
        handle += 1;
        format!("{h:X}")
    };

    out.push_str("  0\nSECTION\n  2\nHEADER\n");
    out.push_str("  9\n$ACADVER\n  1\nAC1015\n");
    out.push_str("  9\n$INSUNITS\n 70\n     4\n");
    out.push_str("  9\n$MEASUREMENT\n 70\n     1\n");
    let _ = write!(
        out,
        "  9\n$EXTMIN\n 10\n{x0:.6}\n 20\n{y0:.6}\n 30\n0.0\n  9\n$EXTMAX\n 10\n{x1:.6}\n 20\n{y1:.6}\n 30\n0.0\n"
    );
    out.push_str("  0\nENDSEC\n  0\nSECTION\n  2\nTABLES\n");
    let mut emitted_layers: BTreeSet<i32> = BTreeSet::new();
    emitted_layers.insert(0);
    for part in &doc.parts {
        for contour in &part.contours {
            if !contour.segments.is_empty() {
                emitted_layers.insert(contour.layer.unwrap_or(part.craft.layer).max(0));
            }
        }
    }
    let _ = write!(
        out,
        "  0\nTABLE\n  2\nLAYER\n  5\n{}\n100\nAcDbSymbolTable\n 70\n{:>6}\n",
        next_h(),
        emitted_layers.len()
    );
    for layer in &emitted_layers {
        let _ = write!(
            out,
            "  0\nLAYER\n  5\n{}\n100\nAcDbSymbolTableRecord\n100\nAcDbLayerTableRecord\n  2\n{layer}\n 70\n     0\n 62\n     7\n  6\nCONTINUOUS\n",
            next_h()
        );
    }
    out.push_str("  0\nENDTAB\n  0\nENDSEC\n  0\nSECTION\n  2\nENTITIES\n");

    for part in &doc.parts {
        for contour in &part.contours {
            let layer = contour.layer.unwrap_or(part.craft.layer).max(0);
            for seg in &contour.segments {
                match seg {
                    Segment::Line(l) => {
                        let _ = write!(
                            out,
                            "  0\nLINE\n  5\n{}\n100\nAcDbEntity\n  8\n{}\n100\nAcDbLine\n 10\n{:.6}\n 20\n{:.6}\n 30\n0.0\n 11\n{:.6}\n 21\n{:.6}\n 31\n0.0\n",
                            next_h(),
                            layer,
                            l.start.x,
                            l.start.y,
                            l.end.x,
                            l.end.y
                        );
                    }
                    Segment::Arc(a) => {
                        let r = a.radius();
                        if r <= 0.0 {
                            continue;
                        }
                        if a.sweep().abs() >= std::f64::consts::TAU - 1e-6 {
                            let _ = write!(
                                out,
                                "  0\nCIRCLE\n  5\n{}\n100\nAcDbEntity\n  8\n{}\n100\nAcDbCircle\n 10\n{:.6}\n 20\n{:.6}\n 30\n0.0\n 40\n{:.6}\n",
                                next_h(),
                                layer,
                                a.center.x,
                                a.center.y,
                                r
                            );
                            continue;
                        }
                        let (a0, a1) = if a.ccw {
                            (a.start_angle(), a.end_angle())
                        } else {
                            (a.end_angle(), a.start_angle())
                        };
                        let _ = write!(
                            out,
                            "  0\nARC\n  5\n{}\n100\nAcDbEntity\n  8\n{}\n100\nAcDbCircle\n 10\n{:.6}\n 20\n{:.6}\n 30\n0.0\n 40\n{:.6}\n100\nAcDbArc\n 50\n{:.6}\n 51\n{:.6}\n",
                            next_h(),
                            layer,
                            a.center.x,
                            a.center.y,
                            r,
                            a0.to_degrees().rem_euclid(360.0),
                            a1.to_degrees().rem_euclid(360.0)
                        );
                    }
                }
            }
        }
    }
    out.push_str("  0\nENDSEC\n  0\nEOF\n");
    out
}

fn export_doc_svg(doc: &Document) -> String {
    let b = doc.bbox();
    let (x0, y0, w, h) = if b.is_empty() {
        (0.0, 0.0, 100.0, 100.0)
    } else {
        (
            b.min_x(),
            b.min_y(),
            b.width().max(1.0),
            b.height().max(1.0),
        )
    };
    let mut out = String::with_capacity(4096);
    let _ = write!(
        out,
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{w:.3}mm\" height=\"{h:.3}mm\" viewBox=\"{x0:.3} {y0:.3} {w:.3} {h:.3}\">\n"
    );
    for part in &doc.parts {
        for contour in &part.contours {
            if contour.segments.is_empty() {
                continue;
            }
            let first = contour.segments[0].start();
            let mut d = format!("M {:.4} {:.4}", first.x, first.y);
            for seg in &contour.segments {
                match seg {
                    Segment::Line(l) => {
                        let _ = write!(d, " L {:.4} {:.4}", l.end.x, l.end.y);
                    }
                    Segment::Arc(a) => {
                        let r = a.radius();
                        let sweep = a.sweep().abs();
                        if sweep >= std::f64::consts::TAU - 1e-6 {
                            let mid = a.point_at(0.5);
                            let sweep_flag = if a.ccw { 1 } else { 0 };
                            let _ = write!(
                                d,
                                " A {r:.4} {r:.4} 0 0 {sweep_flag} {:.4} {:.4} A {r:.4} {r:.4} 0 0 {sweep_flag} {:.4} {:.4}",
                                mid.x, mid.y, a.end.x, a.end.y
                            );
                        } else {
                            let large = if sweep > std::f64::consts::PI { 1 } else { 0 };
                            let sweep_flag = if a.ccw { 1 } else { 0 };
                            let _ = write!(
                                d,
                                " A {r:.4} {r:.4} 0 {large} {sweep_flag} {:.4} {:.4}",
                                a.end.x, a.end.y
                            );
                        }
                    }
                }
            }
            if contour.closed {
                d.push_str(" Z");
            }
            let _ = writeln!(
                out,
                "  <path d=\"{d}\" fill=\"none\" stroke=\"#000000\" stroke-width=\"0.1\"/>"
            );
        }
    }
    out.push_str("</svg>\n");
    out
}

fn write_bytes_checked(path: &Path, bytes: &[u8]) -> Result<(), CliErr> {
    std::fs::write(path, bytes).map_err(|e| {
        CliErr::new(
            EXIT_OUTPUT,
            "write_failed",
            format!("{}: cannot write ({e})", path.display()),
        )
    })
}

fn save_document(doc: &Document, path: &Path) -> Result<(), CliErr> {
    let ext = ext_lower(path);
    match ext.as_str() {
        "dxf" => write_bytes_checked(path, export_doc_dxf(doc).as_bytes()),
        "svg" => write_bytes_checked(path, export_doc_svg(doc).as_bytes()),
        "gcode" | "nc" | "tap" | "cnc" => {
            let gcode = document_to_gcode(doc);
            write_bytes_checked(path, gcode.as_bytes())
        }
        "chf" => {
            let bytes = dumps_chf(doc, CHF_WRITE_VERSION).map_err(|e| {
                CliErr::new(
                    EXIT_FAILED,
                    "chf_encode_failed",
                    format!("{}: {e}", path.display()),
                )
            })?;
            write_bytes_checked(path, &bytes)
        }
        "rsz" => {
            let proj = Project::new(doc.clone());
            let bytes = save_project_bytes(&proj).map_err(|e| {
                CliErr::new(
                    EXIT_FAILED,
                    "rsz_encode_failed",
                    format!("{}: {e}", path.display()),
                )
            })?;
            write_bytes_checked(path, &bytes)
        }
        other => Err(CliErr::new(
            EXIT_USAGE,
            "unsupported_output_format",
            format!("{}: unsupported output format '.{other}'", path.display()),
        )),
    }
}

fn write_frames_jsonl(path: &Path, wire: &[Vec<u32>], dry_run: bool) -> Result<(), CliErr> {
    let mut out = String::with_capacity(wire.len() * 24 + 128);
    let head = json!({
        "format": "rslaser-frames/1",
        "frames": wire.len(),
        "dry_run": dry_run,
    });
    let _ = writeln!(out, "{head}");
    for frame in wire {
        let line = serde_json::to_string(frame)
            .map_err(|e| CliErr::new(EXIT_FAILED, "json_error", e.to_string()))?;
        let _ = writeln!(out, "{line}");
    }
    write_bytes_checked(path, out.as_bytes())
}

fn run_compile(
    file: &Path,
    tech: Option<&str>,
    frames: Option<&Path>,
    dry_run: bool,
    units: &str,
) -> Result<(i32, Value, String), CliErr> {
    let doc = load_document(file)?;
    let (parts, contours) = doc_counts(&doc);
    let job = compile_job(
        &doc,
        &CamParams::default(),
        &Machine::default(),
        &ProcessConfig::default(),
        dry_run,
    )
    .map_err(|e| CliErr::new(EXIT_FAILED, "compile_failed", e.to_string()))?;

    let frame_count = job.wire.len();
    let pierces: usize = doc
        .parts
        .iter()
        .flat_map(|p| &p.contours)
        .filter(|c| !c.segments.is_empty())
        .count();
    let frames_written = if let Some(fp) = frames {
        write_frames_jsonl(fp, &job.wire, dry_run)?;
        Some(fp.display().to_string())
    } else {
        None
    };

    let data = json!({
        "file": file.display().to_string(),
        "technology": tech,
        "document": {
            "parts": parts,
            "contours": contours,
            "layers": doc.layers.len(),
        },
        "job": {
            "dry_run": job.dry_run,
            "frames": frame_count,
            "wire_items": frame_count,
            "pierces": pierces,
            "estimate_s": job.estimate_total_s,
            "process_time_s": job.process_time_s,
            "cut_length_mm": job.laser_on_length_mm,
            "rapid_length_mm": job.rapid_length_mm,
            "overspeed_steps": job.overspeed_steps,
            "bounds": doc_bounds_json(&doc),
        },
        "frames_file": frames_written,
    });
    let text = format!(
        "{}: {} part(s), {} pierce(s), {} frame(s), est {:.2}s, cut {}, rapid {}",
        file.display(),
        parts,
        pierces,
        frame_count,
        job.estimate_total_s,
        fmt_len(job.laser_on_length_mm, units),
        fmt_len(job.rapid_length_mm, units),
    );
    Ok((EXIT_OK, data, text))
}

fn run_estimate(
    file: &Path,
    tech: Option<&str>,
    units: &str,
) -> Result<(i32, Value, String), CliErr> {
    let doc = load_document(file)?;
    let (parts, _contours) = doc_counts(&doc);
    let pierces: usize = doc
        .parts
        .iter()
        .flat_map(|p| &p.contours)
        .filter(|c| !c.segments.is_empty())
        .count();
    let items = build_toolpath(&doc, &CamParams::default());
    let sim = simulate(&items, &MotionConfig::default());
    let b = doc.bbox();
    let sheet_area_m2 = if b.is_empty() {
        0.0
    } else {
        (b.width().max(0.0) * b.height().max(0.0)) / 1_000_000.0
    };
    let input = CostInput {
        total_time_s: sim.total_time_s,
        cut_time_s: sim.cut_time_s,
        cut_length_m: sim.cut_length_mm / 1000.0,
        rapid_length_m: sim.rapid_length_mm / 1000.0,
        pierces: pierces as u32,
        sheet_area_m2,
    };
    let card = estimate_cost(&input, &CostRates::default());
    let data = json!({
        "file": file.display().to_string(),
        "technology": tech,
        "parts": parts,
        "pierces": pierces,
        "time": {
            "total_s": sim.total_time_s,
            "cut_s": sim.cut_time_s,
            "rapid_s": sim.rapid_time_s,
        },
        "length_mm": {
            "cut": sim.cut_length_mm,
            "rapid": sim.rapid_length_mm,
        },
        "cost": card,
    });
    let text = format!(
        "{}: {:.2}s total (cut {:.2}s, rapid {:.2}s), {} pierce(s), cut {}, cost {:.2} {}",
        file.display(),
        sim.total_time_s,
        sim.cut_time_s,
        sim.rapid_time_s,
        pierces,
        fmt_len(sim.cut_length_mm, units),
        card.total,
        card.currency,
    );
    Ok((EXIT_OK, data, text))
}

fn parse_part_arg(path: &Path) -> (PathBuf, usize) {
    if path.exists() {
        return (path.to_path_buf(), 1);
    }
    let raw = path.to_string_lossy();
    if let Some((head, tail)) = raw.rsplit_once(':')
        && !head.is_empty()
        && let Ok(qty) = tail.parse::<usize>()
        && qty > 0
    {
        return (PathBuf::from(head), qty);
    }
    (path.to_path_buf(), 1)
}

fn run_nest(
    files: &[PathBuf],
    sheet_width: f64,
    sheet_height: f64,
    output: Option<&Path>,
) -> Result<(i32, Value, String), CliErr> {
    if files.is_empty() {
        return Err(CliErr::new(
            EXIT_USAGE,
            "usage",
            "at least one input part file is required",
        ));
    }
    if !(sheet_width.is_finite()
        && sheet_width > 0.0
        && sheet_height.is_finite()
        && sheet_height > 0.0)
    {
        return Err(CliErr::new(
            EXIT_USAGE,
            "usage",
            "sheet width and height must be positive finite numbers",
        ));
    }
    let mut nest_parts = Vec::new();
    let mut total_requested = 0usize;
    for (idx, raw) in files.iter().enumerate() {
        let (path, qty) = parse_part_arg(raw);
        let doc = load_document(&path)?;
        let non_empty: Vec<_> = doc
            .parts
            .into_iter()
            .filter(|p| !p.contours.is_empty())
            .collect();
        if non_empty.is_empty() {
            return Err(CliErr::new(
                EXIT_INPUT,
                "empty",
                format!("{}: no geometry to nest", path.display()),
            ));
        }
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("part")
            .to_string();
        total_requested += qty;
        nest_parts.push(NestPart {
            id: idx + 1,
            name,
            parts: non_empty,
            quantity: qty,
            allow_mirror: false,
            rotations_deg: vec![0.0, 90.0, 180.0, 270.0],
            allow_in_hole: true,
        });
    }
    let sheets = vec![NestSheet {
        id: 1,
        name: "sheet".into(),
        width: sheet_width,
        height: sheet_height,
        quantity: 1,
        boundary: None,
        holes: Vec::new(),
    }];
    let opts = NestOptions::default();
    let result = nest_jagua(&nest_parts, &sheets, &opts)
        .map_err(|e| CliErr::new(EXIT_FAILED, "nest_failed", e.to_string()))?;
    let placed_total: usize = result.placed.values().sum();
    let unplaced_total = total_requested.saturating_sub(placed_total);
    let util = result.layouts.first().map(|l| l.utilization).unwrap_or(0.0);

    let output_str = if let Some(out_path) = output {
        let job = NestJob {
            parts: nest_parts,
            sheets,
            result: result.clone(),
        };
        if ext_lower(out_path) == "nestproj" {
            let bytes = dumps_nestproj(&job)
                .map_err(|e| CliErr::new(EXIT_FAILED, "nestproj_failed", e.to_string()))?;
            write_bytes_checked(out_path, &bytes)?;
        } else {
            let doc = apply_nest_result(&job, &result);
            save_document(&doc, out_path)?;
        }
        Some(out_path.display().to_string())
    } else {
        None
    };

    let code = if unplaced_total > 0 {
        EXIT_CHECK
    } else {
        EXIT_OK
    };
    let data = json!({
        "engine": "jagua",
        "sheet": [sheet_width, sheet_height],
        "sheets_used": result.layouts.len(),
        "placed": placed_total,
        "unplaced": unplaced_total,
        "utilization": util,
        "output": output_str,
    });
    let text = format!(
        "nest: {placed_total} placed, {unplaced_total} unplaced on {} sheet(s), utilisation {:.1}%",
        result.layouts.len(),
        util * 100.0
    );
    Ok((code, data, text))
}

fn run_validate(file: &Path, strict: bool) -> Result<(i32, Value, String), CliErr> {
    let doc = load_document(file)?;
    let (parts, contours) = doc_counts(&doc);
    let report = analyze(&doc, &RepairOptions::default());

    let mut issues: Vec<Value> = Vec::new();
    let mut errors = 0usize;
    let mut warnings = 0usize;

    if contours == 0 {
        errors += 1;
        issues.push(json!({
            "code": "empty_document",
            "severity": "error",
            "message": "drawing contains no contours",
        }));
    } else if let Err(e) = compile_job(
        &doc,
        &CamParams::default(),
        &Machine::default(),
        &ProcessConfig::default(),
        true,
    ) {
        errors += 1;
        issues.push(json!({
            "code": "compile_failed",
            "severity": "error",
            "message": e.to_string(),
        }));
    }

    for f in &report.findings {
        let is_err = strict
            || matches!(
                f.kind,
                FindingKind::OpenContour | FindingKind::SelfIntersection
            );
        if is_err {
            errors += 1;
        } else {
            warnings += 1;
        }
        issues.push(json!({
            "code": format!("{:?}", f.kind),
            "severity": if is_err { "error" } else { "warning" },
            "part_index": f.part_index,
            "contour_index": f.contour_index,
            "gap_mm": f.gap_mm,
            "auto_fixable": f.auto_fixable,
            "message": f.message,
        }));
    }

    let valid = errors == 0;
    let code = if valid { EXIT_OK } else { EXIT_CHECK };
    let data = json!({
        "file": file.display().to_string(),
        "valid": valid,
        "strict": strict,
        "errors": errors,
        "warnings": warnings,
        "document": {
            "parts": parts,
            "contours": contours,
        },
        "issues": issues,
    });
    let text = format!(
        "{}: {} ({errors} error(s), {warnings} warning(s))",
        file.display(),
        if valid { "OK" } else { "NOT VALID" }
    );
    Ok((code, data, text))
}

fn run_convert(input: &Path, output: &Path) -> Result<(i32, Value, String), CliErr> {
    if !input.is_file() {
        return Err(CliErr::new(
            EXIT_INPUT,
            "not_found",
            format!("{}: file not found", input.display()),
        ));
    }
    if let (Ok(ci), Ok(co)) = (std::fs::canonicalize(input), std::fs::canonicalize(output))
        && ci == co
    {
        return Err(CliErr::new(
            EXIT_USAGE,
            "same_file",
            "input and output refer to the same file",
        ));
    }
    let doc = load_document(input)?;
    let (parts, contours) = doc_counts(&doc);
    save_document(&doc, output)?;
    let data = json!({
        "input": input.display().to_string(),
        "output": output.display().to_string(),
        "parts": parts,
        "contours": contours,
    });
    let text = format!(
        "{} -> {} ({parts} part(s), {contours} contour(s))",
        input.display(),
        output.display()
    );
    Ok((EXIT_OK, data, text))
}

fn resolve_intake_dir(opt: Option<&Path>) -> PathBuf {
    opt.map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(".rslaser-intake"))
}

fn run_queue_add(
    file: &Path,
    name: Option<&str>,
    intake_dir: Option<&Path>,
) -> Result<(i32, Value, String), CliErr> {
    if !file.is_file() {
        return Err(CliErr::new(
            EXIT_INPUT,
            "not_found",
            format!("{}: file not found", file.display()),
        ));
    }
    let ext = ext_lower(file);
    let allowed = matches!(
        ext.as_str(),
        "dxf" | "svg" | "chf" | "rsz" | "gcode" | "nc" | "tap" | "cnc"
    );
    if !allowed {
        return Err(CliErr::new(
            EXIT_REFUSED,
            "unsupported_type",
            format!(
                "{}: extension '.{ext}' is refused by intake",
                file.display()
            ),
        ));
    }
    let meta = std::fs::metadata(file)
        .map_err(|e| CliErr::new(EXIT_INPUT, "unreadable", format!("{}: {e}", file.display())))?;
    if meta.len() > MAX_QUEUE_FILE_BYTES {
        return Err(CliErr::new(
            EXIT_REFUSED,
            "too_large",
            format!("{}: file exceeds intake size limit", file.display()),
        ));
    }
    let bytes = std::fs::read(file)
        .map_err(|e| CliErr::new(EXIT_INPUT, "unreadable", format!("{}: {e}", file.display())))?;
    let job_name = name
        .map(str::to_string)
        .or_else(|| {
            file.file_stem()
                .and_then(|s| s.to_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| "job".into());

    let dir = resolve_intake_dir(intake_dir);
    let mut store = IntakeStore::open(&dir)
        .map_err(|e| CliErr::new(EXIT_OUTPUT, "write_failed", e.to_string()))?;
    let id = store
        .submit(job_name.clone(), "cli", &bytes)
        .map_err(|e| match e {
            IntakeError::InboxFull => CliErr::new(EXIT_REFUSED, "inbox_full", e.to_string()),
            IntakeError::NotFound(_) => CliErr::new(EXIT_INPUT, "not_found", e.to_string()),
            IntakeError::Io(_) => CliErr::new(EXIT_OUTPUT, "write_failed", e.to_string()),
        })?;
    let staged_file = store
        .entries()
        .iter()
        .find(|e| e.id == id)
        .map(|e| e.file_path.display().to_string())
        .unwrap_or_else(|| file.display().to_string());

    let data = json!({
        "id": id,
        "name": job_name,
        "status": "pending_approval",
        "intake_dir": dir.display().to_string(),
        "file": staged_file,
    });
    let text = format!("submitted {job_name} (id {id}): pending operator approval");
    Ok((EXIT_OK, data, text))
}

fn run_queue_list(intake_dir: Option<&Path>) -> Result<(i32, Value, String), CliErr> {
    let dir = resolve_intake_dir(intake_dir);
    let store = IntakeStore::open(&dir)
        .map_err(|e| CliErr::new(EXIT_INPUT, "unreadable", e.to_string()))?;
    let queue_store =
        JobQueue::open(&dir).map_err(|e| CliErr::new(EXIT_INPUT, "unreadable", e.to_string()))?;
    let pending: Vec<Value> = store
        .entries()
        .iter()
        .filter_map(|e| serde_json::to_value(e).ok())
        .collect();
    let queue: Vec<Value> = queue_store
        .entries()
        .iter()
        .filter_map(|e| serde_json::to_value(e).ok())
        .collect();
    let data = json!({
        "intake_dir": dir.display().to_string(),
        "queue": queue,
        "pending_approval": pending,
    });
    let text = format!(
        "queue: {} job(s); pending approval: {}",
        queue.len(),
        pending.len()
    );
    Ok((EXIT_OK, data, text))
}

fn resolve_plugin_dir(opt: Option<&Path>) -> PathBuf {
    opt.map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("plugins"))
}

fn run_plugin_list(plugins_dir: Option<&Path>) -> Result<(i32, Value, String), CliErr> {
    let dir = resolve_plugin_dir(plugins_dir);
    let manager = PluginManager::new(&dir);
    let installed = manager.installed();
    let plugins: Vec<Value> = installed
        .iter()
        .map(|rec| {
            json!({
                "id": rec.manifest.id,
                "name": rec.manifest.name,
                "version": rec.manifest.version,
                "runtime": rec.manifest.runtime,
                "platform": rec.manifest.platform,
                "enabled": rec.enabled,
                "sha256": rec.wasm_or_entry_sha256,
                "signature_verified": rec.signature_verified,
                "install_dir": rec.install_dir.display().to_string(),
            })
        })
        .collect();
    let count = plugins.len();
    let data = json!({
        "plugins_dir": dir.display().to_string(),
        "plugins": plugins,
    });
    let text = if count == 0 {
        "no plugins installed".to_string()
    } else {
        let mut lines = Vec::with_capacity(count);
        for rec in &installed {
            lines.push(format!(
                "{} v{} [{} / {}] enabled={}",
                rec.manifest.id,
                rec.manifest.version,
                rec.manifest.runtime,
                rec.manifest.platform,
                rec.enabled
            ));
        }
        lines.join("\n")
    };
    Ok((EXIT_OK, data, text))
}

fn run_plugin_verify(
    package: &Path,
    pubkey: Option<&Path>,
) -> Result<(i32, Value, String), CliErr> {
    if !package.is_file() {
        return Err(CliErr::new(
            EXIT_INPUT,
            "not_found",
            format!("{}: package not found", package.display()),
        ));
    }
    let keys = match pubkey {
        Some(pk_path) => vec![
            load_verifying_key_file(pk_path)
                .map_err(|e| CliErr::new(EXIT_INPUT, "bad_pubkey", e.to_string()))?,
        ],
        None => Vec::new(),
    };
    let res = verify_rsplugin_zip(package, &keys)
        .map_err(|e| CliErr::new(EXIT_REFUSED, "plugin_invalid", e.to_string()))?;
    let data = json!({
        "package": package.display().to_string(),
        "manifest": res.manifest,
        "wasm_sha256_hex": res.wasm_sha256_hex,
        "signature_verified": res.signature_verified,
    });
    let text = format!(
        "verified {} {} [{} / {}] (sha256 {}, sig_verified={})",
        res.manifest.id,
        res.manifest.version,
        res.manifest.runtime,
        res.manifest.platform,
        res.wasm_sha256_hex,
        res.signature_verified
    );
    Ok((EXIT_OK, data, text))
}

fn run_plugin_catalog(
    repo: Option<&str>,
    plugins_dir: Option<&Path>,
) -> Result<(i32, Value, String), CliErr> {
    let dir = resolve_plugin_dir(plugins_dir);
    let mut manager = PluginManager::new(&dir);
    let (entries, repos_shown): (Vec<_>, Vec<String>) = if let Some(repo_url) = repo {
        let list = manager
            .fetch_catalog_from_url(repo_url)
            .map_err(|e| CliErr::new(EXIT_FAILED, "catalog_failed", e.to_string()))?;
        (list, vec![repo_url.to_string()])
    } else {
        let list = manager
            .refresh_catalog()
            .map_err(|e| CliErr::new(EXIT_FAILED, "catalog_failed", e.to_string()))?;
        (list, manager.repositories().to_vec())
    };
    let data = json!({
        "plugins_dir": dir.display().to_string(),
        "repositories": repos_shown,
        "catalog": entries,
    });
    let text = if entries.is_empty() {
        "no compatible plugins found in catalog".to_string()
    } else {
        entries
            .iter()
            .map(|e| {
                format!(
                    "{} v{} [{} / {}] - {}",
                    e.id,
                    e.selected_version.version,
                    e.selected_version.runtime,
                    e.selected_version.platform,
                    e.name
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    Ok((EXIT_OK, data, text))
}

fn run_plugin_install(
    target: &str,
    repo: Option<&str>,
    plugins_dir: Option<&Path>,
) -> Result<(i32, Value, String), CliErr> {
    let dir = resolve_plugin_dir(plugins_dir);
    let mut manager = PluginManager::new(&dir);
    let looks_like_path = Path::new(target).is_file()
        || target.ends_with(".rsplugin")
        || target.contains('/')
        || target.contains('\\');
    let rec = if looks_like_path {
        let path = Path::new(target);
        if !path.is_file() {
            return Err(CliErr::new(
                EXIT_INPUT,
                "not_found",
                format!("{}: package not found", path.display()),
            ));
        }
        manager
            .install_from_file(path)
            .map_err(|e| CliErr::new(EXIT_REFUSED, "plugin_invalid", e.to_string()))?
    } else if let Some(repo_url) = repo {
        let entries = manager
            .fetch_catalog_from_url(repo_url)
            .map_err(|e| CliErr::new(EXIT_FAILED, "catalog_failed", e.to_string()))?;
        let entry = entries
            .into_iter()
            .find(|e| e.id == target)
            .ok_or_else(|| {
                CliErr::new(
                    EXIT_REFUSED,
                    "plugin_install_failed",
                    format!("plugin '{target}' not found in catalog '{repo_url}'"),
                )
            })?;
        manager
            .download_and_install_entry(&entry, None)
            .map_err(|e| CliErr::new(EXIT_REFUSED, "plugin_install_failed", e.to_string()))?
    } else {
        manager
            .refresh_catalog()
            .map_err(|e| CliErr::new(EXIT_FAILED, "catalog_failed", e.to_string()))?;
        manager
            .download_and_install(target, None)
            .map_err(|e| CliErr::new(EXIT_REFUSED, "plugin_install_failed", e.to_string()))?
    };
    let data = json!({
        "id": rec.manifest.id,
        "version": rec.manifest.version,
        "runtime": rec.manifest.runtime,
        "platform": rec.manifest.platform,
        "sha256": rec.wasm_or_entry_sha256,
        "install_dir": rec.install_dir.display().to_string(),
        "enabled": rec.enabled,
        "signature_verified": rec.signature_verified,
    });
    let text = format!(
        "installed {} {} [{} / {}] -> {} (enabled={})",
        rec.manifest.id,
        rec.manifest.version,
        rec.manifest.runtime,
        rec.manifest.platform,
        rec.install_dir.display(),
        rec.enabled
    );
    Ok((EXIT_OK, data, text))
}

fn run_plugin_set_enabled(
    id: &str,
    enabled: bool,
    plugins_dir: Option<&Path>,
) -> Result<(i32, Value, String), CliErr> {
    let dir = resolve_plugin_dir(plugins_dir);
    let mut manager = PluginManager::new(&dir);
    manager
        .set_enabled(id, enabled)
        .map_err(|e| CliErr::new(EXIT_FAILED, "plugin_toggle_failed", e.to_string()))?;
    let data = json!({
        "id": id,
        "enabled": enabled,
        "plugins_dir": dir.display().to_string(),
    });
    let state_word = if enabled { "enabled" } else { "disabled" };
    Ok((EXIT_OK, data, format!("{id}: {state_word}")))
}

fn run_plugin_uninstall(
    id: &str,
    plugins_dir: Option<&Path>,
) -> Result<(i32, Value, String), CliErr> {
    let dir = resolve_plugin_dir(plugins_dir);
    let mut manager = PluginManager::new(&dir);
    manager
        .uninstall(id)
        .map_err(|e| CliErr::new(EXIT_INPUT, "plugin_uninstall_failed", e.to_string()))?;
    let data = json!({
        "id": id,
        "uninstalled": true,
        "plugins_dir": dir.display().to_string(),
    });
    Ok((EXIT_OK, data, format!("{id}: uninstalled")))
}

fn run_diag_bundle(
    output: &Path,
    include_drawing: Option<&Path>,
    config_path: Option<&Path>,
) -> Result<(i32, Value, String), CliErr> {
    let mut sources = BundleSources::default();
    if let Some(cfg_path) = config_path {
        if !cfg_path.is_file() {
            return Err(CliErr::new(
                EXIT_INPUT,
                "not_found",
                format!("{}: config file not found", cfg_path.display()),
            ));
        }
        let raw = std::fs::read(cfg_path).map_err(|e| {
            CliErr::new(
                EXIT_INPUT,
                "unreadable",
                format!("{}: {e}", cfg_path.display()),
            )
        })?;
        let val: Value = serde_json::from_slice(&raw).map_err(|e| {
            CliErr::new(
                EXIT_INPUT,
                "bad_config",
                format!("{}: {e}", cfg_path.display()),
            )
        })?;
        if let Some(obj) = val.as_object() {
            let mut map = BTreeMap::new();
            for (k, v) in obj {
                map.insert(k.clone(), v.clone());
            }
            sources.config = Some(map);
        }
    }
    if let Some(dwg_path) = include_drawing {
        if !dwg_path.is_file() {
            return Err(CliErr::new(
                EXIT_INPUT,
                "not_found",
                format!("{}: drawing file not found", dwg_path.display()),
            ));
        }
        let bytes = std::fs::read(dwg_path).map_err(|e| {
            CliErr::new(
                EXIT_INPUT,
                "unreadable",
                format!("{}: {e}", dwg_path.display()),
            )
        })?;
        sources.include_drawing = true;
        sources.drawing_bytes = Some(bytes);
        sources.drawing_name = dwg_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("drawing")
            .to_string();
    }
    let entries = write_bundle(&sources, output)
        .map_err(|e| CliErr::new(EXIT_OUTPUT, "bundle_failed", e.to_string()))?;
    let entry_count = entries.len();
    let data = json!({
        "path": output.display().to_string(),
        "entries": entries,
        "drawing_included": sources.include_drawing,
    });
    let text = format!(
        "diagnostic bundle written: {} ({entry_count} entries, drawing_included={})",
        output.display(),
        sources.include_drawing
    );
    Ok((EXIT_OK, data, text))
}

pub fn run_cli(args: &[&str]) -> CliOutput {
    let as_json = args.iter().any(|&a| a == "--json");
    match parse_cli(args.iter().copied()) {
        Ok(cli) => run_cli_parsed(&cli),
        Err(err) => match err.kind() {
            clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion => {
                CliOutput {
                    exit_code: EXIT_OK,
                    stdout: err.to_string(),
                    stderr: String::new(),
                    envelope: None,
                }
            }
            _ => {
                let cmd = guess_command_from_args(args);
                make_output(
                    &cmd,
                    EXIT_USAGE,
                    Value::Null,
                    String::new(),
                    Some(("usage", err.to_string())),
                    as_json,
                )
            }
        },
    }
}

pub fn run_cli_parsed(cli: &Cli) -> CliOutput {
    let cmd = command_name(&cli.command);
    let result = match &cli.command {
        Command::Compile {
            file,
            tech,
            frames,
            dry_run,
        } => run_compile(
            file,
            tech.as_deref(),
            frames.as_deref(),
            *dry_run,
            &cli.units,
        ),
        Command::Estimate { file, tech } => run_estimate(file, tech.as_deref(), &cli.units),
        Command::Nest {
            files,
            sheet_width,
            sheet_height,
            output,
        } => run_nest(files, *sheet_width, *sheet_height, output.as_deref()),
        Command::Validate { file, strict } => run_validate(file, *strict),
        Command::Convert { input, output } => run_convert(input, output),
        Command::Queue { action } => match action {
            QueueCommand::Add {
                file,
                name,
                intake_dir,
            } => run_queue_add(file, name.as_deref(), intake_dir.as_deref()),
            QueueCommand::List { intake_dir } => run_queue_list(intake_dir.as_deref()),
        },
        Command::Plugin { action } => match action {
            PluginCommand::List { plugins_dir } => run_plugin_list(plugins_dir.as_deref()),
            PluginCommand::Verify { package, pubkey } => {
                run_plugin_verify(package, pubkey.as_deref())
            }
            PluginCommand::Catalog { repo, plugins_dir } => {
                run_plugin_catalog(repo.as_deref(), plugins_dir.as_deref())
            }
            PluginCommand::Install {
                target,
                repo,
                plugins_dir,
            } => run_plugin_install(target, repo.as_deref(), plugins_dir.as_deref()),
            PluginCommand::Enable { id, plugins_dir } => {
                run_plugin_set_enabled(id, true, plugins_dir.as_deref())
            }
            PluginCommand::Disable { id, plugins_dir } => {
                run_plugin_set_enabled(id, false, plugins_dir.as_deref())
            }
            PluginCommand::Uninstall { id, plugins_dir } => {
                run_plugin_uninstall(id, plugins_dir.as_deref())
            }
        },
        Command::DiagBundle {
            output,
            include_drawing,
        } => run_diag_bundle(output, include_drawing.as_deref(), cli.config.as_deref()),
    };

    match result {
        Ok((code, data, text)) => make_output(cmd, code, data, text, None, cli.json),
        Err(err) => make_output(
            cmd,
            err.exit_code,
            Value::Null,
            String::new(),
            Some((err.code, err.message)),
            cli.json,
        ),
    }
}
