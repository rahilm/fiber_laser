//! Pure-Rust OpenType/TrueType text shaping & outlining (`skrifa`, `read-fonts`, `rustybuzz`,
//! `unicode-bidi`) with bundled Noto CJK/Arabic subsets and faux-bold/oblique transforms.

use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::float::single::SingleFloatOverlay;
use i_overlay::mesh::float::outline::offset::OutlineOffset;
use i_overlay::mesh::float::style::{LineJoin, OutlineStyle};
use rslaser_model::{Contour, Line, Point, Segment};
use rustybuzz::ttf_parser::Tag;
use rustybuzz::{Direction, Face, Feature, UnicodeBuffer};
use serde::{Deserialize, Serialize};
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{FontRef, GlyphId, MetadataProvider};
use unicode_bidi::{BidiInfo, Level};

const MAX_PIECES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BundledFont {
    NotoSansSc,
    NotoSansArabic,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TextOptions {
    pub height_mm: f64,
    pub letter_spacing: f64,
    pub bold_offset_mm: f64,
    pub oblique_deg: f64,
    pub tol: f64,
}

impl Default for TextOptions {
    fn default() -> Self {
        Self {
            height_mm: 10.0,
            letter_spacing: 0.0,
            bold_offset_mm: 0.0,
            oblique_deg: 0.0,
            tol: 0.05,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShapedGlyph {
    pub glyph_id: u32,
    pub cluster: u32,
    pub x_advance: f32,
    pub y_advance: f32,
    pub x_offset: f32,
    pub y_offset: f32,
}

pub fn bundled_font_bytes(font: BundledFont) -> &'static [u8] {
    match font {
        BundledFont::NotoSansSc => {
            include_bytes!("../../../../assets/fonts/NotoSansSC-Regular-subset.otf")
        }
        BundledFont::NotoSansArabic => {
            include_bytes!("../../../../assets/fonts/NotoSansArabic-Regular-subset.ttf")
        }
    }
}

fn default_features() -> [Feature; 2] {
    [
        Feature::new(Tag::from_bytes(b"kern"), 1, ..),
        Feature::new(Tag::from_bytes(b"liga"), 1, ..),
    ]
}

fn shape_with_bidi(font_bytes: &[u8], text: &str) -> Result<(Vec<ShapedGlyph>, i32), String> {
    let face = Face::from_slice(font_bytes, 0).ok_or_else(|| "invalid font face".to_string())?;
    let upem = face.units_per_em();
    let features = default_features();
    let mut out = Vec::new();

    if text.is_empty() {
        return Ok((out, upem));
    }

    let bidi = BidiInfo::new(text, None);
    for para in &bidi.paragraphs {
        let line_range = para.range.clone();
        let (levels, runs) = bidi.visual_runs(para, line_range);
        for run in runs {
            let slice = &text[run.clone()];
            if slice.is_empty() {
                continue;
            }
            let level: Level = levels[run.start];
            let mut buf = UnicodeBuffer::new();
            buf.push_str(slice);
            buf.set_direction(if level.is_rtl() {
                Direction::RightToLeft
            } else {
                Direction::LeftToRight
            });
            buf.guess_segment_properties();
            let shaped = rustybuzz::shape(&face, &features, buf);
            let infos = shaped.glyph_infos();
            let positions = shaped.glyph_positions();
            for (info, pos) in infos.iter().zip(positions.iter()) {
                out.push(ShapedGlyph {
                    glyph_id: info.glyph_id,
                    cluster: (run.start as u32) + info.cluster,
                    x_advance: pos.x_advance as f32,
                    y_advance: pos.y_advance as f32,
                    x_offset: pos.x_offset as f32,
                    y_offset: pos.y_offset as f32,
                });
            }
        }
    }
    Ok((out, upem))
}

pub fn shape_text(font_bytes: &[u8], text: &str) -> Result<Vec<ShapedGlyph>, String> {
    let (glyphs, _upem) = shape_with_bidi(font_bytes, text)?;
    Ok(glyphs)
}

struct FlattenPen {
    tol: f64,
    scale: f64,
    shear: f64,
    tx: f64,
    ty: f64,
    contours: Vec<Vec<[f64; 2]>>,
    cur: Vec<[f64; 2]>,
}

impl FlattenPen {
    fn new(tol: f64, scale: f64, shear: f64, tx: f64, ty: f64) -> Self {
        Self {
            tol: tol.max(1e-6),
            scale,
            shear,
            tx,
            ty,
            contours: Vec::new(),
            cur: Vec::new(),
        }
    }

    #[inline]
    fn xform(&self, x: f32, y: f32) -> [f64; 2] {
        let sx = (x as f64) * self.scale;
        let sy = (y as f64) * self.scale;
        let py = sy + self.ty;
        let px = sx + self.tx + py * self.shear;
        [px, py]
    }

    fn flush(&mut self) {
        let mut pts = std::mem::take(&mut self.cur);
        if pts.len() >= 2 {
            let first = pts[0];
            let last = *pts.last().unwrap();
            if (first[0] - last[0]).hypot(first[1] - last[1]) < 1e-9 {
                pts.pop();
            }
        }
        if pts.len() >= 3 {
            self.contours.push(pts);
        }
    }
}

impl OutlinePen for FlattenPen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.flush();
        self.cur.push(self.xform(x, y));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.cur.push(self.xform(x, y));
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        let Some(&p0) = self.cur.last() else {
            return;
        };
        let q1 = self.xform(cx0, cy0);
        let q2 = self.xform(x, y);
        let m = (p0[0] - 2.0 * q1[0] + q2[0]).hypot(p0[1] - 2.0 * q1[1] + q2[1]);
        let n = ((0.25 * m / self.tol).sqrt().ceil() as usize).clamp(1, MAX_PIECES);
        for i in 1..=n {
            let t = (i as f64) / (n as f64);
            let u = 1.0 - t;
            self.cur.push([
                u * u * p0[0] + 2.0 * u * t * q1[0] + t * t * q2[0],
                u * u * p0[1] + 2.0 * u * t * q1[1] + t * t * q2[1],
            ]);
        }
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        let Some(&p0) = self.cur.last() else {
            return;
        };
        let q1 = self.xform(cx0, cy0);
        let q2 = self.xform(cx1, cy1);
        let q3 = self.xform(x, y);
        let m1 = (p0[0] - 2.0 * q1[0] + q2[0]).hypot(p0[1] - 2.0 * q1[1] + q2[1]);
        let m2 = (q1[0] - 2.0 * q2[0] + q3[0]).hypot(q1[1] - 2.0 * q2[1] + q3[1]);
        let m = m1.max(m2);
        let n = ((0.75 * m / self.tol).sqrt().ceil() as usize).clamp(1, MAX_PIECES);
        for i in 1..=n {
            let t = (i as f64) / (n as f64);
            let u = 1.0 - t;
            let u2 = u * u;
            let t2 = t * t;
            self.cur.push([
                u2 * u * p0[0] + 3.0 * u2 * t * q1[0] + 3.0 * u * t2 * q2[0] + t2 * t * q3[0],
                u2 * u * p0[1] + 3.0 * u2 * t * q1[1] + 3.0 * u * t2 * q2[1] + t2 * t * q3[1],
            ]);
        }
    }

    fn close(&mut self) {
        self.flush();
    }
}

fn rings_to_contours(rings: Vec<Vec<[f64; 2]>>) -> Vec<Contour> {
    rings
        .into_iter()
        .filter_map(|pts| {
            if pts.len() < 3 {
                return None;
            }
            let n = pts.len();
            let mut segs = Vec::with_capacity(n);
            for i in 0..n {
                let a = Point::new(pts[i][0], pts[i][1]);
                let b = Point::new(pts[(i + 1) % n][0], pts[(i + 1) % n][1]);
                if a.dist_to(b) > 1e-9 {
                    segs.push(Segment::Line(Line::new(a, b)));
                }
            }
            if segs.len() >= 3 {
                Some(Contour::new(segs, true))
            } else {
                None
            }
        })
        .collect()
}

pub fn text_to_contours(
    font_bytes: &[u8],
    text: &str,
    opts: &TextOptions,
) -> Result<Vec<Contour>, String> {
    let (shaped, upem) = shape_with_bidi(font_bytes, text)?;
    if shaped.is_empty() {
        return Ok(Vec::new());
    }
    let font = FontRef::from_index(font_bytes, 0).map_err(|e| e.to_string())?;
    let outlines = font.outline_glyphs();
    let scale = opts.height_mm / (upem.max(1) as f64);
    let shear = opts.oblique_deg.to_radians().tan();
    let tol = opts.tol.max(1e-4);

    let mut rings: Vec<Vec<[f64; 2]>> = Vec::new();
    let mut pen_x = 0.0_f64;
    let mut pen_y = 0.0_f64;

    for g in shaped {
        let tx = pen_x + (g.x_offset as f64) * scale;
        let ty = pen_y + (g.y_offset as f64) * scale;
        if let Some(glyph) = outlines.get(GlyphId::new(g.glyph_id)) {
            let mut pen = FlattenPen::new(tol, scale, shear, tx, ty);
            let settings = DrawSettings::unhinted(Size::unscaled(), LocationRef::default());
            if glyph.draw(settings, &mut pen).is_ok() {
                rings.extend(pen.contours);
            }
        }
        pen_x += (g.x_advance as f64) * scale + opts.letter_spacing;
        pen_y += (g.y_advance as f64) * scale;
    }

    if rings.is_empty() {
        return Ok(Vec::new());
    }

    let final_rings = if opts.bold_offset_mm.abs() > 1e-6 {
        let empty: Vec<Vec<[f64; 2]>> = Vec::new();
        let unioned = rings.overlay(&empty, OverlayRule::Union, FillRule::NonZero);
        let mut style = OutlineStyle::new(opts.bold_offset_mm);
        style.join = LineJoin::Miter(0.1);
        let offset_shapes = unioned.outline(&style);
        let out: Vec<Vec<[f64; 2]>> = offset_shapes
            .into_iter()
            .flat_map(|shape| shape.into_iter())
            .collect();
        if out.is_empty() { rings } else { out }
    } else {
        rings
    };

    Ok(rings_to_contours(final_rings))
}
