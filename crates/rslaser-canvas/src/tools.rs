//! Interactive CAD drawing tools, edit pick tools, craft pick tools, and manual sort numbering.
//!
//! Faithful pure-Rust port of `rebuild/rslaser/cad/tools.py`, `primitives.py`,
//! `ui/ext_draw.py::CanvasToolDriver`, and `ui/ext_craft.py` pick tool catalog.

use crate::scene::{CanvasContour, CanvasSegment, dist2d};
use crate::spatial::{DEFAULT_SNAP_TOL_PX, PickHit, SnapHit, SnapKind, SpatialIndex};
use serde::{Deserialize, Serialize};
use std::f64::consts::TAU;

pub const MIN_RADIUS_MM: f64 = 0.02;
pub const MIN_CLICK_PX: f64 = 2.0;
pub const EDIT_PICK_PX: f64 = 6.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ToolMods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolButton {
    Left,
    Right,
    Middle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolKey {
    Escape,
    Return,
    Backspace,
    Delete,
    Char(char),
}

/// All 13 CAD drawing tool kinds matching `rslaser/cad/tools.py::TOOLS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DrawToolKind {
    Point,
    Line,
    Polyline,
    Rect,
    RoundRect,
    Circle,
    Circle3Pt,
    Arc3Pt,
    ScanArc,
    Ellipse,
    Polygon,
    Star,
    SplineCurve,
}

impl DrawToolKind {
    pub const ALL: [DrawToolKind; 13] = [
        Self::Point,
        Self::Line,
        Self::Polyline,
        Self::Rect,
        Self::RoundRect,
        Self::Circle,
        Self::Circle3Pt,
        Self::Arc3Pt,
        Self::ScanArc,
        Self::Ellipse,
        Self::Polygon,
        Self::Star,
        Self::SplineCurve,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Point => "draw.point",
            Self::Line => "draw.line",
            Self::Polyline => "draw.pline",
            Self::Rect => "draw.rect",
            Self::RoundRect => "draw.round_rect",
            Self::Circle => "draw.circle",
            Self::Circle3Pt => "draw.circle3",
            Self::Arc3Pt => "draw.arc3",
            Self::ScanArc => "draw.scan_arc",
            Self::Ellipse => "draw.ellipse",
            Self::Polygon => "draw.polygon",
            Self::Star => "draw.star",
            Self::SplineCurve => "draw.curve",
        }
    }
}

/// Geometry editing pick tools (`draw.trim`, `draw.extend`, `geom.split`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EditPickKind {
    Trim,
    Extend,
    Split,
}

/// The 7 craft pick tools from `rebuild/rslaser/ui/ext_craft.py`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CraftPickKind {
    StartPoint,
    LeadManual,
    Bridge,
    MicroJointManual,
    CoolPoint,
    Segment,
    HomeRef,
}

impl CraftPickKind {
    pub const ALL: [CraftPickKind; 7] = [
        Self::StartPoint,
        Self::LeadManual,
        Self::Bridge,
        Self::MicroJointManual,
        Self::CoolPoint,
        Self::Segment,
        Self::HomeRef,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::StartPoint => "start_point",
            Self::LeadManual => "lead_manual",
            Self::Bridge => "bridge",
            Self::MicroJointManual => "mj_manual",
            Self::CoolPoint => "cool_point",
            Self::Segment => "segment",
            Self::HomeRef => "home_ref",
        }
    }

    pub const fn wants_hover(self) -> bool {
        !matches!(self, Self::HomeRef)
    }
}

/// Measurement result from `MeasureTool`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Measurement {
    pub p0: [f64; 2],
    pub p1: [f64; 2],
    pub dx: f64,
    pub dy: f64,
    pub length: f64,
}

impl Measurement {
    /// Angle of vector `p0 -> p1` in degrees (`[-180, 180]`).
    pub fn angle_deg(&self) -> f64 {
        (self.p1[1] - self.p0[1])
            .atan2(self.p1[0] - self.p0[0])
            .to_degrees()
    }
}

/// Output produced when a tool finishes.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolOutput {
    Contours(Vec<CanvasContour>),
    Measure(Measurement),
    EditPick {
        kind: EditPickKind,
        point: [f64; 2],
        hit: Option<PickHit>,
    },
    CraftPick {
        kind: CraftPickKind,
        point: [f64; 2],
        hit: Option<PickHit>,
    },
    ManualSortAssign {
        order: Vec<(usize, usize)>,
    },
}

/// Sequential manual cutting-order numbering state.
#[derive(Debug, Clone, Default)]
pub struct ManualSortState {
    pub sequence: Vec<(usize, usize)>,
}

impl ManualSortState {
    pub fn pick(&mut self, part_index: usize, contour_index: usize) -> usize {
        if let Some(pos) = self
            .sequence
            .iter()
            .position(|&item| item == (part_index, contour_index))
        {
            return pos + 1;
        }
        self.sequence.push((part_index, contour_index));
        self.sequence.len()
    }

    pub fn undo(&mut self) -> Option<(usize, usize)> {
        self.sequence.pop()
    }

    pub fn clear(&mut self) {
        self.sequence.clear();
    }

