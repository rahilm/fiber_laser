//! `DxfParseDllvc100.dll` (`newDxfFileParse`) vs `rslaser_io::dxf_import::import_dxf` (`DxfMode::Faithful`).

use crate::{
    ParityContext, ParityResult, Status, hausdorff, hex_decode, sample_arc, sample_line,
    sample_segments, winpath,
};
use anyhow::{Result, bail};
use rslaser_io::dxf_import::{DxfImportOptions, DxfMode, import_dxf};
use rslaser_model::Segment;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;

const GEOM_TOL: f64 = 0.05;

#[inline]
fn read_f64(raw: &[u8], off: usize) -> f64 {
    if off + 8 > raw.len() {
        return 0.0;
    }
    f64::from_le_bytes(raw[off..off + 8].try_into().unwrap())
}

#[inline]
fn read_i32(raw: &[u8], off: usize) -> i32 {
    if off + 4 > raw.len() {
        return 0;
    }
    i32::from_le_bytes(raw[off..off + 4].try_into().unwrap())
}

fn vec_f64(val: Option<&Value>, k: usize) -> Vec<Vec<f64>> {
    let Some(hx) = val.and_then(Value::as_str) else {
        return Vec::new();
    };
    let Ok(bytes) = hex_decode(hx) else {
        return Vec::new();
    };
    let n = bytes.len() / (8 * k);
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let mut row = Vec::with_capacity(k);
        for j in 0..k {
            row.push(read_f64(&bytes, (i * k + j) * 8));
        }
        out.push(row);
    }
    out
}

fn bulge_pts(p: [f64; 2], q: [f64; 2], b: f64, step: f64) -> Vec<[f64; 2]> {
    if b.abs() < 1e-12 {
        return sample_line(p, q, step);
    }
    let th = 4.0 * b.atan();
    let c = (q[0] - p[0]).hypot(q[1] - p[1]);
    if c == 0.0 {
        return vec![p];
    }
    let ux = (q[0] - p[0]) / c;
    let uy = (q[1] - p[1]) / c;
    let k = (1.0 - b * b) / (2.0 * b) * c / 2.0;
    let cx = (p[0] + q[0]) / 2.0 - uy * k;
    let cy = (p[1] + q[1]) / 2.0 + ux * k;
    let r = (cx - p[0]).hypot(cy - p[1]);
    let a0 = (p[1] - cy).atan2(p[0] - cx);
    sample_arc(cx, cy, r, a0, th, step)
}

fn nurbs_sample(ctrl: &[Vec<f64>], knots: &[f64], weights: &[f64], p: usize) -> Vec<[f64; 2]> {
    let m = ctrl.len();
    if m <= p || knots.len() != m + p + 1 {
        return Vec::new();
    }
    let poly_len: f64 = ctrl
        .windows(2)
        .map(|w| (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]))
        .sum();
    let n = ((poly_len / 0.02) as usize).clamp(2000, 200_000);
    let w: Vec<f64> = if weights.len() == m {
        weights.to_vec()
    } else {
        vec![1.0; m]
    };
    let lo = knots[p];
    let hi = knots[m];
    let mut out = Vec::with_capacity(n + 1);
    let mut d = vec![[0.0_f64; 3]; p + 1];
    for k in 0..=n {
        let u = lo + (hi - lo) * (k as f64) / (n as f64);
        let mut s = p;
        while s < m - 1 && knots[s + 1] <= u {
            s += 1;
        }
        for j in 0..=p {
            let idx = s - p + j;
            d[j] = [ctrl[idx][0] * w[idx], ctrl[idx][1] * w[idx], w[idx]];
        }
        for r in 1..=p {
            for j in (r..=p).rev() {
                let i = j + s - p;
                let den = knots[i + p - r + 1] - knots[i];
                let a = if den != 0.0 {
                    (u - knots[i]) / den
                } else {
                    0.0
                };
                d[j] = [
                    (1.0 - a) * d[j - 1][0] + a * d[j][0],
                    (1.0 - a) * d[j - 1][1] + a * d[j][1],
                    (1.0 - a) * d[j - 1][2] + a * d[j][2],
                ];
            }
        }
        let ww = d[p][2];
        if ww != 0.0 {
            out.push([d[p][0] / ww, d[p][1] / ww]);
        }
    }
    out
}

