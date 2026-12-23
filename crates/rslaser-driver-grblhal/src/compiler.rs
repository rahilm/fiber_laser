//! `grblHAL` G-code backend compiler lowering [`CanonicalJobIr`] into [`GrblCompiledProgram`].

use crate::classifier::GrblHalClassifier;
use crate::protocol::{
    GRBL_DEFAULT_MAX_S, arc_extent_2d, arc_sweep_rad, exact_int, fmt_feed, fmt_mm, fmt_s,
    parse_gcode_words, sha256_hex, strip_gcode_comments,
};
use rslaser_hal::{
    ArtifactMetadata, Cmd, CompiledArtifact, DriverCommandClassifier, EmissionAudit, HalError,
    JobBackendCompiler, JobCursor, JobRunMode, MachineProfile, PreviewPoint,
};
use rslaser_model::{Document, LayerParams, Point, Segment, py312_fsum};
use rslaser_toolpath::{CutBlock, MotionItem};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// One compiled G-code line paired with timing and geometric cursor metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GrblCompiledLine {
    /// G-code line text without trailing newline.
    pub text: String,
    /// Wire length including the terminating `'\n'` byte.
    pub byte_len: usize,
    /// Estimated execution duration of this line in seconds.
    pub dt_s: f64,
    /// Cumulative geometric cursor reached after this line executes.
    pub cursor: JobCursor,
    /// Commanded laser power percentage (`0.0..=100.0`).
    pub power_pct: f64,
    /// True if laser emission is commanded active during this line.
    pub emitting: bool,
}

/// Native compiled artifact produced by [`GrblHalCompiler`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GrblCompiledProgram {
    pub lines: Vec<GrblCompiledLine>,
    pub s_max: f64,
    pub run_mode: JobRunMode,
    pub total_duration_s: f64,
    pub total_cut_mm: f64,
    pub total_rapid_mm: f64,
    pub extent_min_mm: [f64; 3],
    pub extent_max_mm: [f64; 3],
    pub artifact_digest: String,
}

impl GrblCompiledProgram {
    /// Join all compiled lines with `\n` (including a trailing `\n` when non-empty).
    pub fn to_gcode_string(&self) -> String {
        let mut out = String::new();
        for line in &self.lines {
            out.push_str(&line.text);
            out.push('\n');
        }
        out
    }

    /// Total wire byte length across all compiled lines (including `'\n'` delimiters).
    pub fn total_wire_bytes(&self) -> usize {
        self.lines.iter().map(|l| l.byte_len).sum()
    }
}

/// Compiler lowering [`CanonicalJobIr`] into `grblHAL` laser G-code programs.
#[derive(Debug, Default, Clone, Copy)]
pub struct GrblHalCompiler;

impl GrblHalCompiler {
    pub const fn new() -> Self {
        Self
    }

