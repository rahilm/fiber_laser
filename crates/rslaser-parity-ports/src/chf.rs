//! `.chf` document codec with `scio` raw-byte/GBK [`ScFile`] and opaque snapshot grafting.
//!
//! Ported operation-for-operation from `rebuild/rslaser/parity_ports/cadmodule/scio.py`
//! and `rebuild/rslaser/parity_ports/cadmodule/chf.py`.

use bstr::BString;
use indexmap::IndexMap;
use rslaser_geom::curves::{glyph_length, glyph_segments, segments_bbox};
use rslaser_model::{
    Arc, Contour, CoolPoint, Craft, Document, Glyph, GlyphData, LeadParams, Line, MicroJoint, Part,
    Point, RoundTripId, Segment, SegmentKey,
};
use serde::de;
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;
use std::path::Path;

pub const CURRENT_VERSION: i32 = 9;

const G_CONTOUR: i32 = 8;
const G_GROUP: i32 = 9;
const G_TEXT: i32 = 10;
const G_SCAN: i32 = 11;
const G_CONTOUREX: i32 = 12;

const GLY_POINT: i32 = 1;
const GLY_SEGMENT: i32 = 2;
const GLY_ARC: i32 = 3;
const GLY_CIRCLE: i32 = 4;
const GLY_ELLIPSE: i32 = 5;
const GLY_LWPOLY: i32 = 6;
const GLY_SPLINE: i32 = 7;

const SNAP_DOC_MAGIC: &[u8; 4] = b"CHD1";
const SNAP_PART_MAGIC: &[u8; 4] = b"CHP1";
const SNAP_CTR_MAGIC: &[u8; 4] = b"CHC1";

/// Errors emitted while parsing or serializing `.chf` files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChfError {
    Io(String),
    Format(String),
    UnsupportedVersion(i32),
}

impl std::fmt::Display for ChfError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(s) => write!(f, "chf io error: {s}"),
            Self::Format(s) => write!(f, "chf format error: {s}"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported chf version: {v}"),
        }
    }
}

impl std::error::Error for ChfError {}

#[inline]
fn norm_zero(x: f64) -> f64 {
    if x == 0.0 { 0.0 } else { x }
}

/// Raw-byte/GBK line-oriented `CSerialEng` reader/writer (`rslaser.formats.scio`).
pub mod scio {
    use super::{ChfError, norm_zero};
    use bstr::BString;

    /// Split bytes into lines matching `CSerialEng::ReadLine` (`100e7350`).
    pub fn split_lines(data: &[u8]) -> Vec<BString> {
        let mut out = Vec::new();
        let mut i = 0usize;
        let n = data.len();
        while i < n {
            let mut j = i;
            while j < n && data[j] != b'\r' && data[j] != b'\n' {
                j += 1;
            }
            out.push(BString::from(&data[i..j]));
            if j >= n {
                break;
            }
            j += 1;
            if j < n && (data[j] == b'\r' || data[j] == b'\n') {
                j += 1;
            }
            i = j;
        }
        out
    }

    /// Strip ASCII spaces and tabs matching `scio._strip_ws`.
    pub fn strip_ws(bytes: &[u8]) -> Vec<u8> {
        bytes
            .iter()
            .copied()
            .filter(|&b| b != b' ' && b != b'\t')
            .collect()
    }

    /// Format a double matching `CSerialEng::WriteDouble` (`100e7530`) with `-0.0 -> 0.0`.
    pub fn fmt_double(x: f64) -> String {
        let x = norm_zero(x);
        let a = x.abs();
        if a < 1e-10 {
            "0.0".to_string()
        } else if a < 1e-6 {
            format!("{x:12.10}")
        } else {
            format!("{x:.6}")
        }
    }

    /// Format a 2D point matching `CSerialEng::WritePoint` (`100e7680`) with `-0.0 -> 0.0`.
    pub fn fmt_point(x: f64, y: f64) -> String {
        format!("{:.6},{:.6}", norm_zero(x), norm_zero(y))
    }

    /// Decode raw GBK bytes into a UTF-8 `String` (preserving ASCII verbatim).
    pub fn decode_gbk(bytes: &[u8]) -> String {
        let (cow, _, _) = encoding_rs::GBK.decode(bytes);
        cow.into_owned()
    }

    /// Encode a UTF-8 `&str` into GBK bytes.
    pub fn encode_gbk(s: &str) -> Vec<u8> {
        let (cow, _, _) = encoding_rs::GBK.encode(s);
        cow.into_owned()
    }

    /// Raw byte-preserving `CSerialEng` line stream (`GBK` strings kept lossless).
    #[derive(Debug, Clone, PartialEq, Default)]
    pub struct ScFile {
        pub lines: Vec<BString>,
        pub cursor: usize,
        pub version: i32,
    }

    impl ScFile {
        pub fn from_bytes(data: &[u8]) -> Result<Self, ChfError> {
            let lines = split_lines(data);
            if lines.is_empty() || strip_ws(lines[0].as_slice()) != b"scFlie" {
                return Err(ChfError::Format(
                    "not an scFlie file (header line != 'scFlie')".to_string(),
                ));
            }
            Ok(Self {
                lines,
                cursor: 1,
                version: 0,
            })
        }

        pub fn new() -> Self {
            Self::default()
        }

        pub fn to_bytes(&self) -> Vec<u8> {
            let mut out = Vec::new();
            for line in &self.lines {
                out.extend_from_slice(line.as_slice());
                out.extend_from_slice(b"\r\n");
            }
            out
        }

        pub fn read_line(&mut self) -> Option<&BString> {
            let line = self.lines.get(self.cursor)?;
            self.cursor += 1;
            Some(line)
        }

        pub fn write_line(&mut self, line: &[u8]) {
            self.lines.push(BString::from(line));
        }

        pub(crate) fn raw(&mut self) -> Result<&[u8], ChfError> {
            self.read_line()
                .map(|b| b.as_slice())
                .ok_or_else(|| ChfError::Format("unexpected end of file".to_string()))
        }

        pub(crate) fn line_ascii(&mut self) -> Result<String, ChfError> {
            let pos = self.cursor + 1;
            let raw = self.raw()?;
            let stripped = strip_ws(raw);
            String::from_utf8(stripped)
                .map_err(|_| ChfError::Format(format!("line {pos}: invalid UTF-8/ASCII token")))
        }

        pub(crate) fn tag(&mut self, expected: Option<&str>) -> Result<String, ChfError> {
            let pos = self.cursor + 1;
            let raw = self.raw()?;
            let stripped = strip_ws(raw);
            let s = decode_gbk(&stripped);
            if let Some(exp) = expected {
                let exp_s = exp.replace(' ', "");
                if s != exp_s {
                    return Err(ChfError::Format(format!(
                        "line {pos}: expected {exp:?}, got {s:?}"
                    )));
                }
            }
            Ok(s)
        }

        pub(crate) fn read_int(&mut self) -> Result<i32, ChfError> {
            let pos = self.cursor + 1;
            let s = self.line_ascii()?;
            s.parse::<i32>()
                .map_err(|_| ChfError::Format(format!("line {pos}: expected int, got {s:?}")))
        }

        pub(crate) fn read_i64(&mut self) -> Result<i64, ChfError> {
            let pos = self.cursor + 1;
            let s = self.line_ascii()?;
            s.parse::<i64>()
                .map_err(|_| ChfError::Format(format!("line {pos}: expected int, got {s:?}")))
        }

        pub(crate) fn read_double(&mut self) -> Result<f64, ChfError> {
            let pos = self.cursor + 1;
            let s = self.line_ascii()?;
            s.parse::<f64>()
                .map_err(|_| ChfError::Format(format!("line {pos}: expected double, got {s:?}")))
        }

        pub(crate) fn read_bool(&mut self) -> Result<bool, ChfError> {
            let pos = self.cursor + 1;
            let s = self.line_ascii()?;
            if s != "0"
                && s != "1"
                && !s
                    .trim_start_matches('-')
                    .bytes()
                    .all(|b| b.is_ascii_digit())
            {
                return Err(ChfError::Format(format!(
                    "line {pos}: expected bool, got {s:?}"
                )));
            }
            Ok(s == "1")
        }

        pub(crate) fn read_point(&mut self) -> Result<[f64; 2], ChfError> {
            let pos = self.cursor + 1;
            let s = self.line_ascii()?;
            let (a, b) = s.split_once(',').ok_or_else(|| {
                ChfError::Format(format!("line {pos}: expected point, got {s:?}"))
            })?;
            let x = a
                .parse::<f64>()
                .map_err(|_| ChfError::Format(format!("line {pos}: bad point x {a:?}")))?;
            let y = b
                .parse::<f64>()
                .map_err(|_| ChfError::Format(format!("line {pos}: bad point y {b:?}")))?;
            Ok([x, y])
        }

        pub(crate) fn remaining_lines(&self) -> usize {
            self.lines.len().saturating_sub(self.cursor)
        }

        pub(crate) fn read_count(&mut self) -> Result<usize, ChfError> {
            let pos = self.cursor + 1;
            let n = self.read_int()?;
            if n < 0 {
                return Err(ChfError::Format(format!("line {pos}: negative count {n}")));
            }
            let n = n as usize;
            let rem = self.remaining_lines();
            if n > rem {
                return Err(ChfError::Format(format!(
                    "line {pos}: count {n} exceeds remaining {rem} lines"
                )));
            }
            Ok(n)
        }

        pub(crate) fn skip(&mut self, n: usize) -> Result<Vec<BString>, ChfError> {
            if n > self.remaining_lines() {
                return Err(ChfError::Format("unexpected end of file".to_string()));
            }
            let mut out = Vec::with_capacity(n);
            for _ in 0..n {
                out.push(BString::from(self.raw()?));
            }
            Ok(out)
        }

        pub(crate) fn write_str(&mut self, s: &str) {
            self.write_line(s.as_bytes());
        }

        pub(crate) fn write_tag_int(&mut self, prefix: &str, n: i64) {
            self.write_line(format!("{prefix}{n}").as_bytes());
        }

        pub(crate) fn write_int(&mut self, n: i32) {
            self.write_line(n.to_string().as_bytes());
        }

        pub(crate) fn write_i64(&mut self, n: i64) {
            self.write_line(n.to_string().as_bytes());
        }

        pub(crate) fn write_double(&mut self, x: f64) {
            self.write_line(fmt_double(x).as_bytes());
        }

        pub(crate) fn write_bool(&mut self, b: bool) {
            self.write_line(if b { b"1" } else { b"0" });
        }

