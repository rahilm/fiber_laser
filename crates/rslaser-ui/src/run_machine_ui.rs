//! Run cockpit, `ScrubberWidget`, `LoadSheetCard`, `QueuePanel`, and Machine workspace
//! Tabs 0–5 (including HAL profile switcher preservation, coordinate systems,
//! Controller/ZF/AF/EC/Safety I/O monitors, full virtualized 1,129-parameter editor
//! with Engineer read-only / Service safety-diff confirmation & XML I/O,
//! merged alarm history with UTC timestamps & remedies, and guarded firmware upgrade).

use crate::dialogs_wizards::WizardKind;
use crate::icons;
use crate::plugin_host_ui::{
    PluginHostUiState, render_plugin_panel_inline, show_slot_contribution_pill,
};
use crate::safety_chrome::{HoldToFireButton, JogPad, STOP_RED_FILL, SafetyChromeEvent};
use crate::shell::{ThemeTokens, current_theme_from_ctx, format_machine_coord_ltr, state_tokens};
use crate::widgets::CurvePlot;
use crate::workspaces::MachineConnectionView;
use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Layout, Pos2, Rect, RichText, Role, Sense,
    Stroke, StrokeKind, WidgetInfo, pos2, vec2,
};
use indexmap::IndexMap;
use rslaser_cam_nc::cam::leads::{lead_in as cam_lead_in, lead_out as cam_lead_out};
use rslaser_diag_report::registers::{AXIS_NAMES, RO_EN, RO_KEYS};
use rslaser_formats_cad::params::{ParamDef, ParamRegistry, XmlParamFile};
use rslaser_geom::{contour_bbox, contour_contains_contour, is_ccw, rotate_start, seg_tangent};
use rslaser_hal::{
    AlarmEntry, BufferBoundModel, EndpointUri, KinematicModel, LaserSourceKind, MachineProfile,
};
use rslaser_machine::SafetyState;
use rslaser_model::{Craft, Document, Segment};
use rslaser_services::alarm_history::{AlarmHistory, AlarmHistoryEntry};
use rslaser_services::config::{
    DriverParamSpec, MachineConfig, UnitsConfig, driver_parameter_specs, read_profile_driver_param,
    write_profile_driver_param,
};
use rslaser_services::intake::{IntakeStatus, IntakeStore};
use rslaser_services::material_check::LoadSheetCardData;
use rslaser_services::plugin_manager::{ActiveSlotContribution, PluginManager};
use rslaser_services::queue::{JobQueue, QueueStatus};
use rslaser_services::technology::TechnologyStore;
use rslaser_services::usermodes::UserMode;
use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::Path;

/// Extended actions emitted by Run Cockpit & Machine Tab 4 for host routing (`RslaserApp`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunMachineExtraAction {
    QueueLoad(String),
    ReadParamsFromController,
}

/// Canonical preview playback speeds matching Python `preview_scrubber.py::SPEEDS`.
pub const SCRUBBER_SPEEDS: [f64; 6] = [1.0, 2.0, 5.0, 10.0, 20.0, 50.0];
/// Default speed index (`10×`).
pub const DEFAULT_SCRUBBER_SPEED_INDEX: usize = 3;

/// Coordinate system selector entries exposed on Machine Tab 1.
pub const COORD_SYSTEMS: [(&str, &str, &str); 8] = [
    ("floating", "Floating", "Work origin floats at current head"),
    ("manual", "Manual", "Manual program origin"),
    ("tool1", "Tool 1 (G54)", "Stored offset slot 1"),
    ("tool2", "Tool 2 (G55)", "Stored offset slot 2"),
    ("tool3", "Tool 3 (G56)", "Stored offset slot 3"),
    ("tool4", "Tool 4 (G57)", "Stored offset slot 4"),
    ("tool5", "Tool 5 (G58)", "Stored offset slot 5"),
    ("tool6", "Tool 6 (G59)", "Stored offset slot 6"),
];

/// Capacitive edge-seek modes exposed on Machine Tab 2.
pub const EDGE_SEEK_MODES: [(&str, &str); 4] = [
    ("cap_2pt", "2-point edge seek"),
    ("cap_3pt", "3-point edge seek"),
    ("cap_4pt", "4-point sheet alignment"),
    ("cap_corner", "Corner center seek"),
];

/// Resume / recut strategy from RunCanvas contour selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResumeMode {
    ContourStart,
    RecutSingle,
    CutRemaining,
    ResumeHere,
}

impl ResumeMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ContourStart => "contour_start",
            Self::RecutSingle => "recut_single",
            Self::CutRemaining => "cut_remaining",
            Self::ResumeHere => "resume_here",
        }
    }
}

/// One pending parameter change reviewed in the Tab 4 safety-diff confirmation modal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamDiffEntry {
    pub file: String,
    pub category: String,
    pub key: String,
    pub label: String,
    pub old_value: String,
    pub new_value: String,
    pub unit: String,
}

/// Active sub-tab on Machine Tab 3 (Live Hardware Monitors).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MonitorTab {
    #[default]
    Controller,
    ZfFollower,
    AfAutofocus,
    EcEthercat,
    SafetyIo,
}

/// Typed actions emitted by the Run cockpit and Machine Tabs 0–5 for `RslaserApp` routing.
#[derive(Debug, Clone, PartialEq)]
pub enum RunMachineAction {
    Safety(SafetyChromeEvent),
    Command(String),
    Connect {
        endpoint: String,
    },
    Disconnect,
    PingNetcheck,
    HomeAxis(String),
    JogStep {
        axis: String,
        direction: i32,
        step_mm: f64,
        fast: bool,
    },
    SetOrigin,
    GoOrigin,
    SelectCoordSystem {
        id: String,
        offset_x_mm: f64,
        offset_y_mm: f64,
    },
    OpenWizard(WizardKind),
    OpenSafetyIo,
    OpenSettings,
    OpenSettingsImport,
    SwitchProfile(String),
    ConfirmSheet {
        material: String,
        thickness_mm: f64,
        width_mm: f64,
        height_mm: f64,
    },
    OverrideMaterialMismatch {
        reason: String,
    },
    RecutContour {
        part_index: usize,
        contour_index: usize,
    },
    ResumeHere {
        part_index: usize,
        contour_index: usize,
        mode: ResumeMode,
    },
    QueueMoveUp(String),
    QueueMoveDown(String),
    QueueSkip(String),
    QueueRetry(String),
    QueueConfirmNext,
    QueueRemove(String),
    ApproveIntake(String),
    RejectIntake(String),
    ExportParamsXml,
    ImportParamsXml,
    WriteParamsDiff(Vec<ParamDiffEntry>),
    ResetFault,
    ClearAlarms,
    StartFirmwareUpgrade,
    OpenPluginWorkspace {
        plugin_id: String,
        workspace_id: String,
    },
    SaveMachineProfile(MachineProfile),
    CreateMachineProfile {
        driver_kind: String,
    },
    DuplicateMachineProfile(String),
    DeleteMachineProfile(String),
    ExportDriverParams,
    ImportDriverParams,
}

/// Flattened contour polyline in world millimetres used by `RunCanvas` and `ScrubberState`.
#[derive(Debug, Clone)]
pub struct RunContourGeom {
    pub part_index: usize,
    pub contour_index: usize,
    pub part_name: String,
    pub layer: i32,
    pub closed: bool,
    pub points_mm: Vec<[f64; 2]>,
    pub lead_in_pts_mm: Vec<[f64; 2]>,
    pub lead_out_pts_mm: Vec<[f64; 2]>,
    pub pierce_mm: [f64; 2],
    pub lead_error: bool,
    pub lead_in_len_mm: f64,
    pub body_len_mm: f64,
    pub lead_out_len_mm: f64,
    pub length_mm: f64,
    pub start_frac: f64,
    pub end_frac: f64,
}

impl RunContourGeom {
    pub fn exit_mm(&self) -> [f64; 2] {
        self.lead_out_pts_mm
            .last()
            .copied()
            .or_else(|| self.points_mm.last().copied())
            .unwrap_or(self.pierce_mm)
    }

    pub fn has_leads(&self) -> bool {
        self.lead_in_pts_mm.len() >= 2 || self.lead_out_pts_mm.len() >= 2
    }
}

fn polyline_len_mm(pts: &[[f64; 2]]) -> f64 {
    let mut len = 0.0_f64;
    for w in pts.windows(2) {
        let dx = w[1][0] - w[0][0];
        let dy = w[1][1] - w[0][1];
        len += (dx * dx + dy * dy).sqrt();
    }
    len
}

/// Sample lead segments finely (`0.08 mm` chord step on arcs) so small `1..5 mm` radius
/// Arc and Line+Arc lead-ins/lead-outs render as smooth curves on the Run canvas.
fn sample_segments_fine(segs: &[Segment], arc_step_mm: f64) -> Vec<[f64; 2]> {
    let mut out = Vec::new();
    let step = arc_step_mm.max(0.02);
    for (si, seg) in segs.iter().enumerate() {
        match seg {
            Segment::Line(l) => {
                if si == 0 {
                    out.push([l.start.x, l.start.y]);
                }
                out.push([l.end.x, l.end.y]);
            }
            Segment::Arc(a) => {
                let len = a.length().max(0.01);
                let n = ((len / step).ceil() as usize).clamp(8, 96);
                let k0 = usize::from(si > 0);
                for k in k0..=n {
                    let u = k as f64 / n as f64;
                    let p = a.point_at(u);
                    out.push([p.x, p.y]);
                }
            }
        }
    }
    out
}

/// Sample all contours from `doc` into world-space polylines with true Line/Arc/Line+Arc
/// lead-ins, lead-outs, pierce positions, and normalized timeline bounds.
pub fn extract_document_contours(doc: &Document) -> (Vec<RunContourGeom>, f64) {
    // Gather closed-contour bounding boxes once to compute exact containment depth quickly.
    let mut closed_entries: Vec<(usize, usize, rslaser_model::BBox, &rslaser_model::Contour)> =
        Vec::new();
    for (pi, part) in doc.parts.iter().enumerate() {
        for (ci, c) in part.contours.iter().enumerate() {
            if c.closed && !c.segments.is_empty() {
                closed_entries.push((pi, ci, contour_bbox(c), c));
            }
        }
    }
    let check_depth = closed_entries.len() <= 250;
    let mut depth_map: IndexMap<(usize, usize), usize> = IndexMap::new();
    if check_depth {
        for (i, &(pi, ci, bb_in, c_in)) in closed_entries.iter().enumerate() {
            let mut depth = 0usize;
            for (j, &(_, _, bb_out, c_out)) in closed_entries.iter().enumerate() {
                if i == j {
                    continue;
                }
                if bb_out.min.x <= bb_in.min.x + 1e-6
                    && bb_out.min.y <= bb_in.min.y + 1e-6
                    && bb_out.max.x >= bb_in.max.x - 1e-6
                    && bb_out.max.y >= bb_in.max.y - 1e-6
                    && (bb_out.width() > bb_in.width() + 1e-6
                        || bb_out.height() > bb_in.height() + 1e-6)
                    && contour_contains_contour(c_out, c_in, 0.25)
                {
                    depth += 1;
                }
            }
            depth_map.insert((pi, ci), depth);
        }
    }

    let mut contours = Vec::new();
    let mut lengths = Vec::new();

    for (pi, part) in doc.parts.iter().enumerate() {
        let pname = if part.name.is_empty() {
            format!("Part {}", pi + 1)
        } else {
            part.name.clone()
        };
        for (ci, c) in part.contours.iter().enumerate() {
            if c.segments.is_empty() {
                continue;
            }
            let craft: &Craft = c.craft.as_ref().unwrap_or(&part.craft);
            let layer = if c.craft.is_some() {
                craft.layer
            } else {
                part.layer.unwrap_or(part.craft.layer)
            };
            let raw_len = c.length();
            let body = if c.closed && raw_len > 1e-6 {
                if let Some(sp) = craft.start_param {
                    let walk = sp.rem_euclid(1.0) * raw_len;
                    rotate_start(c, walk)
                } else {
                    c.clone()
                }
            } else {
                c.clone()
            };
            let pts = sample_contour_points(&body, 0.5);
            if pts.len() < 2 {
                continue;
            }

            // Compute exact lead-in / lead-out via `rslaser_cam_nc::cam::leads` matching `toolpath.rs`
            let (lead_in_pts_mm, lead_out_pts_mm) = if body.closed && !body.segments.is_empty() {
                let depth = depth_map.get(&(pi, ci)).copied().unwrap_or(0);
                let ccw = is_ccw(&body, 0.02);
                let inside = ((depth & 1) == 0) ^ (!ccw);
                let p_start = body.segments[0].start();
                let d_in = seg_tangent(&body.segments[0], 0.0);
                let d_out = d_in;
                let li_segs = if craft.lead_in.kind != 0 {
                    cam_lead_in(p_start, d_in, &craft.lead_in, inside)
                } else {
                    Vec::new()
                };
                let lo_segs = if craft.lead_out.kind != 0 {
                    cam_lead_out(p_start, d_out, &craft.lead_out, inside)
                } else {
                    Vec::new()
                };
                (
                    sample_segments_fine(&li_segs, 0.08),
                    sample_segments_fine(&lo_segs, 0.08),
                )
            } else {
                (Vec::new(), Vec::new())
            };

            let lead_in_len_mm = polyline_len_mm(&lead_in_pts_mm);
            let body_len_mm = polyline_len_mm(&pts);
            let lead_out_len_mm = polyline_len_mm(&lead_out_pts_mm);
            let total_c_len = (lead_in_len_mm + body_len_mm + lead_out_len_mm).max(0.01);
            let pierce_mm = lead_in_pts_mm.first().copied().unwrap_or(pts[0]);

            lengths.push(total_c_len);
            contours.push(RunContourGeom {
                part_index: pi,
                contour_index: ci,
                part_name: pname.clone(),
                layer,
                closed: c.closed,
                points_mm: pts,
                lead_in_pts_mm,
                lead_out_pts_mm,
                pierce_mm,
                lead_error: craft.lead_error,
                lead_in_len_mm,
                body_len_mm,
                lead_out_len_mm,
                length_mm: total_c_len,
                start_frac: 0.0,
                end_frac: 1.0,
            });
        }
        // Include bounding frame for raster-only engraving parts.
        if part.contours.is_empty()
            && let Some(ref raster) = part.raster
            && !raster.frame.is_empty()
        {
            let layer = part.layer.unwrap_or(part.craft.layer);
            let x0 = raster.frame.min.x;
            let y0 = raster.frame.min.y;
            let x1 = raster.frame.max.x;
            let y1 = raster.frame.max.y;
            let pts = vec![[x0, y0], [x1, y0], [x1, y1], [x0, y1], [x0, y0]];
            let len = (2.0 * ((x1 - x0).abs() + (y1 - y0).abs())).max(0.01);
            lengths.push(len);
            contours.push(RunContourGeom {
                part_index: pi,
                contour_index: 0,
                part_name: format!("{pname} (raster)"),
                layer,
                closed: true,
                points_mm: pts,
                lead_in_pts_mm: Vec::new(),
                lead_out_pts_mm: Vec::new(),
                pierce_mm: [x0, y0],
                lead_error: false,
                lead_in_len_mm: 0.0,
                body_len_mm: len,
                lead_out_len_mm: 0.0,
                length_mm: len,
                start_frac: 0.0,
                end_frac: 1.0,
            });
        }
    }

    let total_len = rslaser_model::py312_fsum_slice(&lengths);
    if total_len > 0.0 {
        let mut acc = 0.0_f64;
        for c in &mut contours {
            c.start_frac = acc / total_len;
            acc += c.length_mm;
            c.end_frac = (acc / total_len).min(1.0);
        }
    }
    (contours, total_len)
}

fn sample_contour_points(contour: &rslaser_model::Contour, tol_mm: f64) -> Vec<[f64; 2]> {
    let mut pts: Vec<[f64; 2]> = contour
        .points(tol_mm.max(0.1))
        .into_iter()
        .map(|p| [p.x, p.y])
        .collect();
    if contour.closed
        && pts.len() >= 3
        && let (Some(&first), Some(&last)) = (pts.first(), pts.last())
        && ((first[0] - last[0]).abs() > 1e-6 || (first[1] - last[1]).abs() > 1e-6)
    {
        pts.push(first);
    }
    pts
}

fn split_polyline_at_dist(pts: &[[f64; 2]], want: f64) -> (Vec<[f64; 2]>, Vec<[f64; 2]>, [f64; 2]) {
    if pts.len() < 2 {
        let p0 = pts.first().copied().unwrap_or([0.0, 0.0]);
        return (vec![p0], Vec::new(), p0);
    }
    let want = want.max(0.0);
    let mut prefix = vec![pts[0]];
    let mut suffix = Vec::new();
    let mut walked = 0.0_f64;
    let mut split_pt = pts[0];
    let mut done = false;
    for w in pts.windows(2) {
        let dx = w[1][0] - w[0][0];
        let dy = w[1][1] - w[0][1];
        let seg_len = (dx * dx + dy * dy).sqrt();
        if !done && walked + seg_len >= want {
            if seg_len > 1e-9 {
                let f = ((want - walked) / seg_len).clamp(0.0, 1.0);
                split_pt = [w[0][0] + dx * f, w[0][1] + dy * f];
            } else {
                split_pt = w[1];
            }
            prefix.push(split_pt);
            suffix.push(split_pt);
            suffix.push(w[1]);
            done = true;
        } else if !done {
            prefix.push(w[1]);
        } else {
            suffix.push(w[1]);
        }
        walked += seg_len;
    }
    if !done {
        split_pt = *pts.last().unwrap();
    }
    (prefix, suffix, split_pt)
}

fn interpolate_point_along_poly(pts: &[[f64; 2]], want_dist: f64) -> Option<[f64; 2]> {
    if pts.is_empty() {
        return None;
    }
    if pts.len() == 1 || want_dist <= 0.0 {
        return Some(pts[0]);
    }
    let mut walked = 0.0_f64;
    for w in pts.windows(2) {
        let dx = w[1][0] - w[0][0];
        let dy = w[1][1] - w[0][1];
        let seg_len = (dx * dx + dy * dy).sqrt();
        if walked + seg_len >= want_dist && seg_len > 1e-9 {
            let f = (want_dist - walked) / seg_len;
            return Some([w[0][0] + dx * f, w[0][1] + dy * f]);
        }
        walked += seg_len;
    }
    pts.last().copied()
}

/// Walk `lead_in_pts_mm -> points_mm -> lead_out_pts_mm` for smooth scrubbing & dry-run playback.
fn interpolate_head_pos(contours: &[RunContourGeom], progress: f64) -> Option<[f64; 2]> {
    if contours.is_empty() {
        return None;
    }
    let t = progress.clamp(0.0, 1.0);
    let idx = contours
        .partition_point(|c| c.end_frac < t)
        .min(contours.len() - 1);
    let target = &contours[idx];
    let span = (target.end_frac - target.start_frac).max(1e-9);
    let local_t = ((t - target.start_frac) / span).clamp(0.0, 1.0);
    let want_dist = local_t * target.length_mm;

    if target.lead_in_len_mm > 0.0 && want_dist <= target.lead_in_len_mm {
        return interpolate_point_along_poly(&target.lead_in_pts_mm, want_dist);
    }
    let after_li = (want_dist - target.lead_in_len_mm).max(0.0);
    if after_li <= target.body_len_mm || target.lead_out_len_mm <= 0.0 {
        return interpolate_point_along_poly(&target.points_mm, after_li);
    }
    let after_body = (after_li - target.body_len_mm).max(0.0);
    interpolate_point_along_poly(&target.lead_out_pts_mm, after_body)
}

fn interpolate_contour_split(
    contour: &RunContourGeom,
    local_frac: f64,
) -> (Vec<[f64; 2]>, Vec<[f64; 2]>, [f64; 2]) {
    let want = local_frac.clamp(0.0, 1.0) * contour.length_mm;
    let body_want = (want - contour.lead_in_len_mm).clamp(0.0, contour.body_len_mm);
    split_polyline_at_dist(&contour.points_mm, body_want)
}

fn hash_craft_fields(craft: &Craft, h: &mut DefaultHasher) {
    craft.layer.hash(h);
    craft.kerf_comp.hash(h);
    craft.kerf_width.to_bits().hash(h);
    craft.lead_in.kind.hash(h);
    craft.lead_in.length.to_bits().hash(h);
    craft.lead_in.angle_deg.to_bits().hash(h);
    craft.lead_in.radius.to_bits().hash(h);
    craft.lead_in.at_corner.hash(h);
    craft.lead_out.kind.hash(h);
    craft.lead_out.length.to_bits().hash(h);
    craft.lead_out.angle_deg.to_bits().hash(h);
    craft.lead_out.radius.to_bits().hash(h);
    craft.lead_out.at_corner.hash(h);
    craft.start_param.map(f64::to_bits).hash(h);
    craft.overcut.map(f64::to_bits).hash(h);
    craft.lead_error.hash(h);
    craft.micro_joints.len().hash(h);
    for mj in &craft.micro_joints {
        mj.position.to_bits().hash(h);
        mj.width.to_bits().hash(h);
    }
}

fn hash_run_doc_geom(doc: &Document) -> u64 {
    let mut h = DefaultHasher::new();
    doc.parts.len().hash(&mut h);
    for p in &doc.parts {
        p.uid.hash(&mut h);
        p.layer.hash(&mut h);
        hash_craft_fields(&p.craft, &mut h);
        p.contours.len().hash(&mut h);
        let bb = p.bbox();
        bb.min.x.to_bits().hash(&mut h);
        bb.min.y.to_bits().hash(&mut h);
        bb.max.x.to_bits().hash(&mut h);
        bb.max.y.to_bits().hash(&mut h);
        for c in &p.contours {
            c.closed.hash(&mut h);
            c.segments.len().hash(&mut h);
            if let Some(ref cc) = c.craft {
                true.hash(&mut h);
                hash_craft_fields(cc, &mut h);
            } else {
                false.hash(&mut h);
            }
            for s in &c.segments {
                match s {
                    Segment::Line(l) => {
                        0u8.hash(&mut h);
                        l.start.x.to_bits().hash(&mut h);
                        l.start.y.to_bits().hash(&mut h);
                        l.end.x.to_bits().hash(&mut h);
                        l.end.y.to_bits().hash(&mut h);
                    }
                    Segment::Arc(a) => {
                        1u8.hash(&mut h);
                        a.start.x.to_bits().hash(&mut h);
                        a.start.y.to_bits().hash(&mut h);
                        a.end.x.to_bits().hash(&mut h);
                        a.end.y.to_bits().hash(&mut h);
                        a.center.x.to_bits().hash(&mut h);
                        a.center.y.to_bits().hash(&mut h);
                        a.ccw.hash(&mut h);
                    }
                }
            }
        }
    }
    doc.extra
        .get("sheet_width_mm")
        .and_then(|v| v.as_f64())
        .map(f64::to_bits)
        .hash(&mut h);
    doc.extra
        .get("sheet_height_mm")
        .and_then(|v| v.as_f64())
        .map(f64::to_bits)
        .hash(&mut h);
    h.finish().max(1)
}

fn hash_run_card_key(doc: &Document, tech_store: Option<&TechnologyStore>) -> u64 {
    let mut h = DefaultHasher::new();
    tech_store.is_some().hash(&mut h);
    if let Some(st) = tech_store {
        st.path()
            .map(|p| p.to_string_lossy().into_owned())
            .hash(&mut h);
        let conn = st.connection();
        let dv: i64 = conn
            .query_row("PRAGMA data_version", [], |r| r.get(0))
            .unwrap_or(0);
        dv.hash(&mut h);
        conn.total_changes().hash(&mut h);
    }
    for k in [
        "loaded_material",
        "loaded_thickness_mm",
        "sheet_width_mm",
        "sheet_height_mm",
        "material",
        "thickness_mm",
    ] {
        k.hash(&mut h);
        doc.extra.get(k).map(|v| v.to_string()).hash(&mut h);
    }
    doc.layers.len().hash(&mut h);
    for (&li, lp) in &doc.layers {
        li.hash(&mut h);
        lp.extra
            .get("technology")
            .map(|v| v.to_string())
            .hash(&mut h);
    }
    h.finish().max(1)
}

