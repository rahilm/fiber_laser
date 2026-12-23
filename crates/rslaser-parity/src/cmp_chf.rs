//! App-level `.chf` parity on every `MainApp.exe`-exported `.chf` in `parity/out/app_files/*.chf`:
//! 1. `rslaser_formats_cad::chf::loads_chf` geometry vs `dxf_dll_raw.json`.
//! 2. Byte-exact round-trip: `dumps_chf(&loads_chf(raw), doc.version) == raw`.
//! 3. `rslaser_io::dxf_import::import_dxf` -> `dumps_chf` line diff (skipping uninitialised ints)
//!    and structural comparison.

use crate::cmp_dxf::dll_points;
use crate::{ParityContext, ParityResult, Status, chf_line_diff, hausdorff, sample_segments};
use rslaser_formats_cad::chf::{dumps_chf, loads_chf};
use rslaser_io::dxf_import::{DxfImportOptions, DxfMode, import_dxf};
use rslaser_model::Segment;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;

const GEOM_TOL: f64 = 0.05;
const BYTES_AREA: &str = "rebuild DXF->.chf bytes vs MainApp DXF->.chf";

fn decode_gbk_lines(raw: &[u8]) -> Vec<String> {
    let (txt, _, _) = encoding_rs::GBK.decode(raw);
    txt.replace("\r\n", "\n")
        .split('\n')
        .map(|s| s.to_string())
        .collect()
}