/// Evaluate raw `DxfParseDllvc100.dll` entities into sampled points, type counts, and total length.
pub fn dll_points(ents: &[Value]) -> (Vec<[f64; 2]>, BTreeMap<i32, usize>, f64) {
    let mut pts = Vec::new();
    let mut counts: BTreeMap<i32, usize> = BTreeMap::new();
    let mut length = 0.0_f64;

    for e in ents {
        let t = e.get("type").and_then(Value::as_i64).unwrap_or(-1) as i32;
        *counts.entry(t).or_insert(0) += 1;
        let raw = e
            .get("raw")
            .and_then(Value::as_str)
            .and_then(|s| hex_decode(s).ok())
            .unwrap_or_default();
        let vec_map = e.get("vec").and_then(Value::as_object);
        match t {
            4 => {
                let a = [read_f64(&raw, 0x10), read_f64(&raw, 0x18)];
                let b = [read_f64(&raw, 0x28), read_f64(&raw, 0x30)];
                pts.extend(sample_line(a, b, 0.05));
                length += (b[0] - a[0]).hypot(b[1] - a[1]);
            }
            5 => {
                let (cx, cy, r) = (
                    read_f64(&raw, 0x10),
                    read_f64(&raw, 0x18),
                    read_f64(&raw, 0x28),
                );
                pts.extend(sample_arc(cx, cy, r, 0.0, 2.0 * std::f64::consts::PI, 0.05));
                length += 2.0 * std::f64::consts::PI * r;
            }
            6 => {
                let (cx, cy, r) = (
                    read_f64(&raw, 0x10),
                    read_f64(&raw, 0x18),
                    read_f64(&raw, 0x28),
                );
                let (a0, a1) = (read_f64(&raw, 0x30), read_f64(&raw, 0x38));
                pts.extend(sample_arc(cx, cy, r, a0, a1 - a0, 0.05));
                length += (a1 - a0).abs() * r;
            }
            7 => {
                let (cx, cy) = (read_f64(&raw, 0x10), read_f64(&raw, 0x18));
                let (mx, my) = (read_f64(&raw, 0x28), read_f64(&raw, 0x30));
                let (ratio, t0, mut t1) = (
                    read_f64(&raw, 0x40),
                    read_f64(&raw, 0x48),
                    read_f64(&raw, 0x50),
                );
                if t1 <= t0 {
                    t1 += 2.0 * std::f64::consts::PI;
                }
                let nx = -my * ratio;
                let ny = mx * ratio;
                let n = 4000usize;
                let mut q = Vec::with_capacity(n + 1);
                for k in 0..=n {
                    let ang = t0 + (t1 - t0) * (k as f64) / (n as f64);
                    q.push([
                        cx + mx * ang.cos() + nx * ang.sin(),
                        cy + my * ang.cos() + ny * ang.sin(),
                    ]);
                }
                for w in q.windows(2) {
                    length += (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]);
                }
                pts.extend(q);
            }
            8 => {
                let knots: Vec<f64> = vec_map
                    .and_then(|m| m.get("16"))
                    .map(|v| vec_f64(Some(v), 1).into_iter().map(|r| r[0]).collect())
                    .unwrap_or_default();
                let ctrl = vec_map
                    .and_then(|m| m.get("32"))
                    .map(|v| vec_f64(Some(v), 3))
                    .unwrap_or_default();
                let weights: Vec<f64> = vec_map
                    .and_then(|m| m.get("120"))
                    .map(|v| vec_f64(Some(v), 1).into_iter().map(|r| r[0]).collect())
                    .unwrap_or_default();
                let deg = read_i32(&raw, 0x70);
                if deg >= 0 && !ctrl.is_empty() && knots.len() == ctrl.len() + deg as usize + 1 {
                    let q = nurbs_sample(&ctrl, &knots, &weights, deg as usize);
                    for w in q.windows(2) {
                        length += (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]);
                    }
                    pts.extend(q);
                }
            }
            9 => {
                let verts = vec_map
                    .and_then(|m| m.get("16"))
                    .map(|v| vec_f64(Some(v), 4))
                    .unwrap_or_default();
                let closed = (read_i32(&raw, 0x20) & 1) != 0;
                let mut seq = verts.clone();
                if closed && !verts.is_empty() {
                    seq.push(verts[0].clone());
                }
                for w in seq.windows(2) {
                    let q = bulge_pts([w[0][1], w[0][2]], [w[1][1], w[1][2]], w[0][0], 0.05);
                    for pw in q.windows(2) {
                        length += (pw[1][0] - pw[0][0]).hypot(pw[1][1] - pw[0][1]);
                    }
                    pts.extend(q);
                }
            }
            _ => {}
        }
    }
    (pts, counts, length)
}

fn entity_type_name(k: i32) -> String {
    match k {
        1 => "point".into(),
        4 => "line".into(),
        5 => "circle".into(),
        6 => "arc".into(),
        7 => "ellipse".into(),
        8 => "spline".into(),
        9 => "lwpoly".into(),
        10 => "text".into(),
        11 => "mtext".into(),
        other => other.to_string(),
    }
}