/// Preview timeline scrubber state (`SPEEDS = (1, 2, 5, 10, 20, 50)`, default `10×`).
/// Playback is toggled strictly via UI button clicks — NEVER bound to `Key::Space`.
#[derive(Debug, Clone)]
pub struct ScrubberState {
    pub progress: f64,
    pub playing: bool,
    pub speed_index: usize,
    pub total_duration_s: f64,
    pub preview_head_mm: Option<[f64; 2]>,
    pub selected_contour: Option<(usize, usize)>,
}

impl Default for ScrubberState {
    fn default() -> Self {
        Self {
            progress: 0.0,
            playing: false,
            speed_index: DEFAULT_SCRUBBER_SPEED_INDEX,
            total_duration_s: 0.0,
            preview_head_mm: None,
            selected_contour: None,
        }
    }
}

impl ScrubberState {
    pub fn speed(&self) -> f64 {
        SCRUBBER_SPEEDS[self.speed_index.min(SCRUBBER_SPEEDS.len() - 1)]
    }

    pub fn format_time(seconds: f64) -> String {
        let s = seconds.max(0.0).round_ties_even() as u64;
        let h = s / 3600;
        let rem = s % 3600;
        let m = rem / 60;
        let sec = rem % 60;
        if h > 0 {
            format!("{h}:{m:02}:{sec:02}")
        } else {
            format!("{m:02}:{sec:02}")
        }
    }

    pub fn time_label(&self) -> String {
        let elapsed = self.progress.clamp(0.0, 1.0) * self.total_duration_s.max(0.0);
        format!(
            "{} / {}",
            Self::format_time(elapsed),
            Self::format_time(self.total_duration_s)
        )
    }

    pub fn estimate_duration_s(doc: &Document, total_len_mm: f64) -> f64 {
        if total_len_mm <= 0.0 {
            return 0.0;
        }
        let speed = doc
            .layers
            .values()
            .map(|l| l.speed)
            .find(|&s| s.is_finite() && s > 0.1)
            .unwrap_or(50.0);
        (total_len_mm / speed).max(1.0)
    }

    /// Advance preview scrubber by `dt_s` wall seconds scaled by `self.speed()`.
    /// Short-circuits without re-flattening `doc` when paused.
    pub fn step_dt(&mut self, dt_s: f64, doc: &Document) {
        if !self.playing && self.preview_head_mm.is_some() {
            return;
        }
        let (contours, total_len) = extract_document_contours(doc);
        self.total_duration_s = Self::estimate_duration_s(doc, total_len);
        if self.playing && self.total_duration_s > 0.0 {
            let delta = (dt_s.max(0.0) * self.speed()) / self.total_duration_s;
            self.progress += delta;
            if self.progress >= 1.0 {
                self.progress = 1.0;
                self.playing = false;
            }
        }
        self.preview_head_mm = interpolate_head_pos(&contours, self.progress);
    }

    /// Render the scrubber control bar (timeline slider, Play/Pause, 1×–50× speeds, time readout).
    /// Intentionally NEVER binds `Key::Space` (reserved for one-way Hold).
    pub fn show(&mut self, ui: &mut egui::Ui, contours: &[RunContourGeom]) {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            let avail_inner = (ui.available_width() - 4.0).max(200.0);
            ui.set_min_width(avail_inner);
            let ctrl_h = 28.0;
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let play_label = if self.playing { "Pause" } else { "Play" };
                let play_btn = ui
                    .add_enabled(
                        !contours.is_empty(),
                        egui::Button::new(RichText::new(play_label).strong())
                            .min_size(vec2(60.0, ctrl_h)),
                    )
                    .on_disabled_hover_text("Load a drawing with contours to preview");
                play_btn.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::Button,
                        !contours.is_empty(),
                        if self.playing {
                            "Pause preview"
                        } else {
                            "Play preview"
                        },
                    )
                });
                if play_btn.clicked() {
                    if self.progress >= 1.0 && !self.playing {
                        self.progress = 0.0;
                    }
                    self.playing = !self.playing;
                }

                // Prev / Next contour jump buttons (uniform 28px height)
                if ui
                    .add_enabled(
                        !contours.is_empty(),
                        egui::Button::new("|<").min_size(vec2(30.0, ctrl_h)),
                    )
                    .on_hover_text("Previous contour")
                    .on_disabled_hover_text("Load a drawing with contours first")
                    .clicked()
                {
                    let cur_idx = self.current_contour_flat_index(contours).unwrap_or(0);
                    let prev_idx = cur_idx.saturating_sub(1);
                    if let Some(c) = contours.get(prev_idx) {
                        self.progress = c.start_frac;
                        self.selected_contour = Some((c.part_index, c.contour_index));
                        self.preview_head_mm = interpolate_head_pos(contours, self.progress);
                    }
                }
                if ui
                    .add_enabled(
                        !contours.is_empty(),
                        egui::Button::new(">|").min_size(vec2(30.0, ctrl_h)),
                    )
                    .on_hover_text("Next contour")
                    .on_disabled_hover_text("Load a drawing with contours first")
                    .clicked()
                {
                    let cur_idx = self.current_contour_flat_index(contours).unwrap_or(0);
                    let next_idx = (cur_idx + 1).min(contours.len().saturating_sub(1));
                    if let Some(c) = contours.get(next_idx) {
                        self.progress = c.start_frac;
                        self.selected_contour = Some((c.part_index, c.contour_index));
                        self.preview_head_mm = interpolate_head_pos(contours, self.progress);
                    }
                }

                let time_txt = self.time_label();
                let time_w = (time_txt.len() as f32 * 7.2 + 8.0).max(92.0);
                let slider_w =
                    (ui.available_width() - time_w - ui.spacing().item_spacing.x).max(80.0);
                let sresp = ui
                    .scope(|ui| {
                        ui.spacing_mut().slider_width = slider_w;
                        let slider = egui::Slider::new(&mut self.progress, 0.0..=1.0)
                            .show_value(false)
                            .text("");
                        ui.add_sized(vec2(slider_w, ctrl_h), slider)
                    })
                    .inner;
                sresp.widget_info(|| {
                    WidgetInfo::labeled(Role::Slider, true, "Preview timeline scrubber")
                });
                if sresp.changed() {
                    self.preview_head_mm = interpolate_head_pos(contours, self.progress);
                }

                ui.add_sized(
                    vec2(time_w, ctrl_h),
                    egui::Label::new(RichText::new(time_txt).monospace().small()),
                );
            });

            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Speed:").small().weak());
                for (idx, spd) in SCRUBBER_SPEEDS.iter().enumerate() {
                    let lbl = format!("{spd:.0}×");
                    let selected = self.speed_index == idx;
                    if ui.selectable_label(selected, &lbl).clicked() {
                        self.speed_index = idx;
                    }
                }
                if let Some((pi, ci)) = self.selected_contour {
                    ui.separator();
                    ui.label(
                        RichText::new(format!("Selected: part #{} · contour #{}", pi + 1, ci + 1))
                            .small()
                            .monospace(),
                    );
                }
            });
        });
    }

    fn current_contour_flat_index(&self, contours: &[RunContourGeom]) -> Option<usize> {
        if let Some((pi, ci)) = self.selected_contour
            && let Some(pos) = contours
                .iter()
                .position(|c| c.part_index == pi && c.contour_index == ci)
        {
            return Some(pos);
        }
        contours
            .iter()
            .position(|c| self.progress >= c.start_frac && self.progress <= c.end_frac)
    }
}

/// Persistent UI state for the exclusive **Run** Cockpit workspace (with cached contours & card).
#[derive(Debug, Clone)]
pub struct RunCockpitState {
    pub scrubber: ScrubberState,
    pub loaded_material_draft: String,
    pub loaded_thickness_draft: f64,
    pub override_reason: String,
    pub show_override_panel: bool,
    pub active_resume_mode: ResumeMode,
    pub quick_step_mm: f64,
    pub laser_firing: bool,
    pub job_progress: f64,
    pub job_eta_text: String,
    pub selected_intake_id: Option<String>,
    pub units: UnitsConfig,
    pub canvas_zoom: f32,
    pub canvas_pan: egui::Vec2,
    pub pending_extra_action: Option<RunMachineExtraAction>,
    pub active_machine_name: String,
    pub active_machine_badge: String,
    pub machine_work_area_mm: [f64; 3],
    pub has_z_axis: bool,
    pub has_assist_gas: bool,
    cached_geom_key: u64,
    cached_contours: Vec<RunContourGeom>,
    cached_cum_lens: Vec<f64>,
    cached_total_len_mm: f64,
    cached_world_bbox: [f64; 4],
    cached_sheet_size: Option<[f64; 2]>,
    cached_card_key: u64,
    cached_card: Option<LoadSheetCardData>,
}

impl Default for RunCockpitState {
    fn default() -> Self {
        Self {
            scrubber: ScrubberState::default(),
            loaded_material_draft: String::new(),
            loaded_thickness_draft: 0.0,
            override_reason: String::new(),
            show_override_panel: false,
            active_resume_mode: ResumeMode::ContourStart,
            quick_step_mm: 1.0,
            laser_firing: false,
            job_progress: 0.0,
            job_eta_text: String::new(),
            selected_intake_id: None,
            units: UnitsConfig::default(),
            canvas_zoom: 1.0,
            canvas_pan: egui::Vec2::ZERO,
            pending_extra_action: None,
            active_machine_name: "Fiber Laser (FSCUT)".to_string(),
            active_machine_badge: "FSCUT".to_string(),
            machine_work_area_mm: [3000.0, 1500.0, 120.0],
            has_z_axis: true,
            has_assist_gas: true,
            cached_geom_key: 0,
            cached_contours: Vec::new(),
            cached_cum_lens: Vec::new(),
            cached_total_len_mm: 0.0,
            cached_world_bbox: [0.0, 0.0, 1000.0, 500.0],
            cached_sheet_size: None,
            cached_card_key: 0,
            cached_card: None,
        }
    }
}

impl RunCockpitState {
    pub fn sync_from_profile(&mut self, profile: &MachineProfile) {
        self.active_machine_name = profile.name.clone();
        self.active_machine_badge = profile.driver_badge().to_string();
        self.machine_work_area_mm = profile.work_area_mm;
        self.has_z_axis = profile.has_z_axis();
        self.has_assist_gas = profile.has_assist_gas();
    }

    pub fn take_pending_extra_action(&mut self) -> Option<RunMachineExtraAction> {
        self.pending_extra_action.take()
    }

    pub fn invalidate_caches(&mut self) {
        self.cached_geom_key = 0;
        self.cached_card_key = 0;
        self.cached_card = None;
    }

