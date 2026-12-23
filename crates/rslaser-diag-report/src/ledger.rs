//! Append-only JSONL production & alarm ledger (`production.jsonl`, `alarms.jsonl`),
//! `RunSource::Real` KPI filtering, legacy 10-field `report.exe` record compatibility,
//! daily/per-job aggregation, and UTF-8-BOM CSV export.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind, Write};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;
use thiserror::Error;

pub const PRODUCTION_FILE: &str = "production.jsonl";
pub const ALARM_FILE: &str = "alarms.jsonl";
pub const SOURCES: [&str; 4] = ["real", "simulator", "dry_run", "practice"];
pub const PRODUCTION_SOURCES: [&str; 1] = ["real"];

const JOB_COLUMNS: [&str; 24] = [
    "start",
    "end",
    "name",
    "ok",
    "reason",
    "duration_s",
    "est_s",
    "cut_m",
    "move_m",
    "pierces",
    "width_mm",
    "height_mm",
    "material",
    "thickness_mm",
    "utilisation",
    "queue_id",
    "sheet_no",
    "remnant_id",
    "alarms",
    "cost_total",
    "currency",
    "path",
    "orders",
    "source",
];

#[derive(Debug, Error)]
pub enum LedgerError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("csv error: {0}")]
    Csv(String),
    #[error("invalid legacy record: {0}")]
    LegacyFormat(String),
}

/// Source classification attached to every production ledger record.
/// Only [`RunSource::Real`] counts in production KPIs by default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunSource {
    #[default]
    Real,
    Simulator,
    DryRun,
    Practice,
}