        pub(crate) fn write_point(&mut self, p: [f64; 2]) {
            self.write_line(fmt_point(p[0], p[1]).as_bytes());
        }
    }
}

use scio::ScFile;

/// Opaque preserved `.chf` contour record and craft snapshot used for surgical edit grafting.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChfContour {
    pub raw_lines: Vec<BString>,
    pub craft_lines: Vec<BString>,
    pub segment_key: Option<SegmentKey>,
}

/// Opaque preserved `.chf` group record (`ChfGroup`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChfGroup {
    pub header_lines: Vec<BString>,
    pub footer_lines: Vec<BString>,
    pub children: Vec<ChfGraph>,
}

/// Opaque preserved `.chf` graph attached to `Part.extra["chf"]`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ChfGraph {
    Group(ChfGroup),
    Contour(ChfContour),
    Raw {
        lines: Vec<BString>,
        fields: IndexMap<String, BString>,
    },
}

// --------------------------------------------------------------------------- internal typed AST
#[derive(Debug, Clone)]
enum GlyData {
    Point([f64; 2]),
    Segment {
        start: [f64; 2],
        end: [f64; 2],
        tabs: Vec<([f64; 2], [f64; 2])>,
    },
    Arc {
        center: [f64; 2],
        radius: f64,
        a0: f64,
        a1: f64,
    },
    Circle {
        center: [f64; 2],
        radius: f64,
    },
    Ellipse {
        center: [f64; 2],
        axis: [f64; 2],
        ratio: f64,
        t0: f64,
        t1: f64,
    },
    LwPoly {
        flag: i32,
        verts: Vec<([f64; 2], f64)>,
    },
    Spline {
        u0: i64,
        u1: i64,
        ctrl: Vec<[f64; 2]>,
        knots: Vec<f64>,
    },
}

#[derive(Debug, Clone)]
struct GlyRec {
    dir: i32,
    kind: i32,
    data: GlyData,
    skipped: Vec<BString>,
}

#[derive(Debug, Clone)]
struct LeadRec {
    kind: i32,
    angle: f64,
    length: f64,
    radius: f64,
}

impl Default for LeadRec {
    fn default() -> Self {
        Self {
            kind: 0,
            angle: 90.0,
            length: 2.0,
            radius: 1.0,
        }
    }
}

#[derive(Debug, Clone)]
struct ContourRec {
    tol: f64,
    length: f64,
    bbox_min: [f64; 2],
    bbox_max: [f64; 2],
    start: [f64; 2],
    end: [f64; 2],
    glys: Vec<GlyRec>,
    seg_kind: i32,
    seg_table: Vec<(f64, bool, bool)>,
    vision: bool,
    layer: i32,
    flag88: i32,
    kerf_side: i32,
    kerf_width: f64,
    pwm_mode: i32,
    pwm_pairs: Vec<(f64, f64)>,
    pwm_switch: Vec<f64>,
    start_param: f64,
    overcut: f64,
    lead_in: LeadRec,
    lead_corner: bool,
    lead_out: LeadRec,
    cool_pos: Vec<f64>,
    skipped_glyphs: Vec<BString>,
    skipped_crafts: Vec<BString>,
}

impl Default for ContourRec {
    fn default() -> Self {
        Self {
            tol: 0.01,
            length: 0.0,
            bbox_min: [0.0, 0.0],
            bbox_max: [0.0, 0.0],
            start: [0.0, 0.0],
            end: [0.0, 0.0],
            glys: Vec::new(),
            seg_kind: 0,
            seg_table: Vec::new(),
            vision: false,
            layer: 0,
            flag88: 1,
            kerf_side: -1,
            kerf_width: 0.0,
            pwm_mode: 1,
            pwm_pairs: Vec::new(),
            pwm_switch: Vec::new(),
            start_param: 0.0,
            overcut: 0.0,
            lead_in: LeadRec::default(),
            lead_corner: false,
            lead_out: LeadRec::default(),
            cool_pos: Vec::new(),
            skipped_glyphs: Vec::new(),
            skipped_crafts: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default)]
struct GroupRec {
    length: f64,
    bbox_min: [f64; 2],
    bbox_max: [f64; 2],
    start: [f64; 2],
    end: [f64; 2],
    elems: Vec<ContourRec>,
    layer: i32,
    flag88: i32,
    skipped: Vec<BString>,
}

#[derive(Debug, Clone)]
enum LinkEnd {
    Point([f64; 2]),
    Raw(BString),
}

#[derive(Debug, Clone)]
struct LinkRec {
    a: i32,
    b: i32,
    d08: f64,
    d10: f64,
    d38: f64,
    d40: f64,
    p18: LinkEnd,
    p28: LinkEnd,
}

#[derive(Debug, Clone)]
enum FullGraph {
    Contour(ContourRec),
    Group(GroupRec),
    Text {
        pos: [f64; 2],
        v140: f64,
        v148: f64,
        v150: f64,
        text: BString,
        font: BString,
        p108: f64,
        p110: f64,
        p118: f64,
        group: Option<GroupRec>,
        layer: i32,
        flag88: i32,
        skipped: Vec<BString>,
    },
    Scan {
        group: GroupRec,
        paths: Vec<ContourRec>,
        e0: i32,
        skipped: Vec<BString>,
    },
    ContourEx {
        group: GroupRec,
        links: Vec<LinkRec>,
    },
}

impl FullGraph {
    fn type_code(&self) -> i32 {
        match self {
            FullGraph::Contour(_) => G_CONTOUR,
            FullGraph::Group(_) => G_GROUP,
            FullGraph::Text { .. } => G_TEXT,
            FullGraph::Scan { .. } => G_SCAN,
            FullGraph::ContourEx { .. } => G_CONTOUREX,
        }
    }

    fn name(&self) -> &'static str {
        match self {
            FullGraph::Contour(_) => "contour",
            FullGraph::Group(_) => "group",
            FullGraph::Text { .. } => "text",
            FullGraph::Scan { .. } => "scan",
            FullGraph::ContourEx { .. } => "contourex",
        }
    }

    fn contours(&self) -> &[ContourRec] {
        match self {
            FullGraph::Contour(c) => std::slice::from_ref(c),
            FullGraph::Group(g) => &g.elems,
            FullGraph::Scan { group, .. } => &group.elems,
            FullGraph::ContourEx { group, .. } => &group.elems,
            FullGraph::Text { group, .. } => group.as_ref().map_or(&[], |g| g.elems.as_slice()),
        }
    }

    fn contours_mut(&mut self) -> Vec<&mut ContourRec> {
        match self {
            FullGraph::Contour(c) => vec![c],
            FullGraph::Group(g) => g.elems.iter_mut().collect(),
            FullGraph::Scan { group, .. } => group.elems.iter_mut().collect(),
            FullGraph::ContourEx { group, .. } => group.elems.iter_mut().collect(),
            FullGraph::Text { group, .. } => match group {
                Some(g) => g.elems.iter_mut().collect(),
                None => Vec::new(),
            },
        }
    }

    fn layer(&self) -> i32 {
        match self {
            FullGraph::Contour(c) => c.layer,
            FullGraph::Group(g) => g.layer,
            FullGraph::Scan { group, .. } => group.layer,
            FullGraph::ContourEx { group, .. } => group.layer,
            FullGraph::Text { group, layer, .. } => group.as_ref().map_or(*layer, |g| g.layer),
        }
    }

    fn set_layer(&mut self, l: i32) {
        match self {
            FullGraph::Contour(c) => c.layer = l,
            FullGraph::Group(g) => g.layer = l,
            FullGraph::Scan { group, .. } => group.layer = l,
            FullGraph::ContourEx { group, .. } => group.layer = l,
            FullGraph::Text { group, layer, .. } => {
                *layer = l;
                if let Some(g) = group {
                    g.layer = l;
                }
            }
        }
    }