    fn ensure_geom_cached(&mut self, doc: &Document) {
        let key = hash_run_doc_geom(doc);
        if self.cached_geom_key == key {
            return;
        }
        let (contours, total_len) = extract_document_contours(doc);
        let mut cum = Vec::with_capacity(contours.len());
        let mut acc = 0.0_f64;
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for c in &contours {
            acc += c.length_mm;
            cum.push(acc);
            for &[x, y] in c
                .lead_in_pts_mm
                .iter()
                .chain(c.points_mm.iter())
                .chain(c.lead_out_pts_mm.iter())
            {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
        let sheet_size = match (
            doc.extra.get("sheet_width_mm").and_then(|v| v.as_f64()),
            doc.extra.get("sheet_height_mm").and_then(|v| v.as_f64()),
        ) {
            (Some(w), Some(h)) if w > 0.0 && h > 0.0 => {
                min_x = min_x.min(0.0);
                min_y = min_y.min(0.0);
                max_x = max_x.max(w);
                max_y = max_y.max(h);
                Some([w, h])
            }
            _ => None,
        };
        if !min_x.is_finite() {
            min_x = 0.0;
            min_y = 0.0;
            max_x = 1000.0;
            max_y = 500.0;
        }
        self.cached_geom_key = key;
        self.cached_contours = contours;
        self.cached_cum_lens = cum;
        self.cached_total_len_mm = total_len;
        self.cached_world_bbox = [min_x, min_y, max_x, max_y];
        self.cached_sheet_size = sheet_size;
        self.scrubber.total_duration_s = ScrubberState::estimate_duration_s(doc, total_len);
    }

    fn ensure_card_cached(
        &mut self,
        doc: &Document,
        tech_store: Option<&TechnologyStore>,
    ) -> LoadSheetCardData {
        let key = hash_run_card_key(doc, tech_store);
        if self.cached_card_key != key || self.cached_card.is_none() {
            self.cached_card = Some(LoadSheetCardData::from_document(doc, tech_store));
            self.cached_card_key = key;
        }
        self.cached_card.clone().unwrap()
    }
}

/// Render the full exclusive **Run** Cockpit (`Ctrl+4`).
#[allow(clippy::too_many_arguments)]
pub fn show_run_cockpit(
    ui: &mut egui::Ui,
    state: &mut RunCockpitState,
    doc: &Document,
    tech_store: Option<&TechnologyStore>,
    queue: &JobQueue,
    intake: &IntakeStore,
    safety_state: &SafetyState,
    head_xyz: [f64; 3],
    homed: bool,
    connected: bool,
    rtl: bool,
    jog_pad: &mut JogPad,
    now_ms: u64,
) -> Option<RunMachineAction> {
    let mut action = None;
    state.ensure_geom_cached(doc);
    let total_len_mm = state.cached_total_len_mm;
    let is_live_running = matches!(safety_state, SafetyState::Running { .. });
    if is_live_running {
        state.scrubber.playing = false;
    }
    if state.scrubber.preview_head_mm.is_none() && !state.cached_contours.is_empty() {
        state.scrubber.preview_head_mm =
            interpolate_head_pos(&state.cached_contours, state.scrubber.progress);
    }

    let card = state.ensure_card_cached(doc, tech_store);
    let contours = state.cached_contours.clone();
    let world_bbox = state.cached_world_bbox;
    let sheet_size = state.cached_sheet_size;
    let canvas_progress = if is_live_running {
        state.job_progress
    } else {
        state.scrubber.progress
    };
    let len_is_in = state.units.length.eq_ignore_ascii_case("in");
    let len_mul = if len_is_in { 1.0 / 25.4 } else { 1.0 };
    let len_unit = if len_is_in { "in" } else { "mm" };
    let theme = current_theme_from_ctx(ui.ctx());
    let tokens = ThemeTokens::for_theme(theme);
    ui.ctx().data_mut(|d| {
        d.insert_temp(
            egui::Id::unique("rslaser_live_speed_unit"),
            state.units.speed.clone(),
        );
    });
    let is_running = matches!(safety_state, SafetyState::Running { .. });
    let is_cutting = matches!(safety_state, SafetyState::Running { armed: true });
    let is_paused = matches!(safety_state, SafetyState::Paused { .. });
    let is_armed = safety_state.is_armed();
    let is_fault = matches!(safety_state, SafetyState::Fault(_));
    let is_offline = matches!(safety_state, SafetyState::Offline { .. });
    let start_or_motion_allowed = !is_offline && !is_fault && !is_cutting && !is_paused;

    if state.loaded_material_draft.is_empty() && !card.material.is_empty() {
        state.loaded_material_draft = card.material.clone();
    }
    if state.loaded_thickness_draft <= 0.0 && card.thickness_mm > 0.0 {
        state.loaded_thickness_draft = card.thickness_mm;
    }

    let total_w = ui.available_width();
    let sep_gap = (ui.spacing().item_spacing.x * 2.0 + 14.0).max(24.0);
    let wide = total_w >= 740.0;
    let right_w = if wide {
        (total_w * 0.38).clamp(284.0, 360.0)
    } else {
        total_w
    };
    let left_w = if wide {
        (total_w - right_w - sep_gap).max(300.0)
    } else {
        total_w
    };

    let mut render_left = |ui: &mut egui::Ui,
                           state: &mut RunCockpitState,
                           action: &mut Option<RunMachineAction>| {
        let any_leads = contours.iter().any(RunContourGeom::has_leads);
        // Header with actual document parts / contour count summary + active target machine pill + Legend & Fit controls
        ui.horizontal_wrapped(|ui| {
            ui.heading("Run Cockpit");
            egui::Frame::new()
                .fill(tokens.alt_base)
                .stroke(Stroke::new(1.0, tokens.control_border))
                .corner_radius(CornerRadius::same(4))
                .inner_margin(egui::Margin::symmetric(6, 2))
                .show(ui, |ui| {
                    let machine_lbl = if state.active_machine_badge.is_empty() {
                        format!("Machine: {}", state.active_machine_name)
                    } else {
                        format!(
                            "Machine: {} [{}]",
                            state.active_machine_name, state.active_machine_badge
                        )
                    };
                    ui.label(RichText::new(machine_lbl).small().strong());
                });
            let first_part = doc
                .parts
                .first()
                .map(|p| p.name.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("Untitled");
            let summary = if doc.parts.is_empty() {
                "No document loaded · 0 contours".to_string()
            } else if len_is_in {
                format!(
                    "{first_part} · {} part(s) · {} contours · {:.1} in path",
                    doc.parts.len(),
                    contours.len(),
                    total_len_mm * len_mul
                )
            } else {
                format!(
                    "{first_part} · {} part(s) · {} contours · {:.1} m path",
                    doc.parts.len(),
                    contours.len(),
                    total_len_mm / 1000.0
                )
            };
            ui.label(RichText::new(summary).small().monospace());

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let fit_resp = ui
                    .small_button("Fit")
                    .on_hover_text("Reset zoom and pan to fit path view");
                fit_resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Fit run view"));
                if fit_resp.clicked() {
                    state.canvas_zoom = 1.0;
                    state.canvas_pan = egui::Vec2::ZERO;
                }
                if any_leads {
                    ui.separator();
                    ui.label(
                        RichText::new("Lead-out")
                            .small()
                            .color(Color32::from_rgb(0x38, 0xBD, 0xF8)),
                    );
                    ui.label(
                        RichText::new("Cut")
                            .small()
                            .color(Color32::from_rgb(0xD0, 0xD6, 0xDE)),
                    );
                    ui.label(
                        RichText::new("Lead-in")
                            .small()
                            .color(Color32::from_rgb(0xFF, 0x4F, 0xA0)),
                    );
                }
            });
        });

        let bed_exceeded = !contours.is_empty()
            && (world_bbox[2] > state.machine_work_area_mm[0] + 1e-3
                || world_bbox[3] > state.machine_work_area_mm[1] + 1e-3
                || world_bbox[0] < -1e-3
                || world_bbox[1] < -1e-3);
        if bed_exceeded {
            let draw_w = (world_bbox[2] - world_bbox[0].min(0.0)).max(world_bbox[2]) * len_mul;
            let draw_h = (world_bbox[3] - world_bbox[1].min(0.0)).max(world_bbox[3]) * len_mul;
            let bed_w = state.machine_work_area_mm[0] * len_mul;
            let bed_h = state.machine_work_area_mm[1] * len_mul;
            let warn_txt = if len_is_in {
                format!(
                    "Warning: Drawing bounds ({draw_w:.1}×{draw_h:.1} {len_unit}) exceed {} work area ({bed_w:.1}×{bed_h:.1} {len_unit})",
                    state.active_machine_name
                )
            } else {
                format!(
                    "Warning: Drawing bounds ({draw_w:.0}×{draw_h:.0} {len_unit}) exceed {} work area ({bed_w:.0}×{bed_h:.0} {len_unit})",
                    state.active_machine_name
                )
            };
            egui::Frame::new()
                .fill(tokens.warning_fill)
                .stroke(Stroke::new(1.0, tokens.warning))
                .corner_radius(CornerRadius::same(4))
                .inner_margin(egui::Margin::symmetric(8, 3))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(warn_txt)
                            .small()
                            .strong()
                            .color(tokens.on_warning),
                    );
                });
        }

        // Interactive RunCanvas rendering cached Document contours, rapid moves,
        // active contour split at head, scroll-zoom, pan & Fit button.
        let (sel_opt, empty_cta) = show_real_run_canvas(
            ui,
            doc,
            &contours,
            world_bbox,
            sheet_size,
            &mut state.canvas_zoom,
            &mut state.canvas_pan,
            head_xyz,
            state.scrubber.preview_head_mm,
            canvas_progress,
            state.scrubber.selected_contour,
            state.laser_firing,
            is_live_running,
            bed_exceeded,
        );
        if let Some(sel) = sel_opt {
            state.scrubber.selected_contour = Some(sel);
        }
        if let Some(cta) = empty_cta {
            *action = Some(cta);
        }

        // Contour recut / resume controls
        ui.horizontal_wrapped(|ui| {
            let (sel_pi, sel_ci) = state.scrubber.selected_contour.unwrap_or((0, 0));
            let has_sel = !contours.is_empty();
            let contour_enabled = has_sel && !is_offline && !is_fault && !is_running;
            let contour_disabled_reason = if !has_sel {
                "Load a drawing with contours first"
            } else if is_offline {
                "Connect controller first"
            } else if is_fault {
                "Reset active fault first"
            } else {
                "Stop active job first"
            };
            if ui
                .add_enabled(contour_enabled, egui::Button::new("Cut this contour again"))
                .on_disabled_hover_text(contour_disabled_reason)
                .clicked()
            {
                state.active_resume_mode = ResumeMode::RecutSingle;
                *action = Some(RunMachineAction::RecutContour {
                    part_index: sel_pi,
                    contour_index: sel_ci,
                });
            }
            if ui
                .add_enabled(contour_enabled, egui::Button::new("Resume here"))
                .on_disabled_hover_text(contour_disabled_reason)
                .clicked()
            {
                state.active_resume_mode = ResumeMode::ResumeHere;
                *action = Some(RunMachineAction::ResumeHere {
                    part_index: sel_pi,
                    contour_index: sel_ci,
                    mode: ResumeMode::ResumeHere,
                });
            }
            if ui
                .add_enabled(contour_enabled, egui::Button::new("Contour start"))
                .on_disabled_hover_text(contour_disabled_reason)
                .clicked()
            {
                state.active_resume_mode = ResumeMode::ContourStart;
                *action = Some(RunMachineAction::ResumeHere {
                    part_index: sel_pi,
                    contour_index: sel_ci,
                    mode: ResumeMode::ContourStart,
                });
            }
            if ui
                .add_enabled(contour_enabled, egui::Button::new("Cut remaining"))
                .on_disabled_hover_text(contour_disabled_reason)
                .clicked()
            {
                state.active_resume_mode = ResumeMode::CutRemaining;
                *action = Some(RunMachineAction::ResumeHere {
                    part_index: sel_pi,
                    contour_index: sel_ci,
                    mode: ResumeMode::CutRemaining,
                });
            }
        });

        ui.add_space(4.0);
        // Preview Scrubber (1×, 2×, 5×, 10× [default], 20×, 50×; never steals Space!)
        state.scrubber.show(ui, &contours);

        ui.add_space(4.0);
        // Compact jog & origin strip
        egui::CollapsingHeader::new("Quick Jog & Origin")
            .default_open(false)
            .show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    if let Some(evt) = jog_pad.show(ui, now_ms) {
                        *action = Some(RunMachineAction::Safety(evt));
                    }
                    ui.separator();
                    ui.vertical(|ui| {
                        ui.label(RichText::new("Quick Step").small().strong());
                        ui.horizontal_wrapped(|ui| {
                            for step in [0.1, 1.0, 10.0, 50.0] {
                                let lbl = if len_is_in {
                                    format!("{:.3} in", step * len_mul)
                                } else {
                                    format!("{step} mm")
                                };
                                if ui
                                    .selectable_label(
                                        (state.quick_step_mm - step).abs() < 1e-6,
                                        lbl,
                                    )
                                    .clicked()
                                {
                                    state.quick_step_mm = step;
                                    jog_pad.step_mm = step;
                                }
                            }
                        });
                        ui.horizontal_wrapped(|ui| {
                            if ui.button("Set Origin").clicked() {
                                *action = Some(RunMachineAction::SetOrigin);
                            }
                            if ui.button("Return Origin").clicked() {
                                *action = Some(RunMachineAction::GoOrigin);
                            }
                        });
                    });
                });
            });
    };

    let render_right = |ui: &mut egui::Ui,
                        state: &mut RunCockpitState,
                        action: &mut Option<RunMachineAction>| {
        let card_inner_w = (ui.available_width() - 18.0).max(220.0);

        // Position card (full column width)
        let dim = !connected;
        let coord_color = if dim {
            tokens.muted
        } else {
            ui.visuals().strong_text_color()
        };
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_min_width(card_inner_w);
            ui.horizontal(|ui| {
                ui.strong("Position");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if dim {
                        ui.label(
                            RichText::new("OFFLINE (stale)")
                                .small()
                                .color(tokens.danger),
                        );
                    } else if homed {
                        ui.label(
                            RichText::new("[Homed]")
                                .small()
                                .strong()
                                .color(tokens.success),
                        );
                    } else {
                        ui.label(
                            RichText::new("[Not homed]")
                                .small()
                                .strong()
                                .color(tokens.warning),
                        );
                    }
                });
            });
            ui.add_space(2.0);
            ui.label(
                RichText::new(format_machine_coord_ltr("X", head_xyz[0], rtl))
                    .monospace()
                    .size(18.0)
                    .color(coord_color),
            );
            ui.label(
                RichText::new(format_machine_coord_ltr("Y", head_xyz[1], rtl))
                    .monospace()
                    .size(18.0)
                    .color(coord_color),
            );
            if state.has_z_axis {
                ui.label(
                    RichText::new(format_machine_coord_ltr("Z", head_xyz[2], rtl))
                        .monospace()
                        .size(18.0)
                        .color(coord_color),
                );
            }
        });

        ui.add_space(6.0);

        // Transport HMI card (full column width, uniform equal-width rows, dominant 52px Stop)
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_min_width(card_inner_w);

            // Unmistakable ISA-101 mode/arming status pill right above Start Cut
            let (pill_kind, pill_icon, pill_text) = if is_fault {
                ("FAULT", "alert-triangle", "FAULT LATCHED")
            } else if is_offline {
                ("OFFLINE", "plug-x", "OFFLINE")
            } else if is_paused {
                ("HOLD", "player-pause", "HOLD — Click Resume or Stop")
            } else if is_cutting {
                ("RUNNING", "flame", "CUTTING — LIVE LASER EMISSION")
            } else if is_running {
                ("DRY-RUN", "route", "DRY RUN ACTIVE")
            } else if is_armed {
                ("ARMED", "bolt", "ARMED — LIVE LASER EMISSION")
            } else {
                ("DISARMED", "shield-check", "DISARMED — Start runs Dry Run")
            };
            let (pill_bg, pill_fg) = state_tokens(theme, pill_kind);
            icons::state_chip(ui, pill_icon, pill_text, pill_bg, pill_fg, 15.0);
            if is_live_running || is_paused {
                ui.add_space(4.0);
                let pct = (state.job_progress as f32).clamp(0.0, 1.0);
                let pct_text = format!("{:.0}%", pct * 100.0);
                let bar_label = if state.job_eta_text.is_empty() {
                    pct_text.clone()
                } else {
                    format!("{pct_text} · {}", state.job_eta_text)
                };
                let (pb_rect, pb_resp) =
                    ui.allocate_exact_size(vec2(card_inner_w, 22.0), Sense::hover());
                pb_resp.widget_info({
                    let pt = pct_text.clone();
                    move || WidgetInfo::labeled(Role::ProgressIndicator, true, pt.clone())
                });
                if ui.is_rect_visible(pb_rect) {
                    ui.painter().rect(
                        pb_rect,
                        CornerRadius::same(4),
                        tokens.base,
                        Stroke::new(1.0, tokens.control_border),
                        egui::StrokeKind::Inside,
                    );
                    let fill_w = (pb_rect.width() * pct).max(0.0);
                    if fill_w >= 1.0 {
                        let inner_rect = pb_rect.shrink(1.0);
                        let clip_rect = Rect::from_min_size(
                            inner_rect.min,
                            vec2(fill_w.min(inner_rect.width()), inner_rect.height()),
                        );
                        ui.painter_at(clip_rect).rect_filled(
                            clip_rect,
                            CornerRadius::same(3),
                            tokens.accent,
                        );
                    }
                    ui.painter().text(
                        pb_rect.center(),
                        Align2::CENTER_CENTER,
                        &bar_label,
                        egui::FontId::monospace(11.5),
                        tokens.text,
                    );
                }
                if !state.job_eta_text.is_empty() {
                    ui.label(
                        RichText::new(&state.job_eta_text)
                            .monospace()
                            .small()
                            .weak(),
                    );
                }
            }
            ui.add_space(6.0);

            let btn_w = card_inner_w;
            let gap = ui.spacing().item_spacing.x;

            if is_fault {
                let reset_resp = icons::icon_text_button(
                    ui,
                    "refresh",
                    18.0,
                    RichText::new("Reset Alarm")
                        .strong()
                        .color(tokens.on_danger),
                    tokens.on_danger,
                    vec2(btn_w, 44.0),
                    Some(tokens.danger_fill),
                    Some(Stroke::new(1.5, tokens.on_danger)),
                    false,
                )
                .on_hover_text("Clear latched fault and restore machine to Disarmed");
                reset_resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Reset Alarm"));
                if reset_resp.clicked() {
                    *action = Some(RunMachineAction::ResetFault);
                }
                ui.add_space(4.0);
            }

            let start_disabled_reason = if is_offline {
                "Connect controller first"
            } else if is_fault {
                "Reset active fault first"
            } else if is_paused {
                "Job is paused — click Resume or Stop"
            } else {
                "Stop active job first"
            };
            let offline_or_fault_reason = if is_offline {
                "Connect controller first"
            } else {
                "Reset active fault first"
            };

            // Row 1: Full-width Start Cut (48px)
            let sresp = ui
                .add_enabled_ui(start_or_motion_allowed, |ui| {
                    icons::icon_text_button(
                        ui,
                        "player-play",
                        20.0,
                        RichText::new("Start Cut").strong().size(17.0),
                        if is_armed {
                            tokens.danger
                        } else {
                            tokens.success
                        },
                        vec2(btn_w, 48.0),
                        None,
                        if is_armed {
                            Some(Stroke::new(2.0, tokens.danger))
                        } else {
                            None
                        },
                        false,
                    )
                })
                .inner
                .on_hover_text(if is_armed {
                    "Start LIVE laser cutting job (F5)"
                } else {
                    "Start job — runs Dry Run while disarmed (F5)"
                })
                .on_disabled_hover_text(start_disabled_reason);
            sresp.widget_info(|| {
                WidgetInfo::labeled(Role::Button, start_or_motion_allowed, "Start Cut")
            });
            if sresp.clicked() {
                *action = Some(RunMachineAction::Command("run.start".to_string()));
            }

            ui.add_space(4.0);

            // Row 2: Hold + Resume (2 equal columns, 40px)
            let w2 = ((btn_w - gap) * 0.5).floor().max(80.0);
            ui.horizontal(|ui| {
                let hold_resp = ui
                    .add_enabled_ui(is_running, |ui| {
                        icons::icon_text_button(
                            ui,
                            "player-pause",
                            16.0,
                            "Hold",
                            tokens.warning,
                            vec2(w2, 40.0),
                            None,
                            None,
                            false,
                        )
                    })
                    .inner
                    .on_hover_text("Pause active motion (Space)")
                    .on_disabled_hover_text("Only available while a job or dry run is running");
                hold_resp.widget_info(|| WidgetInfo::labeled(Role::Button, is_running, "Hold"));
                if hold_resp.clicked() {
                    *action = Some(RunMachineAction::Command("run.hold".to_string()));
                }

                let resume_resp = ui
                    .add_enabled_ui(is_paused, |ui| {
                        icons::icon_text_button(
                            ui,
                            "player-play",
                            16.0,
                            "Resume",
                            tokens.success,
                            vec2(w2, 40.0),
                            None,
                            None,
                            false,
                        )
                    })
                    .inner
                    .on_hover_text("Resume paused job (F5)")
                    .on_disabled_hover_text("Only available while the job is paused (Hold)");
                resume_resp.widget_info(|| WidgetInfo::labeled(Role::Button, is_paused, "Resume"));
                if resume_resp.clicked() {
                    *action = Some(RunMachineAction::Command("run.resume".to_string()));
                }
            });

            ui.add_space(4.0);

            // Row 3: Frame + Dry Run + Arm/Disarm (3 equal columns, 40px, zero width jitter!)
            let w3 = ((btn_w - 2.0 * gap) / 3.0).floor().max(64.0);
            ui.horizontal(|ui| {
                let frame_resp = ui
                    .add_enabled_ui(start_or_motion_allowed, |ui| {
                        icons::icon_text_button(
                            ui,
                            "frame",
                            16.0,
                            "Frame",
                            tokens.text,
                            vec2(w3, 40.0),
                            None,
                            None,
                            false,
                        )
                    })
                    .inner
                    .on_hover_text("Trace bounding box with laser off (F6)")
                    .on_disabled_hover_text(start_disabled_reason);
                frame_resp.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, start_or_motion_allowed, "Frame")
                });
                if frame_resp.clicked() {
                    *action = Some(RunMachineAction::Command("run.frame".to_string()));
                }

                let dry_resp = ui
                    .add_enabled_ui(start_or_motion_allowed, |ui| {
                        icons::icon_text_button(
                            ui,
                            "route",
                            16.0,
                            "Dry Run",
                            tokens.text,
                            vec2(w3, 40.0),
                            None,
                            None,
                            false,
                        )
                    })
                    .inner
                    .on_hover_text("Run full toolpath with laser locked off (Shift+F6)")
                    .on_disabled_hover_text(start_disabled_reason);
                dry_resp.widget_info(|| {
                    WidgetInfo::labeled(Role::Button, start_or_motion_allowed, "Dry Run")
                });
                if dry_resp.clicked() {
                    *action = Some(RunMachineAction::Command("run.dry_run".to_string()));
                }

                let arm_enabled = !is_offline && !is_fault;
                let arm_lbl = if is_armed { "Disarm" } else { "Arm" };
                let arm_icon = if is_armed { "bolt-off" } else { "bolt" };
                let (armed_bg, armed_fg) = state_tokens(theme, "ARMED");
                let arm_resp = ui
                    .add_enabled_ui(arm_enabled, |ui| {
                        if is_armed {
                            icons::icon_text_button(
                                ui,
                                arm_icon,
                                16.0,
                                RichText::new(arm_lbl).strong().color(armed_fg),
                                armed_fg,
                                vec2(w3, 40.0),
                                Some(armed_bg),
                                Some(Stroke::new(1.5, armed_fg)),
                                false,
                            )
                        } else {
                            icons::icon_text_button(
                                ui,
                                arm_icon,
                                16.0,
                                arm_lbl,
                                tokens.text,
                                vec2(w3, 40.0),
                                None,
                                None,
                                false,
                            )
                        }
                    })
                    .inner
                    .on_hover_text(if is_armed {
                        "Disarm laser output"
                    } else {
                        "Arm laser for live emission"
                    })
                    .on_disabled_hover_text(offline_or_fault_reason);
                arm_resp.widget_info(|| WidgetInfo::labeled(Role::Button, arm_enabled, arm_lbl));
                if arm_resp.clicked() {
                    *action = Some(RunMachineAction::Command(
                        if is_armed { "run.disarm" } else { "run.arm" }.to_string(),
                    ));
                }
            });

            ui.add_space(6.0);

            // Row 4: Full-width dominant red Stop (52px)
            let stop_resp = icons::icon_text_button(
                ui,
                "player-stop",
                20.0,
                RichText::new("Stop")
                    .strong()
                    .size(18.0)
                    .color(Color32::WHITE),
                Color32::WHITE,
                vec2(btn_w, 52.0),
                Some(STOP_RED_FILL),
                Some(Stroke::new(1.5, Color32::WHITE)),
                false,
            )
            .on_hover_text("Emergency Stop (Esc / F12)");
            stop_resp.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Stop"));
            if stop_resp.clicked() {
                *action = Some(RunMachineAction::Command("run.stop".to_string()));
            }
        });

        ui.add_space(6.0);

        // LoadSheetCard & MaterialGate (full column width)
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_min_width(card_inner_w);
            ui.strong("Load Sheet Card");
            let size_txt = if card.width_mm > 0.0 && card.height_mm > 0.0 && len_is_in {
                format!(
                    "{:.1}×{:.1} {len_unit}",
                    card.width_mm * len_mul,
                    card.height_mm * len_mul
                )
            } else if card.size_label.is_empty() {
                "No sheet size set".to_string()
            } else {
                card.size_label.clone()
            };
            let mat_txt = if card.material.is_empty() {
                "Unspecified material".to_string()
            } else {
                card.material.clone()
            };
            let thk_txt = if card.thickness_mm > 0.0 {
                if len_is_in {
                    format!("{:.3} in", card.thickness_mm * len_mul)
                } else {
                    format!("{:.1} mm", card.thickness_mm)
                }
            } else {
                format!("— {len_unit}")
            };
            ui.label(format!("Sheet: {size_txt} · {mat_txt} · {thk_txt}"));
            let gas_txt = if card.gas.is_empty() {
                "—"
            } else {
                &card.gas
            };
            let noz_txt = if card.nozzle.is_empty() {
                "—"
            } else {
                &card.nozzle
            };
            ui.label(format!("Nozzle: {noz_txt} · Gas: {gas_txt}"));

            if card.verified {
                ui.label(
                    RichText::new("[OK] Loaded sheet verified")
                        .small()
                        .color(tokens.success),
                );
            } else if !card.mismatch_reasons.is_empty() {
                for r in &card.mismatch_reasons {
                    ui.label(
                        RichText::new(format!("[X] {r}"))
                            .small()
                            .color(tokens.danger),
                    );
                }
            } else {
                ui.label(
                    RichText::new("[!] Sheet not yet confirmed")
                        .small()
                        .color(tokens.warning),
                );
            }

            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Loaded:").small());
                let mat_r = ui.add(
                    egui::TextEdit::singleline(&mut state.loaded_material_draft)
                        .hint_text("Material…")
                        .desired_width(92.0),
                );
                mat_r.widget_info(|| WidgetInfo::labeled(Role::TextInput, true, "Loaded material"));
                let mut disp_thk = state.loaded_thickness_draft * len_mul;
                let thk_r = ui.add(
                    egui::DragValue::new(&mut disp_thk)
                        .range(0.0..=(100.0 * len_mul))
                        .speed(0.1 * len_mul)
                        .suffix(format!(" {len_unit}")),
                );
                if thk_r.changed() {
                    state.loaded_thickness_draft = (disp_thk / len_mul).clamp(0.0, 100.0);
                }
                thk_r.widget_info(|| {
                    WidgetInfo::labeled(
                        Role::SpinButton,
                        true,
                        format!("Loaded thickness ({len_unit})"),
                    )
                });
                if ui.small_button("Confirm Sheet").clicked() {
                    *action = Some(RunMachineAction::ConfirmSheet {
                        material: state.loaded_material_draft.trim().to_string(),
                        thickness_mm: state.loaded_thickness_draft,
                        width_mm: card.width_mm,
                        height_mm: card.height_mm,
                    });
                }
            });

            if !card.verified && (!card.material.is_empty() || !card.mismatch_reasons.is_empty()) {
                if ui.small_button("Override Mismatch…").clicked() {
                    state.show_override_panel = !state.show_override_panel;
                }
                if state.show_override_panel {
                    ui.label(
                        RichText::new("Audited override (900 s TTL):")
                            .small()
                            .color(tokens.warning),
                    );
                    let ov_r = ui.add(
                        egui::TextEdit::singleline(&mut state.override_reason)
                            .hint_text("Reason for override…")
                            .desired_width(210.0),
                    );
                    ov_r.widget_info(|| {
                        WidgetInfo::labeled(Role::TextInput, true, "Override reason")
                    });
                    let can_override = !state.override_reason.trim().is_empty();
                    if ui
                        .add_enabled(can_override, egui::Button::new("Confirm Override"))
                        .on_disabled_hover_text("Enter a reason for overriding the mismatch")
                        .clicked()
                    {
                        *action = Some(RunMachineAction::OverrideMaterialMismatch {
                            reason: state.override_reason.trim().to_string(),
                        });
                        state.override_reason.clear();
                        state.show_override_panel = false;
                    }
                }
            }
        });

        ui.add_space(6.0);

        // Real JobQueue panel (full column width!)
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_min_width(card_inner_w);
            ui.horizontal(|ui| {
                ui.strong(format!("Job Queue ({})", queue.entries().len()));
                if !queue.entries().is_empty() && ui.small_button("Confirm Next Sheet").clicked() {
                    *action = Some(RunMachineAction::QueueConfirmNext);
                }
            });
            if queue.entries().is_empty() {
                ui.label(RichText::new("Queue empty.").small().weak());
            } else {
                egui::ScrollArea::vertical()
                    .id_salt("run_queue_scroll")
                    .max_height(140.0)
                    .show(ui, |ui| {
                        for (idx, entry) in queue.entries().iter().enumerate() {
                            ui.horizontal_wrapped(|ui| {
                                let status_tag = match entry.status {
                                    QueueStatus::Pending => "Pending",
                                    QueueStatus::Running => "Running",
                                    QueueStatus::Done => "Done",
                                    QueueStatus::Failed => "Failed",
                                    QueueStatus::Skipped => "Skipped",
                                    QueueStatus::Interrupted => "Interrupted",
                                };
                                let q_thk = if len_is_in {
                                    format!("{:.3} in", entry.thickness_mm * len_mul)
                                } else {
                                    format!("{:.1} mm", entry.thickness_mm)
                                };
                                ui.label(
                                    RichText::new(format!(
                                        "{}. {} ({} {q_thk} · {}/{}) [{status_tag}]",
                                        idx + 1,
                                        entry.name,
                                        entry.material,
                                        entry.sheets_done,
                                        entry.sheets_total
                                    ))
                                    .small(),
                                );
                                if idx > 0
                                    && icons::icon_only_button(
                                        ui,
                                        "arrow-up",
                                        14.0,
                                        "Move up",
                                        tokens.text,
                                        vec2(24.0, 22.0),
                                        false,
                                    )
                                    .on_hover_text("Move up")
                                    .clicked()
                                {
                                    *action = Some(RunMachineAction::QueueMoveUp(entry.id.clone()));
                                }
                                if idx + 1 < queue.entries().len()
                                    && icons::icon_only_button(
                                        ui,
                                        "arrow-down",
                                        14.0,
                                        "Move down",
                                        tokens.text,
                                        vec2(24.0, 22.0),
                                        false,
                                    )
                                    .on_hover_text("Move down")
                                    .clicked()
                                {
                                    *action =
                                        Some(RunMachineAction::QueueMoveDown(entry.id.clone()));
                                }
                                if matches!(
                                    entry.status,
                                    QueueStatus::Interrupted
                                        | QueueStatus::Failed
                                        | QueueStatus::Skipped
                                ) && ui.small_button("Retry").clicked()
                                {
                                    *action = Some(RunMachineAction::QueueRetry(entry.id.clone()));
                                } else if entry.status == QueueStatus::Pending
                                    && ui.small_button("Skip").clicked()
                                {
                                    *action = Some(RunMachineAction::QueueSkip(entry.id.clone()));
                                }
                                if ui
                                    .small_button("Load into Run")
                                    .on_hover_text("Load queued sheet into Run cockpit")
                                    .clicked()
                                {
                                    state.pending_extra_action =
                                        Some(RunMachineExtraAction::QueueLoad(entry.id.clone()));
                                }
                                if ui.small_button("×").on_hover_text("Remove").clicked() {
                                    *action = Some(RunMachineAction::QueueRemove(entry.id.clone()));
                                }
                            });
                        }
                    });
            }
        });

        // Hide Approval Inbox when pending count == 0!
        let pending: Vec<_> = intake
            .entries()
            .iter()
            .filter(|e| e.status == IntakeStatus::Pending)
            .collect();
        if pending.is_empty() {
            state.selected_intake_id = None;
        } else {
            ui.add_space(6.0);
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_min_width(card_inner_w);
                ui.strong(format!("Approval Inbox ({})", pending.len()));
                let valid = state
                    .selected_intake_id
                    .as_deref()
                    .is_some_and(|sid| pending.iter().any(|e| e.id == sid));
                if !valid {
                    state.selected_intake_id = Some(pending[0].id.clone());
                }
                let selected_id = state.selected_intake_id.clone();
                for entry in &pending {
                    let is_sel = selected_id.as_deref() == Some(entry.id.as_str());
                    let lbl = format!("{} ({})", entry.name, entry.source);
                    if ui.selectable_label(is_sel, lbl).clicked() {
                        state.selected_intake_id = Some(entry.id.clone());
                    }
                }
                ui.horizontal(|ui| {
                    let can_act = selected_id.is_some();
                    if ui
                        .add_enabled(can_act, egui::Button::new("Approve"))
                        .on_disabled_hover_text("Select a pending intake item first")
                        .clicked()
                        && let Some(id) = selected_id.clone()
                    {
                        *action = Some(RunMachineAction::ApproveIntake(id));
                    }
                    if ui
                        .add_enabled(can_act, egui::Button::new("Reject"))
                        .on_disabled_hover_text("Select a pending intake item first")
                        .clicked()
                        && let Some(id) = selected_id
                    {
                        *action = Some(RunMachineAction::RejectIntake(id));
                    }
                });
            });
        }
    };

    if wide {
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(left_w);
                ui.set_max_width(left_w);
                egui::ScrollArea::vertical()
                    .id_salt("run_cockpit_left_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        render_left(ui, state, &mut action);
                    });
            });
            ui.separator();
            ui.vertical(|ui| {
                ui.set_width(right_w);
                ui.set_max_width(right_w);
                egui::ScrollArea::vertical()
                    .id_salt("run_cockpit_right_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        render_right(ui, state, &mut action);
                    });
            });
        });
    } else {
        egui::ScrollArea::vertical()
            .id_salt("run_cockpit_stack_scroll")
            .show(ui, |ui| {
                render_left(ui, state, &mut action);
                ui.separator();
                render_right(ui, state, &mut action);
            });
    }

    action
}

fn draw_dashed_segment(
    painter: &egui::Painter,
    a: Pos2,
    b: Pos2,
    stroke: Stroke,
    dash: f32,
    gap: f32,
) {
    let delta = b - a;
    let len = delta.length();
    if len <= 1e-3 {
        return;
    }
    let dir = delta / len;
    let mut dist = 0.0_f32;
    while dist < len {
        let end = (dist + dash).min(len);
        painter.line_segment([a + dir * dist, a + dir * end], stroke);
        dist += dash + gap;
    }
}

