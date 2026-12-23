//! DXF importer supporting both `DxfMode::Faithful` (`DxfParse` + `CADModule` rules) and
//! `DxfMode::Modern`, with `$DWGCODEPAGE`/GBK transcoding, malformed group-code recovery,
//! `$INSUNITS`, group-41 spline weights, OCS extrusion (`z < 0` X-mirror & sweep flip),
//! recursive `INSERT`/`MINSERT` BYBLOCK resolution, bulge polylines, Boehm rational NURBS
//! decomposition, Win32 `GGO_BEZIER` TTF outlines (`read-fonts`), `HATCH` boundary loops,
//! `*D<n>` `DIMENSION` explosion, `MTEXT` formatting strip, `.shx`/`.lff` stroke fonts, and
//! R12/R2000 DXF export.

#[path = "dxf_export.rs"]
mod dxf_export;
#[path = "dxf_text.rs"]
mod dxf_text;

pub use dxf_export::export_dxf;
pub use dxf_text::{mtext_to_plain, read_shx_lff_glyphs, ttf_outline_ggo_bezier};

use crate::limits::{EntityBudget, ImportLimits, LimitError};
use dxf_text::{
    BUNDLED_NOTO_SC, faithful_text_contours_from_font, modern_text_contours_from_font,
    parse_mtext_runs,
};
use indexmap::{IndexMap, IndexSet};
use rslaser_geom::curves::{glyph_endpoints, glyph_segments, segments_bbox};
use rslaser_model::{Arc, Contour, Craft, Document, Glyph, GlyphData, Line, Part, Point, Segment};
use serde::{Deserialize, Serialize};
use std::f64::consts::PI;
use std::path::Path;
use thiserror::Error;

const CHAIN_TOL: f64 = 0.1;
const PLACEMENT: (f64, f64) = (20.0, 0.0);
const TEXT_LAYER: i32 = 10;
const ARC_MIN_SWEEP: f64 = PI / 6.0; // 30 degrees
const ARC_MIN_SAGITTA: f64 = 0.01;
const QUAD_TO_CUBIC: f64 = 1.882;
const STRAIGHT_TOL: f64 = 1e-5;
const UNIFORM_TOL: f64 = 1e-3;
const MIRROR_TOL: f64 = -1e-4;
const MODERN_FLATTEN_TOL: f64 = 0.01;
const MODERN_MIN_SEGMENTS: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DxfMode {
    Faithful,
    Modern,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DxfImportOptions {
    pub mode: DxfMode,
    /// Optional explicit unit override (`"mm"`, `"in"`, `"cm"`, `"m"`, `"ft"`).
    pub units: Option<String>,
    pub close_tol: f64,
    pub join_tol: f64,
    pub limits: ImportLimits,
}

impl Default for DxfImportOptions {
    fn default() -> Self {
        Self {
            mode: DxfMode::Faithful,
            units: None,
            close_tol: 0.01,
            join_tol: CHAIN_TOL,
            limits: ImportLimits::default(),
        }
    }
}

#[derive(Debug, Error)]
pub enum DxfError {
    #[error("io error: {0}")]
    Io(String),
    #[error("dxf parse error: {0}")]
    Parse(String),
    #[error("import limit exceeded: {0}")]
    Limit(#[from] LimitError),
}

/// Result of Boehm knot-insertion decomposition of a rational/polynomial NURBS curve.
#[derive(Debug, Clone, PartialEq)]
pub struct BezierSpan {
    pub ctrl: Vec<Point>,
    pub weights: Vec<f64>,
}

// --------------------------------------------------------------------------- Codepage & Units

fn codepage_to_encoding(cp: &str) -> (&'static str, Option<&'static encoding_rs::Encoding>) {
    let up = cp.trim().to_ascii_uppercase();
    match up.as_str() {
        "ANSI_936" | "GBK" | "GB2312" | "CP936" | "936" => {
            ("GBK (ANSI_936)", Some(encoding_rs::GBK))
        }
        "ANSI_950" | "BIG5" | "CP950" | "950" => ("Big5 (ANSI_950)", Some(encoding_rs::BIG5)),
        "ANSI_932" | "SHIFT_JIS" | "SJIS" | "CP932" | "932" => {
            ("Shift_JIS (ANSI_932)", Some(encoding_rs::SHIFT_JIS))
        }
        "ANSI_949" | "EUC-KR" | "CP949" | "949" => ("EUC-KR (ANSI_949)", Some(encoding_rs::EUC_KR)),
        "ANSI_1250" | "CP1250" => ("windows-1250", Some(encoding_rs::WINDOWS_1250)),
        "ANSI_1251" | "CP1251" => ("windows-1251", Some(encoding_rs::WINDOWS_1251)),
        "ANSI_1252" | "CP1252" => ("windows-1252", Some(encoding_rs::WINDOWS_1252)),
        "ANSI_1253" | "CP1253" => ("windows-1253", Some(encoding_rs::WINDOWS_1253)),
        "ANSI_1254" | "CP1254" => ("windows-1254", Some(encoding_rs::WINDOWS_1254)),
        "ANSI_1255" | "CP1255" => ("windows-1255", Some(encoding_rs::WINDOWS_1255)),
        "ANSI_1256" | "CP1256" => ("windows-1256", Some(encoding_rs::WINDOWS_1256)),
        "ANSI_1257" | "CP1257" => ("windows-1257", Some(encoding_rs::WINDOWS_1257)),
        "ANSI_1258" | "CP1258" => ("windows-1258", Some(encoding_rs::WINDOWS_1258)),
        "ANSI_874" | "CP874" => ("windows-874", Some(encoding_rs::WINDOWS_874)),
        "UTF8" | "UTF-8" | "ANSI_65001" => ("UTF-8", None),
        _ => ("auto", None),
    }
}

/// Scan raw ASCII DXF bytes for `$DWGCODEPAGE` inside the `HEADER` section.
fn scan_header_var_str(bytes: &[u8], var_name: &[u8], want_code: i32) -> Option<String> {
    let limit = bytes.len().min(200_000);
    let mut lines = bytes[..limit].split(|&b| b == b'\n');
    let mut want = false;
    while let (Some(c_raw), Some(v_raw)) = (lines.next(), lines.next()) {
        let cs = String::from_utf8_lossy(c_raw);
        let Ok(code) = cs.trim().parse::<i32>() else {
            continue;
        };
        let v = trim_ascii_bytes(v_raw);
        if code == 0 && (v.eq_ignore_ascii_case(b"ENDSEC") || v.eq_ignore_ascii_case(b"EOF")) {
            break;
        }
        if code == 9 {
            want = v.eq_ignore_ascii_case(var_name);
        } else if want && code == want_code {
            return Some(String::from_utf8_lossy(v).to_string());
        }
    }
    None
}

fn trim_ascii_bytes(b: &[u8]) -> &[u8] {
    let mut lo = 0;
    let mut hi = b.len();
    while lo < hi && b[lo].is_ascii_whitespace() {
        lo += 1;
    }
    while hi > lo && b[hi - 1].is_ascii_whitespace() {
        hi -= 1;
    }
    &b[lo..hi]
}

/// Transcode raw DXF bytes according to `$DWGCODEPAGE` (e.g., `ANSI_936` -> GBK).
pub fn decode_dxf_codepage(bytes: &[u8]) -> (String, String) {
    if let Some(stripped) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return (
            String::from_utf8_lossy(stripped).into_owned(),
            "UTF-8".to_string(),
        );
    }
    if let Some(cp) = scan_header_var_str(bytes, b"$DWGCODEPAGE", 3) {
        let (label, enc) = codepage_to_encoding(&cp);
        if let Some(e) = enc {
            let (decoded, _, _) = e.decode(bytes);
            return (decoded.into_owned(), label.to_string());
        }
        if label == "UTF-8" {
            return (
                String::from_utf8_lossy(bytes).into_owned(),
                "UTF-8".to_string(),
            );
        }
    }
    if let Ok(utf8) = std::str::from_utf8(bytes) {
        return (utf8.to_string(), "UTF-8".to_string());
    }
    let (decoded, _, _) = encoding_rs::WINDOWS_1252.decode(bytes);
    (decoded.into_owned(), "windows-1252".to_string())
}

/// Map DXF `$INSUNITS` integer code to millimeter scale factor (`dxf_units.py`).
pub fn insunits_scale(code: i32) -> f64 {
    match code {
        1 => 25.4,                      // inches
        2 => 304.8,                     // feet
        4 => 1.0,                       // mm
        5 => 10.0,                      // cm
        6 => 1000.0,                    // m
        8 => 25.4e-6,                   // µin
        9 => 0.0254,                    // mil
        10 => 914.4,                    // yd
        13 => 1e-3,                     // µm
        14 => 100.0,                    // dm
        21 => 1200.0 / 3937.0 * 1000.0, // US survey ft
        22 => 100.0 / 3937.0 * 1000.0,  // US survey in
        23 => 3600.0 / 3937.0 * 1000.0, // US survey yd
        _ => 1.0,
    }
}

/// Read `$INSUNITS` and `$MEASUREMENT` directly from raw header tags (never inventing defaults).
fn resolve_unit_scale(bytes: &[u8], opts: &DxfImportOptions) -> f64 {
    if let Some(u) = opts.units.as_deref() {
        let low = u.trim().to_ascii_lowercase();
        if low != "auto" && !low.is_empty() {
            return match low.as_str() {
                "mm" => 1.0,
                "in" | "inch" | "inches" => 25.4,
                "cm" => 10.0,
                "m" => 1000.0,
                "ft" | "feet" => 304.8,
                _ => 1.0,
            };
        }
    }
    let insunits = scan_header_var_str(bytes, b"$INSUNITS", 70)
        .and_then(|s| s.parse::<f64>().ok())
        .map(|f| f as i32);
    let measurement = scan_header_var_str(bytes, b"$MEASUREMENT", 70)
        .and_then(|s| s.parse::<f64>().ok())
        .map(|f| f as i32);
    match insunits {
        Some(code) if code != 0 => insunits_scale(code),
        _ if measurement == Some(0) => 25.4, // unitless imperial drawing
        _ => 1.0,
    }
}

// --------------------------------------------------------------------------- Tolerant Tag Parser

/// Tolerantly tokenize DXF ASCII `(group_code, value)` pairs, recovering from malformed codes
/// or truncated trailing lines (`ezdxf.recover` equivalent).
pub fn parse_group_pairs_tolerant(text: &str) -> Vec<(i32, String)> {
    let lines: Vec<&str> = text.lines().collect();
    let mut pairs = Vec::with_capacity(lines.len() / 2);
    let mut i = 0;
    while i < lines.len() {
        let code_str = lines[i].trim();
        if let Ok(code) = code_str.parse::<i32>() {
            if i + 1 < lines.len() {
                let val = lines[i + 1].trim_end_matches('\r').trim().to_string();
                pairs.push((code, val));
                i += 2;
            } else {
                break;
            }
        } else {
            // Skip malformed token and resynchronize on the next valid group code line.
            i += 1;
        }
    }
    pairs
}

// --------------------------------------------------------------------------- OCS -> WCS

#[derive(Debug, Clone, Copy)]
struct OcsFrame {
    ax: [f64; 3],
    ay: [f64; 3],
    az: [f64; 3],
}

impl OcsFrame {
    fn from_extrusion(extrusion: [f64; 3]) -> Self {
        let len = (extrusion[0] * extrusion[0]
            + extrusion[1] * extrusion[1]
            + extrusion[2] * extrusion[2])
            .sqrt();
        let az = if len > 1e-12 {
            [extrusion[0] / len, extrusion[1] / len, extrusion[2] / len]
        } else {
            [0.0, 0.0, 1.0]
        };
        let threshold = 1.0 / 64.0;
        let ref_axis = if az[0].abs() < threshold && az[1].abs() < threshold {
            [0.0, 1.0, 0.0]
        } else {
            [0.0, 0.0, 1.0]
        };
        let ax = normalize3(cross3(ref_axis, az));
        let ay = normalize3(cross3(az, ax));
        Self { ax, ay, az }
    }

    #[inline]
    fn to_wcs3(&self, v: [f64; 3]) -> [f64; 3] {
        [
            self.ax[0] * v[0] + self.ay[0] * v[1] + self.az[0] * v[2],
            self.ax[1] * v[0] + self.ay[1] * v[1] + self.az[1] * v[2],
            self.ax[2] * v[0] + self.ay[2] * v[1] + self.az[2] * v[2],
        ]
    }

    #[inline]
    fn lin_2d(&self) -> [f64; 4] {
        let ex = self.to_wcs3([1.0, 0.0, 0.0]);
        let ey = self.to_wcs3([0.0, 1.0, 0.0]);
        [ex[0], ey[0], ex[1], ey[1]]
    }

    #[inline]
    fn planar_sign(&self) -> i32 {
        if self.az[2].abs() > 1.0 - 1e-9 {
            if self.az[2] > 0.0 { 1 } else { -1 }
        } else {
            0
        }
    }

    #[inline]
    fn is_mirrored_xy(&self) -> bool {
        let l = self.lin_2d();
        l[0] * l[3] - l[1] * l[2] < 0.0
    }
}

#[inline]
fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

#[inline]
fn normalize3(v: [f64; 3]) -> [f64; 3] {
    let n = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if n > 1e-12 {
        [v[0] / n, v[1] / n, v[2] / n]
    } else {
        [1.0, 0.0, 0.0]
    }
}

/// Arbitrary-axis OCS -> WCS projection (handling `extrusion.z < 0` X-mirror & arc sweep flip).
pub fn ocs_to_wcs_2d(p: Point, extrusion: [f64; 3]) -> (Point, bool) {
    let frame = OcsFrame::from_extrusion(extrusion);
    let w = frame.to_wcs3([p.x, p.y, 0.0]);
    (Point::new(w[0], w[1]), frame.is_mirrored_xy())
}

// --------------------------------------------------------------------------- Rational NURBS & Boehm

/// Insert knot `u` once into homogeneous B-spline `(qw, knots)` of degree `p`.
fn boehm_insert_once(qw: &mut Vec<[f64; 3]>, knots: &mut Vec<f64>, p: usize, u: f64) {
    let n = qw.len();
    if n <= p {
        return;
    }
    let mut k = p;
    for i in p..n {
        if u >= knots[i] && u < knots[i + 1] {
            k = i;
            break;
        }
    }
    let mut next_q = Vec::with_capacity(n + 1);
    for i in 0..=n {
        if i <= k - p {
            next_q.push(qw[i]);
        } else if i <= k {
            let den = knots[i + p] - knots[i];
            let alpha = if den.abs() < 1e-15 {
                0.0
            } else {
                (u - knots[i]) / den
            };
            let a = qw[i - 1];
            let b = qw[i];
            next_q.push([
                (1.0 - alpha) * a[0] + alpha * b[0],
                (1.0 - alpha) * a[1] + alpha * b[1],
                (1.0 - alpha) * a[2] + alpha * b[2],
            ]);
        } else {
            next_q.push(qw[i - 1]);
        }
    }
    knots.insert(k + 1, u);
    *qw = next_q;
}

/// Decompose a rational NURBS spline (with group-41 weights) into Bézier spans via Boehm insertion.
pub fn boehm_decompose_nurbs(
    ctrl: &[Point],
    knots: &[f64],
    weights: &[f64],
    degree: usize,
) -> Vec<BezierSpan> {
    let n = ctrl.len();
    if n < degree + 1 || degree == 0 || knots.len() != n + degree + 1 {
        return Vec::new();
    }
    let mut qw: Vec<[f64; 3]> = ctrl
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let w = weights.get(i).copied().unwrap_or(1.0);
            [p.x * w, p.y * w, w]
        })
        .collect();
    let mut kv: Vec<f64> = knots.to_vec();

    let u0 = kv[degree];
    let u1 = kv[n];

    // Collect distinct interior knots strictly inside (u0, u1)
    let mut unique_knots: Vec<f64> = Vec::new();
    for &u in &kv[degree..=n] {
        if u > u0 + 1e-12
            && u < u1 - 1e-12
            && unique_knots
                .last()
                .is_none_or(|&prev| (u - prev).abs() > 1e-12)
        {
            unique_knots.push(u);
        }
    }

    // Clamp ends if needed
    for _ in 0..degree {
        let mult_lo = kv.iter().filter(|&&x| (x - u0).abs() <= 1e-12).count();
        if mult_lo < degree + 1 {
            boehm_insert_once(&mut qw, &mut kv, degree, u0);
        }
        let mult_hi = kv.iter().filter(|&&x| (x - u1).abs() <= 1e-12).count();
        if mult_hi < degree + 1 {
            boehm_insert_once(&mut qw, &mut kv, degree, u1);
        }
    }

    // Insert every interior knot until multiplicity == degree
    for u in unique_knots {
        let mult = kv.iter().filter(|&&x| (x - u).abs() <= 1e-12).count();
        let need = degree.saturating_sub(mult);
        for _ in 0..need {
            boehm_insert_once(&mut qw, &mut kv, degree, u);
        }
    }

    // Extract spans of length (degree + 1)
    let mut spans = Vec::new();
    let mut start = 0usize;
    while start + degree < qw.len() {
        let mut s_ctrl = Vec::with_capacity(degree + 1);
        let mut s_w = Vec::with_capacity(degree + 1);
        for h in &qw[start..=start + degree] {
            let w = if h[2].abs() > 1e-15 { h[2] } else { 1.0 };
            s_ctrl.push(Point::new(h[0] / w, h[1] / w));
            s_w.push(h[2]);
        }
        spans.push(BezierSpan {
            ctrl: s_ctrl,
            weights: s_w,
        });
        start += degree;
    }
    spans
}