    fn set_contours(&mut self, cs: Vec<ContourRec>) {
        match self {
            FullGraph::Contour(c) => {
                if cs.len() > 1 {
                    let mut grp = GroupRec {
                        elems: cs,
                        layer: c.layer,
                        flag88: c.flag88,
                        ..Default::default()
                    };
                    refresh_group(&mut grp);
                    *self = FullGraph::Group(grp);
                } else if let Some(first) = cs.into_iter().next() {
                    *c = first;
                }
            }
            FullGraph::Group(g) => {
                g.elems = cs;
                refresh_group(g);
            }
            FullGraph::Scan { group, .. } => {
                group.elems = cs;
                refresh_group(group);
            }
            FullGraph::ContourEx { group, .. } => {
                group.elems = cs;
                refresh_group(group);
            }
            FullGraph::Text { group, .. } => {
                if let Some(g) = group {
                    g.elems = cs;
                    refresh_group(g);
                }
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
struct DocMeta {
    graphs_skipped: Vec<BString>,
    vision_graphs: Vec<i32>,
    rotated: bool,
    rotate_angle: f64,
    rotate_center: [f64; 2],
    rotate_offset: [f64; 2],
}

#[derive(Debug, Clone, PartialEq)]
struct CraftSnapshot {
    layer: i32,
    kerf_comp: i32,
    kerf_width: f64,
    lead_in: LeadParams,
    lead_out: LeadParams,
    micro_joints: Vec<MicroJoint>,
    cool_points: Vec<CoolPoint>,
    start_param: Option<f64>,
    overcut: Option<f64>,
}

impl CraftSnapshot {
    fn from_craft(cr: &Craft) -> Self {
        Self {
            layer: cr.layer,
            kerf_comp: cr.kerf_comp,
            kerf_width: cr.kerf_width,
            lead_in: cr.lead_in,
            lead_out: cr.lead_out,
            micro_joints: cr.micro_joints.clone(),
            cool_points: cr.cool_points.clone(),
            start_param: cr.start_param,
            overcut: cr.overcut,
        }
    }
}

struct PartSnapshot {
    graph: FullGraph,
    craft: CraftSnapshot,
    seg_keys: Vec<SegmentKey>,
}

#[inline]
fn old_ver(v: i32) -> bool {
    (2..=4).contains(&v)
}

// --------------------------------------------------------------------------- binary snapshot codec
struct BinW(Vec<u8>);
impl BinW {
    fn new(magic: &[u8; 4]) -> Self {
        Self(magic.to_vec())
    }
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn bool(&mut self, v: bool) {
        self.u8(u8::from(v));
    }
    fn i32(&mut self, v: i32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i64(&mut self, v: i64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn f64(&mut self, v: f64) {
        self.0.extend_from_slice(&v.to_bits().to_le_bytes());
    }
    fn pt(&mut self, p: [f64; 2]) {
        self.f64(p[0]);
        self.f64(p[1]);
    }
    fn bytes(&mut self, b: &[u8]) {
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
    }
    fn lines(&mut self, ls: &[BString]) {
        self.u32(ls.len() as u32);
        for l in ls {
            self.bytes(l.as_slice());
        }
    }
    fn opt_f64(&mut self, v: Option<f64>) {
        self.bool(v.is_some());
        if let Some(x) = v {
            self.f64(x);
        }
    }
}

struct BinR<'a> {
    data: &'a [u8],
    pos: usize,
}
impl<'a> BinR<'a> {
    fn new(data: &'a [u8], magic: &[u8; 4]) -> Option<Self> {
        if data.len() < 4 || &data[..4] != magic {
            return None;
        }
        Some(Self { data, pos: 4 })
    }
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        if self.pos + N > self.data.len() {
            return None;
        }
        let mut arr = [0u8; N];
        arr.copy_from_slice(&self.data[self.pos..self.pos + N]);
        self.pos += N;
        Some(arr)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take::<1>()?[0])
    }
    fn bool(&mut self) -> Option<bool> {
        Some(self.u8()? != 0)
    }
    fn i32(&mut self) -> Option<i32> {
        Some(i32::from_le_bytes(self.take::<4>()?))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take::<4>()?))
    }
    fn i64(&mut self) -> Option<i64> {
        Some(i64::from_le_bytes(self.take::<8>()?))
    }
    fn f64(&mut self) -> Option<f64> {
        Some(f64::from_bits(u64::from_le_bytes(self.take::<8>()?)))
    }
    fn pt(&mut self) -> Option<[f64; 2]> {
        Some([self.f64()?, self.f64()?])
    }
    fn read_cap(&mut self, elem_min_bytes: usize) -> Option<usize> {
        let n = self.u32()? as usize;
        let rem = self.data.len().saturating_sub(self.pos);
        if n > rem / elem_min_bytes.max(1) {
            return None;
        }
        Some(n)
    }
    fn bytes(&mut self) -> Option<BString> {
        let len = self.u32()? as usize;
        if len > self.data.len().saturating_sub(self.pos) {
            return None;
        }
        let out = BString::from(&self.data[self.pos..self.pos + len]);
        self.pos += len;
        Some(out)
    }
    fn lines(&mut self) -> Option<Vec<BString>> {
        let n = self.read_cap(4)?;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(self.bytes()?);
        }
        Some(out)
    }
    fn opt_f64(&mut self) -> Option<Option<f64>> {
        if self.bool()? {
            Some(Some(self.f64()?))
        } else {
            Some(None)
        }
    }
}

fn enc_gly(w: &mut BinW, g: &GlyRec) {
    w.i32(g.dir);
    w.i32(g.kind);
    match &g.data {
        GlyData::Point(p) => w.pt(*p),
        GlyData::Segment { start, end, tabs } => {
            w.pt(*start);
            w.pt(*end);
            w.u32(tabs.len() as u32);
            for (a, b) in tabs {
                w.pt(*a);
                w.pt(*b);
            }
        }
        GlyData::Arc {
            center,
            radius,
            a0,
            a1,
        } => {
            w.pt(*center);
            w.f64(*radius);
            w.f64(*a0);
            w.f64(*a1);
        }
        GlyData::Circle { center, radius } => {
            w.pt(*center);
            w.f64(*radius);
        }
        GlyData::Ellipse {
            center,
            axis,
            ratio,
            t0,
            t1,
        } => {
            w.pt(*center);
            w.pt(*axis);
            w.f64(*ratio);
            w.f64(*t0);
            w.f64(*t1);
        }
        GlyData::LwPoly { flag, verts } => {
            w.i32(*flag);
            w.u32(verts.len() as u32);
            for (p, b) in verts {
                w.pt(*p);
                w.f64(*b);
            }
        }
        GlyData::Spline {
            u0,
            u1,
            ctrl,
            knots,
        } => {
            w.i64(*u0);
            w.i64(*u1);
            w.u32(ctrl.len() as u32);
            for p in ctrl {
                w.pt(*p);
            }
            w.u32(knots.len() as u32);
            for k in knots {
                w.f64(*k);
            }
        }
    }
    w.lines(&g.skipped);
}

fn dec_gly(r: &mut BinR<'_>) -> Option<GlyRec> {
    let dir = r.i32()?;
    let kind = r.i32()?;
    let data = match kind {
        GLY_POINT => GlyData::Point(r.pt()?),
        GLY_SEGMENT => {
            let start = r.pt()?;
            let end = r.pt()?;
            let n = r.read_cap(32)?;
            let mut tabs = Vec::with_capacity(n);
            for _ in 0..n {
                tabs.push((r.pt()?, r.pt()?));
            }
            GlyData::Segment { start, end, tabs }
        }
        GLY_ARC => GlyData::Arc {
            center: r.pt()?,
            radius: r.f64()?,
            a0: r.f64()?,
            a1: r.f64()?,
        },
        GLY_CIRCLE => GlyData::Circle {
            center: r.pt()?,
            radius: r.f64()?,
        },
        GLY_ELLIPSE => GlyData::Ellipse {
            center: r.pt()?,
            axis: r.pt()?,
            ratio: r.f64()?,
            t0: r.f64()?,
            t1: r.f64()?,
        },
        GLY_LWPOLY => {
            let flag = r.i32()?;
            let n = r.read_cap(24)?;
            let mut verts = Vec::with_capacity(n);
            for _ in 0..n {
                verts.push((r.pt()?, r.f64()?));
            }
            GlyData::LwPoly { flag, verts }
        }
        GLY_SPLINE => {
            let u0 = r.i64()?;
            let u1 = r.i64()?;
            let nc = r.read_cap(16)?;
            let mut ctrl = Vec::with_capacity(nc);
            for _ in 0..nc {
                ctrl.push(r.pt()?);
            }
            let nk = r.read_cap(8)?;
            let mut knots = Vec::with_capacity(nk);
            for _ in 0..nk {
                knots.push(r.f64()?);
            }
            GlyData::Spline {
                u0,
                u1,
                ctrl,
                knots,
            }
        }
        _ => return None,
    };
    let skipped = r.lines()?;
    Some(GlyRec {
        dir,
        kind,
        data,
        skipped,
    })
}

fn enc_contour(w: &mut BinW, c: &ContourRec) {
    w.f64(c.tol);
    w.f64(c.length);
    w.pt(c.bbox_min);
    w.pt(c.bbox_max);
    w.pt(c.start);
    w.pt(c.end);
    w.u32(c.glys.len() as u32);
    for g in &c.glys {
        enc_gly(w, g);
    }
    w.i32(c.seg_kind);
    w.u32(c.seg_table.len() as u32);
    for &(l, a, b) in &c.seg_table {
        w.f64(l);
        w.bool(a);
        w.bool(b);
    }
    w.bool(c.vision);
    w.i32(c.layer);
    w.i32(c.flag88);
    w.i32(c.kerf_side);
    w.f64(c.kerf_width);
    w.i32(c.pwm_mode);
    w.u32(c.pwm_pairs.len() as u32);
    for &(a, b) in &c.pwm_pairs {
        w.f64(a);
        w.f64(b);
    }
    w.u32(c.pwm_switch.len() as u32);
    for &x in &c.pwm_switch {
        w.f64(x);
    }
    w.f64(c.start_param);
    w.f64(c.overcut);
    for l in [&c.lead_in, &c.lead_out] {
        w.i32(l.kind);
        w.f64(l.angle);
        w.f64(l.length);
        w.f64(l.radius);
    }
    w.bool(c.lead_corner);
    w.u32(c.cool_pos.len() as u32);
    for &x in &c.cool_pos {
        w.f64(x);
    }
    w.lines(&c.skipped_glyphs);
    w.lines(&c.skipped_crafts);
}

fn dec_contour(r: &mut BinR<'_>) -> Option<ContourRec> {
    let tol = r.f64()?;
    let length = r.f64()?;
    let bbox_min = r.pt()?;
    let bbox_max = r.pt()?;
    let start = r.pt()?;
    let end = r.pt()?;
    let ng = r.read_cap(12)?;
    let mut glys = Vec::with_capacity(ng);
    for _ in 0..ng {
        glys.push(dec_gly(r)?);
    }
    let seg_kind = r.i32()?;
    let ns = r.read_cap(10)?;
    let mut seg_table = Vec::with_capacity(ns);
    for _ in 0..ns {
        seg_table.push((r.f64()?, r.bool()?, r.bool()?));
    }
    let vision = r.bool()?;
    let layer = r.i32()?;
    let flag88 = r.i32()?;
    let kerf_side = r.i32()?;
    let kerf_width = r.f64()?;
    let pwm_mode = r.i32()?;
    let np = r.read_cap(16)?;
    let mut pwm_pairs = Vec::with_capacity(np);
    for _ in 0..np {
        pwm_pairs.push((r.f64()?, r.f64()?));
    }
    let nw = r.read_cap(8)?;
    let mut pwm_switch = Vec::with_capacity(nw);
    for _ in 0..nw {
        pwm_switch.push(r.f64()?);
    }
    let start_param = r.f64()?;
    let overcut = r.f64()?;
    let lead_in = LeadRec {
        kind: r.i32()?,
        angle: r.f64()?,
        length: r.f64()?,
        radius: r.f64()?,
    };
    let lead_out = LeadRec {
        kind: r.i32()?,
        angle: r.f64()?,
        length: r.f64()?,
        radius: r.f64()?,
    };
    let lead_corner = r.bool()?;
    let nc = r.read_cap(8)?;
    let mut cool_pos = Vec::with_capacity(nc);
    for _ in 0..nc {
        cool_pos.push(r.f64()?);
    }
    let skipped_glyphs = r.lines()?;
    let skipped_crafts = r.lines()?;
    Some(ContourRec {
        tol,
        length,
        bbox_min,
        bbox_max,
        start,
        end,
        glys,
        seg_kind,
        seg_table,
        vision,
        layer,
        flag88,
        kerf_side,
        kerf_width,
        pwm_mode,
        pwm_pairs,
        pwm_switch,
        start_param,
        overcut,
        lead_in,
        lead_corner,
        lead_out,
        cool_pos,
        skipped_glyphs,
        skipped_crafts,
    })
}

