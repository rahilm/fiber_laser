//! `RemnantStore` (legacy lightweight API) and `RemnantLibrary` (full Python-parity
//! persistent stock library at `<data_dir>/production/remnants.json` with `R-0001` IDs,
//! exterior + interior defect-hole `rings`, 3-state `Available -> Reserved -> Used` lifecycle,
//! thickness-tolerance matching, `NestSheetSpec` conversion, and staircase remnant capture).

use crate::thickness;
use rslaser_model::Contour;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use tempfile::NamedTempFile;
use thiserror::Error;
use uuid::Uuid;

pub const FORMAT: &str = "rslaser-remnants/1";

#[derive(Debug, Error)]
pub enum RemnantError {
    #[error("remnant not found: {0}")]
    NotFound(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

// =============================================================================
// Legacy `RemnantStore` (preserved for backwards compatibility)
// =============================================================================

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RemnantRecord {
    pub id: String,
    pub material: String,
    pub thickness_mm: f64,
    pub width_mm: f64,
    pub height_mm: f64,
    pub outline: Option<Contour>,
    pub source_job: String,
    pub consumed: bool,
}

#[derive(Debug, Clone, Default)]
pub struct RemnantStore {
    records: Vec<RemnantRecord>,
}

impl RemnantStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn records(&self) -> &[RemnantRecord] {
        &self.records
    }

    pub fn add(&mut self, mut record: RemnantRecord) -> String {
        if record.id.trim().is_empty() {
            record.id = Uuid::new_v4().to_string();
        }
        let id = record.id.clone();
        self.records.push(record);
        id
    }

    pub fn find_matching(&self, material: &str, thickness_mm: f64) -> Vec<&RemnantRecord> {
        let target = material.trim();
        self.records
            .iter()
            .filter(|r| {
                !r.consumed
                    && r.material.trim().eq_ignore_ascii_case(target)
                    && thickness::same_thickness(r.thickness_mm, thickness_mm, None)
            })
            .collect()
    }

    pub fn mark_consumed(&mut self, id: &str) -> Result<(), RemnantError> {
        let rec = self
            .records
            .iter_mut()
            .find(|r| r.id == id)
            .ok_or_else(|| RemnantError::NotFound(id.to_string()))?;
        rec.consumed = true;
        Ok(())
    }
}

// =============================================================================
// Full Python-Parity `RemnantLibrary`
// =============================================================================

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemnantStatus {
    #[default]
    Available,
    Reserved,
    Used,
}

/// Pure-Rust nest-sheet transfer specification mirroring `rslaser_nest::NestSheet`
/// without creating a crate cycle or modifying `Cargo.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NestSheetSpec {
    pub id: usize,
    pub name: String,
    pub width: f64,
    pub height: f64,
    pub quantity: usize,
    pub boundary: Option<Vec<[f64; 2]>>,
    pub holes: Vec<Vec<[f64; 2]>>,
    pub remnant_id: Option<String>,
    pub material: String,
    pub thickness_mm: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Remnant {
    pub id: String,
    #[serde(default)]
    pub material: String,
    #[serde(default)]
    pub thickness_mm: f64,
    #[serde(default)]
    pub status: RemnantStatus,
    #[serde(default)]
    pub location: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub used_by: String,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub created: f64,
    #[serde(default)]
    pub used_at: f64,
    /// Exterior polygon ring followed by zero or more interior defect-hole rings (mm,
    /// lower-left of exterior bbox shifted to `(0, 0)`).
    #[serde(default)]
    pub rings: Vec<Vec<[f64; 2]>>,
}

fn ring_area_abs(ring: &[[f64; 2]]) -> f64 {
    if ring.len() < 3 {
        return 0.0;
    }
    let mut sum = 0.0_f64;
    let n = ring.len();
    for i in 0..n {
        let a = ring[i];
        let b = ring[(i + 1) % n];
        sum += a[0] * b[1] - b[0] * a[1];
    }
    (sum * 0.5).abs()
}

fn ring_size(ring: &[[f64; 2]]) -> (f64, f64) {
    if ring.is_empty() {
        return (0.0, 0.0);
    }
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for p in ring {
        min_x = min_x.min(p[0]);
        min_y = min_y.min(p[1]);
        max_x = max_x.max(p[0]);
        max_y = max_y.max(p[1]);
    }
    ((max_x - min_x).max(0.0), (max_y - min_y).max(0.0))
}

impl Remnant {
    pub fn size_mm(&self) -> (f64, f64) {
        self.rings
            .first()
            .map(|r| ring_size(r))
            .unwrap_or((0.0, 0.0))
    }

    pub fn area_mm2(&self) -> f64 {
        let Some(outer) = self.rings.first() else {
            return 0.0;
        };
        let mut area = ring_area_abs(outer);
        for hole in &self.rings[1..] {
            area -= ring_area_abs(hole);
        }
        area.max(0.0)
    }

