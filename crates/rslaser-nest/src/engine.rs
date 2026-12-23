//! Controlled nesting orchestrator dispatching `jagua` / `fft_blf` engines with
//! progress reporting, cancellation, unplaced tracking, remnant separation polygons,
//! skeleton cut-up lines (`Off` / `Grid` / `Gaps`), and cut-length / pierce totals.

use crate::fft_engine::nest_fft_blf_with_config;
use crate::jagua_engine::nest_jagua_with_config;
use crate::model::{
    NestEngineKind, NestError, NestExecutionConfig, NestExecutionReport, NestPart, NestProgress,
    NestSheet, ScrapCutMode,
};
use crate::skeleton::{remnant_cut_and_polygon, skeleton_cut_lines, skeleton_gap_cut_lines};
use rslaser_model::py312_fsum;
use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

/// Execute nesting with full control config, cancellation flag, and progress callback.
pub fn nest_with_control(
    parts: &[NestPart],
    sheets: &[NestSheet],
    config: &NestExecutionConfig,
    cancel: Option<&AtomicBool>,
    mut progress_cb: Option<&mut (dyn FnMut(NestProgress) + '_)>,
) -> Result<NestExecutionReport, NestError> {
    let start = Instant::now();
    let (result, _cancelled, used_gravity, mut notes) = match config.engine {
        NestEngineKind::Jagua => {
            nest_jagua_with_config(parts, sheets, config, cancel, progress_cb.as_deref_mut())?
        }
        NestEngineKind::FftBlf => {
            nest_fft_blf_with_config(parts, sheets, config, cancel, progress_cb.as_deref_mut())?
        }
    };

    // Required unplaced counts (filler copies above `quantity` never produce negative unplaced).
    let mut unplaced: BTreeMap<usize, usize> = BTreeMap::new();
    for np in parts {
        let placed = result.placed.get(&np.id).copied().unwrap_or(0);
        let missing = np.quantity.saturating_sub(placed);
        if missing > 0 {
            unplaced.insert(np.id, missing);
        }
    }

    let parts_by_id: BTreeMap<usize, &NestPart> = parts.iter().map(|p| (p.id, p)).collect();
    let sheets_by_id: BTreeMap<usize, &NestSheet> = sheets.iter().map(|s| (s.id, s)).collect();

    let mut cut_lengths: Vec<f64> = Vec::new();
    let mut pierces = 0usize;
    let mut remnant_rings_per_layout: Vec<Vec<Vec<[f64; 2]>>> =
        Vec::with_capacity(result.layouts.len());
    let mut skeleton_lines_per_layout: Vec<Vec<([f64; 2], [f64; 2])>> =
        Vec::with_capacity(result.layouts.len());

    for (li, lay) in result.layouts.iter().enumerate() {
        for pl in &lay.placements {
            if let Some(np) = parts_by_id.get(&pl.part_id) {
                for p in &np.parts {
                    for c in &p.contours {
                        if !c.segments.is_empty() {
                            cut_lengths.push(c.length());
                            pierces += 1;
                        }
                    }
                }
            }
        }

        let mut layout_lines: Vec<([f64; 2], [f64; 2])> = Vec::new();
        let mut layout_remnant: Vec<Vec<[f64; 2]>> = Vec::new();

        if let Some(sh) = sheets_by_id.get(&lay.sheet_id) {
            let mut rem_shape = None;
            if config.remnant_cut {
                if let Some((sep_line, rem)) = remnant_cut_and_polygon(
                    sh,
                    lay,
                    parts,
                    used_gravity,
                    config.remnant_min_width_mm,
                    config.kerf_mm,
                ) {
                    layout_lines.push((
                        [sep_line.start.x, sep_line.start.y],
                        [sep_line.end.x, sep_line.end.y],
                    ));
                    cut_lengths.push(sep_line.length());
                    pierces += 1;
                    layout_remnant = rem.clone();
                    rem_shape = Some(rem);
                } else if !lay.placements.is_empty() {
                    notes.push(format!(
                        "layout {li}: remnant cut skipped (leftover narrower than {:.1} mm)",
                        config.remnant_min_width_mm
                    ));
                }
            }

            let scrap = match config.scrap_cut {
                ScrapCutMode::Off => Vec::new(),
                ScrapCutMode::Grid => {
                    skeleton_cut_lines(sh, lay, parts, config.scrap_pitch_mm.max(10.0))
                }
                ScrapCutMode::Gaps => skeleton_gap_cut_lines(
                    sh,
                    lay,
                    parts,
                    config.scrap_pitch_mm.max(10.0),
                    config.scrap_clearance_mm,
                    config.kerf_mm,
                    config.scrap_min_length_mm,
                    rem_shape.as_ref(),
                ),
            };
            for ln in scrap {
                layout_lines.push(([ln.start.x, ln.start.y], [ln.end.x, ln.end.y]));
                cut_lengths.push(ln.length());
                pierces += 1;
            }
        }

        remnant_rings_per_layout.push(layout_remnant);
        skeleton_lines_per_layout.push(layout_lines);
    }

    let elapsed_s = start.elapsed().as_secs_f64();
    if let Some(cb) = progress_cb.as_deref_mut() {
        let target_count: usize = parts.iter().map(|p| p.quantity).sum();
        let placed_count: usize = result.placed.values().sum();
        cb(NestProgress {
            phase: "done".to_string(),
            sheet_index: result.layouts.len(),
            sheets_total: result.layouts.len(),
            placed_count,
            target_count,
            fraction: 1.0,
            elapsed_s,
        });
    }

    Ok(NestExecutionReport {
        result,
        unplaced,
        elapsed_s,
        cut_length_mm: py312_fsum(cut_lengths.into_iter()),
        pierces,
        remnant_rings_per_layout,
        skeleton_lines_per_layout,
        notes,
    })
}
