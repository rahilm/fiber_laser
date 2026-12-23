//! DXF text, `MTEXT` parsing, Win32 `GGO_BEZIER` TrueType/CFF outline extraction (`read-fonts` +
//! `skrifa`), `rustybuzz`-shaped modern text outlines, and compact `.shx`/`.lff` stroke fonts.

use crate::dxf_import::DxfError;
use read_fonts::tables::glyf::{Glyph as GlyfGlyph, SimpleGlyph};
use read_fonts::tables::loca::Loca;
use read_fonts::types::GlyphId;
use read_fonts::{FontRef as ReadFontRef, TableProvider};
use rslaser_geom::curves::glyph_segments;
use rslaser_model::{Contour, Glyph, GlyphData, Line, Point, Segment};
use rustybuzz::{Face as RbFace, UnicodeBuffer};
use skrifa::FontRef as SkrifaFontRef;
use skrifa::MetadataProvider;
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};

pub const _TEXT_CLOSE_TOL: f64 = 0.01;
const TEXT_MIN_STEP: f64 = 1e-4;
const MAX_FLATTEN_PIECES: usize = 256;

/// Bundled fallback font (Noto Sans SC subset, OpenType/CFF, 1.76 MB) matching `rebuild`.
pub static BUNDLED_NOTO_SC: &[u8] =
    include_bytes!("../../../assets/fonts/NotoSansSC-Regular-subset.otf");

/// Strip AutoCAD `MTEXT` formatting codes (`\P`, `{\f...;}`, `\H...;`, `\W...;`, `\S...;`, etc.)
/// into plain text with `\n` line breaks.
pub fn mtext_to_plain(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut out = String::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        match ch {
            '{' | '}' => {
                i += 1;
            }
            '\\' if i + 1 < chars.len() => {
                let next = chars[i + 1];
                match next {
                    '\\' | '{' | '}' => {
                        out.push(next);
                        i += 2;
                    }
                    'P' | 'p' if next == 'P' => {
                        out.push('\n');
                        i += 2;
                    }
                    '~' => {
                        out.push(' ');
                        i += 2;
                    }
                    'L' | 'l' | 'O' | 'o' | 'K' | 'k' | 'N' => {
                        if next == 'N' {
                            out.push('\n');
                        }
                        i += 2;
                    }
                    // Parameterized inline codes terminated by `;`
                    'f' | 'F' | 'H' | 'h' | 'W' | 'w' | 'Q' | 'q' | 'T' | 't' | 'C' | 'c' | 'A'
                    | 'a' | 'p' => {
                        i += 2;
                        while i < chars.len() && chars[i] != ';' {
                            i += 1;
                        }
                        if i < chars.len() {
                            i += 1;
                        }
                    }
                    // Stacked fraction: \Snum^den; or \Snum/den;
                    'S' | 's' => {
                        i += 2;
                        let mut frac = String::new();
                        while i < chars.len() && chars[i] != ';' {
                            let c = chars[i];
                            if c == '^' || c == '#' {
                                frac.push('/');
                            } else {
                                frac.push(c);
                            }
                            i += 1;
                        }
                        if i < chars.len() {
                            i += 1;
                        }
                        out.push_str(&frac);
                    }
                    // Unicode escape \U+XXXX
                    'U' | 'u' if i + 6 < chars.len() && chars[i + 2] == '+' => {
                        let hex: String = chars[i + 3..i + 7].iter().collect();
                        if let Ok(cp) = u32::from_str_radix(&hex, 16)
                            && let Some(uc) = char::from_u32(cp)
                        {
                            out.push(uc);
                            i += 7;
                        } else {
                            i += 2;
                        }
                    }
                    _ => {
                        i += 2;
                    }
                }
            }
            '%' if i + 2 < chars.len() && chars[i + 1] == '%' => {
                match chars[i + 2] {
                    'c' | 'C' => out.push('∅'),
                    'd' | 'D' => out.push('°'),
                    'p' | 'P' => out.push('±'),
                    '%' => out.push('%'),
                    _ => {}
                }
                i += 3;
            }
            _ => {
                out.push(ch);
                i += 1;
            }
        }
    }
    out
}

/// Parsed inline run from modern `MTEXT` (`\P`, `\H`, `\W`, `\f`, `\S`).
#[derive(Debug, Clone)]
pub struct MTextRun {
    pub text: String,
    pub height_factor: f64,
    pub width_factor: f64,
    pub _font: Option<String>,
    pub line_index: usize,
}