pub fn run(ctx: &ParityContext) -> Vec<ParityResult> {
    let app_files = ctx.out_dir.join("app_files");
    if !app_files.is_dir() {
        return vec![ParityResult::skip(
            "MainApp.SaveAs(.chf)",
            "app-level import/save",
            format!("missing {}", app_files.display()),
        )];
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(&app_files)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("chf"))
        .collect();
    files.sort();
    if files.is_empty() {
        return vec![ParityResult::skip(
            "MainApp.SaveAs(.chf)",
            "app-level import/save",
            "no .chf files in out/app_files",
        )];
    }

    let dxf_cache: BTreeMap<String, Vec<Value>> =
        std::fs::read_to_string(ctx.out_dir.join("dxf_dll_raw.json"))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();

    let import_opts = DxfImportOptions {
        mode: DxfMode::Faithful,
        units: Some("mm".to_string()),
        ..DxfImportOptions::default()
    };

    let mut out = Vec::new();
    for f in files {
        let name = f
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown")
            .to_string();
        let Ok(raw) = std::fs::read(&f) else {
            out.push(ParityResult::error(
                "formats.chf.loads_chf(original file)",
                name,
                "read failed",
            ));
            continue;
        };

        let doc = match loads_chf(&raw) {
            Ok(doc) => doc,
            Err(e) => {
                out.push(
                    ParityResult::new(
                        "formats.chf.loads_chf(original file)",
                        name,
                        Status::Differ,
                        "loads without error",
                        json!({ "error": e.to_string() }),
                    )
                    .with_responsible("rslaser-parity-ports::chf::loads_chf"),
                );
                continue;
            }
        };

        let cached_ents = dxf_cache.get(&name).map(Vec::as_slice).unwrap_or(&[]);
        let has_text = cached_ents
            .iter()
            .any(|e| matches!(e.get("type").and_then(Value::as_i64), Some(10) | Some(11)));

        let segs: Vec<Segment> = doc
            .parts
            .iter()
            .filter(|p| !(has_text && p.contours.len() > 1))
            .flat_map(|p| p.contours.iter())
            .filter(|c| c.length() > 1e-9)
            .flat_map(|c| c.segments.iter().copied())
            .collect();
        let pts = sample_segments(&segs, 0.05);

        let mut geo_ok = true;
        let mut geo_metric = json!({ "graphs": doc.parts.len(), "version": doc.version });
        if !cached_ents.is_empty() {
            let (dpts, _, _) = dll_points(cached_ents);
            let h = if !pts.is_empty() && !dpts.is_empty() {
                let ox = pts.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min)
                    - dpts.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min);
                let oy = pts.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min)
                    - dpts.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
                let shifted: Vec<[f64; 2]> = dpts.iter().map(|p| [p[0] + ox, p[1] + oy]).collect();
                let (h1, h2) = hausdorff(&pts, &shifted);
                geo_metric["shift"] = json!([ox, oy]);
                h1.max(h2)
            } else {
                f64::INFINITY
            };
            geo_metric["hausdorff_vs_dll_dxf_aligned"] = json!(h);
            geo_ok = h <= GEOM_TOL;
        }
        out.push(
            ParityResult::new(
                "formats.chf.loads_chf(original file)",
                name.clone(),
                if geo_ok {
                    Status::Match
                } else {
                    Status::Differ
                },
                format!("loads; aligned Hausdorff <= {GEOM_TOL} mm vs DxfParse"),
                geo_metric,
            )
            .with_responsible(if geo_ok {
                ""
            } else {
                "rslaser-parity-ports::chf"
            }),
        );

        // 2. Byte-exact round-trip
        match dumps_chf(&doc, doc.version) {
            Ok(rt) => {
                let same = rt == raw;
                let first_diff = if same {
                    String::new()
                } else {
                    let a = decode_gbk_lines(&raw);
                    let b = decode_gbk_lines(&rt);
                    a.iter()
                        .zip(b.iter())
                        .enumerate()
                        .find(|(_, (x, y))| x != y)
                        .map(|(i, (x, y))| format!("line {}: orig {x:?} vs rust {y:?}", i + 1))
                        .unwrap_or_else(|| format!("lines {} vs {}", a.len(), b.len()))
                };
                out.push(
                    ParityResult::new(
                        "formats.chf round trip (original file)",
                        name.clone(),
                        if same { Status::Match } else { Status::Differ },
                        "byte-identical",
                        json!({ "bytes": raw.len(), "rt_bytes": rt.len(), "first_diff": first_diff }),
                    )
                    .with_responsible(if same { "" } else { "rslaser-parity-ports::chf::dumps_chf" }),
                );
            }
            Err(e) => {
                out.push(ParityResult::error(
                    "formats.chf round trip (original file)",
                    name.clone(),
                    format!("dumps_chf failed: {e}"),
                ));
            }
        }

        // 3. Rust DXF -> .chf pipeline comparison
        let dxf = ctx.samples_dir.join(format!("{name}.dxf"));
        if !dxf.exists() {
            continue;
        }
        let mine_doc = match import_dxf(&dxf, &import_opts) {
            Ok(d) => d,
            Err(e) => {
                out.push(ParityResult::error(
                    "rebuild DXF->.chf vs MainApp DXF->.chf",
                    name,
                    format!("import_dxf failed: {e}"),
                ));
                continue;
            }
        };
        let mine_raw = match dumps_chf(&mine_doc, 9) {
            Ok(b) => b,
            Err(e) => {
                out.push(ParityResult::error(
                    "rebuild DXF->.chf vs MainApp DXF->.chf",
                    name,
                    format!("dumps_chf failed: {e}"),
                ));
                continue;
            }
        };
        let bdiff = chf_line_diff(&raw, &mine_raw);
        let bytes_ok = bdiff.is_empty();
        let first_diffs: Vec<String> = bdiff
            .iter()
            .take(3)
            .map(|(i, x, y)| format!("line {}: {x:?} vs {y:?}", i + 1))
            .collect();
        out.push(
            ParityResult::new(
                BYTES_AREA,
                name.clone(),
                if bytes_ok {
                    Status::Match
                } else {
                    Status::Differ
                },
                "byte-identical except uninitialised ints",
                json!({
                    "orig_bytes": raw.len(),
                    "rust_bytes": mine_raw.len(),
                    "differing_lines": bdiff.len(),
                    "first_diffs": first_diffs,
                }),
            )
            .with_responsible(if bytes_ok {
                ""
            } else {
                "rslaser-io::dxf_import / rslaser-parity-ports::chf"
            }),
        );

        let orig_contours: usize = doc.parts.iter().map(|p| p.contours.len()).sum();
        let rust_contours: usize = mine_doc.parts.iter().map(|p| p.contours.len()).sum();
        let orig_len: f64 = doc
            .parts
            .iter()
            .flat_map(|p| &p.contours)
            .map(|c| c.length())
            .sum();
        let rust_len: f64 = mine_doc
            .parts
            .iter()
            .flat_map(|p| &p.contours)
            .map(|c| c.length())
            .sum();
        let struct_ok = orig_contours == rust_contours
            && (orig_len - rust_len).abs() <= 0.1_f64.max(1e-3 * orig_len);
        out.push(
            ParityResult::new(
                "rebuild DXF->.chf vs MainApp DXF->.chf",
                name,
                if struct_ok {
                    Status::Match
                } else {
                    Status::Differ
                },
                "same contour count & total length within max(0.1, 1e-3*L)",
                json!({
                    "orig_contours": orig_contours,
                    "rust_contours": rust_contours,
                    "orig_len": orig_len,
                    "rust_len": rust_len,
                }),
            )
            .with_responsible(if struct_ok {
                ""
            } else {
                "rslaser-io::dxf_import"
            }),
        );
    }

    out
}
