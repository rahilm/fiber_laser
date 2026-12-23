//! Document model types: `LeadParams`, `MicroJoint`, `CoolPoint`, `Craft`, `Contour`,
//! `RasterEngravingData`, `Part`, `LayerParams`, `RoundTripTable`, and `Document`.

use crate::geometry::{BBox, Point, Segment, SegmentKey, segment_key};
use crate::glyph::Glyph;
use crate::math::py312_fsum;
use bstr::BString;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::sync::Arc as StdArc;
use std::sync::atomic::{AtomicU64, Ordering};
use thiserror::Error;

/// Default micro-joint width in mm (matches `model.DEFAULT_JOINT_WIDTH`).
pub const DEFAULT_JOINT_WIDTH: f64 = 0.5;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Return a process-unique object identifier (monotonic, thread-safe).
#[inline]
pub fn new_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

/// Errors produced while validating model structures.
#[derive(Debug, Error, Clone, PartialEq)]
pub enum ModelError {
    #[error("x0, x1, row, and power must have the same length")]
    RasterLengthMismatch,
    #[error("raster row index {row} out of range (row_y len {row_y_len})")]
    RasterRowOutOfRange { row: i32, row_y_len: usize },
}

/// Opaque round-trip blob identifier referencing an entry in [`RoundTripTable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct RoundTripId(pub u64);

/// Side-table memoizing immutable `.chf` round-trip blobs shared across parts/contours/undo copies.
#[derive(Debug, Clone, Default)]
pub struct RoundTripTable {
    next_id: u64,
    entries: IndexMap<RoundTripId, StdArc<[u8]>>,
    reverse: IndexMap<BString, RoundTripId>,
}

impl RoundTripTable {
    pub fn new() -> Self {
        Self {
            next_id: 1,
            entries: IndexMap::new(),
            reverse: IndexMap::new(),
        }
    }

    /// Intern raw bytes, deduplicating identical blobs and returning a shared [`RoundTripId`].
    pub fn intern(&mut self, blob: &[u8]) -> RoundTripId {
        let key = BString::from(blob);
        if let Some(&id) = self.reverse.get(&key) {
            return id;
        }
        let id = RoundTripId(self.next_id);
        self.next_id += 1;
        let arc: StdArc<[u8]> = StdArc::from(blob);
        self.entries.insert(id, arc);
        self.reverse.insert(key, id);
        id
    }

    pub fn intern_bstring(&mut self, blob: &BString) -> RoundTripId {
        self.intern(blob.as_slice())
    }

    pub fn get(&self, id: RoundTripId) -> Option<&StdArc<[u8]>> {
        self.entries.get(&id)
    }

    pub fn get_bstring(&self, id: RoundTripId) -> Option<BString> {
        self.entries.get(&id).map(|b| BString::from(b.as_ref()))
    }

    pub fn contains(&self, id: RoundTripId) -> bool {
        self.entries.contains_key(&id)
    }

    pub fn remove(&mut self, id: RoundTripId) -> Option<StdArc<[u8]>> {
        let removed = self.entries.shift_remove(&id)?;
        let key = BString::from(removed.as_ref());
        self.reverse.shift_remove(&key);
        Some(removed)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.reverse.clear();
    }

    pub fn iter(&self) -> impl Iterator<Item = (RoundTripId, &StdArc<[u8]>)> {
        self.entries.iter().map(|(&id, blob)| (id, blob))
    }
}

impl PartialEq for RoundTripTable {
    fn eq(&self, other: &Self) -> bool {
        self.entries.len() == other.entries.len()
            && self
                .entries
                .iter()
                .zip(other.entries.iter())
                .all(|((k1, v1), (k2, v2))| k1 == k2 && v1.as_ref() == v2.as_ref())
    }
}