/// Parse modern `MTEXT` inline control codes into styled runs per line.
pub fn parse_mtext_runs(raw: &str) -> Vec<MTextRun> {
    #[derive(Clone)]
    struct StyleState {
        height_factor: f64,
        width_factor: f64,
        font: Option<String>,
    }
    let chars: Vec<char> = raw.chars().collect();
    let mut stack: Vec<StyleState> = vec![StyleState {
        height_factor: 1.0,
        width_factor: 1.0,
        font: None,
    }];
    let mut runs = Vec::new();
    let mut cur = String::new();
    let mut line_index = 0usize;

    let flush = |cur: &mut String, st: &StyleState, line_index: usize, runs: &mut Vec<MTextRun>| {
        if !cur.is_empty() {
            runs.push(MTextRun {
                text: std::mem::take(cur),
                height_factor: st.height_factor,
                width_factor: st.width_factor,
                _font: st.font.clone(),
                line_index,
            });
        }
    };

    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        match ch {
            '{' => {
                let top = stack.last().unwrap().clone();
                stack.push(top);
                i += 1;
            }
            '}' => {
                flush(&mut cur, stack.last().unwrap(), line_index, &mut runs);
                if stack.len() > 1 {
                    stack.pop();
                }
                i += 1;
            }
            '\\' if i + 1 < chars.len() => {
                let next = chars[i + 1];
                match next {
                    '\\' | '{' | '}' => {
                        cur.push(next);
                        i += 2;
                    }
                    'P' | 'N' => {
                        flush(&mut cur, stack.last().unwrap(), line_index, &mut runs);
                        line_index += 1;
                        i += 2;
                    }
                    '~' => {
                        cur.push(' ');
                        i += 2;
                    }
                    'H' | 'h' | 'W' | 'w' | 'f' | 'F' | 'S' | 's' | 'Q' | 'q' | 'T' | 't' | 'C'
                    | 'c' | 'A' | 'a' | 'p' => {
                        i += 2;
                        let mut arg = String::new();
                        while i < chars.len() && chars[i] != ';' {
                            arg.push(chars[i]);
                            i += 1;
                        }
                        if i < chars.len() {
                            i += 1;
                        }
                        match next {
                            'H' | 'h' => {
                                flush(&mut cur, stack.last().unwrap(), line_index, &mut runs);
                                let num = arg.trim_end_matches(['x', 'X']);
                                if let Ok(v) = num.parse::<f64>()
                                    && v > 0.0
                                {
                                    stack.last_mut().unwrap().height_factor = v;
                                }
                            }
                            'W' | 'w' => {
                                flush(&mut cur, stack.last().unwrap(), line_index, &mut runs);
                                let num = arg.trim_end_matches(['x', 'X']);
                                if let Ok(v) = num.parse::<f64>()
                                    && v > 0.0
                                {
                                    stack.last_mut().unwrap().width_factor = v;
                                }
                            }
                            'f' | 'F' => {
                                flush(&mut cur, stack.last().unwrap(), line_index, &mut runs);
                                if let Some(fam) = arg.split('|').next()
                                    && !fam.is_empty()
                                {
                                    stack.last_mut().unwrap().font = Some(fam.to_string());
                                }
                            }
                            'S' | 's' => {
                                for c in arg.chars() {
                                    if c == '^' || c == '#' {
                                        cur.push('/');
                                    } else {
                                        cur.push(c);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {
                        i += 2;
                    }
                }
            }
            '\n' => {
                flush(&mut cur, stack.last().unwrap(), line_index, &mut runs);
                line_index += 1;
                i += 1;
            }
            '\r' => {
                i += 1;
            }
            _ => {
                cur.push(ch);
                i += 1;
            }
        }
    }
    flush(&mut cur, stack.last().unwrap(), line_index, &mut runs);
    runs
}

// --------------------------------------------------------------------------- .lff / .shx stroke fonts

/// Read stroke segments for `text` from an `.shx` (AutoCAD-86 shapes) or `.lff` (LibreCAD font)
/// file. Falls back gracefully to a built-in minimal single-stroke vector font when unrecognized.
pub fn read_shx_lff_glyphs(font_bytes: &[u8], text: &str, height_mm: f64) -> Vec<Line> {
    if text.is_empty() || height_mm <= 0.0 {
        return Vec::new();
    }
    if let Ok(s) = std::str::from_utf8(font_bytes)
        && s.contains('[')
        && s.contains(']')
        && s.contains(';')
    {
        return parse_lff_glyphs(s, text, height_mm);
    }
    if font_bytes.starts_with(b"AutoCAD-86 shapes") {
        let lines = parse_shx_glyphs(font_bytes, text, height_mm);
        if !lines.is_empty() {
            return lines;
        }
    }
    fallback_stroke_glyphs(text, height_mm)
}

fn parse_lff_glyphs(src: &str, text: &str, height_mm: f64) -> Vec<Line> {
    let mut glyph_map: indexmap::IndexMap<u32, Vec<Line>> = indexmap::IndexMap::new();
    let mut letter_spacing = 3.0_f64;
    let mut word_spacing = 6.75_f64;
    let mut cur_cp: Option<u32> = None;

    for raw in src.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix('#') {
            let r = rest.trim();
            if let Some(v) = r.strip_prefix("LetterSpacing:")
                && let Ok(n) = v.trim().parse::<f64>()
            {
                letter_spacing = n;
            } else if let Some(v) = r.strip_prefix("WordSpacing:")
                && let Ok(n) = v.trim().parse::<f64>()
            {
                word_spacing = n;
            }
            continue;
        }
        if let Some(inner) = line.strip_prefix('[').and_then(|s| s.split(']').next())
            && let Ok(cp) = u32::from_str_radix(inner.trim(), 16)
        {
            cur_cp = Some(cp);
            glyph_map.entry(cp).or_default();
            continue;
        }
        if let Some(cp) = cur_cp {
            let mut pts = Vec::new();
            for tok in line.split(';') {
                let t = tok.trim();
                if t.is_empty() || t.starts_with('A') || t.starts_with('a') {
                    continue;
                }
                if let Some((xs, ys)) = t.split_once(',')
                    && let (Ok(x), Ok(y)) = (xs.trim().parse::<f64>(), ys.trim().parse::<f64>())
                {
                    pts.push(Point::new(x, y));
                }
            }
            let entry = glyph_map.entry(cp).or_default();
            for w in pts.windows(2) {
                entry.push(Line::new(w[0], w[1]));
            }
        }
    }

    let scale = height_mm / 9.0; // standard LFF cap height is 9 units
    let mut pen_x = 0.0;
    let mut out = Vec::new();
    for ch in text.chars() {
        if ch == ' ' {
            pen_x += word_spacing * scale;
            continue;
        }
        let cp = ch as u32;
        if let Some(lines) = glyph_map.get(&cp) {
            let mut max_x = 0.0_f64;
            for l in lines {
                max_x = max_x.max(l.start.x).max(l.end.x);
                out.push(Line::new(
                    Point::new(pen_x + l.start.x * scale, l.start.y * scale),
                    Point::new(pen_x + l.end.x * scale, l.end.y * scale),
                ));
            }
            pen_x += (max_x + letter_spacing) * scale;
        } else {
            let fb = fallback_stroke_glyphs(&ch.to_string(), height_mm);
            for l in fb {
                out.push(Line::new(
                    Point::new(pen_x + l.start.x, l.start.y),
                    Point::new(pen_x + l.end.x, l.end.y),
                ));
            }
            pen_x += height_mm * 0.7;
        }
    }
    out
}

fn parse_shx_glyphs(bytes: &[u8], text: &str, height_mm: f64) -> Vec<Line> {
    // Minimal AutoCAD-86 shapes 1.0/1.1 header scanner:
    // Header ends at 0x1A (SUB). Followed by start_code u16, end_code u16, count u16,
    // and count entries of (code u16, length u16), then shape bytecode records.
    let Some(sub_pos) = bytes.iter().position(|&b| b == 0x1A) else {
        return Vec::new();
    };
    let mut p = sub_pos + 1;
    if p + 6 > bytes.len() {
        return Vec::new();
    }
    let _start = u16::from_le_bytes([bytes[p], bytes[p + 1]]);
    let _end = u16::from_le_bytes([bytes[p + 2], bytes[p + 3]]);
    let count = u16::from_le_bytes([bytes[p + 4], bytes[p + 5]]) as usize;
    p += 6;
    if p + count * 4 > bytes.len() {
        return Vec::new();
    }
    let mut index = Vec::with_capacity(count);
    for _ in 0..count {
        let code = u16::from_le_bytes([bytes[p], bytes[p + 1]]);
        let len = u16::from_le_bytes([bytes[p + 2], bytes[p + 3]]) as usize;
        p += 4;
        index.push((code, len));
    }
    let mut shapes: indexmap::IndexMap<u16, &[u8]> = indexmap::IndexMap::new();
    for (code, len) in index {
        if p + len <= bytes.len() {
            shapes.insert(code, &bytes[p..p + len]);
        }
        p += len;
    }

    let mut scale = height_mm / 8.0;
    if let Some(info) = shapes.get(&0)
        && let Some(nul) = info.iter().position(|&b| b == 0)
        && nul + 1 < info.len()
        && info[nul + 1] > 0
    {
        scale = height_mm / (info[nul + 1] as f64);
    }

    let dir_vecs: [(f64, f64); 16] = [
        (1.0, 0.0),
        (1.0, 0.5),
        (1.0, 1.0),
        (0.5, 1.0),
        (0.0, 1.0),
        (-0.5, 1.0),
        (-1.0, 1.0),
        (-1.0, 0.5),
        (-1.0, 0.0),
        (-1.0, -0.5),
        (-1.0, -1.0),
        (-0.5, -1.0),
        (0.0, -1.0),
        (0.5, -1.0),
        (1.0, -1.0),
        (1.0, -0.5),
    ];

    let mut pen_x = 0.0;
    let mut out = Vec::new();
    for ch in text.chars() {
        let code = ch as u16;
        let Some(raw) = shapes.get(&code) else {
            pen_x += height_mm * 0.6;
            continue;
        };
        let Some(nul) = raw.iter().position(|&b| b == 0) else {
            continue;
        };
        let data = &raw[nul + 1..];
        let mut i = 0;
        let mut x = pen_x;
        let mut y = 0.0;
        let mut pen_down = true;
        let mut st = scale;
        let mut stack: Vec<(f64, f64)> = Vec::new();
        while i < data.len() {
            let op = data[i];
            i += 1;
            match op {
                0 => break,
                1 => pen_down = true,
                2 => pen_down = false,
                3 => {
                    if i < data.len() && data[i] > 0 {
                        st /= data[i] as f64;
                    }
                    i += 1;
                }
                4 => {
                    if i < data.len() {
                        st *= data[i] as f64;
                    }
                    i += 1;
                }
                5 => stack.push((x, y)),
                6 => {
                    if let Some((sx, sy)) = stack.pop() {
                        x = sx;
                        y = sy;
                    }
                }
                8 => {
                    if i + 1 < data.len() {
                        let dx = (data[i] as i8) as f64 * st;
                        let dy = (data[i + 1] as i8) as f64 * st;
                        let nx = x + dx;
                        let ny = y + dy;
                        if pen_down {
                            out.push(Line::new(Point::new(x, y), Point::new(nx, ny)));
                        }
                        x = nx;
                        y = ny;
                        i += 2;
                    }
                }
                _ => {
                    let len = (op >> 4) as f64;
                    let dir = (op & 0x0F) as usize;
                    if len > 0.0 {
                        let (vx, vy) = dir_vecs[dir];
                        let nx = x + vx * len * st;
                        let ny = y + vy * len * st;
                        if pen_down {
                            out.push(Line::new(Point::new(x, y), Point::new(nx, ny)));
                        }
                        x = nx;
                        y = ny;
                    }
                }
            }
        }
        pen_x = x.max(pen_x + height_mm * 0.4);
    }
    out
}

fn fallback_stroke_glyphs(text: &str, height_mm: f64) -> Vec<Line> {
    let w = height_mm * 0.6;
    let step = height_mm * 0.8;
    let mut out = Vec::new();
    for (idx, ch) in text.chars().enumerate() {
        let ox = idx as f64 * step;
        let pt = |u: f64, v: f64| Point::new(ox + u * w, v * height_mm);
        let segs: &[(f64, f64, f64, f64)] = match ch.to_ascii_uppercase() {
            'H' => &[
                (0.0, 0.0, 0.0, 1.0),
                (1.0, 0.0, 1.0, 1.0),
                (0.0, 0.5, 1.0, 0.5),
            ],
            'E' => &[
                (0.0, 0.0, 0.0, 1.0),
                (0.0, 1.0, 1.0, 1.0),
                (0.0, 0.5, 0.8, 0.5),
                (0.0, 0.0, 1.0, 0.0),
            ],
            'L' => &[(0.0, 1.0, 0.0, 0.0), (0.0, 0.0, 1.0, 0.0)],
            'O' | '0' => &[
                (0.0, 0.0, 1.0, 0.0),
                (1.0, 0.0, 1.0, 1.0),
                (1.0, 1.0, 0.0, 1.0),
                (0.0, 1.0, 0.0, 0.0),
            ],
            'A' => &[
                (0.0, 0.0, 0.5, 1.0),
                (0.5, 1.0, 1.0, 0.0),
                (0.2, 0.4, 0.8, 0.4),
            ],
            ' ' => &[],
            _ => &[
                (0.0, 0.0, 1.0, 0.0),
                (1.0, 0.0, 1.0, 1.0),
                (1.0, 1.0, 0.0, 1.0),
                (0.0, 1.0, 0.0, 0.0),
            ],
        };
        for &(x0, y0, x1, y1) in segs {
            out.push(Line::new(pt(x0, y0), pt(x1, y1)));
        }
    }
    out
}

// --------------------------------------------------------------------------- GGO_BEZIER records

#[derive(Clone)]
enum BezRec {
    Line(Vec<Point>),
    Cubic(Vec<Point>),
}

struct RawContour {
    start: Point,
    recs: Vec<BezRec>,
}

/// Convert one TrueType contour (`ON_CURVE` flags) to Win32 `GetGlyphOutlineW(GGO_BEZIER)`
/// records (`TT_PRIM_LINE` = 1, `TT_PRIM_CSPLINE` = 3 with quadratic->cubic 2/3 promotion).
fn tt_contour_to_records(pts: &[Point], on: &[bool]) -> RawContour {
    let n = pts.len();
    let k0 = on.iter().position(|&f| f);
    let (start, seq): (Point, Vec<(Point, bool)>) = match k0 {
        None => (
            Point::new(
                0.5 * (pts[0].x + pts[n - 1].x),
                0.5 * (pts[0].y + pts[n - 1].y),
            ),
            pts.iter().map(|&p| (p, false)).collect(),
        ),
        Some(idx) => (
            pts[idx],
            (1..n)
                .map(|i| {
                    let k = (idx + i) % n;
                    (pts[k], on[k])
                })
                .collect(),
        ),
    };

    let mut recs = Vec::new();
    let mut cur = start;
    let mut i = 0;
    let m = seq.len();
    while i < m {
        if seq[i].1 {
            let mut run = Vec::new();
            while i < m && seq[i].1 {
                run.push(seq[i].0);
                i += 1;
            }
            cur = *run.last().unwrap();
            recs.push(BezRec::Line(run));
        } else {
            let mut offs = Vec::new();
            while i < m && !seq[i].1 {
                offs.push(seq[i].0);
                i += 1;
            }
            let end = if i < m {
                let p = seq[i].0;
                i += 1;
                p
            } else {
                start
            };
            let mut ctrl = Vec::with_capacity(offs.len() * 3);
            let mut p0 = cur;
            for (j, &q) in offs.iter().enumerate() {
                let p3 = if j + 1 == offs.len() {
                    end
                } else {
                    Point::new(0.5 * (q.x + offs[j + 1].x), 0.5 * (q.y + offs[j + 1].y))
                };
                let c1 = Point::new(
                    p0.x + (2.0 / 3.0) * (q.x - p0.x),
                    p0.y + (2.0 / 3.0) * (q.y - p0.y),
                );
                let c2 = Point::new(
                    p3.x + (2.0 / 3.0) * (q.x - p3.x),
                    p3.y + (2.0 / 3.0) * (q.y - p3.y),
                );
                ctrl.push(c1);
                ctrl.push(c2);
                ctrl.push(p3);
                p0 = p3;
            }
            recs.push(BezRec::Cubic(ctrl));
            cur = end;
        }
    }
    RawContour { start, recs }
}

/// Convert `RawContour` records to source [`Glyph`]s (`_record_glyphs` in `dxf_import.py`).
fn record_glyphs(rc: &RawContour) -> Vec<Glyph> {
    let mut out = Vec::new();
    let mut cur = rc.start;
    let mut all = rc.recs.clone();
    all.push(BezRec::Line(vec![rc.start]));
    for rec in all {
        match rec {
            BezRec::Line(pts) => {
                let mut prev = cur;
                for p in pts {
                    if (p.x - prev.x).abs() >= TEXT_MIN_STEP
                        || (p.y - prev.y).abs() >= TEXT_MIN_STEP
                    {
                        out.push(Glyph::new(
                            GlyphData::Line {
                                start: prev,
                                end: p,
                            },
                            1,
                        ));
                    }
                    prev = p;
                }
                cur = prev;
            }
            BezRec::Cubic(pts) => {
                let mut lst = Vec::with_capacity(pts.len() + 1);
                lst.push(cur);
                lst.extend(pts);
                if lst.len() == 2 {
                    out.push(Glyph::new(
                        GlyphData::Line {
                            start: lst[0],
                            end: lst[1],
                        },
                        1,
                    ));
                } else {
                    let p_cnt = (lst.len() - 1) / 3;
                    if p_cnt > 0 {
                        let mut knots = Vec::with_capacity(2 + (p_cnt + 1) * 3);
                        knots.push(0.0);
                        for k in 0..=p_cnt {
                            let kv = k as f64 / p_cnt as f64;
                            knots.push(kv);
                            knots.push(kv);
                            knots.push(kv);
                        }
                        knots.push(1.0);
                        out.push(Glyph::new(
                            GlyphData::Spline {
                                ctrl: lst.clone(),
                                knots,
                                u0: 0,
                                u1: 3,
                            },
                            1,
                        ));
                    }
                }
                cur = *lst.last().unwrap();
            }
        }
    }
    out
}

/// `skrifa::OutlinePen` collecting GGO_BEZIER-style cubic records for OpenType/CFF glyphs.
struct CffRecordPen {
    pen_x: f64,
    start: Option<Point>,
    cur: Point,
    recs: Vec<BezRec>,
    out: Vec<RawContour>,
}

impl CffRecordPen {
    fn new(pen_x: f64) -> Self {
        Self {
            pen_x,
            start: None,
            cur: Point::origin(),
            recs: Vec::new(),
            out: Vec::new(),
        }
    }

    fn sh(&self, x: f32, y: f32) -> Point {
        Point::new(x as f64 + self.pen_x, y as f64)
    }

    fn push_line(&mut self, p: Point) {
        if let Some(BezRec::Line(v)) = self.recs.last_mut() {
            v.push(p);
        } else {
            self.recs.push(BezRec::Line(vec![p]));
        }
        self.cur = p;
    }

    fn push_cubic(&mut self, c1: Point, c2: Point, p: Point) {
        if let Some(BezRec::Cubic(v)) = self.recs.last_mut() {
            v.push(c1);
            v.push(c2);
            v.push(p);
        } else {
            self.recs.push(BezRec::Cubic(vec![c1, c2, p]));
        }
        self.cur = p;
    }
}

impl OutlinePen for CffRecordPen {
    fn move_to(&mut self, x: f32, y: f32) {
        let p = self.sh(x, y);
        self.start = Some(p);
        self.cur = p;
        self.recs.clear();
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.sh(x, y);
        self.push_line(p);
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        let p0 = self.cur;
        let q = self.sh(cx0, cy0);
        let p3 = self.sh(x, y);
        let c1 = Point::new(
            p0.x + (2.0 / 3.0) * (q.x - p0.x),
            p0.y + (2.0 / 3.0) * (q.y - p0.y),
        );
        let c2 = Point::new(
            p3.x + (2.0 / 3.0) * (q.x - p3.x),
            p3.y + (2.0 / 3.0) * (q.y - p3.y),
        );
        self.push_cubic(c1, c2, p3);
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        let c1 = self.sh(cx0, cy0);
        let c2 = self.sh(cx1, cy1);
        let p = self.sh(x, y);
        self.push_cubic(c1, c2, p);
    }

    fn close(&mut self) {
        if let Some(st) = self.start.take()
            && !self.recs.is_empty()
        {
            self.out.push(RawContour {
                start: st,
                recs: std::mem::take(&mut self.recs),
            });
        }
        self.recs.clear();
    }
}

fn extract_simple_glyf_contours(
    sg: &SimpleGlyph<'_>,
    pen_x: f64,
    tx: f64,
    ty: f64,
) -> Vec<RawContour> {
    let ends: Vec<usize> = sg
        .end_pts_of_contours()
        .iter()
        .map(|e| e.get() as usize)
        .collect();
    let all_pts: Vec<(Point, bool)> = sg
        .points()
        .map(|p| {
            (
                Point::new(p.x as f64 + pen_x + tx, p.y as f64 + ty),
                p.on_curve,
            )
        })
        .collect();
    let mut out = Vec::new();
    let mut k = 0usize;
    for end in ends {
        if end < k || end >= all_pts.len() {
            break;
        }
        let slice = &all_pts[k..=end];
        k = end + 1;
        if slice.len() >= 2 {
            let pts: Vec<Point> = slice.iter().map(|(p, _)| *p).collect();
            let on: Vec<bool> = slice.iter().map(|(_, f)| *f).collect();
            out.push(tt_contour_to_records(&pts, &on));
        }
    }
    out
}

fn extract_glyf_records(
    font: &ReadFontRef<'_>,
    loca: &Loca<'_>,
    glyf: &read_fonts::tables::glyf::Glyf<'_>,
    gid: GlyphId,
    pen_x: f64,
    tx: f64,
    ty: f64,
    depth: usize,
) -> Vec<RawContour> {
    if depth > 8 {
        return Vec::new();
    }
    let Ok(Some(glyph)) = loca.get_glyf(gid, glyf) else {
        return Vec::new();
    };
    match glyph {
        GlyfGlyph::Simple(sg) => extract_simple_glyf_contours(&sg, pen_x, tx, ty),
        GlyfGlyph::Composite(cg) => {
            let mut out = Vec::new();
            for comp in cg.components() {
                let (cx, cy) = match comp.anchor {
                    read_fonts::tables::glyf::Anchor::Offset { x, y } => (x as f64, y as f64),
                    _ => (0.0, 0.0),
                };
                let sub_gid = GlyphId::new(comp.glyph.to_u32());
                out.extend(extract_glyf_records(
                    font,
                    loca,
                    glyf,
                    sub_gid,
                    pen_x,
                    tx + cx,
                    ty + cy,
                    depth + 1,
                ));
            }
            out
        }
    }
}

fn glyph_advance(font: &ReadFontRef<'_>, gid: u32) -> f64 {
    let Ok(hmtx) = font.hmtx() else {
        return 0.0;
    };
    let hmetrics = hmtx.h_metrics();
    if hmetrics.is_empty() {
        return 0.0;
    }
    let idx = (gid as usize).min(hmetrics.len() - 1);
    hmetrics[idx].advance.get() as f64
}

fn extract_raw_contours(font_bytes: &[u8], text: &str) -> Result<Vec<RawContour>, DxfError> {
    let rf = ReadFontRef::new(font_bytes).map_err(|e| DxfError::Parse(e.to_string()))?;
    let sf = SkrifaFontRef::new(font_bytes).map_err(|e| DxfError::Parse(e.to_string()))?;
    let charmap = sf.charmap();
    let has_glyf = rf.glyf().is_ok() && rf.head().is_ok();

    let mut raw = Vec::new();
    let mut pen_x = 0.0_f64;

    if has_glyf {
        let head = rf.head().map_err(|e| DxfError::Parse(e.to_string()))?;
        let is_long = head.index_to_loc_format() != 0;
        let loca = rf
            .loca(is_long)
            .map_err(|e| DxfError::Parse(e.to_string()))?;
        let glyf = rf.glyf().map_err(|e| DxfError::Parse(e.to_string()))?;
        for ch in text.chars() {
            let gid = charmap.map(ch).unwrap_or_default();
            raw.extend(extract_glyf_records(
                &rf,
                &loca,
                &glyf,
                GlyphId::new(gid.to_u32()),
                pen_x,
                0.0,
                0.0,
                0,
            ));
            pen_x += glyph_advance(&rf, gid.to_u32());
        }
    } else {
        let outlines = sf.outline_glyphs();
        for ch in text.chars() {
            let gid = charmap.map(ch).unwrap_or_default();
            if let Some(og) = outlines.get(gid) {
                let mut pen = CffRecordPen::new(pen_x);
                let _ = og.draw(
                    DrawSettings::unhinted(Size::unscaled(), LocationRef::default()),
                    &mut pen,
                );
                raw.extend(pen.out);
            }
            pen_x += glyph_advance(&rf, gid.to_u32());
        }
    }
    Ok(raw)
}

fn glyphs_to_contour(glyphs: Vec<Glyph>) -> Option<Contour> {
    let mut segs = Vec::new();
    for g in &glyphs {
        segs.extend(glyph_segments(g));
    }
    segs.retain(|s| s.length() > 1e-12 || s.is_arc());
    if segs.is_empty() {
        return None;
    }
    // Snap consecutive segment endpoints
    let mut snapped: Vec<Segment> = Vec::with_capacity(segs.len());
    for mut s in segs {
        if let Some(prev) = snapped.last()
            && prev.end() != s.start()
        {
            let p = prev.end();
            s = match s {
                Segment::Line(l) => Segment::Line(Line::new(p, l.end)),
                Segment::Arc(a) => Segment::Arc(rslaser_model::Arc::new(p, a.end, a.center, a.ccw)),
            };
        }
        snapped.push(s);
    }
    if snapped.len() > 1 {
        let start = snapped[0].start();
        if let Some(last) = snapped.last_mut()
            && last.end() != start
        {
            *last = match *last {
                Segment::Line(l) => Segment::Line(Line::new(l.start, start)),
                Segment::Arc(a) => rslaser_model::Segment::Arc(rslaser_model::Arc::new(
                    a.start, start, a.center, a.ccw,
                )),
            };
        }
    }
    let mut c = Contour::new(snapped, true);
    c.set_source_glyphs(glyphs);
    Some(c)
}

/// Extract TrueType/OpenType glyph contours matching Win32 `GGO_BEZIER` quadratic->cubic layout
/// via `read-fonts` (with `skrifa` fallback for CFF/OTF fonts).
pub fn ttf_outline_ggo_bezier(
    font_bytes: &[u8],
    ch: char,
    height_mm: f64,
) -> Result<Vec<Contour>, DxfError> {
    if height_mm <= 0.0 || ch.is_whitespace() {
        return Ok(Vec::new());
    }
    let mut s = String::new();
    s.push(ch);
    faithful_text_contours_from_font(font_bytes, &s, height_mm, Point::origin(), 0.0)
}

/// Faithful DXF `TEXT` / `MTEXT` contour builder matching `dxf_import._tt_text_contours`:
/// scales so that the outline height equals `height_mm`, rotates by `rotation_deg`, places font
/// origin at `insert`.
pub fn faithful_text_contours_from_font(
    font_bytes: &[u8],
    text: &str,
    height_mm: f64,
    insert: Point,
    rotation_deg: f64,
) -> Result<Vec<Contour>, DxfError> {
    if text.trim().is_empty() || height_mm <= 0.0 {
        return Ok(Vec::new());
    }
    let raw = extract_raw_contours(font_bytes, text)?;
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    let cs0: Vec<Vec<Glyph>> = raw.iter().map(record_glyphs).collect();
    let mut min_y = f64::INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for gl in &cs0 {
        for g in gl {
            for s in glyph_segments(g) {
                let a = s.start().y;
                let b = s.end().y;
                if a < min_y {
                    min_y = a;
                }
                if b < min_y {
                    min_y = b;
                }
                if a > max_y {
                    max_y = a;
                }
                if b > max_y {
                    max_y = b;
                }
            }
        }
    }
    let h0 = max_y - min_y;
    if !h0.is_finite() || h0 <= 1e-9 {
        return Ok(Vec::new());
    }
    let kk = height_mm / h0;
    let (sa, ca) = rotation_deg.to_radians().sin_cos();
    let tr = |p: Point| {
        let x = p.x * kk;
        let y = p.y * kk;
        Point::new(insert.x + x * ca - y * sa, insert.y + x * sa + y * ca)
    };

    let mut out = Vec::new();
    for gl in cs0 {
        let mut tg = Vec::with_capacity(gl.len());
        for g in gl {
            let data = match g.data {
                GlyphData::Line { start, end } => GlyphData::Line {
                    start: tr(start),
                    end: tr(end),
                },
                GlyphData::Spline {
                    ctrl,
                    knots,
                    u0,
                    u1,
                } => GlyphData::Spline {
                    ctrl: ctrl.into_iter().map(tr).collect(),
                    knots,
                    u0,
                    u1,
                },
                other => other,
            };
            tg.push(Glyph::new(data, 1));
        }
        if !tg.is_empty()
            && let Some(c) = glyphs_to_contour(tg)
        {
            out.push(c);
        }
    }
    Ok(out)
}

// --------------------------------------------------------------------------- Modern shaped text

/// Exact port of `rebuild/rslaser/cad/shaping.py::FlattenPen`.
struct FlattenPen {
    tol: f64,
    xf: [f64; 6], // (a, b, c, d, e, f): x' = a x + b y + e, y' = c x + d y + f
    cur: Vec<Point>,
    contours: Vec<Vec<Point>>,
}

impl FlattenPen {
    fn new(tol: f64, xf: [f64; 6]) -> Self {
        Self {
            tol: tol.max(1e-6),
            xf,
            cur: Vec::new(),
            contours: Vec::new(),
        }
    }

    #[inline]
    fn tr(&self, x: f32, y: f32) -> Point {
        let px = x as f64;
        let py = y as f64;
        Point::new(
            self.xf[0] * px + self.xf[1] * py + self.xf[4],
            self.xf[2] * px + self.xf[3] * py + self.xf[5],
        )
    }

    fn flush(&mut self) {
        let mut pts = std::mem::take(&mut self.cur);
        if pts.len() >= 2 && pts[0].dist_to(*pts.last().unwrap()) < 1e-9 {
            pts.pop();
        }
        if pts.len() >= 3 {
            self.contours.push(pts);
        }
    }
}

impl OutlinePen for FlattenPen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.flush();
        self.cur.push(self.tr(x, y));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.cur.push(self.tr(x, y));
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        let Some(&p0) = self.cur.last() else {
            return;
        };
        let q1 = self.tr(cx0, cy0);
        let q2 = self.tr(x, y);
        let m = (p0.x - 2.0 * q1.x + q2.x).hypot(p0.y - 2.0 * q1.y + q2.y);
        let n = ((0.25 * m / self.tol).sqrt().ceil() as usize).clamp(1, MAX_FLATTEN_PIECES);
        for i in 1..=n {
            let t = i as f64 / n as f64;
            let u = 1.0 - t;
            self.cur.push(Point::new(
                u * u * p0.x + 2.0 * u * t * q1.x + t * t * q2.x,
                u * u * p0.y + 2.0 * u * t * q1.y + t * t * q2.y,
            ));
        }
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        let Some(&p0) = self.cur.last() else {
            return;
        };
        let q1 = self.tr(cx0, cy0);
        let q2 = self.tr(cx1, cy1);
        let q3 = self.tr(x, y);
        let m1 = (p0.x - 2.0 * q1.x + q2.x).hypot(p0.y - 2.0 * q1.y + q2.y);
        let m2 = (q1.x - 2.0 * q2.x + q3.x).hypot(q1.y - 2.0 * q2.y + q3.y);
        let m = m1.max(m2);
        let n = ((0.75 * m / self.tol).sqrt().ceil() as usize).clamp(1, MAX_FLATTEN_PIECES);
        for i in 1..=n {
            let t = i as f64 / n as f64;
            let u = 1.0 - t;
            self.cur.push(Point::new(
                u * u * u * p0.x
                    + 3.0 * u * u * t * q1.x
                    + 3.0 * u * t * t * q2.x
                    + t * t * t * q3.x,
                u * u * u * p0.y
                    + 3.0 * u * u * t * q1.y
                    + 3.0 * u * t * t * q2.y
                    + t * t * t * q3.y,
            ));
        }
    }

    fn close(&mut self) {
        self.flush();
    }
}

/// Modern DXF `TEXT` / `MTEXT` contour builder using `rustybuzz` shaping + `skrifa` outlines +
/// `FlattenPen` with `cap_height` scaling (`dxf_modern.py` / `shaping.py`).
pub fn modern_text_contours_from_font(
    font_bytes: &[u8],
    text: &str,
    height_mm: f64,
    insert: Point,
    rotation_deg: f64,
    width_factor: f64,
) -> Result<Vec<Contour>, DxfError> {
    if text.trim().is_empty() || height_mm <= 0.0 {
        return Ok(Vec::new());
    }
    let rf = ReadFontRef::new(font_bytes).map_err(|e| DxfError::Parse(e.to_string()))?;
    let sf = SkrifaFontRef::new(font_bytes).map_err(|e| DxfError::Parse(e.to_string()))?;
    let upem = rf.head().map(|h| h.units_per_em() as f64).unwrap_or(1000.0);
    let (asc, desc) = if let Ok(os2) = rf.os2() {
        let a = os2.us_win_ascent() as f64;
        let d = os2.us_win_descent() as f64;
        if a > 0.0 || d > 0.0 {
            (a, d)
        } else if let Ok(hh) = rf.hhea() {
            (
                hh.ascender().to_i16() as f64,
                -(hh.descender().to_i16() as f64),
            )
        } else {
            (0.8 * upem, 0.2 * upem)
        }
    } else if let Ok(hh) = rf.hhea() {
        (
            hh.ascender().to_i16() as f64,
            -(hh.descender().to_i16() as f64),
        )
    } else {
        (0.8 * upem, 0.2 * upem)
    };
    let cell = (asc + desc).max(1e-9);
    let mut cap = rf
        .os2()
        .ok()
        .and_then(|o| o.s_cap_height())
        .map(|v| v as f64)
        .unwrap_or(0.0);
    let outlines = sf.outline_glyphs();
    let charmap = sf.charmap();
    if cap <= 0.0 {
        if let Some(gid) = charmap.map('H')
            && let Some(og) = outlines.get(gid)
        {
            let mut pen = FlattenPen::new(1.0, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
            let _ = og.draw(
                DrawSettings::unhinted(Size::unscaled(), LocationRef::default()),
                &mut pen,
            );
            cap = pen
                .contours
                .iter()
                .flat_map(|c| c.iter())
                .map(|p| p.y)
                .fold(0.0_f64, f64::max);
        }
        if cap <= 0.0 {
            cap = 0.7 * upem;
        }
    }

    let Some(rb_face) = RbFace::from_slice(font_bytes, 0) else {
        return Ok(Vec::new());
    };
    let mut buf = UnicodeBuffer::new();
    buf.push_str(text);
    buf.guess_segment_properties();
    let shaped = rustybuzz::shape(&rb_face, &[], buf);
    let infos = shaped.glyph_infos();
    let positions = shaped.glyph_positions();

    // tol_em = 1e-4 -> tol = 1e-4 * cell in font units (matches dxf_modern.py:322)
    let tol = 1e-4 * cell;
    let k = height_mm / cap.max(1e-9);
    let wf = if width_factor.abs() > 1e-9 {
        width_factor
    } else {
        1.0
    };
    let (sa, ca) = rotation_deg.to_radians().sin_cos();

    let mut pen_x = 0.0_f64;
    let mut out = Vec::new();
    for (info, pos) in infos.iter().zip(positions.iter()) {
        let gid = skrifa::GlyphId::new(info.glyph_id);
        let gx = pen_x + pos.x_offset as f64;
        let gy = pos.y_offset as f64;
        if let Some(og) = outlines.get(gid) {
            let mut pen = FlattenPen::new(tol, [1.0, 0.0, 0.0, 1.0, gx, gy]);
            let _ = og.draw(
                DrawSettings::unhinted(Size::unscaled(), LocationRef::default()),
                &mut pen,
            );
            pen.flush();
            for poly in pen.contours {
                let mut verts: Vec<(Point, f64)> = Vec::with_capacity(poly.len());
                for p in poly {
                    let sx = p.x * k * wf;
                    let sy = p.y * k;
                    let wp = Point::new(insert.x + sx * ca - sy * sa, insert.y + sx * sa + sy * ca);
                    if verts.last().is_none_or(|(prev, _)| prev.dist_to(wp) > 1e-9) {
                        verts.push((wp, 0.0));
                    }
                }
                if verts.len() > 2 && verts[0].0.dist_to(verts.last().unwrap().0) <= 1e-9 {
                    verts.pop();
                }
                if verts.len() < 3 {
                    continue;
                }
                let g = Glyph::new(GlyphData::LwPoly { flag: 1, verts }, 1);
                if let Some(c) = glyphs_to_contour(vec![g]) {
                    out.push(c);
                }
            }
        }
        pen_x += pos.x_advance as f64;
    }
    Ok(out)
}
