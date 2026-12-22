//! AutoCAD R12 (`AC1009`) and R2000 (`AC1015`) DXF writer for projected Onshape 2D profiles.

use crate::geometry::{ExtrudedProfile, ProjectedPrim};
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum DxfOutError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("empty profile: {0}")]
    EmptyProfile(String),
}

fn iter_prims(profile: &ExtrudedProfile) -> impl Iterator<Item = &ProjectedPrim> {
    profile
        .outer
        .prims
        .iter()
        .chain(profile.holes.iter().flat_map(|h| h.prims.iter()))
}

fn profile_extents(profile: &ExtrudedProfile) -> ([f64; 2], [f64; 2]) {
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for p in iter_prims(profile) {
        match p.kind.as_str() {
            "circle" => {
                x0 = x0.min(p.center[0] - p.radius);
                y0 = y0.min(p.center[1] - p.radius);
                x1 = x1.max(p.center[0] + p.radius);
                y1 = y1.max(p.center[1] + p.radius);
            }
            "arc" => {
                let sweep_rem = (p.a1 - p.a0).rem_euclid(360.0);
                let sweep = if sweep_rem == 0.0 { 360.0 } else { sweep_rem };
                for deg in [p.a0, p.a1, 0.0, 90.0, 180.0, 270.0] {
                    if deg == p.a0 || deg == p.a1 || (deg - p.a0).rem_euclid(360.0) <= sweep {
                        let r = deg.to_radians();
                        let x = p.center[0] + p.radius * r.cos();
                        let y = p.center[1] + p.radius * r.sin();
                        x0 = x0.min(x);
                        y0 = y0.min(y);
                        x1 = x1.max(x);
                        y1 = y1.max(y);
                    }
                }
            }
            _ => {
                for pt in &p.pts {
                    x0 = x0.min(pt[0]);
                    y0 = y0.min(pt[1]);
                    x1 = x1.max(pt[0]);
                    y1 = y1.max(pt[1]);
                }
            }
        }
    }
    if !x0.is_finite() {
        ([0.0, 0.0], [0.0, 0.0])
    } else {
        ([x0, y0], [x1, y1])
    }
}

fn fmt_num(v: f64) -> String {
    let clean = if v == 0.0 { 0.0 } else { v };
    format!("{clean:.6}")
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

/// Render a projected profile as AutoCAD R12 (`AC1009`) DXF bytes in millimetres (layer `0`).
pub fn export_profile_r12_bytes(profile: &ExtrudedProfile) -> Result<Vec<u8>, DxfOutError> {
    if profile.outer.prims.is_empty() && profile.holes.is_empty() {
        return Err(DxfOutError::EmptyProfile(profile.body_id.clone()));
    }
    let (ext_min, ext_max) = profile_extents(profile);
    let mut out = String::with_capacity(4096);

    out.push_str("  0\nSECTION\n  2\nHEADER\n");
    out.push_str("  9\n$ACADVER\n  1\nAC1009\n");
    out.push_str("  9\n$MEASUREMENT\n 70\n     1\n");
    let _ = write!(
        out,
        "  9\n$EXTMIN\n 10\n{}\n 20\n{}\n 30\n0.0\n",
        fmt_num(ext_min[0]),
        fmt_num(ext_min[1])
    );
    let _ = write!(
        out,
        "  9\n$EXTMAX\n 10\n{}\n 20\n{}\n 30\n0.0\n",
        fmt_num(ext_max[0]),
        fmt_num(ext_max[1])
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
                let _ = write!(
                    out,
                    "  0\nLINE\n  8\n0\n 10\n{}\n 20\n{}\n 30\n0.0\n 11\n{}\n 21\n{}\n 31\n0.0\n",
                    fmt_num(a[0]),
                    fmt_num(a[1]),
                    fmt_num(b[0]),
                    fmt_num(b[1])
                );
            }
            "circle" if p.radius > 0.0 => {
                let _ = write!(
                    out,
                    "  0\nCIRCLE\n  8\n0\n 10\n{}\n 20\n{}\n 30\n0.0\n 40\n{}\n",
                    fmt_num(p.center[0]),
                    fmt_num(p.center[1]),
                    fmt_num(p.radius)
                );
            }
            "arc" if p.radius > 0.0 => {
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
            "poly" if p.pts.len() >= 2 => {
                out.push_str("  0\nPOLYLINE\n  8\n0\n 66\n     1\n 10\n0.0\n 20\n0.0\n 30\n0.0\n 70\n     0\n");
                for pt in &p.pts {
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
    Ok(out.into_bytes())
}

/// Render a projected profile as AutoCAD R2000 (`AC1015`) DXF bytes in millimetres (`$INSUNITS = 4`).
pub fn export_profile_r2000_bytes(profile: &ExtrudedProfile) -> Result<Vec<u8>, DxfOutError> {
    if profile.outer.prims.is_empty() && profile.holes.is_empty() {
        return Err(DxfOutError::EmptyProfile(profile.body_id.clone()));
    }
    let (ext_min, ext_max) = profile_extents(profile);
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
        fmt_num(ext_min[0]),
        fmt_num(ext_min[1])
    );
    let _ = write!(
        out,
        "  9\n$EXTMAX\n 10\n{}\n 20\n{}\n 30\n0.0\n",
        fmt_num(ext_max[0]),
        fmt_num(ext_max[1])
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
            "circle" if p.radius > 0.0 => {
                let _ = write!(
                    out,
                    "  0\nCIRCLE\n  5\n{}\n100\nAcDbEntity\n  8\n0\n100\nAcDbCircle\n 10\n{}\n 20\n{}\n 30\n0.0\n 40\n{}\n",
                    next_h(),
                    fmt_num(p.center[0]),
                    fmt_num(p.center[1]),
                    fmt_num(p.radius)
                );
            }
            "arc" if p.radius > 0.0 => {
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
            "poly" if p.pts.len() >= 2 => {
                let _ = write!(
                    out,
                    "  0\nLWPOLYLINE\n  5\n{}\n100\nAcDbEntity\n  8\n0\n100\nAcDbPolyline\n 90\n{}\n 70\n     0\n",
                    next_h(),
                    p.pts.len()
                );
                for pt in &p.pts {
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
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let tmp_name = format!(
        ".dxf-{}-{}.tmp",
        std::process::id(),
        path.file_name().and_then(|n| n.to_str()).unwrap_or("part")
    );
    let tmp_path = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.join(&tmp_name))
        .unwrap_or_else(|| Path::new(&tmp_name).to_path_buf());
    let result = (|| -> Result<(), std::io::Error> {
        let mut f = std::fs::File::create(&tmp_path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp_path, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    result?;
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