    pub fn number_of(&self, part_index: usize, contour_index: usize) -> Option<usize> {
        self.sequence
            .iter()
            .position(|&item| item == (part_index, contour_index))
            .map(|i| i + 1)
    }
}

/// Unified state machine for all canvas interactive tools.
#[derive(Debug, Clone)]
pub enum CanvasTool {
    Draw {
        kind: DrawToolKind,
        tol_mm: f64,
        points: Vec<[f64; 2]>,
        bulges: Vec<f64>,
        arc_mode: bool,
        closed: bool,
        sides: usize,
        cursor: Option<[f64; 2]>,
        done: bool,
        result: Vec<CanvasContour>,
    },
    Place {
        name: String,
        template: Vec<CanvasContour>,
        cursor: Option<[f64; 2]>,
        done: bool,
        result: Vec<CanvasContour>,
    },
    Measure {
        p0: Option<[f64; 2]>,
        cursor: Option<[f64; 2]>,
        done: bool,
        measurement: Option<Measurement>,
    },
    EditPick {
        kind: EditPickKind,
        picks: Vec<([f64; 2], Option<PickHit>)>,
    },
    CraftPick {
        kind: CraftPickKind,
        picks: Vec<([f64; 2], Option<PickHit>)>,
    },
    ManualSort {
        state: ManualSortState,
    },
}

impl CanvasTool {
    pub fn draw(kind: DrawToolKind) -> Self {
        Self::Draw {
            kind,
            tol_mm: 0.01,
            points: Vec::new(),
            bulges: Vec::new(),
            arc_mode: false,
            closed: false,
            sides: 6,
            cursor: None,
            done: false,
            result: Vec::new(),
        }
    }

    pub fn place(name: impl Into<String>, template: Vec<CanvasContour>) -> Self {
        Self::Place {
            name: name.into(),
            template,
            cursor: None,
            done: false,
            result: Vec::new(),
        }
    }

    pub fn measure() -> Self {
        Self::Measure {
            p0: None,
            cursor: None,
            done: false,
            measurement: None,
        }
    }

    pub fn edit_pick(kind: EditPickKind) -> Self {
        Self::EditPick {
            kind,
            picks: Vec::new(),
        }
    }

    pub fn craft_pick(kind: CraftPickKind) -> Self {
        Self::CraftPick {
            kind,
            picks: Vec::new(),
        }
    }

    pub fn manual_sort() -> Self {
        Self::ManualSort {
            state: ManualSortState::default(),
        }
    }

    pub fn is_done(&self) -> bool {
        match self {
            Self::Draw { done, .. } | Self::Place { done, .. } | Self::Measure { done, .. } => {
                *done
            }
            Self::EditPick { .. } | Self::CraftPick { .. } | Self::ManualSort { .. } => false,
        }
    }

    /// True for tools that accept a second point via press-drag-release.
    pub fn supports_drag_release(&self) -> bool {
        matches!(self, Self::Draw { .. } | Self::Measure { .. })
    }

    /// True for contour-picking tools that benefit from live contour hover highlighting.
    pub fn wants_hover_pick(&self) -> bool {
        match self {
            Self::EditPick { .. } | Self::ManualSort { .. } => true,
            Self::CraftPick { kind, .. } => kind.wants_hover(),
            _ => false,
        }
    }

    /// True for tools that should snap cursor positions to object/grid snap points.
    /// Contour-picking tools (`EditPick`, `CraftPick`, `ManualSort`) receive exact unsnapped
    /// world coordinates matching the picked segment hit.
    pub fn wants_snap(&self) -> bool {
        !matches!(
            self,
            Self::EditPick { .. } | Self::CraftPick { .. } | Self::ManualSort { .. }
        )
    }

    /// Live or finished measurement for `MeasureTool` readout overlays.
    pub fn active_measure_preview(&self) -> Option<Measurement> {
        match self {
            Self::Measure {
                p0,
                cursor,
                measurement,
                ..
            } => measurement.or_else(|| match (*p0, *cursor) {
                (Some(a), Some(b)) => Some(Measurement {
                    p0: a,
                    p1: b,
                    dx: (b[0] - a[0]).abs(),
                    dy: (b[1] - a[1]).abs(),
                    length: dist2d(a, b),
                }),
                _ => None,
            }),
            _ => None,
        }
    }

    pub fn set_tol_mm(&mut self, tol_mm: f64) {
        if let Self::Draw { tol_mm: t, .. } = self {
            *t = tol_mm.max(1e-6);
        }
    }

    pub fn extra_snap_points(&self) -> Vec<([f64; 2], SnapKind)> {
        if let Self::Draw {
            kind: DrawToolKind::Polyline,
            points,
            ..
        } = self
        {
            if points.len() >= 2 {
                return vec![(points[0], SnapKind::End)];
            }
        }
        Vec::new()
    }

    pub fn hover(&mut self, pt: [f64; 2]) {
        match self {
            Self::Draw { cursor, .. }
            | Self::Place { cursor, .. }
            | Self::Measure { cursor, .. } => {
                *cursor = Some(pt);
            }
            Self::EditPick { .. } | Self::CraftPick { .. } | Self::ManualSort { .. } => {}
        }
    }

