//! Clean AutoCAD R12 (`AC1009`) and R2000 (`AC1015`) DXF writer and direct
//! `mlaser_model::Part` converter for projected Onshape 2D profiles.

use crate::geometry::{ExtrudedProfile, ProjectedLoop, ProjectedPrim, profile_bbox};
use mlaser_model::{Arc as ModelArc, Contour, Craft, Line as ModelLine, Part, Point, Segment};
use serde_json::Value;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;
use tempfile::NamedTempFile;
use thiserror::Error;

const DEG_TOL: f64 = 1e-6;
const CLOSE_TOL_MM: f64 = 1e-4;

#[derive(Debug, Error)]
pub enum DxfOutError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("empty profile: {0}")]
    EmptyProfile(String),
    #[error("invalid DXF: {0}")]
    InvalidDxf(String),
}

fn iter_prims(profile: &ExtrudedProfile) -> impl Iterator<Item = &ProjectedPrim> {
    profile
        .outer
        .prims
        .iter()
        .chain(profile.holes.iter().flat_map(|h| h.prims.iter()))
}

fn fmt_num(v: f64) -> String {
    let clean = if v == 0.0 || v.abs() < 1e-12 { 0.0 } else { v };
    format!("{clean:.6}")
}

fn dist2(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

/// Remove consecutive duplicate vertices and detect whether the polyline is closed.
fn clean_polyline(pts: &[[f64; 2]]) -> (Vec<[f64; 2]>, bool) {
    let mut out: Vec<[f64; 2]> = Vec::with_capacity(pts.len());
    for &p in pts {
        if out.last().is_none_or(|&prev| dist2(prev, p) > DEG_TOL) {
            out.push(p);
        }
    }
    let closed = out.len() >= 3 && dist2(out[0], *out.last().unwrap()) <= CLOSE_TOL_MM;
    if closed {
        out.pop();
    }
    (out, closed)
}

/// Sanitize a part name or part number into a safe file name stem (no separators or reserved names).
pub fn safe_stem(text: &str, fallback: &str) -> String {
    let mut s = String::with_capacity(text.len());
    let mut last_underscore = false;
    for ch in text.chars() {
        let ok = ch.is_ascii_alphanumeric()
            || matches!(
                ch,
                '.' | '_' | ' ' | '+' | '=' | '#' | '@' | '(' | ')' | '[' | ']' | '-'
            );
        if ok {
            if ch == '_' {
                if !last_underscore {
                    s.push('_');
                    last_underscore = true;
                }
            } else {
                s.push(ch);
                last_underscore = false;
            }
        } else if !last_underscore {
            s.push('_');
            last_underscore = true;
        }
    }
    let trimmed = s.trim_matches(|c: char| c == ' ' || c == '.' || c == '_');
    let mut stem: String = trimmed.chars().take(80).collect();
    let upper = stem.to_ascii_uppercase();
    let reserved = matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper.len() == 4
            && upper.as_bytes()[3].is_ascii_digit());
    if reserved {
        stem.insert(0, '_');
    }
    if stem.is_empty() {
        fallback.to_string()
    } else {
        stem
    }
}