impl Serialize for RoundTripTable {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let map: IndexMap<u64, BString> = self
            .entries
            .iter()
            .map(|(id, bytes)| (id.0, BString::from(bytes.as_ref())))
            .collect();
        map.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for RoundTripTable {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let map = IndexMap::<u64, BString>::deserialize(deserializer)?;
        let mut table = Self::new();
        for (raw_id, blob) in map {
            let id = RoundTripId(raw_id);
            if raw_id >= table.next_id {
                table.next_id = raw_id + 1;
            }
            let arc: StdArc<[u8]> = StdArc::from(blob.as_slice());
            table.entries.insert(id, arc);
            table.reverse.insert(blob, id);
        }
        Ok(table)
    }
}

/// Lead-in / lead-out parameters (`"GuideCurve Para"` in `.chf`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LeadParams {
    /// 0 none, 1 line, 2 arc, 3 line+arc.
    pub kind: i32,
    pub angle_deg: f64,
    pub length: f64,
    pub radius: f64,
    pub at_corner: bool,
}

impl Default for LeadParams {
    fn default() -> Self {
        Self {
            kind: 0,
            angle_deg: 90.0,
            length: 2.0,
            radius: 1.0,
            at_corner: false,
        }
    }
}

/// One micro-joint (bridge) along a contour.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MicroJoint {
    /// Centre position in mm of arc length from the contour's stored start.
    pub position: f64,
    /// Bridge width in mm.
    pub width: f64,
}

impl MicroJoint {
    #[inline]
    pub const fn new(position: f64, width: f64) -> Self {
        Self { position, width }
    }

    #[inline]
    pub const fn with_default_width(position: f64) -> Self {
        Self {
            position,
            width: DEFAULT_JOINT_WIDTH,
        }
    }
}

impl From<(f64, f64)> for MicroJoint {
    fn from((position, width): (f64, f64)) -> Self {
        Self { position, width }
    }
}

/// A cooling point: arc length in mm from contour start, or a legacy `(x, y)` point.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum CoolPoint {
    ArcLength(f64),
    Point(Point),
}

impl From<f64> for CoolPoint {
    fn from(s: f64) -> Self {
        CoolPoint::ArcLength(s)
    }
}

impl From<Point> for CoolPoint {
    fn from(p: Point) -> Self {
        CoolPoint::Point(p)
    }
}

fn default_layer() -> i32 {
    1
}

fn default_kerf_comp() -> i32 {
    -1
}

/// Per-part or per-contour cutting attributes (`"<Crafts>"` block in `.chf`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Craft {
    #[serde(default = "default_layer")]
    pub layer: i32,
    /// -1 none, 0 inner, 1 outer.
    #[serde(default = "default_kerf_comp")]
    pub kerf_comp: i32,
    #[serde(default)]
    pub kerf_width: f64,
    #[serde(default)]
    pub lead_in: LeadParams,
    #[serde(default)]
    pub lead_out: LeadParams,
    #[serde(default)]
    pub micro_joints: Vec<MicroJoint>,
    #[serde(default)]
    pub cool_points: Vec<CoolPoint>,
    #[serde(default)]
    pub start_param: Option<f64>,
    #[serde(default)]
    pub overcut: Option<f64>,
    #[serde(default)]
    pub joint_width: Option<f64>,
    #[serde(default)]
    pub lead_error: bool,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub extra: IndexMap<String, Value>,
    #[doc(hidden)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mj_widths: Option<Vec<Option<f64>>>,
    #[doc(hidden)]
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mj_auto: Vec<usize>,
}

impl Default for Craft {
    fn default() -> Self {
        Self {
            layer: 1,
            kerf_comp: -1,
            kerf_width: 0.0,
            lead_in: LeadParams::default(),
            lead_out: LeadParams::default(),
            micro_joints: Vec::new(),
            cool_points: Vec::new(),
            start_param: None,
            overcut: None,
            joint_width: None,
            lead_error: false,
            extra: IndexMap::new(),
            mj_widths: None,
            mj_auto: Vec::new(),
        }
    }
}