fn enc_group(w: &mut BinW, g: &GroupRec) {
    w.f64(g.length);
    w.pt(g.bbox_min);
    w.pt(g.bbox_max);
    w.pt(g.start);
    w.pt(g.end);
    w.u32(g.elems.len() as u32);
    for e in &g.elems {
        enc_contour(w, e);
    }
    w.i32(g.layer);
    w.i32(g.flag88);
    w.lines(&g.skipped);
}

fn dec_group(r: &mut BinR<'_>) -> Option<GroupRec> {
    let length = r.f64()?;
    let bbox_min = r.pt()?;
    let bbox_max = r.pt()?;
    let start = r.pt()?;
    let end = r.pt()?;
    let n = r.read_cap(64)?;
    let mut elems = Vec::with_capacity(n);
    for _ in 0..n {
        elems.push(dec_contour(r)?);
    }
    let layer = r.i32()?;
    let flag88 = r.i32()?;
    let skipped = r.lines()?;
    Some(GroupRec {
        length,
        bbox_min,
        bbox_max,
        start,
        end,
        elems,
        layer,
        flag88,
        skipped,
    })
}

fn enc_graph(w: &mut BinW, g: &FullGraph) {
    w.i32(g.type_code());
    match g {
        FullGraph::Contour(c) => enc_contour(w, c),
        FullGraph::Group(gr) => enc_group(w, gr),
        FullGraph::Text {
            pos,
            v140,
            v148,
            v150,
            text,
            font,
            p108,
            p110,
            p118,
            group,
            layer,
            flag88,
            skipped,
        } => {
            w.pt(*pos);
            w.f64(*v140);
            w.f64(*v148);
            w.f64(*v150);
            w.bytes(text.as_slice());
            w.bytes(font.as_slice());
            w.f64(*p108);
            w.f64(*p110);
            w.f64(*p118);
            w.bool(group.is_some());
            if let Some(gr) = group {
                enc_group(w, gr);
            }
            w.i32(*layer);
            w.i32(*flag88);
            w.lines(skipped);
        }
        FullGraph::Scan {
            group,
            paths,
            e0,
            skipped,
        } => {
            enc_group(w, group);
            w.u32(paths.len() as u32);
            for p in paths {
                enc_contour(w, p);
            }
            w.i32(*e0);
            w.lines(skipped);
        }
        FullGraph::ContourEx { group, links } => {
            enc_group(w, group);
            w.u32(links.len() as u32);
            for lk in links {
                w.i32(lk.a);
                w.i32(lk.b);
                w.f64(lk.d08);
                w.f64(lk.d10);
                w.f64(lk.d38);
                w.f64(lk.d40);
                for end in [&lk.p18, &lk.p28] {
                    match end {
                        LinkEnd::Point(p) => {
                            w.u8(1);
                            w.pt(*p);
                        }
                        LinkEnd::Raw(b) => {
                            w.u8(0);
                            w.bytes(b.as_slice());
                        }
                    }
                }
            }
        }
    }
}

fn dec_graph(r: &mut BinR<'_>) -> Option<FullGraph> {
    let ty = r.i32()?;
    match ty {
        G_CONTOUR => Some(FullGraph::Contour(dec_contour(r)?)),
        G_GROUP => Some(FullGraph::Group(dec_group(r)?)),
        G_TEXT => {
            let pos = r.pt()?;
            let v140 = r.f64()?;
            let v148 = r.f64()?;
            let v150 = r.f64()?;
            let text = r.bytes()?;
            let font = r.bytes()?;
            let p108 = r.f64()?;
            let p110 = r.f64()?;
            let p118 = r.f64()?;
            let group = if r.bool()? { Some(dec_group(r)?) } else { None };
            let layer = r.i32()?;
            let flag88 = r.i32()?;
            let skipped = r.lines()?;
            Some(FullGraph::Text {
                pos,
                v140,
                v148,
                v150,
                text,
                font,
                p108,
                p110,
                p118,
                group,
                layer,
                flag88,
                skipped,
            })
        }
        G_SCAN => {
            let group = dec_group(r)?;
            let np = r.read_cap(64)?;
            let mut paths = Vec::with_capacity(np);
            for _ in 0..np {
                paths.push(dec_contour(r)?);
            }
            let e0 = r.i32()?;
            let skipped = r.lines()?;
            Some(FullGraph::Scan {
                group,
                paths,
                e0,
                skipped,
            })
        }
        G_CONTOUREX => {
            let group = dec_group(r)?;
            let nl = r.read_cap(40)?;
            let mut links = Vec::with_capacity(nl);
            for _ in 0..nl {
                let a = r.i32()?;
                let b = r.i32()?;
                let d08 = r.f64()?;
                let d10 = r.f64()?;
                let d38 = r.f64()?;
                let d40 = r.f64()?;
                let p18 = if r.u8()? == 1 {
                    LinkEnd::Point(r.pt()?)
                } else {
                    LinkEnd::Raw(r.bytes()?)
                };
                let p28 = if r.u8()? == 1 {
                    LinkEnd::Point(r.pt()?)
                } else {
                    LinkEnd::Raw(r.bytes()?)
                };
                links.push(LinkRec {
                    a,
                    b,
                    d08,
                    d10,
                    d38,
                    d40,
                    p18,
                    p28,
                });
            }
            Some(FullGraph::ContourEx { group, links })
        }
        _ => None,
    }
}

fn enc_craft_snap(w: &mut BinW, cr: &CraftSnapshot) {
    w.i32(cr.layer);
    w.i32(cr.kerf_comp);
    w.f64(cr.kerf_width);
    for l in [cr.lead_in, cr.lead_out] {
        w.i32(l.kind);
        w.f64(l.angle_deg);
        w.f64(l.length);
        w.f64(l.radius);
        w.bool(l.at_corner);
    }
    w.u32(cr.micro_joints.len() as u32);
    for j in &cr.micro_joints {
        w.f64(j.position);
        w.f64(j.width);
    }
    w.u32(cr.cool_points.len() as u32);
    for cp in &cr.cool_points {
        match *cp {
            CoolPoint::ArcLength(s) => {
                w.u8(0);
                w.f64(s);
            }
            CoolPoint::Point(p) => {
                w.u8(1);
                w.pt([p.x, p.y]);
            }
        }
    }
    w.opt_f64(cr.start_param);
    w.opt_f64(cr.overcut);
}

fn dec_craft_snap(r: &mut BinR<'_>) -> Option<CraftSnapshot> {
    let layer = r.i32()?;
    let kerf_comp = r.i32()?;
    let kerf_width = r.f64()?;
    let lead_in = LeadParams {
        kind: r.i32()?,
        angle_deg: r.f64()?,
        length: r.f64()?,
        radius: r.f64()?,
        at_corner: r.bool()?,
    };
    let lead_out = LeadParams {
        kind: r.i32()?,
        angle_deg: r.f64()?,
        length: r.f64()?,
        radius: r.f64()?,
        at_corner: r.bool()?,
    };
    let nj = r.read_cap(16)?;
    let mut micro_joints = Vec::with_capacity(nj);
    for _ in 0..nj {
        micro_joints.push(MicroJoint::new(r.f64()?, r.f64()?));
    }
    let nc = r.read_cap(9)?;
    let mut cool_points = Vec::with_capacity(nc);
    for _ in 0..nc {
        if r.u8()? == 0 {
            cool_points.push(CoolPoint::ArcLength(r.f64()?));
        } else {
            let p = r.pt()?;
            cool_points.push(CoolPoint::Point(Point::new(p[0], p[1])));
        }
    }
    let start_param = r.opt_f64()?;
    let overcut = r.opt_f64()?;
    Some(CraftSnapshot {
        layer,
        kerf_comp,
        kerf_width,
        lead_in,
        lead_out,
        micro_joints,
        cool_points,
        start_param,
        overcut,
    })
}

fn enc_seg_key(w: &mut BinW, key: &SegmentKey) {
    w.u32(key.0.len() as u32);
    for fp in &key.0 {
        match *fp {
            rslaser_model::SegmentFingerprint::Line { start, end } => {
                w.u8(0);
                w.pt([start.x, start.y]);
                w.pt([end.x, end.y]);
            }
            rslaser_model::SegmentFingerprint::Arc {
                start,
                end,
                center,
                ccw,
            } => {
                w.u8(1);
                w.pt([start.x, start.y]);
                w.pt([end.x, end.y]);
                w.pt([center.x, center.y]);
                w.bool(ccw);
            }
        }
    }
}

fn dec_seg_key(r: &mut BinR<'_>) -> Option<SegmentKey> {
    let n = r.read_cap(33)?;
    let mut items = Vec::with_capacity(n);
    for _ in 0..n {
        if r.u8()? == 0 {
            let s = r.pt()?;
            let e = r.pt()?;
            items.push(rslaser_model::SegmentFingerprint::Line {
                start: Point::new(s[0], s[1]),
                end: Point::new(e[0], e[1]),
            });
        } else {
            let s = r.pt()?;
            let e = r.pt()?;
            let c = r.pt()?;
            let ccw = r.bool()?;
            items.push(rslaser_model::SegmentFingerprint::Arc {
                start: Point::new(s[0], s[1]),
                end: Point::new(e[0], e[1]),
                center: Point::new(c[0], c[1]),
                ccw,
            });
        }
    }
    Some(SegmentKey(items))
}

fn encode_doc_meta(meta: &DocMeta) -> Vec<u8> {
    let mut w = BinW::new(SNAP_DOC_MAGIC);
    w.lines(&meta.graphs_skipped);
    w.u32(meta.vision_graphs.len() as u32);
    for &x in &meta.vision_graphs {
        w.i32(x);
    }
    w.bool(meta.rotated);
    w.f64(meta.rotate_angle);
    w.pt(meta.rotate_center);
    w.pt(meta.rotate_offset);
    w.0
}

fn decode_doc_meta(bytes: &[u8]) -> Option<DocMeta> {
    let mut r = BinR::new(bytes, SNAP_DOC_MAGIC)?;
    let graphs_skipped = r.lines()?;
    let nv = r.read_cap(4)?;
    let mut vision_graphs = Vec::with_capacity(nv);
    for _ in 0..nv {
        vision_graphs.push(r.i32()?);
    }
    let rotated = r.bool()?;
    let rotate_angle = r.f64()?;
    let rotate_center = r.pt()?;
    let rotate_offset = r.pt()?;
    Some(DocMeta {
        graphs_skipped,
        vision_graphs,
        rotated,
        rotate_angle,
        rotate_center,
        rotate_offset,
    })
}