/// Render a projected profile as a clean AutoCAD R12 (`AC1009`) DXF string in millimetres
/// (layer `0` only, zero center marks/dimensions/text/construction geometry).
pub fn profile_to_dxf_string(profile: &ExtrudedProfile) -> Result<String, DxfOutError> {
    if profile.outer.prims.is_empty() && profile.holes.is_empty() {
        return Err(DxfOutError::EmptyProfile(profile.body_id.clone()));
    }
    let [x0, y0, x1, y1] = profile_bbox(profile);
    let mut out = String::with_capacity(4096);

    out.push_str("  0\nSECTION\n  2\nHEADER\n");
    out.push_str("  9\n$ACADVER\n  1\nAC1009\n");
    out.push_str("  9\n$MEASUREMENT\n 70\n     1\n");
    let _ = write!(
        out,
        "  9\n$EXTMIN\n 10\n{}\n 20\n{}\n 30\n0.0\n",
        fmt_num(x0),
        fmt_num(y0)
    );
    let _ = write!(
        out,
        "  9\n$EXTMAX\n 10\n{}\n 20\n{}\n 30\n0.0\n",
        fmt_num(x1),
        fmt_num(y1)
    );
    out.push_str("  0\nENDSEC\n");

    out.push_str("  0\nSECTION\n  2\nTABLES\n");
    out.push_str("  0\nTABLE\n  2\nLAYER\n 70\n     1\n");
    out.push_str("  0\nLAYER\n  2\n0\n 70\n     0\n 62\n     7\n  6\nCONTINUOUS\n");
    out.push_str("  0\nENDTAB\n  0\nENDSEC\n");

    out.push_str("  0\nSECTION\n  2\nENTITIES\n");
    for p in iter_prims(profile) {
        match p.kind.as_str() {
            "line" if p.pts.len() >= 2 => {
                let a = p.pts[0];
                let b = p.pts[p.pts.len() - 1];
                if dist2(a, b) <= DEG_TOL {
                    continue;
                }
                let _ = write!(
                    out,
                    "  0\nLINE\n  8\n0\n 10\n{}\n 20\n{}\n 30\n0.0\n 11\n{}\n 21\n{}\n 31\n0.0\n",
                    fmt_num(a[0]),
                    fmt_num(a[1]),
                    fmt_num(b[0]),
                    fmt_num(b[1])
                );
            }
            "circle" if p.radius > DEG_TOL && p.radius.is_finite() => {
                let _ = write!(
                    out,
                    "  0\nCIRCLE\n  8\n0\n 10\n{}\n 20\n{}\n 30\n0.0\n 40\n{}\n",
                    fmt_num(p.center[0]),
                    fmt_num(p.center[1]),
                    fmt_num(p.radius)
                );
            }
            "arc" if p.radius > DEG_TOL && p.radius.is_finite() => {
                let _ = write!(
                    out,
                    "  0\nARC\n  8\n0\n 10\n{}\n 20\n{}\n 30\n0.0\n 40\n{}\n 50\n{}\n 51\n{}\n",
                    fmt_num(p.center[0]),
                    fmt_num(p.center[1]),
                    fmt_num(p.radius),
                    fmt_num(p.a0),
                    fmt_num(p.a1)
                );
            }
            "poly" => {
                let (clean, closed) = clean_polyline(&p.pts);
                if clean.len() < 2 {
                    continue;
                }
                let flag = if closed { 1 } else { 0 };
                let _ = write!(
                    out,
                    "  0\nPOLYLINE\n  8\n0\n 66\n     1\n 10\n0.0\n 20\n0.0\n 30\n0.0\n 70\n     {flag}\n"
                );
                for pt in &clean {
                    let _ = write!(
                        out,
                        "  0\nVERTEX\n  8\n0\n 10\n{}\n 20\n{}\n 30\n0.0\n",
                        fmt_num(pt[0]),
                        fmt_num(pt[1])
                    );
                }
                out.push_str("  0\nSEQEND\n  8\n0\n");
            }
            _ => {}
        }
    }
    out.push_str("  0\nENDSEC\n  0\nEOF\n");
    Ok(out)
}

/// Render a projected profile as clean AutoCAD R12 (`AC1009`) DXF bytes in millimetres.
pub fn profile_to_dxf_bytes(profile: &ExtrudedProfile) -> Result<Vec<u8>, DxfOutError> {
    profile_to_dxf_string(profile).map(String::into_bytes)
}

/// Alias for [`profile_to_dxf_bytes`].
pub fn export_profile_r12_bytes(profile: &ExtrudedProfile) -> Result<Vec<u8>, DxfOutError> {
    profile_to_dxf_bytes(profile)
}