impl PartialEq for Craft {
    fn eq(&self, other: &Self) -> bool {
        self.layer == other.layer
            && self.kerf_comp == other.kerf_comp
            && self.kerf_width == other.kerf_width
            && self.lead_in == other.lead_in
            && self.lead_out == other.lead_out
            && self.micro_joints == other.micro_joints
            && self.cool_points == other.cool_points
            && self.start_param == other.start_param
            && self.overcut == other.overcut
            && self.joint_width == other.joint_width
            && self.lead_error == other.lead_error
            && self.mj_widths == other.mj_widths
            && self.extra == other.extra
    }
}

impl Craft {
    /// Push a micro-joint whose width follows resolution order:
    /// `.chf` per-joint width -> `joint_width` -> [`DEFAULT_JOINT_WIDTH`].
    pub fn push_joint_auto(&mut self, position: f64) {
        let idx = self.micro_joints.len();
        self.micro_joints
            .push(MicroJoint::with_default_width(position));
        self.mj_auto.push(idx);
        self.resolve_joint_widths();
    }

    pub fn set_joint_width(&mut self, width: Option<f64>) {
        self.joint_width = width;
        self.resolve_joint_widths();
    }

    pub fn set_mj_widths(&mut self, widths: Option<Vec<Option<f64>>>) {
        self.mj_widths = widths;
        self.resolve_joint_widths();
    }

    pub fn mj_widths(&self) -> Option<&[Option<f64>]> {
        self.mj_widths.as_deref()
    }

    fn resolve_joint_widths(&mut self) {
        let dflt = self.joint_width.unwrap_or(DEFAULT_JOINT_WIDTH);
        for &i in &self.mj_auto {
            if let Some(j) = self.micro_joints.get_mut(i) {
                let w = self
                    .mj_widths
                    .as_ref()
                    .and_then(|v| v.get(i))
                    .and_then(|opt| *opt)
                    .unwrap_or(dflt);
                j.width = w;
            }
        }
    }

    /// `(position mm, width mm)` pairs of all micro-joints.
    pub fn joint_list(&self) -> Vec<(f64, f64)> {
        self.micro_joints
            .iter()
            .map(|j| (j.position, j.width))
            .collect()
    }

    /// Deprecated single cooling point: first `CoolPoint::Point` entry.
    pub fn cool_point(&self) -> Option<Point> {
        self.cool_points.iter().find_map(|cp| match cp {
            CoolPoint::Point(p) => Some(*p),
            CoolPoint::ArcLength(_) => None,
        })
    }

    /// Replace any legacy `(x, y)` cooling point entries while keeping arc-length entries.
    pub fn set_cool_point(&mut self, value: Option<Point>) {
        self.cool_points
            .retain(|cp| matches!(cp, CoolPoint::ArcLength(_)));
        if let Some(p) = value {
            self.cool_points.push(CoolPoint::Point(p));
        }
    }
}

fn default_true() -> bool {
    true
}

/// One contour consisting of ordered [`Segment`]s (`Line` / `Arc`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Contour {
    #[serde(default = "new_id")]
    pub uid: u64,
    #[serde(default)]
    pub segments: Vec<Segment>,
    #[serde(default = "default_true")]
    pub closed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub craft: Option<Craft>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glyphs: Option<Vec<Glyph>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glyph_key: Option<SegmentKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round_trip_id: Option<RoundTripId>,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub extra: IndexMap<String, Value>,
}

impl Default for Contour {
    fn default() -> Self {
        Self {
            uid: new_id(),
            segments: Vec::new(),
            closed: true,
            layer: None,
            craft: None,
            glyphs: None,
            glyph_key: None,
            round_trip_id: None,
            extra: IndexMap::new(),
        }
    }
}