fn encode_part_snap(snap: &PartSnapshot) -> Vec<u8> {
    let mut w = BinW::new(SNAP_PART_MAGIC);
    enc_graph(&mut w, &snap.graph);
    enc_craft_snap(&mut w, &snap.craft);
    w.u32(snap.seg_keys.len() as u32);
    for sk in &snap.seg_keys {
        enc_seg_key(&mut w, sk);
    }
    w.0
}

fn decode_part_snap(bytes: &[u8]) -> Option<PartSnapshot> {
    let mut r = BinR::new(bytes, SNAP_PART_MAGIC)?;
    let graph = dec_graph(&mut r)?;
    let craft = dec_craft_snap(&mut r)?;
    let nk = r.read_cap(4)?;
    let mut seg_keys = Vec::with_capacity(nk);
    for _ in 0..nk {
        seg_keys.push(dec_seg_key(&mut r)?);
    }
    Some(PartSnapshot {
        graph,
        craft,
        seg_keys,
    })
}

fn encode_ctr_snap(c: &ContourRec) -> Vec<u8> {
    let mut w = BinW::new(SNAP_CTR_MAGIC);
    enc_contour(&mut w, c);
    w.0
}

fn decode_ctr_snap(bytes: &[u8]) -> Option<ContourRec> {
    let mut r = BinR::new(bytes, SNAP_CTR_MAGIC)?;
    dec_contour(&mut r)
}

// --------------------------------------------------------------------------- minimal serde marker inserter
#[derive(Debug)]
struct UnitErr;
impl std::fmt::Display for UnitErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("marker serde error")
    }
}
impl std::error::Error for UnitErr {}
impl serde::ser::Error for UnitErr {
    fn custom<T: std::fmt::Display>(_msg: T) -> Self {
        UnitErr
    }
}
impl de::Error for UnitErr {
    fn custom<T: std::fmt::Display>(_msg: T) -> Self {
        UnitErr
    }
}

struct U64De(u64);
impl<'de> de::Deserializer<'de> for U64De {
    type Error = UnitErr;
    fn deserialize_any<V: de::Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        visitor.visit_u64(self.0)
    }
    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf
        option unit unit_struct newtype_struct seq tuple tuple_struct map struct enum identifier
        ignored_any
    }
}

fn insert_rt_marker<V: de::DeserializeOwned>(
    map: &mut IndexMap<String, V>,
    key: &str,
    id: RoundTripId,
) {
    if let Ok(v) = V::deserialize(U64De(id.0)) {
        map.insert(key.to_string(), v);
    }
}

fn read_rt_marker<V: Serialize>(map: &IndexMap<String, V>, key: &str) -> Option<RoundTripId> {
    let v = map.get(key)?;
    struct U64Ser;
    impl serde::ser::Serializer for U64Ser {
        type Ok = u64;
        type Error = UnitErr;
        type SerializeSeq = serde::ser::Impossible<u64, UnitErr>;
        type SerializeTuple = serde::ser::Impossible<u64, UnitErr>;
        type SerializeTupleStruct = serde::ser::Impossible<u64, UnitErr>;
        type SerializeTupleVariant = serde::ser::Impossible<u64, UnitErr>;
        type SerializeMap = serde::ser::Impossible<u64, UnitErr>;
        type SerializeStruct = serde::ser::Impossible<u64, UnitErr>;
        type SerializeStructVariant = serde::ser::Impossible<u64, UnitErr>;
        fn serialize_bool(self, _: bool) -> Result<u64, UnitErr> {
            Err(UnitErr)
        }
        fn serialize_i8(self, v: i8) -> Result<u64, UnitErr> {
            Ok(v as u64)
        }
        fn serialize_i16(self, v: i16) -> Result<u64, UnitErr> {
            Ok(v as u64)
        }
        fn serialize_i32(self, v: i32) -> Result<u64, UnitErr> {
            Ok(v as u64)
        }
        fn serialize_i64(self, v: i64) -> Result<u64, UnitErr> {
            Ok(v as u64)
        }
        fn serialize_u8(self, v: u8) -> Result<u64, UnitErr> {
            Ok(v as u64)
        }
        fn serialize_u16(self, v: u16) -> Result<u64, UnitErr> {
            Ok(v as u64)
        }
        fn serialize_u32(self, v: u32) -> Result<u64, UnitErr> {
            Ok(v as u64)
        }
        fn serialize_u64(self, v: u64) -> Result<u64, UnitErr> {
            Ok(v)
        }
        fn serialize_f32(self, _: f32) -> Result<u64, UnitErr> {
            Err(UnitErr)
        }
        fn serialize_f64(self, _: f64) -> Result<u64, UnitErr> {
            Err(UnitErr)
        }
        fn serialize_char(self, _: char) -> Result<u64, UnitErr> {
            Err(UnitErr)
        }
        fn serialize_str(self, _: &str) -> Result<u64, UnitErr> {
            Err(UnitErr)
        }
        fn serialize_bytes(self, _: &[u8]) -> Result<u64, UnitErr> {
            Err(UnitErr)
        }
        fn serialize_none(self) -> Result<u64, UnitErr> {
            Err(UnitErr)
        }
        fn serialize_some<T: ?Sized + Serialize>(self, v: &T) -> Result<u64, UnitErr> {
            v.serialize(self)
        }
        fn serialize_unit(self) -> Result<u64, UnitErr> {
            Err(UnitErr)
        }
        fn serialize_unit_struct(self, _: &'static str) -> Result<u64, UnitErr> {
            Err(UnitErr)
        }
        fn serialize_unit_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
        ) -> Result<u64, UnitErr> {
            Err(UnitErr)
        }
        fn serialize_newtype_struct<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            v: &T,
        ) -> Result<u64, UnitErr> {
            v.serialize(self)
        }
        fn serialize_newtype_variant<T: ?Sized + Serialize>(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            v: &T,
        ) -> Result<u64, UnitErr> {
            v.serialize(self)
        }
        fn serialize_seq(self, _: Option<usize>) -> Result<Self::SerializeSeq, UnitErr> {
            Err(UnitErr)
        }
        fn serialize_tuple(self, _: usize) -> Result<Self::SerializeTuple, UnitErr> {
            Err(UnitErr)
        }
        fn serialize_tuple_struct(
            self,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeTupleStruct, UnitErr> {
            Err(UnitErr)
        }
        fn serialize_tuple_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeTupleVariant, UnitErr> {
            Err(UnitErr)
        }
        fn serialize_map(self, _: Option<usize>) -> Result<Self::SerializeMap, UnitErr> {
            Err(UnitErr)
        }
        fn serialize_struct(
            self,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeStruct, UnitErr> {
            Err(UnitErr)
        }
        fn serialize_struct_variant(
            self,
            _: &'static str,
            _: u32,
            _: &'static str,
            _: usize,
        ) -> Result<Self::SerializeStructVariant, UnitErr> {
            Err(UnitErr)
        }
    }
    v.serialize(U64Ser).ok().map(RoundTripId)
}

// --------------------------------------------------------------------------- .chf reader
fn read_gly(r: &mut ScFile, kind: i32, v: i32) -> Result<GlyData, ChfError> {
    match kind {
        GLY_POINT => Ok(GlyData::Point(r.read_point()?)),
        GLY_SEGMENT => {
            let start = r.read_point()?;
            let end = r.read_point()?;
            let mut tabs = Vec::new();
            if v > 6 {
                let n = r.read_count()?;
                for _ in 0..n {
                    tabs.push((r.read_point()?, r.read_point()?));
                }
            }
            Ok(GlyData::Segment { start, end, tabs })
        }
        GLY_ARC => Ok(GlyData::Arc {
            center: r.read_point()?,
            radius: r.read_double()?,
            a0: r.read_double()?,
            a1: r.read_double()?,
        }),
        GLY_CIRCLE => Ok(GlyData::Circle {
            center: r.read_point()?,
            radius: r.read_double()?,
        }),
        GLY_ELLIPSE => Ok(GlyData::Ellipse {
            center: r.read_point()?,
            axis: r.read_point()?,
            ratio: r.read_double()?,
            t0: r.read_double()?,
            t1: r.read_double()?,
        }),
        GLY_LWPOLY => {
            let flag = r.read_int()?;
            let n = r.read_count()?;
            let mut verts = Vec::with_capacity(n);
            for _ in 0..n {
                verts.push((r.read_point()?, r.read_double()?));
            }
            Ok(GlyData::LwPoly { flag, verts })
        }
        GLY_SPLINE => {
            let u0 = r.read_i64()?;
            let u1 = r.read_i64()?;
            let n = r.read_count()?;
            let mut ctrl = Vec::with_capacity(n);
            for _ in 0..n {
                ctrl.push(r.read_point()?);
            }
            let m = r.read_count()?;
            let mut knots = Vec::with_capacity(m);
            for _ in 0..m {
                knots.push(r.read_double()?);
            }
            Ok(GlyData::Spline {
                u0,
                u1,
                ctrl,
                knots,
            })
        }
        _ => Err(ChfError::Format(format!(
            "line {}: unknown glyph type {kind}",
            r.cursor
        ))),
    }
}

