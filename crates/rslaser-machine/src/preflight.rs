//! Pre-flight validator before Start, Frame, Dry run, Resume, and absolute moves.
//! Mirrors `rebuild/rslaser/machine/preflight.py` (`docs/SAFETY.md` §5).

use rslaser_model::{Document, LayerParams, Segment};
use rslaser_protocol::enums::Op;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use thiserror::Error;

pub const MAX_CUT_ISSUES: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Severity {
    Error,
    Warning,
    Info,
}

impl Severity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Info => "info",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Action {
    Start,
    DryRun,
    Frame,
    Resume,
    Move,
    LaserTest,
}

impl Action {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::DryRun => "dry_run",
            Self::Frame => "frame",
            Self::Resume => "resume",
            Self::Move => "move",
            Self::LaserTest => "laser_test",
        }
    }

    pub const fn is_laser_off(self) -> bool {
        matches!(self, Self::Frame | Self::DryRun | Self::Move)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum IssueCode {
    Fault,
    Alarm,
    NotHomed,
    HomedUnknown,
    NotArmed,
    LayerUndefined,
    TravelUnknown,
    OutOfTravel,
    BadGeometry,
    ZeroLength,
    OpenContour,
    StartGate,
    MaterialMismatch,
    MaterialUnverified,
    TechnologyExample,
    LeadCollision,
    TipRisk,
    Custom(String),
}

impl IssueCode {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Fault => "fault",
            Self::Alarm => "alarm",
            Self::NotHomed => "not_homed",
            Self::HomedUnknown => "homed_unknown",
            Self::NotArmed => "not_armed",
            Self::LayerUndefined => "layer_undefined",
            Self::TravelUnknown => "travel_unknown",
            Self::OutOfTravel => "out_of_travel",
            Self::BadGeometry => "bad_geometry",
            Self::ZeroLength => "zero_length",
            Self::OpenContour => "open_contour",
            Self::StartGate => "start_gate",
            Self::MaterialMismatch => "material_mismatch",
            Self::MaterialUnverified => "material_unverified",
            Self::TechnologyExample => "technology_example",
            Self::LeadCollision => "lead_collision",
            Self::TipRisk => "tip_risk",
            Self::Custom(s) => s.as_str(),
        }
    }

    pub fn is_cutting_only(&self) -> bool {
        matches!(
            self,
            Self::LayerUndefined
                | Self::LeadCollision
                | Self::TipRisk
                | Self::OpenContour
                | Self::ZeroLength
        ) || matches!(
            self.as_str(),
            "interlock_unconfigured_door"
                | "interlock_unconfigured_gas"
                | "interlock_unconfigured_laser"
                | "interlock_unconfigured_follower"
                | "heartbeat_unconfigured"
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Issue {
    pub code: IssueCode,
    pub severity: Severity,
    pub message: String,
    pub location: Option<(usize, usize)>,
}

impl Issue {
    pub fn new(
        code: IssueCode,
        severity: Severity,
        message: impl Into<String>,
        location: Option<(usize, usize)>,
    ) -> Self {
        Self {
            code,
            severity,
            message: message.into(),
            location,
        }
    }

    pub const fn blocking(&self) -> bool {
        matches!(self.severity, Severity::Error)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TravelLimits {
    pub x: (f64, f64),
    pub y: (f64, f64),
    pub source: String,
}

impl TravelLimits {
    pub fn new(x: (f64, f64), y: (f64, f64), source: impl Into<String>) -> Self {
        Self {
            x,
            y,
            source: source.into(),
        }
    }

    pub fn contains(&self, x: f64, y: f64, tol: f64) -> bool {
        (self.x.0 - tol <= x && x <= self.x.1 + tol) && (self.y.0 - tol <= y && y <= self.y.1 + tol)
    }

    pub fn describe(&self) -> String {
        format!(
            "X {}..{} mm, Y {}..{} mm ({})",
            self.x.0, self.x.1, self.y.0, self.y.1, self.source
        )
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PreflightReport {
    pub action: Action,
    pub issues: Vec<Issue>,
    pub extent: Option<(f64, f64, f64, f64)>,
    pub travel: Option<TravelLimits>,
}

impl PreflightReport {
    pub fn new(action: Action, travel: Option<TravelLimits>) -> Self {
        Self {
            action,
            issues: Vec::new(),
            extent: None,
            travel,
        }
    }

    pub fn errors(&self) -> Vec<&Issue> {
        self.issues
            .iter()
            .filter(|i| i.severity == Severity::Error)
            .collect()
    }

    pub fn warnings(&self) -> Vec<&Issue> {
        self.issues
            .iter()
            .filter(|i| i.severity == Severity::Warning)
            .collect()
    }

    pub fn infos(&self) -> Vec<&Issue> {
        self.issues
            .iter()
            .filter(|i| i.severity == Severity::Info)
            .collect()
    }

    pub fn ok(&self) -> bool {
        !self.issues.iter().any(|i| i.severity == Severity::Error)
    }

    pub fn codes(&self) -> BTreeSet<String> {
        self.issues
            .iter()
            .map(|i| i.code.as_str().to_string())
            .collect()
    }

    pub fn add(
        &mut self,
        code: IssueCode,
        severity: Severity,
        message: impl Into<String>,
        location: Option<(usize, usize)>,
    ) {
        self.issues
            .push(Issue::new(code, severity, message, location));
    }

    pub fn summary(&self) -> String {
        if self.issues.is_empty() {
            return format!("pre-flight {}: OK", self.action.as_str());
        }
        let mut s = format!(
            "pre-flight {}: {} error(s), {} warning(s)",
            self.action.as_str(),
            self.errors().len(),
            self.warnings().len()
        );
        for i in &self.issues {
            s.push_str(&format!(
                "\n  {}: {}",
                i.severity.as_str().to_uppercase(),
                i.message
            ));
        }
        s
    }
}

#[derive(Debug, Error, Clone, PartialEq)]
#[error("{}", .0.summary())]
pub struct PreflightError(pub PreflightReport);

#[derive(Debug, Default)]
pub struct PreflightInput<'a> {
    pub action: Option<Action>,
    pub document: Option<&'a Document>,
    pub wire_extent: Option<(f64, f64, f64, f64)>,
    pub job_start_mm: Option<(f64, f64)>,
    pub extent: Option<(f64, f64, f64, f64)>,
    pub target: Option<(f64, f64)>,
    pub travel: Option<TravelLimits>,
    pub homed: Option<bool>,
    pub require_homed: bool,
    pub armed: bool,
    pub emits: bool,
    pub layer_table: Option<&'a BTreeMap<i32, LayerParams>>,
    pub alarms: &'a [String],
    pub fault: &'a str,
    pub selected_only: bool,
    pub head: Option<(f64, f64)>,
    pub material_mismatch: Option<String>,
    pub lead_collisions: Vec<Issue>,
    pub tip_risks: Vec<Issue>,
}

/// Exact extent (mm) of a compiled job's `op 3000` step items from `start_pulses`.
pub fn job_extent_mm(
    wire: &[Vec<u32>],
    start_pulses: (i64, i64),
    ppm_x: f64,
    ppm_y: f64,
) -> Option<(f64, f64, f64, f64)> {
    if ppm_x <= 0.0 || ppm_y <= 0.0 {
        return None;
    }
    let (mut x, mut y) = start_pulses;
    let (mut x0, mut x1, mut y0, mut y1) = (x, x, y, y);
    for w in wire {
        if w.len() >= 2 && (w[0] & 0xFFFF) as u16 == Op::Step as u16 {
            let v = w[1];
            let dx = (v & 0xFF) as u8 as i8 as i64;
            let dy = ((v >> 8) & 0xFF) as u8 as i8 as i64;
            x += dx;
            y += dy;
            x0 = x0.min(x);
            x1 = x1.max(x);
            y0 = y0.min(y);
            y1 = y1.max(y);
        }
    }
    Some((
        x0 as f64 / ppm_x,
        y0 as f64 / ppm_y,
        x1 as f64 / ppm_x,
        y1 as f64 / ppm_y,
    ))
}

pub fn used_layers(doc: &Document) -> BTreeSet<i32> {
    let mut layers = BTreeSet::new();
    for p in &doc.parts {
        if p.contours.is_empty() {
            layers.insert(p.layer.unwrap_or(p.craft.layer));
        } else {
            for c in &p.contours {
                let li = c
                    .craft
                    .as_ref()
                    .map(|cr| cr.layer)
                    .or(p.layer)
                    .unwrap_or(p.craft.layer);
                layers.insert(li);
            }
        }
    }
    layers
}

pub fn layer_is_defined(
    doc: &Document,
    layer: i32,
    layer_table: Option<&BTreeMap<i32, LayerParams>>,
) -> bool {
    if let Some(lp) = doc.layers.get(&layer) {
        let is_placeholder = lp
            .extra
            .get("placeholder")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if !is_placeholder {
            return true;
        }
    }
    layer_table.is_some_and(|tab| tab.contains_key(&layer))
}

fn pt_finite(x: f64, y: f64) -> bool {
    x.is_finite() && y.is_finite()
}

pub fn check_geometry(doc: &Document, rep: &mut PreflightReport, selected_only: bool) {
    let mut opened: Vec<(usize, usize)> = Vec::new();
    for (pi, part) in doc.parts.iter().enumerate() {
        if selected_only && !part.selected {
            continue;
        }
        for (ci, c) in part.contours.iter().enumerate() {
            let mut bad = false;
            let mut length = 0.0;
            for seg in &c.segments {
                let s = seg.start();
                let e = seg.end();
                if !pt_finite(s.x, s.y) || !pt_finite(e.x, e.y) {
                    bad = true;
                    break;
                }
                if let Segment::Arc(a) = seg
                    && !pt_finite(a.center.x, a.center.y)
                {
                    bad = true;
                    break;
                }
                length += seg.length();
            }
            if bad || !length.is_finite() {
                rep.add(
                    IssueCode::BadGeometry,
                    Severity::Error,
                    format!(
                        "part {} contour {} contains invalid coordinates",
                        pi + 1,
                        ci + 1
                    ),
                    Some((pi, ci)),
                );
                continue;
            }
            if !c.segments.is_empty() && length <= 1e-9 {
                rep.add(
                    IssueCode::ZeroLength,
                    Severity::Warning,
                    format!("part {} contour {} has zero length", pi + 1, ci + 1),
                    Some((pi, ci)),
                );
            }
            if !c.segments.is_empty() && !c.closed {
                opened.push((pi, ci));
            }
        }
    }
    if !opened.is_empty() {
        let (pi, ci) = opened[0];
        let mut parts_set = BTreeSet::new();
        for &(p, _) in &opened {
            parts_set.insert(p);
        }
        let msg = if opened.len() == 1 {
            format!("part {} contour {} is open", pi + 1, ci + 1)
        } else {
            format!(
                "{} open contour(s) in {} part(s) (first: part {} contour {})",
                opened.len(),
                parts_set.len(),
                pi + 1,
                ci + 1
            )
        };
        rep.add(
            IssueCode::OpenContour,
            Severity::Warning,
            msg,
            Some((pi, ci)),
        );
    }
}

pub fn cutting_issues(lead_collisions: Vec<Issue>, tip_risks: Vec<Issue>) -> Vec<Issue> {
    let mut out = Vec::new();
    let n_leads = lead_collisions.len();
    for i in lead_collisions.into_iter().take(MAX_CUT_ISSUES) {
        out.push(i);
    }
    if n_leads > MAX_CUT_ISSUES {
        out.push(Issue::new(
            IssueCode::LeadCollision,
            Severity::Warning,
            format!("{} more lead collision(s)", n_leads - MAX_CUT_ISSUES),
            None,
        ));
    }
    let n_tips = tip_risks.len();
    for t in tip_risks.into_iter().take(MAX_CUT_ISSUES) {
        out.push(t);
    }
    if n_tips > MAX_CUT_ISSUES {
        out.push(Issue::new(
            IssueCode::TipRisk,
            Severity::Warning,
            format!("{} more tip risk(s)", n_tips - MAX_CUT_ISSUES),
            None,
        ));
    }
    out
}

pub fn check(input: PreflightInput<'_>) -> PreflightReport {
    let action = input.action.unwrap_or(Action::Start);
    let mut rep = PreflightReport::new(action, input.travel.clone());
    if !input.fault.is_empty() {
        rep.add(
            IssueCode::Fault,
            Severity::Error,
            format!("fault latched: {}", input.fault),
            None,
        );
    }
    if !input.alarms.is_empty() {
        let joined = input
            .alarms
            .iter()
            .take(4)
            .cloned()
            .collect::<Vec<_>>()
            .join(", ");
        rep.add(
            IssueCode::Alarm,
            Severity::Error,
            format!("card alarm active: {joined}"),
            None,
        );
    }
    if input.require_homed && action != Action::LaserTest {
        match input.homed {
            None => rep.add(
                IssueCode::HomedUnknown,
                Severity::Warning,
                "homing state unknown",
                None,
            ),
            Some(false) => rep.add(
                IssueCode::NotHomed,
                Severity::Error,
                "axes X/Y are not homed",
                None,
            ),
            Some(true) => {}
        }
    }
    if input.emits && !input.armed {
        rep.add(
            IssueCode::NotArmed,
            Severity::Error,
            "laser is not armed",
            None,
        );
    }
    if let Some(doc) = input.document {
        for li in used_layers(doc) {
            if !layer_is_defined(doc, li, input.layer_table) {
                let sev = if input.emits {
                    Severity::Error
                } else {
                    Severity::Warning
                };
                rep.add(
                    IssueCode::LayerUndefined,
                    sev,
                    format!("layer {li} has no cutting parameters"),
                    Some((li.max(0) as usize, 0)),
                );
            }
        }
        check_geometry(doc, &mut rep, input.selected_only);
    }
    if let Some(msg) = input.material_mismatch {
        let sev = if input.emits {
            Severity::Error
        } else {
            Severity::Warning
        };
        rep.add(IssueCode::MaterialMismatch, sev, msg, None);
    }
    for ci in cutting_issues(input.lead_collisions, input.tip_risks) {
        rep.issues.push(ci);
    }

    let mut extent = input.extent;
    if extent.is_none()
        && let Some(mut we) = input.wire_extent
    {
        if let (Some(head), Some(st)) = (input.head, input.job_start_mm) {
            let dx = head.0 - st.0;
            let dy = head.1 - st.1;
            if dx != 0.0 || dy != 0.0 {
                we = (we.0 + dx, we.1 + dy, we.2 + dx, we.3 + dy);
            }
        }
        extent = Some(we);
    }
    if let Some(mut ext) = extent {
        if let Some(head) = input.head {
            ext = (
                ext.0.min(head.0),
                ext.1.min(head.1),
                ext.2.max(head.0),
                ext.3.max(head.1),
            );
        }
        rep.extent = Some(ext);
        if !ext.0.is_finite() || !ext.1.is_finite() || !ext.2.is_finite() || !ext.3.is_finite() {
            rep.add(
                IssueCode::BadGeometry,
                Severity::Error,
                "job extent is not finite",
                None,
            );
        } else if let Some(travel) = &input.travel {
            if !travel.contains(ext.0, ext.1, 1e-6) || !travel.contains(ext.2, ext.3, 1e-6) {
                rep.add(
                    IssueCode::OutOfTravel,
                    Severity::Error,
                    format!(
                        "job extent X {:.1}..{:.1} mm, Y {:.1}..{:.1} mm exceeds {}",
                        ext.0,
                        ext.2,
                        ext.1,
                        ext.3,
                        travel.describe()
                    ),
                    None,
                );
            }
        } else {
            rep.add(
                IssueCode::TravelUnknown,
                Severity::Warning,
                "machine travel limits are unknown",
                None,
            );
        }
    }
    if let Some((tx, ty)) = input.target {
        if !tx.is_finite() || !ty.is_finite() {
            rep.add(
                IssueCode::BadGeometry,
                Severity::Error,
                "move target is not finite",
                None,
            );
        } else if let Some(travel) = &input.travel {
            if !travel.contains(tx, ty, 1e-6) {
                rep.add(
                    IssueCode::OutOfTravel,
                    Severity::Error,
                    format!(
                        "move target ({tx:.1}, {ty:.1}) mm exceeds {}",
                        travel.describe()
                    ),
                    None,
                );
            }
        } else {
            rep.add(
                IssueCode::TravelUnknown,
                Severity::Warning,
                "machine travel limits are unknown",
                None,
            );
        }
    }
    rep
}

pub fn demote_cutting_only(rep: &PreflightReport) -> PreflightReport {
    if !rep.action.is_laser_off() {
        return rep.clone();
    }
    let issues = rep
        .issues
        .iter()
        .map(|i| {
            if i.severity == Severity::Warning && i.code.is_cutting_only() {
                Issue::new(
                    i.code.clone(),
                    Severity::Info,
                    i.message.clone(),
                    i.location,
                )
            } else {
                i.clone()
            }
        })
        .collect();
    PreflightReport {
        action: rep.action,
        issues,
        extent: rep.extent,
        travel: rep.travel.clone(),
    }
}

pub fn merge(reports: &[PreflightReport]) -> PreflightReport {
    let action = reports.first().map(|r| r.action).unwrap_or(Action::Start);
    let mut out = PreflightReport::new(action, None);
    for r in reports {
        out.issues.extend(r.issues.iter().cloned());
        if out.extent.is_none() {
            out.extent = r.extent;
        }
        if out.travel.is_none() {
            out.travel = r.travel.clone();
        }
    }
    out
}