/// Evaluate a rational/polynomial B-spline via homogeneous de Boor.
fn nurbs_point(ctrl: &[Point], knots: &[f64], weights: &[f64], p: usize, u: f64) -> Point {
    let n = ctrl.len();
    if n == 0 || p == 0 || knots.len() != n + p + 1 {
        return ctrl.first().copied().unwrap_or_default();
    }
    let u_min = knots[p];
    let u_max = knots[n];
    let uu = u.clamp(u_min, u_max);
    let mut s = p;
    while s < n - 1 && uu >= knots[s + 1] {
        s += 1;
    }
    let mut d: Vec<[f64; 3]> = (0..=p)
        .map(|j| {
            let idx = j + s - p;
            let w = weights.get(idx).copied().unwrap_or(1.0);
            let pt = ctrl[idx];
            [pt.x * w, pt.y * w, w]
        })
        .collect();
    for r in 1..=p {
        for j in (r..=p).rev() {
            let den = knots[j + 1 + s - r] - knots[j + s - p];
            let a = if den.abs() < 1e-15 {
                0.0
            } else {
                (uu - knots[j + s - p]) / den
            };
            d[j] = [
                (1.0 - a) * d[j - 1][0] + a * d[j][0],
                (1.0 - a) * d[j - 1][1] + a * d[j][1],
                (1.0 - a) * d[j - 1][2] + a * d[j][2],
            ];
        }
    }
    let h = d[p];
    let w = if h[2].abs() > 1e-15 { h[2] } else { 1.0 };
    Point::new(h[0] / w, h[1] / w)
}

/// B-spline basis functions `N_{i, p}(u)` for global interpolation.
fn basis_funs(i: usize, u: f64, p: usize, knots: &[f64]) -> Vec<f64> {
    let mut n = vec![0.0; p + 1];
    let mut left = vec![0.0; p + 1];
    let mut right = vec![0.0; p + 1];
    n[0] = 1.0;
    for j in 1..=p {
        left[j] = u - knots[i + 1 - j];
        right[j] = knots[i + j] - u;
        let mut saved = 0.0;
        for r in 0..j {
            let den = right[r + 1] + left[j - r];
            let temp = if den.abs() > 1e-15 { n[r] / den } else { 0.0 };
            n[r] = saved + right[r + 1] * temp;
            saved = left[j - r] * temp;
        }
        n[j] = saved;
    }
    n
}

/// Solve an O(n) tridiagonal linear system `a[i]*x[i-1] + b[i]*x[i] + c[i]*x[i+1] = rhs[i]`
/// via the Thomas algorithm. Returns `None` on zero pivot or length mismatch.
fn solve_tridiagonal(a: &[f64], b: &[f64], c: &[f64], rhs: &[f64]) -> Option<Vec<f64>> {
    let n = b.len();
    if n == 0 || a.len() != n || c.len() != n || rhs.len() != n {
        return None;
    }
    let mut cp = vec![0.0; n];
    let mut dp = vec![0.0; n];
    let mut denom = b[0];
    if denom.abs() < 1e-15 || !denom.is_finite() {
        return None;
    }
    if n > 1 {
        cp[0] = c[0] / denom;
    }
    dp[0] = rhs[0] / denom;
    for i in 1..n {
        denom = b[i] - a[i] * cp[i - 1];
        if denom.abs() < 1e-15 || !denom.is_finite() {
            return None;
        }
        if i + 1 < n {
            cp[i] = c[i] / denom;
        }
        dp[i] = (rhs[i] - a[i] * dp[i - 1]) / denom;
    }
    let mut x = vec![0.0; n];
    x[n - 1] = dp[n - 1];
    for i in (0..n - 1).rev() {
        x[i] = dp[i] - cp[i] * x[i + 1];
    }
    Some(x)
}

/// Solve a banded linear system with lower bandwidth `kl` and upper bandwidth `ku`
/// using Gaussian elimination with partial pivoting (`O(n * kl * (kl + ku))` time and space).
fn solve_banded(
    m: usize,
    kl: usize,
    ku: usize,
    entries: &[(usize, usize, f64)],
    rhs: &[f64],
) -> Option<Vec<f64>> {
    if m == 0 || rhs.len() != m {
        return None;
    }
    let ld = 2 * kl + ku + 1;
    let mut a = vec![0.0; m * ld];
    let idx = |r: usize, c: usize| -> usize { r * ld + (kl + ku + c - r) };
    for &(r, c, v) in entries {
        if r < m && c < m && r <= c + kl && c <= r + ku {
            a[idx(r, c)] = v;
        } else {
            return None;
        }
    }
    let mut b = rhs.to_vec();
    for k in 0..m {
        let max_r = (k + kl).min(m - 1);
        let mut piv_r = k;
        let mut piv_abs = a[idx(k, k)].abs();
        for r in (k + 1)..=max_r {
            let v = a[idx(r, k)].abs();
            if v > piv_abs {
                piv_abs = v;
                piv_r = r;
            }
        }
        if piv_abs < 1e-15 || !piv_abs.is_finite() {
            return None;
        }
        let max_c = (k + kl + ku).min(m - 1);
        if piv_r != k {
            for c in k..=max_c {
                let ik = idx(k, c);
                let ip = idx(piv_r, c);
                a.swap(ik, ip);
            }
            b.swap(k, piv_r);
        }
        let piv = a[idx(k, k)];
        for r in (k + 1)..=max_r {
            let factor = a[idx(r, k)] / piv;
            if factor == 0.0 {
                continue;
            }
            a[idx(r, k)] = 0.0;
            for c in (k + 1)..=max_c {
                let akc = a[idx(k, c)];
                a[idx(r, c)] -= factor * akc;
            }
            b[r] -= factor * b[k];
        }
    }
    let mut x = vec![0.0; m];
    for r in (0..m).rev() {
        let max_c = (r + kl + ku).min(m - 1);
        let mut s = b[r];
        for c in (r + 1)..=max_c {
            s -= a[idx(r, c)] * x[c];
        }
        x[r] = s / a[idx(r, r)];
    }
    Some(x)
}

/// Unconstrained global cubic B-spline interpolation from fit points using a banded solver
/// (Piegl & Tiller Algorithm A9.1, chord-length parameterization).
fn fit_points_to_cubic_bspline(fit: &[Point]) -> Option<(Vec<Point>, Vec<f64>, usize)> {
    let m = fit.len();
    if m < 2 {
        return None;
    }
    if m == 2 {
        return Some((fit.to_vec(), vec![0.0, 0.0, 1.0, 1.0], 1));
    }
    let p = 3usize.min(m - 1);
    let mut chord = vec![0.0_f64; m];
    let mut total = 0.0_f64;
    for k in 1..m {
        total += fit[k].dist_to(fit[k - 1]);
        chord[k] = total;
    }
    let params: Vec<f64> = if total > 1e-12 {
        chord.iter().map(|c| c / total).collect()
    } else {
        (0..m).map(|k| k as f64 / (m - 1) as f64).collect()
    };

    let mut knots = vec![0.0; m + p + 1];
    for k in (m)..=(m + p) {
        knots[k] = 1.0;
    }
    for j in 1..(m - p) {
        let mut s = 0.0;
        for i in j..(j + p) {
            s += params[i];
        }
        knots[j + p] = s / p as f64;
    }

    let mut entries = Vec::with_capacity(m * (p + 1));
    let mut rx = vec![0.0; m];
    let mut ry = vec![0.0; m];
    let mut kl = p;
    let mut ku = p;
    for k in 0..m {
        let u = params[k];
        let mut span = p;
        while span < m - 1 && u >= knots[span + 1] {
            span += 1;
        }
        if k == m - 1 {
            span = m - 1;
        }
        let bf = basis_funs(span, u, p, &knots);
        for j in 0..=p {
            let col = span - p + j;
            if col < k {
                kl = kl.max(k - col);
            } else {
                ku = ku.max(col - k);
            }
            entries.push((k, col, bf[j]));
        }
        rx[k] = fit[k].x;
        ry[k] = fit[k].y;
    }
    if kl + ku > 64 {
        return None;
    }
    let cx = solve_banded(m, kl, ku, &entries, &rx)?;
    let cy = solve_banded(m, kl, ku, &entries, &ry)?;
    let ctrl: Vec<Point> = (0..m).map(|i| Point::new(cx[i], cy[i])).collect();
    Some((ctrl, knots, p))
}

/// `ezdxf.math.bezier_interpolation.cubic_bezier_interpolation` using an O(n) Thomas solve.
fn cubic_bezier_interpolation(points: &[Point]) -> Vec<[Point; 4]> {
    if points.len() < 3 {
        if points.len() == 2 {
            let p0 = points[0];
            let p1 = points[1];
            return vec![[
                p0,
                Point::new(p0.x + (p1.x - p0.x) / 3.0, p0.y + (p1.y - p0.y) / 3.0),
                Point::new(
                    p0.x + 2.0 * (p1.x - p0.x) / 3.0,
                    p0.y + 2.0 * (p1.y - p0.y) / 3.0,
                ),
                p1,
            ]];
        }
        return Vec::new();
    }
    let num = points.len() - 1;
    let mut a = vec![0.0; num];
    let mut b = vec![0.0; num];
    let mut c = vec![0.0; num];
    let mut rx = vec![0.0; num];
    let mut ry = vec![0.0; num];

    for i in 0..num {
        if i == 0 {
            b[i] = 2.0;
            if num > 1 {
                c[i] = 1.0;
            }
            rx[i] = points[0].x + 2.0 * points[1].x;
            ry[i] = points[0].y + 2.0 * points[1].y;
        } else if i == num - 1 {
            a[i] = 2.0;
            b[i] = 7.0;
            rx[i] = 8.0 * points[num - 1].x + points[num].x;
            ry[i] = 8.0 * points[num - 1].y + points[num].y;
        } else {
            a[i] = 1.0;
            b[i] = 4.0;
            c[i] = 1.0;
            rx[i] = 2.0 * (2.0 * points[i].x + points[i + 1].x);
            ry[i] = 2.0 * (2.0 * points[i].y + points[i + 1].y);
        }
    }

    let (Some(c1x), Some(c1y)) = (
        solve_tridiagonal(&a, &b, &c, &rx),
        solve_tridiagonal(&a, &b, &c, &ry),
    ) else {
        return Vec::new();
    };
    let c1: Vec<Point> = (0..num).map(|i| Point::new(c1x[i], c1y[i])).collect();
    let mut c2 = Vec::with_capacity(num);
    for i in 0..num - 1 {
        c2.push(Point::new(
            2.0 * points[i + 1].x - c1[i + 1].x,
            2.0 * points[i + 1].y - c1[i + 1].y,
        ));
    }
    c2.push(Point::new(
        0.5 * (c1[num - 1].x + points[num].x),
        0.5 * (c1[num - 1].y + points[num].y),
    ));
    (0..num)
        .map(|i| [points[i], c1[i], c2[i], points[i + 1]])
        .collect()
}

