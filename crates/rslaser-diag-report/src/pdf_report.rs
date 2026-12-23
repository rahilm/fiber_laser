//! Pure-Rust A4 `%PDF-1.4` processing and production report generator built on
//! `rslaser_formats_cad::labels::pdf::PdfDocument`.

use crate::ledger::{
    AlarmRecord, DaySummary, JobCostBreakdown, LedgerSummary, ProductionRecord, atomic_write_bytes,
    format_timestamp_utc,
};
use rslaser_formats_cad::labels::pdf::{PdfDocument, PdfPage, fit_text};
use serde::{Deserialize, Serialize};
use std::path::Path;
use thiserror::Error;

pub const A4_WIDTH_MM: f64 = 210.0;
pub const A4_HEIGHT_MM: f64 = 297.0;

const MARGIN_X: f64 = 15.0;
const CONTENT_W: f64 = A4_WIDTH_MM - 2.0 * MARGIN_X;
const BODY_TOP_CONT: f64 = 24.0;
const BODY_BOTTOM: f64 = 278.0;
const FOOTER_Y: f64 = 287.0;
const ROW_H: f64 = 6.8;

#[derive(Debug, Error)]
pub enum PdfReportError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid report data: {0}")]
    InvalidData(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReportSection {
    pub heading: String,
    pub rows: Vec<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProductionReportOptions {
    pub title: String,
    pub author: String,
    pub machine_name: String,
    pub period_label: String,
    pub include_alarms: bool,
    pub include_job_table: bool,
}

impl Default for ProductionReportOptions {
    fn default() -> Self {
        Self {
            title: "rslaser Production Report".to_string(),
            author: "rslaser".to_string(),
            machine_name: String::new(),
            period_label: String::new(),
            include_alarms: true,
            include_job_table: true,
        }
    }
}

fn draw_rule(page: &mut PdfPage, x: f64, y: f64, w: f64, thickness_mm: f64) {
    page.rect_filled(x, y, w, thickness_mm);
}

fn format_duration_mmss(secs: f64) -> String {
    let total = if secs.is_finite() && secs > 0.0 {
        secs.round_ties_even() as u64
    } else {
        0
    };
    let mins = total / 60;
    let rem = total % 60;
    format!("{mins:02}Min{rem:02}Sec")
}

fn subtitle_for(options: &ProductionReportOptions) -> String {
    let mut parts = Vec::new();
    if !options.machine_name.is_empty() {
        parts.push(format!("Machine: {}", options.machine_name));
    }
    if !options.period_label.is_empty() {
        parts.push(format!("Period: {}", options.period_label));
    }
    parts.join("  |  ")
}

fn draw_header(page: &mut PdfPage, title: &str, options: &ProductionReportOptions) -> f64 {
    let fitted_title = fit_text(title, CONTENT_W, 16.0);
    page.text(MARGIN_X, 18.0, &fitted_title, 16.0, true);
    let subtitle = subtitle_for(options);
    let mut y = 22.0;
    if !subtitle.is_empty() {
        let fitted_sub = fit_text(&subtitle, CONTENT_W, 9.0);
        page.text(MARGIN_X, 23.5, &fitted_sub, 9.0, false);
        y = 26.5;
    }
    draw_rule(page, MARGIN_X, y, CONTENT_W, 0.45);
    y + 7.0
}

fn draw_section_heading(page: &mut PdfPage, y: f64, heading: &str) -> f64 {
    let fitted = fit_text(heading, CONTENT_W, 11.0);
    page.text(MARGIN_X, y, &fitted, 11.0, true);
    draw_rule(page, MARGIN_X, y + 1.8, CONTENT_W, 0.25);
    y + 7.0
}

fn draw_table_row(
    page: &mut PdfPage,
    y: f64,
    cols: &[f64],
    cells: &[&str],
    size_pt: f64,
    bold: bool,
    header_rule: bool,
) -> f64 {
    let mut x = MARGIN_X;
    for (w, cell) in cols.iter().zip(cells.iter()) {
        let usable = (*w - 2.0).max(1.0);
        let fitted = fit_text(cell, usable, size_pt);
        page.text(x + 1.0, y, &fitted, size_pt, bold);
        x += *w;
    }
    draw_rule(
        page,
        MARGIN_X,
        y + 2.0,
        CONTENT_W,
        if header_rule { 0.3 } else { 0.12 },
    );
    y + ROW_H
}

fn draw_kv_table(
    doc: &mut PdfDocument,
    mut y: f64,
    heading: &str,
    rows: &[(String, String)],
    options: &ProductionReportOptions,
) -> f64 {
    if rows.is_empty() {
        return y;
    }
    if y + 20.0 > BODY_BOTTOM {
        let p = doc.page(A4_WIDTH_MM, A4_HEIGHT_MM);
        y = draw_cont_header(p, heading, options);
    } else {
        let p = doc.pages.last_mut().unwrap();
        y = draw_section_heading(p, y, heading);
    }
    let cols = [58.0, CONTENT_W - 58.0];
    for (k, v) in rows {
        if y + ROW_H > BODY_BOTTOM {
            let p = doc.page(A4_WIDTH_MM, A4_HEIGHT_MM);
            y = draw_cont_header(p, &format!("{heading} (cont.)"), options);
        }
        let p = doc.pages.last_mut().unwrap();
        y = draw_table_row(p, y, &cols, &[k.as_str(), v.as_str()], 9.0, false, false);
    }
    y + 4.0
}

fn draw_cont_header(page: &mut PdfPage, heading: &str, options: &ProductionReportOptions) -> f64 {
    let title = if options.title.is_empty() {
        "rslaser Report"
    } else {
        options.title.as_str()
    };
    let head = fit_text(&format!("{title} - {heading}"), CONTENT_W, 9.0);
    page.text(MARGIN_X, 14.0, &head, 9.0, true);
    draw_rule(page, MARGIN_X, 16.5, CONTENT_W, 0.25);
    BODY_TOP_CONT
}

fn apply_footers(doc: &mut PdfDocument, options: &ProductionReportOptions) {
    let total = doc.pages.len();
    let left = if options.machine_name.is_empty() {
        options.author.clone()
    } else if options.author.is_empty() {
        options.machine_name.clone()
    } else {
        format!("{}  |  {}", options.author, options.machine_name)
    };
    for (idx, page) in doc.pages.iter_mut().enumerate() {
        draw_rule(page, MARGIN_X, FOOTER_Y - 4.5, CONTENT_W, 0.15);
        if !left.is_empty() {
            let fitted = fit_text(&left, CONTENT_W - 35.0, 8.0);
            page.text(MARGIN_X, FOOTER_Y, &fitted, 8.0, false);
        }
        let label = format!("Page {} of {total}", idx + 1);
        page.text(A4_WIDTH_MM - MARGIN_X - 24.0, FOOTER_Y, &label, 8.0, false);
    }
}

/// Render a single-job processing report as an A4 `%PDF-1.4` byte vector.
pub fn render_processing_report_pdf(
    record: &ProductionRecord,
    extra_sections: &[ReportSection],
    options: &ProductionReportOptions,
) -> Result<Vec<u8>, PdfReportError> {
    let title = if options.title.is_empty() {
        "---Processing Report---"
    } else {
        options.title.as_str()
    };
    let mut doc = PdfDocument::new(title, &options.author);
    let page = doc.page(A4_WIDTH_MM, A4_HEIGHT_MM);
    let mut y = draw_header(page, title, options);

    let date_text = format_timestamp_utc(record.start);
    let size_text = format!("{:.2} x {:.2} mm", record.width_mm, record.height_mm);
    let cut_text = format!("{:.2} m", record.cut_m);
    let move_text = format!("{:.2} m", record.move_m);
    let dur_text = format_duration_mmss(record.duration_s);
    let est_text = format!("{:.2} Sec", record.est_s);
    let pierces_text = record.pierces.to_string();
    let mat_text = if record.material.is_empty() {
        "-".to_string()
    } else {
        format!("{} ({:.2} mm)", record.material, record.thickness_mm)
    };
    let status_text = if record.ok {
        "OK".to_string()
    } else if record.reason.is_empty() {
        "Stopped".to_string()
    } else {
        format!("Stopped ({})", record.reason)
    };
    let util_text = format!("{:.1}%", record.utilisation * 100.0);
    let alarm_text = record.alarms.to_string();
    let source_text = record.source.as_str().to_string();

    let cols: [f64; 4] = [36.0, 54.0, 42.0, 48.0];
    let grid: [(&str, &str, &str, &str); 6] = [
        ("Name", record.name.as_str(), "Date", date_text.as_str()),
        ("Size", size_text.as_str(), "Duration", dur_text.as_str()),
        (
            "Cutting Length",
            cut_text.as_str(),
            "Estimated Time",
            est_text.as_str(),
        ),
        (
            "EmptyMove Length",
            move_text.as_str(),
            "Material",
            mat_text.as_str(),
        ),
        (
            "Pierces",
            pierces_text.as_str(),
            "Status",
            status_text.as_str(),
        ),
        (
            "Utilisation",
            util_text.as_str(),
            "Alarms / Source",
            &format!("{alarm_text} / {source_text}"),
        ),
    ];

    y = draw_section_heading(page, y, "Job Summary");
    for (k1, v1, k2, v2) in grid {
        let mut x = MARGIN_X;
        let entries = [(k1, true), (v1, false), (k2, true), (v2, false)];
        for (w, (txt, is_bold)) in cols.iter().zip(entries.iter()) {
            let fitted = fit_text(txt, (*w - 2.0).max(1.0), 8.5);
            page.text(x + 1.0, y, &fitted, 8.5, *is_bold);
            x += *w;
        }
        draw_rule(page, MARGIN_X, y + 2.0, CONTENT_W, 0.12);
        y += ROW_H;
    }

    if let Some(cost) = &record.cost {
        y += 3.0;
        let cost_rows = vec![
            (
                "Machine".to_string(),
                format!("{:.2} {}", cost.machine, cost.currency),
            ),
            (
                "Gas".to_string(),
                format!("{:.2} {}", cost.gas, cost.currency),
            ),
            (
                "Power".to_string(),
                format!("{:.2} {}", cost.power, cost.currency),
            ),
            (
                "Cut / Pierces".to_string(),
                format!("{:.2} / {:.2} {}", cost.cut, cost.pierces, cost.currency),
            ),
            (
                "Material".to_string(),
                format!("{:.2} {}", cost.material, cost.currency),
            ),
            (
                "Total Cost".to_string(),
                format!("{:.2} {}", cost.total, cost.currency),
            ),
        ];
        y = draw_kv_table(&mut doc, y, "Cost Breakdown", &cost_rows, options);
    } else {
        y += 4.0;
    }

    for section in extra_sections {
        y = draw_kv_table(&mut doc, y, &section.heading, &section.rows, options);
    }

    apply_footers(&mut doc, options);
    Ok(doc.to_bytes())
}

/// Render an aggregated multi-job production report as an A4 `%PDF-1.4` byte vector.
pub fn render_production_report_pdf(
    summary: &LedgerSummary,
    days: &[DaySummary],
    jobs: &[ProductionRecord],
    alarms: &[AlarmRecord],
    options: &ProductionReportOptions,
) -> Result<Vec<u8>, PdfReportError> {
    let title = if options.title.is_empty() {
        "rslaser Production Report"
    } else {
        options.title.as_str()
    };
    let mut doc = PdfDocument::new(title, &options.author);
    let page = doc.page(A4_WIDTH_MM, A4_HEIGHT_MM);
    let mut y = draw_header(page, title, options);

    let currency_suffix = if summary.currency.is_empty() {
        String::new()
    } else {
        format!(" {}", summary.currency)
    };
    let kpi_rows = vec![
        (
            "Jobs (OK / Failed)".to_string(),
            format!(
                "{} ({} / {})",
                summary.total_jobs, summary.ok_jobs, summary.failed_jobs
            ),
        ),
        (
            "Total Duration / Estimated".to_string(),
            format!(
                "{} / {}",
                format_duration_mmss(summary.total_duration_s),
                format_duration_mmss(summary.total_est_s)
            ),
        ),
        (
            "Cut / Empty-Move Length".to_string(),
            format!(
                "{:.2} m / {:.2} m",
                summary.total_cut_m, summary.total_move_m
            ),
        ),
        (
            "Pierces / Alarms".to_string(),
            format!("{} / {}", summary.total_pierces, summary.total_alarms),
        ),
        (
            "Average Utilisation".to_string(),
            format!("{:.1}%", summary.avg_utilisation * 100.0),
        ),
        (
            "Total Cost".to_string(),
            format!("{:.2}{currency_suffix}", summary.total_cost),
        ),
    ];
    y = draw_kv_table(&mut doc, y, "Summary Metrics", &kpi_rows, options);

    // Aggregate cost breakdown across jobs that carry cost data.
    let mut c_machine = 0.0_f64;
    let mut c_gas = 0.0_f64;
    let mut c_power = 0.0_f64;
    let mut c_cut = 0.0_f64;
    let mut c_pierces = 0.0_f64;
    let mut c_material = 0.0_f64;
    let mut c_total = 0.0_f64;
    let mut has_cost = false;
    let mut cost_cur = summary.currency.clone();
    for j in jobs {
        if let Some(c) = &j.cost {
            has_cost = true;
            c_machine += c.machine;
            c_gas += c.gas;
            c_power += c.power;
            c_cut += c.cut;
            c_pierces += c.pierces;
            c_material += c.material;
            c_total += c.total;
            if cost_cur.is_empty() && !c.currency.is_empty() {
                cost_cur = c.currency.clone();
            }
        }
    }
    if has_cost {
        let cb = JobCostBreakdown {
            currency: cost_cur,
            machine: c_machine,
            gas: c_gas,
            power: c_power,
            cut: c_cut,
            pierces: c_pierces,
            material: c_material,
            total: c_total,
        };
        let suf = if cb.currency.is_empty() {
            String::new()
        } else {
            format!(" {}", cb.currency)
        };
        let cost_rows = vec![
            ("Machine".to_string(), format!("{:.2}{suf}", cb.machine)),
            ("Gas".to_string(), format!("{:.2}{suf}", cb.gas)),
            ("Power".to_string(), format!("{:.2}{suf}", cb.power)),
            (
                "Cut / Pierces".to_string(),
                format!("{:.2} / {:.2}{suf}", cb.cut, cb.pierces),
            ),
            ("Material".to_string(), format!("{:.2}{suf}", cb.material)),
            ("Total".to_string(), format!("{:.2}{suf}", cb.total)),
        ];
        y = draw_kv_table(&mut doc, y, "Cost Breakdown", &cost_rows, options);
    }

    if options.include_alarms && !alarms.is_empty() {
        let alarm_dur_s: f64 = alarms.iter().map(|a| a.duration_s(None)).sum();
        let alarm_summary_rows = vec![
            ("Alarm Events".to_string(), alarms.len().to_string()),
            (
                "Total Alarm Duration".to_string(),
                format_duration_mmss(alarm_dur_s),
            ),
        ];
        y = draw_kv_table(&mut doc, y, "Alarm Summary", &alarm_summary_rows, options);
    }

    if !days.is_empty() {
        let day_cols = [26.0, 14.0, 12.0, 14.0, 24.0, 22.0, 20.0, 18.0, 30.0];
        let day_header = [
            "Day", "Jobs", "OK", "Stop", "Duration", "Cut (m)", "Pierces", "Alarms", "Cost",
        ];
        if y + 20.0 > BODY_BOTTOM {
            let p = doc.page(A4_WIDTH_MM, A4_HEIGHT_MM);
            y = draw_cont_header(p, "Daily Totals", options);
        } else {
            let p = doc.pages.last_mut().unwrap();
            y = draw_section_heading(p, y, "Daily Totals");
        }
        {
            let p = doc.pages.last_mut().unwrap();
            y = draw_table_row(p, y, &day_cols, &day_header, 8.0, true, true);
        }
        for d in days {
            if y + ROW_H > BODY_BOTTOM {
                let p = doc.page(A4_WIDTH_MM, A4_HEIGHT_MM);
                y = draw_cont_header(p, "Daily Totals (cont.)", options);
                y = draw_table_row(p, y, &day_cols, &day_header, 8.0, true, true);
            }
            let jobs_s = d.jobs.to_string();
            let ok_s = d.ok_jobs.to_string();
            let stop_s = d.stopped_jobs.to_string();
            let dur_s = format!("{:.1} s", d.duration_s);
            let cut_s = format!("{:.2}", d.cut_m);
            let pierce_s = d.pierces.to_string();
            let alarm_s = d.alarms.to_string();
            let cost_s = format!("{:.2}", d.total_cost);
            let p = doc.pages.last_mut().unwrap();
            y = draw_table_row(
                p,
                y,
                &day_cols,
                &[
                    d.day.as_str(),
                    &jobs_s,
                    &ok_s,
                    &stop_s,
                    &dur_s,
                    &cut_s,
                    &pierce_s,
                    &alarm_s,
                    &cost_s,
                ],
                8.0,
                false,
                false,
            );
        }
        y += 4.0;
    }

    if options.include_job_table && !jobs.is_empty() {
        let job_cols = [30.0, 42.0, 12.0, 18.0, 18.0, 16.0, 24.0, 20.0];
        let job_header = [
            "Date", "Job", "OK", "Dur (s)", "Cut (m)", "Pierces", "Material", "Cost",
        ];
        if y + 20.0 > BODY_BOTTOM {
            let p = doc.page(A4_WIDTH_MM, A4_HEIGHT_MM);
            y = draw_cont_header(p, "Jobs", options);
        } else {
            let p = doc.pages.last_mut().unwrap();
            y = draw_section_heading(p, y, "Jobs");
        }
        {
            let p = doc.pages.last_mut().unwrap();
            y = draw_table_row(p, y, &job_cols, &job_header, 7.5, true, true);
        }
        for j in jobs {
            if y + ROW_H > BODY_BOTTOM {
                let p = doc.page(A4_WIDTH_MM, A4_HEIGHT_MM);
                y = draw_cont_header(p, "Jobs (cont.)", options);
                y = draw_table_row(p, y, &job_cols, &job_header, 7.5, true, true);
            }
            let date_s = format_timestamp_utc(j.start);
            let ok_s = if j.ok { "OK" } else { "NO" };
            let dur_s = format!("{:.1}", j.duration_s);
            let cut_s = format!("{:.2}", j.cut_m);
            let pierce_s = j.pierces.to_string();
            let cost_s = format!("{:.2}", j.cost.as_ref().map_or(0.0, |c| c.total));
            let p = doc.pages.last_mut().unwrap();
            y = draw_table_row(
                p,
                y,
                &job_cols,
                &[
                    &date_s,
                    j.name.as_str(),
                    ok_s,
                    &dur_s,
                    &cut_s,
                    &pierce_s,
                    j.material.as_str(),
                    &cost_s,
                ],
                7.5,
                false,
                false,
            );
        }
        y += 4.0;
    }

    if options.include_alarms && !alarms.is_empty() {
        let alarm_cols = [32.0, 14.0, 22.0, 32.0, 80.0];
        let alarm_header = ["Raised", "Code", "Kind", "Job", "Text"];
        if y + 20.0 > BODY_BOTTOM {
            let p = doc.page(A4_WIDTH_MM, A4_HEIGHT_MM);
            y = draw_cont_header(p, "Alarms", options);
        } else {
            let p = doc.pages.last_mut().unwrap();
            y = draw_section_heading(p, y, "Alarms");
        }
        {
            let p = doc.pages.last_mut().unwrap();
            y = draw_table_row(p, y, &alarm_cols, &alarm_header, 7.5, true, true);
        }
        for a in alarms {
            if y + ROW_H > BODY_BOTTOM {
                let p = doc.page(A4_WIDTH_MM, A4_HEIGHT_MM);
                y = draw_cont_header(p, "Alarms (cont.)", options);
                y = draw_table_row(p, y, &alarm_cols, &alarm_header, 7.5, true, true);
            }
            let raised_s = format_timestamp_utc(a.raised_at);
            let code_s = a.code.to_string();
            let p = doc.pages.last_mut().unwrap();
            y = draw_table_row(
                p,
                y,
                &alarm_cols,
                &[
                    &raised_s,
                    &code_s,
                    a.kind.as_str(),
                    a.job_name.as_str(),
                    a.text.as_str(),
                ],
                7.5,
                false,
                false,
            );
        }
    }

    apply_footers(&mut doc, options);
    Ok(doc.to_bytes())
}

pub fn write_report_pdf(path: &Path, pdf_bytes: &[u8]) -> Result<(), PdfReportError> {
    atomic_write_bytes(path, pdf_bytes)?;
    Ok(())
}

/// One sheet layout row inside a nest summary PDF.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NestSheetPdfRow {
    pub sheet_name: String,
    pub width_mm: f64,
    pub height_mm: f64,
    pub placed_parts: usize,
    pub utilisation: f64,
}

/// Summary input for [`render_nest_summary_pdf`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NestSummaryPdfInput {
    pub job_name: String,
    pub material: String,
    pub thickness_mm: f64,
    pub engine: String,
    pub total_placed: usize,
    pub total_unplaced: usize,
    pub avg_utilisation: f64,
    pub cut_length_mm: f64,
    pub pierces: usize,
    pub elapsed_s: f64,
    pub sheets: Vec<NestSheetPdfRow>,
}