    pub fn click(&mut self, pt: [f64; 2], hit: Option<PickHit>) -> Option<ToolOutput> {
        match self {
            Self::Draw {
                kind,
                tol_mm,
                points,
                bulges,
                arc_mode,
                closed,
                sides,
                cursor,
                done,
                result,
            } => {
                if *done {
                    return None;
                }
                if let Some(&prev) = points.last() {
                    if *kind == DrawToolKind::Rect {
                        if (pt[0] - prev[0]).abs() < *tol_mm || (pt[1] - prev[1]).abs() < *tol_mm {
                            return None;
                        }
                    } else if (pt[0] - prev[0]).abs() < *tol_mm && (pt[1] - prev[1]).abs() < *tol_mm
                    {
                        return None;
                    }
                }
                if *kind == DrawToolKind::Polyline {
                    if !points.is_empty() {
                        bulges.push(polyline_bulge_to(points, bulges, *arc_mode, pt));
                    }
                    points.push(pt);
                    *cursor = Some(pt);
                    return None;
                }
                if *kind == DrawToolKind::SplineCurve {
                    points.push(pt);
                    *cursor = Some(pt);
                    return None;
                }
                points.push(pt);
                *cursor = Some(pt);
                let needed = draw_required_clicks(*kind);
                if points.len() >= needed {
                    if let Some(cs) = build_draw_contours(*kind, points, bulges, *closed, *sides) {
                        *result = cs.clone();
                        *done = true;
                        return Some(ToolOutput::Contours(cs));
                    } else {
                        points.pop();
                    }
                }
                None
            }
            Self::Place {
                template,
                cursor,
                done,
                result,
                ..
            } => {
                if *done {
                    return None;
                }
                *cursor = Some(pt);
                let moved = translate_contours(template, pt);
                *result = moved.clone();
                *done = true;
                Some(ToolOutput::Contours(moved))
            }
            Self::Measure {
                p0,
                cursor,
                done,
                measurement,
            } => {
                if *done {
                    return None;
                }
                *cursor = Some(pt);
                if let Some(start) = *p0 {
                    let dx = (pt[0] - start[0]).abs();
                    let dy = (pt[1] - start[1]).abs();
                    let m = Measurement {
                        p0: start,
                        p1: pt,
                        dx,
                        dy,
                        length: dist2d(start, pt),
                    };
                    *measurement = Some(m);
                    *done = true;
                    Some(ToolOutput::Measure(m))
                } else {
                    *p0 = Some(pt);
                    None
                }
            }
            Self::EditPick { kind, picks } => {
                picks.push((pt, hit));
                Some(ToolOutput::EditPick {
                    kind: *kind,
                    point: pt,
                    hit,
                })
            }
            Self::CraftPick { kind, picks } => {
                picks.push((pt, hit));
                Some(ToolOutput::CraftPick {
                    kind: *kind,
                    point: pt,
                    hit,
                })
            }
            Self::ManualSort { state } => {
                if let Some(h) = hit {
                    state.pick(h.part_index, h.contour_index);
                    Some(ToolOutput::ManualSortAssign {
                        order: state.sequence.clone(),
                    })
                } else {
                    None
                }
            }
        }
    }

    pub fn key(&mut self, k: ToolKey) -> (bool, Option<ToolOutput>) {
        match self {
            Self::Draw {
                kind,
                points,
                bulges,
                arc_mode,
                closed,
                sides,
                done,
                result,
                ..
            } => match k {
                ToolKey::Return => {
                    if matches!(kind, DrawToolKind::Polyline | DrawToolKind::SplineCurve)
                        && points.len() >= 2
                        && !*done
                    {
                        if *kind == DrawToolKind::Polyline
                            && !*closed
                            && points.len() >= 3
                            && dist2d(points[0], *points.last().unwrap()) < 1e-9
                        {
                            points.pop();
                            *closed = true;
                        }
                        if let Some(cs) =
                            build_draw_contours(*kind, points, bulges, *closed, *sides)
                        {
                            *result = cs.clone();
                            *done = true;
                            return (true, Some(ToolOutput::Contours(cs)));
                        }
                    }
                    (false, None)
                }
                ToolKey::Backspace | ToolKey::Delete => {
                    if !*done && !points.is_empty() {
                        points.pop();
                        if !bulges.is_empty() {
                            bulges.pop();
                        }
                        return (true, None);
                    }
                    (false, None)
                }
                ToolKey::Char(ch) => match ch.to_ascii_lowercase() {
                    'a' if *kind == DrawToolKind::Polyline => {
                        *arc_mode = true;
                        (true, None)
                    }
                    'l' if *kind == DrawToolKind::Polyline => {
                        *arc_mode = false;
                        (true, None)
                    }
                    'c' if *kind == DrawToolKind::Polyline => {
                        let has_bulge = bulges.iter().any(|&b| b.abs() > 1e-12);
                        if points.len() >= 3 || (points.len() >= 2 && has_bulge) {
                            *closed = true;
                            bulges.push(0.0);
                            if let Some(cs) =
                                build_draw_contours(*kind, points, bulges, true, *sides)
                            {
                                *result = cs.clone();
                                *done = true;
                                return (true, Some(ToolOutput::Contours(cs)));
                            }
                        }
                        (false, None)
                    }
                    'c' if *kind == DrawToolKind::SplineCurve => {
                        if points.len() >= 3 {
                            *closed = true;
                            if let Some(cs) =
                                build_draw_contours(*kind, points, bulges, true, *sides)
                            {
                                *result = cs.clone();
                                *done = true;
                                return (true, Some(ToolOutput::Contours(cs)));
                            }
                        }
                        (false, None)
                    }
                    '+' | '=' if matches!(kind, DrawToolKind::Polygon | DrawToolKind::Star) => {
                        *sides = (*sides + 1).min(64);
                        (true, None)
                    }
                    '-' if matches!(kind, DrawToolKind::Polygon | DrawToolKind::Star) => {
                        *sides = (*sides).saturating_sub(1).max(3);
                        (true, None)
                    }
                    _ => (false, None),
                },
                _ => (false, None),
            },
            Self::ManualSort { state } => match k {
                ToolKey::Backspace | ToolKey::Delete => {
                    let changed = state.undo().is_some();
                    (
                        changed,
                        if changed {
                            Some(ToolOutput::ManualSortAssign {
                                order: state.sequence.clone(),
                            })
                        } else {
                            None
                        },
                    )
                }
                ToolKey::Return => (
                    true,
                    if state.sequence.is_empty() {
                        None
                    } else {
                        Some(ToolOutput::ManualSortAssign {
                            order: state.sequence.clone(),
                        })
                    },
                ),
                _ => (false, None),
            },
            _ => (false, None),
        }
    }