impl PartialEq for Contour {
    /// Equality intentionally ignores `uid` (matches Python `Contour.__eq__`).
    fn eq(&self, other: &Self) -> bool {
        self.segments == other.segments
            && self.closed == other.closed
            && self.layer == other.layer
            && self.craft == other.craft
            && self.glyphs == other.glyphs
            && (self.glyphs.is_none() || self.glyphs_current() == other.glyphs_current())
            && self.round_trip_id == other.round_trip_id
            && self.extra == other.extra
    }
}

impl Contour {
    pub fn new(segments: Vec<Segment>, closed: bool) -> Self {
        Self {
            uid: new_id(),
            segments,
            closed,
            ..Self::default()
        }
    }

    /// Total contour arc length using CPython 3.12 [`py312_fsum`] Neumaier summation.
    pub fn length(&self) -> f64 {
        py312_fsum(self.segments.iter().map(Segment::length))
    }

    pub fn start_point(&self) -> Option<Point> {
        self.segments.first().map(Segment::start)
    }

    /// Flatten contour to a polyline (`Contour.points(tol)` in `model.py`).
    pub fn points(&self, tol: f64) -> Vec<Point> {
        let Some(first) = self.segments.first() else {
            return Vec::new();
        };
        let mut out = vec![first.start()];
        let q = tol.max(1e-6).sqrt();
        for s in &self.segments {
            match s {
                Segment::Line(l) => out.push(l.end),
                Segment::Arc(a) => {
                    let cx = a.center.x;
                    let cy = a.center.y;
                    let a0 = (a.start.y - cy).atan2(a.start.x - cx);
                    let sw = a.sweep();
                    let r = a.radius();
                    let n = ((sw.abs() * r / q / 2.0).ceil() as usize).clamp(2, 720);
                    for i in 1..=n {
                        let ang = a0 + sw * (i as f64 / n as f64);
                        out.push(Point::new(cx + r * ang.cos(), cy + r * ang.sin()));
                    }
                }
            }
        }
        out
    }

    pub fn bbox(&self, tol: f64) -> BBox {
        BBox::from_points(self.points(tol))
    }

    /// Attach source glyphs matching the current `segments`.
    pub fn set_source_glyphs(&mut self, glyphs: Vec<Glyph>) {
        self.glyphs = Some(glyphs);
        self.glyph_key = Some(segment_key(&self.segments));
    }

    /// True when attached source glyphs still match the current `segments`.
    pub fn glyphs_current(&self) -> bool {
        self.glyph_key
            .as_ref()
            .is_some_and(|k| *k == segment_key(&self.segments))
    }

    /// Return attached source glyphs only while `segments` are unchanged.
    pub fn source_glyphs(&self) -> Option<&[Glyph]> {
        let g = self.glyphs.as_deref()?;
        if !g.is_empty() && self.glyphs_current() {
            Some(g)
        } else {
            None
        }
    }
}

fn default_overscan() -> f64 {
    5.0
}

fn default_direction() -> String {
    "serpentine".to_string()
}

/// Compact immutable burn-run representation for a raster engraving (`rslaser.cam.raster_engraving`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RasterEngravingData {
    pub x0: StdArc<[f64]>,
    pub x1: StdArc<[f64]>,
    pub row: StdArc<[i32]>,
    pub row_y: StdArc<[f64]>,
    pub power: StdArc<[i32]>,
    #[serde(default)]
    pub rho: Option<i32>,
    #[serde(default = "default_overscan")]
    pub overscan: f64,
    #[serde(default = "default_direction")]
    pub direction: String,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub params: IndexMap<String, Value>,
    #[serde(default = "BBox::empty")]
    pub frame: BBox,
}