fn read_contour(r: &mut ScFile, v: i32) -> Result<ContourRec, ChfError> {
    let mut c = ContourRec {
        tol: r.read_double()?,
        ..Default::default()
    };
    r.tag(Some("<Glyphs>"))?;
    if old_ver(v) {
        c.skipped_glyphs = r.skip(10)?;
    }
    c.length = r.read_double()?;
    c.bbox_min = r.read_point()?;
    c.bbox_max = r.read_point()?;
    c.start = r.read_point()?;
    c.end = r.read_point()?;
    let n = r.read_count()?;
    c.glys.reserve(n);
    for _ in 0..n {
        r.tag(None)?;
        let dir = r.read_int()?;
        let kind = r.read_int()?;
        let data = read_gly(r, kind, v)?;
        let skipped = if old_ver(v) { r.skip(3)? } else { Vec::new() };
        c.glys.push(GlyRec {
            dir,
            kind,
            data,
            skipped,
        });
    }
    if v > 6 {
        c.seg_kind = r.read_int()?;
        let m = r.read_count()?;
        c.seg_table.reserve(m);
        for _ in 0..m {
            c.seg_table
                .push((r.read_double()?, r.read_bool()?, r.read_bool()?));
        }
    }
    if v > 7 {
        r.tag(Some("<Vision Feature>"))?;
        c.vision = r.read_bool()?;
        r.tag(Some("<End Vision Feature>"))?;
    }
    r.tag(Some("<End Glyphs>"))?;
    c.layer = r.read_int()?;
    c.flag88 = r.read_int()?;
    r.tag(Some("<Crafts>"))?;
    if old_ver(v) {
        c.skipped_crafts = r.skip(20)?;
    }
    c.kerf_side = r.read_int()?;
    c.kerf_width = r.read_double()?;
    r.tag(Some("<PWM Control>"))?;
    c.pwm_mode = r.read_int()?;
    let np = r.read_count()?;
    c.pwm_pairs.reserve(np);
    for _ in 0..np {
        c.pwm_pairs.push((r.read_double()?, r.read_double()?));
    }
    let nw = r.read_count()?;
    c.pwm_switch.reserve(nw);
    for _ in 0..nw {
        c.pwm_switch.push(r.read_double()?);
    }
    r.tag(Some("<End PWM Control>"))?;
    c.start_param = r.read_double()?;
    c.overcut = r.read_double()?;
    r.tag(Some("<GuideCurve Para>"))?;
    let li_kind = r.read_int()?;
    let li_angle = r.read_double()?;
    let li_length = r.read_double()?;
    let li_radius = if v >= 2 { r.read_double()? } else { 1.0 };
    c.lead_in = LeadRec {
        kind: li_kind,
        angle: li_angle,
        length: li_length,
        radius: li_radius,
    };
    c.lead_corner = r.read_bool()?;
    c.lead_out = if v >= 6 {
        LeadRec {
            kind: r.read_int()?,
            angle: r.read_double()?,
            length: r.read_double()?,
            radius: r.read_double()?,
        }
    } else {
        LeadRec::default()
    };
    r.tag(Some("<End GuideCurve Para>"))?;
    if v > 2 {
        r.tag(Some("<coolPos Para>"))?;
        let nc = r.read_count()?;
        c.cool_pos.reserve(nc);
        for _ in 0..nc {
            c.cool_pos.push(r.read_double()?);
        }
        r.tag(Some("<End coolPos Para>"))?;
    }
    r.tag(Some("<End Crafts>"))?;
    Ok(c)
}

fn read_group_body(r: &mut ScFile, v: i32) -> Result<GroupRec, ChfError> {
    let mut g = GroupRec::default();
    if old_ver(v) {
        g.skipped = r.skip(3)?;
    }
    g.length = r.read_double()?;
    g.bbox_min = r.read_point()?;
    g.bbox_max = r.read_point()?;
    g.start = r.read_point()?;
    g.end = r.read_point()?;
    let n = r.read_count()?;
    g.elems.reserve(n);
    for _ in 0..n {
        r.tag(None)?;
        g.elems.push(read_contour(r, v)?);
    }
    g.layer = r.read_int()?;
    g.flag88 = r.read_int()?;
    Ok(g)
}

fn read_graph(r: &mut ScFile, gtype: i32, v: i32) -> Result<FullGraph, ChfError> {
    match gtype {
        G_CONTOUR => Ok(FullGraph::Contour(read_contour(r, v)?)),
        G_GROUP => Ok(FullGraph::Group(read_group_body(r, v)?)),
        G_SCAN => {
            let group = read_group_body(r, v)?;
            r.tag(Some("<Scan path>"))?;
            let skipped = if old_ver(v) { r.skip(5)? } else { Vec::new() };
            let n = r.read_count()?;
            let mut paths = Vec::with_capacity(n);
            for _ in 0..n {
                r.tag(None)?;
                paths.push(read_contour(r, v)?);
            }
            let e0 = if v >= 9 { r.read_int()? } else { 0 };
            r.tag(Some("<End Scan path>"))?;
            Ok(FullGraph::Scan {
                group,
                paths,
                e0,
                skipped,
            })
        }
        G_TEXT => {
            let skipped = if old_ver(v) { r.skip(5)? } else { Vec::new() };
            let pos = r.read_point()?;
            let v140 = r.read_double()?;
            let v148 = r.read_double()?;
            let v150 = r.read_double()?;
            let text = BString::from(r.raw()?);
            r.tag(Some("<Text para>"))?;
            let font = BString::from(r.raw()?);
            let p108 = r.read_double()?;
            let p110 = r.read_double()?;
            let p118 = r.read_double()?;
            r.tag(Some("<End Text para>"))?;
            if v < 4 {
                let layer = r.read_int()?;
                let flag88 = r.read_int()?;
                Ok(FullGraph::Text {
                    pos,
                    v140,
                    v148,
                    v150,
                    text,
                    font,
                    p108,
                    p110,
                    p118,
                    group: None,
                    layer,
                    flag88,
                    skipped,
                })
            } else {
                let group = read_group_body(r, v)?;
                Ok(FullGraph::Text {
                    pos,
                    v140,
                    v148,
                    v150,
                    text,
                    font,
                    p108,
                    p110,
                    p118,
                    group: Some(group),
                    layer: 0,
                    flag88: 1,
                    skipped,
                })
            }
        }
        G_CONTOUREX => {
            let group = read_group_body(r, v)?;
            let n = r.read_count()?;
            let mut links = Vec::with_capacity(n);
            for _ in 0..n {
                r.tag(None)?;
                let a = r.read_int()?;
                let b = r.read_int()?;
                let d08 = r.read_double()?;
                let d10 = r.read_double()?;
                let d38 = r.read_double()?;
                let d40 = r.read_double()?;
                let p18 = if a == 1 {
                    LinkEnd::Point(r.read_point()?)
                } else {
                    LinkEnd::Raw(BString::from(scio::strip_ws(r.raw()?)))
                };
                let p28 = if b == 1 {
                    LinkEnd::Point(r.read_point()?)
                } else {
                    LinkEnd::Raw(BString::from(scio::strip_ws(r.raw()?)))
                };
                links.push(LinkRec {
                    a,
                    b,
                    d08,
                    d10,
                    d38,
                    d40,
                    p18,
                    p28,
                });
            }
            Ok(FullGraph::ContourEx { group, links })
        }
        _ => Err(ChfError::Format(format!(
            "line {}: unknown graph type {gtype}",
            r.cursor
        ))),
    }
}

// --------------------------------------------------------------------------- .chf writer
fn skip_out(w: &mut ScFile, lines: &[BString], n: usize) {
    for i in 0..n {
        if let Some(l) = lines.get(i) {
            w.write_line(l.as_slice());
        } else {
            w.write_str("0");
        }
    }
}

fn write_gly(w: &mut ScFile, g: &GlyRec, v: i32) {
    match &g.data {
        GlyData::Point(p) => w.write_point(*p),
        GlyData::Segment { start, end, tabs } => {
            w.write_point(*start);
            w.write_point(*end);
            if v > 6 {
                w.write_int(tabs.len() as i32);
                for &(a, b) in tabs {
                    w.write_point(a);
                    w.write_point(b);
                }
            }
        }
        GlyData::Arc {
            center,
            radius,
            a0,
            a1,
        } => {
            w.write_point(*center);
            w.write_double(*radius);
            w.write_double(*a0);
            w.write_double(*a1);
        }
        GlyData::Circle { center, radius } => {
            w.write_point(*center);
            w.write_double(*radius);
        }
        GlyData::Ellipse {
            center,
            axis,
            ratio,
            t0,
            t1,
        } => {
            w.write_point(*center);
            w.write_point(*axis);
            w.write_double(*ratio);
            w.write_double(*t0);
            w.write_double(*t1);
        }
        GlyData::LwPoly { flag, verts } => {
            w.write_int(*flag);
            w.write_int(verts.len() as i32);
            for &(p, b) in verts {
                w.write_point(p);
                w.write_double(b);
            }
        }
        GlyData::Spline {
            u0,
            u1,
            ctrl,
            knots,
        } => {
            w.write_i64(*u0);
            w.write_i64(*u1);
            w.write_int(ctrl.len() as i32);
            for &p in ctrl {
                w.write_point(p);
            }
            w.write_int(knots.len() as i32);
            for &k in knots {
                w.write_double(k);
            }
        }
    }
}

fn write_contour(w: &mut ScFile, c: &ContourRec, v: i32) {
    w.write_double(c.tol);
    w.write_str("<Glyphs>");
    if old_ver(v) {
        skip_out(w, &c.skipped_glyphs, 10);
    }
    w.write_double(c.length);
    w.write_point(c.bbox_min);
    w.write_point(c.bbox_max);
    w.write_point(c.start);
    w.write_point(c.end);
    w.write_int(c.glys.len() as i32);
    for (i, g) in c.glys.iter().enumerate() {
        w.write_tag_int("####Gly: ", (i + 1) as i64);
        w.write_int(g.dir);
        w.write_int(g.kind);
        write_gly(w, g, v);
        if old_ver(v) {
            skip_out(w, &g.skipped, 3);
        }
    }
    if v > 6 {
        w.write_int(c.seg_kind);
        w.write_int(c.seg_table.len() as i32);
        for &(ln, f1, f2) in &c.seg_table {
            w.write_double(ln);
            w.write_bool(f1);
            w.write_bool(f2);
        }
    }
    if v > 7 {
        w.write_str("<Vision Feature>");
        w.write_bool(c.vision);
        w.write_str("<End Vision Feature>");
    }
    w.write_str("<End Glyphs>");
    w.write_int(c.layer);
    w.write_int(c.flag88);
    w.write_str("<Crafts>");
    if old_ver(v) {
        skip_out(w, &c.skipped_crafts, 20);
    }
    w.write_int(c.kerf_side);
    w.write_double(c.kerf_width);
    w.write_str("<PWM Control>");
    w.write_int(c.pwm_mode);
    w.write_int(c.pwm_pairs.len() as i32);
    for &(a, b) in &c.pwm_pairs {
        w.write_double(a);
        w.write_double(b);
    }
    w.write_int(c.pwm_switch.len() as i32);
    for &x in &c.pwm_switch {
        w.write_double(x);
    }
    w.write_str("<End PWM Control>");
    w.write_double(c.start_param);
    w.write_double(c.overcut);
    w.write_str("<GuideCurve Para>");
    w.write_int(c.lead_in.kind);
    w.write_double(c.lead_in.angle);
    w.write_double(c.lead_in.length);
    if v >= 2 {
        w.write_double(c.lead_in.radius);
    }
    w.write_bool(c.lead_corner);
    if v >= 6 {
        w.write_int(c.lead_out.kind);
        w.write_double(c.lead_out.angle);
        w.write_double(c.lead_out.length);
        w.write_double(c.lead_out.radius);
    }
    w.write_str("<End GuideCurve Para>");
    if v > 2 {
        w.write_str("<coolPos Para>");
        w.write_int(c.cool_pos.len() as i32);
        for &x in &c.cool_pos {
            w.write_double(x);
        }
        w.write_str("<End coolPos Para>");
    }
    w.write_str("<End Crafts>");
}

