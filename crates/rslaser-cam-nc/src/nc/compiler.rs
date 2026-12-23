//! Serial and `rayon`-parallel NC job compiler (`compile_job`, `compile_job_parallel`).

use crate::cam::{CamParams, build_toolpath};
use crate::motion::{
    CutPrimitive, MotionConfig, PathGeom, plan_chain_with_smoother, rapid_profile,
};
use crate::nc::machine::Machine;
use crate::nc::packed::PackedWire;
use crate::nc::process::{ProcessConfig, ProcessSequencer, layer_curves};
use rayon::prelude::*;
use rslaser_model::{Document, LayerParams, Point, py312_fsum};
use rslaser_parity_ports::manu::ManuEncoder;
use rslaser_parity_ports::planner::PlannerParams;
use rslaser_parity_ports::sampling::{Emitter, MachineParams, SampleInput, emit_samples};
use rslaser_protocol::{SysSub, encode_end, encode_mark, sys_cmd};
use rslaser_toolpath::{MotionItem, Rapid};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CompileError {
    #[error("compile error: {0}")]
    Failed(String),
}

/// Output of compiling a [`Document`] into FIFO wire packets and summary metrics.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CompiledJob {
    pub wire: Vec<Vec<u32>>,
    pub packed: PackedWire,
    pub starts: Vec<usize>,
    pub estimate_total_s: f64,
    pub process_time_s: f64,
    pub laser_on_length_mm: f64,
    pub rapid_length_mm: f64,
    pub pulse_carry: [f64; 2],
    pub overspeed_steps: usize,
    pub dry_run: bool,
    #[serde(default)]
    pub markers: Vec<(usize, i32, i32)>,
    #[serde(default)]
    pub cut_blocks: Vec<(usize, usize, i32)>,
}

enum CompileChunk {
    Path(Vec<CutPrimitive>),
    Item(MotionItem),
}

fn split_compile_chunks(items: &[MotionItem]) -> Vec<CompileChunk> {
    let mut out = Vec::new();
    let mut cur: Vec<CutPrimitive> = Vec::new();
    for it in items {
        match it {
            MotionItem::CutMove(m) => {
                if let Some(last) = cur.last()
                    && last.end().dist_to(m.start) > 1e-3
                {
                    out.push(CompileChunk::Path(std::mem::take(&mut cur)));
                }
                cur.push(CutPrimitive::Line(*m));
            }
            MotionItem::CutArc(a) => {
                if let Some(last) = cur.last()
                    && last.end().dist_to(a.start) > 1e-3
                {
                    out.push(CompileChunk::Path(std::mem::take(&mut cur)));
                }
                cur.push(CutPrimitive::Arc(*a));
            }
            MotionItem::CutSpline(sp) => {
                let pts = if !sp.sampled.is_empty() {
                    &sp.sampled
                } else {
                    &sp.ctrl
                };
                for w in pts.windows(2) {
                    if let Some(last) = cur.last()
                        && last.end().dist_to(w[0]) > 1e-3
                    {
                        out.push(CompileChunk::Path(std::mem::take(&mut cur)));
                    }
                    cur.push(CutPrimitive::Line(rslaser_toolpath::CutMove::new(
                        w[0], w[1], sp.feed, sp.layer, sp.laser,
                    )));
                }
            }
            MotionItem::Marker(_) | MotionItem::LayerChange(_) | MotionItem::Follow(_) => {
                if cur.is_empty() {
                    out.push(CompileChunk::Item(it.clone()));
                } else {
                    out.push(CompileChunk::Path(std::mem::take(&mut cur)));
                    out.push(CompileChunk::Item(it.clone()));
                }
            }
            _ => {
                if !cur.is_empty() {
                    out.push(CompileChunk::Path(std::mem::take(&mut cur)));
                }
                out.push(CompileChunk::Item(it.clone()));
            }
        }
    }
    if !cur.is_empty() {
        out.push(CompileChunk::Path(cur));
    }
    out
}

struct PlannedChain {
    samples: Vec<SampleInput>,
    gaps: Vec<(f64, f64)>,
    duration: f64,
    end_pos: Point,
}