    pub fn preview_polylines(&self) -> Vec<Vec<[f64; 2]>> {
        match self {
            Self::Draw {
                kind,
                points,
                bulges,
                arc_mode,
                sides,
                cursor,
                done,
                ..
            } => {
                if *done {
                    return Vec::new();
                }
                if *kind == DrawToolKind::Point {
                    return cursor.map(|c| vec![vec![c, c]]).unwrap_or_default();
                }
                let Some(cur) = *cursor else {
                    return Vec::new();
                };
                if points.is_empty() {
                    return Vec::new();
                }
                let mut pts = points.clone();
                let mut bgs = bulges.clone();
                if *kind == DrawToolKind::Polyline {
                    if dist2d(cur, *pts.last().unwrap()) > 1e-12 {
                        bgs.push(polyline_bulge_to(&pts, &bgs, *arc_mode, cur));
                        pts.push(cur);
                    }
                    if pts.len() < 2 {
                        return Vec::new();
                    }
                    return contours_to_polylines(&[make_polyline(&pts, &bgs, false)]);
                }
                pts.push(cur);
                if let Some(cs) = build_draw_contours(*kind, &pts, &bgs, false, *sides) {
                    contours_to_polylines(&cs)
                } else {
                    vec![pts]
                }
            }
            Self::Place {
                template,
                cursor,
                done,
                ..
            } => {
                if *done {
                    return Vec::new();
                }
                cursor
                    .map(|c| contours_to_polylines(&translate_contours(template, c)))
                    .unwrap_or_default()
            }
            Self::Measure {
                p0, cursor, done, ..
            } => {
                if *done {
                    return Vec::new();
                }
                match (*p0, *cursor) {
                    (Some(a), Some(b)) => vec![vec![a, b]],
                    _ => Vec::new(),
                }
            }
            Self::EditPick { .. } | Self::CraftPick { .. } | Self::ManualSort { .. } => Vec::new(),
        }
    }
}

/// Bridges `CanvasTool` with `SpatialIndex` snapping & picking.
#[derive(Debug, Default)]
pub struct CanvasToolDriver {
    pub active: Option<CanvasTool>,
    pub snap_enabled: bool,
    pub last_snap: Option<[f64; 2]>,
    pub last_snap_hit: Option<SnapHit>,
    pub last_hover_hit: Option<PickHit>,
    pub last_output: Option<ToolOutput>,
}

impl CanvasToolDriver {
    pub fn new() -> Self {
        Self {
            active: None,
            snap_enabled: true,
            last_snap: None,
            last_snap_hit: None,
            last_hover_hit: None,
            last_output: None,
        }
    }

    pub fn install(&mut self, tool: CanvasTool) {
        self.active = Some(tool);
        self.last_snap = None;
        self.last_snap_hit = None;
        self.last_hover_hit = None;
        self.last_output = None;
    }

    pub fn cancel(&mut self) {
        self.active = None;
        self.last_snap = None;
        self.last_snap_hit = None;
        self.last_hover_hit = None;
    }