/// Render a projected profile as clean AutoCAD R2000 (`AC1015`) DXF bytes (`$INSUNITS = 4`).
pub fn export_profile_r2000_bytes(profile: &ExtrudedProfile) -> Result<Vec<u8>, DxfOutError> {
    if profile.outer.prims.is_empty() && profile.holes.is_empty() {
        return Err(DxfOutError::EmptyProfile(profile.body_id.clone()));
    }
    let [x0, y0, x1, y1] = profile_bbox(profile);
    let mut out = String::with_capacity(4096);
    let mut handle: u32 = 0x10;
    let mut next_h = || {
        let h = handle;
        handle += 1;
        format!("{h:X}")
    };

    out.push_str("  0\nSECTION\n  2\nHEADER\n");
    out.push_str("  9\n$ACADVER\n  1\nAC1015\n");
    out.push_str("  9\n$INSUNITS\n 70\n     4\n");
    out.push_str("  9\n$MEASUREMENT\n 70\n     1\n");
    let _ = write!(
        out,
        "  9\n$EXTMIN\n 10\n{}\n 20\n{}\n 30\n0.0\n",
        fmt_num(x0),
        fmt_num(y0)
    );
    let _ = write!(
        out,
        "  9\n$EXTMAX\n 10\n{}\n 20\n{}\n 30\n0.0\n",
        fmt_num(x1),
        fmt_num(y1)
    );
    out.push_str("  0\nENDSEC\n");

    out.push_str("  0\nSECTION\n  2\nTABLES\n");
    let _ = write!(
        out,
        "  0\nTABLE\n  2\nLAYER\n  5\n{}\n100\nAcDbSymbolTable\n 70\n     1\n",
        next_h()
    );
    let _ = write!(
        out,
        "  0\nLAYER\n  5\n{}\n100\nAcDbSymbolTableRecord\n100\nAcDbLayerTableRecord\n  2\n0\n 70\n     0\n 62\n     7\n  6\nCONTINUOUS\n",
        next_h()
    );
    out.push_str("  0\nENDTAB\n  0\nENDSEC\n");

    out.push_str("  0\nSECTION\n  2\nENTITIES\n");
    for p in iter_prims(profile) {
        match p.kind.as_str() {
            "line" if p.pts.len() >= 2 => {
                let a = p.pts[0];
                let b = p.pts[p.pts.len() - 1];
                if dist2(a, b) <= DEG_TOL {
                    continue;
                }
                let _ = write!(
                    out,
                    "  0\nLINE\n  5\n{}\n100\nAcDbEntity\n  8\n0\n100\nAcDbLine\n 10\n{}\n 20\n{}\n 30\n0.0\n 11\n{}\n 21\n{}\n 31\n0.0\n",
                    next_h(),
                    fmt_num(a[0]),
                    fmt_num(a[1]),
                    fmt_num(b[0]),
                    fmt_num(b[1])
                );
            }
            "circle" if p.radius > DEG_TOL && p.radius.is_finite() => {
                let _ = write!(
                    out,
                    "  0\nCIRCLE\n  5\n{}\n100\nAcDbEntity\n  8\n0\n100\nAcDbCircle\n 10\n{}\n 20\n{}\n 30\n0.0\n 40\n{}\n",
                    next_h(),
                    fmt_num(p.center[0]),
                    fmt_num(p.center[1]),
                    fmt_num(p.radius)
                );
            }
            "arc" if p.radius > DEG_TOL && p.radius.is_finite() => {
                let _ = write!(
                    out,
                    "  0\nARC\n  5\n{}\n100\nAcDbEntity\n  8\n0\n100\nAcDbCircle\n 10\n{}\n 20\n{}\n 30\n0.0\n 40\n{}\n100\nAcDbArc\n 50\n{}\n 51\n{}\n",
                    next_h(),
                    fmt_num(p.center[0]),
                    fmt_num(p.center[1]),
                    fmt_num(p.radius),
                    fmt_num(p.a0),
                    fmt_num(p.a1)
                );
            }
            "poly" => {
                let (clean, closed) = clean_polyline(&p.pts);
                if clean.len() < 2 {
                    continue;
                }
                let flag = if closed { 1 } else { 0 };
                let _ = write!(
                    out,
                    "  0\nLWPOLYLINE\n  5\n{}\n100\nAcDbEntity\n  8\n0\n100\nAcDbPolyline\n 90\n{}\n 70\n     {flag}\n",
                    next_h(),
                    clean.len()
                );
                for pt in &clean {
                    let _ = write!(out, " 10\n{}\n 20\n{}\n", fmt_num(pt[0]), fmt_num(pt[1]));
                }
            }
            _ => {}
        }
    }
    out.push_str("  0\nENDSEC\n  0\nEOF\n");
    Ok(out.into_bytes())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), DxfOutError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| DxfOutError::Io(e.error))?;
    Ok(())
}

pub fn export_profile_r12_dxf(profile: &ExtrudedProfile, path: &Path) -> Result<(), DxfOutError> {
    let bytes = export_profile_r12_bytes(profile)?;
    write_atomic(path, &bytes)
}