impl RasterEngravingData {
    pub fn new(
        x0: Vec<f64>,
        x1: Vec<f64>,
        row: Vec<i32>,
        row_y: Vec<f64>,
        power: Vec<i32>,
    ) -> Result<Self, ModelError> {
        let n = x0.len();
        if x1.len() != n || row.len() != n || power.len() != n {
            return Err(ModelError::RasterLengthMismatch);
        }
        for &r in &row {
            if r < 0 || (r as usize) >= row_y.len() {
                return Err(ModelError::RasterRowOutOfRange {
                    row: r,
                    row_y_len: row_y.len(),
                });
            }
        }
        let mut data = Self {
            x0: StdArc::from(x0),
            x1: StdArc::from(x1),
            row: StdArc::from(row),
            row_y: StdArc::from(row_y),
            power: StdArc::from(power),
            rho: None,
            overscan: default_overscan(),
            direction: default_direction(),
            params: IndexMap::new(),
            frame: BBox::empty(),
        };
        if n > 0 {
            data.frame = data.default_frame();
        }
        Ok(data)
    }

    /// Pack runs given with one `y` per run; consecutive runs with identical `y` bit-patterns
    /// form a row (preserving `-0.0` vs `+0.0` separation).
    pub fn from_segments(
        x0: &[f64],
        x1: &[f64],
        y: &[f64],
        power: Option<&[i32]>,
    ) -> Result<Self, ModelError> {
        let n = y.len();
        if x0.len() != n || x1.len() != n || power.is_some_and(|p| p.len() != n) {
            return Err(ModelError::RasterLengthMismatch);
        }
        let mut row = Vec::with_capacity(n);
        let mut row_y = Vec::new();
        let mut prev_bits: Option<u64> = None;
        for &yv in y {
            let bits = yv.to_bits();
            if prev_bits != Some(bits) {
                row_y.push(yv);
                prev_bits = Some(bits);
            }
            row.push((row_y.len() - 1) as i32);
        }
        let pow = match power {
            Some(p) => p.to_vec(),
            None => vec![1000; n],
        };
        Self::new(x0.to_vec(), x1.to_vec(), row, row_y, pow)
    }

    pub fn default_frame(&self) -> BBox {
        if self.x0.is_empty() {
            return BBox::empty();
        }
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        for (&a, &b) in self.x0.iter().zip(self.x1.iter()) {
            min_x = min_x.min(a).min(b);
            max_x = max_x.max(a).max(b);
        }
        let mut min_y = f64::INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for &yv in self.row_y.iter() {
            min_y = min_y.min(yv);
            max_y = max_y.max(yv);
        }
        BBox::from_coords(min_x, min_y, max_x, max_y)
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.x0.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.x0.is_empty()
    }
}

/// One drawable object (`"graph"` / `"Group elem"` in `.chf`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Part {
    #[serde(default = "new_id")]
    pub uid: u64,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub contours: Vec<Contour>,
    #[serde(default)]
    pub craft: Craft,
    #[serde(default)]
    pub selected: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raster: Option<RasterEngravingData>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round_trip_id: Option<RoundTripId>,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub extra: IndexMap<String, Value>,
}

impl Default for Part {
    fn default() -> Self {
        Self {
            uid: new_id(),
            name: String::new(),
            contours: Vec::new(),
            craft: Craft::default(),
            selected: false,
            layer: None,
            raster: None,
            round_trip_id: None,
            extra: IndexMap::new(),
        }
    }
}

impl PartialEq for Part {
    /// Equality intentionally ignores `uid` (matches Python `Part.__eq__`).
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name
            && self.contours == other.contours
            && self.craft == other.craft
            && self.selected == other.selected
            && self.layer == other.layer
            && self.raster == other.raster
            && self.round_trip_id == other.round_trip_id
            && self.extra == other.extra
    }
}

impl Part {
    pub fn new(name: impl Into<String>, contours: Vec<Contour>, craft: Craft) -> Self {
        Self {
            uid: new_id(),
            name: name.into(),
            contours,
            craft,
            ..Self::default()
        }
    }

