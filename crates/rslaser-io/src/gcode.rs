//! Modal `G0..G3` / `G20`/`G21` / `G90`/`G91` / `M3..M5` / `S` / `F` G-code parser and exporter.
//! Matches the `Output.nc` (juicy-gcode default flavor) dialect of `rebuild/rslaser/io/gcode.py`.

use rslaser_model::{Arc, Contour, Craft, Document, Line, Part, Point, Segment};
use std::path::Path;
use thiserror::Error;

const EOL: &str = "\r\n";

#[derive(Debug, Error)]
pub enum GcodeError {
    #[error("io error: {0}")]
    Io(String),
    #[error("gcode parse error: {0}")]
    Parse(String),
}

#[inline]
fn fmt4(v: f64) -> String {
    let s = format!("{v:.4}");
    if s == "-0.0000" {
        "0.0000".to_string()
    } else {
        s
    }
}

fn format_move(seg: &Segment) -> String {
    let end = seg.end();
    match seg {
        Segment::Line(_) => format!("G01 X{} Y{}", fmt4(end.x), fmt4(end.y)),
        Segment::Arc(a) => {
            let i = a.center.x - a.start.x;
            let j = a.center.y - a.start.y;
            let g = if a.ccw { "G03" } else { "G02" };
            format!(
                "{g} X{} Y{} I{} J{}",
                fmt4(end.x),
                fmt4(end.y),
                fmt4(i),
                fmt4(j)
            )
        }
    }
}

fn push_split_full_circle(seg: &Segment, out: &mut Vec<Segment>) {
    if let Segment::Arc(a) = seg
        && a.start.dist_to(a.end) < 1e-9
    {
        let mid = a.point_at(0.5);
        out.push(Segment::Arc(Arc::new(a.start, mid, a.center, a.ccw)));
        out.push(Segment::Arc(Arc::new(mid, a.end, a.center, a.ccw)));
        return;
    }
    out.push(*seg);
}

fn strip_comments(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_paren = false;
    for ch in raw.chars() {
        if in_paren {
            if ch == ')' {
                in_paren = false;
            }
            continue;
        }
        match ch {
            '(' => in_paren = true,
            ';' => break,
            _ => out.push(ch),
        }
    }
    out
}

fn parse_words(line: &str) -> Vec<(char, f64)> {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut words = Vec::new();
    while i < bytes.len() {
        let ch = bytes[i];
        if ch.is_ascii_alphabetic() {
            let letter = (ch as char).to_ascii_uppercase();
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let start = i;
            if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
                i += 1;
            }
            let mut has_digit = false;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                has_digit = true;
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b'.' {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    has_digit = true;
                    i += 1;
                }
            }
            if has_digit
                && let Ok(val) = line[start..i].parse::<f64>()
                && val.is_finite()
            {
                words.push((letter, val));
            }
            continue;
        }
        i += 1;
    }
    words
}