pub fn export_profile_r2000_dxf(profile: &ExtrudedProfile, path: &Path) -> Result<(), DxfOutError> {
    let bytes = export_profile_r2000_bytes(profile)?;
    write_atomic(path, &bytes)
}

fn loop_to_contour(lp: &ProjectedLoop, ox: f64, oy: f64) -> Option<Contour> {
    let mut segs: Vec<Segment> = Vec::new();
    for p in &lp.prims {
        match p.kind.as_str() {
            "line" if p.pts.len() >= 2 => {
                let a = [p.pts[0][0] - ox, p.pts[0][1] - oy];
                let b = [
                    p.pts[p.pts.len() - 1][0] - ox,
                    p.pts[p.pts.len() - 1][1] - oy,
                ];
                if dist2(a, b) > DEG_TOL {
                    segs.push(Segment::Line(ModelLine::new(
                        Point::new(a[0], a[1]),
                        Point::new(b[0], b[1]),
                    )));
                }
            }
            "circle" if p.radius > DEG_TOL && p.radius.is_finite() => {
                let c = Point::new(p.center[0] - ox, p.center[1] - oy);
                segs.push(Segment::Arc(ModelArc::from_center_radius_angles(
                    c,
                    p.radius,
                    0.0,
                    std::f64::consts::TAU,
                )));
            }
            "arc" if p.radius > DEG_TOL && p.radius.is_finite() => {
                let c = Point::new(p.center[0] - ox, p.center[1] - oy);
                let s_pt = p.start();
                let e_pt = p.end();
                segs.push(Segment::Arc(ModelArc::new(
                    Point::new(s_pt[0] - ox, s_pt[1] - oy),
                    Point::new(e_pt[0] - ox, e_pt[1] - oy),
                    c,
                    !p.reversed,
                )));
            }
            "poly" => {
                let (clean, closed) = clean_polyline(&p.pts);
                if clean.len() < 2 {
                    continue;
                }
                for w in clean.windows(2) {
                    segs.push(Segment::Line(ModelLine::new(
                        Point::new(w[0][0] - ox, w[0][1] - oy),
                        Point::new(w[1][0] - ox, w[1][1] - oy),
                    )));
                }
                if closed {
                    let last = clean[clean.len() - 1];
                    let first = clean[0];
                    if dist2(last, first) > DEG_TOL {
                        segs.push(Segment::Line(ModelLine::new(
                            Point::new(last[0] - ox, last[1] - oy),
                            Point::new(first[0] - ox, first[1] - oy),
                        )));
                    }
                }
            }
            _ => {}
        }
    }
    if segs.is_empty() {
        return None;
    }
    let closed = if segs.len() == 1 {
        segs[0].start().dist_to(segs[0].end()) <= 1e-2
    } else {
        segs.first()
            .unwrap()
            .start()
            .dist_to(segs.last().unwrap().end())
            <= 1e-2
    };
    let mut c = Contour::new(segs, closed);
    c.layer = Some(1);
    Some(c)
}

/// Convert a clean [`ExtrudedProfile`] directly into an `mlaser_model::Part` normalized to
/// `(0, 0)` with exact closed `Line`/`Arc` contours and zero extraneous entities.
pub fn profile_to_model_part(profile: &ExtrudedProfile, part_id: u64) -> Part {
    let [x0, y0, _, _] = profile_bbox(profile);
    let mut contours = Vec::with_capacity(1 + profile.holes.len());
    if let Some(outer) = loop_to_contour(&profile.outer, x0, y0) {
        contours.push(outer);
    }
    for hole in &profile.holes {
        if let Some(hc) = loop_to_contour(hole, x0, y0) {
            contours.push(hc);
        }
    }
    let mut part = Part::new(
        safe_stem(&profile.body_id, "part"),
        contours,
        Craft::default(),
    );
    if part_id != 0 {
        part.uid = part_id;
    }
    part.layer = Some(1);
    part.extra.insert(
        "onshape_face_id".to_string(),
        Value::String(profile.chosen_face_id.clone()),
    );
    if let Some(t) = profile.thickness_mm {
        part.extra
            .insert("onshape_thickness_mm".to_string(), serde_json::json!(t));
    }
    part
}
