//! Controller-agnostic motion items, cut blocks, and toolpath plans.

use rslaser_model::{Arc, BBox, Point, py312_fsum};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Format-agnostic metadata value (serializes identically to JSON values).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MetaValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    List(Vec<MetaValue>),
    Map(BTreeMap<String, MetaValue>),
}

impl From<bool> for MetaValue {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}

impl From<i64> for MetaValue {
    fn from(v: i64) -> Self {
        Self::Int(v)
    }
}

impl From<f64> for MetaValue {
    fn from(v: f64) -> Self {
        Self::Float(v)
    }
}

impl From<String> for MetaValue {
    fn from(v: String) -> Self {
        Self::Str(v)
    }
}

impl From<&str> for MetaValue {
    fn from(v: &str) -> Self {
        Self::Str(v.to_string())
    }
}

fn default_true() -> bool {
    true
}

fn default_layer() -> i32 {
    1
}

/// Laser-off traverse (`G00`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rapid {
    pub start: Point,
    pub end: Point,
    #[serde(default = "default_true")]
    pub lift: bool,
}

impl Rapid {
    pub const fn new(start: Point, end: Point, lift: bool) -> Self {
        Self { start, end, lift }
    }

    #[inline]
    pub fn length(&self) -> f64 {
        self.start.dist_to(self.end)
    }
}

/// Linear cutting (or micro-joint gap when `laser == false`) move.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CutMove {
    pub start: Point,
    pub end: Point,
    pub feed: f64,
    #[serde(default = "default_layer")]
    pub layer: i32,
    #[serde(default = "default_true")]
    pub laser: bool,
}

/// Alias matching Python `rslaser.toolpath.items.CutLine`.
pub type CutLine = CutMove;

impl CutMove {
    pub const fn new(start: Point, end: Point, feed: f64, layer: i32, laser: bool) -> Self {
        Self {
            start,
            end,
            feed,
            layer,
            laser,
        }
    }

    #[inline]
    pub fn length(&self) -> f64 {
        self.start.dist_to(self.end)
    }
}

/// Circular-arc cutting move.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CutArc {
    pub start: Point,
    pub end: Point,
    pub center: Point,
    pub ccw: bool,
    pub feed: f64,
    #[serde(default = "default_layer")]
    pub layer: i32,
    #[serde(default = "default_true")]
    pub laser: bool,
}

impl CutArc {
    #[inline]
    pub fn as_arc(&self) -> Arc {
        Arc::new(self.start, self.end, self.center, self.ccw)
    }

    #[inline]
    pub fn length(&self) -> f64 {
        self.as_arc().length()
    }
}

/// B-spline cutting move retaining source control points/knots and optional flattened samples.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CutSpline {
    pub ctrl: Vec<Point>,
    pub knots: Vec<f64>,
    #[serde(default)]
    pub sampled: Vec<Point>,
    pub feed: f64,
    #[serde(default = "default_layer")]
    pub layer: i32,
    #[serde(default = "default_true")]
    pub laser: bool,
}

impl CutSpline {
    pub fn length(&self) -> f64 {
        let pts = if !self.sampled.is_empty() {
            &self.sampled
        } else {
            &self.ctrl
        };
        py312_fsum(pts.windows(2).map(|w| w[0].dist_to(w[1])))
    }
}

/// Select process layer (power/frequency/gas/height parameter set).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerChange {
    pub layer: i32,
}

/// Pierce at the current position before cutting a contour.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pierce {
    pub point: Point,
    #[serde(default = "default_layer")]
    pub layer: i32,
    #[serde(default)]
    pub time_s: f64,
    #[serde(default)]
    pub stages: Vec<BTreeMap<String, MetaValue>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaserOn {
    #[serde(default = "default_layer")]
    pub layer: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Delay {
    pub seconds: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Io {
    pub port: u8,
    pub value: bool,
}

/// Height follower (ZF) control: `enable = true` tracks cut height, `false` lifts safely.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Follow {
    pub enable: bool,
}

/// Non-motion bookkeeping marker (start/end of part/contour) for progress reporting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Marker {
    pub kind: String,
    pub part: i32,
    pub contour: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub info: Option<BTreeMap<String, MetaValue>>,
}

/// Role of a cutting move relative to contour lead-in / lead-out geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum LeadRole {
    #[default]
    None,
    In,
    Out,
}

/// Shared controller-agnostic toolpath item enum (12 variants).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum MotionItem {
    Rapid(Rapid),
    CutMove(CutMove),
    CutArc(CutArc),
    CutSpline(CutSpline),
    Pierce(Pierce),
    LaserOn(LaserOn),
    LaserOff,
    LayerChange(LayerChange),
    Delay(Delay),
    Io(Io),
    Follow(Follow),
    Marker(Marker),
}