fn gap_intervals(moves: &[CutPrimitive], total_len: f64) -> Vec<(f64, f64)> {
    let mut raw: Vec<(f64, f64)> = Vec::new();
    let mut acc = 0.0;
    for mv in moves {
        let len = mv.length();
        if !mv.laser() {
            if let Some(last) = raw.last_mut()
                && (last.1 - acc).abs() <= 1e-9
            {
                last.1 = acc + len;
            } else {
                raw.push((acc, acc + len));
            }
        }
        acc += len;
    }
    if raw.is_empty() || acc <= 0.0 || (total_len - acc).abs() <= 1e-12 {
        return raw;
    }
    let k = total_len / acc;
    raw.into_iter().map(|(a, b)| (a * k, b * k)).collect()
}

fn plan_cut_chunk(moves: &[CutPrimitive], cfg: &MotionConfig, period_ms: f64) -> PlannedChain {
    let (plan, sm_opt, total_len) = plan_chain_with_smoother(moves, cfg);
    let geom = PathGeom::new(moves.to_vec());
    let ss = plan.sample();
    let period_s = period_ms.max(0.1) * 0.001;
    let mut samples = Vec::with_capacity(ss.len());
    let mut prev_s = 0.0;
    for (i, &s) in ss.iter().enumerate() {
        let (px, py) = if let Some(ref sm) = sm_opt {
            let p = sm.point_at(s);
            (p[0], p[1])
        } else {
            let (p, _) = geom.at(s);
            (p.x, p.y)
        };
        let speed = if i == 0 {
            0.0
        } else {
            ((s - prev_s) / period_s).max(0.0)
        };
        samples.push(SampleInput {
            x: px,
            y: py,
            s,
            speed,
        });
        prev_s = s;
    }
    let end_pos = moves.last().map_or(Point::origin(), CutPrimitive::end);
    PlannedChain {
        samples,
        gaps: gap_intervals(moves, total_len),
        duration: plan.duration,
        end_pos,
    }
}

fn machine_motion_config(machine: &Machine) -> MotionConfig {
    MotionConfig {
        planner: PlannerParams {
            period_ms: machine.period_ms,
            ..PlannerParams::default()
        },
        smooth: machine.smooth,
        smooth_tol: 0.05,
        rapid_speed: 500.0,
    }
}