fn draw_direction_chevron(painter: &egui::Painter, pts: &[Pos2], color: Color32) {
    if pts.len() < 2 {
        return;
    }
    // Find midpoint segment with visible pixel length
    let total_px: f32 = pts.windows(2).map(|w| w[0].distance(w[1])).sum();
    if total_px < 28.0 {
        return;
    }
    let want = total_px * 0.5;
    let mut acc = 0.0_f32;
    for w in pts.windows(2) {
        let len = w[0].distance(w[1]);
        if acc + len >= want && len > 4.0 {
            let f = (want - acc) / len;
            let tip = w[0] + (w[1] - w[0]) * f;
            let dir = (w[1] - w[0]) / len;
            let perp = vec2(-dir.y, dir.x);
            let wing = 4.5_f32;
            painter.line_segment(
                [tip, tip - dir * 6.0 + perp * wing],
                Stroke::new(1.5, color),
            );
            painter.line_segment(
                [tip, tip - dir * 6.0 - perp * wing],
                Stroke::new(1.5, color),
            );
            break;
        }
        acc += len;
    }
}

#[allow(clippy::too_many_arguments)]
fn show_real_run_canvas(
    ui: &mut egui::Ui,
    doc: &Document,
    contours: &[RunContourGeom],
    world_bbox: [f64; 4],
    sheet_size: Option<[f64; 2]>,
    zoom: &mut f32,
    pan: &mut egui::Vec2,
    head_xyz: [f64; 3],
    preview_head_mm: Option<[f64; 2]>,
    progress: f64,
    selected: Option<(usize, usize)>,
    laser_firing: bool,
    live_running: bool,
    has_top_warning: bool,
) -> (Option<(usize, usize)>, Option<RunMachineAction>) {
    let min_canvas_h = if has_top_warning { 166.0 } else { 190.0 };
    let size = vec2(
        ui.available_width().max(260.0),
        (ui.available_height() - 172.0).clamp(min_canvas_h, 520.0),
    );
    let (rect, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let first_part = doc
        .parts
        .first()
        .map(|p| p.name.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("Empty");
    resp.widget_info(|| {
        WidgetInfo::labeled(
            Role::Canvas,
            true,
            format!(
                "Live cutting monitor — {first_part} ({} contours)",
                contours.len()
            ),
        )
    });

    // Mouse-wheel zoom and middle/right-drag pan
    if resp.hovered() {
        let scroll = ui.input(|i| i.smooth_scroll_delta.y);
        if scroll.abs() > 0.1 {
            let factor = if scroll > 0.0 { 1.15 } else { 1.0 / 1.15 };
            *zoom = (*zoom * factor).clamp(0.25, 24.0);
        }
    }
    if resp.dragged_by(egui::PointerButton::Middle)
        || resp.dragged_by(egui::PointerButton::Secondary)
    {
        *pan += resp.drag_delta();
    }

    let frame_painter = ui.painter_at(rect);
    frame_painter.rect_filled(
        rect,
        CornerRadius::same(6),
        Color32::from_rgb(0x0A, 0x0D, 0x10),
    );
    frame_painter.rect_stroke(
        rect,
        CornerRadius::same(6),
        Stroke::new(1.5, Color32::from_gray(72)),
        StrokeKind::Inside,
    );
    // Clip all interior toolpath, rapid, and crosshair primitives strictly inside the border.
    let p = ui.painter_at(rect.shrink(2.0));

    let inner = rect.shrink(20.0);
    let [min_x, min_y, max_x, max_y] = world_bbox;
    let world_w = (max_x - min_x).max(1.0);
    let world_h = (max_y - min_y).max(1.0);
    let base_scale = (inner.width() as f64 / world_w).min(inner.height() as f64 / world_h);
    let scale = (base_scale * (*zoom as f64)).max(1e-4);
    let draw_w = world_w * scale;
    let draw_h = world_h * scale;
    let off_x = inner.min.x as f64 + (inner.width() as f64 - draw_w) * 0.5 + pan.x as f64;
    let off_y = inner.min.y as f64 + (inner.height() as f64 - draw_h) * 0.5 + pan.y as f64;

    let to_px = |wx: f64, wy: f64| -> Pos2 {
        let sx = off_x + (wx - min_x) * scale;
        let sy = off_y + (max_y - wy) * scale;
        pos2(sx as f32, sy as f32)
    };

    // Subtle background grid
    for i in 0..=4 {
        let f = i as f32 / 4.0;
        let gx = inner.min.x + inner.width() * f;
        let gy = inner.min.y + inner.height() * f;
        p.line_segment(
            [pos2(gx, inner.min.y), pos2(gx, inner.max.y)],
            Stroke::new(1.0, Color32::from_gray(24)),
        );
        p.line_segment(
            [pos2(inner.min.x, gy), pos2(inner.max.x, gy)],
            Stroke::new(1.0, Color32::from_gray(24)),
        );
    }

    // Sheet outline if declared
    if let Some([w, h]) = sheet_size {
        let p0 = to_px(0.0, h);
        let p1 = to_px(w, 0.0);
        p.rect_stroke(
            Rect::from_two_pos(p0, p1),
            CornerRadius::ZERO,
            Stroke::new(1.0, Color32::from_rgb(0x4E, 0x56, 0x62)),
            StrokeKind::Inside,
        );
    }

    // Dashed rapid travel moves from prev exit -> next pierce_mm
    let rapid_stroke = Stroke::new(1.0, Color32::from_rgba_unmultiplied(0x90, 0x98, 0xA6, 125));
    for w in contours.windows(2) {
        let end_pt = w[0].exit_mm();
        let start_pt = w[1].pierce_mm;
        let a = to_px(end_pt[0], end_pt[1]);
        let b = to_px(start_pt[0], start_pt[1]);
        if a.distance_sq(b) > 4.0 {
            draw_dashed_segment(&p, a, b, rapid_stroke, 4.0, 4.0);
        }
    }

    // Color palette for leads, pierce rings, and contour cut states
    let done_col = Color32::from_rgb(0x66, 0xBB, 0x6A);
    let pending_col = Color32::from_rgb(0x4D, 0x8F, 0xF0);
    let idle_col = Color32::from_rgb(0xD0, 0xD6, 0xDE);
    let sel_col = Color32::from_rgb(0xFF, 0xB3, 0x00);
    let lead_in_col = Color32::from_rgb(0xFF, 0x4F, 0xA0); // vivid magenta/pink
    let lead_out_col = Color32::from_rgb(0x38, 0xBD, 0xF8); // distinct sky-cyan
    let lead_err_col = Color32::from_rgb(0xFF, 0x44, 0x44); // danger red

    let mut clicked_contour = None;
    let click_pos = if resp.clicked() {
        resp.interact_pointer_pos()
    } else {
        None
    };
    let mut best_click_dist = 14.0_f32;
    let show_pierce_rings = contours.len() <= 200;
    let show_chevrons = contours.len() <= 150;

    let mut empty_cta: Option<RunMachineAction> = None;
    if contours.is_empty() {
        let msg_pos = pos2(rect.center().x, rect.center().y - 18.0);
        p.text(
            msg_pos,
            Align2::CENTER_CENTER,
            "No contours in active document.\nOpen or import a drawing in Design or Nest.",
            FontId::proportional(13.0),
            Color32::from_gray(190),
        );
        let cta_rect = Rect::from_center_size(
            pos2(rect.center().x, rect.center().y + 26.0),
            vec2(rect.width().clamp(180.0, 260.0), 34.0),
        );
        // IMPORTANT: Use `new_child` rather than `scope_builder` so rendering empty-state CTAs
        // inside `rect` NEVER rewinds the parent `Ui` cursor into the middle of the path view!
        let mut cta_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(cta_rect)
                .layout(Layout::top_down(Align::Center)),
        );
        cta_ui.horizontal(|ui| {
            ui.add_space(((cta_rect.width() - 210.0) * 0.5).max(0.0));
            if ui.button("Go to Design").clicked() {
                empty_cta = Some(RunMachineAction::Command("workspace.design".to_string()));
            }
            if ui.button("Import CAD").clicked() {
                empty_cta = Some(RunMachineAction::Command("file.import".to_string()));
            }
        });
    } else {
        for c in contours {
            let body_px: Vec<Pos2> = c.points_mm.iter().map(|&[x, y]| to_px(x, y)).collect();
            if body_px.len() < 2 {
                continue;
            }
            let li_px: Vec<Pos2> = c.lead_in_pts_mm.iter().map(|&[x, y]| to_px(x, y)).collect();
            let lo_px: Vec<Pos2> = c
                .lead_out_pts_mm
                .iter()
                .map(|&[x, y]| to_px(x, y))
                .collect();
            let is_sel = selected == Some((c.part_index, c.contour_index));
            let li_col = if c.lead_error {
                lead_err_col
            } else {
                lead_in_col
            };
            let lo_col = if c.lead_error {
                lead_err_col
            } else {
                lead_out_col
            };
            let stroke_w = if is_sel { 2.8 } else { 1.8 };

            if progress >= c.end_frac && progress > 0.0 {
                // Completed contour (lead-in + body + lead-out)
                if li_px.len() >= 2 {
                    p.add(egui::Shape::line(
                        li_px.clone(),
                        Stroke::new(stroke_w, done_col),
                    ));
                }
                p.add(egui::Shape::line(
                    body_px.clone(),
                    Stroke::new(
                        if is_sel { 3.0 } else { 2.0 },
                        if is_sel { sel_col } else { done_col },
                    ),
                ));
                if lo_px.len() >= 2 {
                    p.add(egui::Shape::line(
                        lo_px.clone(),
                        Stroke::new(stroke_w, done_col),
                    ));
                }
            } else if progress > c.start_frac && progress < c.end_frac {
                // Active contour — split seamlessly across lead-in -> body -> lead-out
                let span = (c.end_frac - c.start_frac).max(1e-9);
                let local_t = ((progress - c.start_frac) / span).clamp(0.0, 1.0);
                let want = local_t * c.length_mm;

                // Lead-in segment
                if li_px.len() >= 2 {
                    if want >= c.lead_in_len_mm {
                        p.add(egui::Shape::line(li_px.clone(), Stroke::new(2.4, done_col)));
                    } else {
                        let (pre, suf, _) = split_polyline_at_dist(&c.lead_in_pts_mm, want);
                        if pre.len() >= 2 {
                            let pre_px: Vec<Pos2> = pre.iter().map(|&[x, y]| to_px(x, y)).collect();
                            p.add(egui::Shape::line(pre_px, Stroke::new(2.4, done_col)));
                        }
                        if suf.len() >= 2 {
                            let suf_px: Vec<Pos2> = suf.iter().map(|&[x, y]| to_px(x, y)).collect();
                            p.add(egui::Shape::line(suf_px, Stroke::new(2.2, li_col)));
                        }
                    }
                }

                // Body segment
                if want <= c.lead_in_len_mm {
                    let col = if is_sel { sel_col } else { pending_col };
                    p.add(egui::Shape::line(
                        body_px.clone(),
                        Stroke::new(if is_sel { 3.0 } else { 2.0 }, col),
                    ));
                } else if want >= c.lead_in_len_mm + c.body_len_mm {
                    p.add(egui::Shape::line(
                        body_px.clone(),
                        Stroke::new(2.4, done_col),
                    ));
                } else {
                    let (pre, suf, _) = interpolate_contour_split(c, local_t);
                    if pre.len() >= 2 {
                        let pre_px: Vec<Pos2> = pre.iter().map(|&[x, y]| to_px(x, y)).collect();
                        p.add(egui::Shape::line(pre_px, Stroke::new(2.6, done_col)));
                    }
                    if suf.len() >= 2 {
                        let suf_px: Vec<Pos2> = suf.iter().map(|&[x, y]| to_px(x, y)).collect();
                        p.add(egui::Shape::line(
                            suf_px,
                            Stroke::new(
                                if is_sel { 3.0 } else { 2.2 },
                                if is_sel { sel_col } else { pending_col },
                            ),
                        ));
                    }
                }

                // Lead-out segment
                if lo_px.len() >= 2 {
                    let lo_want = want - c.lead_in_len_mm - c.body_len_mm;
                    if lo_want <= 0.0 {
                        p.add(egui::Shape::line(
                            lo_px.clone(),
                            Stroke::new(stroke_w, lo_col),
                        ));
                    } else {
                        let (pre, suf, _) = split_polyline_at_dist(&c.lead_out_pts_mm, lo_want);
                        if pre.len() >= 2 {
                            let pre_px: Vec<Pos2> = pre.iter().map(|&[x, y]| to_px(x, y)).collect();
                            p.add(egui::Shape::line(pre_px, Stroke::new(2.4, done_col)));
                        }
                        if suf.len() >= 2 {
                            let suf_px: Vec<Pos2> = suf.iter().map(|&[x, y]| to_px(x, y)).collect();
                            p.add(egui::Shape::line(suf_px, Stroke::new(stroke_w, lo_col)));
                        }
                    }
                }
            } else {
                // Pending or idle contour
                let (body_col, body_w) = if is_sel {
                    (sel_col, 3.0)
                } else if progress > 0.0 {
                    (pending_col.gamma_multiply(0.9), 1.7)
                } else {
                    (idle_col, 1.6)
                };
                p.add(egui::Shape::line(
                    body_px.clone(),
                    Stroke::new(body_w, body_col),
                ));
                if show_chevrons {
                    draw_direction_chevron(&p, &body_px, body_col.gamma_multiply(0.85));
                }
                if li_px.len() >= 2 {
                    p.add(egui::Shape::line(
                        li_px.clone(),
                        Stroke::new(if is_sel { 2.6 } else { 2.0 }, li_col),
                    ));
                }
                if lo_px.len() >= 2 {
                    p.add(egui::Shape::line(
                        lo_px.clone(),
                        Stroke::new(if is_sel { 2.6 } else { 2.0 }, lo_col),
                    ));
                }
            }

            // Crisp pierce ring at pierce_mm
            if show_pierce_rings {
                let pierce_px = to_px(c.pierce_mm[0], c.pierce_mm[1]);
                let ring_col = if c.lead_error {
                    lead_err_col
                } else if li_px.len() >= 2 {
                    lead_in_col
                } else {
                    Color32::from_rgb(0xF5, 0x9E, 0x0B)
                };
                let r = if is_sel { 4.5 } else { 3.5 };
                p.circle_filled(pierce_px, r - 1.0, Color32::from_rgb(0x0A, 0x0D, 0x10));
                p.circle_stroke(pierce_px, r, Stroke::new(1.5, ring_col));
            }

            if let Some(cp) = click_pos {
                for poly in [&body_px, &li_px, &lo_px] {
                    for w in poly.windows(2) {
                        let d = dist_point_to_seg(cp, w[0], w[1]);
                        if d < best_click_dist {
                            best_click_dist = d;
                            clicked_contour = Some((c.part_index, c.contour_index));
                        }
                    }
                }
            }
        }
    }

    // Preview scrubber head marker (hidden during live run so real head marker stays unambiguous)
    if !live_running && let Some([px_mm, py_mm]) = preview_head_mm {
        let pm = to_px(px_mm, py_mm);
        p.circle_stroke(
            pm,
            6.0,
            Stroke::new(2.0, Color32::from_rgb(0xFF, 0xD4, 0x00)),
        );
        p.circle_filled(pm, 2.5, Color32::from_rgb(0xFF, 0xD4, 0x00));
    }

    // Live machine head crosshair
    let hx = to_px(head_xyz[0], head_xyz[1]);
    if laser_firing {
        p.circle_filled(
            hx,
            12.0,
            Color32::from_rgba_unmultiplied(0xFF, 0x3D, 0x00, 120),
        );
    }
    let cross_col = if laser_firing {
        Color32::from_rgb(0xFF, 0xD4, 0x00)
    } else {
        Color32::from_rgb(0x00, 0xE5, 0xFF)
    };
    p.line_segment(
        [pos2(hx.x - 12.0, hx.y), pos2(hx.x + 12.0, hx.y)],
        Stroke::new(1.5, cross_col),
    );
    p.line_segment(
        [pos2(hx.x, hx.y - 12.0), pos2(hx.x, hx.y + 12.0)],
        Stroke::new(1.5, cross_col),
    );

    (clicked_contour, empty_cta)
}

fn dist_point_to_seg(pt: Pos2, a: Pos2, b: Pos2) -> f32 {
    let ab = b - a;
    let len_sq = ab.length_sq();
    if len_sq <= 1e-6 {
        return pt.distance(a);
    }
    let t = ((pt - a).dot(ab) / len_sq).clamp(0.0, 1.0);
    pt.distance(a + ab * t)
}

// =============================================================================
// Machine Tab 4 — Full 1,129-Parameter Editor (ParamRegistry::embedded)
// =============================================================================

/// Backed by all **1,129** bundled parameters from [`ParamRegistry::embedded()`].
#[derive(Debug, Clone)]
pub struct ParamEditorState {
    pub registry: ParamRegistry,
    pub categories: Vec<String>,
    pub selected_category: usize, // 0 = All
    pub search: String,
    pub committed_values: IndexMap<(String, String), String>,
    pub draft_values: IndexMap<(String, String), String>,
    pub show_diff_modal: bool,
    pub last_status: String,
    pub pending_read_from_controller: bool,
    filtered_cache_key: String,
    filtered_indices: Vec<usize>,
}

impl Default for ParamEditorState {
    fn default() -> Self {
        Self::new()
    }
}

impl ParamEditorState {
    pub fn new() -> Self {
        let registry = ParamRegistry::embedded().unwrap_or_default();
        let mut categories = vec!["All".to_string()];
        let mut seen = indexmap::IndexSet::new();
        for entry in &registry.entries {
            let cat = if !entry.category.is_empty() {
                entry.category.clone()
            } else if !entry.table.is_empty() {
                entry.table.clone()
            } else {
                "General".to_string()
            };
            if seen.insert(cat.clone()) {
                categories.push(cat);
            }
        }
        let mut committed_values = IndexMap::with_capacity(registry.len());
        for e in &registry.entries {
            committed_values.insert((e.file.clone(), e.key.clone()), e.default.to_string());
        }
        let all_idxs: Vec<usize> = (0..registry.len()).collect();
        Self {
            registry,
            categories,
            selected_category: 0,
            search: String::new(),
            committed_values,
            draft_values: IndexMap::new(),
            show_diff_modal: false,
            last_status: String::new(),
            pending_read_from_controller: false,
            filtered_cache_key: String::new(),
            filtered_indices: all_idxs,
        }
    }

    pub fn take_pending_read_from_controller(&mut self) -> bool {
        std::mem::take(&mut self.pending_read_from_controller)
    }

    pub fn total_count(&self) -> usize {
        self.registry.len()
    }

    pub fn current_value<'a>(&'a self, def: &'a ParamDef) -> &'a str {
        let key = (def.file.clone(), def.key.clone());
        if let Some(d) = self.draft_values.get(&key) {
            d.as_str()
        } else if let Some(c) = self.committed_values.get(&key) {
            c.as_str()
        } else {
            def.default.as_str()
        }
    }

    pub fn pending_diffs(&self) -> Vec<ParamDiffEntry> {
        let mut diffs = Vec::new();
        for ((file, key), new_val) in &self.draft_values {
            let old_val = self
                .committed_values
                .get(&(file.clone(), key.clone()))
                .map(String::as_str)
                .unwrap_or("");
            if new_val != old_val {
                let def = self.registry.get(file, key);
                diffs.push(ParamDiffEntry {
                    file: file.clone(),
                    category: def
                        .map(|d| d.category.clone())
                        .unwrap_or_else(|| "General".to_string()),
                    key: key.clone(),
                    label: def.map(|d| d.lang.clone()).unwrap_or_default(),
                    old_value: old_val.to_string(),
                    new_value: new_val.clone(),
                    unit: def.map(|d| d.unit.clone()).unwrap_or_default(),
                });
            }
        }
        diffs
    }

    pub fn commit_pending(&mut self) {
        for (k, v) in self.draft_values.drain(..) {
            self.committed_values.insert(k, v);
        }
        self.show_diff_modal = false;
        self.last_status = "Committed parameter changes.".to_string();
    }

    pub fn discard_pending(&mut self) {
        self.draft_values.clear();
        self.show_diff_modal = false;
        self.last_status = "Discarded pending parameter changes.".to_string();
    }

    /// Build an `XmlParamFile` containing all draft (or committed) parameter values
    /// keyed by the exact `(def.file, def.key)` tuple edited by Tab 4 UI.
    pub fn build_xml_file(&self) -> XmlParamFile {
        let mut xml = XmlParamFile::default();
        for e in &self.registry.entries {
            let kp = (e.file.clone(), e.key.clone());
            let val = self
                .draft_values
                .get(&kp)
                .or_else(|| self.committed_values.get(&kp))
                .map(String::as_str)
                .unwrap_or(e.default.as_str());
            let cat = if !e.category.is_empty() {
                e.category.as_str()
            } else if !e.table.is_empty() {
                e.table.as_str()
            } else {
                "General"
            };
            xml.set_raw(cat, &e.key, val);
        }
        xml
    }

    /// Serialize all parameter values (reading `draft_values` then `committed_values` by
    /// `(def.file, def.key)`) into XML bytes ready to persist to disk.
    pub fn export_xml_bytes(&self) -> Vec<u8> {
        self.build_xml_file().to_bytes().unwrap_or_default()
    }

    /// Match imported XML entries against `ParamRegistry::embedded()` definitions and insert
    /// them into `draft_values` under `(def.file, def.key)`. Returns the number of matches.
    pub fn import_xml_file(&mut self, xml: &XmlParamFile) -> usize {
        let mut matched = 0usize;
        for e in &self.registry.entries {
            let raw = xml
                .get_raw(&e.category, &e.key)
                .or_else(|| xml.get_raw(&e.table, &e.key))
                .or_else(|| xml.get_raw(&e.file, &e.key))
                .or_else(|| {
                    e.key
                        .split_once('.')
                        .and_then(|(cat, sub)| xml.get_raw(cat, sub))
                });
            if let Some(val) = raw {
                self.draft_values
                    .insert((e.file.clone(), e.key.clone()), val.to_string());
                matched += 1;
            }
        }
        self.last_status = format!("Imported {matched} parameter value(s) from XML.");
        if matched > 0 {
            self.show_diff_modal = true;
        }
        matched
    }

    /// Export all parameters to an XML backup file (`param.backup_file`).
    pub fn export_xml_to_path(&self, path: &Path) -> Result<(), String> {
        let xml = self.build_xml_file();
        let bytes = xml.to_bytes().map_err(|e| e.to_string())?;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::write(path, bytes).map_err(|e| e.to_string())
    }

    /// Import parameter values from an XML file into `draft_values` for safety-diff review.
    pub fn import_xml_from_path(&mut self, path: &Path) -> Result<usize, String> {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        let xml = XmlParamFile::from_bytes(&bytes).map_err(|e| e.to_string())?;
        Ok(self.import_xml_file(&xml))
    }

    fn ensure_filtered(&mut self) {
        let cat = self
            .categories
            .get(self.selected_category)
            .map(String::as_str)
            .unwrap_or("All");
        let q = self.search.trim().to_ascii_lowercase();
        let cache_key = format!("{cat}\0{q}");
        if cache_key == self.filtered_cache_key && !self.filtered_indices.is_empty() {
            return;
        }
        if cache_key == self.filtered_cache_key && !q.is_empty() {
            return;
        }
        self.filtered_indices.clear();
        for (idx, e) in self.registry.entries.iter().enumerate() {
            if cat != "All" {
                let ec = if !e.category.is_empty() {
                    e.category.as_str()
                } else if !e.table.is_empty() {
                    e.table.as_str()
                } else {
                    "General"
                };
                if ec != cat {
                    continue;
                }
            }
            if !q.is_empty()
                && !e.key.to_ascii_lowercase().contains(&q)
                && !e.lang.to_ascii_lowercase().contains(&q)
                && !e.category.to_ascii_lowercase().contains(&q)
                && !e.table.to_ascii_lowercase().contains(&q)
            {
                continue;
            }
            self.filtered_indices.push(idx);
        }
        self.filtered_cache_key = cache_key;
    }

    pub fn show(&mut self, ui: &mut egui::Ui, mode: UserMode) -> Option<RunMachineAction> {
        let mut action = None;
        let editable = mode == UserMode::Service;
        let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
        self.ensure_filtered();

        ui.horizontal_wrapped(|ui| {
            ui.heading(format!(
                "Machine Parameters ({} total)",
                format_thousands(self.total_count())
            ));
            if !editable {
                egui::Frame::new()
                    .fill(tokens.warning_fill)
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(egui::Margin::symmetric(8, 3))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(
                                "Read-only in Engineer mode (unlock Service mode to edit)",
                            )
                            .small()
                            .strong()
                            .color(tokens.on_warning),
                        );
                    });
            }
        });

        ui.horizontal_wrapped(|ui| {
            let search_edit = ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .hint_text("Search 1,129 parameters by key, label, category, or table…")
                    .desired_width((ui.available_width() - 320.0).max(160.0)),
            );
            search_edit.widget_info(|| {
                WidgetInfo::labeled(Role::TextInput, true, "Search machine parameters")
            });
            ui.label(
                RichText::new(format!(
                    "Showing {} of {} parameters",
                    self.filtered_indices.len(),
                    self.total_count()
                ))
                .small()
                .monospace(),
            );
            if ui.button("Read from Controller").clicked() {
                self.pending_read_from_controller = true;
                self.last_status = "Requested parameter read from controller.".to_string();
            }
            if ui.button("Export XML").clicked() {
                action = Some(RunMachineAction::ExportParamsXml);
            }
            if ui
                .add_enabled(editable, egui::Button::new("Import XML"))
                .on_disabled_hover_text("Unlock Service mode to import machine parameters")
                .clicked()
            {
                action = Some(RunMachineAction::ImportParamsXml);
            }
        });

        // Category filter chips
        ui.horizontal_wrapped(|ui| {
            for (idx, cat) in self.categories.iter().enumerate() {
                if ui
                    .selectable_label(self.selected_category == idx, cat)
                    .clicked()
                {
                    self.selected_category = idx;
                }
            }
        });
        ui.separator();

        // Pending changes action bar
        let diffs = self.pending_diffs();
        if editable && !diffs.is_empty() {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{} pending edit(s)", diffs.len()))
                        .strong()
                        .color(tokens.warning),
                );
                if ui.button("Write / Apply Changes").clicked() {
                    self.show_diff_modal = true;
                }
                if ui.button("Discard").clicked() {
                    self.discard_pending();
                }
            });
            ui.separator();
        }
        if !self.last_status.is_empty() {
            ui.label(RichText::new(&self.last_status).small().weak());
        }

        // Virtualized row scroll area so all 1,129 parameters scroll effortlessly at 60 FPS
        let row_h = 24.0_f32;
        let filtered_len = self.filtered_indices.len();
        egui::ScrollArea::vertical()
            .id_salt("param_editor_1129_scroll")
            .auto_shrink([false, false])
            .show_rows(ui, row_h, filtered_len, |ui, range| {
                for row_i in range {
                    let entry_idx = self.filtered_indices[row_i];
                    let def = &self.registry.entries[entry_idx];
                    let key_pair = (def.file.clone(), def.key.clone());
                    let mut val_buf = self
                        .draft_values
                        .get(&key_pair)
                        .or_else(|| self.committed_values.get(&key_pair))
                        .cloned()
                        .unwrap_or_else(|| def.default.clone());
                    let dirty = self.draft_values.get(&key_pair).is_some_and(|d| {
                        self.committed_values.get(&key_pair).map(String::as_str) != Some(d.as_str())
                    });

                    ui.horizontal(|ui| {
                        ui.add_sized(
                            vec2(170.0, row_h - 2.0),
                            egui::Label::new(RichText::new(&def.key).monospace().small().color(
                                if dirty {
                                    tokens.warning
                                } else {
                                    ui.visuals().strong_text_color()
                                },
                            ))
                            .truncate(),
                        );
                        ui.add_sized(
                            vec2(110.0, row_h - 2.0),
                            egui::Label::new(RichText::new(&def.category).small().weak())
                                .truncate(),
                        );
                        let resp = ui
                            .add_enabled(
                                editable,
                                egui::TextEdit::singleline(&mut val_buf)
                                    .id(egui::Id::unique(("param_editor_val", entry_idx)))
                                    .desired_width(110.0),
                            )
                            .on_disabled_hover_text("Unlock Service mode to edit parameters");
                        let p_lbl = format!("Parameter {} value", def.key);
                        resp.widget_info(move || {
                            WidgetInfo::labeled(Role::TextInput, editable, p_lbl.clone())
                        });
                        if resp.changed() {
                            self.draft_values.insert(key_pair, val_buf);
                        }
                        if !def.unit.is_empty() {
                            ui.label(RichText::new(&def.unit).small().weak());
                        }
                        if !def.lang.is_empty() {
                            ui.label(RichText::new(&def.lang).small().weak());
                        }
                    });
                }
            });

        // Safety Diff Confirmation Modal (Service mode writes)
        if self.show_diff_modal {
            let mut do_confirm = false;
            let mut do_cancel = false;
            egui::Window::new("Confirm Hardware Parameter Write (Safety Diff)")
                .collapsible(false)
                .resizable(true)
                .default_size(vec2(560.0, 360.0))
                .show(ui.ctx(), |ui| {
                    ui.label(
                        RichText::new(format!(
                            "Review {} parameter change(s) before writing to controller:",
                            diffs.len()
                        ))
                        .strong(),
                    );
                    ui.separator();
                    egui::ScrollArea::vertical()
                        .max_height(220.0)
                        .show(ui, |ui| {
                            egui::Grid::new("param_diff_grid")
                                .num_columns(3)
                                .striped(true)
                                .show(ui, |ui| {
                                    ui.strong("Parameter");
                                    ui.strong("Old");
                                    ui.strong("New");
                                    ui.end_row();
                                    for d in &diffs {
                                        ui.label(RichText::new(&d.key).monospace().small());
                                        ui.label(RichText::new(&d.old_value).monospace().small());
                                        ui.label(
                                            RichText::new(&d.new_value)
                                                .monospace()
                                                .small()
                                                .color(tokens.warning),
                                        );
                                        ui.end_row();
                                    }
                                });
                        });
                    ui.separator();
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Confirm Write").clicked() {
                            do_confirm = true;
                        }
                        if ui.button("Cancel").clicked() {
                            do_cancel = true;
                        }
                    });
                });
            if do_confirm {
                let payload = diffs;
                self.commit_pending();
                action = Some(RunMachineAction::WriteParamsDiff(payload));
            } else if do_cancel {
                self.show_diff_modal = false;
            }
        }

        action
    }
}

