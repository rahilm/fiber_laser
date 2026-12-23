//! Breakpoint resume compilation with automatic lead-back/re-pierce.

use crate::cam::{CamParams, build_toolpath};
use crate::nc::compiler::{CompileError, CompiledJob, compile_items};
use crate::nc::machine::Machine;
use crate::nc::process::ProcessConfig;
use rslaser_geom::sub_seg;
use rslaser_model::Document;
use rslaser_toolpath::{CutArc, CutMove, Follow, LaserOn, LayerChange, MotionItem, Pierce, Rapid};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ResumePoint {
    pub part_index: usize,
    pub contour_index: usize,
    pub arc_length_mm: f64,
    pub repierce: bool,
}

pub fn compile_from_resume(
    doc: &Document,
    resume: &ResumePoint,
    cam: &CamParams,
    machine: &Machine,
    process: &ProcessConfig,
) -> Result<CompiledJob, CompileError> {
    if resume.part_index >= doc.parts.len() {
        return Err(CompileError::Failed(format!(
            "resume part index {} out of range (len {})",
            resume.part_index,
            doc.parts.len()
        )));
    }
    let part = &doc.parts[resume.part_index];
    if resume.contour_index >= part.contours.len() {
        return Err(CompileError::Failed(format!(
            "resume contour index {} out of range for part {} (len {})",
            resume.contour_index,
            resume.part_index,
            part.contours.len()
        )));
    }

    let items = build_toolpath(doc, cam);
    let mut marker_idx: Option<usize> = None;
    for (i, it) in items.iter().enumerate() {
        if let MotionItem::Marker(m) = it
            && m.part == resume.part_index as i32
            && m.contour == resume.contour_index as i32
        {
            marker_idx = Some(i);
            break;
        }
    }
    let Some(start_marker) = marker_idx else {
        return Err(CompileError::Failed(format!(
            "contour ({}, {}) not found in toolpath",
            resume.part_index, resume.contour_index
        )));
    };

    let target_layer = doc.parts[resume.part_index].contours[resume.contour_index]
        .craft
        .as_ref()
        .map_or(doc.parts[resume.part_index].craft.layer, |cr| cr.layer);

    let mut resumed: Vec<MotionItem> = Vec::new();
    let mut remaining_skip = resume.arc_length_mm.max(0.0);
    let mut re_entered = !resume.repierce && remaining_skip <= 1e-9;

    // Emit initial layer change so resumed stream has exact process state.
    resumed.push(MotionItem::LayerChange(LayerChange {
        layer: target_layer,
    }));

    for it in &items[start_marker..] {
        if !re_entered {
            match it {
                MotionItem::CutMove(m) => {
                    let len = m.length();
                    if remaining_skip >= len - 1e-9 {
                        remaining_skip = (remaining_skip - len).max(0.0);
                        continue;
                    }
                    let u = if len > 0.0 {
                        (remaining_skip / len).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let seg = sub_seg(
                        &rslaser_model::Segment::Line(rslaser_model::Line::new(m.start, m.end)),
                        u,
                        1.0,
                    );
                    let p = seg.start();
                    resumed.push(MotionItem::Rapid(Rapid::new(
                        rslaser_model::Point::origin(),
                        p,
                        true,
                    )));
                    resumed.push(MotionItem::Follow(Follow { enable: true }));
                    if resume.repierce {
                        let pierce_t = doc
                            .layers
                            .get(&m.layer)
                            .and_then(|lp| lp.pierce.get("time_s"))
                            .and_then(|v| v.as_f64())
                            .unwrap_or(0.0);
                        resumed.push(MotionItem::Pierce(Pierce {
                            point: p,
                            layer: m.layer,
                            time_s: pierce_t,
                            stages: Vec::new(),
                        }));
                    }
                    resumed.push(MotionItem::LaserOn(LaserOn { layer: m.layer }));
                    resumed.push(MotionItem::CutMove(CutMove::new(
                        p, m.end, m.feed, m.layer, m.laser,
                    )));
                    re_entered = true;
                }
                MotionItem::CutArc(a) => {
                    let len = a.length();
                    if remaining_skip >= len - 1e-9 {
                        remaining_skip = (remaining_skip - len).max(0.0);
                        continue;
                    }
                    let u = if len > 0.0 {
                        (remaining_skip / len).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let seg = sub_seg(&rslaser_model::Segment::Arc(a.as_arc()), u, 1.0);
                    let p = seg.start();
                    resumed.push(MotionItem::Rapid(Rapid::new(
                        rslaser_model::Point::origin(),
                        p,
                        true,
                    )));
                    resumed.push(MotionItem::Follow(Follow { enable: true }));
                    if resume.repierce {
                        let pierce_t = doc
                            .layers
                            .get(&a.layer)
                            .and_then(|lp| lp.pierce.get("time_s"))
                            .and_then(|v| v.as_f64())
                            .unwrap_or(0.0);
                        resumed.push(MotionItem::Pierce(Pierce {
                            point: p,
                            layer: a.layer,
                            time_s: pierce_t,
                            stages: Vec::new(),
                        }));
                    }
                    resumed.push(MotionItem::LaserOn(LaserOn { layer: a.layer }));
                    resumed.push(MotionItem::CutArc(CutArc {
                        start: p,
                        end: a.end,
                        center: a.center,
                        ccw: a.ccw,
                        feed: a.feed,
                        layer: a.layer,
                        laser: a.laser,
                    }));
                    re_entered = true;
                }
                _ => {
                    // Skip items before the exact resume point inside the contour.
                    if matches!(it, MotionItem::LaserOff) && resume.arc_length_mm > 0.0 {
                        // Past the target contour without reaching arc_length_mm; restart at next.
                        re_entered = true;
                    }
                }
            }
        } else {
            resumed.push(it.clone());
        }
    }

    if resumed.len() <= 1 {
        // Fallback: replay from the contour marker directly.
        resumed = items[start_marker..].to_vec();
    }

    compile_items(&resumed, doc, machine, process, false, false, true)
}