fn emit_rapid(
    emitter: &mut Emitter,
    from: Point,
    to: Point,
    cfg: &MotionConfig,
    period_ms: f64,
) -> (f64, f64) {
    let len = from.dist_to(to);
    if len <= 1e-9 {
        return (0.0, 0.0);
    }
    let Some(pr) = rapid_profile(&Rapid::new(from, to, true), cfg) else {
        return (0.0, 0.0);
    };
    let ss = pr.sample_from(period_ms, 0.0);
    if ss.len() > 1 {
        for &s in &ss[1..] {
            let u = if pr.l > 0.0 {
                (s / pr.l).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let x = from.x + (to.x - from.x) * u;
            let y = from.y + (to.y - from.y) * u;
            emitter.to(x, y, false, None, None, None);
        }
    } else {
        emitter.to(to.x, to.y, false, None, None, None);
    }
    emitter.pos = [to.x, to.y];
    (len, pr.duration())
}

pub(crate) fn compile_items(
    items: &[MotionItem],
    doc: &Document,
    machine: &Machine,
    process: &ProcessConfig,
    dry_run: bool,
    parallel: bool,
    end_mark: bool,
) -> Result<CompiledJob, CompileError> {
    let cfg = machine_motion_config(machine);
    let mparams = MachineParams {
        pulses_per_mm_x: machine.pulses_per_mm_x,
        pulses_per_mm_y: machine.pulses_per_mm_y,
        max_step: machine.max_step,
        period_ms: machine.period_ms,
    };
    let chunks = split_compile_chunks(items);

    // Pre-plan all cut chains (serially or deterministically in parallel via rayon).
    let path_chunks: Vec<&[CutPrimitive]> = chunks
        .iter()
        .filter_map(|c| match c {
            CompileChunk::Path(moves) => Some(moves.as_slice()),
            CompileChunk::Item(_) => None,
        })
        .collect();

    let planned: Vec<PlannedChain> = if parallel {
        path_chunks
            .par_iter()
            .map(|moves| plan_cut_chunk(moves, &cfg, machine.period_ms))
            .collect()
    } else {
        path_chunks
            .iter()
            .map(|moves| plan_cut_chunk(moves, &cfg, machine.period_ms))
            .collect()
    };

    // Deterministic single-threaded reduction into Emitter & ManuEncoder.
    let mut emitter = Emitter::new(mparams, [0.0, 0.0], dry_run, [0.0, 0.0]);
    let seq = ProcessSequencer::new(process.clone(), dry_run);
    let mut enc = ManuEncoder::new(process.clone(), doc.layers.clone(), dry_run, 0.0);
    let mut plan_idx = 0usize;
    let mut rapid_lens = Vec::new();
    let mut durations = Vec::new();
    let mut markers: Vec<(usize, i32, i32)> = Vec::new();
    let mut cut_blocks: Vec<(usize, usize, i32)> = Vec::new();
    let mut open_block: Option<(usize, i32)> = None;
    let mut cur_layer = 1i32;

    let push_manu =
        |emitter: &mut Emitter, enc: &mut ManuEncoder, mi: &rslaser_protocol::ManuItem| {
            let words = enc.encode(mi);
            if !words.is_empty() {
                emitter.starts.push(emitter.wire.len());
                emitter.wire.extend(words);
            }
        };

    for chunk in &chunks {
        match chunk {
            CompileChunk::Path(moves) => {
                let cur_pos = Point::new(emitter.pos[0], emitter.pos[1]);
                let start_p = moves[0].start();
                if cur_pos.dist_to(start_p) > 1e-6 {
                    let (rl, rd) =
                        emit_rapid(&mut emitter, cur_pos, start_p, &cfg, machine.period_ms);
                    if rl > 0.0 {
                        rapid_lens.push(rl);
                        durations.push(rd);
                    }
                }
                let pc = &planned[plan_idx];
                plan_idx += 1;
                durations.push(pc.duration);
                let path_layer = moves.first().map_or(cur_layer, |p| match p {
                    CutPrimitive::Line(m) => m.layer,
                    CutPrimitive::Arc(a) => a.layer,
                });
                let (duty_curve, freq_curve) = doc
                    .layers
                    .get(&path_layer)
                    .map(|lp| {
                        let (dc, fc) = layer_curves(lp);
                        (
                            dc.and_then(|c| c.to_sampling_curve()),
                            fc.and_then(|c| c.to_sampling_curve()),
                        )
                    })
                    .unwrap_or((None, None));
                emit_samples(
                    &mut emitter,
                    &pc.samples,
                    &pc.gaps,
                    duty_curve.as_ref(),
                    freq_curve.as_ref(),
                );
                emitter.pos = [pc.end_pos.x, pc.end_pos.y];
            }
            CompileChunk::Item(it) => match it {
                MotionItem::Rapid(r) => {
                    let cur_pos = Point::new(emitter.pos[0], emitter.pos[1]);
                    let (rl, rd) =
                        emit_rapid(&mut emitter, cur_pos, r.end, &cfg, machine.period_ms);
                    if rl > 0.0 {
                        rapid_lens.push(rl);
                        durations.push(rd);
                    }
                }
                MotionItem::LayerChange(lc) => {
                    cur_layer = lc.layer;
                    let lp = doc
                        .layers
                        .get(&cur_layer)
                        .cloned()
                        .unwrap_or_else(|| LayerParams::new(cur_layer));
                    emitter.duty = (lp.duty_pct.round_ties_even() as i32).clamp(1, 100);
                    emitter.freq = (lp.frequency_hz.round_ties_even() as i32).clamp(1, 0xFFFF);
                }
                MotionItem::Pierce(p) => {
                    cur_layer = p.layer;
                    let lp = doc
                        .layers
                        .get(&cur_layer)
                        .cloned()
                        .unwrap_or_else(|| LayerParams::new(cur_layer));
                    for mi in seq.pierce_start(&lp) {
                        push_manu(&mut emitter, &mut enc, &mi);
                    }
                    if p.time_s > 0.0 {
                        durations.push(p.time_s);
                    }
                }
                MotionItem::LaserOn(lo) => {
                    cur_layer = lo.layer;
                    let lp = doc
                        .layers
                        .get(&cur_layer)
                        .cloned()
                        .unwrap_or_else(|| LayerParams::new(cur_layer));
                    if process.enabled && !dry_run {
                        let freq =
                            (lp.frequency_hz.round_ties_even() as i32).clamp(1, 65535) as u16;
                        let duty = (lp.duty_pct.round_ties_even() as i32).clamp(0, 100) as u8;
                        if process.do_laser > 0 {
                            let mi = sys_cmd(SysSub::Do, process.do_laser - 1, 1, 0, 0);
                            push_manu(&mut emitter, &mut enc, &mi);
                        }
                        let mi = sys_cmd(SysSub::Laser, 0, 0, duty, freq);
                        push_manu(&mut emitter, &mut enc, &mi);
                    }
                    emitter.laser = !dry_run;
                    open_block = Some((emitter.wire.len(), cur_layer));
                }
                MotionItem::LaserOff => {
                    let lp = doc
                        .layers
                        .get(&cur_layer)
                        .cloned()
                        .unwrap_or_else(|| LayerParams::new(cur_layer));
                    for mi in seq.pierce_end(&lp) {
                        push_manu(&mut emitter, &mut enc, &mi);
                    }
                    emitter.laser = false;
                    if let Some((start_idx, ly)) = open_block.take() {
                        cut_blocks.push((start_idx, emitter.wire.len(), ly));
                    }
                }
                MotionItem::Follow(f) => {
                    if !f.enable {
                        for mi in seq.lift(process.zf_dock_height) {
                            push_manu(&mut emitter, &mut enc, &mi);
                        }
                    }
                }
                MotionItem::Delay(d) => {
                    if d.seconds > 0.0 {
                        durations.push(d.seconds);
                        if process.enabled {
                            let ms = (d.seconds * 1000.0).round_ties_even() as i32;
                            if ms > 0 {
                                let mi = sys_cmd(SysSub::Delay, 0, ms, 0, 0);
                                push_manu(&mut emitter, &mut enc, &mi);
                            }
                        }
                    }
                }
                MotionItem::Io(io) => {
                    if process.enabled {
                        let mi = sys_cmd(SysSub::Do, io.port as i32, io.value as i32, 0, 0);
                        push_manu(&mut emitter, &mut enc, &mi);
                    }
                }
                MotionItem::Marker(m) => {
                    if m.kind == "contour" {
                        markers.push((emitter.wire.len(), m.part, m.contour));
                    }
                }
                MotionItem::CutMove(_) | MotionItem::CutArc(_) | MotionItem::CutSpline(_) => {}
            },
        }
    }

    if let Some((start_idx, ly)) = open_block.take() {
        cut_blocks.push((start_idx, emitter.wire.len(), ly));
    }
    if end_mark {
        emitter.starts.push(emitter.wire.len());
        emitter.wire.push(encode_mark());
        emitter.starts.push(emitter.wire.len());
        emitter.wire.push(encode_end());
    }

    let packed = PackedWire::encode(&emitter.wire);
    let estimate_total_s = py312_fsum(durations.into_iter());
    let rapid_length_mm = py312_fsum(rapid_lens.into_iter());

    Ok(CompiledJob {
        wire: emitter.wire,
        packed,
        starts: emitter.starts,
        estimate_total_s,
        process_time_s: enc.process_ms * 0.001,
        laser_on_length_mm: emitter.on_len,
        rapid_length_mm,
        pulse_carry: emitter.carry,
        overspeed_steps: emitter.overspeed,
        dry_run,
        markers,
        cut_blocks,
    })
}

/// Compile a job serially (canonical reference order).
pub fn compile_job(
    doc: &Document,
    cam: &CamParams,
    machine: &Machine,
    process: &ProcessConfig,
    dry_run: bool,
) -> Result<CompiledJob, CompileError> {
    let items = build_toolpath(doc, cam);
    compile_items(&items, doc, machine, process, dry_run, false, true)
}

/// Compile per-contour blocks in parallel via `rayon`, joining deterministically to match serial bits.
pub fn compile_job_parallel(
    doc: &Document,
    cam: &CamParams,
    machine: &Machine,
    process: &ProcessConfig,
    dry_run: bool,
) -> Result<CompiledJob, CompileError> {
    let items = build_toolpath(doc, cam);
    compile_items(&items, doc, machine, process, dry_run, true, true)
}