    fn read_s_max(profile: &MachineProfile) -> f64 {
        profile
            .driver_params
            .get("max_s_value")
            .and_then(toml_as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(GRBL_DEFAULT_MAX_S)
    }

    fn read_rapid_feed_mm_min(profile: &MachineProfile) -> f64 {
        profile
            .driver_params
            .get("rapid_feed_mm_min")
            .and_then(toml_as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(6000.0)
    }

    fn read_frame_feed_mm_min(profile: &MachineProfile) -> f64 {
        profile
            .driver_params
            .get("frame_feed_mm_min")
            .and_then(toml_as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(3000.0)
    }
}

fn toml_as_f64(v: &toml::Value) -> Option<f64> {
    match v {
        toml::Value::Float(f) => Some(*f),
        toml::Value::Integer(i) => Some(*i as f64),
        _ => None,
    }
}

struct CompileCtx<'a> {
    lines: Vec<GrblCompiledLine>,
    dts: Vec<f64>,
    cut_lens: Vec<f64>,
    rapid_lens: Vec<f64>,
    s_max: f64,
    rapid_feed_mm_min: f64,
    speed_scale: f64,
    power_scale: f64,
    allow_emission: bool,
    guarded_outputs: &'a [u32],
    layers: &'a BTreeMap<i32, LayerParams>,
    cur_layer: i32,
    pos: [f64; 3],
    laser_active: bool,
    block_index: usize,
    contour_index: usize,
    part_index: usize,
    arc_length_mm: f64,
}

impl<'a> CompileCtx<'a> {
    fn new(
        s_max: f64,
        rapid_feed_mm_min: f64,
        speed_scale: f64,
        power_scale: f64,
        allow_emission: bool,
        start_mm: [f64; 3],
        guarded_outputs: &'a [u32],
        layers: &'a BTreeMap<i32, LayerParams>,
    ) -> Self {
        Self {
            lines: Vec::new(),
            dts: Vec::new(),
            cut_lens: Vec::new(),
            rapid_lens: Vec::new(),
            s_max,
            rapid_feed_mm_min,
            speed_scale,
            power_scale,
            allow_emission,
            guarded_outputs,
            layers,
            cur_layer: 1,
            pos: start_mm,
            laser_active: false,
            block_index: 0,
            contour_index: 0,
            part_index: 0,
            arc_length_mm: 0.0,
        }
    }

    fn current_cursor(&self, line_idx: usize) -> JobCursor {
        JobCursor {
            block_index: self.block_index,
            contour_index: self.contour_index,
            part_index: self.part_index,
            arc_length_mm: self.arc_length_mm,
            driver_native_index: Some(line_idx as u64),
        }
    }

    fn push_line(&mut self, text: String, dt_s: f64, power_pct: f64, emitting: bool) {
        let idx = self.lines.len();
        let byte_len = text.len() + 1;
        let clean_dt = if dt_s.is_finite() && dt_s > 0.0 {
            dt_s
        } else {
            0.0
        };
        let cursor = self.current_cursor(idx);
        self.dts.push(clean_dt);
        self.lines.push(GrblCompiledLine {
            text,
            byte_len,
            dt_s: clean_dt,
            cursor,
            power_pct,
            emitting,
        });
    }

    fn layer_params(&self, layer_id: i32) -> (f64, f64) {
        if let Some(lp) = self.layers.get(&layer_id) {
            (lp.speed.max(0.01), lp.power_pct.clamp(0.0, 100.0))
        } else {
            (100.0, 100.0)
        }
    }

    fn scaled_power(&self, base_pct: f64) -> (f64, f64) {
        if !self.allow_emission {
            return (0.0, 0.0);
        }
        let pct = (base_pct * self.power_scale).clamp(0.0, 100.0);
        let s = (pct / 100.0) * self.s_max;
        (pct, s)
    }

    fn emit_laser_off(&mut self) {
        if self.laser_active || self.lines.is_empty() {
            self.push_line("M5 S0".to_string(), 0.0, 0.0, false);
            self.laser_active = false;
        }
    }

    fn ensure_dynamic_laser_on(&mut self, s_val: f64, power_pct: f64) {
        if !self.allow_emission || s_val <= 0.0 {
            return;
        }
        if !self.laser_active {
            self.push_line(format!("M4 S{}", fmt_s(s_val)), 0.0, power_pct, true);
            self.laser_active = true;
        }
    }

    fn emit_rapid(&mut self, target: Point) {
        if self.laser_active {
            self.emit_laser_off();
        }
        let dist = (target.x - self.pos[0]).hypot(target.y - self.pos[1]);
        let rapid_mm_s = (self.rapid_feed_mm_min / 60.0).max(1e-3);
        let dt_s = dist / rapid_mm_s;
        self.rapid_lens.push(dist);
        self.pos[0] = target.x;
        self.pos[1] = target.y;
        self.push_line(
            format!("G0 X{} Y{} S0", fmt_mm(target.x), fmt_mm(target.y)),
            dt_s,
            0.0,
            false,
        );
    }

    fn emit_cut_line(&mut self, start: Point, end: Point, feed_mm_s: f64, layer: i32, laser: bool) {
        if (start.x - self.pos[0]).hypot(start.y - self.pos[1]) > 1e-4 {
            self.emit_rapid(start);
        }
        let (layer_speed, layer_power) = self.layer_params(layer);
        let speed_mm_s = (if feed_mm_s > 0.0 {
            feed_mm_s
        } else {
            layer_speed
        }) * self.speed_scale;
        let feed_mm_min = (speed_mm_s * 60.0).max(1.0);
        let dist = (end.x - start.x).hypot(end.y - start.y);
        let dt_s = dist / (feed_mm_min / 60.0);

        let (pct, s_val) = if laser {
            self.scaled_power(layer_power)
        } else {
            (0.0, 0.0)
        };
        let emitting = self.allow_emission && laser && s_val > 0.0;
        if emitting {
            self.ensure_dynamic_laser_on(s_val, pct);
        } else if self.laser_active {
            self.emit_laser_off();
        }

        self.cut_lens.push(dist);
        self.arc_length_mm += dist;
        self.pos[0] = end.x;
        self.pos[1] = end.y;
        self.push_line(
            format!(
                "G1 X{} Y{} F{} S{}",
                fmt_mm(end.x),
                fmt_mm(end.y),
                fmt_feed(feed_mm_min),
                fmt_s(s_val),
            ),
            dt_s,
            pct,
            emitting,
        );
    }

    fn emit_cut_arc(
        &mut self,
        start: Point,
        end: Point,
        center: Point,
        ccw: bool,
        feed_mm_s: f64,
        layer: i32,
        laser: bool,
    ) {
        if (start.x - self.pos[0]).hypot(start.y - self.pos[1]) > 1e-4 {
            self.emit_rapid(start);
        }
        let (layer_speed, layer_power) = self.layer_params(layer);
        let speed_mm_s = (if feed_mm_s > 0.0 {
            feed_mm_s
        } else {
            layer_speed
        }) * self.speed_scale;
        let feed_mm_min = (speed_mm_s * 60.0).max(1.0);
        let i_off = center.x - start.x;
        let j_off = center.y - start.y;
        let r = i_off.hypot(j_off);
        let sweep = arc_sweep_rad(
            [start.x, start.y],
            [end.x, end.y],
            [center.x, center.y],
            ccw,
        );
        let dist = sweep.abs() * r;
        let dt_s = dist / (feed_mm_min / 60.0);

        let (pct, s_val) = if laser {
            self.scaled_power(layer_power)
        } else {
            (0.0, 0.0)
        };
        let emitting = self.allow_emission && laser && s_val > 0.0;
        if emitting {
            self.ensure_dynamic_laser_on(s_val, pct);
        } else if self.laser_active {
            self.emit_laser_off();
        }

        let cmd = if ccw { "G3" } else { "G2" };
        self.cut_lens.push(dist);
        self.arc_length_mm += dist;
        self.pos[0] = end.x;
        self.pos[1] = end.y;
        self.push_line(
            format!(
                "{cmd} X{} Y{} I{} J{} F{} S{}",
                fmt_mm(end.x),
                fmt_mm(end.y),
                fmt_mm(i_off),
                fmt_mm(j_off),
                fmt_feed(feed_mm_min),
                fmt_s(s_val),
            ),
            dt_s,
            pct,
            emitting,
        );
    }

    fn emit_item(&mut self, item: &MotionItem) {
        match item {
            MotionItem::Rapid(r) => self.emit_rapid(r.end),
            MotionItem::CutMove(m) => {
                self.cur_layer = m.layer;
                self.emit_cut_line(m.start, m.end, m.feed, m.layer, m.laser);
            }
            MotionItem::CutArc(a) => {
                self.cur_layer = a.layer;
                self.emit_cut_arc(a.start, a.end, a.center, a.ccw, a.feed, a.layer, a.laser);
            }
            MotionItem::CutSpline(s) => {
                self.cur_layer = s.layer;
                let pts = if !s.sampled.is_empty() {
                    &s.sampled
                } else {
                    &s.ctrl
                };
                for w in pts.windows(2) {
                    self.emit_cut_line(w[0], w[1], s.feed, s.layer, s.laser);
                }
            }
            MotionItem::LayerChange(lc) => {
                self.cur_layer = lc.layer;
            }
            MotionItem::Pierce(p) => {
                self.cur_layer = p.layer;
                if (p.point.x - self.pos[0]).hypot(p.point.y - self.pos[1]) > 1e-4 {
                    self.emit_rapid(p.point);
                }
                if self.allow_emission && p.time_s > 0.0 {
                    let (_, layer_power) = self.layer_params(p.layer);
                    let (pct, s_val) = self.scaled_power(layer_power);
                    if s_val > 0.0 {
                        self.ensure_dynamic_laser_on(s_val, pct);
                        self.push_line(format!("G4 P{}", fmt_mm(p.time_s)), p.time_s, pct, true);
                    }
                }
            }
            MotionItem::LaserOn(lo) => {
                self.cur_layer = lo.layer;
                if self.allow_emission {
                    let (_, layer_power) = self.layer_params(lo.layer);
                    let (pct, s_val) = self.scaled_power(layer_power);
                    self.ensure_dynamic_laser_on(s_val, pct);
                }
            }
            MotionItem::LaserOff => {
                self.emit_laser_off();
            }
            MotionItem::Delay(d) => {
                if d.seconds > 0.0 {
                    let emitting = self.laser_active && self.allow_emission;
                    let pct = if emitting {
                        let (_, base_p) = self.layer_params(self.cur_layer);
                        self.scaled_power(base_p).0
                    } else {
                        0.0
                    };
                    self.push_line(
                        format!("G4 P{}", fmt_mm(d.seconds)),
                        d.seconds,
                        pct,
                        emitting,
                    );
                }
            }
            MotionItem::Io(io) => {
                let port = u32::from(io.port);
                if !self.allow_emission && self.guarded_outputs.contains(&port) && io.value {
                    return;
                }
                let line = match (port, io.value) {
                    (7, true) => "M7".to_string(),
                    (8, true) => "M8".to_string(),
                    (7 | 8, false) => "M9".to_string(),
                    (p, true) => format!("M64 P{p}"),
                    (p, false) => format!("M65 P{p}"),
                };
                self.push_line(line, 0.0, 0.0, false);
            }
            MotionItem::Follow(_) => {}
            MotionItem::Marker(mk) => {
                if mk.part >= 0 {
                    self.part_index = mk.part as usize;
                }
                if mk.contour >= 0 {
                    self.contour_index = mk.contour as usize;
                }
            }
        }
    }

    fn emit_block(&mut self, block_idx: usize, block: &CutBlock) {
        self.block_index = block_idx;
        self.part_index = block.part_index;
        self.contour_index = block.contour_index;
        self.cur_layer = block.layer;
        for item in &block.items {
            self.emit_item(item);
        }
        if self.laser_active {
            self.emit_laser_off();
        }
    }

    fn emit_document(&mut self, doc: &Document, selected_only: bool) {
        let mut block_idx = 0usize;
        for (p_idx, part) in doc.parts.iter().enumerate() {
            if selected_only && !part.selected {
                continue;
            }
            for (c_idx, contour) in part.contours.iter().enumerate() {
                if contour.segments.is_empty() {
                    continue;
                }
                self.block_index = block_idx;
                self.part_index = p_idx;
                self.contour_index = c_idx;
                let layer_id = contour.layer.or(part.layer).unwrap_or(part.craft.layer);
                self.cur_layer = layer_id;
                let feed_mm_s = self
                    .layers
                    .get(&layer_id)
                    .or_else(|| doc.layers.get(&layer_id))
                    .map(|lp| lp.speed)
                    .unwrap_or(100.0);

                if let Some(first) = contour.segments.first() {
                    self.emit_rapid(first.start());
                }
                for seg in &contour.segments {
                    match seg {
                        Segment::Line(l) => {
                            self.emit_cut_line(l.start, l.end, feed_mm_s, layer_id, true);
                        }
                        Segment::Arc(a) => {
                            self.emit_cut_arc(
                                a.start, a.end, a.center, a.ccw, feed_mm_s, layer_id, true,
                            );
                        }
                    }
                }
                self.emit_laser_off();
                block_idx += 1;
            }
        }
    }

    fn finish(self, run_mode: JobRunMode) -> GrblCompiledProgram {
        let total_duration_s = py312_fsum(self.dts.iter().copied());
        let total_cut_mm = py312_fsum(self.cut_lens.iter().copied());
        let total_rapid_mm = py312_fsum(self.rapid_lens.iter().copied());
        let (extent_min_mm, extent_max_mm) =
            compute_gcode_extent(&self.lines).unwrap_or(([0.0, 0.0, 0.0], [0.0, 0.0, 0.0]));

        let mut joined = String::new();
        for l in &self.lines {
            joined.push_str(&l.text);
            joined.push('\n');
        }
        let artifact_digest = sha256_hex(joined.as_bytes());

        GrblCompiledProgram {
            lines: self.lines,
            s_max: self.s_max,
            run_mode,
            total_duration_s,
            total_cut_mm,
            total_rapid_mm,
            extent_min_mm,
            extent_max_mm,
            artifact_digest,
        }
    }
}

fn job_bbox_2d(ir: &rslaser_hal::CanonicalJobIr) -> [f64; 4] {
    let mut has_pt = false;
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;

    let mut include_pt = |x: f64, y: f64| {
        if x.is_finite() && y.is_finite() {
            has_pt = true;
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
    };

    let mut include_item = |item: &MotionItem| match item {
        MotionItem::Rapid(r) => {
            include_pt(r.start.x, r.start.y);
            include_pt(r.end.x, r.end.y);
        }
        MotionItem::CutMove(m) => {
            include_pt(m.start.x, m.start.y);
            include_pt(m.end.x, m.end.y);
        }
        MotionItem::CutArc(a) => {
            let ext = arc_extent_2d(
                [a.start.x, a.start.y],
                [a.end.x, a.end.y],
                [a.center.x, a.center.y],
                a.ccw,
            );
            include_pt(ext[0], ext[1]);
            include_pt(ext[2], ext[3]);
        }
        MotionItem::CutSpline(s) => {
            let pts = if !s.sampled.is_empty() {
                &s.sampled
            } else {
                &s.ctrl
            };
            for p in pts {
                include_pt(p.x, p.y);
            }
        }
        MotionItem::Pierce(p) => include_pt(p.point.x, p.point.y),
        _ => {}
    };

    if !ir.plan.blocks.is_empty() {
        for block in &ir.plan.blocks {
            for item in &block.items {
                include_item(item);
            }
        }
    } else if !ir.plan.items.is_empty() {
        for item in &ir.plan.items {
            include_item(item);
        }
    } else if let Some(doc) = &ir.document {
        for part in &doc.parts {
            if ir.selected_only && !part.selected {
                continue;
            }
            for contour in &part.contours {
                for seg in &contour.segments {
                    match seg {
                        Segment::Line(l) => {
                            include_pt(l.start.x, l.start.y);
                            include_pt(l.end.x, l.end.y);
                        }
                        Segment::Arc(a) => {
                            let ext = arc_extent_2d(
                                [a.start.x, a.start.y],
                                [a.end.x, a.end.y],
                                [a.center.x, a.center.y],
                                a.ccw,
                            );
                            include_pt(ext[0], ext[1]);
                            include_pt(ext[2], ext[3]);
                        }
                    }
                }
            }
        }
    }

    if has_pt {
        [min_x, min_y, max_x, max_y]
    } else {
        [0.0, 0.0, 0.0, 0.0]
    }
}

/// Parse an arc center from `I`/`J` incremental offsets or an `R` radius word.
pub(crate) fn resolve_arc_center(
    start: [f64; 2],
    end: [f64; 2],
    i_off: Option<f64>,
    j_off: Option<f64>,
    r_word: Option<f64>,
    ccw: bool,
) -> Option<[f64; 2]> {
    if i_off.is_some() || j_off.is_some() {
        return Some([
            start[0] + i_off.unwrap_or(0.0),
            start[1] + j_off.unwrap_or(0.0),
        ]);
    }
    let r_raw = r_word?;
    let r = r_raw.abs();
    let dx = end[0] - start[0];
    let dy = end[1] - start[1];
    let chord = dx.hypot(dy);
    if chord < 1e-9 || r < chord * 0.5 - 1e-6 {
        return None;
    }
    let h = (r * r - (0.5 * chord) * (0.5 * chord)).max(0.0).sqrt();
    let mx = start[0] + 0.5 * dx;
    let my = start[1] + 0.5 * dy;
    let nx = -dy / chord;
    let ny = dx / chord;
    let sign = if (ccw && r_raw > 0.0) || (!ccw && r_raw < 0.0) {
        1.0
    } else {
        -1.0
    };
    Some([mx + sign * h * nx, my + sign * h * ny])
}

fn compute_gcode_extent(lines: &[GrblCompiledLine]) -> Result<([f64; 3], [f64; 3]), HalError> {
    let mut abs_mode = true;
    let mut unit_scale = 1.0_f64;
    let mut motion_mode = 0_i64;
    let mut pos = [0.0_f64; 3];
    let mut min_pt = [f64::INFINITY; 3];
    let mut max_pt = [f64::NEG_INFINITY; 3];
    let mut saw_motion = false;

    let mut include = |p: [f64; 3]| {
        saw_motion = true;
        for k in 0..3 {
            min_pt[k] = min_pt[k].min(p[k]);
            max_pt[k] = max_pt[k].max(p[k]);
        }
    };

    for line in lines {
        let stripped = strip_gcode_comments(&line.text)
            .map_err(|e| HalError::Protocol(format!("malformed G-code comment: {e}")))?;
        let trimmed = stripped.trim();
        if trimmed.is_empty() || trimmed.starts_with('$') {
            continue;
        }
        let words = parse_gcode_words(trimmed)
            .map_err(|e| HalError::Protocol(format!("malformed G-code line '{trimmed}': {e}")))?;

        let mut x: Option<f64> = None;
        let mut y: Option<f64> = None;
        let mut z: Option<f64> = None;
        let mut i_off: Option<f64> = None;
        let mut j_off: Option<f64> = None;
        let mut r_word: Option<f64> = None;
        let mut is_offset_cmd = false;
        let mut line_motion: Option<i64> = None;

        for (letter, val) in words {
            match letter {
                'G' => {
                    if let Some(g) = exact_int(val, 1e-9) {
                        match g {
                            0 | 1 | 2 | 3 => {
                                motion_mode = g;
                                line_motion = Some(g);
                            }
                            10 | 92 => is_offset_cmd = true,
                            20 => unit_scale = 25.4,
                            21 => unit_scale = 1.0,
                            90 => abs_mode = true,
                            91 => abs_mode = false,
                            _ => {}
                        }
                    }
                }
                'X' => x = Some(val * unit_scale),
                'Y' => y = Some(val * unit_scale),
                'Z' => z = Some(val * unit_scale),
                'I' => i_off = Some(val * unit_scale),
                'J' => j_off = Some(val * unit_scale),
                'R' => r_word = Some(val * unit_scale),
                _ => {}
            }
        }

        if is_offset_cmd && line_motion.is_none() {
            continue;
        }
        let has_axis =
            x.is_some() || y.is_some() || z.is_some() || i_off.is_some() || j_off.is_some();
        if !has_axis && line_motion.is_none() {
            continue;
        }

        let start = pos;
        let next = [
            match x {
                Some(v) if abs_mode => v,
                Some(v) => pos[0] + v,
                None => pos[0],
            },
            match y {
                Some(v) if abs_mode => v,
                Some(v) => pos[1] + v,
                None => pos[1],
            },
            match z {
                Some(v) if abs_mode => v,
                Some(v) => pos[2] + v,
                None => pos[2],
            },
        ];

        include(start);
        include(next);
        if matches!(motion_mode, 2 | 3) && (i_off.is_some() || j_off.is_some() || r_word.is_some())
        {
            let ccw = motion_mode == 3;
            if let Some(center) = resolve_arc_center(
                [start[0], start[1]],
                [next[0], next[1]],
                i_off,
                j_off,
                r_word,
                ccw,
            ) {
                let ext = arc_extent_2d([start[0], start[1]], [next[0], next[1]], center, ccw);
                include([ext[0], ext[1], next[2]]);
                include([ext[2], ext[3], next[2]]);
            }
        }
        pos = next;
    }

    if saw_motion {
        Ok((min_pt, max_pt))
    } else {
        Ok(([0.0; 3], [0.0; 3]))
    }
}

impl JobBackendCompiler for GrblHalCompiler {
    fn driver_kind(&self) -> &str {
        "grblhal"
    }

    fn compile(
        &self,
        ir: &rslaser_hal::CanonicalJobIr,
        profile: &MachineProfile,
    ) -> Result<CompiledArtifact, HalError> {
        let s_max = Self::read_s_max(profile);
        let rapid_feed = Self::read_rapid_feed_mm_min(profile);
        let frame_feed = Self::read_frame_feed_mm_min(profile);
        let speed_scale = (ir.speed_override_pct / 100.0).clamp(0.01, 10.0);
        let power_scale = (ir.power_override_pct / 100.0).clamp(0.0, 2.0);
        let allow_emission = ir.run_mode.emits_by_intent();

        let mut merged_layers: BTreeMap<i32, LayerParams> = BTreeMap::new();
        if let Some(doc) = &ir.document {
            for (k, v) in &doc.layers {
                merged_layers.insert(*k, v.clone());
            }
        }
        for (k, v) in &ir.layers {
            merged_layers.insert(*k, v.clone());
        }

        let mut ctx = CompileCtx::new(
            s_max,
            rapid_feed,
            speed_scale,
            power_scale,
            allow_emission,
            ir.start_mm,
            &profile.guarded_outputs,
            &merged_layers,
        );

        // Mandatory safe preamble for all run modes.
        ctx.push_line("G21".to_string(), 0.0, 0.0, false);
        ctx.push_line("G90".to_string(), 0.0, 0.0, false);
        ctx.push_line("M5 S0".to_string(), 0.0, 0.0, false);

        match ir.run_mode {
            JobRunMode::Frame => {
                let [min_x, min_y, max_x, max_y] = job_bbox_2d(ir);
                let c0 = Point::new(min_x, min_y);
                let c1 = Point::new(max_x, min_y);
                let c2 = Point::new(max_x, max_y);
                let c3 = Point::new(min_x, max_y);
                let feed_mm_s = (frame_feed / 60.0) * speed_scale;
                ctx.emit_rapid(c0);
                for (a, b) in [(c0, c1), (c1, c2), (c2, c3), (c3, c0)] {
                    ctx.emit_cut_line(a, b, feed_mm_s, 1, false);
                }
            }
            JobRunMode::LaserTest => {
                let dur = ir
                    .metadata
                    .get("duration_s")
                    .and_then(|v| v.as_f64())
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .unwrap_or(0.1);
                let base_pct = ir
                    .metadata
                    .get("power_pct")
                    .and_then(|v| v.as_f64())
                    .filter(|v| v.is_finite() && *v >= 0.0)
                    .unwrap_or(10.0);
                let (pct, s_val) = ctx.scaled_power(base_pct);
                if s_val > 0.0 {
                    ctx.push_line(format!("M4 S{}", fmt_s(s_val)), 0.0, pct, true);
                    ctx.laser_active = true;
                    ctx.push_line(format!("G4 P{}", fmt_mm(dur)), dur, pct, true);
                }
            }
            JobRunMode::Cut | JobRunMode::DryRun => {
                let resume_block = ir.resume_from.as_ref().map(|c| c.block_index).unwrap_or(0);
                if !ir.plan.blocks.is_empty() {
                    for (idx, block) in ir.plan.blocks.iter().enumerate() {
                        if idx < resume_block {
                            continue;
                        }
                        ctx.emit_block(idx, block);
                    }
                } else if !ir.plan.items.is_empty() {
                    for item in &ir.plan.items {
                        ctx.emit_item(item);
                    }
                } else if let Some(doc) = &ir.document {
                    ctx.emit_document(doc, ir.selected_only);
                }
            }
        }

        // Mandatory safe footer shutting laser emission off.
        ctx.push_line("M5 S0".to_string(), 0.0, 0.0, false);

        let program = ctx.finish(ir.run_mode);
        let meta = ArtifactMetadata {
            driver_kind: "grblhal".to_string(),
            run_mode: program.run_mode,
            estimated_duration_s: program.total_duration_s,
            total_cut_mm: program.total_cut_mm,
            total_rapid_mm: program.total_rapid_mm,
            item_count: program.lines.len(),
            byte_len: program.total_wire_bytes(),
            extent_min_mm: program.extent_min_mm,
            extent_max_mm: program.extent_max_mm,
            sha256_hex: program.artifact_digest.clone(),
            extra: BTreeMap::new(),
        };
        Ok(CompiledArtifact::new(meta, program))
    }

    fn audit_emission(
        &self,
        artifact: &CompiledArtifact,
        guarded_outputs: &[u32],
    ) -> Result<EmissionAudit, HalError> {
        let program = artifact
            .downcast_ref::<GrblCompiledProgram>()
            .ok_or_else(|| HalError::ArtifactTypeMismatch {
                expected: std::any::type_name::<GrblCompiledProgram>(),
                actual: artifact.type_name(),
            })?;

        let classifier = GrblHalClassifier::new();
        let mut audit = EmissionAudit::default();
        let mut modal_spindle_on = false;
        let mut modal_s = 0.0_f64;

        for (idx, line) in program.lines.iter().enumerate() {
            let cmd = classifier.classify_raw(line.text.as_bytes(), guarded_outputs);
            if cmd.contains(Cmd::EMISSION) {
                audit.emits = true;
                audit.reasons.push(format!(
                    "line {idx} ('{}') classified as {}",
                    line.text,
                    cmd.label()
                ));
            }

            let Ok(stripped) = strip_gcode_comments(&line.text) else {
                audit.emits = true;
                audit
                    .reasons
                    .push(format!("line {idx} has malformed comment (fail-closed)"));
                continue;
            };
            let trimmed = stripped.trim();
            if trimmed.is_empty() || trimmed.starts_with('$') {
                continue;
            }
            let Ok(words) = parse_gcode_words(trimmed) else {
                audit.emits = true;
                audit
                    .reasons
                    .push(format!("line {idx} failed G-code parse (fail-closed)"));
                continue;
            };

            let mut p_word: Option<u32> = None;
            let mut io_on = false;
            for (letter, val) in &words {
                match *letter {
                    'M' => {
                        if let Some(m) = exact_int(*val, 1e-9) {
                            match m {
                                3 | 4 => {
                                    modal_spindle_on = true;
                                    audit.has_laser_on = true;
                                }
                                5 | 2 | 30 => {
                                    modal_spindle_on = false;
                                }
                                7 => {
                                    if guarded_outputs.contains(&7)
                                        && !audit.guarded_outputs_hit.contains(&7)
                                    {
                                        audit.guarded_outputs_hit.push(7);
                                    }
                                }
                                8 => {
                                    if guarded_outputs.contains(&8)
                                        && !audit.guarded_outputs_hit.contains(&8)
                                    {
                                        audit.guarded_outputs_hit.push(8);
                                    }
                                }
                                62..=64 => io_on = true,
                                _ => {}
                            }
                        }
                    }
                    'S' => {
                        if *val > 0.0 {
                            modal_s = *val;
                            let pct = (*val / program.s_max * 100.0).min(100.0);
                            audit.max_power_pct = audit.max_power_pct.max(pct);
                        } else if *val == 0.0 {
                            modal_s = 0.0;
                        }
                    }
                    'P' => {
                        if let Some(p) = exact_int(*val, 1e-9) {
                            if p >= 0 && p <= u32::MAX as i64 {
                                p_word = Some(p as u32);
                            }
                        }
                    }
                    _ => {}
                }
            }
            if io_on {
                if let Some(pin) = p_word {
                    if guarded_outputs.contains(&pin) && !audit.guarded_outputs_hit.contains(&pin) {
                        audit.guarded_outputs_hit.push(pin);
                    }
                }
            }
            if modal_spindle_on && modal_s > 0.0 {
                audit.emits = true;
                audit.has_laser_on = true;
                let pct = (modal_s / program.s_max * 100.0).min(100.0);
                audit.max_power_pct = audit.max_power_pct.max(pct);
            }
        }

        Ok(audit)
    }

    fn compiled_extent_mm(
        &self,
        artifact: &CompiledArtifact,
    ) -> Result<([f64; 3], [f64; 3]), HalError> {
        let program = artifact
            .downcast_ref::<GrblCompiledProgram>()
            .ok_or_else(|| HalError::ArtifactTypeMismatch {
                expected: std::any::type_name::<GrblCompiledProgram>(),
                actual: artifact.type_name(),
            })?;
        compute_gcode_extent(&program.lines)
    }

    fn timeline_samples(
        &self,
        artifact: &CompiledArtifact,
        max_samples: usize,
    ) -> Vec<PreviewPoint> {
        let Some(program) = artifact.downcast_ref::<GrblCompiledProgram>() else {
            return Vec::new();
        };
        if max_samples == 0 || program.lines.is_empty() {
            return Vec::new();
        }

        struct TrajSeg {
            t0: f64,
            t1: f64,
            start: [f64; 2],
            end: [f64; 2],
            arc: Option<([f64; 2], f64, f64, f64)>, // (center, r, a0, sweep)
            power_pct: f64,
            emitting: bool,
        }

        let mut abs_mode = true;
        let mut unit_scale = 1.0_f64;
        let mut motion_mode = 0_i64;
        let mut spindle_on = false;
        let mut s_val = 0.0_f64;
        let mut pos = [0.0_f64; 2];
        let mut t = 0.0_f64;
        let mut segs: Vec<TrajSeg> = Vec::new();

        for line in &program.lines {
            let Ok(stripped) = strip_gcode_comments(&line.text) else {
                continue;
            };
            let trimmed = stripped.trim();
            if trimmed.is_empty() || trimmed.starts_with('$') {
                continue;
            }
            let Ok(words) = parse_gcode_words(trimmed) else {
                continue;
            };

            let mut x: Option<f64> = None;
            let mut y: Option<f64> = None;
            let mut i_off: Option<f64> = None;
            let mut j_off: Option<f64> = None;
            let mut r_word: Option<f64> = None;
            let mut is_offset = false;
            let mut line_motion: Option<i64> = None;
            let mut dwell_s: Option<f64> = None;

            for (letter, val) in words {
                match letter {
                    'G' => {
                        if let Some(g) = exact_int(val, 1e-9) {
                            match g {
                                0 | 1 | 2 | 3 => {
                                    motion_mode = g;
                                    line_motion = Some(g);
                                }
                                4 => dwell_s = Some(line.dt_s),
                                10 | 92 => is_offset = true,
                                20 => unit_scale = 25.4,
                                21 => unit_scale = 1.0,
                                90 => abs_mode = true,
                                91 => abs_mode = false,
                                _ => {}
                            }
                        }
                    }
                    'M' => {
                        if let Some(m) = exact_int(val, 1e-9) {
                            match m {
                                3 | 4 => spindle_on = true,
                                2 | 5 | 30 => spindle_on = false,
                                _ => {}
                            }
                        }
                    }
                    'S' => s_val = val.max(0.0),
                    'X' => x = Some(val * unit_scale),
                    'Y' => y = Some(val * unit_scale),
                    'I' => i_off = Some(val * unit_scale),
                    'J' => j_off = Some(val * unit_scale),
                    'R' => r_word = Some(val * unit_scale),
                    'P' if dwell_s.is_some() => dwell_s = Some(val.max(0.0)),
                    _ => {}
                }
            }

            let pct = (s_val / program.s_max * 100.0).clamp(0.0, 100.0);
            let emitting = spindle_on && s_val > 0.0 && motion_mode != 0;

            if let Some(dt) = dwell_s {
                if dt > 0.0 {
                    segs.push(TrajSeg {
                        t0: t,
                        t1: t + dt,
                        start: pos,
                        end: pos,
                        arc: None,
                        power_pct: if spindle_on && s_val > 0.0 { pct } else { 0.0 },
                        emitting: spindle_on && s_val > 0.0,
                    });
                    t += dt;
                }
                continue;
            }

            if is_offset && line_motion.is_none() {
                continue;
            }
            if x.is_none() && y.is_none() && i_off.is_none() && j_off.is_none() {
                continue;
            }

            let next = [
                match x {
                    Some(v) if abs_mode => v,
                    Some(v) => pos[0] + v,
                    None => pos[0],
                },
                match y {
                    Some(v) if abs_mode => v,
                    Some(v) => pos[1] + v,
                    None => pos[1],
                },
            ];
            let dt = line.dt_s.max(0.0);
            let arc = if matches!(motion_mode, 2 | 3)
                && (i_off.is_some() || j_off.is_some() || r_word.is_some())
            {
                let ccw = motion_mode == 3;
                resolve_arc_center(pos, next, i_off, j_off, r_word, ccw).map(|c| {
                    let r = (pos[0] - c[0]).hypot(pos[1] - c[1]);
                    let a0 = (pos[1] - c[1]).atan2(pos[0] - c[0]);
                    let sw = arc_sweep_rad(pos, next, c, ccw);
                    (c, r, a0, sw)
                })
            } else {
                None
            };

            segs.push(TrajSeg {
                t0: t,
                t1: t + dt,
                start: pos,
                end: next,
                arc,
                power_pct: if emitting { pct } else { 0.0 },
                emitting,
            });
            t += dt;
            pos = next;
        }

        if segs.is_empty() {
            return vec![PreviewPoint {
                t_s: 0.0,
                x_mm: 0.0,
                y_mm: 0.0,
                power_pct: 0.0,
                emitting: false,
            }];
        }

        if t <= 1e-12 || max_samples == 1 {
            let last = segs.last().expect("non-empty");
            return vec![PreviewPoint {
                t_s: t,
                x_mm: last.end[0],
                y_mm: last.end[1],
                power_pct: last.power_pct,
                emitting: last.emitting,
            }];
        }

        let mut samples = Vec::with_capacity(max_samples);
        let mut seg_idx = 0usize;
        for k in 0..max_samples {
            let tk = t * (k as f64) / ((max_samples - 1) as f64);
            while seg_idx + 1 < segs.len() && segs[seg_idx].t1 < tk - 1e-12 {
                seg_idx += 1;
            }
            let seg = &segs[seg_idx];
            let dur = seg.t1 - seg.t0;
            let frac = if dur > 1e-12 {
                ((tk - seg.t0) / dur).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let (x_mm, y_mm) = if let Some((center, r, a0, sweep)) = seg.arc {
                let ang = a0 + sweep * frac;
                (center[0] + r * ang.cos(), center[1] + r * ang.sin())
            } else {
                (
                    seg.start[0] + (seg.end[0] - seg.start[0]) * frac,
                    seg.start[1] + (seg.end[1] - seg.start[1]) * frac,
                )
            };
            samples.push(PreviewPoint {
                t_s: tk,
                x_mm,
                y_mm,
                power_pct: seg.power_pct,
                emitting: seg.emitting,
            });
        }
        samples
    }
}