/// Exact `ezdxf` `Bezier4P.flattening(distance, segments=4)`.
fn bezier4_flattening(cp: [Point; 4], distance: f64, segments: usize, out: &mut Vec<Point>) {
    fn eval(cp: [Point; 4], t: f64) -> Point {
        if 1.0 - t < 5e-6 {
            return cp[3];
        }
        let u = 1.0 - t;
        let u2 = u * u;
        let t2 = t * t;
        let b0 = u2 * u;
        let b1 = 3.0 * u2 * t;
        let b2 = 3.0 * u * t2;
        let b3 = t2 * t;
        Point::new(
            b0 * cp[0].x + b1 * cp[1].x + b2 * cp[2].x + b3 * cp[3].x,
            b0 * cp[0].y + b1 * cp[1].y + b2 * cp[2].y + b3 * cp[3].y,
        )
    }
    fn subdiv(
        cp: [Point; 4],
        p0: Point,
        p1: Point,
        t0: f64,
        t1: f64,
        dist: f64,
        depth: usize,
        out: &mut Vec<Point>,
    ) {
        let tm = 0.5 * (t0 + t1);
        let pm = eval(cp, tm);
        let chk = Point::new(0.5 * (p0.x + p1.x), 0.5 * (p0.y + p1.y));
        if chk.dist_to(pm) < dist || depth >= 16 {
            out.push(p1);
        } else {
            subdiv(cp, p0, pm, t0, tm, dist, depth + 1, out);
            subdiv(cp, pm, p1, tm, t1, dist, depth + 1, out);
        }
    }

    let dt = 1.0 / segments.max(1) as f64;
    let mut t0 = 0.0;
    let mut p0 = cp[0];
    while t0 < 1.0 - 1e-12 {
        let mut t1 = t0 + dt;
        let p1 = if (t1 - 1.0).abs() <= 1e-9 || t1 > 1.0 {
            t1 = 1.0;
            cp[3]
        } else {
            eval(cp, t1)
        };
        subdiv(cp, p0, p1, t0, t1, distance, 0, out);
        t0 = t1;
        p0 = p1;
    }
}

/// Exact `ezdxf.math.cubic_bezier_arc_parameters` applied to an ellipse.
fn cubic_beziers_from_ellipse(
    center: Point,
    major: Point,
    minor: Point,
    t0_in: f64,
    span_in: f64,
) -> Vec<[Point; 4]> {
    if span_in.abs() < 1e-9 {
        return Vec::new();
    }
    let two_pi = 2.0 * PI;
    let start_angle = t0_in.rem_euclid(two_pi);
    let mut end_angle = start_angle + span_in;
    while start_angle > end_angle {
        end_angle += two_pi;
    }
    let delta = end_angle - start_angle;
    if delta <= 0.0 {
        return Vec::new();
    }
    let arc_count = ((delta / PI * 2.0).ceil() as usize).max(1);
    let seg_angle = delta / arc_count as f64;
    let tang = (4.0 / 3.0) * (seg_angle / 4.0).tan();

    let xf = |x: f64, y: f64| {
        Point::new(
            center.x + major.x * x + minor.x * y,
            center.y + major.y * x + minor.y * y,
        )
    };
    let mut ang = start_angle;
    let (mut sy, mut sx) = ang.sin_cos();
    let mut out = Vec::with_capacity(arc_count);
    for _ in 0..arc_count {
        let (x0, y0) = (sx, sy);
        ang += seg_angle;
        let (nsy, nsx) = ang.sin_cos();
        let (x3, y3) = (nsx, nsy);
        let c1x = x0 - y0 * tang;
        let c1y = y0 + x0 * tang;
        let c2x = x3 + y3 * tang;
        let c2y = y3 - x3 * tang;
        out.push([xf(x0, y0), xf(c1x, c1y), xf(c2x, c2y), xf(x3, y3)]);
        sx = nsx;
        sy = nsy;
    }
    out
}

// --------------------------------------------------------------------------- Raw DXF IR

#[derive(Debug, Clone)]
struct RawEntity {
    dxftype: String,
    handle: Option<String>,
    layer: String,
    color: i32,
    invisible: bool,
    tags: Vec<(i32, String)>,
    /// Child `VERTEX` entities for `POLYLINE`, or `ATTRIB` entities for `INSERT`.
    children: Vec<RawEntity>,
}

impl RawEntity {
    fn get_str(&self, code: i32) -> Option<&str> {
        self.tags
            .iter()
            .find(|(c, _)| *c == code)
            .map(|(_, v)| v.as_str())
    }
    fn get_f64(&self, code: i32, default: f64) -> f64 {
        self.get_str(code)
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(default)
    }
    fn get_i32(&self, code: i32, default: i32) -> i32 {
        self.get_str(code)
            .and_then(|s| s.parse::<f64>().ok())
            .map(|v| v as i32)
            .unwrap_or(default)
    }
    fn extrusion(&self) -> [f64; 3] {
        [
            self.get_f64(210, 0.0),
            self.get_f64(220, 0.0),
            self.get_f64(230, 1.0),
        ]
    }
}

#[derive(Debug, Clone)]
struct RawBlock {
    base_point: [f64; 3],
    entities: Vec<RawEntity>,
}

#[derive(Debug, Default)]
struct RawDxf {
    blocks: IndexMap<String, RawBlock>,
    entities: Vec<RawEntity>,
    handles: IndexSet<String>,
}

fn build_raw_entity(dxftype: String, tags: Vec<(i32, String)>) -> RawEntity {
    let mut handle = None;
    let mut layer = "0".to_string();
    let mut color = 256;
    let mut invisible = false;
    for (c, v) in &tags {
        match *c {
            5 if handle.is_none() => handle = Some(v.to_ascii_uppercase()),
            8 => layer = v.clone(),
            62 => {
                if let Ok(n) = v.parse::<f64>() {
                    color = n as i32;
                }
            }
            60 => {
                if let Ok(n) = v.parse::<f64>() {
                    invisible = (n as i32) != 0;
                }
            }
            _ => {}
        }
    }
    RawEntity {
        dxftype,
        handle,
        layer,
        color,
        invisible,
        tags,
        children: Vec::new(),
    }
}

fn collect_section_entities(
    slice: &[(i32, String)],
    handles: &mut IndexSet<String>,
) -> Vec<RawEntity> {
    let mut out: Vec<RawEntity> = Vec::new();
    let mut i = 0;
    while i < slice.len() {
        if slice[i].0 != 0 {
            i += 1;
            continue;
        }
        let etype = slice[i].1.to_ascii_uppercase();
        let mut j = i + 1;
        while j < slice.len() && slice[j].0 != 0 {
            j += 1;
        }
        let tags = slice[i + 1..j].to_vec();
        let ent = build_raw_entity(etype.clone(), tags);
        if let Some(h) = &ent.handle {
            handles.insert(h.clone());
        }
        if etype == "POLYLINE" || etype == "INSERT" {
            let follow = ent.get_i32(66, 0) != 0 || etype == "POLYLINE";
            let mut parent = ent;
            i = j;
            if follow {
                while i < slice.len() {
                    if slice[i].0 != 0 {
                        i += 1;
                        continue;
                    }
                    let sub_start = i;
                    let sub_type = slice[i].1.to_ascii_uppercase();
                    let mut k = i + 1;
                    while k < slice.len() && slice[k].0 != 0 {
                        k += 1;
                    }
                    let sub_tags = slice[i + 1..k].to_vec();
                    i = k;
                    if sub_type == "SEQEND" {
                        break;
                    }
                    if (etype == "POLYLINE" && sub_type == "VERTEX")
                        || (etype == "INSERT" && sub_type == "ATTRIB")
                    {
                        let sub = build_raw_entity(sub_type, sub_tags);
                        if let Some(h) = &sub.handle {
                            handles.insert(h.clone());
                        }
                        parent.children.push(sub);
                    } else {
                        // Missing SEQEND recovery: rewind so outer loop consumes next entity.
                        i = sub_start;
                        break;
                    }
                }
            }
            out.push(parent);
            continue;
        }
        out.push(ent);
        i = j;
    }
    out
}

fn parse_raw_dxf_text(text: &str) -> RawDxf {
    let pairs = parse_group_pairs_tolerant(text);
    let mut doc = RawDxf::default();
    let mut i = 0;
    while i < pairs.len() {
        if pairs[i].0 == 0 && pairs[i].1.eq_ignore_ascii_case("SECTION") && i + 1 < pairs.len() {
            let sec_name = pairs[i + 1].1.to_ascii_uppercase();
            let start = i + 2;
            let mut end = start;
            while end < pairs.len() {
                if pairs[end].0 == 0
                    && (pairs[end].1.eq_ignore_ascii_case("ENDSEC")
                        || pairs[end].1.eq_ignore_ascii_case("EOF"))
                {
                    break;
                }
                end += 1;
            }
            let slice = &pairs[start..end];
            if sec_name == "ENTITIES" {
                doc.entities = collect_section_entities(slice, &mut doc.handles);
            } else if sec_name == "BLOCKS" {
                let mut bi = 0;
                while bi < slice.len() {
                    if slice[bi].0 == 0 && slice[bi].1.eq_ignore_ascii_case("BLOCK") {
                        let mut bj = bi + 1;
                        while bj < slice.len() && slice[bj].0 != 0 {
                            bj += 1;
                        }
                        let btags = &slice[bi + 1..bj];
                        let mut name = String::new();
                        let mut bx = 0.0;
                        let mut by = 0.0;
                        let mut bz = 0.0;
                        for (c, v) in btags {
                            match *c {
                                2 if name.is_empty() => name = v.clone(),
                                10 => bx = v.parse().unwrap_or(0.0),
                                20 => by = v.parse().unwrap_or(0.0),
                                30 => bz = v.parse().unwrap_or(0.0),
                                _ => {}
                            }
                        }
                        let mut bend = bj;
                        while bend < slice.len()
                            && !(slice[bend].0 == 0 && slice[bend].1.eq_ignore_ascii_case("ENDBLK"))
                        {
                            bend += 1;
                        }
                        let ents = collect_section_entities(&slice[bj..bend], &mut doc.handles);
                        doc.blocks.insert(
                            name,
                            RawBlock {
                                base_point: [bx, by, bz],
                                entities: ents,
                            },
                        );
                        bi = (bend + 1).min(slice.len());
                    } else {
                        bi += 1;
                    }
                }
            }
            i = (end + 1).min(pairs.len());
        } else {
            i += 1;
        }
    }
    doc
}

/// Convert a binary DXF (`AutoCAD Binary DXF`) via `dxf 0.6.2` into our [`RawDxf`] IR
/// and return its `$INSUNITS` code.
fn parse_binary_dxf(bytes: &[u8]) -> Result<(RawDxf, i32), DxfError> {
    let mut cursor = std::io::Cursor::new(bytes);
    let drawing = dxf::Drawing::load(&mut cursor).map_err(|e| DxfError::Parse(e.to_string()))?;
    let insunits = drawing.header.default_drawing_units as i32;
    let mut raw = RawDxf::default();
    for e in drawing.entities() {
        let mut tags = Vec::new();
        tags.push((8, e.common.layer.clone()));
        let dxftype;
        match &e.specific {
            dxf::entities::EntityType::Line(l) => {
                dxftype = "LINE";
                tags.push((10, l.p1.x.to_string()));
                tags.push((20, l.p1.y.to_string()));
                tags.push((11, l.p2.x.to_string()));
                tags.push((21, l.p2.y.to_string()));
            }
            dxf::entities::EntityType::Circle(c) => {
                dxftype = "CIRCLE";
                tags.push((10, c.center.x.to_string()));
                tags.push((20, c.center.y.to_string()));
                tags.push((40, c.radius.to_string()));
            }
            dxf::entities::EntityType::Arc(a) => {
                dxftype = "ARC";
                tags.push((10, a.center.x.to_string()));
                tags.push((20, a.center.y.to_string()));
                tags.push((40, a.radius.to_string()));
                tags.push((50, a.start_angle.to_string()));
                tags.push((51, a.end_angle.to_string()));
            }
            dxf::entities::EntityType::LwPolyline(pl) => {
                dxftype = "LWPOLYLINE";
                tags.push((70, i32::from(pl.is_closed()).to_string()));
                for v in &pl.vertices {
                    tags.push((10, v.x.to_string()));
                    tags.push((20, v.y.to_string()));
                    if v.bulge.abs() > 1e-12 {
                        tags.push((42, v.bulge.to_string()));
                    }
                }
            }
            dxf::entities::EntityType::ModelPoint(pt) => {
                dxftype = "POINT";
                tags.push((10, pt.location.x.to_string()));
                tags.push((20, pt.location.y.to_string()));
            }
            _ => continue,
        }
        raw.entities.push(RawEntity {
            dxftype: dxftype.to_string(),
            handle: None,
            layer: e.common.layer.clone(),
            color: e.common.color.index().map(i32::from).unwrap_or(256),
            invisible: !e.common.is_visible,
            tags,
            children: Vec::new(),
        });
    }
    Ok((raw, insunits))
}

// --------------------------------------------------------------------------- Spline / Entity parsing

#[derive(Debug, Clone)]
struct SplineParsed {
    degree: usize,
    ctrl: Vec<Point>,
    knots: Vec<f64>,
    /// Faithful mode weights (group 41 strictly after group 30/20).
    acad_weights: Vec<f64>,
    /// Modern mode weights (all group 41 values).
    all_weights: Vec<f64>,
    fit: Vec<Point>,
}