impl MotionItem {
    #[inline]
    pub const fn is_move(&self) -> bool {
        matches!(
            self,
            MotionItem::Rapid(_)
                | MotionItem::CutMove(_)
                | MotionItem::CutArc(_)
                | MotionItem::CutSpline(_)
        )
    }

    #[inline]
    pub const fn is_cut(&self) -> bool {
        matches!(
            self,
            MotionItem::CutMove(_) | MotionItem::CutArc(_) | MotionItem::CutSpline(_)
        )
    }
}

/// One logical cutting block (typically one contour) with source indices and layer metadata.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct CutBlock {
    pub part_index: usize,
    pub contour_index: usize,
    pub layer: i32,
    pub items: Vec<MotionItem>,
}

impl CutBlock {
    pub fn new(
        part_index: usize,
        contour_index: usize,
        layer: i32,
        items: Vec<MotionItem>,
    ) -> Self {
        Self {
            part_index,
            contour_index,
            layer,
            items,
        }
    }

    pub fn rapid_length(&self) -> f64 {
        py312_fsum(self.items.iter().filter_map(|m| match m {
            MotionItem::Rapid(r) => Some(r.length()),
            _ => None,
        }))
    }

    pub fn cut_length(&self) -> f64 {
        py312_fsum(self.items.iter().filter_map(|m| match m {
            MotionItem::CutMove(l) => Some(l.length()),
            MotionItem::CutArc(a) => Some(a.length()),
            MotionItem::CutSpline(s) => Some(s.length()),
            _ => None,
        }))
    }

    pub fn bbox(&self) -> BBox {
        let mut pts = Vec::new();
        for m in &self.items {
            match m {
                MotionItem::Rapid(r) => {
                    pts.push(r.start);
                    pts.push(r.end);
                }
                MotionItem::CutMove(l) => {
                    pts.push(l.start);
                    pts.push(l.end);
                }
                MotionItem::CutArc(a) => {
                    pts.push(a.start);
                    pts.push(a.end);
                    let arc = a.as_arc();
                    let r = arc.radius();
                    let a0 = arc.start_angle();
                    let sw = arc.sweep();
                    let tau = 2.0 * std::f64::consts::PI;
                    for card in [
                        0.0,
                        std::f64::consts::FRAC_PI_2,
                        std::f64::consts::PI,
                        1.5 * std::f64::consts::PI,
                    ] {
                        let d = if sw >= 0.0 {
                            (card - a0).rem_euclid(tau)
                        } else {
                            (a0 - card).rem_euclid(tau)
                        };
                        if d <= sw.abs() + 1e-12 {
                            pts.push(Point::new(
                                arc.center.x + r * card.cos(),
                                arc.center.y + r * card.sin(),
                            ));
                        }
                    }
                }
                MotionItem::CutSpline(s) => {
                    if !s.sampled.is_empty() {
                        pts.extend_from_slice(&s.sampled);
                    } else {
                        pts.extend_from_slice(&s.ctrl);
                    }
                }
                MotionItem::Pierce(p) => pts.push(p.point),
                _ => {}
            }
        }
        BBox::from_points(pts)
    }
}

/// Complete planned toolpath consisting of ordered [`CutBlock`]s and flattened [`MotionItem`]s.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct ToolpathPlan {
    pub blocks: Vec<CutBlock>,
    pub items: Vec<MotionItem>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub meta: BTreeMap<String, MetaValue>,
}

impl ToolpathPlan {
    pub fn from_items(items: Vec<MotionItem>) -> Self {
        Self {
            blocks: Vec::new(),
            items,
            meta: BTreeMap::new(),
        }
    }

    pub fn from_blocks(blocks: Vec<CutBlock>) -> Self {
        let total = blocks.iter().map(|b| b.items.len()).sum();
        let mut items = Vec::with_capacity(total);
        for b in &blocks {
            items.extend(b.items.iter().cloned());
        }
        Self {
            blocks,
            items,
            meta: BTreeMap::new(),
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.items.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    #[inline]
    pub fn block_count(&self) -> usize {
        self.blocks.len()
    }

    pub fn total_rapid_length(&self) -> f64 {
        py312_fsum(self.items.iter().filter_map(|m| match m {
            MotionItem::Rapid(r) => Some(r.length()),
            _ => None,
        }))
    }

    pub fn total_cut_length(&self) -> f64 {
        py312_fsum(self.items.iter().filter_map(|m| match m {
            MotionItem::CutMove(l) => Some(l.length()),
            MotionItem::CutArc(a) => Some(a.length()),
            MotionItem::CutSpline(s) => Some(s.length()),
            _ => None,
        }))
    }

    pub fn bbox(&self) -> BBox {
        let mut iter = self
            .blocks
            .iter()
            .map(CutBlock::bbox)
            .filter(|b| !b.is_empty());
        let Some(first) = iter.next() else {
            return BBox::empty();
        };
        iter.fold(first, BBox::union)
    }
}