/// Parse modal G-code (`G0..G3`, `G20`/`G21`, `G90`/`G91`, `I`/`J`/`R`, `M3`/`M4`/`M5`/`M7`/`M9`,
/// `S`, `F`, `Z<=0`) into a [`Document`]. Each laser-on run becomes one contour/part.
pub fn parse_gcode(text: &str) -> Result<Document, GcodeError> {
    let mut x = 0.0_f64;
    let mut y = 0.0_f64;
    let mut z = 1.0_f64;
    let mut absolute = true;
    let mut unit_scale = 1.0_f64; // G21 mm default, G20 inches (25.4)
    let mut mode = 0_i32;
    let mut laser = false;
    let mut cur: Vec<Segment> = Vec::new();
    let mut contours: Vec<Contour> = Vec::new();

    let flush = |cur: &mut Vec<Segment>, contours: &mut Vec<Contour>| {
        if !cur.is_empty() {
            let start = cur[0].start();
            let end = cur.last().unwrap().end();
            let closed = start.dist_to(end) < 1e-3;
            contours.push(Contour::new(std::mem::take(cur), closed));
        }
    };

    for raw in text.lines() {
        let stripped = strip_comments(raw);
        let line = stripped.trim();
        if line.is_empty() {
            continue;
        }
        let words = parse_words(line);
        let mut wx = None;
        let mut wy = None;
        let mut wz = None;
        let mut wi = None;
        let mut wj = None;
        let mut wr = None;

        for (w, v) in words {
            match w {
                'G' => {
                    let g = v.round_ties_even() as i32;
                    match g {
                        0..=3 => mode = g,
                        20 => unit_scale = 25.4,
                        21 => unit_scale = 1.0,
                        90 => absolute = true,
                        91 => absolute = false,
                        _ => {}
                    }
                }
                'M' => {
                    let m = v.round_ties_even() as i32;
                    match m {
                        3 | 4 | 7 => laser = true,
                        5 | 9 => {
                            laser = false;
                            flush(&mut cur, &mut contours);
                        }
                        _ => {}
                    }
                }
                'X' => wx = Some(v),
                'Y' => wy = Some(v),
                'Z' => wz = Some(v),
                'I' => wi = Some(v),
                'J' => wj = Some(v),
                'R' => wr = Some(v),
                _ => {} // 'S', 'F', 'N', etc. accepted as modal words
            }
        }

        if let Some(zv) = wz {
            let zs = zv * unit_scale;
            z = if absolute { zs } else { z + zs };
            let new_laser = z <= 0.0;
            if laser && !new_laser {
                flush(&mut cur, &mut contours);
            }
            laser = new_laser;
        }

        if wx.is_none() && wy.is_none() {
            continue;
        }

        let nx = match wx {
            Some(v) if absolute => v * unit_scale,
            Some(v) => x + v * unit_scale,
            None => x,
        };
        let ny = match wy {
            Some(v) if absolute => v * unit_scale,
            Some(v) => y + v * unit_scale,
            None => y,
        };

        if mode == 0 || !laser {
            flush(&mut cur, &mut contours);
        } else if mode == 1 {
            let p0 = Point::new(x, y);
            let p1 = Point::new(nx, ny);
            if p0.dist_to(p1) > 1e-12 {
                cur.push(Segment::Line(Line::new(p0, p1)));
            }
        } else {
            let p0 = Point::new(x, y);
            let p1 = Point::new(nx, ny);
            let center = if let Some(rv) = wr
                && wi.is_none()
                && wj.is_none()
            {
                let r = rv * unit_scale;
                let ch = p0.dist_to(p1);
                if ch < 1e-12 {
                    x = nx;
                    y = ny;
                    continue;
                }
                let h = (r * r - ch * ch / 4.0).max(0.0).sqrt();
                let mx = 0.5 * (x + nx);
                let my = 0.5 * (y + ny);
                let ux = -(ny - y) / ch;
                let uy = (nx - x) / ch;
                let sgn = if (mode == 3) == (r > 0.0) { 1.0 } else { -1.0 };
                Point::new(mx + ux * h * sgn, my + uy * h * sgn)
            } else {
                let i_off = wi.unwrap_or(0.0) * unit_scale;
                let j_off = wj.unwrap_or(0.0) * unit_scale;
                Point::new(x + i_off, y + j_off)
            };
            cur.push(Segment::Arc(Arc::new(p0, p1, center, mode == 3)));
        }
        x = nx;
        y = ny;
    }

    flush(&mut cur, &mut contours);

    let mut doc = Document::default();
    for (i, c) in contours.into_iter().enumerate() {
        doc.parts
            .push(Part::new(format!("nc#{i}"), vec![c], Craft::default()));
    }
    Ok(doc)
}

/// Export every contour of every part in document order (`Output.nc` / juicy-gcode dialect, CRLF).
pub fn document_to_gcode(doc: &Document) -> String {
    document_to_gcode_with_feed(doc, 10.0)
}

/// Export a [`Document`] with an explicit cut feedrate (mm/min).
pub fn document_to_gcode_with_feed(doc: &Document, feed: f64) -> String {
    let mut out = vec![
        "G17".to_string(),
        "G90".to_string(),
        "G0 Z1".to_string(),
        "G0 X0 Y0".to_string(),
    ];
    let mut expanded = Vec::new();
    for part in &doc.parts {
        for c in &part.contours {
            let Some(first) = c.segments.first() else {
                continue;
            };
            let start = first.start();
            out.push("G00 Z1".to_string());
            out.push(format!("G00 X{} Y{}", fmt4(start.x), fmt4(start.y)));
            out.push(format!("G01 Z0 F{feed:.2}"));
            expanded.clear();
            for seg in &c.segments {
                push_split_full_circle(seg, &mut expanded);
            }
            for seg in &expanded {
                out.push(format_move(seg));
            }
        }
    }
    out.push("G0 Z1".to_string());
    let mut text = out.join(EOL);
    text.push_str(EOL);
    text
}

pub fn import_gcode(path: &Path) -> Result<Document, GcodeError> {
    let text = std::fs::read_to_string(path).map_err(|e| GcodeError::Io(e.to_string()))?;
    parse_gcode(&text)
}

pub fn export_gcode(path: &Path, doc: &Document) -> Result<(), GcodeError> {
    std::fs::write(path, document_to_gcode(doc)).map_err(|e| GcodeError::Io(e.to_string()))
}
