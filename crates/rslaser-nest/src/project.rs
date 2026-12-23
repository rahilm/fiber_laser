//! Byte-exact `.nestproj` (`scFlie` GBK CRLF container) reader and writer matching
//! `rebuild/rslaser/nest/project.py`, `scio.py`, and `chf.py`.

use crate::apply::layout_parts;
use crate::model::{NestError, NestJob, NestPart, NestResult, NestSheet, Placement, SheetLayout};
use crate::shapes::{shapes_bbox, sheet_io_shapes};
use encoding_rs::GBK;
use rslaser_geom::{glyph_length, glyph_segments, segments_bbox};
use rslaser_model::{
    Contour, CoolPoint, Craft, Glyph, GlyphData, GlyphKind, LeadParams, MicroJoint, Part, Point,
    Segment, py312_fsum,
};
use std::collections::BTreeMap;
use std::path::Path;

pub const NESTPROJ_VERSION: i32 = 9;
pub const STD_SHEET_QTY: usize = 10_000;

// Graph type tags (CADModule FUN_100ad550)
const G_CONTOUR: i32 = 8;
const G_GROUP: i32 = 9;
const G_TEXT: i32 = 10;
const G_SCAN: i32 = 11;
const G_CONTOUREX: i32 = 12;

fn old_version(v: i32) -> bool {
    (2..=4).contains(&v)
}

fn strip_ws(b: &[u8]) -> Vec<u8> {
    b.iter()
        .copied()
        .filter(|&c| c != b' ' && c != b'\t')
        .collect()
}

fn split_scio_lines(data: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut i = 0usize;
    let n = data.len();
    while i < n {
        let mut j = i;
        while j < n && data[j] != b'\r' && data[j] != b'\n' {
            j += 1;
        }
        out.push(&data[i..j]);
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

fn fmt_double(x: f64) -> String {
    let a = x.abs();
    if a < 1e-10 {
        "0.0".to_string()
    } else if a < 1e-6 {
        format!("{x:12.10}")
    } else {
        format!("{x:.6}")
    }
}

fn decode_gbk(b: &[u8]) -> String {
    let (cow, _) = GBK.decode_without_bom_handling(b);
    cow.into_owned()
}

fn encode_gbk(s: &str) -> Vec<u8> {
    let (cow, _, _) = GBK.encode(s);
    cow.into_owned()
}

struct ScReader<'a> {
    lines: Vec<&'a [u8]>,
    pos: usize,
}

impl<'a> ScReader<'a> {
    fn new(data: &'a [u8]) -> Result<Self, NestError> {
        let lines = split_scio_lines(data);
        if lines.is_empty() || strip_ws(lines[0]) != b"scFlie" {
            return Err(NestError::Format(
                "not an scFlie file (header line != 'scFlie')".into(),
            ));
        }
        Ok(Self { lines, pos: 1 })
    }

    fn raw(&mut self) -> Result<&'a [u8], NestError> {
        if self.pos >= self.lines.len() {
            return Err(NestError::Format("unexpected end of file".into()));
        }
        let b = self.lines[self.pos];
        self.pos += 1;
        Ok(b)
    }

    fn line(&mut self) -> Result<String, NestError> {
        let stripped = strip_ws(self.raw()?);
        Ok(decode_gbk(&stripped))
    }

    fn peek(&self) -> Option<String> {
        self.lines.get(self.pos).map(|b| decode_gbk(&strip_ws(b)))
    }

    fn tag(&mut self, expected: Option<&str>) -> Result<String, NestError> {
        let s = self.line()?;
        if let Some(exp) = expected {
            let exp_stripped: String = exp.chars().filter(|c| !c.is_whitespace()).collect();
            if s != exp_stripped {
                return Err(NestError::Format(format!(
                    "line {}: expected {exp:?}, got {s:?}",
                    self.pos
                )));
            }
        }
        Ok(s)
    }

    fn int(&mut self) -> Result<i64, NestError> {
        let s = self.line()?;
        s.parse::<i64>()
            .map_err(|_| NestError::Format(format!("line {}: expected int, got {s:?}", self.pos)))
    }

    fn double(&mut self) -> Result<f64, NestError> {
        let s = self.line()?;
        s.parse::<f64>().map_err(|_| {
            NestError::Format(format!("line {}: expected double, got {s:?}", self.pos))
        })
    }

    fn bool(&mut self) -> Result<bool, NestError> {
        let s = self.line()?;
        if s != "0"
            && s != "1"
            && !s
                .trim_start_matches('-')
                .chars()
                .all(|c| c.is_ascii_digit())
        {
            return Err(NestError::Format(format!(
                "line {}: expected bool, got {s:?}",
                self.pos
            )));
        }
        Ok(s == "1")
    }

    fn point(&mut self) -> Result<Point, NestError> {
        let s = self.line()?;
        let (a, b) = s.split_once(',').ok_or_else(|| {
            NestError::Format(format!("line {}: expected point, got {s:?}", self.pos))
        })?;
        let x = a
            .parse::<f64>()
            .map_err(|_| NestError::Format(format!("line {}: bad point x in {s:?}", self.pos)))?;
        let y = b
            .parse::<f64>()
            .map_err(|_| NestError::Format(format!("line {}: bad point y in {s:?}", self.pos)))?;
        Ok(Point::new(x, y))
    }

    fn wstring_raw(&mut self) -> Result<String, NestError> {
        Ok(decode_gbk(self.raw()?))
    }

    fn skip(&mut self, n: usize) -> Result<Vec<String>, NestError> {
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(self.wstring_raw()?);
        }
        Ok(out)
    }

    fn eof(&mut self) -> Result<(), NestError> {
        let s = self.line()?;
        if s != "eof" {
            return Err(NestError::Format(format!(
                "line {}: expected 'eof', got {s:?}",
                self.pos
            )));
        }
        Ok(())
    }
}

struct ScWriter {
    buf: Vec<u8>,
}

impl ScWriter {
    fn new() -> Self {
        let mut w = Self { buf: Vec::new() };
        w.str("scFlie");
        w
    }

    fn str(&mut self, s: &str) {
        self.buf.extend_from_slice(&encode_gbk(s));
        self.buf.extend_from_slice(b"\r\n");
    }