    pub fn handle_move(
        &mut self,
        scene: &crate::scene::CanvasScene,
        index: &SpatialIndex,
        world_pt: [f64; 2],
        mm_per_px: f64,
        mods: ToolMods,
    ) {
        let Some(tool) = self.active.as_mut() else {
            self.last_hover_hit = None;
            return;
        };
        let extra = tool.extra_snap_points();
        let snapped = if self.snap_enabled && !mods.shift && tool.wants_snap() {
            if let Some(hit) = index.snap(
                &scene.parts,
                world_pt,
                mm_per_px,
                DEFAULT_SNAP_TOL_PX,
                false,
                &extra,
            ) {
                self.last_snap = Some(hit.point);
                self.last_snap_hit = Some(hit);
                hit.point
            } else {
                self.last_snap = None;
                self.last_snap_hit = None;
                world_pt
            }
        } else {
            self.last_snap = None;
            self.last_snap_hit = None;
            world_pt
        };
        self.last_hover_hit = if tool.wants_hover_pick() {
            index.pick(&scene.parts, world_pt, mm_per_px, EDIT_PICK_PX)
        } else {
            None
        };
        tool.hover(snapped);
    }

    pub fn handle_press(
        &mut self,
        scene: &crate::scene::CanvasScene,
        index: &SpatialIndex,
        world_pt: [f64; 2],
        mm_per_px: f64,
        button: ToolButton,
        mods: ToolMods,
    ) -> Option<ToolOutput> {
        let tool = self.active.as_mut()?;
        if button == ToolButton::Right {
            let is_manual_sort = matches!(tool, CanvasTool::ManualSort { .. });
            let (used, out) = tool.key(ToolKey::Return);
            if used {
                self.last_output = out.clone();
                if tool.is_done() || is_manual_sort {
                    self.active = None;
                    self.last_snap = None;
                    self.last_snap_hit = None;
                    self.last_hover_hit = None;
                }
                return out;
            }
            self.cancel();
            return None;
        }
        if button != ToolButton::Left {
            return None;
        }
        tool.set_tol_mm(MIN_CLICK_PX * mm_per_px);
        let extra = tool.extra_snap_points();
        let snapped = if self.snap_enabled && !mods.shift && tool.wants_snap() {
            if let Some(hit) = index.snap(
                &scene.parts,
                world_pt,
                mm_per_px,
                DEFAULT_SNAP_TOL_PX,
                false,
                &extra,
            ) {
                self.last_snap = Some(hit.point);
                self.last_snap_hit = Some(hit);
                hit.point
            } else {
                self.last_snap = None;
                self.last_snap_hit = None;
                world_pt
            }
        } else {
            self.last_snap = None;
            self.last_snap_hit = None;
            world_pt
        };
        let pick_hit = index.pick(&scene.parts, world_pt, mm_per_px, EDIT_PICK_PX);
        let out = tool.click(snapped, pick_hit);
        if let Some(ref o) = out {
            self.last_output = Some(o.clone());
        }
        if tool.is_done() {
            self.active = None;
            self.last_snap = None;
            self.last_snap_hit = None;
            self.last_hover_hit = None;
        }
        out
    }

    pub fn handle_key(&mut self, key: ToolKey) -> (bool, Option<ToolOutput>) {
        if key == ToolKey::Escape {
            if self.active.is_some() {
                self.cancel();
                return (true, None);
            }
            return (false, None);
        }
        let Some(tool) = self.active.as_mut() else {
            return (false, None);
        };
        let finish_manual_sort =
            key == ToolKey::Return && matches!(tool, CanvasTool::ManualSort { .. });
        let (used, out) = tool.key(key);
        if let Some(ref o) = out {
            self.last_output = Some(o.clone());
        }
        if tool.is_done() || finish_manual_sort {
            self.active = None;
            self.last_snap = None;
            self.last_snap_hit = None;
            self.last_hover_hit = None;
        }
        (used, out)
    }

    pub fn sync_preview(&self, live: &mut crate::scene::LiveOverlay) {
        if let Some(tool) = &self.active {
            live.tool_preview_polylines = tool.preview_polylines();
            live.snap_markers = self.last_snap.into_iter().collect();
            live.snap_marker_kinds = self.last_snap_hit.map(|h| h.kind).into_iter().collect();
        } else {
            live.tool_preview_polylines.clear();
            live.snap_markers.clear();
            live.snap_marker_kinds.clear();
        }
    }
}

// --------------------------------------------------------------------------- primitive builders

fn draw_required_clicks(kind: DrawToolKind) -> usize {
    match kind {
        DrawToolKind::Point => 1,
        DrawToolKind::Line | DrawToolKind::Rect | DrawToolKind::Circle | DrawToolKind::Polygon => 2,
        DrawToolKind::RoundRect
        | DrawToolKind::Circle3Pt
        | DrawToolKind::Arc3Pt
        | DrawToolKind::ScanArc
        | DrawToolKind::Ellipse
        | DrawToolKind::Star => 3,
        DrawToolKind::Polyline | DrawToolKind::SplineCurve => 0,
    }
}

fn contours_to_polylines(contours: &[CanvasContour]) -> Vec<Vec<[f64; 2]>> {
    contours
        .iter()
        .filter(|c| !c.segments.is_empty())
        .map(|c| {
            let mut pts = c.flatten(0.05);
            if c.closed && !pts.is_empty() && dist2d(pts[0], *pts.last().unwrap()) > 1e-12 {
                pts.push(pts[0]);
            }
            if pts.len() == 1 {
                pts.push(pts[0]);
            }
            pts
        })
        .collect()
}