fn write_group_body(w: &mut ScFile, g: &GroupRec, v: i32) {
    if old_ver(v) {
        skip_out(w, &g.skipped, 3);
    }
    w.write_double(g.length);
    w.write_point(g.bbox_min);
    w.write_point(g.bbox_max);
    w.write_point(g.start);
    w.write_point(g.end);
    w.write_int(g.elems.len() as i32);
    for (i, e) in g.elems.iter().enumerate() {
        w.write_tag_int("####Group elem NO:", (i + 1) as i64);
        write_contour(w, e, v);
    }
    w.write_int(g.layer);
    w.write_int(g.flag88);
}

fn write_graph(w: &mut ScFile, g: &FullGraph, v: i32) {
    match g {
        FullGraph::Contour(c) => write_contour(w, c, v),
        FullGraph::Group(gr) => write_group_body(w, gr, v),
        FullGraph::Scan {
            group,
            paths,
            e0,
            skipped,
        } => {
            write_group_body(w, group, v);
            w.write_str("<Scan path>");
            if old_ver(v) {
                skip_out(w, skipped, 5);
            }
            w.write_int(paths.len() as i32);
            for (i, p) in paths.iter().enumerate() {
                w.write_tag_int("####Path:", (i + 1) as i64);
                write_contour(w, p, v);
            }
            if v > 8 {
                w.write_int(*e0);
            }
            w.write_str("<End Scan path>");
        }
        FullGraph::Text {
            pos,
            v140,
            v148,
            v150,
            text,
            font,
            p108,
            p110,
            p118,
            group,
            layer,
            flag88,
            skipped,
        } => {
            if old_ver(v) {
                skip_out(w, skipped, 5);
            }
            w.write_point(*pos);
            w.write_double(*v140);
            w.write_double(*v148);
            w.write_double(*v150);
            w.write_line(text.as_slice());
            w.write_str("<Text para>");
            w.write_line(font.as_slice());
            w.write_double(*p108);
            w.write_double(*p110);
            w.write_double(*p118);
            w.write_str("<End Text para>");
            if v < 4 {
                w.write_int(*layer);
                w.write_int(*flag88);
            } else {
                let fallback = GroupRec {
                    layer: *layer,
                    flag88: *flag88,
                    ..Default::default()
                };
                write_group_body(w, group.as_ref().unwrap_or(&fallback), v);
            }
        }
        FullGraph::ContourEx { group, links } => {
            write_group_body(w, group, v);
            w.write_int(links.len() as i32);
            for (i, lk) in links.iter().enumerate() {
                w.write_tag_int("####ContourEx link info:", (i + 1) as i64);
                w.write_int(lk.a);
                w.write_int(lk.b);
                w.write_double(lk.d08);
                w.write_double(lk.d10);
                w.write_double(lk.d38);
                w.write_double(lk.d40);
                for end in [&lk.p18, &lk.p28] {
                    match end {
                        LinkEnd::Point(p) => w.write_point(*p),
                        LinkEnd::Raw(b) => w.write_line(b.as_slice()),
                    }
                }
            }
        }
    }
}

// --------------------------------------------------------------------------- model conversions
fn gly_rec_to_model(g: &GlyRec) -> Option<Glyph> {
    let data = match &g.data {
        GlyData::Point(p) => GlyphData::Point {
            p: Point::new(p[0], p[1]),
        },
        GlyData::Segment { start, end, .. } => GlyphData::Line {
            start: Point::new(start[0], start[1]),
            end: Point::new(end[0], end[1]),
        },
        GlyData::Arc {
            center,
            radius,
            a0,
            a1,
        } => GlyphData::Arc {
            center: Point::new(center[0], center[1]),
            radius: *radius,
            a0: *a0,
            a1: *a1,
        },
        GlyData::Circle { center, radius } => GlyphData::Circle {
            center: Point::new(center[0], center[1]),
            radius: *radius,
        },
        GlyData::Ellipse {
            center,
            axis,
            ratio,
            t0,
            t1,
        } => GlyphData::Ellipse {
            center: Point::new(center[0], center[1]),
            axis: Point::new(axis[0], axis[1]),
            ratio: *ratio,
            t0: *t0,
            t1: *t1,
        },
        GlyData::LwPoly { flag, verts } => GlyphData::LwPoly {
            flag: *flag,
            verts: verts
                .iter()
                .map(|&(p, b)| (Point::new(p[0], p[1]), b))
                .collect(),
        },
        GlyData::Spline {
            u0,
            u1,
            ctrl,
            knots,
        } => GlyphData::Spline {
            ctrl: ctrl.iter().map(|&p| Point::new(p[0], p[1])).collect(),
            knots: knots.clone(),
            u0: *u0,
            u1: *u1,
        },
    };
    Some(Glyph::new(data, g.dir))
}

fn model_glyph_to_rec(g: &Glyph) -> GlyRec {
    let (kind, data) = match &g.data {
        GlyphData::Point { p } => (GLY_POINT, GlyData::Point([p.x, p.y])),
        GlyphData::Line { start, end } => (
            GLY_SEGMENT,
            GlyData::Segment {
                start: [start.x, start.y],
                end: [end.x, end.y],
                tabs: Vec::new(),
            },
        ),
        GlyphData::Arc {
            center,
            radius,
            a0,
            a1,
        } => (
            GLY_ARC,
            GlyData::Arc {
                center: [center.x, center.y],
                radius: *radius,
                a0: *a0,
                a1: *a1,
            },
        ),
        GlyphData::Circle { center, radius } => (
            GLY_CIRCLE,
            GlyData::Circle {
                center: [center.x, center.y],
                radius: *radius,
            },
        ),
        GlyphData::Ellipse {
            center,
            axis,
            ratio,
            t0,
            t1,
        } => (
            GLY_ELLIPSE,
            GlyData::Ellipse {
                center: [center.x, center.y],
                axis: [axis.x, axis.y],
                ratio: *ratio,
                t0: *t0,
                t1: *t1,
            },
        ),
        GlyphData::LwPoly { flag, verts } => (
            GLY_LWPOLY,
            GlyData::LwPoly {
                flag: *flag,
                verts: verts.iter().map(|&(p, b)| ([p.x, p.y], b)).collect(),
            },
        ),
        GlyphData::Spline {
            ctrl,
            knots,
            u0,
            u1,
        } => (
            GLY_SPLINE,
            GlyData::Spline {
                u0: *u0,
                u1: *u1,
                ctrl: ctrl.iter().map(|&p| [p.x, p.y]).collect(),
                knots: knots.clone(),
            },
        ),
    };
    GlyRec {
        dir: g.dir,
        kind,
        data,
        skipped: Vec::new(),
    }
}

fn glys_from_segments(segs: &[Segment]) -> Vec<GlyRec> {
    let mut out = Vec::with_capacity(segs.len());
    for s in segs {
        match s {
            Segment::Line(l) => out.push(GlyRec {
                dir: 1,
                kind: GLY_SEGMENT,
                data: GlyData::Segment {
                    start: [l.start.x, l.start.y],
                    end: [l.end.x, l.end.y],
                    tabs: Vec::new(),
                },
                skipped: Vec::new(),
            }),
            Segment::Arc(a) => {
                let r = a.radius();
                let full = a.start.dist_to(a.end) < 1e-9;
                let a_s = (a.start.y - a.center.y).atan2(a.start.x - a.center.x);
                if full && a_s.abs() < 1e-9 {
                    out.push(GlyRec {
                        dir: if a.ccw { 1 } else { -1 },
                        kind: GLY_CIRCLE,
                        data: GlyData::Circle {
                            center: [a.center.x, a.center.y],
                            radius: r,
                        },
                        skipped: Vec::new(),
                    });
                    continue;
                }
                let sw = a.sweep();
                if a.ccw {
                    out.push(GlyRec {
                        dir: 1,
                        kind: GLY_ARC,
                        data: GlyData::Arc {
                            center: [a.center.x, a.center.y],
                            radius: r,
                            a0: a_s,
                            a1: a_s + sw,
                        },
                        skipped: Vec::new(),
                    });
                } else {
                    let a_e = (a.end.y - a.center.y).atan2(a.end.x - a.center.x);
                    out.push(GlyRec {
                        dir: -1,
                        kind: GLY_ARC,
                        data: GlyData::Arc {
                            center: [a.center.x, a.center.y],
                            radius: r,
                            a0: a_e,
                            a1: a_e - sw,
                        },
                        skipped: Vec::new(),
                    });
                }
            }
        }
    }
    out
}

fn contour_from_rec(c: &ContourRec, doc: &mut Document) -> Contour {
    let mut glys_m = Vec::with_capacity(c.glys.len());
    let mut segs: Vec<Segment> = Vec::new();
    for g in &c.glys {
        if let Some(mg) = gly_rec_to_model(g) {
            segs.extend(glyph_segments(&mg));
            glys_m.push(mg);
        }
    }
    let closed = match (segs.first(), segs.last()) {
        (Some(f), Some(l)) => f.start().dist_to(l.end()) <= c.tol.max(1e-9),
        _ => false,
    };
    let mut ct = Contour::new(segs, closed);
    ct.set_source_glyphs(glys_m);
    let rt_id = doc.round_trip.intern(&encode_ctr_snap(c));
    ct.round_trip_id = Some(rt_id);
    ct
}

fn chf_from_contour(ct: &Contour, base: Option<ContourRec>) -> ContourRec {
    let mut c = base.unwrap_or_default();
    if let Some(src) = ct.source_glyphs() {
        c.glys = src.iter().map(model_glyph_to_rec).collect();
        c.length = rslaser_model::py312_fsum(src.iter().map(glyph_length));
    } else {
        c.glys = glys_from_segments(&ct.segments);
        c.length = ct.length();
    }
    let bb = segments_bbox(&ct.segments);
    c.bbox_min = [bb.min.x, bb.min.y];
    c.bbox_max = [bb.max.x, bb.max.y];
    if let (Some(f), Some(l)) = (ct.segments.first(), ct.segments.last()) {
        c.start = [f.start().x, f.start().y];
        c.end = [l.end().x, l.end().y];
    }
    c.seg_table.clear();
    c
}