fn parse_spline_tags(e: &RawEntity) -> SplineParsed {
    let mut degree = 3usize;
    let mut knots = Vec::new();
    let mut ctrl = Vec::new();
    let mut fit = Vec::new();
    let mut all_weights = Vec::new();
    let mut acad_weights = Vec::new();
    let mut seen_non_unit_acad = false;

    let mut pending_cx: Option<f64> = None;
    let mut pending_cy: Option<f64> = None;
    let mut pending_fx: Option<f64> = None;
    let mut pending_fy: Option<f64> = None;

    let tags = &e.tags;
    let mut i = 0;
    while i < tags.len() {
        let (c, ref v) = tags[i];
        match c {
            71 => {
                if let Ok(d) = v.parse::<f64>() {
                    degree = (d as isize).max(1) as usize;
                }
            }
            40 => {
                if let Ok(k) = v.parse::<f64>() {
                    knots.push(k);
                }
            }
            41 => {
                if let Ok(w) = v.parse::<f64>() {
                    all_weights.push(w);
                }
            }
            10 => {
                if let (Some(x), Some(y)) = (pending_cx.take(), pending_cy.take()) {
                    ctrl.push(Point::new(x, y));
                    acad_weights.push(1.0);
                }
                pending_cx = v.parse::<f64>().ok();
            }
            20 => {
                pending_cy = v.parse::<f64>().ok();
            }
            30 => {
                if let (Some(x), Some(y)) = (pending_cx.take(), pending_cy.take()) {
                    ctrl.push(Point::new(x, y));
                    if i + 1 < tags.len() && tags[i + 1].0 == 41 {
                        if let Ok(w) = tags[i + 1].1.parse::<f64>() {
                            acad_weights.push(w);
                            all_weights.push(w);
                            if (w - 1.0).abs() > 1e-12 {
                                seen_non_unit_acad = true;
                            }
                            i += 1;
                        } else {
                            acad_weights.push(1.0);
                        }
                    } else {
                        acad_weights.push(1.0);
                    }
                }
            }
            11 => {
                if let (Some(x), Some(y)) = (pending_fx.take(), pending_fy.take()) {
                    fit.push(Point::new(x, y));
                }
                pending_fx = v.parse::<f64>().ok();
            }
            21 => {
                pending_fy = v.parse::<f64>().ok();
            }
            31 => {
                if let (Some(x), Some(y)) = (pending_fx.take(), pending_fy.take()) {
                    fit.push(Point::new(x, y));
                }
            }
            _ => {}
        }
        i += 1;
    }
    if let (Some(x), Some(y)) = (pending_cx.take(), pending_cy.take()) {
        ctrl.push(Point::new(x, y));
        acad_weights.push(1.0);
    }
    if let (Some(x), Some(y)) = (pending_fx.take(), pending_fy.take()) {
        fit.push(Point::new(x, y));
    }
    if !seen_non_unit_acad {
        acad_weights.clear();
    }
    SplineParsed {
        degree,
        ctrl,
        knots,
        acad_weights,
        all_weights,
        fit,
    }
}

fn parse_lwpoly_verts(e: &RawEntity) -> Vec<(Point, f64)> {
    let mut verts: Vec<(Point, f64)> = Vec::new();
    let mut cur_x: Option<f64> = None;
    let mut cur_y: Option<f64> = None;
    let mut cur_b = 0.0_f64;
    for (c, v) in &e.tags {
        match *c {
            10 => {
                if let Some(x) = cur_x.take() {
                    verts.push((Point::new(x, cur_y.take().unwrap_or(0.0)), cur_b));
                    cur_b = 0.0;
                }
                cur_x = v.parse::<f64>().ok();
            }
            20 => {
                cur_y = v.parse::<f64>().ok();
            }
            42 => {
                cur_b = v.parse::<f64>().unwrap_or(0.0);
            }
            _ => {}
        }
    }
    if let Some(x) = cur_x {
        verts.push((Point::new(x, cur_y.unwrap_or(0.0)), cur_b));
    }
    verts
}

fn clamp_faithful_bulge(b: f64) -> f64 {
    if (1.0 - b.abs()).abs() <= 1e-3 && b != 0.0 {
        b.signum()
    } else {
        b
    }
}

// --------------------------------------------------------------------------- Faithful Rules Engine

#[inline]
fn norm_pi(mut a: f64) -> f64 {
    let two_pi = 2.0 * PI;
    a %= two_pi;
    if a <= -PI {
        a += two_pi;
    } else if a > PI {
        a -= two_pi;
    }
    a
}

#[inline]
fn polar(c: Point, r: f64, a: f64) -> Point {
    Point::new(c.x + r * a.cos(), c.y + r * a.sin())
}

fn arc_glyph_faithful(c: Point, r: f64, a0_in: f64, a1_in: f64) -> Option<Glyph> {
    let sw = a1_in - a0_in;
    if sw < 1e-8 || r <= 0.0 {
        return None;
    }
    let a0 = norm_pi(a0_in);
    let a1 = a0 + sw;
    let p0 = polar(c, r, a0);
    let p1 = polar(c, r, a1);
    if sw < ARC_MIN_SWEEP && r - r * (sw * 0.5).cos() < ARC_MIN_SAGITTA {
        return Some(Glyph::new(GlyphData::Line { start: p0, end: p1 }, 1));
    }
    Some(Glyph::new(
        GlyphData::Arc {
            center: c,
            radius: r,
            a0,
            a1,
        },
        1,
    ))
}

#[derive(Debug, Clone, Copy)]
struct Level {
    lin: [f64; 4], // (a, b, c, d): x' = a*x + b*y
    off: Point,
    ang: [f64; 4],
    rscale: Option<f64>,
}

impl Level {
    fn p(&self, q: Point) -> Point {
        Point::new(
            self.lin[0] * q.x + self.lin[1] * q.y + self.off.x,
            self.lin[2] * q.x + self.lin[3] * q.y + self.off.y,
        )
    }
    fn v(&self, q: Point, m: Option<[f64; 4]>) -> Point {
        let l = m.unwrap_or(self.lin);
        Point::new(l[0] * q.x + l[1] * q.y, l[2] * q.x + l[3] * q.y)
    }
    fn mirrored(&self) -> bool {
        self.ang[0] * self.ang[3] - self.ang[1] * self.ang[2] < 0.0
    }
}

#[inline]
fn mul2(m: [f64; 4], n: [f64; 4]) -> [f64; 4] {
    [
        m[0] * n[0] + m[1] * n[2],
        m[0] * n[1] + m[1] * n[3],
        m[2] * n[0] + m[3] * n[2],
        m[2] * n[1] + m[3] * n[3],
    ]
}

fn insert_level(e: &RawEntity, blk: &RawBlock) -> Level {
    let sx = e.get_f64(41, 1.0);
    let sy = e.get_f64(42, 1.0);
    let rot = e.get_f64(50, 0.0).to_radians();
    let (sr, cr) = rot.sin_cos();
    let r_mat = [cr, -sr, sr, cr];
    let ocs = OcsFrame::from_extrusion(e.extrusion());
    let o_mat = ocs.lin_2d();
    let lin = mul2(o_mat, mul2(r_mat, [sx, 0.0, 0.0, sy]));
    let ang = mul2(
        o_mat,
        mul2(
            r_mat,
            [
                if sx < MIRROR_TOL { -1.0 } else { 1.0 },
                0.0,
                0.0,
                if sy < MIRROR_TOL { -1.0 } else { 1.0 },
            ],
        ),
    );
    let rscale = if (sx.abs() - sy.abs()).abs() < UNIFORM_TOL {
        Some(sx.abs())
    } else {
        None
    };
    let ip3 = ocs.to_wcs3([e.get_f64(10, 0.0), e.get_f64(20, 0.0), e.get_f64(30, 0.0)]);
    let bx = blk.base_point[0];
    let by = blk.base_point[1];
    let off = Point::new(
        ip3[0] - (lin[0] * bx + lin[1] * by),
        ip3[1] - (lin[2] * bx + lin[3] * by),
    );
    Level {
        lin,
        off,
        ang,
        rscale,
    }
}

#[derive(Debug, Clone)]
enum WorkGlyph {
    Concrete(Glyph),
    EllipseSrc {
        center: Point,
        major: Point,
        ratio: f64,
        t0: f64,
        t1: f64,
    },
}

fn norm_t0(mut t0: f64, mut t1: f64) -> (f64, f64) {
    let two_pi = 2.0 * PI;
    while t0 > PI {
        t0 -= two_pi;
        t1 -= two_pi;
    }
    while t0 <= -PI {
        t0 += two_pi;
        t1 += two_pi;
    }
    (t0, t1)
}

fn xform_work_glyph(wg: WorkGlyph, lv: &Level) -> WorkGlyph {
    match wg {
        WorkGlyph::EllipseSrc {
            center,
            major,
            ratio,
            mut t0,
            mut t1,
        } => {
            if lv.mirrored() {
                let (nt0, nt1) = norm_t0(-t1, -t0);
                t0 = nt0;
                t1 = nt1;
            }
            WorkGlyph::EllipseSrc {
                center: lv.p(center),
                major: lv.v(major, None),
                ratio,
                t0,
                t1,
            }
        }
        WorkGlyph::Concrete(g) => {
            let data = match g.data {
                GlyphData::Point { p } => GlyphData::Point { p: lv.p(p) },
                GlyphData::Line { start, end } => GlyphData::Line {
                    start: lv.p(start),
                    end: lv.p(end),
                },
                GlyphData::Circle { center, radius } => GlyphData::Circle {
                    center: lv.p(center),
                    radius: match lv.rscale {
                        Some(rs) => radius * rs,
                        None => radius,
                    },
                },
                GlyphData::Arc {
                    center,
                    radius,
                    a0,
                    a1,
                } => {
                    let ang = |a: f64| {
                        let v = lv.v(Point::new(a.cos(), a.sin()), Some(lv.ang));
                        v.y.atan2(v.x)
                    };
                    let sw = a1 - a0;
                    let na0 = norm_pi(if lv.mirrored() { ang(a1) } else { ang(a0) });
                    GlyphData::Arc {
                        center: lv.p(center),
                        radius: match lv.rscale {
                            Some(rs) => radius * rs,
                            None => radius,
                        },
                        a0: na0,
                        a1: na0 + sw,
                    }
                }
                GlyphData::LwPoly { flag, verts } => {
                    let neg = if lv.mirrored() { -1.0 } else { 1.0 };
                    GlyphData::LwPoly {
                        flag,
                        verts: verts.into_iter().map(|(p, b)| (lv.p(p), b * neg)).collect(),
                    }
                }
                GlyphData::Spline {
                    ctrl,
                    knots,
                    u0,
                    u1,
                } => GlyphData::Spline {
                    ctrl: ctrl.into_iter().map(|p| lv.p(p)).collect(),
                    knots,
                    u0,
                    u1,
                },
                other => other,
            };
            WorkGlyph::Concrete(Glyph::new(data, g.dir))
        }
    }
}

fn is_straight(ctrl: &[Point]) -> bool {
    if ctrl.is_empty() {
        return true;
    }
    let a = ctrl[0];
    let b = *ctrl.last().unwrap();
    let len = a.dist_to(b);
    if len < 1e-12 {
        return ctrl.iter().all(|q| a.dist_to(*q) < STRAIGHT_TOL);
    }
    ctrl.iter()
        .all(|q| ((b.x - a.x) * (a.y - q.y) - (a.x - q.x) * (b.y - a.y)).abs() / len < STRAIGHT_TOL)
}

fn norm_knots(knots: &[f64]) -> Vec<f64> {
    let k0 = knots[0];
    let mut ks: Vec<f64> = knots.iter().map(|k| k - k0).collect();
    let last = *ks.last().unwrap_or(&0.0);
    if last > 1e-9 && last < 0.5 {
        let s = 2.0 / last;
        for k in &mut ks {
            *k *= s;
        }
    }
    ks
}

fn spline_piece_faithful(ctrl: Vec<Point>, knots: Vec<f64>, u1: i64) -> Glyph {
    if is_straight(&ctrl) {
        Glyph::new(
            GlyphData::Line {
                start: ctrl[0],
                end: *ctrl.last().unwrap(),
            },
            1,
        )
    } else {
        Glyph::new(
            GlyphData::Spline {
                ctrl,
                knots,
                u0: 0,
                u1,
            },
            1,
        )
    }
}

fn ellipse_glyphs_faithful(
    center: Point,
    major: Point,
    ratio: f64,
    mut t0: f64,
    mut t1: f64,
) -> Vec<Glyph> {
    if !t0.is_finite() || !t1.is_finite() || !ratio.is_finite() {
        return Vec::new();
    }
    let two_pi = 2.0 * PI;
    if t0 < -PI {
        t0 += two_pi;
        t1 += two_pi;
    }
    if t0 > PI {
        t0 -= two_pi;
        t1 -= two_pi;
    }
    if t1 < t0 {
        t1 += two_pi;
    }
    let a = major;
    let b = Point::new(-a.y * ratio, a.x * ratio);
    let eval_p = |t: f64| {
        let (st, ct) = t.sin_cos();
        Point::new(
            center.x + a.x * ct + b.x * st,
            center.y + a.y * ct + b.y * st,
        )
    };
    let eval_d = |t: f64| {
        let (st, ct) = t.sin_cos();
        Point::new(-a.x * st + b.x * ct, -a.y * st + b.y * ct)
    };
    let q = PI / 2.0;
    let mut cuts = vec![t0];
    let mut t = t0;
    let mut guard = 0usize;
    while t1 - t > 1e-8 && guard < 1024 {
        guard += 1;
        let mut nxt = (t / q).trunc() * q + q; // _ftol truncation toward zero
        if nxt - t < 0.01 {
            nxt += q;
        }
        let next_t = nxt.min(t1);
        if !(next_t > t) {
            break;
        }
        t = next_t;
        cuts.push(t);
    }
    let count = cuts.len() - 1;
    let mut k_end = if count > 0 { 1.0 / count as f64 } else { 1.0 };
    if k_end < 0.5 {
        k_end = 2.0;
    }
    let knots = vec![0.0, 0.0, 0.0, 0.0, k_end, k_end, k_end, k_end];
    let mut out = Vec::with_capacity(count);
    for w in cuts.windows(2) {
        let (u, v) = (w[0], w[1]);
        let k = (4.0 / 3.0) * ((v - u) / 4.0).tan();
        let p0 = eval_p(u);
        let p3 = eval_p(v);
        let d0 = eval_d(u);
        let d3 = eval_d(v);
        let ctrl = vec![
            p0,
            Point::new(p0.x + k * d0.x, p0.y + k * d0.y),
            Point::new(p3.x - k * d3.x, p3.y - k * d3.y),
            p3,
        ];
        out.push(Glyph::new(
            GlyphData::Spline {
                ctrl,
                knots: knots.clone(),
                u0: 0,
                u1: 4,
            },
            1,
        ));
    }
    out
}