    fn tag_int(&mut self, tag: &str, n: i64) {
        self.str(&format!("{tag}{n}"));
    }

    fn int(&mut self, n: i64) {
        self.str(&format!("{n}"));
    }

    fn double(&mut self, x: f64) {
        self.str(&fmt_double(x));
    }

    fn bool(&mut self, b: bool) {
        self.str(if b { "1" } else { "0" });
    }

    fn point(&mut self, p: Point) {
        self.str(&format!("{:.6},{:.6}", p.x, p.y));
    }

    fn eof(&mut self) {
        self.str("eof");
    }

    fn into_bytes(self) -> Vec<u8> {
        self.buf
    }
}

// --------------------------------------------------------------------------- .chf graph records

#[derive(Clone, Debug)]
struct ChfLead {
    kind: i32,
    angle: f64,
    length: f64,
    radius: f64,
}

impl Default for ChfLead {
    fn default() -> Self {
        Self {
            kind: 0,
            angle: 90.0,
            length: 2.0,
            radius: 1.0,
        }
    }
}

#[derive(Clone, Debug)]
struct ChfGly {
    dir: i32,
    glyph: Glyph,
    tabs: Vec<(Point, Point)>,
    skipped: Vec<String>,
}

#[derive(Clone, Debug)]
struct ChfContour {
    tol: f64,
    length: f64,
    bbox_min: Point,
    bbox_max: Point,
    start: Point,
    end: Point,
    glys: Vec<ChfGly>,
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
    lead_in: ChfLead,
    lead_corner: bool,
    lead_out: ChfLead,
    cool_pos: Vec<f64>,
    skipped_glyphs: Vec<String>,
    skipped_crafts: Vec<String>,
}

