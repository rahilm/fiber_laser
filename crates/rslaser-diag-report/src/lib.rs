//! `rslaser-diag-report`: PII/secret-redacting diagnostic ZIP bundler, controller
//! register tables, calibration/burn-in step program generators, production & alarm
//! JSONL ledger with `RunSource` filtering and UTF-8-BOM CSV export, legacy 10-field
//! `report.exe` compatibility, and pure-Rust A4 `%PDF-1.4` report generation.
//!
//! Safety invariant: zero network I/O and zero motion-card commands live in this crate.

pub mod bundle;
pub mod ledger;
pub mod pdf_report;
pub mod programs;
pub mod registers;

pub use bundle::{
    BundleEntry, BundleError, BundleSources, EVENT_TEXT_CAP, EXCLUDED_REGISTERS, FRAME_HEX_CAP,
    FrameRingEntry, HOST_KEY_SUFFIXES, LOG_BUDGET, LOG_FILE_CAP, NETWORK_MARK, PERSONAL_KEYS,
    REDACTED, RedactedConfig, RedactionNote, SECRET_KEY_WORDS, SupervisorDiagSnapshot, contents,
    filter_excluded_frames, redact_config, redact_path, redact_text, write_bundle,
    write_bundle_bytes,
};
pub use ledger::{
    ALARM_FILE, AlarmRecord, CostRates, DaySummary, JobCostBreakdown, JobSummary, Ledger,
    LedgerError, LedgerSummary, LegacyReportRecord, OrderRef, PRODUCTION_FILE, PRODUCTION_SOURCES,
    ProductionRecord, RunSource, SOURCES, by_day, by_job, export_csv_bom, format_legacy_line,
    job_cost, parse_legacy_line, summary, write_csv_bom,
};
pub use pdf_report::{
    PdfReportError, ProductionReportOptions, ReportSection, render_processing_report_pdf,
    render_production_report_pdf, write_report_pdf,
};
pub use programs::{
    BallBarParams, BurnInParams, InterferometerParams, LightTestParams, MeasureParams,
    PitchCompPoint, ProgramError, ProgramStep, StepProgram, StepProgramKind, generate_ball_bar,
    generate_burn_in, generate_interferometer, generate_light_test, generate_measure,
    generate_pitch_compensation,
};
pub use registers::{
    AX_MILEAGE, AXIS_NAMES, AXIS_RO_EN, AXIS_RO_KEYS, AXIS_RW_EN, AXIS_RW_KEYS, ControllerSnapshot,
    DeviceRunInfo, REG_RUN_INFO, RO_EN, RO_KEYS, RegisterRow, SYS_RW_EN, SYS_RW_KEYS, axis_rows,
    run_info_from_snapshot, s32, status_rows, sys_rw_rows,
};