pub fn run(ctx: &mut ParityContext) -> Result<Vec<ParityResult>> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(&ctx.samples_dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("dxf"))
        .collect();
    files.sort();
    if files.is_empty() {
        bail!("no .dxf samples found in {}", ctx.samples_dir.display());
    }

    let dll = winpath(&ctx.orig_dir.join("DxfParseDllvc100.dll"));
    let stdin = files
        .iter()
        .map(|f| winpath(f))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    let res = ctx.run_harness("dxf_harness.exe", &[dll], &stdin)?;
    if res.len() != files.len() {
        bail!(
            "dxf_harness returned {} lines for {} samples",
            res.len(),
            files.len()
        );
    }

    let opts = DxfImportOptions {
        mode: DxfMode::Faithful,
        units: Some("mm".to_string()),
        ..DxfImportOptions::default()
    };

    let mut out = Vec::new();
    for (file, d) in files.iter().zip(res.iter()) {
        let name = file
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("unknown.dxf")
            .to_string();
        let ents = d
            .get("entities")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let (dpts, counts, dlen) = dll_points(ents);
        let has_text = counts.contains_key(&10) || counts.contains_key(&11);

        let doc = match import_dxf(file, &opts) {
            Ok(doc) => doc,
            Err(e) => {
                out.push(ParityResult::error(
                    "DxfParse.newDxfFileParse",
                    name,
                    format!("import_dxf failed: {e}"),
                ));
                continue;
            }
        };

        // Exclude layer-10 generated TEXT outlines and zero-length POINT markers
        // (DxfParse returns raw TEXT/POINT entities separately from geometric curves).
        let segs: Vec<Segment> = doc
            .parts
            .iter()
            .filter(|p| !(has_text && p.craft.layer == 10))
            .flat_map(|p| p.contours.iter())
            .filter(|c| c.length() > 1e-9)
            .flat_map(|c| c.segments.iter().copied())
            .collect();
        let rpts = sample_segments(&segs, 0.05);
        let rlen: f64 = segs.iter().map(Segment::length).sum();

        // `rslaser_io::import_dxf` always places the drawing at `(20, 0)` (no `placement=None` flag yet);
        // measure both raw and lower-left-aligned Hausdorff distances.
        let (h_raw_1, h_raw_2) = hausdorff(&dpts, &rpts);
        let (h_aligned, shift) = if !dpts.is_empty() && !rpts.is_empty() {
            let dmin_x = dpts.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min);
            let dmin_y = dpts.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
            let rmin_x = rpts.iter().map(|p| p[0]).fold(f64::INFINITY, f64::min);
            let rmin_y = rpts.iter().map(|p| p[1]).fold(f64::INFINITY, f64::min);
            let ox = rmin_x - dmin_x;
            let oy = rmin_y - dmin_y;
            let shifted: Vec<[f64; 2]> = dpts.iter().map(|p| [p[0] + ox, p[1] + oy]).collect();
            let (ha, hb) = hausdorff(&shifted, &rpts);
            (ha.max(hb), [ox, oy])
        } else {
            (h_raw_1.max(h_raw_2), [0.0, 0.0])
        };

        let len_ok = (dlen - rlen).abs() <= 0.05_f64.max(1e-4 * dlen);
        let ok = h_aligned <= GEOM_TOL && len_ok;
        let mut named_counts = serde_json::Map::new();
        for (&k, &v) in &counts {
            named_counts.insert(entity_type_name(k), json!(v));
        }

        let note = if ok && (shift[0].abs() > 1e-6 || shift[1].abs() > 1e-6) {
            format!(
                "aligned after placement shift ({:.3}, {:.3}) mm (rslaser_io::import_dxf always places at (20,0))",
                shift[0], shift[1]
            )
        } else {
            String::new()
        };

        out.push(
            ParityResult::new(
                "DxfParse.newDxfFileParse",
                name,
                if ok { Status::Match } else { Status::Differ },
                format!("aligned Hausdorff<={GEOM_TOL} mm, |dL|<=max(0.05, 1e-4*L)"),
                json!({
                    "dll_entities": named_counts,
                    "dll_err": d.get("err"),
                    "rust_contours": doc.parts.iter().map(|p| p.contours.len()).sum::<usize>(),
                    "dll_len": dlen,
                    "rust_len": rlen,
                    "hausdorff_aligned": h_aligned,
                    "hausdorff_raw": h_raw_1.max(h_raw_2),
                    "shift": shift,
                }),
            )
            .with_note(note)
            .with_responsible(if ok { "" } else { "rslaser-io::dxf_import" }),
        );
    }

    Ok(out)
}