impl Default for ChfContour {
    fn default() -> Self {
        Self {
            tol: 0.01,
            length: 0.0,
            bbox_min: Point::origin(),
            bbox_max: Point::origin(),
            start: Point::origin(),
            end: Point::origin(),
            glys: Vec::new(),
            seg_kind: 0,
            seg_table: Vec::new(),
            vision: false,
            layer: 1,
            flag88: 1,
            kerf_side: -1,
            kerf_width: 0.0,
            pwm_mode: 1,
            pwm_pairs: Vec::new(),
            pwm_switch: Vec::new(),
            start_param: 0.0,
            overcut: 0.0,
            lead_in: ChfLead::default(),
            lead_corner: false,
            lead_out: ChfLead::default(),
            cool_pos: Vec::new(),
            skipped_glyphs: Vec::new(),
            skipped_crafts: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, Default)]
struct ChfGroup {
    length: f64,
    bbox_min: Point,
    bbox_max: Point,
    start: Point,
    end: Point,
    elems: Vec<ChfContour>,
    layer: i32,
    flag88: i32,
    skipped: Vec<String>,
}

#[derive(Clone, Debug)]
struct ChfLink {
    a: i32,
    b: i32,
    d08: f64,
    d10: f64,
    d38: f64,
    d40: f64,
    p18: LinkEnd,
    p28: LinkEnd,
}

#[derive(Clone, Debug)]
enum LinkEnd {
    Pt(Point),
    Raw(String),
}

#[derive(Clone, Debug)]
enum ChfGraph {
    Contour(ChfContour),
    Group(ChfGroup),
    Text {
        pos: Point,
        v140: f64,
        v148: f64,
        v150: f64,
        text: String,
        font: String,
        p108: f64,
        p110: f64,
        p118: f64,
        group: Option<ChfGroup>,
        layer: i32,
        flag88: i32,
        skipped: Vec<String>,
    },
    Scan {
        group: ChfGroup,
        paths: Vec<ChfContour>,
        e0: i32,
        skipped: Vec<String>,
    },
    ContourEx {
        group: ChfGroup,
        links: Vec<ChfLink>,
    },
}

fn read_gly(r: &mut ScReader<'_>, dir: i32, kind_i: i32, v: i32) -> Result<ChfGly, NestError> {
    let kind = GlyphKind::from_i32(kind_i)
        .ok_or_else(|| NestError::Format(format!("line {}: unknown glyph type {kind_i}", r.pos)))?;
    let mut tabs = Vec::new();
    let data = match kind {
        GlyphKind::Point => GlyphData::Point { p: r.point()? },
        GlyphKind::Line => {
            let start = r.point()?;
            let end = r.point()?;
            if v > 6 {
                let n = r.int()? as usize;
                for _ in 0..n {
                    tabs.push((r.point()?, r.point()?));
                }
            }
            GlyphData::Line { start, end }
        }
        GlyphKind::Arc => GlyphData::Arc {
            center: r.point()?,
            radius: r.double()?,
            a0: r.double()?,
            a1: r.double()?,
        },
        GlyphKind::Circle => GlyphData::Circle {
            center: r.point()?,
            radius: r.double()?,
        },
        GlyphKind::Ellipse => GlyphData::Ellipse {
            center: r.point()?,
            axis: r.point()?,
            ratio: r.double()?,
            t0: r.double()?,
            t1: r.double()?,
        },
        GlyphKind::LwPoly => {
            let flag = r.int()? as i32;
            let n = r.int()? as usize;
            let mut verts = Vec::with_capacity(n);
            for _ in 0..n {
                verts.push((r.point()?, r.double()?));
            }
            GlyphData::LwPoly { flag, verts }
        }
        GlyphKind::Spline => {
            let u0 = r.int()?;
            let u1 = r.int()?;
            let n = r.int()? as usize;
            let mut ctrl = Vec::with_capacity(n);
            for _ in 0..n {
                ctrl.push(r.point()?);
            }
            let m = r.int()? as usize;
            let mut knots = Vec::with_capacity(m);
            for _ in 0..m {
                knots.push(r.double()?);
            }
            GlyphData::Spline {
                ctrl,
                knots,
                u0,
                u1,
            }
        }
    };
    let skipped = if old_version(v) {
        r.skip(3)?
    } else {
        Vec::new()
    };
    Ok(ChfGly {
        dir,
        glyph: Glyph::new(data, dir),
        tabs,
        skipped,
    })
}

fn read_contour(r: &mut ScReader<'_>, v: i32) -> Result<ChfContour, NestError> {
    let mut c = ChfContour::default();
    c.tol = r.double()?;
    r.tag(Some("<Glyphs>"))?;
    if old_version(v) {
        c.skipped_glyphs = r.skip(10)?;
    }
    c.length = r.double()?;
    c.bbox_min = r.point()?;
    c.bbox_max = r.point()?;
    c.start = r.point()?;
    c.end = r.point()?;
    let n = r.int()? as usize;
    for _ in 0..n {
        r.tag(None)?;
        let dir = r.int()? as i32;
        let kind = r.int()? as i32;
        c.glys.push(read_gly(r, dir, kind, v)?);
    }
    if v > 6 {
        c.seg_kind = r.int()? as i32;
        let m = r.int()? as usize;
        for _ in 0..m {
            c.seg_table.push((r.double()?, r.bool()?, r.bool()?));
        }
    }
    if v > 7 {
        r.tag(Some("<Vision Feature>"))?;
        c.vision = r.bool()?;
        r.tag(Some("<End Vision Feature>"))?;
    }
    r.tag(Some("<End Glyphs>"))?;
    c.layer = r.int()? as i32;
    c.flag88 = r.int()? as i32;
    r.tag(Some("<Crafts>"))?;
    if old_version(v) {
        c.skipped_crafts = r.skip(20)?;
    }
    c.kerf_side = r.int()? as i32;
    c.kerf_width = r.double()?;
    r.tag(Some("<PWM Control>"))?;
    c.pwm_mode = r.int()? as i32;
    let np = r.int()? as usize;
    for _ in 0..np {
        c.pwm_pairs.push((r.double()?, r.double()?));
    }
    let ns = r.int()? as usize;
    for _ in 0..ns {
        c.pwm_switch.push(r.double()?);
    }
    r.tag(Some("<End PWM Control>"))?;
    c.start_param = r.double()?;
    c.overcut = r.double()?;
    r.tag(Some("<GuideCurve Para>"))?;
    let li_kind = r.int()? as i32;
    let li_ang = r.double()?;
    let li_len = r.double()?;
    let li_rad = if v >= 2 { r.double()? } else { 1.0 };
    c.lead_in = ChfLead {
        kind: li_kind,
        angle: li_ang,
        length: li_len,
        radius: li_rad,
    };
    c.lead_corner = r.bool()?;
    c.lead_out = if v >= 6 {
        ChfLead {
            kind: r.int()? as i32,
            angle: r.double()?,
            length: r.double()?,
            radius: r.double()?,
        }
    } else {
        ChfLead::default()
    };
    r.tag(Some("<End GuideCurve Para>"))?;
    if v > 2 {
        r.tag(Some("<coolPos Para>"))?;
        let nc = r.int()? as usize;
        for _ in 0..nc {
            c.cool_pos.push(r.double()?);
        }
        r.tag(Some("<End coolPos Para>"))?;
    }
    r.tag(Some("<End Crafts>"))?;
    Ok(c)
}

fn read_group_body(r: &mut ScReader<'_>, v: i32) -> Result<ChfGroup, NestError> {
    let mut g = ChfGroup::default();
    if old_version(v) {
        g.skipped = r.skip(3)?;
    }
    g.length = r.double()?;
    g.bbox_min = r.point()?;
    g.bbox_max = r.point()?;
    g.start = r.point()?;
    g.end = r.point()?;
    let n = r.int()? as usize;
    for _ in 0..n {
        r.tag(None)?;
        g.elems.push(read_contour(r, v)?);
    }
    g.layer = r.int()? as i32;
    g.flag88 = r.int()? as i32;
    Ok(g)
}

fn read_graph(r: &mut ScReader<'_>, gtype: i32, v: i32) -> Result<ChfGraph, NestError> {
    match gtype {
        G_CONTOUR => Ok(ChfGraph::Contour(read_contour(r, v)?)),
        G_GROUP => Ok(ChfGraph::Group(read_group_body(r, v)?)),
        G_SCAN => {
            let group = read_group_body(r, v)?;
            r.tag(Some("<Scan path>"))?;
            let skipped = if old_version(v) {
                r.skip(5)?
            } else {
                Vec::new()
            };
            let n = r.int()? as usize;
            let mut paths = Vec::with_capacity(n);
            for _ in 0..n {
                r.tag(None)?;
                paths.push(read_contour(r, v)?);
            }
            let e0 = if v >= 9 { r.int()? as i32 } else { 0 };
            r.tag(Some("<End Scan path>"))?;
            Ok(ChfGraph::Scan {
                group,
                paths,
                e0,
                skipped,
            })
        }
        G_TEXT => {
            let skipped = if old_version(v) {
                r.skip(5)?
            } else {
                Vec::new()
            };
            let pos = r.point()?;
            let v140 = r.double()?;
            let v148 = r.double()?;
            let v150 = r.double()?;
            let text = r.wstring_raw()?;
            r.tag(Some("<Text para>"))?;
            let font = r.wstring_raw()?;
            let p108 = r.double()?;
            let p110 = r.double()?;
            let p118 = r.double()?;
            r.tag(Some("<End Text para>"))?;
            let (group, layer, flag88) = if v < 4 {
                (None, r.int()? as i32, r.int()? as i32)
            } else {
                let g = read_group_body(r, v)?;
                (Some(g), 0, 1)
            };
            Ok(ChfGraph::Text {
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
        G_CONTOUREX => {
            let group = read_group_body(r, v)?;
            let n = r.int()? as usize;
            let mut links = Vec::with_capacity(n);
            for _ in 0..n {
                r.tag(None)?;
                let a = r.int()? as i32;
                let b = r.int()? as i32;
                let d08 = r.double()?;
                let d10 = r.double()?;
                let d38 = r.double()?;
                let d40 = r.double()?;
                let p18 = if a == 1 {
                    LinkEnd::Pt(r.point()?)
                } else {
                    LinkEnd::Raw(r.line()?)
                };
                let p28 = if b == 1 {
                    LinkEnd::Pt(r.point()?)
                } else {
                    LinkEnd::Raw(r.line()?)
                };
                links.push(ChfLink {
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
            Ok(ChfGraph::ContourEx { group, links })
        }
        _ => Err(NestError::Format(format!(
            "line {}: unknown graph type {gtype}",
            r.pos
        ))),
    }
}

fn write_skip(w: &mut ScWriter, lines: &[String], n: usize) {
    for i in 0..n {
        if let Some(s) = lines.get(i) {
            w.str(s);
        } else {
            w.str("0");
        }
    }
}

fn write_gly(w: &mut ScWriter, g: &ChfGly, v: i32) {
    match &g.glyph.data {
        GlyphData::Point { p } => w.point(*p),
        GlyphData::Line { start, end } => {
            w.point(*start);
            w.point(*end);
            if v > 6 {
                w.int(g.tabs.len() as i64);
                for (a, b) in &g.tabs {
                    w.point(*a);
                    w.point(*b);
                }
            }
        }
        GlyphData::Arc {
            center,
            radius,
            a0,
            a1,
        } => {
            w.point(*center);
            w.double(*radius);
            w.double(*a0);
            w.double(*a1);
        }
        GlyphData::Circle { center, radius } => {
            w.point(*center);
            w.double(*radius);
        }
        GlyphData::Ellipse {
            center,
            axis,
            ratio,
            t0,
            t1,
        } => {
            w.point(*center);
            w.point(*axis);
            w.double(*ratio);
            w.double(*t0);
            w.double(*t1);
        }
        GlyphData::LwPoly { flag, verts } => {
            w.int(*flag as i64);
            w.int(verts.len() as i64);
            for (p, b) in verts {
                w.point(*p);
                w.double(*b);
            }
        }
        GlyphData::Spline {
            ctrl,
            knots,
            u0,
            u1,
        } => {
            w.int(*u0);
            w.int(*u1);
            w.int(ctrl.len() as i64);
            for p in ctrl {
                w.point(*p);
            }
            w.int(knots.len() as i64);
            for x in knots {
                w.double(*x);
            }
        }
    }
}

fn write_contour(w: &mut ScWriter, c: &ChfContour, v: i32) {
    w.double(c.tol);
    w.str("<Glyphs>");
    if old_version(v) {
        write_skip(w, &c.skipped_glyphs, 10);
    }
    w.double(c.length);
    w.point(c.bbox_min);
    w.point(c.bbox_max);
    w.point(c.start);
    w.point(c.end);
    w.int(c.glys.len() as i64);
    for (i, g) in c.glys.iter().enumerate() {
        w.tag_int("####Gly: ", (i + 1) as i64);
        w.int(g.dir as i64);
        w.int(g.glyph.kind.code() as i64);
        write_gly(w, g, v);
        if old_version(v) {
            write_skip(w, &g.skipped, 3);
        }
    }
    if v > 6 {
        w.int(c.seg_kind as i64);
        w.int(c.seg_table.len() as i64);
        for &(ln, f1, f2) in &c.seg_table {
            w.double(ln);
            w.bool(f1);
            w.bool(f2);
        }
    }
    if v > 7 {
        w.str("<Vision Feature>");
        w.bool(c.vision);
        w.str("<End Vision Feature>");
    }
    w.str("<End Glyphs>");
    w.int(c.layer as i64);
    w.int(c.flag88 as i64);
    w.str("<Crafts>");
    if old_version(v) {
        write_skip(w, &c.skipped_crafts, 20);
    }
    w.int(c.kerf_side as i64);
    w.double(c.kerf_width);
    w.str("<PWM Control>");
    w.int(c.pwm_mode as i64);
    w.int(c.pwm_pairs.len() as i64);
    for &(a, b) in &c.pwm_pairs {
        w.double(a);
        w.double(b);
    }
    w.int(c.pwm_switch.len() as i64);
    for &x in &c.pwm_switch {
        w.double(x);
    }
    w.str("<End PWM Control>");
    w.double(c.start_param);
    w.double(c.overcut);
    w.str("<GuideCurve Para>");
    w.int(c.lead_in.kind as i64);
    w.double(c.lead_in.angle);
    w.double(c.lead_in.length);
    if v >= 2 {
        w.double(c.lead_in.radius);
    }
    w.bool(c.lead_corner);
    if v >= 6 {
        w.int(c.lead_out.kind as i64);
        w.double(c.lead_out.angle);
        w.double(c.lead_out.length);
        w.double(c.lead_out.radius);
    }
    w.str("<End GuideCurve Para>");
    if v > 2 {
        w.str("<coolPos Para>");
        w.int(c.cool_pos.len() as i64);
        for &x in &c.cool_pos {
            w.double(x);
        }
        w.str("<End coolPos Para>");
    }
    w.str("<End Crafts>");
}

fn write_group_body(w: &mut ScWriter, g: &ChfGroup, v: i32) {
    if old_version(v) {
        write_skip(w, &g.skipped, 3);
    }
    w.double(g.length);
    w.point(g.bbox_min);
    w.point(g.bbox_max);
    w.point(g.start);
    w.point(g.end);
    w.int(g.elems.len() as i64);
    for (i, e) in g.elems.iter().enumerate() {
        w.tag_int("####Group elem NO:", (i + 1) as i64);
        write_contour(w, e, v);
    }
    w.int(g.layer as i64);
    w.int(g.flag88 as i64);
}

fn write_graph(w: &mut ScWriter, g: &ChfGraph, v: i32) {
    match g {
        ChfGraph::Contour(c) => {
            w.int(G_CONTOUR as i64);
            write_contour(w, c, v);
        }
        ChfGraph::Group(grp) => {
            w.int(G_GROUP as i64);
            write_group_body(w, grp, v);
        }
        ChfGraph::Scan {
            group,
            paths,
            e0,
            skipped,
        } => {
            w.int(G_SCAN as i64);
            write_group_body(w, group, v);
            w.str("<Scan path>");
            if old_version(v) {
                write_skip(w, skipped, 5);
            }
            w.int(paths.len() as i64);
            for (i, p) in paths.iter().enumerate() {
                w.tag_int("####Path:", (i + 1) as i64);
                write_contour(w, p, v);
            }
            if v > 8 {
                w.int(*e0 as i64);
            }
            w.str("<End Scan path>");
        }
        ChfGraph::Text {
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
            w.int(G_TEXT as i64);
            if old_version(v) {
                write_skip(w, skipped, 5);
            }
            w.point(*pos);
            w.double(*v140);
            w.double(*v148);
            w.double(*v150);
            w.str(text);
            w.str("<Text para>");
            w.str(font);
            w.double(*p108);
            w.double(*p110);
            w.double(*p118);
            w.str("<End Text para>");
            if v < 4 {
                w.int(*layer as i64);
                w.int(*flag88 as i64);
            } else {
                let fallback = ChfGroup {
                    layer: *layer,
                    flag88: *flag88,
                    ..ChfGroup::default()
                };
                write_group_body(w, group.as_ref().unwrap_or(&fallback), v);
            }
        }
        ChfGraph::ContourEx { group, links } => {
            w.int(G_CONTOUREX as i64);
            write_group_body(w, group, v);
            w.int(links.len() as i64);
            for (i, lk) in links.iter().enumerate() {
                w.tag_int("####ContourEx link info:", (i + 1) as i64);
                w.int(lk.a as i64);
                w.int(lk.b as i64);
                w.double(lk.d08);
                w.double(lk.d10);
                w.double(lk.d38);
                w.double(lk.d40);
                match &lk.p18 {
                    LinkEnd::Pt(p) => w.point(*p),
                    LinkEnd::Raw(s) => w.str(s),
                }
                match &lk.p28 {
                    LinkEnd::Pt(p) => w.point(*p),
                    LinkEnd::Raw(s) => w.str(s),
                }
            }
        }
    }
}

// --------------------------------------------------------------------------- model <-> .chf

fn lead_to_model(l: &ChfLead, corner: bool) -> LeadParams {
    LeadParams {
        kind: l.kind,
        angle_deg: l.angle,
        length: l.length,
        radius: l.radius,
        at_corner: corner,
    }
}

fn craft_from_chf(c: &ChfContour, layer: i32) -> Craft {
    let mut cr = Craft::default();
    cr.layer = layer;
    cr.kerf_comp = c.kerf_side;
    cr.kerf_width = c.kerf_width;
    cr.lead_in = lead_to_model(&c.lead_in, c.lead_corner);
    cr.lead_out = lead_to_model(&c.lead_out, false);
    if c.pwm_mode == 1 {
        cr.micro_joints = c
            .pwm_pairs
            .iter()
            .map(|&(p, w)| MicroJoint::new(p * c.length, w))
            .collect();
    }
    if !c.cool_pos.is_empty() {
        cr.cool_points = c
            .cool_pos
            .iter()
            .map(|&s| CoolPoint::ArcLength(s))
            .collect();
    }
    if c.start_param.abs() > 1e-12 {
        cr.start_param = Some(c.start_param);
    }
    if c.overcut.abs() > 1e-12 {
        cr.overcut = Some(c.overcut);
    }
    cr
}

fn apply_craft(c: &mut ChfContour, cr: &Craft) {
    c.layer = cr.layer;
    c.kerf_side = cr.kerf_comp;
    c.kerf_width = cr.kerf_width;
    c.lead_in = ChfLead {
        kind: cr.lead_in.kind,
        angle: cr.lead_in.angle_deg,
        length: cr.lead_in.length,
        radius: cr.lead_in.radius,
    };
    c.lead_corner = cr.lead_in.at_corner;
    c.lead_out = ChfLead {
        kind: cr.lead_out.kind,
        angle: cr.lead_out.angle_deg,
        length: cr.lead_out.length,
        radius: cr.lead_out.radius,
    };
    if !cr.micro_joints.is_empty() || c.pwm_mode == 1 {
        let len = if c.length > 0.0 { c.length } else { 1.0 };
        c.pwm_pairs = cr
            .micro_joints
            .iter()
            .map(|m| (m.position / len, m.width))
            .collect();
    }
    let cool_arc: Vec<f64> = cr
        .cool_points
        .iter()
        .filter_map(|cp| match cp {
            CoolPoint::ArcLength(s) => Some(*s),
            CoolPoint::Point(_) => None,
        })
        .collect();
    if !cool_arc.is_empty() {
        c.cool_pos = cool_arc;
    }
    if let Some(sp) = cr.start_param {
        c.start_param = sp;
    }
    if let Some(oc) = cr.overcut {
        c.overcut = oc;
    }
}

fn contour_from_chf(c: &ChfContour) -> Contour {
    let mut segs: Vec<Segment> = Vec::new();
    let mut glyphs: Vec<Glyph> = Vec::with_capacity(c.glys.len());
    for g in &c.glys {
        segs.extend(glyph_segments(&g.glyph));
        glyphs.push(g.glyph.clone());
    }
    let closed = if let (Some(first), Some(last)) = (segs.first(), segs.last()) {
        first.start().dist_to(last.end()) <= c.tol.max(1e-9)
    } else {
        false
    };
    let mut ct = Contour::new(segs, closed);
    ct.layer = Some(c.layer);
    ct.set_source_glyphs(glyphs);
    ct
}

fn glys_from_segments(segs: &[Segment]) -> Vec<ChfGly> {
    let mut out = Vec::with_capacity(segs.len());
    for s in segs {
        match s {
            Segment::Line(l) => out.push(ChfGly {
                dir: 1,
                glyph: Glyph::new(
                    GlyphData::Line {
                        start: l.start,
                        end: l.end,
                    },
                    1,
                ),
                tabs: Vec::new(),
                skipped: Vec::new(),
            }),
            Segment::Arc(a) => {
                let c = a.center;
                let r = a.radius();
                let full = a.start.dist_to(a.end) < 1e-9;
                let a_s = (a.start.y - c.y).atan2(a.start.x - c.x);
                if full && a_s.abs() < 1e-9 {
                    let dir = if a.ccw { 1 } else { -1 };
                    out.push(ChfGly {
                        dir,
                        glyph: Glyph::new(
                            GlyphData::Circle {
                                center: c,
                                radius: r,
                            },
                            dir,
                        ),
                        tabs: Vec::new(),
                        skipped: Vec::new(),
                    });
                } else {
                    let sw = a.sweep();
                    if a.ccw {
                        out.push(ChfGly {
                            dir: 1,
                            glyph: Glyph::new(
                                GlyphData::Arc {
                                    center: c,
                                    radius: r,
                                    a0: a_s,
                                    a1: a_s + sw,
                                },
                                1,
                            ),
                            tabs: Vec::new(),
                            skipped: Vec::new(),
                        });
                    } else {
                        let a_e = (a.end.y - c.y).atan2(a.end.x - c.x);
                        out.push(ChfGly {
                            dir: -1,
                            glyph: Glyph::new(
                                GlyphData::Arc {
                                    center: c,
                                    radius: r,
                                    a0: a_e,
                                    a1: a_e - sw,
                                },
                                -1,
                            ),
                            tabs: Vec::new(),
                            skipped: Vec::new(),
                        });
                    }
                }
            }
        }
    }
    out
}

fn chf_from_contour(ct: &Contour, craft: &Craft) -> ChfContour {
    let mut c = ChfContour::default();
    if let Some(src) = ct.source_glyphs() {
        c.glys = src
            .iter()
            .map(|g| ChfGly {
                dir: g.dir,
                glyph: g.clone(),
                tabs: Vec::new(),
                skipped: Vec::new(),
            })
            .collect();
        c.length = py312_fsum(src.iter().map(glyph_length));
    } else {
        c.glys = glys_from_segments(&ct.segments);
        c.length = ct.length();
    }
    let bb = segments_bbox(&ct.segments);
    c.bbox_min = bb.min;
    c.bbox_max = bb.max;
    if let (Some(first), Some(last)) = (ct.segments.first(), ct.segments.last()) {
        c.start = first.start();
        c.end = last.end();
    }
    apply_craft(&mut c, ct.craft.as_ref().unwrap_or(craft));
    if let Some(lay) = ct.layer {
        c.layer = lay;
    }
    c
}

fn graph_contours(g: &ChfGraph) -> &[ChfContour] {
    match g {
        ChfGraph::Contour(c) => std::slice::from_ref(c),
        ChfGraph::Group(grp) => &grp.elems,
        ChfGraph::Scan { group, .. } => &group.elems,
        ChfGraph::ContourEx { group, .. } => &group.elems,
        ChfGraph::Text { group, .. } => group.as_ref().map(|x| x.elems.as_slice()).unwrap_or(&[]),
    }
}

fn graph_layer(g: &ChfGraph) -> i32 {
    match g {
        ChfGraph::Contour(c) => c.layer,
        ChfGraph::Group(grp) => grp.layer,
        ChfGraph::Scan { group, .. } => group.layer,
        ChfGraph::ContourEx { group, .. } => group.layer,
        ChfGraph::Text { group, layer, .. } => group.as_ref().map(|x| x.layer).unwrap_or(*layer),
    }
}

fn part_from_graph(g: &ChfGraph) -> Part {
    let cs = graph_contours(g);
    let layer = graph_layer(g);
    let mut contours: Vec<Contour> = cs.iter().map(contour_from_chf).collect();
    let craft = cs
        .first()
        .map(|c| craft_from_chf(c, layer))
        .unwrap_or_else(|| {
            let mut cr = Craft::default();
            cr.layer = layer;
            cr
        });
    for (ct, c) in contours.iter_mut().skip(1).zip(cs.iter().skip(1)) {
        let cr = craft_from_chf(
            c,
            if c.layer != cs[0].layer {
                c.layer
            } else {
                layer
            },
        );
        if cr != craft {
            ct.craft = Some(cr);
        }
    }
    let name = match g {
        ChfGraph::Contour(_) => "contour",
        ChfGraph::Group(_) => "group",
        ChfGraph::Text { .. } => "text",
        ChfGraph::Scan { .. } => "scan",
        ChfGraph::ContourEx { .. } => "contourex",
    };
    let mut p = Part::new(name, contours, craft);
    p.layer = Some(layer);
    p
}

fn graph_from_part(part: &Part) -> ChfGraph {
    let cs: Vec<ChfContour> = part
        .contours
        .iter()
        .map(|ct| chf_from_contour(ct, &part.craft))
        .collect();
    if cs.len() == 1 {
        return ChfGraph::Contour(cs.into_iter().next().unwrap());
    }
    let mut grp = ChfGroup {
        layer: part.layer.unwrap_or(part.craft.layer),
        flag88: 1,
        ..ChfGroup::default()
    };
    if !cs.is_empty() {
        let mut min_x = cs[0].bbox_min.x;
        let mut min_y = cs[0].bbox_min.y;
        let mut max_x = cs[0].bbox_max.x;
        let mut max_y = cs[0].bbox_max.y;
        for e in &cs[1..] {
            min_x = min_x.min(e.bbox_min.x);
            min_y = min_y.min(e.bbox_min.y);
            max_x = max_x.max(e.bbox_max.x);
            max_y = max_y.max(e.bbox_max.y);
        }
        grp.bbox_min = Point::new(min_x, min_y);
        grp.bbox_max = Point::new(max_x, max_y);
        grp.start = cs[0].start;
        grp.end = cs.last().unwrap().end;
    }
    grp.elems = cs;
    ChfGraph::Group(grp)
}

fn write_graphs(w: &mut ScWriter, tag: &str, parts: &[Part], v: i32) {
    w.str(tag);
    w.int(parts.len() as i64);
    for p in parts {
        let g = graph_from_part(p);
        write_graph(w, &g, v);
    }
}

fn read_graphs(r: &mut ScReader<'_>, v: i32) -> Result<Vec<Part>, NestError> {
    r.tag(None)?;
    let n = r.int()? as usize;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let gtype = r.int()? as i32;
        let g = read_graph(r, gtype, v)?;
        out.push(part_from_graph(&g));
    }
    Ok(out)
}

fn std_sheet_index(job: &NestJob) -> Option<usize> {
    job.sheets
        .iter()
        .position(|s| s.boundary.is_none() && s.holes.is_empty())
}

fn rederive_placements(job: &NestJob, lay: &mut SheetLayout, graphs: &[Part]) {
    let parts_by_id: BTreeMap<usize, &NestPart> = job.parts.iter().map(|p| (p.id, p)).collect();
    if lay
        .placements
        .iter()
        .any(|pl| !parts_by_id.contains_key(&pl.part_id))
    {
        return;
    }
    let counts: Vec<usize> = lay
        .placements
        .iter()
        .map(|pl| parts_by_id[&pl.part_id].parts.len())
        .collect();
    let total: usize = counts.iter().sum();
    if total != graphs.len() {
        return;
    }
    let mut k = 0usize;
    for (pl, c) in lay.placements.iter_mut().zip(counts) {
        let stored_slice = &graphs[k..k + c];
        k += c;
        let sbb = crate::shapes::part_bbox(stored_slice);
        let single_lay = SheetLayout {
            sheet_id: lay.sheet_id,
            placements: vec![*pl],
            utilization: 0.0,
        };
        let mine = layout_parts(job, &single_lay, (0.0, 0.0));
        let mbb = crate::shapes::part_bbox(&mine);
        if let (Some(sb), Some(mb)) = (sbb, mbb) {
            let sx = 0.5 * (sb[0] + sb[2]);
            let sy = 0.5 * (sb[1] + sb[3]);
            let mx = 0.5 * (mb[0] + mb[2]);
            let my = 0.5 * (mb[1] + mb[3]);
            pl.x += sx - mx;
            pl.y += sy - my;
        }
    }
}

fn compute_utilization(job: &NestJob, result: &mut NestResult) {
    let sheets_by_id: BTreeMap<usize, &NestSheet> = job.sheets.iter().map(|s| (s.id, s)).collect();
    let parts_by_id: BTreeMap<usize, &NestPart> = job.parts.iter().map(|p| (p.id, p)).collect();
    for lay in &mut result.layouts {
        let Some(sh) = sheets_by_id.get(&lay.sheet_id) else {
            continue;
        };
        let (full, _) = sheet_io_shapes(sh, 0.0, 0.05);
        let sheet_area = crate::shapes::shapes_area(&full);
        let part_area = py312_fsum(lay.placements.iter().filter_map(|pl| {
            parts_by_id.get(&pl.part_id).map(|np| {
                let s = crate::shapes::parts_to_io_shapes(&np.parts, 0.05);
                crate::shapes::shapes_area(&s)
            })
        }));
        lay.utilization = if sheet_area > 0.0 {
            part_area / sheet_area
        } else {
            0.0
        };
    }
}

/// Parse a `.nestproj` (`scFlie` GBK CRLF) byte slice into a [`NestJob`].
pub fn loads_nestproj(bytes: &[u8]) -> Result<NestJob, NestError> {
    let mut r = ScReader::new(bytes)?;
    let v = r.int()? as i32;
    if r.peek().as_deref() == Some("") {
        r.line()?; // skip the " " spacer line
    }
    let mut job = NestJob::default();

    r.tag(Some("<Begin Parts>"))?;
    let n_parts = r.int()? as usize;
    let mut nested: BTreeMap<usize, usize> = BTreeMap::new();
    for _ in 0..n_parts {
        r.tag(None)?; // Part_i
        let pid = r.int()? as usize;
        let qty = r.int()?.max(0) as usize;
        let nst = r.int()?.max(0) as usize;
        let name = r.wstring_raw()?;
        let parts = read_graphs(&mut r, v)?;
        job.parts.push(NestPart {
            id: pid,
            name,
            parts,
            quantity: qty,
            allow_mirror: false,
            rotations_deg: vec![0.0, 90.0, 180.0, 270.0],
            allow_in_hole: false,
        });
        nested.insert(pid, nst);
    }
    r.tag(Some("<End Parts>"))?;

    r.tag(Some("<Begin Sheets>"))?;
    let sw = r.double()?;
    let sh_h = r.double()?;
    let mut std_sheet = NestSheet {
        id: 0,
        name: "Rect Sheet".to_string(),
        width: sw,
        height: sh_h,
        quantity: STD_SHEET_QTY,
        boundary: None,
        holes: Vec::new(),
    };
    let n_sheets = r.int()?.max(0) as usize;
    let mut others = Vec::new();
    for _ in 0..n_sheets.saturating_sub(1) {
        r.tag(None)?; // Sheet_i
        let sid = r.int()? as usize;
        let qty = r.int()?.max(0) as usize;
        let _used = r.int()?;
        let name = r.wstring_raw()?;
        let is_rect = r.bool()?;
        let mut w = r.double()?;
        let mut h = r.double()?;
        let graphs = read_graphs(&mut r, v)?;
        let (boundary, holes) = if !is_rect && !graphs.is_empty() {
            let cs: Vec<Contour> = graphs
                .iter()
                .flat_map(|p| p.contours.iter().cloned())
                .collect();
            let rec = crate::shapes::recognize_shapes(&cs);
            if let Some(bb) = crate::shapes::part_bbox(&graphs) {
                w = bb[2] - bb[0];
                h = bb[3] - bb[1];
            }
            if let Some(first) = rec.into_iter().next() {
                (Some(first.outer), first.holes)
            } else {
                (None, Vec::new())
            }
        } else {
            (None, Vec::new())
        };
        others.push(NestSheet {
            id: sid,
            name,
            width: w,
            height: h,
            quantity: qty,
            boundary,
            holes,
        });
    }
    r.tag(Some("<End Sheets>"))?;
    std_sheet.id = if others.iter().all(|s| s.id != 0) {
        0
    } else {
        others.iter().map(|s| s.id).max().unwrap_or(0) + 1
    };
    job.sheets.push(std_sheet);
    job.sheets.extend(others);

    r.tag(Some("<Begin NestResults>"))?;
    let nres = r.int()? as usize;
    let mut result = NestResult {
        layouts: Vec::with_capacity(nres),
        placed: job
            .parts
            .iter()
            .map(|p| (p.id, nested.get(&p.id).copied().unwrap_or(0)))
            .collect(),
    };
    let mut raw_layouts: Vec<(SheetLayout, Vec<Part>)> = Vec::with_capacity(nres);
    for _ in 0..nres {
        r.tag(None)?; // Result_i
        let sid = r.int()? as usize;
        let _name = r.wstring_raw()?;
        let n_pl = r.int()? as usize;
        let mut lay = SheetLayout {
            sheet_id: sid,
            placements: Vec::with_capacity(n_pl),
            utilization: 0.0,
        };
        for _ in 0..n_pl {
            let pid = r.int()? as usize;
            let ang = r.double()?;
            let pt = r.point()?;
            lay.placements.push(Placement {
                part_id: pid,
                x: pt.x,
                y: pt.y,
                angle_deg: ang,
                mirrored: false,
            });
        }
        let graphs = read_graphs(&mut r, v)?;
        raw_layouts.push((lay, graphs));
    }
    r.tag(Some("<End NestResults>"))?;
    if r.peek().as_deref() == Some("<BeginMirrors>") {
        r.tag(Some("<Begin Mirrors>"))?;
        let count = r.int()? as usize;
        for _ in 0..count {
            let s = r.line()?;
            if let Some((li_s, pi_s)) = s.split_once(',')
                && let (Ok(li), Ok(pi)) = (li_s.parse::<usize>(), pi_s.parse::<usize>())
                && let Some((lay, _)) = raw_layouts.get_mut(li)
                && let Some(pl) = lay.placements.get_mut(pi)
            {
                pl.mirrored = true;
            }
        }
        r.tag(Some("<End Mirrors>"))?;
    }
    r.eof()?;
    for (mut lay, graphs) in raw_layouts {
        rederive_placements(&job, &mut lay, &graphs);
        result.layouts.push(lay);
    }

    if nres > 0 {
        compute_utilization(&job, &mut result);
    }
    job.result = result;
    Ok(job)
}

/// Serialize a [`NestJob`] to `.nestproj` (`scFlie` GBK CRLF) bytes.
pub fn dumps_nestproj(job: &NestJob) -> Result<Vec<u8>, NestError> {
    let v = NESTPROJ_VERSION;
    let mut w = ScWriter::new();
    w.int(v as i64);
    w.str(" ");

    w.str("<Begin Parts>");
    w.int(job.parts.len() as i64);
    for (i, p) in job.parts.iter().enumerate() {
        w.tag_int("Part_", (i + 1) as i64);
        w.int(p.id as i64);
        w.int(p.quantity as i64);
        w.int(job.result.placed.get(&p.id).copied().unwrap_or(0) as i64);
        w.str(&p.name);
        write_graphs(&mut w, "Part Graphs", &p.parts, v);
    }
    w.str("<End Parts>");

    w.str("<Begin Sheets>");
    let si = std_sheet_index(job);
    let fallback_std = NestSheet {
        id: 0,
        name: "Rect Sheet".into(),
        width: 1500.0,
        height: 3000.0,
        quantity: STD_SHEET_QTY,
        boundary: None,
        holes: Vec::new(),
    };
    let std = si.map(|idx| &job.sheets[idx]).unwrap_or(&fallback_std);
    w.double(std.width);
    w.double(std.height);
    let others: Vec<&NestSheet> = job
        .sheets
        .iter()
        .enumerate()
        .filter(|(k, _)| Some(*k) != si)
        .map(|(_, s)| s)
        .collect();
    w.int((others.len() + 1) as i64);
    let mut used: BTreeMap<usize, usize> = BTreeMap::new();
    for lay in &job.result.layouts {
        *used.entry(lay.sheet_id).or_insert(0) += 1;
    }
    for (i, s) in others.iter().enumerate() {
        w.tag_int("Sheet_", (i + 2) as i64);
        w.int(s.id as i64);
        w.int(s.quantity as i64);
        w.int(used.get(&s.id).copied().unwrap_or(0) as i64);
        w.str(&s.name);
        let is_rect = s.boundary.is_none() && s.holes.is_empty();
        w.bool(is_rect);
        let mut outline_parts: Vec<Part> = Vec::new();
        let (mut sw, mut sh) = (s.width, s.height);
        if !is_rect {
            let mut cs = Vec::new();
            if let Some(ref b) = s.boundary {
                cs.push(b.clone());
            }
            for h in &s.holes {
                cs.push(h.clone());
            }
            let (full, _) = sheet_io_shapes(s, 0.0, 0.05);
            if let Some(bb) = shapes_bbox(&full) {
                sw = bb[2] - bb[0];
                sh = bb[3] - bb[1];
            }
            outline_parts.push(Part::new(&s.name, cs, Craft::default()));
        }
        w.double(sw);
        w.double(sh);
        write_graphs(&mut w, "Sheet Graphs", &outline_parts, v);
    }
    w.str("<End Sheets>");

    w.str("<Begin NestResults>");
    w.int(job.result.layouts.len() as i64);
    for (i, lay) in job.result.layouts.iter().enumerate() {
        w.tag_int("Result_", (i + 1) as i64);
        w.int(lay.sheet_id as i64);
        w.str(&format!("Result_{}", i + 1));
        w.int(lay.placements.len() as i64);
        for pl in &lay.placements {
            w.int(pl.part_id as i64);
            w.double(pl.angle_deg);
            w.point(Point::new(pl.x, pl.y));
        }
        let placed = layout_parts(job, lay, (0.0, 0.0));
        write_graphs(&mut w, "Result Graphs", &placed, v);
    }
    w.str("<End NestResults>");
    let mut mirror_pairs: Vec<(usize, usize)> = Vec::new();
    for (li, lay) in job.result.layouts.iter().enumerate() {
        for (pi, pl) in lay.placements.iter().enumerate() {
            if pl.mirrored {
                mirror_pairs.push((li, pi));
            }
        }
    }
    if !mirror_pairs.is_empty() {
        w.str("<Begin Mirrors>");
        w.int(mirror_pairs.len() as i64);
        for (li, pi) in mirror_pairs {
            w.str(&format!("{li},{pi}"));
        }
        w.str("<End Mirrors>");
    }
    w.eof();
    Ok(w.into_bytes())
}

pub fn load_nestproj(path: &Path) -> Result<NestJob, NestError> {
    let bytes = std::fs::read(path).map_err(|e| NestError::Io(e.to_string()))?;
    loads_nestproj(&bytes)
}

pub fn save_nestproj(path: &Path, job: &NestJob) -> Result<(), NestError> {
    let bytes = dumps_nestproj(job)?;
    std::fs::write(path, bytes).map_err(|e| NestError::Io(e.to_string()))
}