fn spline_glyphs_faithful(e: &RawEntity) -> Vec<Glyph> {
    let sp = parse_spline_tags(e);
    let mut ctrl = sp.ctrl;
    let mut knots = sp.knots;
    let mut deg = sp.degree;
    if ctrl.is_empty() && sp.fit.len() >= 2 {
        if let Some((c, k, d)) = fit_points_to_cubic_bspline(&sp.fit) {
            ctrl = c;
            knots = k;
            deg = d;
        } else {
            return Vec::new();
        }
    }
    let n = ctrl.len();
    if n < 2 {
        return Vec::new();
    }
    if n == 2 {
        return vec![Glyph::new(
            GlyphData::Line {
                start: ctrl[0],
                end: ctrl[1],
            },
            1,
        )];
    }
    let w = sp.acad_weights;
    if deg == 2 && (n - 3) % 2 == 0 && knots.len() == n + 3 {
        let mut out = Vec::new();
        let mut i = 0;
        while i + 2 < n {
            let wm = if w.len() == n { w[i + 1] } else { 1.0 };
            let denom = wm + wm + 1.0;
            let k = if denom.abs() > 1e-12 {
                wm * QUAD_TO_CUBIC / denom
            } else {
                0.0
            };
            let (p0, p1, p2) = (ctrl[i], ctrl[i + 1], ctrl[i + 2]);
            let q1 = Point::new(p0.x + (p1.x - p0.x) * k, p0.y + (p1.y - p0.y) * k);
            let q2 = Point::new(p2.x + (p1.x - p2.x) * k, p2.y + (p1.y - p2.y) * k);
            out.push(spline_piece_faithful(
                vec![p0, q1, q2, p2],
                vec![0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0],
                n as i64,
            ));
            i += 2;
        }
        return out;
    }
    if deg != 3 || knots.len() != n + 4 {
        let unit_w = vec![1.0; n];
        let mut use_knots = knots.clone();
        if use_knots.len() != n + deg + 1 {
            use_knots = uniform_clamped_knots(n, deg);
        }
        let spans = boehm_decompose_nurbs(&ctrl, &use_knots, &unit_w, deg);
        let mut out = Vec::new();
        for spn in spans {
            let mut pts = spn.ctrl;
            if pts.len() == 2 {
                pts = vec![pts[0], pts[0], pts[1], pts[1]];
            } else if pts.len() == 3 {
                let (p0, p1, p2) = (pts[0], pts[1], pts[2]);
                pts = vec![
                    p0,
                    Point::new(
                        p0.x + (2.0 / 3.0) * (p1.x - p0.x),
                        p0.y + (2.0 / 3.0) * (p1.y - p0.y),
                    ),
                    Point::new(
                        p2.x + (2.0 / 3.0) * (p1.x - p2.x),
                        p2.y + (2.0 / 3.0) * (p1.y - p2.y),
                    ),
                    p2,
                ];
            }
            let (out_knots, out_u1) = if pts.len() <= 4 {
                (vec![0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0], 3i64)
            } else {
                let p = pts.len() - 1;
                let mut kv = vec![0.0; p + 1];
                kv.resize(2 * (p + 1), 1.0);
                (kv, p as i64)
            };
            out.push(spline_piece_faithful(pts, out_knots, out_u1));
        }
        return out;
    }
    vec![spline_piece_faithful(ctrl, norm_knots(&knots), 3)]
}

fn uniform_clamped_knots(n: usize, deg: usize) -> Vec<f64> {
    let mut knots = Vec::with_capacity(n + deg + 1);
    for _ in 0..=deg {
        knots.push(0.0);
    }
    let interior = n.saturating_sub(deg + 1);
    for i in 1..=interior {
        knots.push(i as f64);
    }
    let end = (interior + 1) as f64;
    for _ in 0..=deg {
        knots.push(end);
    }
    knots
}

fn entity_work_glyphs_faithful(e: &RawEntity) -> Vec<WorkGlyph> {
    let t = e.dxftype.as_str();
    match t {
        "LINE" => {
            let a = Point::new(e.get_f64(10, 0.0), e.get_f64(20, 0.0));
            let b = Point::new(e.get_f64(11, 0.0), e.get_f64(21, 0.0));
            if a.dist_to(b) > 1e-9 {
                vec![WorkGlyph::Concrete(Glyph::new(
                    GlyphData::Line { start: a, end: b },
                    1,
                ))]
            } else {
                Vec::new()
            }
        }
        "ARC" | "CIRCLE" => {
            let ocs = OcsFrame::from_extrusion(e.extrusion());
            let c3 = ocs.to_wcs3([e.get_f64(10, 0.0), e.get_f64(20, 0.0), e.get_f64(30, 0.0)]);
            let c = Point::new(c3[0], c3[1]);
            let r = e.get_f64(40, 0.0);
            if r <= 0.0 {
                return Vec::new();
            }
            if t == "CIRCLE" {
                return vec![WorkGlyph::Concrete(Glyph::new(
                    GlyphData::Circle {
                        center: c,
                        radius: r,
                    },
                    1,
                ))];
            }
            let mut a0 = e.get_f64(50, 0.0).to_radians();
            let mut a1 = e.get_f64(51, 360.0).to_radians();
            if a1 < a0 {
                a1 += 2.0 * PI;
            }
            if ocs.is_mirrored_xy() {
                let l = ocs.lin_2d();
                let ang = |x: f64| {
                    let (sx, cx) = x.sin_cos();
                    (l[2] * cx + l[3] * sx).atan2(l[0] * cx + l[1] * sx)
                };
                let sw = a1 - a0;
                a0 = ang(a1);
                a1 = a0 + sw;
            }
            arc_glyph_faithful(c, r, a0, a1)
                .map(WorkGlyph::Concrete)
                .into_iter()
                .collect()
        }
        "LWPOLYLINE" => {
            let ocs = OcsFrame::from_extrusion(e.extrusion());
            let elev = e.get_f64(38, 0.0);
            let mirrored = ocs.is_mirrored_xy();
            let closed = (e.get_i32(70, 0) & 1) != 0;
            let verts: Vec<(Point, f64)> = parse_lwpoly_verts(e)
                .into_iter()
                .map(|(p, b)| {
                    let w = ocs.to_wcs3([p.x, p.y, elev]);
                    let b = clamp_faithful_bulge(b);
                    (Point::new(w[0], w[1]), if mirrored { -b } else { b })
                })
                .collect();
            if verts.len() < 2 {
                return Vec::new();
            }
            vec![WorkGlyph::Concrete(Glyph::new(
                GlyphData::LwPoly {
                    flag: i32::from(closed),
                    verts,
                },
                1,
            ))]
        }
        "POLYLINE" => {
            let flags = e.get_i32(70, 0);
            if (flags & (16 | 64)) != 0 {
                return Vec::new(); // polygon mesh / polyface mesh
            }
            let two_d = (flags & 8) == 0;
            let closed = (flags & 1) != 0;
            let ocs = OcsFrame::from_extrusion(e.extrusion());
            let mirrored = two_d && ocs.is_mirrored_xy();
            let mut verts = Vec::with_capacity(e.children.len());
            for v in &e.children {
                let p3 = [v.get_f64(10, 0.0), v.get_f64(20, 0.0), v.get_f64(30, 0.0)];
                let p = if two_d {
                    let w = ocs.to_wcs3(p3);
                    Point::new(w[0], w[1])
                } else {
                    Point::new(p3[0], p3[1])
                };
                let b = if two_d {
                    let raw_b = clamp_faithful_bulge(v.get_f64(42, 0.0));
                    if mirrored { -raw_b } else { raw_b }
                } else {
                    0.0
                };
                verts.push((p, b));
            }
            if verts.len() < 2 {
                return Vec::new();
            }
            vec![WorkGlyph::Concrete(Glyph::new(
                GlyphData::LwPoly {
                    flag: i32::from(closed),
                    verts,
                },
                1,
            ))]
        }
        "SPLINE" | "HELIX" => spline_glyphs_faithful(e)
            .into_iter()
            .map(WorkGlyph::Concrete)
            .collect(),
        "ELLIPSE" => {
            let center = Point::new(e.get_f64(10, 0.0), e.get_f64(20, 0.0));
            let major = Point::new(e.get_f64(11, 1.0), e.get_f64(21, 0.0));
            let ratio = e.get_f64(40, 1.0);
            let mut t0 = e.get_f64(41, 0.0);
            let mut t1 = e.get_f64(42, 2.0 * PI);
            let ext = normalize3(e.extrusion());
            let major3 = [major.x, major.y, e.get_f64(31, 0.0)];
            let minor3 = cross3(ext, major3);
            let std_min = [-major.y * ratio, major.x * ratio];
            if minor3[0] * std_min[0] + minor3[1] * std_min[1] < 0.0 {
                let (nt0, nt1) = (-t1, -t0);
                t0 = nt0;
                t1 = nt1;
            }
            if ((t1 - t0).rem_euclid(2.0 * PI)).abs() < 1e-9 && (t1 - t0).abs() > 1e-9 {
                t1 = t0 + 2.0 * PI;
            }
            vec![WorkGlyph::EllipseSrc {
                center,
                major,
                ratio,
                t0,
                t1,
            }]
        }
        "POINT" => vec![WorkGlyph::Concrete(Glyph::new(
            GlyphData::Point {
                p: Point::new(e.get_f64(10, 0.0), e.get_f64(20, 0.0)),
            },
            1,
        ))],
        _ => Vec::new(),
    }
}

#[derive(Debug, Clone)]
struct TextItem {
    text: String,
    insert: Point,
    height: f64,
    rotation_deg: f64,
    ready: Option<Vec<Contour>>,
}

#[derive(Debug, Clone)]
struct Item {
    glyphs: Vec<Glyph>,
    key: (String, i32),
}

fn collect_faithful(
    entities: &[RawEntity],
    blocks: &IndexMap<String, RawBlock>,
    levels: &[Level],
    depth: usize,
    limits: &ImportLimits,
    budget: &mut EntityBudget,
    items: &mut Vec<Item>,
    texts: &mut Vec<TextItem>,
) -> Result<(), DxfError> {
    for e in entities {
        budget.add(1)?;
        if e.invisible {
            continue;
        }
        let t = e.dxftype.as_str();
        if t == "INSERT" {
            if depth >= limits.max_insert_depth {
                continue;
            }
            let bname = e.get_str(2).unwrap_or("");
            let Some(blk) = blocks.get(bname) else {
                continue;
            };
            let lv = insert_level(e, blk);
            let mut next_levels = Vec::with_capacity(levels.len() + 1);
            next_levels.push(lv);
            next_levels.extend_from_slice(levels);
            collect_faithful(
                &blk.entities,
                blocks,
                &next_levels,
                depth + 1,
                limits,
                budget,
                items,
                texts,
            )?;
            continue;
        }
        if matches!(
            t,
            "XLINE"
                | "RAY"
                | "HATCH"
                | "DIMENSION"
                | "LEADER"
                | "MLEADER"
                | "IMAGE"
                | "WIPEOUT"
                | "MLINE"
                | "ATTRIB"
                | "ATTDEF"
                | "VIEWPORT"
                | "TOLERANCE"
                | "MESH"
                | "3DSOLID"
                | "BODY"
                | "3DFACE"
                | "SOLID"
                | "TRACE"
                | "REGION"
        ) {
            continue;
        }
        let key = (e.layer.clone(), e.color);
        if t == "TEXT" || t == "MTEXT" {
            let txt = if t == "MTEXT" {
                let mut joined = String::new();
                for (c, v) in &e.tags {
                    if *c == 3 || *c == 1 {
                        joined.push_str(v);
                    }
                }
                mtext_to_plain(&joined)
            } else {
                e.get_str(1).unwrap_or("").to_string()
            };
            let mut p = if t == "TEXT" {
                let ocs = OcsFrame::from_extrusion(e.extrusion());
                let w = ocs.to_wcs3([e.get_f64(10, 0.0), e.get_f64(20, 0.0), e.get_f64(30, 0.0)]);
                Point::new(w[0], w[1])
            } else {
                Point::new(e.get_f64(10, 0.0), e.get_f64(20, 0.0))
            };
            let mut h = e.get_f64(40, 2.5);
            if h <= 0.0 {
                h = 2.5;
            }
            let mut ang = e.get_f64(50, 0.0).to_radians();
            for lv in levels {
                p = lv.p(p);
                let (sa, ca) = ang.sin_cos();
                let v = lv.v(Point::new(ca, sa), None);
                ang = v.y.atan2(v.x);
                if let Some(rs) = lv.rscale {
                    h *= rs;
                }
            }
            texts.push(TextItem {
                text: txt,
                insert: p,
                height: h,
                rotation_deg: ang.to_degrees(),
                ready: None,
            });
            continue;
        }
        let mut wgs = entity_work_glyphs_faithful(e);
        for lv in levels {
            wgs = wgs.into_iter().map(|g| xform_work_glyph(g, lv)).collect();
        }
        let mut gl = Vec::new();
        for wg in wgs {
            match wg {
                WorkGlyph::Concrete(g) => gl.push(g),
                WorkGlyph::EllipseSrc {
                    center,
                    major,
                    ratio,
                    t0,
                    t1,
                } => gl.extend(ellipse_glyphs_faithful(center, major, ratio, t0, t1)),
            }
        }
        if !gl.is_empty() {
            items.push(Item { glyphs: gl, key });
        }
    }
    Ok(())
}