fn format_thousands(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().rev().enumerate() {
        if i > 0 && i % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

// =============================================================================
// Driver-Specific Parameter Editor (non-FSCUT machines on Tab 4)
// =============================================================================

#[derive(Debug, Clone, Default)]
pub struct DriverParamEditorState {
    pub search: String,
    pub selected_category: usize,
    pub draft_values: IndexMap<String, String>,
    pub show_diff_modal: bool,
    pub last_status: String,
}

impl DriverParamEditorState {
    pub fn discard_pending(&mut self) {
        self.draft_values.clear();
        self.show_diff_modal = false;
        self.last_status = "Discarded pending parameter changes.".to_string();
    }

    pub fn pending_diffs(
        &self,
        profile: &MachineProfile,
        specs: &[DriverParamSpec],
    ) -> Vec<(DriverParamSpec, String, String)> {
        let mut diffs = Vec::new();
        for spec in specs {
            if let Some(new_val) = self.draft_values.get(&spec.key) {
                let old_val = read_profile_driver_param(profile, spec);
                if new_val.trim() != old_val.trim() {
                    diffs.push((spec.clone(), old_val, new_val.trim().to_string()));
                }
            }
        }
        diffs
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        profile: &mut MachineProfile,
        mode: UserMode,
    ) -> Option<RunMachineAction> {
        let mut action = None;
        let editable = mode == UserMode::Service;
        let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
        let specs = driver_parameter_specs(profile);

        let mut categories = vec!["All".to_string()];
        for s in &specs {
            if !s.category.is_empty() && !categories.iter().any(|c| c == &s.category) {
                categories.push(s.category.clone());
            }
        }
        if self.selected_category >= categories.len() {
            self.selected_category = 0;
        }
        let active_cat = categories[self.selected_category].as_str();
        let q = self.search.trim().to_ascii_lowercase();
        let filtered: Vec<&DriverParamSpec> = specs
            .iter()
            .filter(|s| active_cat == "All" || s.category == active_cat)
            .filter(|s| {
                q.is_empty()
                    || s.code.to_ascii_lowercase().contains(&q)
                    || s.key.to_ascii_lowercase().contains(&q)
                    || s.label.to_ascii_lowercase().contains(&q)
                    || s.category.to_ascii_lowercase().contains(&q)
                    || s.description.to_ascii_lowercase().contains(&q)
            })
            .collect();

        ui.horizontal_wrapped(|ui| {
            ui.heading(format!(
                "{} Parameters ({} total)",
                profile.driver_badge(),
                specs.len()
            ));
            if !editable {
                egui::Frame::new()
                    .fill(tokens.warning_fill)
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(egui::Margin::symmetric(8, 3))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new(
                                "Read-only in Engineer mode (unlock Service mode to edit)",
                            )
                            .small()
                            .strong()
                            .color(tokens.on_warning),
                        );
                    });
            }
        });

        ui.horizontal_wrapped(|ui| {
            let search_edit = ui.add(
                egui::TextEdit::singleline(&mut self.search)
                    .hint_text(format!(
                        "Search {} parameters by code, label, or category…",
                        specs.len()
                    ))
                    .desired_width((ui.available_width() - 280.0).max(160.0)),
            );
            search_edit.widget_info(|| {
                WidgetInfo::labeled(Role::TextInput, true, "Search machine parameters")
            });
            ui.label(
                RichText::new(format!(
                    "Showing {} of {} parameters",
                    filtered.len(),
                    specs.len()
                ))
                .small()
                .monospace(),
            );
            if profile.driver_kind.eq_ignore_ascii_case("grblhal") {
                let exp_r = ui.button("Export $$");
                exp_r.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Export $$"));
                if exp_r.clicked() {
                    action = Some(RunMachineAction::ExportDriverParams);
                }
                let imp_r = ui
                    .add_enabled(editable, egui::Button::new("Import $$"))
                    .on_disabled_hover_text("Unlock Service mode to import GRBL $$ settings");
                imp_r.widget_info(|| WidgetInfo::labeled(Role::Button, editable, "Import $$"));
                if imp_r.clicked() {
                    action = Some(RunMachineAction::ImportDriverParams);
                }
            }
        });

        ui.horizontal_wrapped(|ui| {
            for (idx, cat) in categories.iter().enumerate() {
                if ui
                    .selectable_label(self.selected_category == idx, cat)
                    .clicked()
                {
                    self.selected_category = idx;
                }
            }
        });
        ui.separator();

        let diffs = self.pending_diffs(profile, &specs);
        if editable && !diffs.is_empty() {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{} pending edit(s)", diffs.len()))
                        .strong()
                        .color(tokens.warning),
                );
                if ui.button("Write / Apply Changes").clicked() {
                    self.show_diff_modal = true;
                }
                if ui.button("Discard").clicked() {
                    self.discard_pending();
                }
            });
            ui.separator();
        }
        if !self.last_status.is_empty() {
            ui.label(RichText::new(&self.last_status).small().weak());
        }

        egui::ScrollArea::vertical()
            .id_salt("driver_param_editor_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for spec in filtered {
                    let committed = read_profile_driver_param(profile, spec);
                    let mut val_buf = self
                        .draft_values
                        .get(&spec.key)
                        .cloned()
                        .unwrap_or_else(|| committed.clone());
                    let dirty = self
                        .draft_values
                        .get(&spec.key)
                        .is_some_and(|d| d.trim() != committed.trim());

                    ui.horizontal(|ui| {
                        ui.add_sized(
                            vec2(78.0, 22.0),
                            egui::Label::new(RichText::new(&spec.code).monospace().strong().color(
                                if dirty {
                                    tokens.warning
                                } else {
                                    ui.visuals().strong_text_color()
                                },
                            ))
                            .truncate(),
                        );
                        ui.add_sized(
                            vec2(150.0, 22.0),
                            egui::Label::new(RichText::new(&spec.label).small()).truncate(),
                        );
                        let resp = ui
                            .add_enabled(
                                editable,
                                egui::TextEdit::singleline(&mut val_buf)
                                    .id(egui::Id::unique(("drv_param_val", &profile.id, &spec.key)))
                                    .desired_width(104.0),
                            )
                            .on_disabled_hover_text("Unlock Service mode to edit parameters");
                        let p_lbl = format!("Parameter {} value", spec.code);
                        resp.widget_info(move || {
                            WidgetInfo::labeled(Role::TextInput, editable, p_lbl.clone())
                        });
                        if resp.changed() {
                            self.draft_values.insert(spec.key.clone(), val_buf);
                        }
                        if !spec.unit.is_empty() {
                            ui.add_sized(
                                vec2(62.0, 22.0),
                                egui::Label::new(RichText::new(&spec.unit).small().weak())
                                    .truncate(),
                            );
                        }
                        if !spec.description.is_empty() {
                            ui.label(RichText::new(&spec.description).small().weak());
                        }
                    });
                }
            });

        if self.show_diff_modal {
            let mut do_confirm = false;
            let mut do_cancel = false;
            egui::Window::new("Confirm Driver Parameter Write (Safety Diff)")
                .collapsible(false)
                .resizable(true)
                .default_size(vec2(560.0, 340.0))
                .show(ui.ctx(), |ui| {
                    ui.label(
                        RichText::new(format!(
                            "Review {} parameter change(s) for {} before saving:",
                            diffs.len(),
                            profile.name
                        ))
                        .strong(),
                    );
                    ui.separator();
                    egui::ScrollArea::vertical()
                        .max_height(210.0)
                        .show(ui, |ui| {
                            egui::Grid::new("driver_param_diff_grid")
                                .num_columns(4)
                                .striped(true)
                                .show(ui, |ui| {
                                    ui.strong("Code");
                                    ui.strong("Parameter");
                                    ui.strong("Old");
                                    ui.strong("New");
                                    ui.end_row();
                                    for (spec, old_v, new_v) in &diffs {
                                        ui.label(RichText::new(&spec.code).monospace().small());
                                        ui.label(RichText::new(&spec.label).small());
                                        ui.label(RichText::new(old_v).monospace().small());
                                        ui.label(
                                            RichText::new(new_v)
                                                .monospace()
                                                .small()
                                                .color(tokens.warning),
                                        );
                                        ui.end_row();
                                    }
                                });
                        });
                    ui.separator();
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui.button("Confirm Write").clicked() {
                            do_confirm = true;
                        }
                        if ui.button("Cancel").clicked() {
                            do_cancel = true;
                        }
                    });
                });
            if do_confirm {
                let count = diffs.len();
                for (k, v) in self.draft_values.drain(..) {
                    write_profile_driver_param(profile, &k, &v);
                }
                self.show_diff_modal = false;
                self.last_status =
                    format!("Applied {count} parameter change(s) to {}.", profile.name);
                action = Some(RunMachineAction::SaveMachineProfile(profile.clone()));
            } else if do_cancel {
                self.show_diff_modal = false;
            }
        }

        action
    }
}

// =============================================================================
// Machine Workspace Tabs 0–5 State & Renderer
// =============================================================================

#[derive(Debug, Clone)]
pub struct MachineTabsState {
    pub active_coord_system: String,
    pub coord_offsets: IndexMap<String, [f64; 2]>,
    pub endpoint_draft: String,
    pub ping_readout: String,
    pub monitor_tab: MonitorTab,
    pub edge_seek_mode: usize,
    pub params: ParamEditorState,
    pub profile_draft: MachineProfile,
    pub driver_params_ui: DriverParamEditorState,
    pub transport_scheme_draft: String,
    pub serial_port_draft: String,
    pub serial_baud_draft: u32,
    pub net_host_draft: String,
    pub net_port_draft: u16,
    pub fw_confirm_text: String,
    pub fw_status_msg: String,
    pub units: UnitsConfig,
    pub live_safety_state: Option<SafetyState>,
    pub live_speed_mm_s: f64,
    pub live_laser_firing: bool,
    pub pending_extra_action: Option<RunMachineExtraAction>,
}

impl Default for MachineTabsState {
    fn default() -> Self {
        let mut coord_offsets = IndexMap::new();
        for &(id, _, _) in &COORD_SYSTEMS {
            coord_offsets.insert(id.to_string(), [0.0, 0.0]);
        }
        let profile_draft =
            MachineProfile::fscut_default("fscut-main", "Fiber Laser (FSCUT)", "10.1.1.168", 502);
        let endpoint_draft = profile_draft.endpoint.display_uri();
        Self {
            active_coord_system: "floating".to_string(),
            coord_offsets,
            endpoint_draft,
            ping_readout: "No probe run yet.".to_string(),
            monitor_tab: MonitorTab::Controller,
            edge_seek_mode: 2,
            params: ParamEditorState::new(),
            profile_draft,
            driver_params_ui: DriverParamEditorState::default(),
            transport_scheme_draft: "udp".to_string(),
            serial_port_draft: "/dev/ttyUSB0".to_string(),
            serial_baud_draft: 115_200,
            net_host_draft: "10.1.1.168".to_string(),
            net_port_draft: 502,
            fw_confirm_text: String::new(),
            fw_status_msg: String::new(),
            units: UnitsConfig::default(),
            live_safety_state: None,
            live_speed_mm_s: 0.0,
            live_laser_firing: false,
            pending_extra_action: None,
        }
    }
}

impl MachineTabsState {
    pub fn sync_transport_drafts_from_endpoint(&mut self, endpoint: &EndpointUri) {
        self.transport_scheme_draft = endpoint.scheme().to_string();
        match endpoint {
            EndpointUri::Udp { host, port, .. } | EndpointUri::Tcp { host, port } => {
                self.net_host_draft = host.clone();
                self.net_port_draft = *port;
            }
            EndpointUri::Serial { path, baud, .. } => {
                self.serial_port_draft = path.clone();
                self.serial_baud_draft = *baud;
            }
            _ => {}
        }
    }

    pub fn sync_from_profile(&mut self, profile: &MachineProfile) {
        self.profile_draft = profile.clone();
        self.endpoint_draft = profile.endpoint.display_uri();
        self.sync_transport_drafts_from_endpoint(&profile.endpoint);
        self.driver_params_ui.draft_values.clear();
        self.driver_params_ui.show_diff_modal = false;
    }

    fn rebuild_endpoint_from_transport_drafts(&mut self) {
        let local_port = match &self.profile_draft.endpoint {
            EndpointUri::Udp { local_port, .. } => *local_port,
            _ if self.profile_draft.driver_kind.eq_ignore_ascii_case("ruida") => Some(40200),
            _ => None,
        };
        let new_ep = match self.transport_scheme_draft.as_str() {
            "serial" => {
                let path = if self.serial_port_draft.trim().is_empty() {
                    "/dev/ttyUSB0".to_string()
                } else {
                    self.serial_port_draft.trim().to_string()
                };
                EndpointUri::serial_8n1(path, self.serial_baud_draft.max(1200))
            }
            "tcp" => {
                let host = if self.net_host_draft.trim().is_empty() {
                    "127.0.0.1".to_string()
                } else {
                    self.net_host_draft.trim().to_string()
                };
                EndpointUri::Tcp {
                    host,
                    port: self.net_port_draft.max(1),
                }
            }
            "usb_bulk" => match &self.profile_draft.endpoint {
                EndpointUri::UsbBulk { .. } => self.profile_draft.endpoint.clone(),
                _ => EndpointUri::UsbBulk {
                    vid: 0x9588,
                    pid: 0x9899,
                    serial: None,
                    interface: 0,
                    ep_out: None,
                    ep_in: None,
                },
            },
            "sim" => EndpointUri::Sim {
                instance_id: self.profile_draft.id.clone(),
            },
            _ => {
                let host = if self.net_host_draft.trim().is_empty() {
                    "10.1.1.168".to_string()
                } else {
                    self.net_host_draft.trim().to_string()
                };
                EndpointUri::Udp {
                    host,
                    port: self.net_port_draft.max(1),
                    local_port,
                }
            }
        };
        self.profile_draft.endpoint = new_ep;
        self.endpoint_draft = self.profile_draft.endpoint.display_uri();
    }

    pub fn take_pending_extra_action(&mut self) -> Option<RunMachineExtraAction> {
        self.pending_extra_action.take()
    }
    pub fn sync_from_machine_config(&mut self, cfg: &MachineConfig) {
        if !cfg.coord_system.is_empty() {
            self.active_coord_system = cfg.coord_system.clone();
        }
        for (k, v) in &cfg.tool_offsets {
            self.coord_offsets.insert(k.clone(), [v[0], v[1]]);
        }
    }

    pub fn apply_coord_system_id(&mut self, id: &str) {
        self.active_coord_system = id.to_string();
        self.coord_offsets
            .entry(id.to_string())
            .or_insert([0.0, 0.0]);
    }

    pub fn active_coord_label(&self) -> &str {
        COORD_SYSTEMS
            .iter()
            .find(|(id, _, _)| *id == self.active_coord_system)
            .map(|(_, label, _)| *label)
            .unwrap_or(&self.active_coord_system)
    }
}

fn synthesize_fallback_profile(conn: &MachineConnectionView) -> MachineProfile {
    let parsed_ep = EndpointUri::parse_uri(&conn.endpoint_display).ok();
    let mut prof = match conn.driver_kind.trim().to_ascii_lowercase().as_str() {
        "grblhal" => MachineProfile::grblhal_default(
            &conn.active_profile_id,
            &conn.active_profile_name,
            parsed_ep.unwrap_or_else(|| EndpointUri::serial_8n1("/dev/ttyUSB0", 115_200)),
        ),
        "ruida" => {
            let mut p = MachineProfile::ruida_default(
                &conn.active_profile_id,
                &conn.active_profile_name,
                "192.168.1.88",
                50200,
            );
            if let Some(ep) = parsed_ep {
                p.endpoint = ep;
            }
            p
        }
        "galvo" => MachineProfile::galvo_default(
            &conn.active_profile_id,
            &conn.active_profile_name,
            parsed_ep.unwrap_or_else(|| EndpointUri::Sim {
                instance_id: conn.active_profile_id.clone(),
            }),
        ),
        _ => {
            let mut p = MachineProfile::fscut_default(
                &conn.active_profile_id,
                &conn.active_profile_name,
                "10.1.1.168",
                502,
            );
            p.driver_kind = conn.driver_kind.clone();
            if let Some(ep) = parsed_ep {
                p.endpoint = ep;
            }
            p
        }
    };
    prof.set_has_height_follower(conn.supports_height_follower);
    prof.set_has_autofocus(conn.supports_autofocus);
    prof.set_has_edge_seek(conn.supports_edge_seek);
    prof
}