    pub fn bbox(&self) -> BBox {
        let mut iter = self
            .contours
            .iter()
            .flat_map(|c| c.points(0.05).into_iter());
        let Some(first) = iter.next() else {
            return BBox::empty();
        };
        let mut min_x = first.x;
        let mut min_y = first.y;
        let mut max_x = first.x;
        let mut max_y = first.y;
        for p in iter {
            min_x = min_x.min(p.x);
            min_y = min_y.min(p.y);
            max_x = max_x.max(p.x);
            max_y = max_y.max(p.y);
        }
        BBox::from_coords(min_x, min_y, max_x, max_y)
    }
}

fn default_color() -> String {
    "#ffffff".to_string()
}

fn default_speed() -> f64 {
    100.0
}

fn default_pct() -> f64 {
    100.0
}

fn default_freq() -> f64 {
    5000.0
}

fn default_cut_height() -> f64 {
    1.0
}

/// Cutting process parameters for one layer (speed, power, gas, height, and arbitrary numeric keys).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerParams {
    #[serde(default = "default_layer")]
    pub index: i32,
    #[serde(default = "default_color")]
    pub color: String,
    #[serde(default = "default_speed")]
    pub speed: f64,
    #[serde(default = "default_pct")]
    pub power_pct: f64,
    #[serde(default = "default_freq")]
    pub frequency_hz: f64,
    #[serde(default = "default_pct")]
    pub duty_pct: f64,
    #[serde(default)]
    pub gas: i32,
    #[serde(default)]
    pub gas_pressure: f64,
    #[serde(default = "default_cut_height")]
    pub cut_height: f64,
    #[serde(default)]
    pub pierce: IndexMap<String, Value>,
    #[serde(default)]
    pub params: IndexMap<String, f64>,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub extra: IndexMap<String, Value>,
}

impl Default for LayerParams {
    fn default() -> Self {
        Self::new(1)
    }
}

impl LayerParams {
    pub fn new(index: i32) -> Self {
        Self {
            index,
            color: default_color(),
            speed: default_speed(),
            power_pct: default_pct(),
            frequency_hz: default_freq(),
            duty_pct: default_pct(),
            gas: 0,
            gas_pressure: 0.0,
            cut_height: default_cut_height(),
            pierce: IndexMap::new(),
            params: IndexMap::new(),
            extra: IndexMap::new(),
        }
    }
}

fn default_doc_version() -> i32 {
    9
}

/// Root drawing document containing parts, layer parameters, and the `.chf` round-trip side-table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Document {
    #[serde(default)]
    pub parts: Vec<Part>,
    #[serde(default)]
    pub layers: IndexMap<i32, LayerParams>,
    #[serde(default = "default_doc_version")]
    pub version: i32,
    #[serde(default)]
    pub round_trip: RoundTripTable,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub extra: IndexMap<String, Value>,
}

impl Default for Document {
    fn default() -> Self {
        Self {
            parts: Vec::new(),
            layers: IndexMap::new(),
            version: default_doc_version(),
            round_trip: RoundTripTable::new(),
            extra: IndexMap::new(),
        }
    }
}

impl Document {
    pub fn new(parts: Vec<Part>, layers: IndexMap<i32, LayerParams>) -> Self {
        Self {
            parts,
            layers,
            version: default_doc_version(),
            round_trip: RoundTripTable::new(),
            extra: IndexMap::new(),
        }
    }

    pub fn bbox(&self) -> BBox {
        let mut iter = self
            .parts
            .iter()
            .filter(|p| !p.contours.is_empty())
            .map(Part::bbox);
        let Some(first) = iter.next() else {
            return BBox::empty();
        };
        iter.fold(first, BBox::union)
    }
}