// --------------------------------------------------------------------------- Modern Rules Engine

#[derive(Debug, Clone, Copy)]
struct Affine2 {
    lin: [f64; 4], // x' = a*x + b*y + ox, y' = c*x + d*y + oy
    off: Point,
}

impl Affine2 {
    const IDENT: Self = Self {
        lin: [1.0, 0.0, 0.0, 1.0],
        off: Point::origin(),
    };
    fn p(&self, q: Point) -> Point {
        Point::new(
            self.lin[0] * q.x + self.lin[1] * q.y + self.off.x,
            self.lin[2] * q.x + self.lin[3] * q.y + self.off.y,
        )
    }
    fn v(&self, q: Point) -> Point {
        Point::new(
            self.lin[0] * q.x + self.lin[1] * q.y,
            self.lin[2] * q.x + self.lin[3] * q.y,
        )
    }
    fn compose(&self, inner: &Affine2) -> Affine2 {
        let lin = mul2(self.lin, inner.lin);
        let off = self.p(inner.off);
        Affine2 { lin, off }
    }
    fn det(&self) -> f64 {
        self.lin[0] * self.lin[3] - self.lin[1] * self.lin[2]
    }
    fn uniform_scale(&self) -> Option<f64> {
        let u = Point::new(self.lin[0], self.lin[2]);
        let v = Point::new(self.lin[1], self.lin[3]);
        let nu = u.x.hypot(u.y);
        let nv = v.x.hypot(v.y);
        let dot = u.x * v.x + u.y * v.y;
        if (nu - nv).abs() <= 1e-6 * nu.max(nv).max(1.0) && dot.abs() <= 1e-6 * nu * nv {
            Some(nu)
        } else {
            None
        }
    }
    fn is_identity(&self) -> bool {
        (self.lin[0] - 1.0).abs() < 1e-12
            && self.lin[1].abs() < 1e-12
            && self.lin[2].abs() < 1e-12
            && (self.lin[3] - 1.0).abs() < 1e-12
            && self.off.x.abs() < 1e-12
            && self.off.y.abs() < 1e-12
    }
}

fn poly_glyph_modern(pts: &[Point], closed: bool) -> Option<Glyph> {
    let mut verts: Vec<(Point, f64)> = Vec::with_capacity(pts.len());
    for &p in pts {
        if verts.last().is_none_or(|(prev, _)| prev.dist_to(p) > 1e-9) {
            verts.push((p, 0.0));
        }
    }
    if closed && verts.len() > 2 && verts[0].0.dist_to(verts.last().unwrap().0) <= 1e-9 {
        verts.pop();
    }
    if verts.len() < 2 {
        return None;
    }
    Some(Glyph::new(
        GlyphData::LwPoly {
            flag: i32::from(closed && verts.len() > 2),
            verts,
        },
        1,
    ))
}

fn arc_glyph_modern(c: Point, r: f64, a0_in: f64, a1_in: f64) -> Option<Glyph> {
    let sw = a1_in - a0_in;
    if sw < 1e-9 || r <= 0.0 {
        return None;
    }
    let a0 = a0_in.sin().atan2(a0_in.cos());
    Some(Glyph::new(
        GlyphData::Arc {
            center: c,
            radius: r,
            a0,
            a1: a0 + sw,
        },
        1,
    ))
}

fn flatten_cubic_list(beziers: &[[Point; 4]], tol: f64) -> Option<Glyph> {
    if beziers.is_empty() {
        return None;
    }
    let mut pts = Vec::new();
    pts.push(beziers[0][0]);
    for b in beziers {
        if pts.last().is_some_and(|p| p.dist_to(b[0]) > 1e-12) {
            pts.push(b[0]);
        }
        bezier4_flattening(*b, tol, MODERN_MIN_SEGMENTS, &mut pts);
    }
    let closed = pts.len() > 2 && pts[0].dist_to(*pts.last().unwrap()) <= 1e-9;
    poly_glyph_modern(&pts, closed)
}

fn spline_glyphs_modern(e: &RawEntity, xf: &Affine2, tol: f64) -> Vec<Glyph> {
    let sp = parse_spline_tags(e);
    let mut ctrl = sp.ctrl;
    let mut knots = sp.knots;
    let mut deg = sp.degree;
    let mut weights = sp.all_weights;
    if ctrl.is_empty() && sp.fit.len() >= 2 {
        if let Some((c, k, d)) = fit_points_to_cubic_bspline(&sp.fit) {
            ctrl = c;
            knots = k;
            deg = d;
            weights.clear();
        } else {
            return Vec::new();
        }
    }
    let n = ctrl.len();
    if n < 2 {
        return Vec::new();
    }
    let ctrl_t: Vec<Point> = ctrl.into_iter().map(|p| xf.p(p)).collect();
    if n == 2 {
        return vec![Glyph::new(
            GlyphData::Line {
                start: ctrl_t[0],
                end: ctrl_t[1],
            },
            1,
        )];
    }
    if knots.len() != n + deg + 1 {
        knots = uniform_clamped_knots(n, deg);
    }
    let is_rational = weights.len() == n && weights.iter().any(|&w| (w - 1.0).abs() > 1e-12);
    let use_w = if weights.len() == n {
        weights
    } else {
        vec![1.0; n]
    };
    let u0 = knots[deg];
    let u1 = knots[n];
    let is_clamped = knots[..=deg].iter().all(|&k| (k - u0).abs() < 1e-9)
        && knots[n..].iter().all(|&k| (k - u1).abs() < 1e-9);

    let beziers: Vec<[Point; 4]> = if deg == 3 && !is_rational && is_clamped {
        boehm_decompose_nurbs(&ctrl_t, &knots, &use_w, 3)
            .into_iter()
            .filter_map(|s| {
                if s.ctrl.len() == 4 {
                    Some([s.ctrl[0], s.ctrl[1], s.ctrl[2], s.ctrl[3]])
                } else {
                    None
                }
            })
            .collect()
    } else {
        // ezdxf approximation_params(level=4): chord-length subdivided 3 times -> cubic interpolation
        let mut chord = vec![0.0_f64; n];
        let mut total = 0.0_f64;
        for i in 1..n {
            total += ctrl_t[i].dist_to(ctrl_t[i - 1]);
            chord[i] = total;
        }
        let mut params: Vec<f64> = if total > 1e-12 {
            chord.iter().map(|c| u0 + (c / total) * (u1 - u0)).collect()
        } else {
            (0..n)
                .map(|i| u0 + (i as f64 / (n - 1) as f64) * (u1 - u0))
                .collect()
        };
        for _ in 0..3 {
            let mut next = Vec::with_capacity(params.len() * 2);
            for w in params.windows(2) {
                next.push(w[0]);
                next.push(0.5 * (w[0] + w[1]));
            }
            next.push(*params.last().unwrap());
            params = next;
        }
        let pts: Vec<Point> = params
            .iter()
            .map(|&u| nurbs_point(&ctrl_t, &knots, &use_w, deg, u))
            .collect();
        cubic_bezier_interpolation(&pts)
    };

    flatten_cubic_list(&beziers, tol).into_iter().collect()
}

fn ellipse_glyphs_modern(
    center: Point,
    major: Point,
    minor: Point,
    t0: f64,
    t1: f64,
    tol: f64,
) -> Vec<Glyph> {
    let mut span = t1 - t0;
    if span.abs() < 1e-9 {
        return Vec::new();
    }
    if (span.rem_euclid(2.0 * PI)).abs() < 1e-9 && span.abs() > 1e-9 {
        span = 2.0 * PI;
    } else if span < 0.0 {
        span = span.rem_euclid(2.0 * PI);
    }
    let beziers = cubic_beziers_from_ellipse(center, major, minor, t0, span);
    flatten_cubic_list(&beziers, tol).into_iter().collect()
}

fn entity_glyphs_modern(e: &RawEntity, xf: &Affine2, tol: f64) -> Vec<Glyph> {
    let t = e.dxftype.as_str();
    match t {
        "LINE" => {
            let a = xf.p(Point::new(e.get_f64(10, 0.0), e.get_f64(20, 0.0)));
            let b = xf.p(Point::new(e.get_f64(11, 0.0), e.get_f64(21, 0.0)));
            if a.dist_to(b) > 1e-9 {
                vec![Glyph::new(GlyphData::Line { start: a, end: b }, 1)]
            } else {
                Vec::new()
            }
        }
        "CIRCLE" | "ARC" => {
            let ocs = OcsFrame::from_extrusion(e.extrusion());
            let r = e.get_f64(40, 0.0).abs();
            if r <= 1e-12 {
                return Vec::new();
            }
            let c3 = ocs.to_wcs3([e.get_f64(10, 0.0), e.get_f64(20, 0.0), e.get_f64(30, 0.0)]);
            let c_wcs = Point::new(c3[0], c3[1]);
            let sign = ocs.planar_sign();
            let uniform = xf.uniform_scale();
            if sign != 0
                && let Some(us) = uniform
            {
                let c = xf.p(c_wcs);
                let nr = r * us;
                if t == "CIRCLE" {
                    return vec![Glyph::new(
                        GlyphData::Circle {
                            center: c,
                            radius: nr,
                        },
                        1,
                    )];
                }
                let mut a0 = e.get_f64(50, 0.0).to_radians();
                let mut a1 = e.get_f64(51, 360.0).to_radians();
                while a1 <= a0 {
                    a1 += 2.0 * PI;
                }
                if sign < 0 {
                    let (na0, na1) = (PI - a1, PI - a0);
                    a0 = na0;
                    a1 = na1;
                }
                let sw = a1 - a0;
                let rot_ang = |a: f64| {
                    let (sa, ca) = a.sin_cos();
                    let v = xf.v(Point::new(ca, sa));
                    v.y.atan2(v.x)
                };
                let na0 = if xf.det() < 0.0 {
                    rot_ang(a1)
                } else {
                    rot_ang(a0)
                };
                return arc_glyph_modern(c, nr, na0, na0 + sw).into_iter().collect();
            }

            // Tilted extrusion or non-uniform scale -> ELLIPSE flattening!
            let major_wcs = {
                let v = ocs.to_wcs3([r, 0.0, 0.0]);
                Point::new(v[0], v[1])
            };
            let minor_wcs = {
                let v = ocs.to_wcs3([0.0, r, 0.0]);
                Point::new(v[0], v[1])
            };
            let (t0, t1) = if t == "CIRCLE" {
                (0.0, 2.0 * PI)
            } else {
                let a0 = e.get_f64(50, 0.0).to_radians();
                let mut a1 = e.get_f64(51, 360.0).to_radians();
                while a1 <= a0 {
                    a1 += 2.0 * PI;
                }
                (a0, a1)
            };
            ellipse_glyphs_modern(xf.p(c_wcs), xf.v(major_wcs), xf.v(minor_wcs), t0, t1, tol)
        }
        "LWPOLYLINE" | "POLYLINE" => {
            let ocs = OcsFrame::from_extrusion(e.extrusion());
            let sign = ocs.planar_sign();
            let neg_b =
                (if sign < 0 { -1.0 } else { 1.0 }) * (if xf.det() < 0.0 { -1.0 } else { 1.0 });
            let (verts, closed, is_3d): (Vec<(Point, f64)>, bool, bool) = if t == "LWPOLYLINE" {
                let elev = e.get_f64(38, 0.0);
                let vs = parse_lwpoly_verts(e)
                    .into_iter()
                    .map(|(p, b)| {
                        let w = ocs.to_wcs3([p.x, p.y, elev]);
                        (xf.p(Point::new(w[0], w[1])), b * neg_b)
                    })
                    .collect();
                (vs, (e.get_i32(70, 0) & 1) != 0, false)
            } else {
                let flags = e.get_i32(70, 0);
                if (flags & (16 | 64)) != 0 {
                    return Vec::new();
                }
                let is_3d = (flags & 8) != 0;
                let vs = e
                    .children
                    .iter()
                    .map(|v| {
                        let p3 = [v.get_f64(10, 0.0), v.get_f64(20, 0.0), v.get_f64(30, 0.0)];
                        let p = if is_3d {
                            xf.p(Point::new(p3[0], p3[1]))
                        } else {
                            let w = ocs.to_wcs3(p3);
                            xf.p(Point::new(w[0], w[1]))
                        };
                        let b = if is_3d {
                            0.0
                        } else {
                            v.get_f64(42, 0.0) * neg_b
                        };
                        (p, b)
                    })
                    .collect();
                (vs, (flags & 1) != 0, is_3d)
            };
            if verts.len() < 2 {
                return Vec::new();
            }
            if !is_3d && xf.uniform_scale().is_none() && verts.iter().any(|(_, b)| b.abs() > 1e-9) {
                // Non-uniformly scaled bulged polyline: flatten arcs via ellipse approximation
                let mut pts = Vec::new();
                let count = if closed { verts.len() } else { verts.len() - 1 };
                for i in 0..count {
                    let (p0, b) = verts[i];
                    let (p1, _) = verts[(i + 1) % verts.len()];
                    if pts
                        .last()
                        .is_none_or(|prev: &Point| prev.dist_to(p0) > 1e-9)
                    {
                        pts.push(p0);
                    }
                    if let Some(a) = Arc::from_bulge(p0, p1, b) {
                        let r = a.radius();
                        let a0 = a.start_angle();
                        let sw = a.sweep();
                        let n = (sw.abs() / (PI / 16.0)).ceil().max(4.0) as usize;
                        for k in 1..=n {
                            pts.push(polar(a.center, r, a0 + sw * (k as f64 / n as f64)));
                        }
                    } else {
                        pts.push(p1);
                    }
                }
                return poly_glyph_modern(&pts, closed).into_iter().collect();
            }
            vec![Glyph::new(
                GlyphData::LwPoly {
                    flag: i32::from(closed),
                    verts,
                },
                1,
            )]
        }
        "SPLINE" | "HELIX" => spline_glyphs_modern(e, xf, tol),
        "ELLIPSE" => {
            let center = Point::new(e.get_f64(10, 0.0), e.get_f64(20, 0.0));
            let ext = normalize3(e.extrusion());
            let major3 = [e.get_f64(11, 1.0), e.get_f64(21, 0.0), e.get_f64(31, 0.0)];
            let ratio = e.get_f64(40, 1.0);
            let min3 = cross3(ext, major3);
            let major = Point::new(major3[0], major3[1]);
            let minor = Point::new(min3[0] * ratio, min3[1] * ratio);
            let t0 = e.get_f64(41, 0.0);
            let t1 = e.get_f64(42, 2.0 * PI);
            ellipse_glyphs_modern(xf.p(center), xf.v(major), xf.v(minor), t0, t1, tol)
        }
        "SOLID" | "TRACE" => {
            let ocs = OcsFrame::from_extrusion(e.extrusion());
            let pt = |cx: i32, cy: i32, cz: i32| {
                let w = ocs.to_wcs3([e.get_f64(cx, 0.0), e.get_f64(cy, 0.0), e.get_f64(cz, 0.0)]);
                xf.p(Point::new(w[0], w[1]))
            };
            let p0 = pt(10, 20, 30);
            let p1 = pt(11, 21, 31);
            let p2 = pt(12, 22, 32);
            let p3 = pt(13, 23, 33);
            // DXF SOLID/TRACE vertex order is bow-tie (p0, p1, p3, p2)
            let mut pts = vec![p0, p1, p3];
            if p2.dist_to(p3) > 1e-9 {
                pts.push(p2);
            }
            poly_glyph_modern(&pts, true).into_iter().collect()
        }
        "POINT" => vec![Glyph::new(
            GlyphData::Point {
                p: xf.p(Point::new(e.get_f64(10, 0.0), e.get_f64(20, 0.0))),
            },
            1,
        )],
        _ => Vec::new(),
    }
}