/// Actionable remedy lookup for controller/ledger alarms.
pub fn alarm_remedy(code: u32, kind: &str, message: &str) -> &'static str {
    let k = kind.to_ascii_lowercase();
    let m = message.to_ascii_lowercase();
    if k.contains("chiller") || m.contains("chiller") || m.contains("water") || code == 302 {
        "Check chiller power, water level, flow sensor, and coolant temperature (18–26 °C)."
    } else if k.contains("gas") || m.contains("gas") || code == 505 {
        "Verify assist gas cylinder pressure, regulator setting, and main supply valve."
    } else if k.contains("servo") || m.contains("servo") || code == 401 {
        "Check servo drive fault LED, mechanical obstruction, and axis cables before resetting."
    } else if k.contains("door") || m.contains("door") || m.contains("interlock") {
        "Verify enclosure doors are fully closed and safety interlock switches are engaged."
    } else if k.contains("estop") || m.contains("e-stop") || m.contains("emergency") {
        "Release physical E-stop mushroom button, clear the hazard, and press Reset Fault."
    } else if k.contains("follow") || m.contains("capacit") {
        "Inspect cutting nozzle tightness, ceramic ring cleanliness, and RF coaxial cable."
    } else if m.contains("hard limit") || k.contains("hard_limit") {
        "Hard limit switch triggered (ALARM:1): jog clear of limit switches, inspect wiring, and re-home ($H)."
    } else if m.contains("soft limit") || k.contains("soft_limit") {
        "Soft limit exceeded work envelope (ALARM:2): verify job origin and $130-$132 max travel settings."
    } else if m.contains("homing fail") || k.contains("homing") {
        "Homing cycle failed (ALARM:8/9): verify limit switch actuation, pull-off distance ($27), and stepper power."
    } else if m.contains("probe fail") || k.contains("probe") {
        "Probe cycle failed (ALARM:4/5): inspect touch probe wiring, pull-up state, and starting clearance."
    } else {
        "Check controller status registers and verify physical interlocks before clearing."
    }
}

/// Pure-Rust UTC timestamp formatter (`YYYY-MM-DD HH:MM:SS`) via civil-from-days conversion.
pub fn format_utc_timestamp(ts_s: f64) -> String {
    if !ts_s.is_finite() || ts_s <= 0.0 {
        return "—".to_string();
    }
    let secs = ts_s.floor() as i64;
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400);
    let hh = sod / 3600;
    let mm = (sod % 3600) / 60;
    let ss = sod % 60;
    // Howard Hinnant civil_from_days
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}")
}

fn format_duration_s(dur: Option<f64>) -> String {
    match dur {
        Some(s) if s.is_finite() && s >= 0.0 => format!("{}s", s.round_ties_even() as u64),
        _ => "Active".to_string(),
    }
}