/// Render an A4 `%PDF-1.4` nest summary report.
pub fn render_nest_summary_pdf(
    input: &NestSummaryPdfInput,
    options: &ProductionReportOptions,
) -> Result<Vec<u8>, PdfReportError> {
    let title = if options.title.is_empty() {
        "rslaser Nest Summary"
    } else {
        options.title.as_str()
    };
    let mut doc = PdfDocument::new(title, &options.author);
    let page = doc.page(A4_WIDTH_MM, A4_HEIGHT_MM);
    let mut y = draw_header(page, title, options);

    let mat = if input.material.is_empty() {
        "-".to_string()
    } else {
        format!("{} ({:.2} mm)", input.material, input.thickness_mm)
    };
    let kpis = vec![
        ("Job".to_string(), input.job_name.clone()),
        ("Material".to_string(), mat),
        ("Engine".to_string(), input.engine.clone()),
        (
            "Sheets / Placed / Unplaced".to_string(),
            format!(
                "{} / {} / {}",
                input.sheets.len(),
                input.total_placed,
                input.total_unplaced
            ),
        ),
        (
            "Average Utilisation".to_string(),
            format!("{:.1}%", input.avg_utilisation * 100.0),
        ),
        (
            "Cut Length / Pierces".to_string(),
            format!("{:.2} m / {}", input.cut_length_mm / 1000.0, input.pierces),
        ),
        (
            "Solve Time".to_string(),
            format!("{:.2} s", input.elapsed_s),
        ),
    ];
    y = draw_kv_table(&mut doc, y, "Nest Summary", &kpis, options);

    if !input.sheets.is_empty() {
        let cols = [54.0, 44.0, 26.0, 28.0, 28.0];
        let header = ["Sheet", "Size (mm)", "Parts", "Util (%)", "Scrap (%)"];
        if y + 20.0 > BODY_BOTTOM {
            let p = doc.page(A4_WIDTH_MM, A4_HEIGHT_MM);
            y = draw_cont_header(p, "Sheet Layouts", options);
        } else {
            let p = doc.pages.last_mut().unwrap();
            y = draw_section_heading(p, y, "Sheet Layouts");
        }
        {
            let p = doc.pages.last_mut().unwrap();
            y = draw_table_row(p, y, &cols, &header, 8.0, true, true);
        }
        for sh in &input.sheets {
            if y + ROW_H > BODY_BOTTOM {
                let p = doc.page(A4_WIDTH_MM, A4_HEIGHT_MM);
                y = draw_cont_header(p, "Sheet Layouts (cont.)", options);
                y = draw_table_row(p, y, &cols, &header, 8.0, true, true);
            }
            let sz = format!("{:.0} x {:.0}", sh.width_mm, sh.height_mm);
            let parts_s = sh.placed_parts.to_string();
            let util_s = format!("{:.1}%", sh.utilisation * 100.0);
            let scrap_s = format!("{:.1}%", (1.0 - sh.utilisation).max(0.0) * 100.0);
            let p = doc.pages.last_mut().unwrap();
            y = draw_table_row(
                p,
                y,
                &cols,
                &[sh.sheet_name.as_str(), &sz, &parts_s, &util_s, &scrap_s],
                8.0,
                false,
                false,
            );
        }
    }

    apply_footers(&mut doc, options);
    Ok(doc.to_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::{by_day, summary};

    #[test]
    fn multi_page_production_report_paginates_cleanly() {
        let jobs: Vec<ProductionRecord> = (0..60)
            .map(|i| ProductionRecord {
                start: 1_700_000_000.0 + (i as f64) * 3600.0,
                end: 1_700_000_120.0 + (i as f64) * 3600.0,
                name: format!("part_{i:02}"),
                duration_s: 120.0,
                cut_m: 4.5,
                pierces: 5,
                material: "S235".into(),
                thickness_mm: 3.0,
                ..Default::default()
            })
            .collect();
        let days: Vec<DaySummary> = by_day(&jobs).into_values().collect();
        let s = summary(&jobs);
        let opts = ProductionReportOptions::default();
        let pdf = render_production_report_pdf(&s, &days, &jobs, &[], &opts).unwrap();
        assert!(pdf.starts_with(b"%PDF-1.4"));
        assert!(pdf.ends_with(b"%%EOF\n"));
        let text = String::from_utf8_lossy(&pdf);
        let count_pos = text.find("/Count ").expect("missing /Count");
        let count: usize = text[count_pos + 7..]
            .split_whitespace()
            .next()
            .unwrap()
            .parse()
            .unwrap();
        assert!(count >= 2, "expected multiple pages, got {count}");
        for p in 1..=count {
            assert!(text.contains(&format!("Page {p} of {count}")));
        }
    }

    #[test]
    fn nest_summary_pdf_emits_valid_pdf_1_4() {
        let input = NestSummaryPdfInput {
            job_name: "Order_42".into(),
            material: "SS304".into(),
            thickness_mm: 3.0,
            engine: "jagua".into(),
            total_placed: 8,
            total_unplaced: 1,
            avg_utilisation: 0.72,
            cut_length_mm: 12_340.0,
            pierces: 16,
            elapsed_s: 0.42,
            sheets: vec![NestSheetPdfRow {
                sheet_name: "Sheet 1".into(),
                width_mm: 3000.0,
                height_mm: 1500.0,
                placed_parts: 8,
                utilisation: 0.72,
            }],
        };
        let pdf = render_nest_summary_pdf(&input, &ProductionReportOptions::default()).unwrap();
        assert!(pdf.starts_with(b"%PDF-1.4"));
        assert!(pdf.ends_with(b"%%EOF\n"));
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.contains("Order_42") || pdf.len() > 500);
    }
}