/// Parse `HATCH` / `MPOLYGON` boundary loops, skipping associative loops whose source handles
/// already exist in `handles` (`dxf_modern.py::hatch_glyphs`).
fn hatch_glyphs_modern(e: &RawEntity, handles: &IndexSet<String>, xf: &Affine2) -> Vec<Vec<Glyph>> {
    let associative = e.get_i32(71, 0) != 0;
    let ocs = OcsFrame::from_extrusion(e.extrusion());
    let elev = e.get_f64(30, 0.0);
    let sign = ocs.planar_sign();
    let neg_b = (if sign < 0 { -1.0 } else { 1.0 }) * (if xf.det() < 0.0 { -1.0 } else { 1.0 });

    let tags = &e.tags;
    let Some(mut i) = tags.iter().position(|(c, _)| *c == 91) else {
        return Vec::new();
    };
    let n_paths = tags[i].1.parse::<usize>().unwrap_or(0);
    i += 1;
    let n_paths = n_paths.min(tags.len().saturating_sub(i));

    let mut out = Vec::new();
    for _ in 0..n_paths {
        if i >= tags.len() {
            break;
        }
        let path_type = if tags[i].0 == 92 {
            let pt = tags[i].1.parse::<i32>().unwrap_or(0);
            i += 1;
            pt
        } else {
            break;
        };
        let mut gl: Vec<Glyph> = Vec::new();
        let mut src_handles: Vec<String> = Vec::new();

        if (path_type & 2) != 0 {
            // Polyline boundary path
            let has_bulge = tags.get(i).is_some_and(|(c, _)| *c == 72)
                && tags[i].1.parse::<i32>().unwrap_or(0) != 0;
            if tags.get(i).is_some_and(|(c, _)| *c == 72) {
                i += 1;
            }
            let closed = tags.get(i).is_some_and(|(c, _)| *c == 73)
                && tags[i].1.parse::<i32>().unwrap_or(1) != 0;
            if tags.get(i).is_some_and(|(c, _)| *c == 73) {
                i += 1;
            }
            let n_verts = if tags.get(i).is_some_and(|(c, _)| *c == 93) {
                let n = tags[i].1.parse::<usize>().unwrap_or(0);
                i += 1;
                n.min(tags.len().saturating_sub(i) / 2)
            } else {
                0
            };
            let mut verts = Vec::with_capacity(n_verts);
            for _ in 0..n_verts {
                if i + 1 >= tags.len() {
                    break;
                }
                let x = if tags[i].0 == 10 {
                    tags[i].1.parse::<f64>().unwrap_or(0.0)
                } else {
                    0.0
                };
                i += 1;
                let y = if i < tags.len() && tags[i].0 == 20 {
                    let yv = tags[i].1.parse::<f64>().unwrap_or(0.0);
                    i += 1;
                    yv
                } else {
                    0.0
                };
                let b = if has_bulge && i < tags.len() && tags[i].0 == 42 {
                    let bv = tags[i].1.parse::<f64>().unwrap_or(0.0);
                    i += 1;
                    bv
                } else {
                    0.0
                };
                let w = ocs.to_wcs3([x, y, elev]);
                verts.push((xf.p(Point::new(w[0], w[1])), b * neg_b));
            }
            if verts.len() >= 2 {
                gl.push(Glyph::new(
                    GlyphData::LwPoly {
                        flag: i32::from(closed),
                        verts,
                    },
                    1,
                ));
            }
        } else {
            // Edge boundary path
            let n_edges = if tags.get(i).is_some_and(|(c, _)| *c == 93) {
                let n = tags[i].1.parse::<usize>().unwrap_or(0);
                i += 1;
                n.min(tags.len().saturating_sub(i))
            } else {
                0
            };
            for _ in 0..n_edges {
                if i >= tags.len() || tags[i].0 != 72 {
                    break;
                }
                let edge_type = tags[i].1.parse::<i32>().unwrap_or(0);
                i += 1;
                let start_i = i;
                while i < tags.len() && !matches!(tags[i].0, 72 | 97 | 92 | 75) {
                    i += 1;
                }
                let etags = &tags[start_i..i];
                let gf = |code: i32, d: f64| {
                    etags
                        .iter()
                        .find(|(c, _)| *c == code)
                        .and_then(|(_, v)| v.parse::<f64>().ok())
                        .unwrap_or(d)
                };
                match edge_type {
                    1 => {
                        let a = ocs.to_wcs3([gf(10, 0.0), gf(20, 0.0), elev]);
                        let b = ocs.to_wcs3([gf(11, 0.0), gf(21, 0.0), elev]);
                        let p0 = xf.p(Point::new(a[0], a[1]));
                        let p1 = xf.p(Point::new(b[0], b[1]));
                        if p0.dist_to(p1) > 1e-9 {
                            gl.push(Glyph::new(GlyphData::Line { start: p0, end: p1 }, 1));
                        }
                    }
                    2 => {
                        let c3 = ocs.to_wcs3([gf(10, 0.0), gf(20, 0.0), elev]);
                        let c = xf.p(Point::new(c3[0], c3[1]));
                        let r = gf(40, 0.0) * xf.uniform_scale().unwrap_or(1.0);
                        let mut a0 = gf(50, 0.0).to_radians();
                        let mut a1 = gf(51, 360.0).to_radians();
                        while a1 <= a0 {
                            a1 += 2.0 * PI;
                        }
                        if sign < 0 {
                            let (na0, na1) = (PI - a1, PI - a0);
                            a0 = na0;
                            a1 = na1;
                        }
                        if let Some(g) = arc_glyph_modern(c, r, a0, a1) {
                            gl.push(g);
                        }
                    }
                    _ => {}
                }
            }
        }

        // Source boundary object handles (group 97 count, group 330 handles)
        if i < tags.len() && tags[i].0 == 97 {
            let n_src = tags[i].1.parse::<usize>().unwrap_or(0);
            i += 1;
            let n_src = n_src.min(tags.len().saturating_sub(i));
            for _ in 0..n_src {
                if i < tags.len() && tags[i].0 == 330 {
                    src_handles.push(tags[i].1.to_ascii_uppercase());
                    i += 1;
                }
            }
        }

        let skip_assoc = associative
            && !src_handles.is_empty()
            && src_handles.iter().all(|h| handles.contains(h));
        if !skip_assoc && !gl.is_empty() {
            out.push(gl);
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn collect_modern(
    entities: &[RawEntity],
    blocks: &IndexMap<String, RawBlock>,
    handles: &IndexSet<String>,
    xf: Affine2,
    inh_layer: Option<&str>,
    inh_color: Option<i32>,
    depth: usize,
    tol: f64,
    limits: &ImportLimits,
    budget: &mut EntityBudget,
    items: &mut Vec<Item>,
    texts: &mut Vec<TextItem>,
) -> Result<(), DxfError> {
    for e in entities {
        budget.add(1)?;
        if e.invisible {
            continue;
        }
        let lay = if e.layer == "0" {
            inh_layer.unwrap_or("0").to_string()
        } else {
            e.layer.clone()
        };
        let col = if e.color == 0 {
            inh_color.unwrap_or(0)
        } else {
            e.color
        };
        let t = e.dxftype.as_str();
        if t == "INSERT" {
            if depth >= limits.max_insert_depth {
                continue;
            }
            let bname = e.get_str(2).unwrap_or("");
            let Some(blk) = blocks.get(bname) else {
                continue;
            };
            let rows = e.get_i32(71, 1).max(1) as usize;
            let cols = e.get_i32(70, 1).max(1) as usize;
            let copies = rows.saturating_mul(cols);
            limits.check_minsert(copies)?;
            let row_sp = e.get_f64(45, 0.0);
            let col_sp = e.get_f64(44, 0.0);

            let sx = e.get_f64(41, 1.0);
            let sy = e.get_f64(42, 1.0);
            let rot = e.get_f64(50, 0.0).to_radians();
            let (sr, cr) = rot.sin_cos();
            let r_mat = [cr, -sr, sr, cr];
            let ocs = OcsFrame::from_extrusion(e.extrusion());
            let o_mat = ocs.lin_2d();
            let lin = mul2(o_mat, mul2(r_mat, [sx, 0.0, 0.0, sy]));
            let ip3 = ocs.to_wcs3([e.get_f64(10, 0.0), e.get_f64(20, 0.0), e.get_f64(30, 0.0)]);
            let bx = blk.base_point[0];
            let by = blk.base_point[1];

            for r in 0..rows {
                for c in 0..cols {
                    let dx = c as f64 * col_sp;
                    let dy = r as f64 * row_sp;
                    let rx = cr * dx - sr * dy;
                    let ry = sr * dx + cr * dy;
                    let off = Point::new(
                        ip3[0] + rx - (lin[0] * bx + lin[1] * by),
                        ip3[1] + ry - (lin[2] * bx + lin[3] * by),
                    );
                    let local_xf = Affine2 { lin, off };
                    let next_xf = xf.compose(&local_xf);
                    // Visible ATTRIBs on INSERT
                    for attrib in &e.children {
                        if !attrib.invisible {
                            let txt = attrib.get_str(1).unwrap_or("").to_string();
                            let h = attrib.get_f64(40, 2.5).max(1e-6);
                            let p = next_xf
                                .p(Point::new(attrib.get_f64(10, 0.0), attrib.get_f64(20, 0.0)));
                            if let Ok(cs) = modern_text_contours_from_font(
                                BUNDLED_NOTO_SC,
                                &txt,
                                h,
                                p,
                                0.0,
                                1.0,
                            ) && !cs.is_empty()
                            {
                                texts.push(TextItem {
                                    text: txt,
                                    insert: p,
                                    height: h,
                                    rotation_deg: 0.0,
                                    ready: Some(cs),
                                });
                            }
                        }
                    }
                    collect_modern(
                        &blk.entities,
                        blocks,
                        handles,
                        next_xf,
                        Some(&lay),
                        Some(col),
                        depth + 1,
                        tol,
                        limits,
                        budget,
                        items,
                        texts,
                    )?;
                }
            }
            continue;
        }
        // DIMENSION / LEADER / MLEADER -> anonymous *D<n> block lookup
        if matches!(t, "DIMENSION" | "LEADER" | "MLEADER") {
            if let Some(bname) = e.get_str(2)
                && let Some(blk) = blocks.get(bname)
                && depth < limits.max_insert_depth
            {
                collect_modern(
                    &blk.entities,
                    blocks,
                    handles,
                    xf,
                    Some(&lay),
                    Some(col),
                    depth + 1,
                    tol,
                    limits,
                    budget,
                    items,
                    texts,
                )?;
            }
            continue;
        }
        if matches!(
            t,
            "3DFACE"
                | "MESH"
                | "3DSOLID"
                | "BODY"
                | "REGION"
                | "SURFACE"
                | "IMAGE"
                | "WIPEOUT"
                | "VIEWPORT"
                | "XLINE"
                | "RAY"
                | "ATTDEF"
                | "TOLERANCE"
                | "UNDERLAY"
                | "PDFUNDERLAY"
                | "DWFUNDERLAY"
                | "DGNUNDERLAY"
                | "OLE2FRAME"
                | "ACAD_TABLE"
        ) {
            continue;
        }
        if t == "POINT" && lay.eq_ignore_ascii_case("defpoints") {
            continue;
        }
        let key = (lay.clone(), col);
        if t == "TEXT" || t == "MTEXT" || t == "ATTRIB" {
            let raw_txt = if t == "MTEXT" {
                let mut joined = String::new();
                for (c, v) in &e.tags {
                    if *c == 3 || *c == 1 {
                        joined.push_str(v);
                    }
                }
                joined
            } else {
                e.get_str(1).unwrap_or("").to_string()
            };
            let plain = if t == "MTEXT" {
                mtext_to_plain(&raw_txt)
            } else {
                raw_txt.clone()
            };
            let base_h = e.get_f64(40, 2.5);
            let h = if base_h > 0.0 { base_h } else { 2.5 };
            let wf = e.get_f64(41, 1.0);
            let rot = e.get_f64(50, 0.0);
            let p_raw = if t == "TEXT" || t == "ATTRIB" {
                let ocs = OcsFrame::from_extrusion(e.extrusion());
                let w = ocs.to_wcs3([e.get_f64(10, 0.0), e.get_f64(20, 0.0), e.get_f64(30, 0.0)]);
                Point::new(w[0], w[1])
            } else {
                Point::new(e.get_f64(10, 0.0), e.get_f64(20, 0.0))
            };
            let p = xf.p(p_raw);
            let eff_h = h * xf.uniform_scale().unwrap_or(1.0);
            let mut cs = Vec::new();
            if t == "MTEXT" {
                let runs = parse_mtext_runs(&raw_txt);
                let step = eff_h * (5.0 / 3.0) * e.get_f64(44, 1.0).max(0.1);
                for run in runs {
                    let rh = eff_h * run.height_factor;
                    let rp = Point::new(p.x, p.y - eff_h - run.line_index as f64 * step);
                    if let Ok(rcs) = modern_text_contours_from_font(
                        BUNDLED_NOTO_SC,
                        &run.text,
                        rh,
                        rp,
                        rot,
                        run.width_factor,
                    ) {
                        cs.extend(rcs);
                    }
                }
            } else if let Ok(tcs) =
                modern_text_contours_from_font(BUNDLED_NOTO_SC, &plain, eff_h, p, rot, wf)
            {
                cs = tcs;
            }
            texts.push(TextItem {
                text: plain,
                insert: p,
                height: eff_h,
                rotation_deg: rot,
                ready: Some(cs),
            });
            continue;
        }
        if t == "HATCH" || t == "MPOLYGON" {
            for gl in hatch_glyphs_modern(e, handles, &xf) {
                items.push(Item {
                    glyphs: gl,
                    key: key.clone(),
                });
            }
            continue;
        }
        let gl = entity_glyphs_modern(e, &xf, tol);
        if !gl.is_empty() {
            items.push(Item { glyphs: gl, key });
        }
    }
    Ok(())
}

// --------------------------------------------------------------------------- Chaining & Placement

#[derive(Debug, Clone)]
struct Chain {
    glyphs: Vec<Glyph>,
    start: Point,
    end: Point,
    closed: bool,
    key: (String, i32),
}

#[inline]
fn near(p: Point, q: Point, tol: f64) -> bool {
    (p.x - q.x).abs() < tol && (p.y - q.y).abs() < tol
}

fn is_closed_glyph(g: &Glyph) -> bool {
    match &g.data {
        GlyphData::Circle { .. } => true,
        GlyphData::LwPoly { flag, .. } => *flag != 0,
        _ => false,
    }
}

fn update_closed(ch: &mut Chain, tol: f64) {
    if ch.glyphs.len() == 1 {
        let g = &ch.glyphs[0];
        let is_pt_ln_arc = matches!(
            g.data,
            GlyphData::Point { .. } | GlyphData::Line { .. } | GlyphData::Arc { .. }
        );
        ch.closed = is_closed_glyph(g) || (!is_pt_ln_arc && near(ch.start, ch.end, tol));
    } else {
        ch.closed = near(ch.start, ch.end, tol);
    }
}

fn try_append(ch: &mut Chain, g: &Glyph, tol: f64) -> bool {
    if ch.closed {
        return false;
    }
    let (s, e) = glyph_endpoints(g);
    let is_pt = matches!(g.data, GlyphData::Point { .. });
    if ch.glyphs.is_empty() {
        ch.glyphs.push(Glyph::new(g.data.clone(), 1));
        ch.start = s;
        ch.end = e;
    } else if is_pt || matches!(ch.glyphs[0].data, GlyphData::Point { .. }) || is_closed_glyph(g) {
        return false;
    } else if near(s, ch.end, tol) {
        ch.glyphs.push(Glyph::new(g.data.clone(), 1));
        ch.end = e;
    } else if near(e, ch.end, tol) {
        ch.glyphs.push(Glyph::new(g.data.clone(), -1));
        ch.end = s;
    } else if near(s, ch.start, tol) {
        ch.glyphs.insert(0, Glyph::new(g.data.clone(), -1));
        ch.start = e;
    } else if near(e, ch.start, tol) {
        ch.glyphs.insert(0, Glyph::new(g.data.clone(), 1));
        ch.start = s;
    } else {
        return false;
    }
    update_closed(ch, tol);
    true
}

fn merge_chains(a: &mut Chain, b: &Chain, tol: f64) -> bool {
    if a.closed || b.closed || a.glyphs.is_empty() || b.glyphs.is_empty() {
        return false;
    }
    if matches!(a.glyphs[0].data, GlyphData::Point { .. })
        || matches!(b.glyphs[0].data, GlyphData::Point { .. })
    {
        return false;
    }
    let rev = || -> Vec<Glyph> {
        b.glyphs
            .iter()
            .rev()
            .map(|g| Glyph::new(g.data.clone(), -g.dir))
            .collect()
    };
    if near(a.end, b.start, tol) {
        a.glyphs.extend(b.glyphs.iter().cloned());
        a.end = b.end;
    } else if near(a.end, b.end, tol) {
        a.glyphs.extend(rev());
        a.end = b.start;
    } else if near(a.start, b.end, tol) {
        let mut next = b.glyphs.clone();
        next.extend(std::mem::take(&mut a.glyphs));
        a.glyphs = next;
        a.start = b.start;
    } else if near(a.start, b.start, tol) {
        let mut next = rev();
        next.extend(std::mem::take(&mut a.glyphs));
        a.glyphs = next;
        a.start = b.end;
    } else {
        return false;
    }
    update_closed(a, tol);
    true
}

fn chain_items(items: &[Item], tol: f64) -> Vec<Chain> {
    let mut chains: Vec<Chain> = Vec::new();
    for it in items {
        for g in &it.glyphs {
            let appended = chains
                .last_mut()
                .is_some_and(|ch| ch.key == it.key && try_append(ch, g, tol));
            if !appended {
                let mut ch = Chain {
                    glyphs: Vec::new(),
                    start: Point::origin(),
                    end: Point::origin(),
                    closed: false,
                    key: it.key.clone(),
                };
                try_append(&mut ch, g, tol);
                update_closed(&mut ch, tol);
                chains.push(ch);
            }
        }
    }
    let mut k = chains.len();
    while k > 1 {
        k -= 1;
        if !chains[k].closed {
            let b = chains[k].clone();
            let mut merged = false;
            for j in (0..k).rev() {
                if chains[j].key == b.key && merge_chains(&mut chains[j], &b, tol) {
                    merged = true;
                    break;
                }
            }
            if merged {
                chains.remove(k);
            }
        }
    }
    chains
}

fn contour_of_chain(ch: &Chain) -> Contour {
    let mut segs: Vec<Segment> = Vec::new();
    for g in &ch.glyphs {
        segs.extend(glyph_segments(g));
    }
    let is_single_point =
        ch.glyphs.len() == 1 && matches!(ch.glyphs[0].data, GlyphData::Point { .. });
    if !is_single_point {
        segs.retain(|s| s.length() > 1e-12 || s.is_arc());
    }
    let mut snapped: Vec<Segment> = Vec::with_capacity(segs.len());
    for mut s in segs {
        if let Some(prev) = snapped.last()
            && prev.end() != s.start()
        {
            let p = prev.end();
            s = match s {
                Segment::Line(l) => Segment::Line(Line::new(p, l.end)),
                Segment::Arc(a) => Segment::Arc(Arc::new(p, a.end, a.center, a.ccw)),
            };
        }
        snapped.push(s);
    }
    if ch.closed && snapped.len() > 1 {
        let start = snapped[0].start();
        if let Some(last) = snapped.last_mut()
            && last.end() != start
        {
            *last = match *last {
                Segment::Line(l) => Segment::Line(Line::new(l.start, start)),
                Segment::Arc(a) => Segment::Arc(Arc::new(a.start, start, a.center, a.ccw)),
            };
        }
    }
    let mut c = Contour::new(snapped, ch.closed);
    c.set_source_glyphs(ch.glyphs.clone());
    c
}

fn place_document(doc: &mut Document, corner: (f64, f64)) {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    for p in &doc.parts {
        for c in &p.contours {
            if c.segments.is_empty() {
                continue;
            }
            let bb = segments_bbox(&c.segments);
            if bb.min.x < min_x {
                min_x = bb.min.x;
            }
            if bb.min.y < min_y {
                min_y = bb.min.y;
            }
        }
    }
    if !min_x.is_finite() || !min_y.is_finite() {
        return;
    }
    let dx = corner.0 - min_x;
    let dy = corner.1 - min_y;
    if dx.abs() < 1e-12 && dy.abs() < 1e-12 {
        return;
    }
    for p in &mut doc.parts {
        for c in &mut p.contours {
            for s in &mut c.segments {
                *s = match *s {
                    Segment::Line(l) => Segment::Line(Line::new(
                        l.start.translate(dx, dy),
                        l.end.translate(dx, dy),
                    )),
                    Segment::Arc(a) => Segment::Arc(Arc::new(
                        a.start.translate(dx, dy),
                        a.end.translate(dx, dy),
                        a.center.translate(dx, dy),
                        a.ccw,
                    )),
                };
            }
            if let Some(src) = c.glyphs.take() {
                let moved = src.into_iter().map(|g| g.translate(dx, dy)).collect();
                c.set_source_glyphs(moved);
            }
        }
    }
}

// --------------------------------------------------------------------------- Entrypoints

/// Import DXF bytes into a [`Document`] under `opts.mode`.
pub fn import_dxf_bytes(bytes: &[u8], opts: &DxfImportOptions) -> Result<Document, DxfError> {
    opts.limits.check_bytes(bytes.len())?;

    let is_binary = bytes.starts_with(b"AutoCAD Binary DXF");
    let (raw, bin_insunits) = if is_binary {
        parse_binary_dxf(bytes)?
    } else {
        let (decoded, _enc) = decode_dxf_codepage(bytes);
        (parse_raw_dxf_text(&decoded), 0)
    };

    let scale = if is_binary {
        if let Some(u) = opts.units.as_deref() {
            let low = u.trim().to_ascii_lowercase();
            if low != "auto" && !low.is_empty() {
                match low.as_str() {
                    "mm" => 1.0,
                    "in" | "inch" | "inches" => 25.4,
                    "cm" => 10.0,
                    "m" => 1000.0,
                    "ft" | "feet" => 304.8,
                    _ => 1.0,
                }
            } else if bin_insunits != 0 {
                insunits_scale(bin_insunits)
            } else {
                1.0
            }
        } else if bin_insunits != 0 {
            insunits_scale(bin_insunits)
        } else {
            1.0
        }
    } else {
        resolve_unit_scale(bytes, opts)
    };
    let mut budget = EntityBudget::new(opts.limits.max_entities);
    let mut items = Vec::new();
    let mut texts = Vec::new();

    match opts.mode {
        DxfMode::Faithful => {
            let levels = if (scale - 1.0).abs() < 1e-12 {
                Vec::new()
            } else {
                vec![Level {
                    lin: [scale, 0.0, 0.0, scale],
                    off: Point::origin(),
                    ang: [1.0, 0.0, 0.0, 1.0],
                    rscale: Some(scale),
                }]
            };
            collect_faithful(
                &raw.entities,
                &raw.blocks,
                &levels,
                0,
                &opts.limits,
                &mut budget,
                &mut items,
                &mut texts,
            )?;
        }
        DxfMode::Modern => {
            let root_xf = if (scale - 1.0).abs() < 1e-12 {
                Affine2::IDENT
            } else {
                Affine2 {
                    lin: [scale, 0.0, 0.0, scale],
                    off: Point::origin(),
                }
            };
            let tol = if scale > 1e-12 {
                MODERN_FLATTEN_TOL / scale
            } else {
                MODERN_FLATTEN_TOL
            };
            collect_modern(
                &raw.entities,
                &raw.blocks,
                &raw.handles,
                root_xf,
                None,
                None,
                0,
                tol,
                &opts.limits,
                &mut budget,
                &mut items,
                &mut texts,
            )?;
            // Suppress unused method warning if compiler flags it
            let _ = root_xf.is_identity();
        }
    }

    let join_tol = if opts.join_tol > 0.0 && opts.join_tol.is_finite() {
        opts.join_tol
    } else {
        CHAIN_TOL
    };
    let chains = chain_items(&items, join_tol);

    let mut doc = Document::default();
    let mut seg_total = 0usize;
    for (idx, ch) in chains.iter().enumerate() {
        let c = contour_of_chain(ch);
        if c.segments.is_empty() {
            continue;
        }
        seg_total = seg_total.saturating_add(c.segments.len());
        opts.limits.check_segments(seg_total)?;
        let craft = Craft {
            layer: 0,
            ..Craft::default()
        };
        doc.parts
            .push(Part::new(format!("{}#{idx}", ch.key.0), vec![c], craft));
    }

    // Text outlines on layer 10
    for t in texts {
        let cs = match t.ready {
            Some(ready) => ready,
            None => faithful_text_contours_from_font(
                BUNDLED_NOTO_SC,
                &t.text,
                t.height,
                t.insert,
                t.rotation_deg,
            )
            .unwrap_or_default(),
        };
        if !cs.is_empty() {
            for c in &cs {
                seg_total = seg_total.saturating_add(c.segments.len());
            }
            opts.limits.check_segments(seg_total)?;
            let craft = Craft {
                layer: TEXT_LAYER,
                ..Craft::default()
            };
            doc.parts.push(Part::new("text", cs, craft));
        }
    }

    if !doc.parts.is_empty() {
        place_document(&mut doc, PLACEMENT);
    }

    Ok(doc)
}

/// Import a DXF file from disk under `opts.mode`.
pub fn import_dxf(path: &Path, opts: &DxfImportOptions) -> Result<Document, DxfError> {
    let bytes = std::fs::read(path).map_err(|e| DxfError::Io(e.to_string()))?;
    opts.limits.check_bytes(bytes.len())?;
    import_dxf_bytes(&bytes, opts)
}