/// Render the full **Machine** workspace Tabs 0–5, preserving 100% of HAL profile switching.
#[allow(clippy::too_many_arguments)]
pub fn show_machine_workspace_full(
    ui: &mut egui::Ui,
    selected_tab: &mut usize,
    conn: &MachineConnectionView,
    tabs_state: &mut MachineTabsState,
    mode: UserMode,
    connected: bool,
    head_xyz: [f64; 3],
    homed: bool,
    active_alarms: &[AlarmEntry],
    alarm_history: &AlarmHistory,
    jog_pad: &mut JogPad,
    hold_to_fire: &mut HoldToFireButton,
    curve_plot: &CurvePlot,
    pendant_contribs: &[ActiveSlotContribution],
    plugin_manager: &PluginManager,
    plugin_ui: &mut PluginHostUiState,
    now_ms: u64,
    dt_s: f64,
) -> Option<RunMachineAction> {
    let mut action = None;
    let tokens = ThemeTokens::for_theme(current_theme_from_ctx(ui.ctx()));
    ui.ctx().data_mut(|d| {
        d.insert_temp(
            egui::Id::unique("rslaser_live_speed_unit"),
            tabs_state.units.speed.clone(),
        );
    });
    let live_safety_state = ui
        .ctx()
        .data(|d| d.get_temp::<SafetyState>(egui::Id::unique("rslaser_live_safety_state")));
    let profile_switch_locked = live_safety_state.as_ref().map_or(hold_to_fire.armed, |s| {
        matches!(
            s,
            SafetyState::Armed { .. } | SafetyState::Running { .. } | SafetyState::Paused { .. }
        )
    });

    if tabs_state.profile_draft.id != conn.active_profile_id {
        let fallback = synthesize_fallback_profile(conn);
        tabs_state.sync_from_profile(&fallback);
    }

    let len_is_in = tabs_state.units.length.eq_ignore_ascii_case("in");
    let len_mul = if len_is_in { 1.0 / 25.4 } else { 1.0 };
    let len_unit = if len_is_in { "in" } else { "mm" };

    // Persistent Active Machine Header Strip ABOVE the Tab 0..5 selector bar
    egui::Frame::new()
        .fill(tokens.alt_base)
        .stroke(Stroke::new(1.0, tokens.border))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(8, 4))
        .show(ui, |ui| {
            ui.set_min_width((ui.available_width() - 4.0).max(200.0));
            ui.horizontal_wrapped(|ui| {
                let wa = tabs_state.profile_draft.work_area_mm;
                let bed_summary = if len_is_in {
                    format!(
                        "{:.1}×{:.1}×{:.1} {len_unit}",
                        wa[0] * len_mul,
                        wa[1] * len_mul,
                        wa[2] * len_mul
                    )
                } else {
                    format!("{:.0}×{:.0}×{:.0} {len_unit}", wa[0], wa[1], wa[2])
                };
                ui.label(
                    RichText::new(format!("Active Machine: {}", conn.active_profile_name)).strong(),
                );
                ui.label(RichText::new("·").weak());
                ui.label(
                    RichText::new(tabs_state.profile_draft.driver_badge())
                        .monospace()
                        .small(),
                );
                ui.label(RichText::new("·").weak());
                ui.label(
                    RichText::new(format!(
                        "{} {:.0} W",
                        tabs_state.profile_draft.laser_source().label(),
                        tabs_state.profile_draft.rated_power_w()
                    ))
                    .small(),
                );
                ui.label(RichText::new("·").weak());
                ui.label(RichText::new(bed_summary).monospace().small());
                ui.label(RichText::new("·").weak());
                if connected {
                    ui.label(
                        RichText::new("Connected")
                            .small()
                            .strong()
                            .color(tokens.success),
                    );
                } else {
                    ui.label(
                        RichText::new("Offline")
                            .small()
                            .strong()
                            .color(tokens.warning),
                    );
                }

                let can_add_machine = !profile_switch_locked && mode != UserMode::Operator;
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.add_enabled_ui(can_add_machine, |ui| {
                        let mb = ui.menu_button("+ Add Machine v", |ui| {
                            for (label, dk) in [
                                ("FSCUT Fiber Cutter", "fscut"),
                                ("grblHAL G-Code Laser", "grblhal"),
                                ("Ruida CO2 Laser", "ruida"),
                                ("Galvo Marker", "galvo"),
                            ] {
                                if ui.button(label).clicked() {
                                    action = Some(RunMachineAction::CreateMachineProfile {
                                        driver_kind: dk.to_string(),
                                    });
                                    ui.close();
                                }
                            }
                        });
                        mb.response.widget_info(|| {
                            WidgetInfo::labeled(Role::Button, can_add_machine, "+ Add Machine v")
                        });
                    });
                });
            });
        });
    ui.add_space(4.0);

    let tab4_label = if conn.driver_kind.eq_ignore_ascii_case("fscut") {
        "Parameters (1,129)".to_string()
    } else if conn.driver_kind.eq_ignore_ascii_case("grblhal") {
        "Parameters (GRBL $$)".to_string()
    } else {
        format!("Parameters ({})", tabs_state.profile_draft.driver_badge())
    };

    // Tab definitions: Tab 4 is viewable READ-ONLY in Engineer mode and editable in Service mode!
    let tabs: Vec<(&str, UserMode, bool)> = vec![
        ("Connection", UserMode::Operator, true),
        (
            "Homing & jog",
            UserMode::Operator,
            conn.supports_homing || conn.supports_jog,
        ),
        ("Guided setup", UserMode::Operator, true),
        ("Monitors", UserMode::Engineer, true),
        (tab4_label.as_str(), UserMode::Engineer, true),
        ("Alarms & firmware", UserMode::Operator, true),
    ];

    ui.horizontal_wrapped(|ui| {
        for (idx, (label, min_mode, visible)) in tabs.iter().enumerate() {
            if !*visible {
                continue;
            }
            let allowed = mode.allows(*min_mode);
            let resp = ui.add_enabled(
                allowed,
                egui::Button::selectable(*selected_tab == idx, *label),
            );
            if !allowed {
                resp.on_disabled_hover_text(format!("Requires {} mode", min_mode.as_str()));
            } else if resp.clicked() {
                *selected_tab = idx;
            }
        }
    });
    ui.separator();

    match *selected_tab {
        // Tab 0 — Connection & HAL Profile Switcher (100% hal_profile_ui_tests compatible)
        0 => {
            egui::ScrollArea::vertical()
                .id_salt("machine_tab0_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.heading("Controller Connection");
                    ui.add_space(4.0);

                    let card_w = (ui.available_width() - 20.0).max(260.0);

                    // Active Profile Card
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.set_min_width(card_w);
                        ui.strong("Active Profile");
                        ui.add_space(4.0);
                        egui::ScrollArea::horizontal()
                            .id_salt("machine_conn_summary_hscroll")
                            .show(ui, |ui| {
                                egui::Grid::new("machine_conn_summary_full")
                                    .num_columns(2)
                                    .striped(true)
                                    .spacing(vec2(18.0, 5.0))
                                    .show(ui, |ui| {
                                        ui.strong("Profile");
                                        ui.label(&conn.active_profile_name);
                                        ui.end_row();
                                        ui.strong("Driver");
                                        ui.label(RichText::new(&conn.driver_kind).monospace());
                                        ui.end_row();
                                        ui.strong("Endpoint");
                                        ui.label(RichText::new(&conn.endpoint_display).monospace());
                                        ui.end_row();
                                        ui.strong("Execution paradigm");
                                        ui.label(
                                            RichText::new(format!("{:?}", conn.paradigm))
                                                .monospace()
                                                .small(),
                                        );
                                        ui.end_row();
                                        ui.strong("Buffer bound");
                                        let bound_label = match &conn.buffer_bound {
                                            BufferBoundModel::BoundedFifoMs {
                                                default_ms,
                                                min_ms,
                                                max_ms,
                                            } => {
                                                format!("Timed FIFO buffer ({default_ms} ms, range {min_ms}..{max_ms} ms)")
                                            }
                                            BufferBoundModel::PlannerLookaheadCap {
                                                default_ms,
                                                rx_bytes,
                                            } => format!(
                                                "Planner lookahead buffer ({default_ms} ms, {rx_bytes} B RX)"
                                            ),
                                            BufferBoundModel::AutonomousSpool { .. } => {
                                                "Autonomous controller spool".to_string()
                                            }
                                            BufferBoundModel::ScanListChunk {
                                                max_vectors_per_chunk,
                                                max_chunk_ms,
                                            } => format!(
                                                "Scan-list chunk buffer ({max_vectors_per_chunk} vectors, {max_chunk_ms} ms)"
                                            ),
                                        };
                                        ui.label(bound_label);
                                        ui.end_row();
                                        ui.strong("Status");
                                        ui.label(if connected {
                                            RichText::new("Connected").strong().color(tokens.success)
                                        } else {
                                            RichText::new("Disconnected").strong().color(tokens.danger)
                                        });
                                        ui.end_row();
                                    });
                            });

                        if let BufferBoundModel::AutonomousSpool { warning } = &conn.buffer_bound {
                            ui.add_space(6.0);
                            egui::Frame::group(ui.style())
                                .fill(tokens.warning_fill)
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "WARNING (AutonomousSpool): {warning}"
                                        ))
                                        .strong()
                                        .color(tokens.on_warning),
                                    );
                                });
                        }

                        if conn.profiles.len() > 1 {
                            ui.add_space(8.0);
                            ui.horizontal_wrapped(|ui| {
                                ui.strong("Switch machine profile:");
                                for (pid, pname, pkind) in &conn.profiles {
                                    let selected = pid == &conn.active_profile_id;
                                    let resp = ui
                                        .add_enabled(
                                            !profile_switch_locked,
                                            egui::Button::selectable(
                                                selected,
                                                format!("{pname} ({pkind})"),
                                            ),
                                        )
                                        .on_disabled_hover_text(
                                            "Disarm and stop active jobs before switching profile",
                                        );
                                    if resp.clicked() && !selected {
                                        action = Some(RunMachineAction::SwitchProfile(pid.clone()));
                                    }
                                }
                            });
                        }
                    });

                    ui.add_space(8.0);

                    // Transport & Endpoint Card
                    let transport_editable = !profile_switch_locked;
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.set_min_width(card_w);
                        ui.strong("Transport & Endpoint");
                        ui.add_space(4.0);

                        let dk = conn.driver_kind.trim().to_ascii_lowercase();
                        ui.add_enabled_ui(transport_editable, |ui| {
                            if dk == "grblhal" {
                                let mut transport_dirty = false;
                                egui::Grid::new("tab0_grbl_transport_grid")
                                    .num_columns(2)
                                    .spacing(vec2(12.0, 6.0))
                                    .show(ui, |ui| {
                                        ui.label("Transport:");
                                        let cur_scheme_lbl = match tabs_state.transport_scheme_draft.as_str() {
                                            "tcp" => "TCP Socket",
                                            "sim" => "Simulator",
                                            _ => "Serial USB",
                                        };
                                        let sc_cb = egui::ComboBox::from_id_salt("tab0_grbl_scheme_cb")
                                            .selected_text(cur_scheme_lbl)
                                            .show_ui(ui, |ui| {
                                                for (val, lbl) in [
                                                    ("serial", "Serial USB"),
                                                    ("tcp", "TCP Socket"),
                                                    ("sim", "Simulator"),
                                                ] {
                                                    if ui
                                                        .selectable_value(
                                                            &mut tabs_state.transport_scheme_draft,
                                                            val.to_string(),
                                                            lbl,
                                                        )
                                                        .changed()
                                                    {
                                                        transport_dirty = true;
                                                    }
                                                }
                                            });
                                        sc_cb.response.widget_info(|| {
                                            WidgetInfo::labeled(
                                                Role::ComboBox,
                                                transport_editable,
                                                "Transport scheme",
                                            )
                                        });
                                        ui.end_row();

                                        if tabs_state.transport_scheme_draft == "tcp" {
                                            ui.label("Controller Host:");
                                            let hr = ui.add(
                                                egui::TextEdit::singleline(
                                                    &mut tabs_state.net_host_draft,
                                                )
                                                .desired_width(180.0),
                                            );
                                            hr.widget_info(|| {
                                                WidgetInfo::labeled(
                                                    Role::TextInput,
                                                    transport_editable,
                                                    "Controller IP or host",
                                                )
                                            });
                                            if hr.changed() {
                                                transport_dirty = true;
                                            }
                                            ui.end_row();

                                            ui.label("TCP Port:");
                                            let pr = ui.add(
                                                egui::DragValue::new(
                                                    &mut tabs_state.net_port_draft,
                                                )
                                                .range(1..=65535),
                                            );
                                            pr.widget_info(|| {
                                                WidgetInfo::labeled(
                                                    Role::SpinButton,
                                                    transport_editable,
                                                    "Controller port",
                                                )
                                            });
                                            if pr.changed() {
                                                transport_dirty = true;
                                            }
                                            ui.end_row();
                                        } else if tabs_state.transport_scheme_draft != "sim" {
                                            ui.label("Serial Port:");
                                            let sr = ui.add(
                                                egui::TextEdit::singleline(
                                                    &mut tabs_state.serial_port_draft,
                                                )
                                                .hint_text("/dev/ttyUSB0 or COM3")
                                                .desired_width(180.0),
                                            );
                                            sr.widget_info(|| {
                                                WidgetInfo::labeled(
                                                    Role::TextInput,
                                                    transport_editable,
                                                    "Serial port",
                                                )
                                            });
                                            if sr.changed() {
                                                transport_dirty = true;
                                            }
                                            ui.end_row();

                                            ui.label("Baud Rate:");
                                            let bd_cb = egui::ComboBox::from_id_salt("tab0_grbl_baud_cb")
                                                .selected_text(format!(
                                                    "{}",
                                                    tabs_state.serial_baud_draft
                                                ))
                                                .show_ui(ui, |ui| {
                                                    for baud in [
                                                        9600_u32, 57_600, 115_200, 230_400,
                                                        460_800, 921_600,
                                                    ] {
                                                        if ui
                                                            .selectable_value(
                                                                &mut tabs_state.serial_baud_draft,
                                                                baud,
                                                                format!("{baud}"),
                                                            )
                                                            .changed()
                                                        {
                                                            transport_dirty = true;
                                                        }
                                                    }
                                                });
                                            bd_cb.response.widget_info(|| {
                                                WidgetInfo::labeled(
                                                    Role::ComboBox,
                                                    transport_editable,
                                                    "Serial baud rate",
                                                )
                                            });
                                            ui.end_row();
                                        }
                                    });
                                if transport_dirty {
                                    tabs_state.rebuild_endpoint_from_transport_drafts();
                                }

                                ui.horizontal_wrapped(|ui| {
                                    let specs = driver_parameter_specs(&tabs_state.profile_draft);
                                    let mut s32_on = specs
                                        .iter()
                                        .find(|s| s.key == "$32")
                                        .map(|s| {
                                            read_profile_driver_param(&tabs_state.profile_draft, s)
                                                != "0"
                                        })
                                        .unwrap_or(true);
                                    if ui.checkbox(&mut s32_on, "$32 Laser Mode").changed() {
                                        write_profile_driver_param(
                                            &mut tabs_state.profile_draft,
                                            "$32",
                                            if s32_on { "1" } else { "0" },
                                        );
                                    }
                                    ui.separator();
                                    ui.label("Max Laser S ($30):");
                                    let mut s30_val = specs
                                        .iter()
                                        .find(|s| s.key == "$30")
                                        .and_then(|s| {
                                            read_profile_driver_param(&tabs_state.profile_draft, s)
                                                .parse::<f64>()
                                                .ok()
                                        })
                                        .unwrap_or(1000.0);
                                    let s30_r = ui.add(
                                        egui::DragValue::new(&mut s30_val)
                                            .range(1.0..=65535.0)
                                            .speed(10.0),
                                    );
                                    s30_r.widget_info(|| {
                                        WidgetInfo::labeled(
                                            Role::SpinButton,
                                            transport_editable,
                                            "Max Laser S ($30)",
                                        )
                                    });
                                    if s30_r.changed() {
                                        write_profile_driver_param(
                                            &mut tabs_state.profile_draft,
                                            "$30",
                                            &format!("{s30_val:.0}"),
                                        );
                                    }
                                });
                            } else if dk == "galvo" {
                                let mut transport_dirty = false;
                                egui::Grid::new("tab0_galvo_transport_grid")
                                    .num_columns(2)
                                    .spacing(vec2(12.0, 6.0))
                                    .show(ui, |ui| {
                                        ui.label("Transport:");
                                        let cur_lbl = if tabs_state.transport_scheme_draft == "sim" {
                                            "Simulator"
                                        } else {
                                            "USB Bulk"
                                        };
                                        let sc_cb =
                                            egui::ComboBox::from_id_salt("tab0_galvo_scheme_cb")
                                                .selected_text(cur_lbl)
                                                .show_ui(ui, |ui| {
                                                    for (val, lbl) in [
                                                        ("usb_bulk", "USB Bulk"),
                                                        ("sim", "Simulator"),
                                                    ] {
                                                        if ui
                                                            .selectable_value(
                                                                &mut tabs_state
                                                                    .transport_scheme_draft,
                                                                val.to_string(),
                                                                lbl,
                                                            )
                                                            .changed()
                                                        {
                                                            transport_dirty = true;
                                                        }
                                                    }
                                                });
                                        sc_cb.response.widget_info(|| {
                                            WidgetInfo::labeled(
                                                Role::ComboBox,
                                                transport_editable,
                                                "Transport scheme",
                                            )
                                        });
                                        ui.end_row();

                                        ui.label("Q-Switch Freq (kHz):");
                                        let specs =
                                            driver_parameter_specs(&tabs_state.profile_draft);
                                        let mut qsw = specs
                                            .iter()
                                            .find(|s| s.key == "q_switch_khz")
                                            .and_then(|s| {
                                                read_profile_driver_param(
                                                    &tabs_state.profile_draft,
                                                    s,
                                                )
                                                .parse::<f64>()
                                                .ok()
                                            })
                                            .unwrap_or(30.0);
                                        let qr = ui.add(
                                            egui::DragValue::new(&mut qsw)
                                                .range(1.0..=1000.0)
                                                .speed(1.0)
                                                .suffix(" kHz"),
                                        );
                                        qr.widget_info(|| {
                                            WidgetInfo::labeled(
                                                Role::SpinButton,
                                                transport_editable,
                                                "Q-Switch frequency (kHz)",
                                            )
                                        });
                                        if qr.changed() {
                                            write_profile_driver_param(
                                                &mut tabs_state.profile_draft,
                                                "q_switch_khz",
                                                &format!("{qsw:.1}"),
                                            );
                                        }
                                        ui.end_row();

                                        ui.label("DAC Resolution:");
                                        let mut dac_bits = specs
                                            .iter()
                                            .find(|s| s.key == "dac_bits")
                                            .and_then(|s| {
                                                read_profile_driver_param(
                                                    &tabs_state.profile_draft,
                                                    s,
                                                )
                                                .parse::<i64>()
                                                .ok()
                                            })
                                            .unwrap_or(16);
                                        let dac_cb =
                                            egui::ComboBox::from_id_salt("tab0_galvo_dac_cb")
                                                .selected_text(format!("{dac_bits}-bit"))
                                                .show_ui(ui, |ui| {
                                                    for (bits, lbl) in [
                                                        (16_i64, "16-bit (XY2-100)"),
                                                        (20_i64, "20-bit (SL2-100)"),
                                                    ] {
                                                        if ui
                                                            .selectable_value(
                                                                &mut dac_bits,
                                                                bits,
                                                                lbl,
                                                            )
                                                            .changed()
                                                        {
                                                            write_profile_driver_param(
                                                                &mut tabs_state.profile_draft,
                                                                "dac_bits",
                                                                &format!("{dac_bits}"),
                                                            );
                                                        }
                                                    }
                                                });
                                        dac_cb.response.widget_info(|| {
                                            WidgetInfo::labeled(
                                                Role::ComboBox,
                                                transport_editable,
                                                "DAC resolution (bits)",
                                            )
                                        });
                                        ui.end_row();
                                    });
                                if transport_dirty {
                                    tabs_state.rebuild_endpoint_from_transport_drafts();
                                }
                            } else {
                                let mut transport_dirty = false;
                                egui::Grid::new("tab0_net_transport_grid")
                                    .num_columns(2)
                                    .spacing(vec2(12.0, 6.0))
                                    .show(ui, |ui| {
                                        ui.label("Transport:");
                                        let cur_lbl =
                                            match tabs_state.transport_scheme_draft.as_str() {
                                                "tcp" => "TCP",
                                                "sim" => "Simulator",
                                                _ => "UDP",
                                            };
                                        let sc_cb =
                                            egui::ComboBox::from_id_salt("tab0_net_scheme_cb")
                                                .selected_text(cur_lbl)
                                                .show_ui(ui, |ui| {
                                                    for (val, lbl) in [
                                                        ("udp", "UDP"),
                                                        ("tcp", "TCP"),
                                                        ("sim", "Simulator"),
                                                    ] {
                                                        if ui
                                                            .selectable_value(
                                                                &mut tabs_state
                                                                    .transport_scheme_draft,
                                                                val.to_string(),
                                                                lbl,
                                                            )
                                                            .changed()
                                                        {
                                                            transport_dirty = true;
                                                        }
                                                    }
                                                });
                                        sc_cb.response.widget_info(|| {
                                            WidgetInfo::labeled(
                                                Role::ComboBox,
                                                transport_editable,
                                                "Transport scheme",
                                            )
                                        });
                                        ui.end_row();

                                        if tabs_state.transport_scheme_draft != "sim" {
                                            ui.label("Controller IP / Host:");
                                            let hr = ui.add(
                                                egui::TextEdit::singleline(
                                                    &mut tabs_state.net_host_draft,
                                                )
                                                .desired_width(180.0),
                                            );
                                            hr.widget_info(|| {
                                                WidgetInfo::labeled(
                                                    Role::TextInput,
                                                    transport_editable,
                                                    "Controller IP or host",
                                                )
                                            });
                                            if hr.changed() {
                                                transport_dirty = true;
                                            }
                                            ui.end_row();

                                            ui.label("Port:");
                                            let pr = ui.add(
                                                egui::DragValue::new(
                                                    &mut tabs_state.net_port_draft,
                                                )
                                                .range(1..=65535),
                                            );
                                            pr.widget_info(|| {
                                                WidgetInfo::labeled(
                                                    Role::SpinButton,
                                                    transport_editable,
                                                    "Controller port",
                                                )
                                            });
                                            if pr.changed() {
                                                transport_dirty = true;
                                            }
                                            ui.end_row();
                                        }
                                    });
                                if transport_dirty {
                                    tabs_state.rebuild_endpoint_from_transport_drafts();
                                }
                            }
                        });

                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Endpoint URI:");
                            let ep_r = ui.add(
                                egui::TextEdit::singleline(&mut tabs_state.endpoint_draft)
                                    .desired_width(290.0),
                            );
                            ep_r.widget_info(|| {
                                WidgetInfo::labeled(Role::TextInput, true, "Endpoint URI")
                            });
                            if ep_r.changed()
                                && let Ok(parsed) = EndpointUri::parse_uri(&tabs_state.endpoint_draft)
                            {
                                tabs_state.profile_draft.endpoint = parsed.clone();
                                tabs_state.sync_transport_drafts_from_endpoint(&parsed);
                            }
                            if ui
                                .button(if connected { "Reconnect" } else { "Connect" })
                                .clicked()
                            {
                                action = Some(RunMachineAction::Connect {
                                    endpoint: tabs_state.endpoint_draft.trim().to_string(),
                                });
                            }
                            if ui
                                .add_enabled(connected, egui::Button::new("Disconnect"))
                                .on_disabled_hover_text("Controller is already disconnected")
                                .clicked()
                            {
                                action = Some(RunMachineAction::Disconnect);
                            }
                            let is_serial = tabs_state.profile_draft.endpoint.scheme() == "serial"
                                || tabs_state.endpoint_draft.trim().starts_with("serial://");
                            let ping_lbl = if is_serial {
                                "Probe Serial / Handshake"
                            } else {
                                "Test Network / Ping"
                            };
                            if ui.button(ping_lbl).clicked() {
                                action = Some(RunMachineAction::PingNetcheck);
                            }
                        });
                        ui.add_space(2.0);
                        ui.label(
                            RichText::new(format!("Netcheck: {}", tabs_state.ping_readout))
                                .small()
                                .monospace(),
                        );
                    });

                    ui.add_space(8.0);

                    // Machine Specifications & Hardware Capabilities Card
                    let specs_editable = mode != UserMode::Operator && !profile_switch_locked;
                    egui::Frame::group(ui.style()).show(ui, |ui| {
                        ui.set_min_width(card_w);
                        ui.horizontal_wrapped(|ui| {
                            ui.strong("Machine Specifications & Hardware Capabilities");
                            if mode == UserMode::Operator {
                                ui.label(
                                    RichText::new(
                                        "Read-only in Operator mode (unlock Engineer or Service mode to edit)",
                                    )
                                    .small()
                                    .weak(),
                                );
                            }
                        });
                        ui.add_space(4.0);

                        ui.add_enabled_ui(specs_editable, |ui| {
                            egui::Grid::new("tab0_machine_specs_grid")
                                .num_columns(2)
                                .spacing(vec2(12.0, 6.0))
                                .show(ui, |ui| {
                                    ui.label("Machine name:");
                                    let nr = ui.add(
                                        egui::TextEdit::singleline(
                                            &mut tabs_state.profile_draft.name,
                                        )
                                        .desired_width(220.0),
                                    );
                                    nr.widget_info(|| {
                                        WidgetInfo::labeled(
                                            Role::TextInput,
                                            specs_editable,
                                            "Machine name",
                                        )
                                    });
                                    ui.end_row();

                                    ui.label("Laser source:");
                                    let mut cur_src = tabs_state.profile_draft.laser_source();
                                    let src_cb =
                                        egui::ComboBox::from_id_salt("tab0_laser_source_cb")
                                            .selected_text(cur_src.label())
                                            .show_ui(ui, |ui| {
                                                for src in LaserSourceKind::ALL {
                                                    if ui
                                                        .selectable_value(
                                                            &mut cur_src,
                                                            src,
                                                            src.label(),
                                                        )
                                                        .changed()
                                                    {
                                                        tabs_state
                                                            .profile_draft
                                                            .set_laser_source(cur_src);
                                                    }
                                                }
                                            });
                                    src_cb.response.widget_info(|| {
                                        WidgetInfo::labeled(
                                            Role::ComboBox,
                                            specs_editable,
                                            "Laser source",
                                        )
                                    });
                                    ui.end_row();

                                    ui.label("Rated power (W):");
                                    let mut pwr_w = tabs_state.profile_draft.rated_power_w();
                                    let pr = ui.add(
                                        egui::DragValue::new(&mut pwr_w)
                                            .range(1.0..=60_000.0)
                                            .speed(10.0)
                                            .suffix(" W"),
                                    );
                                    pr.widget_info(|| {
                                        WidgetInfo::labeled(
                                            Role::SpinButton,
                                            specs_editable,
                                            "Rated power (W)",
                                        )
                                    });
                                    if pr.changed() {
                                        tabs_state.profile_draft.set_rated_power_w(pwr_w);
                                    }
                                    ui.end_row();

                                    ui.label(format!("Work area ({len_unit}):"));
                                    ui.horizontal_wrapped(|ui| {
                                        for (axis_idx, axis_name, drv_key) in [
                                            (0_usize, "X", "$130"),
                                            (1_usize, "Y", "$131"),
                                            (2_usize, "Z", "$132"),
                                        ] {
                                            ui.label(format!("{axis_name}:"));
                                            let mut disp_v =
                                                tabs_state.profile_draft.work_area_mm[axis_idx]
                                                    * len_mul;
                                            let ar = ui.add(
                                                egui::DragValue::new(&mut disp_v)
                                                    .range(0.0..=(20_000.0 * len_mul))
                                                    .speed(1.0 * len_mul)
                                                    .suffix(format!(" {len_unit}")),
                                            );
                                            let a11y = format!("Work area {axis_name} ({len_unit})");
                                            ar.widget_info(move || {
                                                WidgetInfo::labeled(
                                                    Role::SpinButton,
                                                    specs_editable,
                                                    a11y.clone(),
                                                )
                                            });
                                            if ar.changed() {
                                                let mm_v = (disp_v / len_mul).max(0.0);
                                                tabs_state.profile_draft.work_area_mm[axis_idx] =
                                                    mm_v;
                                                if tabs_state
                                                    .profile_draft
                                                    .driver_kind
                                                    .eq_ignore_ascii_case("grblhal")
                                                {
                                                    write_profile_driver_param(
                                                        &mut tabs_state.profile_draft,
                                                        drv_key,
                                                        &format!("{mm_v:.1}"),
                                                    );
                                                }
                                                if let KinematicModel::Galvo2d { field_mm, .. }
                                                | KinematicModel::Galvo3d { field_mm, .. } =
                                                    &mut tabs_state.profile_draft.kinematics
                                                {
                                                    if axis_idx == 0 {
                                                        field_mm.0 = mm_v;
                                                    } else if axis_idx == 1 {
                                                        field_mm.1 = mm_v;
                                                    }
                                                }
                                            }
                                        }
                                    });
                                    ui.end_row();

                                    ui.label("Kinematics:");
                                    let cur_kin_code = match tabs_state.profile_draft.kinematics {
                                        KinematicModel::CartesianXy => 0_u8,
                                        KinematicModel::CartesianXyz => 1,
                                        KinematicModel::Galvo2d { .. }
                                        | KinematicModel::Galvo3d { .. } => 3,
                                        _ => 2,
                                    };
                                    let kin_labels =
                                        ["2-Axis XY", "3-Axis XYZ", "4-Axis XYZW", "Galvo 2D"];
                                    let mut chosen_kin = cur_kin_code;
                                    let kin_cb =
                                        egui::ComboBox::from_id_salt("tab0_kinematics_cb")
                                            .selected_text(kin_labels[cur_kin_code as usize])
                                            .show_ui(ui, |ui| {
                                                for (idx, lbl) in kin_labels.iter().enumerate() {
                                                    if ui
                                                        .selectable_value(
                                                            &mut chosen_kin,
                                                            idx as u8,
                                                            *lbl,
                                                        )
                                                        .changed()
                                                    {
                                                        let wa =
                                                            tabs_state.profile_draft.work_area_mm;
                                                        match chosen_kin {
                                                            0 => {
                                                                tabs_state
                                                                    .profile_draft
                                                                    .kinematics =
                                                                    KinematicModel::CartesianXy;
                                                                tabs_state
                                                                    .profile_draft
                                                                    .set_has_z_axis(false);
                                                            }
                                                            1 => {
                                                                tabs_state
                                                                    .profile_draft
                                                                    .kinematics =
                                                                    KinematicModel::CartesianXyz;
                                                                tabs_state
                                                                    .profile_draft
                                                                    .set_has_z_axis(true);
                                                            }
                                                            2 => {
                                                                tabs_state
                                                                    .profile_draft
                                                                    .kinematics =
                                                                    KinematicModel::CartesianXyzw;
                                                                tabs_state
                                                                    .profile_draft
                                                                    .set_has_z_axis(true);
                                                            }
                                                            _ => {
                                                                tabs_state
                                                                    .profile_draft
                                                                    .kinematics =
                                                                    KinematicModel::Galvo2d {
                                                                        field_mm: (wa[0], wa[1]),
                                                                        focal_length_mm: 163.0,
                                                                    };
                                                                tabs_state
                                                                    .profile_draft
                                                                    .set_has_z_axis(false);
                                                            }
                                                        }
                                                    }
                                                }
                                            });
                                    kin_cb.response.widget_info(|| {
                                        WidgetInfo::labeled(
                                            Role::ComboBox,
                                            specs_editable,
                                            "Kinematics",
                                        )
                                    });
                                    ui.end_row();
                                });

                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                let mut zf = tabs_state.profile_draft.has_height_follower();
                                if ui
                                    .checkbox(&mut zf, "Capacitive Height Follower (ZF)")
                                    .changed()
                                {
                                    tabs_state.profile_draft.set_has_height_follower(zf);
                                }
                                let mut af = tabs_state.profile_draft.has_autofocus();
                                if ui.checkbox(&mut af, "Motorized Autofocus (AF)").changed() {
                                    tabs_state.profile_draft.set_has_autofocus(af);
                                }
                                let mut es = tabs_state.profile_draft.has_edge_seek();
                                if ui.checkbox(&mut es, "Capacitive Edge Seek").changed() {
                                    tabs_state.profile_draft.set_has_edge_seek(es);
                                }
                                let mut gas = tabs_state.profile_draft.has_assist_gas();
                                if ui.checkbox(&mut gas, "Assist Gas / Air Assist").changed() {
                                    tabs_state.profile_draft.set_has_assist_gas(gas);
                                }
                            });
                        });

                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            let save_r = ui
                                .add_enabled(
                                    specs_editable,
                                    egui::Button::new(
                                        RichText::new("Save Machine Profile").strong(),
                                    ),
                                )
                                .on_disabled_hover_text(
                                    "Unlock Engineer/Service mode and disarm machine to save profile",
                                );
                            save_r.widget_info(|| {
                                WidgetInfo::labeled(
                                    Role::Button,
                                    specs_editable,
                                    "Save Machine Profile",
                                )
                            });
                            if save_r.clicked() {
                                action = Some(RunMachineAction::SaveMachineProfile(
                                    tabs_state.profile_draft.clone(),
                                ));
                            }

                            let dup_r = ui
                                .add_enabled(
                                    specs_editable,
                                    egui::Button::new("Duplicate Profile"),
                                )
                                .on_disabled_hover_text(
                                    "Unlock Engineer/Service mode and disarm machine to duplicate profile",
                                );
                            dup_r.widget_info(|| {
                                WidgetInfo::labeled(
                                    Role::Button,
                                    specs_editable,
                                    "Duplicate Profile",
                                )
                            });
                            if dup_r.clicked() {
                                action = Some(RunMachineAction::DuplicateMachineProfile(
                                    tabs_state.profile_draft.id.clone(),
                                ));
                            }

                            let can_del = specs_editable && conn.profiles.len() > 1;
                            let del_r = ui
                                .add_enabled(can_del, egui::Button::new("Delete Profile"))
                                .on_disabled_hover_text(if conn.profiles.len() <= 1 {
                                    "At least one machine profile must remain configured"
                                } else {
                                    "Unlock Engineer/Service mode and disarm machine to delete profile"
                                });
                            del_r.widget_info(|| {
                                WidgetInfo::labeled(Role::Button, can_del, "Delete Profile")
                            });
                            if del_r.clicked() {
                                action = Some(RunMachineAction::DeleteMachineProfile(
                                    tabs_state.profile_draft.id.clone(),
                                ));
                            }
                        });
                    });
                });
        }

        // Tab 1 — Homing, Jog, Hold-to-Fire & Coordinate Systems
        1 => {
            ui.heading("Homing, Manual Jog & Coordinate Systems");
            egui::ScrollArea::vertical().show(ui, |ui| {
                if !pendant_contribs.is_empty() {
                    for contrib in pendant_contribs {
                        if show_slot_contribution_pill(ui, contrib) {
                            action = Some(RunMachineAction::OpenPluginWorkspace {
                                plugin_id: contrib.plugin_id.clone(),
                                workspace_id: contrib.workspace.id.clone(),
                            });
                        }
                        egui::Frame::group(ui.style()).show(ui, |ui| {
                            render_plugin_panel_inline(
                                ui,
                                plugin_ui,
                                plugin_manager,
                                &contrib.plugin_id,
                                &contrib.workspace.id,
                            );
                        });
                        ui.add_space(6.0);
                    }
                    ui.separator();
                }

                // Homing row
                if !conn.supports_homing {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new("Active machine kinematics do not use homing switches.")
                                .weak(),
                        );
                        if ui.button("Set Origin").clicked() {
                            action = Some(RunMachineAction::SetOrigin);
                        }
                        if ui.button("Return to Origin").clicked() {
                            action = Some(RunMachineAction::GoOrigin);
                        }
                    });
                } else {
                    let homeable_axes: Vec<String> = tabs_state
                        .profile_draft
                        .default_capabilities()
                        .axes
                        .into_iter()
                        .filter(|a| a.can_home)
                        .map(|a| a.name)
                        .collect();
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Home All").clicked() {
                            action = Some(RunMachineAction::HomeAxis("all".to_string()));
                        }
                        for ax in &homeable_axes {
                            if ui.button(format!("Home {ax}")).clicked() {
                                action = Some(RunMachineAction::HomeAxis(ax.clone()));
                            }
                        }
                        if ui.button("Set Origin").clicked() {
                            action = Some(RunMachineAction::SetOrigin);
                        }
                        if ui.button("Return to Origin").clicked() {
                            action = Some(RunMachineAction::GoOrigin);
                        }
                        ui.label(
                            RichText::new(if homed { "[Homed]" } else { "[Not homed]" })
                                .small()
                                .strong(),
                        );
                    });
                }
                ui.separator();

                ui.horizontal_top(|ui| {
                    if let Some(evt) = jog_pad.show(ui, now_ms) {
                        action = Some(RunMachineAction::Safety(evt));
                    }
                    ui.separator();
                    ui.vertical(|ui| {
                        ui.strong("Manual Beam Test");
                        if let Some(evt) = hold_to_fire.show(ui, dt_s) {
                            action = Some(RunMachineAction::Safety(evt));
                        }
                        ui.add_space(10.0);
                        ui.strong("Step Jog Distance");
                        ui.horizontal_wrapped(|ui| {
                            for (val, lbl) in [
                                (0.1, "0.1 mm step"),
                                (1.0, "1.0 mm step"),
                                (10.0, "10 mm step"),
                                (50.0, "50 mm step"),
                            ] {
                                let sel = (jog_pad.step_mm - val).abs() < 1e-6;
                                if ui.selectable_label(sel, lbl).clicked() {
                                    jog_pad.step_mm = val;
                                }
                            }
                        });
                        ui.label(
                            RichText::new(format!(
                                "Live XYZ: {:.3}, {:.3}, {:.3} mm",
                                head_xyz[0], head_xyz[1], head_xyz[2]
                            ))
                            .monospace()
                            .small(),
                        );
                    });
                });

                ui.separator();
                ui.strong(format!(
                    "Coordinate System Selector (Active: {})",
                    tabs_state.active_coord_label()
                ));
                ui.horizontal_wrapped(|ui| {
                    for &(cid, label, desc) in &COORD_SYSTEMS {
                        let sel = tabs_state.active_coord_system == cid;
                        if ui
                            .selectable_label(sel, label)
                            .on_hover_text(desc)
                            .clicked()
                        {
                            tabs_state.active_coord_system = cid.to_string();
                            let off = tabs_state
                                .coord_offsets
                                .get(cid)
                                .copied()
                                .unwrap_or([0.0, 0.0]);
                            action = Some(RunMachineAction::SelectCoordSystem {
                                id: cid.to_string(),
                                offset_x_mm: off[0],
                                offset_y_mm: off[1],
                            });
                        }
                    }
                });

                let cur_id = tabs_state.active_coord_system.clone();
                let entry = tabs_state
                    .coord_offsets
                    .entry(cur_id.clone())
                    .or_insert([0.0, 0.0]);
                ui.horizontal(|ui| {
                    ui.label("Offset X:");
                    let ox_r = ui.add(egui::DragValue::new(&mut entry[0]).speed(0.5).suffix(" mm"));
                    ox_r.widget_info(|| {
                        WidgetInfo::labeled(Role::SpinButton, true, "Coordinate offset X (mm)")
                    });
                    ui.label("Offset Y:");
                    let oy_r = ui.add(egui::DragValue::new(&mut entry[1]).speed(0.5).suffix(" mm"));
                    oy_r.widget_info(|| {
                        WidgetInfo::labeled(Role::SpinButton, true, "Coordinate offset Y (mm)")
                    });
                    if ui.button("Apply Offset").clicked() {
                        action = Some(RunMachineAction::SelectCoordSystem {
                            id: cur_id,
                            offset_x_mm: entry[0],
                            offset_y_mm: entry[1],
                        });
                    }
                });
            });
        }

        // Tab 2 — Guided Setup & Edge Seek
        2 => {
            egui::ScrollArea::vertical()
                .id_salt("machine_tab2_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.heading("Guided Setup & Edge Seek");
                    ui.add_space(6.0);
                    let avail_w = ui.available_width();
                    let cols = if avail_w >= 640.0 { 3 } else { 2 };
                    let gap = 10.0_f32;
                    let card_w = ((avail_w - (cols - 1) as f32 * gap) / cols as f32)
                        .floor()
                        .max(150.0);
                    for row in WizardKind::ALL.chunks(cols) {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            for &kind in row {
                                let (supported, reason) = match kind {
                                    WizardKind::FollowerCal => (
                                        conn.supports_height_follower,
                                        "Requires Capacitive Height Follower (ZF)",
                                    ),
                                    WizardKind::EdgeSeek => (
                                        conn.supports_edge_seek,
                                        "Requires Capacitive Sheet Edge-Seek Probe",
                                    ),
                                    WizardKind::FocusHome => (
                                        conn.supports_autofocus,
                                        "Requires Motorized Autofocus (AF)",
                                    ),
                                    WizardKind::Commissioning
                                    | WizardKind::LaserTest
                                    | WizardKind::SettingsImport => (true, ""),
                                };
                                let btn_lbl = if supported {
                                    RichText::new(kind.title()).strong()
                                } else {
                                    RichText::new(format!("{}\n({reason})", kind.title())).weak()
                                };
                                let resp = ui
                                    .add_enabled(
                                        supported,
                                        egui::Button::new(btn_lbl).min_size(vec2(card_w, 56.0)),
                                    )
                                    .on_disabled_hover_text(reason);
                                let a11y_title = kind.title().to_string();
                                resp.widget_info(move || {
                                    WidgetInfo::labeled(Role::Button, supported, a11y_title.clone())
                                });
                                if resp.clicked() {
                                    action = Some(RunMachineAction::OpenWizard(kind));
                                }
                            }
                        });
                        ui.add_space(8.0);
                    }
                    if conn.supports_edge_seek {
                        ui.separator();
                        ui.strong("Capacitive Edge-Seek Modes");
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            for (idx, &(_, label)) in EDGE_SEEK_MODES.iter().enumerate() {
                                if ui
                                    .selectable_label(tabs_state.edge_seek_mode == idx, label)
                                    .clicked()
                                {
                                    tabs_state.edge_seek_mode = idx;
                                    action =
                                        Some(RunMachineAction::OpenWizard(WizardKind::EdgeSeek));
                                }
                            }
                        });
                    }
                });
        }

        // Tab 3 — Live Hardware Monitors (Controller / ZF / AF / EC / Safety I/O)
        3 => {
            ui.heading("Live Hardware Monitors");
            let is_fscut_driver = conn.driver_kind.eq_ignore_ascii_case("fscut");
            let mut visible_monitors: Vec<(MonitorTab, &'static str)> =
                vec![(MonitorTab::Controller, "Controller")];
            if conn.supports_height_follower {
                visible_monitors.push((MonitorTab::ZfFollower, "ZF (Follower)"));
            }
            if conn.supports_autofocus {
                visible_monitors.push((MonitorTab::AfAutofocus, "AF (Autofocus)"));
            }
            if is_fscut_driver {
                visible_monitors.push((MonitorTab::EcEthercat, "EC (EtherCAT)"));
            }
            visible_monitors.push((MonitorTab::SafetyIo, "Safety I/O"));

            if !visible_monitors
                .iter()
                .any(|(t, _)| *t == tabs_state.monitor_tab)
            {
                tabs_state.monitor_tab = MonitorTab::Controller;
            }

            ui.horizontal_wrapped(|ui| {
                for (tab, lbl) in &visible_monitors {
                    if ui
                        .selectable_label(tabs_state.monitor_tab == *tab, *lbl)
                        .clicked()
                    {
                        tabs_state.monitor_tab = *tab;
                    }
                }
            });
            ui.separator();

            let is_faulted = matches!(
                tabs_state.live_safety_state.as_ref(),
                Some(SafetyState::Fault(_))
            );
            let is_armed = tabs_state
                .live_safety_state
                .as_ref()
                .is_some_and(SafetyState::is_armed);
            let spd_mul = if tabs_state.units.speed.eq_ignore_ascii_case("mm/min") {
                60.0
            } else if tabs_state.units.speed.eq_ignore_ascii_case("in/min") {
                60.0 / 25.4
            } else {
                1.0
            };
            let spd_unit = match tabs_state.units.speed.as_str() {
                "mm/min" => "mm/min",
                "in/min" => "in/min",
                _ => "mm/s",
            };
            let offline_col = tokens.warning;
            let fault_col = tokens.danger;
            let ok_col = tokens.success;

            egui::ScrollArea::vertical()
                .id_salt("machine_tab3_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    // Single clean banner when controller is offline (zero repeated cell spam!)
                    if !connected {
                        egui::Frame::group(ui.style())
                            .fill(tokens.warning_fill)
                            .stroke(Stroke::new(1.0, offline_col))
                            .show(ui, |ui| {
                                ui.set_min_width((ui.available_width() - 4.0).max(200.0));
                                ui.label(
                                    RichText::new(
                                        "Controller offline — live telemetry unavailable",
                                    )
                                    .strong()
                                    .color(tokens.on_warning),
                                );
                            });
                        ui.add_space(6.0);
                    } else if is_faulted {
                        ui.label(RichText::new("FAULT / TRIPPED").strong().color(fault_col));
                        ui.add_space(4.0);
                    }

                    match tabs_state.monitor_tab {
                        MonitorTab::Controller => {
                            if is_fscut_driver {
                                egui::ScrollArea::horizontal()
                                    .id_salt("monitor_axes_hscroll")
                                    .show(ui, |ui| {
                                        egui::Grid::new("monitor_axes_grid")
                                            .num_columns(4)
                                            .striped(true)
                                            .spacing(vec2(16.0, 4.0))
                                            .show(ui, |ui| {
                                                ui.strong("Axis");
                                                ui.strong("Position (mm)");
                                                ui.strong("Velocity");
                                                ui.strong("Servo");
                                                ui.end_row();
                                                for (idx, &ax) in AXIS_NAMES.iter().enumerate() {
                                                    let pos = match idx {
                                                        0 => head_xyz[0],
                                                        1 | 2 => head_xyz[1],
                                                        4 => head_xyz[2],
                                                        _ => 0.0,
                                                    };
                                                    ui.label(ax);
                                                    if connected {
                                                        ui.label(
                                                            RichText::new(format!("{pos:.3}"))
                                                                .monospace(),
                                                        );
                                                        let v = if idx <= 2 {
                                                            tabs_state.live_speed_mm_s * spd_mul
                                                        } else {
                                                            0.0
                                                        };
                                                        ui.label(
                                                            RichText::new(format!(
                                                                "{v:.1} {spd_unit}"
                                                            ))
                                                            .monospace(),
                                                        );
                                                        ui.label(if is_faulted {
                                                            RichText::new("FAULT").color(fault_col)
                                                        } else if homed {
                                                            RichText::new("OP / Homed")
                                                                .color(ok_col)
                                                        } else {
                                                            RichText::new("Idle (not homed)")
                                                                .color(offline_col)
                                                        });
                                                    } else {
                                                        ui.label(
                                                            RichText::new("—").monospace().weak(),
                                                        );
                                                        ui.label(
                                                            RichText::new("—").monospace().weak(),
                                                        );
                                                        ui.label(RichText::new("—").weak());
                                                    }
                                                    ui.end_row();
                                                }
                                            });
                                    });
                                ui.add_space(8.0);
                                egui::ScrollArea::horizontal()
                                    .id_salt("monitor_ro_regs_hscroll")
                                    .show(ui, |ui| {
                                        egui::Grid::new("monitor_ro_regs_grid")
                                            .num_columns(3)
                                            .striped(true)
                                            .spacing(vec2(16.0, 4.0))
                                            .show(ui, |ui| {
                                                ui.strong("Register");
                                                ui.strong("Label");
                                                ui.strong("Value");
                                                ui.end_row();
                                                for i in 0..8.min(RO_KEYS.len()) {
                                                    ui.label(
                                                        RichText::new(RO_KEYS[i])
                                                            .monospace()
                                                            .small(),
                                                    );
                                                    ui.label(RO_EN[i]);
                                                    ui.label(
                                                        RichText::new(if connected {
                                                            "0"
                                                        } else {
                                                            "—"
                                                        })
                                                        .monospace(),
                                                    );
                                                    ui.end_row();
                                                }
                                            });
                                    });
                            } else {
                                let caps = tabs_state.profile_draft.default_capabilities();
                                egui::ScrollArea::horizontal()
                                    .id_salt("monitor_driver_axes_hscroll")
                                    .show(ui, |ui| {
                                        egui::Grid::new("monitor_driver_axes_grid")
                                            .num_columns(5)
                                            .striped(true)
                                            .spacing(vec2(16.0, 4.0))
                                            .show(ui, |ui| {
                                                ui.strong("Axis");
                                                ui.strong("Position (mm)");
                                                ui.strong("Travel Envelope");
                                                ui.strong("Velocity");
                                                ui.strong("State");
                                                ui.end_row();
                                                for ax in &caps.axes {
                                                    let pos = match ax.name.as_str() {
                                                        "X" => head_xyz[0],
                                                        "Y" => head_xyz[1],
                                                        "Z" => head_xyz[2],
                                                        _ => 0.0,
                                                    };
                                                    ui.label(RichText::new(&ax.name).strong());
                                                    if connected {
                                                        ui.label(
                                                            RichText::new(format!("{pos:.3}"))
                                                                .monospace(),
                                                        );
                                                    } else {
                                                        ui.label(
                                                            RichText::new("—").monospace().weak(),
                                                        );
                                                    }
                                                    let lim_txt = format!(
                                                        "{:.0}..{:.0} {}",
                                                        ax.min_limit.unwrap_or(0.0),
                                                        ax.max_limit.unwrap_or(0.0),
                                                        ax.unit
                                                    );
                                                    ui.label(
                                                        RichText::new(lim_txt).monospace().small(),
                                                    );
                                                    if connected {
                                                        let v = if ax.name == "X" || ax.name == "Y"
                                                        {
                                                            tabs_state.live_speed_mm_s * spd_mul
                                                        } else {
                                                            0.0
                                                        };
                                                        ui.label(
                                                            RichText::new(format!(
                                                                "{v:.1} {spd_unit}"
                                                            ))
                                                            .monospace(),
                                                        );
                                                        ui.label(if is_faulted {
                                                            RichText::new("ALARM / FAULT")
                                                                .color(fault_col)
                                                        } else if !conn.supports_homing || homed {
                                                            RichText::new("Ready").color(ok_col)
                                                        } else {
                                                            RichText::new("Un-homed")
                                                                .color(offline_col)
                                                        });
                                                    } else {
                                                        ui.label(
                                                            RichText::new("—").monospace().weak(),
                                                        );
                                                        ui.label(RichText::new("—").weak());
                                                    }
                                                    ui.end_row();
                                                }
                                            });
                                    });
                                ui.add_space(8.0);
                                let dspecs = driver_parameter_specs(&tabs_state.profile_draft);
                                let s32_txt = dspecs
                                    .iter()
                                    .find(|s| s.key == "$32")
                                    .map(|s| {
                                        if read_profile_driver_param(&tabs_state.profile_draft, s)
                                            != "0"
                                        {
                                            "Enabled ($32=1)".to_string()
                                        } else {
                                            "Disabled ($32=0)".to_string()
                                        }
                                    })
                                    .unwrap_or_else(|| "N/A".to_string());
                                let s30_txt = dspecs
                                    .iter()
                                    .find(|s| s.key == "$30")
                                    .map(|s| read_profile_driver_param(&tabs_state.profile_draft, s))
                                    .unwrap_or_else(|| "—".to_string());
                                let buf_txt = match &conn.buffer_bound {
                                    BufferBoundModel::PlannerLookaheadCap {
                                        default_ms,
                                        rx_bytes,
                                    } => format!("{default_ms} ms lookahead · {rx_bytes} B RX"),
                                    BufferBoundModel::BoundedFifoMs { default_ms, .. } => {
                                        format!("{default_ms} ms FIFO")
                                    }
                                    BufferBoundModel::AutonomousSpool { .. } => {
                                        "Autonomous controller spool".to_string()
                                    }
                                    BufferBoundModel::ScanListChunk {
                                        max_vectors_per_chunk,
                                        max_chunk_ms,
                                    } => format!(
                                        "{max_vectors_per_chunk} vectors · {max_chunk_ms} ms"
                                    ),
                                };
                                egui::Grid::new("monitor_driver_status_grid")
                                    .num_columns(2)
                                    .striped(true)
                                    .spacing(vec2(18.0, 4.0))
                                    .show(ui, |ui| {
                                        ui.strong("Driver");
                                        ui.label(
                                            RichText::new(format!(
                                                "{} ({})",
                                                tabs_state.profile_draft.driver_badge(),
                                                conn.driver_kind
                                            ))
                                            .monospace(),
                                        );
                                        ui.end_row();
                                        ui.strong("Execution Mode");
                                        ui.label(
                                            RichText::new(format!("{:?}", conn.paradigm))
                                                .monospace()
                                                .small(),
                                        );
                                        ui.end_row();
                                        if conn.driver_kind.eq_ignore_ascii_case("grblhal") {
                                            ui.strong("Laser Mode ($32)");
                                            ui.label(RichText::new(s32_txt).monospace());
                                            ui.end_row();
                                            ui.strong("Max S ($30)");
                                            ui.label(RichText::new(s30_txt).monospace());
                                            ui.end_row();
                                        } else {
                                            ui.strong("Laser Source");
                                            ui.label(format!(
                                                "{} · {:.0} W",
                                                tabs_state.profile_draft.laser_source().label(),
                                                tabs_state.profile_draft.rated_power_w()
                                            ));
                                            ui.end_row();
                                        }
                                        ui.strong("Planner / RX Buffer");
                                        ui.label(RichText::new(buf_txt).monospace());
                                        ui.end_row();
                                    });
                            }
                        }
                        MonitorTab::ZfFollower => {
                            if !conn.supports_height_follower {
                                ui.label(
                                    RichText::new(
                                        "Capacitive height follower not supported by active driver.",
                                    )
                                    .weak(),
                                );
                            }
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(if connected {
                                        "Capacitance: — (no sample)"
                                    } else {
                                        "Capacitance: —"
                                    })
                                    .monospace(),
                                );
                                ui.label(
                                    RichText::new(if connected {
                                        format!("Z height: {:.3} mm", head_xyz[2])
                                    } else {
                                        "Z height: —".to_string()
                                    })
                                    .monospace(),
                                );
                                ui.label(RichText::new("Follow error: —").monospace());
                            });
                            curve_plot.show(ui);
                        }
                        MonitorTab::AfAutofocus => {
                            if !conn.supports_autofocus {
                                ui.label(
                                    RichText::new(
                                        "Autofocus head not supported by active driver.",
                                    )
                                    .weak(),
                                );
                            }
                            egui::Grid::new("af_monitor_grid")
                                .num_columns(2)
                                .striped(true)
                                .spacing(vec2(18.0, 4.0))
                                .show(ui, |ui| {
                                    ui.strong("Focal position");
                                    ui.label(RichText::new("—").monospace());
                                    ui.end_row();
                                    ui.strong("Collimating lens temp");
                                    ui.label(RichText::new("—").monospace());
                                    ui.end_row();
                                    ui.strong("Focusing lens temp");
                                    ui.label(RichText::new("—").monospace());
                                    ui.end_row();
                                    ui.strong("Status");
                                    ui.label(if !connected {
                                        RichText::new("—").weak()
                                    } else if is_faulted {
                                        RichText::new("FAULT / TRIPPED").color(fault_col)
                                    } else {
                                        RichText::new("Connected (unpolled)").color(offline_col)
                                    });
                                    ui.end_row();
                                });
                        }
                        MonitorTab::EcEthercat => {
                            egui::Grid::new("ec_monitor_grid")
                                .num_columns(2)
                                .striped(true)
                                .spacing(vec2(18.0, 4.0))
                                .show(ui, |ui| {
                                    ui.strong("EtherCAT bus state");
                                    ui.label(if !connected {
                                        RichText::new("—").weak()
                                    } else if is_faulted {
                                        RichText::new("FAULT / TRIPPED").color(fault_col)
                                    } else {
                                        RichText::new("Connected (no live EtherCAT telemetry)")
                                            .color(offline_col)
                                    });
                                    ui.end_row();
                                    ui.strong("Laser actual power");
                                    ui.label(
                                        RichText::new(if !connected {
                                            "—"
                                        } else if tabs_state.live_laser_firing {
                                            "EMITTING"
                                        } else {
                                            "0 W"
                                        })
                                        .monospace(),
                                    );
                                    ui.end_row();
                                    ui.strong("Water chiller temp");
                                    ui.label(RichText::new("—").monospace());
                                    ui.end_row();
                                    ui.strong("Shutter / Emission");
                                    ui.label(if !connected {
                                        RichText::new("—").weak()
                                    } else if is_faulted {
                                        RichText::new("Inhibited (fault)").color(fault_col)
                                    } else if tabs_state.live_laser_firing {
                                        RichText::new("EMITTING (active)").color(fault_col)
                                    } else if is_armed {
                                        RichText::new("Armed (beam off)").color(offline_col)
                                    } else {
                                        RichText::new("Closed / Locked safe").color(ok_col)
                                    });
                                    ui.end_row();
                                });
                        }
                        MonitorTab::SafetyIo => {
                            if is_fscut_driver {
                                egui::Grid::new("safety_io_monitor_grid")
                                    .num_columns(2)
                                    .striped(true)
                                    .spacing(vec2(18.0, 4.0))
                                    .show(ui, |ui| {
                                        let rows: [(&str, &str, Color32); 5] = if !connected {
                                            [
                                                ("E-Stop loop", "—", tokens.muted),
                                                ("Door Interlock", "—", tokens.muted),
                                                ("Chiller OK", "—", tokens.muted),
                                                ("Gas Pressure OK", "—", tokens.muted),
                                                ("Laser Ready", "—", tokens.muted),
                                            ]
                                        } else if is_faulted {
                                            [
                                                ("E-Stop loop", "FAULT / TRIPPED", fault_col),
                                                ("Door Interlock", "FAULT / TRIPPED", fault_col),
                                                ("Chiller OK", "Check interlock", fault_col),
                                                ("Gas Pressure OK", "Check supply", fault_col),
                                                ("Laser Ready", "Inhibited (fault)", fault_col),
                                            ]
                                        } else {
                                            let ready_txt = if tabs_state.live_laser_firing {
                                                "EMITTING"
                                            } else if is_armed {
                                                "Armed (beam off)"
                                            } else {
                                                "Ready (disarmed)"
                                            };
                                            let ready_col = if tabs_state.live_laser_firing {
                                                fault_col
                                            } else if is_armed {
                                                offline_col
                                            } else {
                                                ok_col
                                            };
                                            [
                                                ("E-Stop loop", "OK (closed)", ok_col),
                                                ("Door Interlock", "OK (closed)", ok_col),
                                                ("Chiller OK", "Nominal", ok_col),
                                                ("Gas Pressure OK", "Nominal", ok_col),
                                                ("Laser Ready", ready_txt, ready_col),
                                            ]
                                        };
                                        for (name, status, col) in rows {
                                            ui.strong(name);
                                            ui.label(RichText::new(status).color(col));
                                            ui.end_row();
                                        }
                                    });
                            } else {
                                ui.strong("Hardware Interlock Bindings");
                                egui::Grid::new("driver_interlocks_grid")
                                    .num_columns(4)
                                    .striped(true)
                                    .spacing(vec2(16.0, 4.0))
                                    .show(ui, |ui| {
                                        ui.strong("Interlock");
                                        ui.strong("Source");
                                        ui.strong("Policy");
                                        ui.strong("Status");
                                        ui.end_row();
                                        if tabs_state.profile_draft.interlock_bindings.is_empty() {
                                            ui.label("estop");
                                            ui.label(RichText::new("host:halt").monospace());
                                            ui.label("Latching");
                                            ui.label(if !connected {
                                                RichText::new("—").weak()
                                            } else if is_faulted {
                                                RichText::new("TRIPPED").color(fault_col)
                                            } else {
                                                RichText::new("OK").color(ok_col)
                                            });
                                            ui.end_row();
                                        } else {
                                            for b in &tabs_state.profile_draft.interlock_bindings {
                                                ui.label(RichText::new(&b.name).strong());
                                                ui.label(
                                                    RichText::new(&b.source).monospace().small(),
                                                );
                                                let pol = format!(
                                                    "{} · {}",
                                                    if b.active_low {
                                                        "Active-Low"
                                                    } else {
                                                        "Active-High"
                                                    },
                                                    if b.latching {
                                                        "Latching"
                                                    } else {
                                                        "Non-latching"
                                                    }
                                                );
                                                ui.label(RichText::new(pol).small());
                                                ui.label(if !connected {
                                                    RichText::new("—").weak()
                                                } else if is_faulted {
                                                    RichText::new("FAULT / TRIPPED")
                                                        .color(fault_col)
                                                } else {
                                                    RichText::new("OK (closed)").color(ok_col)
                                                });
                                                ui.end_row();
                                            }
                                        }
                                    });
                                ui.add_space(8.0);
                                ui.strong("Mapped Controller I/O Channels");
                                let caps = tabs_state.profile_draft.default_capabilities();
                                egui::Grid::new("driver_io_points_grid")
                                    .num_columns(4)
                                    .striped(true)
                                    .spacing(vec2(16.0, 4.0))
                                    .show(ui, |ui| {
                                        ui.strong("Signal");
                                        ui.strong("Channel");
                                        ui.strong("Safety Class");
                                        ui.strong("State");
                                        ui.end_row();
                                        for io in &caps.io_points {
                                            ui.label(&io.label);
                                            ui.label(
                                                RichText::new(format!(
                                                    "{} (#{})",
                                                    io.logical_name, io.hardware_id
                                                ))
                                                .monospace()
                                                .small(),
                                            );
                                            ui.label(if io.guarded_emission {
                                                RichText::new("Guarded Emission")
                                                    .small()
                                                    .color(offline_col)
                                            } else {
                                                RichText::new("Auxiliary Output").small().weak()
                                            });
                                            ui.label(if !connected {
                                                RichText::new("—").weak()
                                            } else if io.guarded_emission
                                                && tabs_state.live_laser_firing
                                            {
                                                RichText::new("EMITTING").color(fault_col)
                                            } else if io.guarded_emission && is_armed {
                                                RichText::new("Armed (gated off)")
                                                    .color(offline_col)
                                            } else {
                                                RichText::new("Safe / Off").color(ok_col)
                                            });
                                            ui.end_row();
                                        }
                                    });
                            }
                        }
                    }
                });
        }

        // Tab 4 — Adaptive Parameter Editor (1,129 FSCUT vs Driver-Specific Catalog)
        4 => {
            if conn.driver_kind.eq_ignore_ascii_case("fscut") {
                if let Some(act) = tabs_state.params.show(ui, mode) {
                    action = Some(act);
                }
                if tabs_state.params.take_pending_read_from_controller() {
                    tabs_state.pending_extra_action =
                        Some(RunMachineExtraAction::ReadParamsFromController);
                }
            } else if let Some(act) =
                tabs_state
                    .driver_params_ui
                    .show(ui, &mut tabs_state.profile_draft, mode)
            {
                action = Some(act);
            }
        }

        // Tab 5 — Alarm History & Guarded Firmware Upgrade
        _ => {
            egui::ScrollArea::vertical()
                .id_salt("machine_tab5_scroll")
                .show(ui, |ui| {
                    ui.heading("Alarm History & Device Updates");
                    ui.horizontal_wrapped(|ui| {
                        if ui.button("Reset Fault").clicked() {
                            action = Some(RunMachineAction::ResetFault);
                        }
                        if ui.button("Clear Alarms").clicked() {
                            action = Some(RunMachineAction::ClearAlarms);
                        }
                    });
                    ui.separator();

                    // Merge live active alarms + persisted AlarmHistory / Ledger alarms.jsonl rows
                    let mut rows: Vec<(u32, String, &'static str, String, String)> = Vec::new();
                    for a in active_alarms {
                        rows.push((
                            a.code,
                            a.text.clone(),
                            alarm_remedy(a.code, &a.kind, &a.text),
                            format_utc_timestamp(a.timestamp_s),
                            "Active".to_string(),
                        ));
                    }
                    for h in alarm_history.newest_first() {
                        push_history_row_dedup(&mut rows, h);
                    }

                    if rows.is_empty() {
                        egui::Frame::group(ui.style()).show(ui, |ui| {
                            ui.set_min_width((ui.available_width() - 4.0).max(200.0));
                            ui.vertical_centered(|ui| {
                                ui.add_space(10.0);
                                ui.label(
                                    RichText::new("No active or historical controller alarms.")
                                        .weak()
                                        .italics(),
                                );
                                ui.add_space(10.0);
                            });
                        });
                    } else {
                        egui::ScrollArea::horizontal()
                            .id_salt("alarm_history_hscroll")
                            .show(ui, |ui| {
                                egui::Grid::new("alarm_history_grid")
                                    .num_columns(5)
                                    .striped(true)
                                    .spacing(vec2(12.0, 4.0))
                                    .show(ui, |ui| {
                                        ui.strong("Code");
                                        ui.strong("Message");
                                        ui.strong("Remedy");
                                        ui.strong("Timestamp");
                                        ui.strong("Duration");
                                        ui.end_row();
                                        for (code, msg, remedy, ts, dur) in &rows {
                                            ui.label(RichText::new(format!("{code}")).monospace());
                                            ui.label(msg);
                                            ui.label(RichText::new(*remedy).small());
                                            ui.label(RichText::new(ts).monospace().small());
                                            ui.label(RichText::new(dur).monospace().small());
                                            ui.end_row();
                                        }
                                    });
                            });
                    }

                    ui.separator();
                    ui.heading("Controller & Target Update");
                    if !conn.supports_firmware_upgrade {
                        ui.label(
                            RichText::new(format!(
                                "Firmware upgrade not supported by active driver ({})",
                                conn.driver_kind
                            ))
                            .color(tokens.warning),
                        );
                        let btn = ui
                            .add_enabled(false, egui::Button::new("Upgrade firmware"))
                            .on_disabled_hover_text(
                                "Firmware upgrade is not supported by the active controller driver",
                            );
                        btn.widget_info(|| {
                            WidgetInfo::labeled(
                                Role::Button,
                                false,
                                "Upgrade firmware (unsupported by active driver)",
                            )
                        });
                    } else {
                        ui.label("Type UPGRADE below to unlock the update button:");
                        ui.horizontal_wrapped(|ui| {
                            let confirm_edit = ui.add(
                                egui::TextEdit::singleline(&mut tabs_state.fw_confirm_text)
                                    .hint_text("Type UPGRADE to confirm")
                                    .desired_width(180.0),
                            );
                            confirm_edit.widget_info(|| {
                                WidgetInfo::labeled(
                                    Role::TextInput,
                                    true,
                                    "Upgrade confirmation (type UPGRADE)",
                                )
                            });
                            let unlocked = tabs_state.fw_confirm_text.trim() == "UPGRADE";
                            let fw_btn = ui
                                .add_enabled(unlocked, egui::Button::new("Start Firmware Upgrade"))
                                .on_disabled_hover_text("Type UPGRADE above to unlock");
                            fw_btn.widget_info(|| {
                                WidgetInfo::labeled(
                                    Role::Button,
                                    unlocked,
                                    "Start Firmware Upgrade",
                                )
                            });
                            if fw_btn.clicked() {
                                tabs_state.fw_status_msg =
                                    "Firmware upgrade requested (verification required)."
                                        .to_string();
                                action = Some(RunMachineAction::StartFirmwareUpgrade);
                            }
                        });
                        if !tabs_state.fw_status_msg.is_empty() {
                            ui.label(RichText::new(&tabs_state.fw_status_msg).small().weak());
                        }
                    }
                });
        }
    }

    action
}

fn push_history_row_dedup(
    rows: &mut Vec<(u32, String, &'static str, String, String)>,
    h: &AlarmHistoryEntry,
) {
    let ts = format_utc_timestamp(h.raised_at_s);
    if rows
        .iter()
        .any(|(code, msg, _, rts, _)| *code == h.code && *msg == h.message && *rts == ts)
    {
        return;
    }
    rows.push((
        h.code,
        h.message.clone(),
        alarm_remedy(h.code, &h.kind, &h.message),
        ts,
        format_duration_s(h.duration_s()),
    ));
}