fn translate_contours(template: &[CanvasContour], offset: [f64; 2]) -> Vec<CanvasContour> {
    template
        .iter()
        .map(|c| {
            let segs = c
                .segments
                .iter()
                .map(|s| match *s {
                    CanvasSegment::Line { p0, p1 } => CanvasSegment::Line {
                        p0: [p0[0] + offset[0], p0[1] + offset[1]],
                        p1: [p1[0] + offset[0], p1[1] + offset[1]],
                    },
                    CanvasSegment::Arc {
                        p0,
                        p1,
                        center,
                        ccw,
                    } => CanvasSegment::Arc {
                        p0: [p0[0] + offset[0], p0[1] + offset[1]],
                        p1: [p1[0] + offset[0], p1[1] + offset[1]],
                        center: [center[0] + offset[0], center[1] + offset[1]],
                        ccw,
                    },
                })
                .collect();
            CanvasContour::new(segs, c.closed)
        })
        .collect()
}

fn tangent_bulge(prev_dir: [f64; 2], p0: [f64; 2], p1: [f64; 2]) -> f64 {
    let l = prev_dir[0].hypot(prev_dir[1]);
    let ch = [p1[0] - p0[0], p1[1] - p0[1]];
    let c = ch[0].hypot(ch[1]);
    if l < 1e-12 || c < 1e-12 {
        return 0.0;
    }
    let cross = prev_dir[0] * ch[1] - prev_dir[1] * ch[0];
    let dot = prev_dir[0] * ch[0] + prev_dir[1] * ch[1];
    let half = cross.atan2(dot);
    (half * 0.5).tan()
}

fn polyline_bulge_to(points: &[[f64; 2]], bulges: &[f64], arc_mode: bool, next: [f64; 2]) -> f64 {
    if !arc_mode || points.len() < 2 {
        return 0.0;
    }
    let a = points[points.len() - 2];
    let b = points[points.len() - 1];
    let prev_b = bulges.last().copied().unwrap_or(0.0);
    let prev_seg = CanvasSegment::from_bulge(a, b, prev_b);
    let t = prev_seg.tangent_at(1.0);
    tangent_bulge(t, b, next)
}

fn make_polyline(pts: &[[f64; 2]], bulges: &[f64], closed: bool) -> CanvasContour {
    let n = pts.len();
    let last = if closed { n } else { n.saturating_sub(1) };
    let mut segs = Vec::with_capacity(last);
    for i in 0..last {
        let a = pts[i];
        let b = pts[(i + 1) % n];
        if dist2d(a, b) < 1e-12 {
            continue;
        }
        let bulge = bulges.get(i).copied().unwrap_or(0.0);
        segs.push(CanvasSegment::from_bulge(a, b, bulge));
    }
    let len = segs.len();
    CanvasContour::new(segs, closed && len > 1)
}

fn make_rect(p0: [f64; 2], p1: [f64; 2]) -> CanvasContour {
    let (x0, y0) = (p0[0], p0[1]);
    let (x1, y1) = (p1[0], p1[1]);
    CanvasContour::new(
        vec![
            CanvasSegment::line([x0, y0], [x1, y0]),
            CanvasSegment::line([x1, y0], [x1, y1]),
            CanvasSegment::line([x1, y1], [x0, y1]),
            CanvasSegment::line([x0, y1], [x0, y0]),
        ],
        true,
    )
}

fn make_circle(c: [f64; 2], r: f64) -> CanvasContour {
    let start = [c[0] + r, c[1]];
    CanvasContour::new(vec![CanvasSegment::arc(start, start, c, true)], true)
}

fn circumcircle(p0: [f64; 2], p1: [f64; 2], p2: [f64; 2]) -> Option<([f64; 2], f64)> {
    let ax = p0[0];
    let ay = p0[1];
    let bx = p1[0];
    let by = p1[1];
    let cx = p2[0];
    let cy = p2[1];
    let d = 2.0 * (ax * (by - cy) + bx * (cy - ay) + cx * (ay - by));
    if d.abs() < 1e-12 {
        return None;
    }
    let a2 = ax * ax + ay * ay;
    let b2 = bx * bx + by * by;
    let c2 = cx * cx + cy * cy;
    let ux = (a2 * (by - cy) + b2 * (cy - ay) + c2 * (ay - by)) / d;
    let uy = (a2 * (cx - bx) + b2 * (ax - cx) + c2 * (bx - ax)) / d;
    let r = dist2d([ux, uy], p0);
    if r < MIN_RADIUS_MM {
        None
    } else {
        Some(([ux, uy], r))
    }
}