impl RunSource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Real => "real",
            Self::Simulator => "simulator",
            Self::DryRun => "dry_run",
            Self::Practice => "practice",
        }
    }

    pub const fn is_production(self) -> bool {
        matches!(self, Self::Real)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrderRef {
    pub customer: String,
    pub order: String,
    pub line_id: String,
    pub part: String,
    pub qty: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CostRates {
    pub currency: String,
    pub machine_per_hour: f64,
    pub gas_per_hour: f64,
    pub power_per_hour: f64,
    pub per_meter_cut: f64,
    pub per_pierce: f64,
    pub material_per_m2: f64,
}

impl Default for CostRates {
    fn default() -> Self {
        Self {
            currency: "EUR".to_string(),
            machine_per_hour: 60.0,
            gas_per_hour: 12.0,
            power_per_hour: 6.0,
            per_meter_cut: 0.0,
            per_pierce: 0.02,
            material_per_m2: 0.0,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct JobCostBreakdown {
    pub currency: String,
    pub machine: f64,
    pub gas: f64,
    pub power: f64,
    pub cut: f64,
    pub pierces: f64,
    pub material: f64,
    pub total: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProductionRecord {
    pub start: f64,
    pub end: f64,
    pub name: String,
    pub path: String,
    pub mode: String,
    pub ok: bool,
    pub reason: String,
    pub duration_s: f64,
    pub est_s: f64,
    pub cut_m: f64,
    pub move_m: f64,
    pub pierces: u32,
    pub width_mm: f64,
    pub height_mm: f64,
    pub material: String,
    pub thickness_mm: f64,
    pub utilisation: f64,
    pub queue_id: String,
    pub sheet_no: u32,
    pub remnant_id: String,
    pub alarms: u32,
    pub cost: Option<JobCostBreakdown>,
    pub orders: Vec<OrderRef>,
    #[serde(default)]
    pub source: RunSource,
}

impl Default for ProductionRecord {
    fn default() -> Self {
        Self {
            start: 0.0,
            end: 0.0,
            name: String::new(),
            path: String::new(),
            mode: "process".to_string(),
            ok: true,
            reason: "done".to_string(),
            duration_s: 0.0,
            est_s: 0.0,
            cut_m: 0.0,
            move_m: 0.0,
            pierces: 0,
            width_mm: 0.0,
            height_mm: 0.0,
            material: String::new(),
            thickness_mm: 0.0,
            utilisation: 0.0,
            queue_id: String::new(),
            sheet_no: 0,
            remnant_id: String::new(),
            alarms: 0,
            cost: None,
            orders: Vec::new(),
            source: RunSource::Real,
        }
    }
}

impl ProductionRecord {
    pub fn is_production(&self) -> bool {
        self.source.is_production()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AlarmRecord {
    pub raised_at: f64,
    pub cleared_at: Option<f64>,
    pub code: u32,
    pub kind: String,
    pub text: String,
    pub axis: Option<usize>,
    pub job_name: String,
}

/// Legacy 10-field `report.exe` pipe/tab-delimited processing record.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyReportRecord {
    pub fields: [String; 10],
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DaySummary {
    pub day: String,
    pub jobs: usize,
    pub ok_jobs: usize,
    pub stopped_jobs: usize,
    pub duration_s: f64,
    pub est_s: f64,
    pub cut_m: f64,
    pub pierces: u64,
    pub alarms: u64,
    pub total_cost: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct JobSummary {
    pub name: String,
    pub runs: usize,
    pub ok_runs: usize,
    pub total_duration_s: f64,
    pub total_cut_m: f64,
    pub total_pierces: u64,
    pub total_cost: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LedgerSummary {
    pub total_jobs: usize,
    pub ok_jobs: usize,
    pub failed_jobs: usize,
    pub total_duration_s: f64,
    pub total_est_s: f64,
    pub total_cut_m: f64,
    pub total_move_m: f64,
    pub total_pierces: u64,
    pub total_alarms: u64,
    pub avg_utilisation: f64,
    pub total_cost: f64,
    pub currency: String,
}

/// Neumaier compensated sum matching Python 3.12 `sum()`.
fn py312_fsum(values: &[f64]) -> f64 {
    let mut s = 0.0_f64;
    let mut c = 0.0_f64;
    for &x in values {
        let t = s + x;
        if s.abs() >= x.abs() {
            c += (s - t) + x;
        } else {
            c += (x - t) + s;
        }
        s = t;
    }
    s + c
}

fn round_dp(x: f64, dp: i32) -> f64 {
    let scale = 10_f64.powi(dp);
    (x * scale).round_ties_even() / scale
}

/// Convert Unix seconds (UTC) to `(year, month, day, hour, minute, second)` using
/// Howard Hinnant's exact `civil_from_days` algorithm.
fn unix_to_ymdhms(ts: f64) -> (i64, u32, u32, u32, u32, u32) {
    let secs = if ts.is_finite() && ts > 0.0 {
        ts.floor() as i64
    } else {
        0
    };
    let days = secs.div_euclid(86_400);
    let sod = secs.rem_euclid(86_400) as u32;
    let hour = sod / 3600;
    let minute = (sod % 3600) / 60;
    let second = sod % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = if m <= 2 { y + 1 } else { y };
    (year, m, d, hour, minute, second)
}

pub(crate) fn format_day_utc(ts: f64) -> String {
    let (y, m, d, _, _, _) = unix_to_ymdhms(ts);
    format!("{y:04}-{m:02}-{d:02}")
}

pub(crate) fn format_timestamp_utc(ts: f64) -> String {
    if !ts.is_finite() || ts <= 0.0 {
        return String::new();
    }
    let (y, m, d, hh, mm, ss) = unix_to_ymdhms(ts);
    format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}")
}

fn append_jsonl<T: Serialize>(path: &Path, record: &T) -> Result<(), LedgerError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut line = serde_json::to_vec(record)?;
    line.push(b'\n');
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(&line)?;
    file.flush()?;
    file.sync_data()?;
    Ok(())
}

fn read_jsonl<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Vec<T>, LedgerError> {
    let file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(LedgerError::Io(e)),
    };
    let reader = BufReader::new(file);
    let mut out = Vec::new();
    for line_res in reader.lines() {
        let line = line_res?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Skip a torn/corrupted trailing line written during a crash.
        if let Ok(rec) = serde_json::from_str::<T>(trimmed) {
            out.push(rec);
        }
    }
    Ok(out)
}

pub(crate) fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let mut tmp = NamedTempFile::new_in(parent)?;
    tmp.write_all(bytes)?;
    tmp.flush()?;
    tmp.as_file().sync_data()?;
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(())
}

/// Append-only JSONL ledger directory owning `production.jsonl` and `alarms.jsonl`.
#[derive(Debug, Clone)]
pub struct Ledger {
    dir: PathBuf,
}

impl Ledger {
    pub fn open(dir: impl Into<PathBuf>) -> Result<Self, LedgerError> {
        let dir = dir.into();
        std::fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn production_path(&self) -> PathBuf {
        self.dir.join(PRODUCTION_FILE)
    }

    pub fn alarms_path(&self) -> PathBuf {
        self.dir.join(ALARM_FILE)
    }

    pub fn append_job(&self, record: &ProductionRecord) -> Result<(), LedgerError> {
        append_jsonl(&self.production_path(), record)
    }

    pub fn append_alarm(&self, record: &AlarmRecord) -> Result<(), LedgerError> {
        append_jsonl(&self.alarms_path(), record)
    }

    /// Read job records filtered by `sources`. Passing `None` returns all sources;
    /// callers computing production KPIs should pass `Some(&[RunSource::Real])`.
    pub fn jobs(
        &self,
        sources: Option<&[RunSource]>,
    ) -> Result<Vec<ProductionRecord>, LedgerError> {
        let all: Vec<ProductionRecord> = read_jsonl(&self.production_path())?;
        Ok(match sources {
            None => all,
            Some(allowed) => all
                .into_iter()
                .filter(|r| allowed.contains(&r.source))
                .collect(),
        })
    }

    /// Convenience helper returning strictly [`RunSource::Real`] jobs.
    pub fn production_jobs(&self) -> Result<Vec<ProductionRecord>, LedgerError> {
        self.jobs(Some(&[RunSource::Real]))
    }

    pub fn alarms(&self) -> Result<Vec<AlarmRecord>, LedgerError> {
        read_jsonl(&self.alarms_path())
    }
}

pub fn job_cost(record: &ProductionRecord, rates: &CostRates) -> JobCostBreakdown {
    let h = record.duration_s / 3600.0;
    let area_m2 = (record.width_mm * record.height_mm) / 1_000_000.0;
    let machine = round_dp(rates.machine_per_hour * h, 4);
    let gas = round_dp(rates.gas_per_hour * h, 4);
    let power = round_dp(rates.power_per_hour * h, 4);
    let cut = round_dp(rates.per_meter_cut * record.cut_m, 4);
    let pierces = round_dp(rates.per_pierce * (record.pierces as f64), 4);
    let material = round_dp(rates.material_per_m2 * area_m2, 4);
    let total = round_dp(
        py312_fsum(&[machine, gas, power, cut, pierces, material]),
        4,
    );
    JobCostBreakdown {
        currency: rates.currency.clone(),
        machine,
        gas,
        power,
        cut,
        pierces,
        material,
        total,
    }
}

pub fn by_day(records: &[ProductionRecord]) -> BTreeMap<String, DaySummary> {
    let mut grouped: BTreeMap<String, Vec<&ProductionRecord>> = BTreeMap::new();
    for rec in records {
        grouped
            .entry(format_day_utc(rec.start))
            .or_default()
            .push(rec);
    }
    let mut out = BTreeMap::new();
    for (day, recs) in grouped {
        let mut ok_jobs = 0usize;
        let mut pierces = 0u64;
        let mut alarms = 0u64;
        let mut durs = Vec::with_capacity(recs.len());
        let mut ests = Vec::new();
        let mut cuts = Vec::with_capacity(recs.len());
        let mut costs = Vec::with_capacity(recs.len());

        for r in &recs {
            if r.ok {
                ok_jobs += 1;
                if r.est_s > 0.0 {
                    ests.push(r.est_s);
                }
            }
            pierces += r.pierces as u64;
            alarms += r.alarms as u64;
            durs.push(r.duration_s);
            cuts.push(r.cut_m);
            costs.push(r.cost.as_ref().map_or(0.0, |c| c.total));
        }

        let jobs = recs.len();
        out.insert(
            day.clone(),
            DaySummary {
                day,
                jobs,
                ok_jobs,
                stopped_jobs: jobs - ok_jobs,
                duration_s: py312_fsum(&durs),
                est_s: py312_fsum(&ests),
                cut_m: py312_fsum(&cuts),
                pierces,
                alarms,
                total_cost: py312_fsum(&costs),
            },
        );
    }
    out
}

pub fn by_job(records: &[ProductionRecord]) -> BTreeMap<String, JobSummary> {
    let mut grouped: BTreeMap<String, Vec<&ProductionRecord>> = BTreeMap::new();
    for rec in records {
        let name = if rec.name.is_empty() {
            "-".to_string()
        } else {
            rec.name.clone()
        };
        grouped.entry(name).or_default().push(rec);
    }
    let mut out = BTreeMap::new();
    for (name, recs) in grouped {
        let mut ok_runs = 0usize;
        let mut total_pierces = 0u64;
        let mut durs = Vec::with_capacity(recs.len());
        let mut cuts = Vec::with_capacity(recs.len());
        let mut costs = Vec::with_capacity(recs.len());
        for r in &recs {
            if r.ok {
                ok_runs += 1;
            }
            total_pierces += r.pierces as u64;
            durs.push(r.duration_s);
            cuts.push(r.cut_m);
            costs.push(r.cost.as_ref().map_or(0.0, |c| c.total));
        }
        out.insert(
            name.clone(),
            JobSummary {
                name,
                runs: recs.len(),
                ok_runs,
                total_duration_s: py312_fsum(&durs),
                total_cut_m: py312_fsum(&cuts),
                total_pierces,
                total_cost: py312_fsum(&costs),
            },
        );
    }
    out
}

pub fn summary(records: &[ProductionRecord]) -> LedgerSummary {
    let mut ok_jobs = 0usize;
    let mut total_pierces = 0u64;
    let mut total_alarms = 0u64;
    let mut durs = Vec::with_capacity(records.len());
    let mut ests = Vec::new();
    let mut cuts = Vec::with_capacity(records.len());
    let mut moves = Vec::with_capacity(records.len());
    let mut utils = Vec::new();
    let mut costs = Vec::with_capacity(records.len());
    let mut currency = String::new();

    for r in records {
        if r.ok {
            ok_jobs += 1;
            if r.est_s > 0.0 {
                ests.push(r.est_s);
            }
            if r.utilisation > 0.0 {
                utils.push(r.utilisation);
            }
        }
        total_pierces += r.pierces as u64;
        total_alarms += r.alarms as u64;
        durs.push(r.duration_s);
        cuts.push(r.cut_m);
        moves.push(r.move_m);
        if let Some(c) = &r.cost {
            costs.push(c.total);
            if currency.is_empty() && !c.currency.is_empty() {
                currency = c.currency.clone();
            }
        }
    }

    let avg_utilisation = if utils.is_empty() {
        0.0
    } else {
        py312_fsum(&utils) / (utils.len() as f64)
    };

    LedgerSummary {
        total_jobs: records.len(),
        ok_jobs,
        failed_jobs: records.len() - ok_jobs,
        total_duration_s: py312_fsum(&durs),
        total_est_s: py312_fsum(&ests),
        total_cut_m: py312_fsum(&cuts),
        total_move_m: py312_fsum(&moves),
        total_pierces,
        total_alarms,
        avg_utilisation,
        total_cost: py312_fsum(&costs),
        currency,
    }
}

fn format_orders(orders: &[OrderRef]) -> String {
    let mut parts = Vec::with_capacity(orders.len());
    for o in orders {
        let mut who = String::new();
        if !o.customer.is_empty() {
            who.push_str(&o.customer);
        }
        if !o.order.is_empty() {
            if !who.is_empty() {
                who.push(' ');
            }
            who.push_str(&o.order);
        }
        let body = format!("{} {}", o.qty, o.part).trim().to_string();
        if who.is_empty() {
            parts.push(body);
        } else if body.is_empty() {
            parts.push(who);
        } else {
            parts.push(format!("{who}: {body}"));
        }
    }
    parts.join("; ")
}

/// Export job records as UTF-8 CSV prefixed with the UTF-8 BOM (`\u{FEFF}`).
pub fn export_csv_bom(records: &[ProductionRecord]) -> Result<Vec<u8>, LedgerError> {
    let mut buf = Vec::new();
    buf.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
    {
        let mut wtr = csv::WriterBuilder::new()
            .terminator(csv::Terminator::CRLF)
            .from_writer(&mut buf);
        wtr.write_record(JOB_COLUMNS)
            .map_err(|e| LedgerError::Csv(e.to_string()))?;
        for r in records {
            let cost_total = r.cost.as_ref().map_or(0.0, |c| c.total);
            let currency = r.cost.as_ref().map_or("", |c| c.currency.as_str());
            let row = [
                format_timestamp_utc(r.start),
                format_timestamp_utc(r.end),
                r.name.clone(),
                if r.ok { "1" } else { "0" }.to_string(),
                r.reason.clone(),
                format!("{:.1}", round_dp(r.duration_s, 1)),
                format!("{:.1}", round_dp(r.est_s, 1)),
                format!("{:.3}", round_dp(r.cut_m, 3)),
                format!("{:.3}", round_dp(r.move_m, 3)),
                r.pierces.to_string(),
                format!("{:.1}", round_dp(r.width_mm, 1)),
                format!("{:.1}", round_dp(r.height_mm, 1)),
                r.material.clone(),
                format!("{}", r.thickness_mm),
                format!("{:.4}", round_dp(r.utilisation, 4)),
                r.queue_id.clone(),
                r.sheet_no.to_string(),
                r.remnant_id.clone(),
                r.alarms.to_string(),
                format!("{:.2}", round_dp(cost_total, 2)),
                currency.to_string(),
                r.path.clone(),
                format_orders(&r.orders),
                r.source.as_str().to_string(),
            ];
            wtr.write_record(row)
                .map_err(|e| LedgerError::Csv(e.to_string()))?;
        }
        wtr.flush().map_err(|e| LedgerError::Csv(e.to_string()))?;
    }
    Ok(buf)
}

pub fn write_csv_bom(path: &Path, records: &[ProductionRecord]) -> Result<(), LedgerError> {
    let bytes = export_csv_bom(records)?;
    atomic_write_bytes(path, &bytes)?;
    Ok(())
}

fn strip_log_report_prefix(s: &str) -> &str {
    let bytes = s.as_bytes();
    // Matches `YYYY-MM-DD HH:MM:SS  <record>` (double-space separator from LogReport.txt).
    if bytes.len() >= 21
        && bytes[0..4].iter().all(|b| b.is_ascii_digit())
        && bytes[4] == b'-'
        && bytes[5..7].iter().all(|b| b.is_ascii_digit())
        && bytes[7] == b'-'
        && bytes[8..10].iter().all(|b| b.is_ascii_digit())
        && bytes[10] == b' '
        && bytes[11..13].iter().all(|b| b.is_ascii_digit())
        && bytes[13] == b':'
        && bytes[14..16].iter().all(|b| b.is_ascii_digit())
        && bytes[16] == b':'
        && bytes[17..19].iter().all(|b| b.is_ascii_digit())
        && bytes[19] == b' '
        && bytes[20] == b' '
    {
        &s[21..]
    } else {
        s
    }
}

pub fn parse_legacy_line(line: &str) -> Result<LegacyReportRecord, LedgerError> {
    let trimmed = line.trim_matches(['\r', '\n']).trim();
    if trimmed.is_empty() {
        return Err(LedgerError::LegacyFormat("empty line".into()));
    }
    let body = strip_log_report_prefix(trimmed);
    let delim = [',', '|', '\t']
        .into_iter()
        .find(|&d| body.split(d).count() == 10)
        .ok_or_else(|| {
            LedgerError::LegacyFormat(format!(
                "expected exactly 10 fields delimited by ',', '|', or tab in '{body}'"
            ))
        })?;
    let mut iter = body.split(delim).map(|f| f.trim().to_string());
    let fields: [String; 10] = std::array::from_fn(|_| iter.next().unwrap_or_default());
    Ok(LegacyReportRecord { fields })
}

pub fn format_legacy_line(record: &LegacyReportRecord) -> String {
    record.fields.join(",")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn utc_civil_dates_match_epoch_and_leap_day() {
        assert_eq!(format_day_utc(0.0), "1970-01-01");
        assert_eq!(format_timestamp_utc(1_700_000_000.0), "2023-11-14 22:13:20");
        assert_eq!(format_timestamp_utc(1_709_164_800.0), "2024-02-29 00:00:00");
    }

    #[test]
    fn ledger_skips_torn_jsonl_trailing_line() {
        let dir = tempdir().unwrap();
        let ledger = Ledger::open(dir.path()).unwrap();
        ledger
            .append_job(&ProductionRecord {
                name: "valid".into(),
                ..Default::default()
            })
            .unwrap();
        let mut f = OpenOptions::new()
            .append(true)
            .open(ledger.production_path())
            .unwrap();
        f.write_all(b"{\"name\":\"torn").unwrap();
        let jobs = ledger.jobs(None).unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].name, "valid");
    }

    #[test]
    fn legacy_parser_accepts_pipe_tab_and_log_prefix() {
        let rec = parse_legacy_line("2026-01-02 08:00:00  a|b|c|d|e|f|g|h|i|j").unwrap();
        assert_eq!(rec.fields[0], "a");
        assert_eq!(rec.fields[9], "j");
        let rec_tab = parse_legacy_line("1\t2\t3\t4\t5\t6\t7\t8\t9\t10").unwrap();
        assert_eq!(rec_tab.fields[9], "10");
        assert!(parse_legacy_line("only,nine,fields,1,2,3,4,5,6").is_err());
    }
}