fn refresh_group(grp: &mut GroupRec) {
    if grp.elems.is_empty() {
        return;
    }
    let min_x = grp
        .elems
        .iter()
        .map(|e| e.bbox_min[0])
        .fold(f64::INFINITY, f64::min);
    let min_y = grp
        .elems
        .iter()
        .map(|e| e.bbox_min[1])
        .fold(f64::INFINITY, f64::min);
    let max_x = grp
        .elems
        .iter()
        .map(|e| e.bbox_max[0])
        .fold(f64::NEG_INFINITY, f64::max);
    let max_y = grp
        .elems
        .iter()
        .map(|e| e.bbox_max[1])
        .fold(f64::NEG_INFINITY, f64::max);
    grp.bbox_min = [min_x, min_y];
    grp.bbox_max = [max_x, max_y];
    grp.start = grp.elems[0].start;
    grp.end = grp.elems[grp.elems.len() - 1].end;
}

fn craft_from_rec(c: &ContourRec, layer: i32) -> Craft {
    let micro_joints = if c.pwm_mode == 1 {
        c.pwm_pairs
            .iter()
            .map(|&(p, w)| MicroJoint::new(p * c.length, w))
            .collect()
    } else {
        Vec::new()
    };
    Craft {
        layer,
        kerf_comp: c.kerf_side,
        kerf_width: c.kerf_width,
        lead_in: LeadParams {
            kind: c.lead_in.kind,
            angle_deg: c.lead_in.angle,
            length: c.lead_in.length,
            radius: c.lead_in.radius,
            at_corner: c.lead_corner,
        },
        lead_out: LeadParams {
            kind: c.lead_out.kind,
            angle_deg: c.lead_out.angle,
            length: c.lead_out.length,
            radius: c.lead_out.radius,
            at_corner: false,
        },
        micro_joints,
        cool_points: c
            .cool_pos
            .iter()
            .copied()
            .map(CoolPoint::ArcLength)
            .collect(),
        start_param: Some(c.start_param),
        overcut: Some(c.overcut),
        ..Default::default()
    }
}

fn apply_craft(c: &mut ContourRec, cr: &Craft) {
    c.layer = cr.layer;
    c.kerf_side = cr.kerf_comp;
    c.kerf_width = cr.kerf_width;
    c.lead_in = LeadRec {
        kind: cr.lead_in.kind,
        angle: cr.lead_in.angle_deg,
        length: cr.lead_in.length,
        radius: cr.lead_in.radius,
    };
    c.lead_corner = cr.lead_in.at_corner;
    c.lead_out = LeadRec {
        kind: cr.lead_out.kind,
        angle: cr.lead_out.angle_deg,
        length: cr.lead_out.length,
        radius: cr.lead_out.radius,
    };
    if !cr.micro_joints.is_empty() || c.pwm_mode == 1 {
        let len = if c.length != 0.0 { c.length } else { 1.0 };
        c.pwm_pairs = cr
            .micro_joints
            .iter()
            .map(|m| (m.position / len, m.width))
            .collect();
    }
    c.cool_pos = cr
        .cool_points
        .iter()
        .filter_map(|cp| match cp {
            CoolPoint::ArcLength(s) => Some(*s),
            CoolPoint::Point(_) => None,
        })
        .collect();
    if let Some(sp) = cr.start_param {
        c.start_param = sp;
    }
    if let Some(oc) = cr.overcut {
        c.overcut = oc;
    }
}

fn part_from_graph(g: FullGraph, doc: &mut Document) -> Part {
    let cs = g.contours().to_vec();
    let contours: Vec<Contour> = cs.iter().map(|c| contour_from_rec(c, doc)).collect();
    let layer = g.layer();
    let craft = cs.first().map_or_else(
        || Craft {
            layer,
            ..Default::default()
        },
        |c| craft_from_rec(c, layer),
    );
    let seg_keys: Vec<SegmentKey> = contours
        .iter()
        .map(|c| rslaser_model::segment_key(&c.segments))
        .collect();
    let name = g.name().to_string();
    let snap = PartSnapshot {
        graph: g,
        craft: CraftSnapshot::from_craft(&craft),
        seg_keys,
    };
    let rt_id = doc.round_trip.intern(&encode_part_snap(&snap));
    let mut part = Part::new(name, contours, craft);
    part.round_trip_id = Some(rt_id);
    insert_rt_marker(&mut part.extra, "chf", rt_id);
    insert_rt_marker(&mut part.extra, "_chf_snapshot", rt_id);
    part
}

fn graph_from_part(part: &Part, doc: &Document) -> FullGraph {
    let snap = part
        .round_trip_id
        .and_then(|id| doc.round_trip.get(id))
        .and_then(|blob| decode_part_snap(blob.as_ref()));
    let Some(snap) = snap else {
        let mut cs: Vec<ContourRec> = part
            .contours
            .iter()
            .map(|ct| {
                let base = ct
                    .round_trip_id
                    .and_then(|id| doc.round_trip.get(id))
                    .and_then(|b| decode_ctr_snap(b.as_ref()));
                chf_from_contour(ct, base)
            })
            .collect();
        for c in &mut cs {
            apply_craft(c, &part.craft);
        }
        if cs.len() == 1 {
            return FullGraph::Contour(cs.into_iter().next().unwrap());
        }
        let mut grp = GroupRec {
            elems: cs,
            layer: part.craft.layer,
            flag88: 1,
            ..Default::default()
        };
        refresh_group(&mut grp);
        return FullGraph::Group(grp);
    };
    let mut g = snap.graph;
    let cur_len = part.contours.len();
    let orig_len = g.contours().len();
    let geom_changed = cur_len != orig_len
        || part
            .contours
            .iter()
            .zip(snap.seg_keys.iter())
            .any(|(ct, sk)| rslaser_model::segment_key(&ct.segments) != *sk);
    if geom_changed {
        let cs: Vec<ContourRec> = part
            .contours
            .iter()
            .map(|ct| {
                let base = ct
                    .round_trip_id
                    .and_then(|id| doc.round_trip.get(id))
                    .and_then(|b| decode_ctr_snap(b.as_ref()));
                chf_from_contour(ct, base)
            })
            .collect();
        g.set_contours(cs);
    }
    let part_changed = CraftSnapshot::from_craft(&part.craft) != snap.craft;
    if part_changed {
        g.set_layer(part.craft.layer);
        for c in g.contours_mut() {
            apply_craft(c, &part.craft);
        }
    }
    let _ = (Line::new, Arc::new, PI);
    g
}

// --------------------------------------------------------------------------- public API
/// Parse a `.chf` byte slice into a [`Document`] with opaque [`ChfGraph`] snapshots attached.
pub fn loads_chf(data: &[u8]) -> Result<Document, ChfError> {
    let mut r = ScFile::from_bytes(data)?;
    let version = r.read_int().unwrap_or(1);
    r.version = version;
    let mut doc = Document::default();
    doc.version = version;
    let mut meta = DocMeta::default();
    r.tag(Some("<Begin Graphs>"))?;
    if old_ver(version) {
        meta.graphs_skipped = r.skip(5)?;
    }
    let n = r.read_count()?;
    let mut graphs = Vec::with_capacity(n);
    for _ in 0..n {
        r.tag(None)?;
        let gtype = r.read_int()?;
        graphs.push(read_graph(&mut r, gtype, version)?);
    }
    r.tag(Some("<End Graphs>"))?;
    if version > 7 {
        r.tag(Some("<Begin Vision>"))?;
        let m = r.read_count()?;
        meta.vision_graphs.reserve(m);
        for _ in 0..m {
            meta.vision_graphs.push(r.read_int()?);
        }
        r.tag(Some("<End Vision>"))?;
    }
    meta.rotated = r.read_bool()?;
    meta.rotate_angle = r.read_double()?;
    meta.rotate_center = r.read_point()?;
    meta.rotate_offset = r.read_point()?;
    let eof_tok = r.tag(None)?;
    if eof_tok != "eof" {
        return Err(ChfError::Format(format!(
            "line {}: expected 'eof', got {eof_tok:?}",
            r.cursor
        )));
    }
    for g in graphs {
        let p = part_from_graph(g, &mut doc);
        doc.parts.push(p);
    }
    let meta_id = doc.round_trip.intern(&encode_doc_meta(&meta));
    insert_rt_marker(&mut doc.extra, "chf", meta_id);
    Ok(doc)
}

/// Serialize a [`Document`] to `.chf` bytes, grafting only edited parts/contours onto snapshots.
pub fn dumps_chf(doc: &Document, version: i32) -> Result<Vec<u8>, ChfError> {
    if !(1..=CURRENT_VERSION).contains(&version) {
        return Err(ChfError::UnsupportedVersion(version));
    }
    let meta = read_rt_marker(&doc.extra, "chf")
        .and_then(|id| doc.round_trip.get(id))
        .and_then(|b| decode_doc_meta(b.as_ref()))
        .unwrap_or_default();
    let mut w = ScFile::new();
    w.version = version;
    w.write_str("scFlie");
    w.write_int(version);
    w.write_str("<Begin Graphs>");
    if old_ver(version) {
        skip_out(&mut w, &meta.graphs_skipped, 5);
    }
    let graphs: Vec<FullGraph> = doc.parts.iter().map(|p| graph_from_part(p, doc)).collect();
    w.write_int(graphs.len() as i32);
    for (i, g) in graphs.iter().enumerate() {
        w.write_tag_int("####graph NO:", (i + 1) as i64);
        w.write_int(g.type_code());
        write_graph(&mut w, g, version);
    }
    w.write_str("<End Graphs>");
    if version > 7 {
        w.write_str("<Begin Vision>");
        w.write_int(meta.vision_graphs.len() as i32);
        for &x in &meta.vision_graphs {
            w.write_int(x);
        }
        w.write_str("<End Vision>");
    }
    w.write_bool(meta.rotated);
    w.write_double(meta.rotate_angle);
    w.write_point(meta.rotate_center);
    w.write_point(meta.rotate_offset);
    w.write_str("eof");
    Ok(w.to_bytes())
}

/// Load a `.chf` file from disk.
pub fn load_chf(path: &Path) -> Result<Document, ChfError> {
    let data = std::fs::read(path).map_err(|e| ChfError::Io(e.to_string()))?;
    loads_chf(&data)
}

/// Save a `.chf` file to disk.
pub fn save_chf(path: &Path, doc: &Document, version: i32) -> Result<(), ChfError> {
    let bytes = dumps_chf(doc, version)?;
    std::fs::write(path, bytes).map_err(|e| ChfError::Io(e.to_string()))
}