/// Ensure every `Part` and `Contour` in `doc` has a unique `uid`, preserving the first
/// occurrence of any UID listed in `keep_parts` / `keep_contours`.
/// Returns the number of UIDs reassigned.
pub fn ensure_unique_ids(doc: &mut Document, keep_parts: &[u64], keep_contours: &[u64]) -> usize {
    let mut reassigned = 0usize;

    let keep_p: BTreeSet<u64> = keep_parts.iter().copied().collect();
    let mut seen_p: BTreeSet<u64> = BTreeSet::new();
    let mut kept_claimed_p: BTreeSet<u64> = BTreeSet::new();
    for p in &doc.parts {
        if keep_p.contains(&p.uid) && kept_claimed_p.insert(p.uid) {
            seen_p.insert(p.uid);
        }
    }
    let mut kept_used_p: BTreeSet<u64> = BTreeSet::new();
    for p in &mut doc.parts {
        if keep_p.contains(&p.uid) && kept_used_p.insert(p.uid) {
            continue;
        }
        if !seen_p.insert(p.uid) {
            p.uid = new_id();
            seen_p.insert(p.uid);
            reassigned += 1;
        }
    }

    let keep_c: BTreeSet<u64> = keep_contours.iter().copied().collect();
    let mut seen_c: BTreeSet<u64> = BTreeSet::new();
    let mut kept_claimed_c: BTreeSet<u64> = BTreeSet::new();
    for p in &doc.parts {
        for c in &p.contours {
            if keep_c.contains(&c.uid) && kept_claimed_c.insert(c.uid) {
                seen_c.insert(c.uid);
            }
        }
    }
    let mut kept_used_c: BTreeSet<u64> = BTreeSet::new();
    for p in &mut doc.parts {
        for c in &mut p.contours {
            if keep_c.contains(&c.uid) && kept_used_c.insert(c.uid) {
                continue;
            }
            if !seen_c.insert(c.uid) {
                c.uid = new_id();
                seen_c.insert(c.uid);
                reassigned += 1;
            }
        }
    }

    reassigned
}

/// Registry of documented opaque/transient `extra` keys (mirrors `model.EXTRA_KEYS`).
pub const EXTRA_KEYS: &[(&str, &str, &str)] = &[
    (
        "Document.chf",
        "opaque",
        ".chf trailer: vision graphs, rotation block, skipped lines",
    ),
    (
        "Document.order",
        "cache",
        "cutting order (part, contour) set by CAM sorts",
    ),
    (
        "Document.job_offset",
        "transient",
        "placement offset of a job copy",
    ),
    (
        "Document.only_contours",
        "transient",
        "(part, contour) keys a job copy is limited to",
    ),
    (
        "Document.dxf_units",
        "import",
        "drawing unit of the DXF and its factor to mm",
    ),
    ("Document.dock_point", "state", "dock point (ext_craft)"),
    (
        "Document.cam",
        "state",
        "cutting order saved with the drawing",
    ),
    (
        "Part.chf",
        "opaque",
        ".chf graph record and snapshot diff base",
    ),
    ("Part.scan_paths", "derived", "fly-cut scan paths"),
    ("Part.nest", "state", "nest placement"),
    ("Part.group", "state", "CGlyGroup part"),
    ("Part.array_cell", "state", "array copy index"),
    ("Part.dxf_type", "import", "DXF entity type"),
    (
        "Contour.chf",
        "opaque",
        ".chf contour record and craft snapshot",
    ),
    (
        "Contour.close_tol",
        "import",
        "closing tolerance for .chf writer",
    ),
    ("Contour.depth", "import", "nesting depth for .chf writer"),
    ("Contour.text", "import", "TEXT source of text outlines"),
    ("Craft.pwm_mode", "opaque", ".chf <PWM Control> mode"),
    ("Craft.cool_positions", "opaque", ".chf <coolPos> fractions"),
    (
        "Craft.overrides",
        "state",
        "craft values set on this part/contour",
    ),
    ("LayerParams.overrides", "state", "values set on the layer"),
    ("LayerParams.craft", "state", "layer-level craft values"),
];