fn make_round_rect(p0: [f64; 2], p1: [f64; 2], r: f64) -> CanvasContour {
    let x0 = p0[0].min(p1[0]);
    let x1 = p0[0].max(p1[0]);
    let y0 = p0[1].min(p1[1]);
    let y1 = p0[1].max(p1[1]);
    let r = r.min(0.5 * (x1 - x0).min(y1 - y0));
    CanvasContour::new(
        vec![
            CanvasSegment::line([x0 + r, y0], [x1 - r, y0]),
            CanvasSegment::arc([x1 - r, y0], [x1, y0 + r], [x1 - r, y0 + r], true),
            CanvasSegment::line([x1, y0 + r], [x1, y1 - r]),
            CanvasSegment::arc([x1, y1 - r], [x1 - r, y1], [x1 - r, y1 - r], true),
            CanvasSegment::line([x1 - r, y1], [x0 + r, y1]),
            CanvasSegment::arc([x0 + r, y1], [x0, y1 - r], [x0 + r, y1 - r], true),
            CanvasSegment::line([x0, y1 - r], [x0, y0 + r]),
            CanvasSegment::arc([x0, y0 + r], [x0 + r, y0], [x0 + r, y0 + r], true),
        ],
        true,
    )
}

fn make_ellipse(c: [f64; 2], major_end: [f64; 2], ratio: f64) -> Option<CanvasContour> {
    let dx = major_end[0] - c[0];
    let dy = major_end[1] - c[1];
    let a = dx.hypot(dy);
    if a < MIN_RADIUS_MM || ratio < 1e-6 {
        return None;
    }
    let b = a * ratio;
    let rot = dy.atan2(dx);
    let cr = rot.cos();
    let sr = rot.sin();
    let n = 64_usize;
    let pt = |i: usize| -> [f64; 2] {
        let t = TAU * (i as f64) / (n as f64);
        let lx = a * t.cos();
        let ly = b * t.sin();
        [c[0] + lx * cr - ly * sr, c[1] + lx * sr + ly * cr]
    };
    let mut segs = Vec::with_capacity(n);
    for i in 0..n {
        segs.push(CanvasSegment::line(pt(i), pt((i + 1) % n)));
    }
    Some(CanvasContour::new(segs, true))
}

fn make_polygon(c: [f64; 2], vertex: [f64; 2], sides: usize) -> Option<CanvasContour> {
    let r = dist2d(c, vertex);
    if r < 1e-6 {
        return None;
    }
    let n = sides.max(3);
    let a0 = (vertex[1] - c[1]).atan2(vertex[0] - c[0]);
    let pt = |i: usize| -> [f64; 2] {
        let a = a0 + TAU * (i as f64) / (n as f64);
        [c[0] + r * a.cos(), c[1] + r * a.sin()]
    };
    let mut segs = Vec::with_capacity(n);
    for i in 0..n {
        segs.push(CanvasSegment::line(pt(i), pt((i + 1) % n)));
    }
    Some(CanvasContour::new(segs, true))
}

fn make_star(c: [f64; 2], outer: [f64; 2], n_pts: usize, inner_r: f64) -> Option<CanvasContour> {
    let ro = dist2d(c, outer);
    if ro < 1e-6 || inner_r < MIN_RADIUS_MM {
        return None;
    }
    let n = n_pts.max(3);
    let a0 = (outer[1] - c[1]).atan2(outer[0] - c[0]);
    let total = 2 * n;
    let pt = |i: usize| -> [f64; 2] {
        let a = a0 + TAU * (i as f64) / (total as f64);
        let r = if (i & 1) == 0 { ro } else { inner_r };
        [c[0] + r * a.cos(), c[1] + r * a.sin()]
    };
    let mut segs = Vec::with_capacity(total);
    for i in 0..total {
        segs.push(CanvasSegment::line(pt(i), pt((i + 1) % total)));
    }
    Some(CanvasContour::new(segs, true))
}

fn make_catmull_rom_spline(pts: &[[f64; 2]], closed: bool) -> Option<CanvasContour> {
    if pts.len() < 2 {
        return None;
    }
    if pts.len() == 2 {
        return Some(CanvasContour::new(
            vec![CanvasSegment::line(pts[0], pts[1])],
            false,
        ));
    }
    let n = pts.len();
    let seg_count = if closed { n } else { n - 1 };
    let get = |idx: isize| -> [f64; 2] {
        if closed {
            pts[idx.rem_euclid(n as isize) as usize]
        } else {
            pts[idx.clamp(0, (n - 1) as isize) as usize]
        }
    };
    let samples = 12_usize;
    let mut segs = Vec::with_capacity(seg_count * samples);
    for i in 0..seg_count {
        let p0 = get(i as isize - 1);
        let p1 = get(i as isize);
        let p2 = get(i as isize + 1);
        let p3 = get(i as isize + 2);
        let mut prev = p1;
        for s in 1..=samples {
            let t = (s as f64) / (samples as f64);
            let t2 = t * t;
            let t3 = t2 * t;
            let x = 0.5
                * ((2.0 * p1[0])
                    + (-p0[0] + p2[0]) * t
                    + (2.0 * p0[0] - 5.0 * p1[0] + 4.0 * p2[0] - p3[0]) * t2
                    + (-p0[0] + 3.0 * p1[0] - 3.0 * p2[0] + p3[0]) * t3);
            let y = 0.5
                * ((2.0 * p1[1])
                    + (-p0[1] + p2[1]) * t
                    + (2.0 * p0[1] - 5.0 * p1[1] + 4.0 * p2[1] - p3[1]) * t2
                    + (-p0[1] + 3.0 * p1[1] - 3.0 * p2[1] + p3[1]) * t3);
            let cur = [x, y];
            segs.push(CanvasSegment::line(prev, cur));
            prev = cur;
        }
    }
    Some(CanvasContour::new(segs, closed))
}