    pub fn to_nest_sheet(&self, numeric_id: usize) -> NestSheetSpec {
        let (width, height) = self.size_mm();
        let boundary = self.rings.first().cloned().filter(|r| r.len() >= 3);
        let holes = if self.rings.len() > 1 {
            self.rings[1..]
                .iter()
                .filter(|h| h.len() >= 3)
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        NestSheetSpec {
            id: numeric_id,
            name: self.id.clone(),
            width,
            height,
            quantity: 1,
            boundary,
            holes,
            remnant_id: Some(self.id.clone()),
            material: self.material.clone(),
            thickness_mm: self.thickness_mm,
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct RemnantsFile {
    format: String,
    next: u64,
    remnants: Vec<Remnant>,
}

fn now_s() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<(), RemnantError> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|e| RemnantError::Io(e.error))?;
    Ok(())
}

/// Compute left-gravity staircase free-strip polygon rings from a rectangular sheet and
/// placed piece bounding boxes `(min_x, min_y, max_x, max_y)`.
pub fn capture_staircase_rings(
    sheet_w: f64,
    sheet_h: f64,
    placed_bboxes: &[(f64, f64, f64, f64)],
    spacing: f64,
    min_width: f64,
    min_area: f64,
) -> Vec<Vec<Vec<[f64; 2]>>> {
    if sheet_w <= 0.0 || sheet_h <= 0.0 {
        return Vec::new();
    }
    let sp = spacing.max(0.0);
    if placed_bboxes.is_empty() {
        if sheet_w >= min_width && sheet_h >= min_width && sheet_w * sheet_h >= min_area {
            return vec![vec![vec![
                [0.0, 0.0],
                [sheet_w, 0.0],
                [sheet_w, sheet_h],
                [0.0, sheet_h],
            ]]];
        }
        return Vec::new();
    }

    let mut ys = vec![0.0_f64, sheet_h];
    for &(_x0, y0, _x1, y1) in placed_bboxes {
        let lo = (y0 - sp).clamp(0.0, sheet_h);
        let hi = (y1 + sp).clamp(0.0, sheet_h);
        ys.push(lo);
        ys.push(hi);
    }
    ys.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    ys.dedup_by(|a, b| (*a - *b).abs() <= 1e-6);

    // For each Y slab, left-gravity shadow sweeps every piece left to x = 0.
    let mut slabs: Vec<(f64, f64, f64)> = Vec::new(); // (y0, y1, free_x0)
    for w in ys.windows(2) {
        let y0 = w[0];
        let y1 = w[1];
        if y1 - y0 <= 1e-6 {
            continue;
        }
        let mid_y = (y0 + y1) * 0.5;
        let mut x_used = 0.0_f64;
        for &(_px0, py0, px1, py1) in placed_bboxes {
            let lo = (py0 - sp).max(0.0);
            let hi = (py1 + sp).min(sheet_h);
            if mid_y >= lo && mid_y <= hi {
                x_used = x_used.max((px1 + sp).clamp(0.0, sheet_w));
            }
        }
        if sheet_w - x_used >= min_width.max(1e-6) {
            // Merge with previous slab if x_used matches and slabs touch.
            if let Some(prev) = slabs.last_mut()
                && (prev.1 - y0).abs() <= 1e-6
                && (prev.2 - x_used).abs() <= 1e-6
            {
                prev.1 = y1;
                continue;
            }
            slabs.push((y0, y1, x_used));
        }
    }

    // Group contiguous touching slab runs into single staircase polygons.
    let mut runs: Vec<Vec<(f64, f64, f64)>> = Vec::new();
    for slab in slabs {
        if let Some(run) = runs.last_mut()
            && let Some(prev) = run.last()
            && (prev.1 - slab.0).abs() <= 1e-6
        {
            run.push(slab);
        } else {
            runs.push(vec![slab]);
        }
    }

    let mut out = Vec::new();
    for run in runs {
        let y_bot = run[0].0;
        let y_top = run[run.len() - 1].1;
        let min_x = run.iter().map(|s| s.2).reduce(f64::min).unwrap_or(0.0);
        let round4 = |v: f64| (v * 10_000.0).round_ties_even() / 10_000.0;

        let mut ring: Vec<[f64; 2]> = Vec::new();
        ring.push([round4(run[0].2 - min_x), round4(y_bot - y_bot)]);
        ring.push([round4(sheet_w - min_x), round4(y_bot - y_bot)]);
        ring.push([round4(sheet_w - min_x), round4(y_top - y_bot)]);
        // Walk back down the left staircase edge from top slab to bottom slab.
        for i in (0..run.len()).rev() {
            let (_sy0, sy1, sx0) = run[i];
            let pt_top = [round4(sx0 - min_x), round4(sy1 - y_bot)];
            if ring
                .last()
                .is_none_or(|p| p[0] != pt_top[0] || p[1] != pt_top[1])
            {
                ring.push(pt_top);
            }
            if i > 0 {
                let pt_step = [round4(sx0 - min_x), round4(run[i].0 - y_bot)];
                if ring
                    .last()
                    .is_none_or(|p| p[0] != pt_step[0] || p[1] != pt_step[1])
                {
                    ring.push(pt_step);
                }
            }
        }
        // Drop duplicate closing point if present.
        if ring.len() > 1 && ring.first() == ring.last() {
            ring.pop();
        }
        let area = ring_area_abs(&ring);
        if ring.len() >= 4 && area >= min_area {
            out.push(vec![ring]);
        }
    }
    out
}

#[derive(Debug, Clone)]
pub struct RemnantLibrary {
    path: Option<PathBuf>,
    next_number: u64,
    remnants: Vec<Remnant>,
    load_error: Option<String>,
}

impl Default for RemnantLibrary {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl RemnantLibrary {
    pub fn in_memory() -> Self {
        Self {
            path: None,
            next_number: 1,
            remnants: Vec::new(),
            load_error: None,
        }
    }

    /// Open `<data_dir>/production/remnants.json` (or direct `.json` file), quarantining
    /// corrupt files to `.bad`.
    pub fn open(data_dir: &Path) -> Result<Self, RemnantError> {
        let path = if data_dir.extension().is_some_and(|e| e == "json") && !data_dir.is_dir() {
            data_dir.to_path_buf()
        } else {
            data_dir.join("production").join("remnants.json")
        };
        let mut lib = Self {
            path: Some(path.clone()),
            next_number: 1,
            remnants: Vec::new(),
            load_error: None,
        };
        if path.exists() && !path.is_dir() {
            let bytes = std::fs::read(&path)?;
            if !bytes.is_empty() && !std::str::from_utf8(&bytes).is_ok_and(|s| s.trim().is_empty())
            {
                match serde_json::from_slice::<RemnantsFile>(&bytes) {
                    Ok(file) => {
                        lib.remnants = file.remnants;
                        lib.next_number = file.next.max(1);
                    }
                    Err(err) => {
                        lib.load_error = Some(err.to_string());
                        let mut bad = path.as_os_str().to_os_string();
                        bad.push(".bad");
                        let mut dest = PathBuf::from(bad);
                        if dest.exists() {
                            let ts = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap_or_default()
                                .as_millis();
                            let mut alt = path.as_os_str().to_os_string();
                            alt.push(format!(".bad.{ts}"));
                            dest = PathBuf::from(alt);
                        }
                        let _ = std::fs::rename(&path, dest);
                    }
                }
            }
            for r in &lib.remnants {
                if let Some(num) = r.id.strip_prefix("R-").and_then(|s| s.parse::<u64>().ok()) {
                    lib.next_number = lib.next_number.max(num.saturating_add(1));
                }
            }
        }
        Ok(lib)
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn load_error(&self) -> Option<&str> {
        self.load_error.as_deref()
    }

    pub fn remnants(&self) -> &[Remnant] {
        &self.remnants
    }

    pub fn get(&self, id: &str) -> Option<&Remnant> {
        self.remnants.iter().find(|r| r.id == id)
    }

    pub fn save(&self) -> Result<(), RemnantError> {
        let Some(ref path) = self.path else {
            return Ok(());
        };
        let file = RemnantsFile {
            format: FORMAT.to_string(),
            next: self.next_number,
            remnants: self.remnants.clone(),
        };
        let bytes = serde_json::to_vec_pretty(&file)?;
        atomic_write_bytes(path, &bytes)
    }

    pub fn add_rings(
        &mut self,
        rings: Vec<Vec<[f64; 2]>>,
        material: impl Into<String>,
        thickness_mm: f64,
        location: impl Into<String>,
        source: impl Into<String>,
    ) -> Remnant {
        let id = format!("R-{:04}", self.next_number);
        self.next_number = self.next_number.saturating_add(1);
        let rec = Remnant {
            id,
            material: material.into(),
            thickness_mm,
            status: RemnantStatus::Available,
            location: location.into(),
            source: source.into(),
            used_by: String::new(),
            note: String::new(),
            created: now_s(),
            used_at: 0.0,
            rings,
        };
        self.remnants.push(rec.clone());
        let _ = self.save();
        rec
    }

    pub fn available(
        &self,
        material: &str,
        thickness_mm: f64,
        tol_pct: Option<f64>,
    ) -> Vec<&Remnant> {
        let mat = material.trim();
        let mut out: Vec<&Remnant> = self
            .remnants
            .iter()
            .filter(|r| {
                if r.status != RemnantStatus::Available {
                    return false;
                }
                if !mat.is_empty()
                    && !r.material.is_empty()
                    && !r.material.trim().eq_ignore_ascii_case(mat)
                {
                    return false;
                }
                if thickness_mm > 0.0
                    && r.thickness_mm > 0.0
                    && !thickness::same_thickness(r.thickness_mm, thickness_mm, tol_pct)
                {
                    return false;
                }
                true
            })
            .collect();
        out.sort_by(|a, b| {
            b.area_mm2()
                .partial_cmp(&a.area_mm2())
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        out
    }

    pub fn reserve(&mut self, id: &str, by: impl Into<String>) -> Result<Remnant, RemnantError> {
        let rec = self
            .remnants
            .iter_mut()
            .find(|r| r.id == id)
            .ok_or_else(|| RemnantError::NotFound(id.to_string()))?;
        rec.status = RemnantStatus::Reserved;
        let who = by.into();
        if !who.is_empty() {
            rec.used_by = who;
        }
        let out = rec.clone();
        let _ = self.save();
        Ok(out)
    }

    pub fn release(&mut self, id: &str) -> Result<Remnant, RemnantError> {
        let rec = self
            .remnants
            .iter_mut()
            .find(|r| r.id == id)
            .ok_or_else(|| RemnantError::NotFound(id.to_string()))?;
        rec.status = RemnantStatus::Available;
        rec.used_by.clear();
        rec.used_at = 0.0;
        let out = rec.clone();
        let _ = self.save();
        Ok(out)
    }

    pub fn mark_used(&mut self, id: &str, by: impl Into<String>) -> Result<Remnant, RemnantError> {
        let rec = self
            .remnants
            .iter_mut()
            .find(|r| r.id == id)
            .ok_or_else(|| RemnantError::NotFound(id.to_string()))?;
        rec.status = RemnantStatus::Used;
        rec.used_at = now_s();
        let who = by.into();
        if !who.is_empty() {
            rec.used_by = who;
        }
        let out = rec.clone();
        let _ = self.save();
        Ok(out)
    }

    pub fn capture_from_nested_sheet(
        &mut self,
        sheet_w: f64,
        sheet_h: f64,
        placed_bboxes: &[(f64, f64, f64, f64)],
        material: impl Into<String>,
        thickness_mm: f64,
        spacing: f64,
        min_width: f64,
        min_area: f64,
        source: impl Into<String>,
    ) -> Vec<Remnant> {
        let mat = material.into();
        let src = source.into();
        let captured = capture_staircase_rings(
            sheet_w,
            sheet_h,
            placed_bboxes,
            spacing,
            min_width,
            min_area,
        );
        let mut created = Vec::with_capacity(captured.len());
        for rings in captured {
            created.push(self.add_rings(rings, mat.clone(), thickness_mm, "", src.clone()));
        }
        created
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn remnant_library_lifecycle_holes_and_staircase_capture() {
        let dir = tempdir().unwrap();
        let mut lib = RemnantLibrary::open(dir.path()).unwrap();
        let created = lib.capture_from_nested_sheet(
            500.0,
            300.0,
            &[(0.0, 0.0, 150.0, 150.0)],
            "SS304",
            3.0,
            3.0,
            50.0,
            40_000.0,
            "job_1",
        );
        assert_eq!(created.len(), 1);
        assert_eq!(created[0].id, "R-0001");
        assert!(created[0].rings[0].len() >= 6); // staircase L-polygon

        // Add remnant with defect hole and convert to NestSheetSpec.
        let r2 = lib.add_rings(
            vec![
                vec![[0.0, 0.0], [400.0, 0.0], [400.0, 300.0], [0.0, 300.0]],
                vec![[150.0, 80.0], [250.0, 80.0], [250.0, 220.0], [150.0, 220.0]],
            ],
            "SS304",
            3.04, // within 3% tolerance of 3.0mm
            "Rack A1",
            "prior",
        );
        assert_eq!(r2.id, "R-0002");
        let spec = r2.to_nest_sheet(99);
        assert!(spec.boundary.is_some());
        assert_eq!(spec.holes.len(), 1);
        assert_eq!(lib.available("SS304", 3.0, None).len(), 2);

        lib.reserve("R-0002", "queue:q1").unwrap();
        assert_eq!(lib.available("SS304", 3.0, None).len(), 1);
        lib.release("R-0002").unwrap();
        assert_eq!(lib.available("SS304", 3.0, None).len(), 2);
        lib.mark_used("R-0002", "queue:q1").unwrap();
        assert_eq!(lib.get("R-0002").unwrap().status, RemnantStatus::Used);
        assert!(dir.path().join("production/remnants.json").is_file());
    }
}