fn build_draw_contours(
    kind: DrawToolKind,
    pts: &[[f64; 2]],
    bulges: &[f64],
    closed: bool,
    sides: usize,
) -> Option<Vec<CanvasContour>> {
    match kind {
        DrawToolKind::Point => Some(vec![CanvasContour::new(
            vec![CanvasSegment::line(pts[0], pts[0])],
            false,
        )]),
        DrawToolKind::Line => (pts.len() >= 2).then(|| {
            vec![CanvasContour::new(
                vec![CanvasSegment::line(pts[0], pts[1])],
                false,
            )]
        }),
        DrawToolKind::Rect => (pts.len() >= 2).then(|| vec![make_rect(pts[0], pts[1])]),
        DrawToolKind::RoundRect => {
            if pts.len() < 2 {
                None
            } else if pts.len() == 2 {
                Some(vec![make_rect(pts[0], pts[1])])
            } else {
                let w = (pts[1][0] - pts[0][0]).abs();
                let h = (pts[1][1] - pts[0][1]).abs();
                let r = (0.5 * w.min(h)).min(dist2d(pts[2], pts[1]));
                if r < MIN_RADIUS_MM {
                    None
                } else {
                    Some(vec![make_round_rect(pts[0], pts[1], r)])
                }
            }
        }
        DrawToolKind::Circle => {
            if pts.len() < 2 {
                return None;
            }
            let r = dist2d(pts[0], pts[1]);
            (r >= MIN_RADIUS_MM).then(|| vec![make_circle(pts[0], r)])
        }
        DrawToolKind::Circle3Pt => {
            if pts.len() < 2 {
                None
            } else if pts.len() == 2 {
                Some(vec![CanvasContour::new(
                    vec![CanvasSegment::line(pts[0], pts[1])],
                    false,
                )])
            } else {
                let (c, r) = circumcircle(pts[0], pts[1], pts[2])?;
                Some(vec![make_circle(c, r)])
            }
        }
        DrawToolKind::Arc3Pt => {
            if pts.len() < 2 {
                None
            } else if pts.len() == 2 {
                Some(vec![CanvasContour::new(
                    vec![CanvasSegment::line(pts[0], pts[1])],
                    false,
                )])
            } else {
                let (c, _r) = circumcircle(pts[0], pts[1], pts[2])?;
                let cross = (pts[1][0] - pts[0][0]) * (pts[2][1] - pts[0][1])
                    - (pts[1][1] - pts[0][1]) * (pts[2][0] - pts[0][0]);
                Some(vec![CanvasContour::new(
                    vec![CanvasSegment::arc(pts[0], pts[2], c, cross >= 0.0)],
                    false,
                )])
            }
        }
        DrawToolKind::ScanArc => {
            if pts.len() < 2 {
                None
            } else if pts.len() == 2 {
                let r = dist2d(pts[0], pts[1]);
                (r >= MIN_RADIUS_MM).then(|| vec![make_circle(pts[0], r)])
            } else {
                let c = pts[0];
                let r = dist2d(c, pts[1]);
                if r < MIN_RADIUS_MM {
                    return None;
                }
                let ang = (pts[2][1] - c[1]).atan2(pts[2][0] - c[0]);
                let end = [c[0] + r * ang.cos(), c[1] + r * ang.sin()];
                Some(vec![CanvasContour::new(
                    vec![CanvasSegment::arc(pts[1], end, c, true)],
                    false,
                )])
            }
        }
        DrawToolKind::Ellipse => {
            if pts.len() < 2 {
                None
            } else if pts.len() == 2 {
                Some(vec![CanvasContour::new(
                    vec![CanvasSegment::line(pts[0], pts[1])],
                    false,
                )])
            } else {
                let a = dist2d(pts[0], pts[1]);
                if a < MIN_RADIUS_MM {
                    return None;
                }
                let ratio = dist2d(pts[0], pts[2]) / a;
                make_ellipse(pts[0], pts[1], ratio).map(|c| vec![c])
            }
        }
        DrawToolKind::Polygon => {
            if pts.len() < 2 {
                None
            } else {
                make_polygon(pts[0], pts[1], sides).map(|c| vec![c])
            }
        }
        DrawToolKind::Star => {
            if pts.len() < 2 {
                None
            } else {
                let ro = dist2d(pts[0], pts[1]);
                let ri = if pts.len() >= 3 {
                    dist2d(pts[0], pts[2])
                } else {
                    0.45 * ro
                };
                make_star(pts[0], pts[1], sides, ri).map(|c| vec![c])
            }
        }
        DrawToolKind::Polyline => {
            if pts.len() < 2 {
                None
            } else {
                Some(vec![make_polyline(pts, bulges, closed)])
            }
        }
        DrawToolKind::SplineCurve => make_catmull_rom_spline(pts, closed).map(|c| vec![c]),
    }
}
