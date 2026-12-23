//! Red-Green TDD integration test suite for `rslaser-diag-report`.

use rslaser_diag_report::{
    AlarmRecord, BallBarParams, BundleSources, BurnInParams, ControllerSnapshot, CostRates,
    EXCLUDED_REGISTERS, FrameRingEntry, InterferometerParams, Ledger, LegacyReportRecord,
    LightTestParams, MeasureParams, NETWORK_MARK, ProductionRecord, ProductionReportOptions,
    REDACTED, ReportSection, RunSource, StepProgramKind, SupervisorDiagSnapshot, by_day, by_job,
    contents, export_csv_bom, filter_excluded_frames, format_legacy_line, generate_ball_bar,
    generate_burn_in, generate_interferometer, generate_light_test, generate_measure,
    generate_pitch_compensation, job_cost, parse_legacy_line, redact_config, redact_path,
    redact_text, render_processing_report_pdf, render_production_report_pdf,
    run_info_from_snapshot, status_rows, summary, write_bundle, write_bundle_bytes,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::io::Read;
use tempfile::tempdir;

#[test]
fn redacts_secrets_personal_data_paths_and_network_hosts() {
    let mut cfg = BTreeMap::new();
    cfg.insert("notify.api_token".into(), json!("super-secret-token"));
    cfg.insert("notify.smtp_password".into(), json!("hunter2"));
    cfg.insert(
        "notify.webhook_url".into(),
        json!("https://hooks.example.com/secret/key?k=1"),
    );
    cfg.insert("notify.email_to".into(), json!("alice@example.com"));
    cfg.insert("notify.ntfy_topic".into(), json!("private-topic-999"));
    cfg.insert(
        "web.server_host".into(),
        json!("https://intranet.example.com/api?token=abc"),
    );
    cfg.insert("card.host".into(), json!("192.168.1.100"));
    cfg.insert(
        "project.last_path".into(),
        json!("/home/operator/jobs/bracket.rsz"),
    );
    cfg.insert("machine.work_width_mm".into(), json!(3000.0));

    let redacted = redact_config(&cfg, "192.168.1.100");
    assert_eq!(redacted.values["notify.api_token"], json!(REDACTED));
    assert_eq!(redacted.values["notify.smtp_password"], json!(REDACTED));
    assert_eq!(redacted.values["notify.webhook_url"], json!(REDACTED));
    assert_eq!(redacted.values["notify.email_to"], json!(REDACTED));
    assert_eq!(redacted.values["notify.ntfy_topic"], json!(REDACTED));
    assert_eq!(redacted.values["card.host"], json!("192.168.1.100"));
    let host_val = redacted.values["web.server_host"].as_str().unwrap();
    assert!(host_val.starts_with(NETWORK_MARK));
    assert!(!host_val.contains("token=abc"));
    assert!(
        !redacted.values["project.last_path"]
            .as_str()
            .unwrap()
            .contains("/home/operator")
    );
    assert_eq!(redacted.values["machine.work_width_mm"], json!(3000.0));
    assert!(redacted.notes.len() >= 6);

    assert_eq!(redact_path("/home/alice/docs/part.dxf"), "~/…/part.dxf");
    assert!(!redact_text("opened /home/alice/secret.rsz").contains("/home/alice"));
}

#[test]
fn excludes_vendor_license_registers_59500_and_59503_from_frames_and_zip() {
    assert_eq!(EXCLUDED_REGISTERS, [59500, 59503]);
    let frames = vec![
        FrameRingEntry {
            timestamp_ms: 1,
            direction: "tx".into(),
            register: Some(1000),
            raw_hex: "aa01".into(),
            summary: "status read".into(),
        },
        FrameRingEntry {
            timestamp_ms: 2,
            direction: "tx".into(),
            register: Some(59500),
            raw_hex: "deadbeef".into(),
            summary: "must drop".into(),
        },
        FrameRingEntry {
            timestamp_ms: 3,
            direction: "rx".into(),
            register: Some(59503),
            raw_hex: "cafebabe".into(),
            summary: "must drop".into(),
        },
    ];
    let kept = filter_excluded_frames(&frames);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].register, Some(1000));

    let sources = BundleSources {
        supervisor: Some(SupervisorDiagSnapshot {
            safety_state: "disarmed".into(),
            armed: false,
            recent_frames: frames,
            ..Default::default()
        }),
        card_host: "192.168.1.100".into(),
        ..Default::default()
    };
    let preview = contents(&sources);
    assert!(!preview.is_empty());

    let bytes = write_bundle_bytes(&sources).unwrap();
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    let mut all_text = String::new();
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).unwrap();
        let mut buf = String::new();
        let _ = entry.read_to_string(&mut buf);
        all_text.push_str(&buf);
    }
    assert!(!all_text.contains("deadbeef"));
    assert!(!all_text.contains("cafebabe"));
    assert!(!all_text.contains("59500"));
    assert!(!all_text.contains("59503"));
    assert!(all_text.contains("disarmed"));
}

#[test]
fn diagnostic_zip_omits_drawing_unless_explicitly_opted_in() {
    let dir = tempdir().unwrap();
    let out = dir.path().join("diag.zip");
    let sources = BundleSources {
        include_drawing: false,
        drawing_bytes: Some(b"SECRET_DRAWING_GEOMETRY".to_vec()),
        drawing_name: "customer.rsz".into(),
        ..Default::default()
    };
    let entries = write_bundle(&sources, &out).unwrap();
    assert!(
        !entries
            .iter()
            .any(|e| e.archive_path.contains("customer.rsz"))
    );
    let raw = std::fs::read(&out).unwrap();
    assert!(
        !raw.windows(b"SECRET_DRAWING_GEOMETRY".len())
            .any(|w| w == b"SECRET_DRAWING_GEOMETRY")
    );
}

#[test]
fn register_tables_and_run_info_match_mcc100_layout() {
    let mut snap = ControllerSnapshot::default();
    snap.ro[6] = 0xFFFF_FFFF;
    snap.run_info = [1200, 900, 45];
    let rows = status_rows(&snap);
    assert_eq!(rows.len(), 36);
    assert_eq!(rows[0].address, 1000);
    assert_eq!(rows[6].signed, -1);
    let info = run_info_from_snapshot(&snap);
    assert_eq!(info.power_on_s, 1200);
    assert_eq!(info.communication_s, 900);
    assert_eq!(info.laser_on_s, 45);
}

#[test]
fn step_programs_and_pitch_compensation_generate_valid_sequences() {
    let bb = generate_ball_bar(&BallBarParams::default()).unwrap();
    assert_eq!(bb.kind, StepProgramKind::BallBar);
    assert!(!bb.requires_laser_armed);
    assert!(bb.steps.len() >= 36);

    let inf = generate_interferometer(&InterferometerParams::default()).unwrap();
    assert_eq!(inf.kind, StepProgramKind::Interferometer);
    assert!(inf.steps.iter().any(|s| s.capture_sample));

    let comp = generate_pitch_compensation(&[0.0, 100.0, 200.0], &[0.0, 100.02, 199.97]).unwrap();
    assert_eq!(comp.len(), 3);
    assert!((comp[1].correction_mm + 0.02).abs() < 1e-9);
    assert!((comp[2].correction_mm - 0.03).abs() < 1e-9);

    let burn = generate_burn_in(&BurnInParams::default()).unwrap();
    assert_eq!(burn.kind, StepProgramKind::BurnIn);
    assert!(!burn.requires_laser_armed);

    let light = generate_light_test(&LightTestParams::default()).unwrap();
    assert_eq!(light.kind, StepProgramKind::LightTest);
    assert!(light.requires_laser_armed);
    assert!(light.steps.iter().any(|s| s.laser_on));

    let meas = generate_measure(&MeasureParams::default()).unwrap();
    assert_eq!(meas.kind, StepProgramKind::Measure);
    assert!(!meas.steps.is_empty());
}

#[test]
fn ledger_filters_real_only_kpis_and_preserves_legacy_10_field_records() {
    let dir = tempdir().unwrap();
    let ledger = Ledger::open(dir.path()).unwrap();

    let real_job = ProductionRecord {
        start: 1_700_000_000.0,
        end: 1_700_000_120.0,
        name: "bracket_sheet1".into(),
        duration_s: 120.0,
        est_s: 110.0,
        cut_m: 10.5,
        pierces: 20,
        source: RunSource::Real,
        ok: true,
        ..Default::default()
    };
    let sim_job = ProductionRecord {
        name: "sim_run".into(),
        source: RunSource::Simulator,
        cut_m: 999.0,
        ..real_job.clone()
    };
    let dry_job = ProductionRecord {
        name: "dry_run".into(),
        source: RunSource::DryRun,
        cut_m: 888.0,
        ..real_job.clone()
    };
    let prac_job = ProductionRecord {
        name: "practice".into(),
        source: RunSource::Practice,
        cut_m: 777.0,
        ..real_job.clone()
    };

    for rec in [&real_job, &sim_job, &dry_job, &prac_job] {
        ledger.append_job(rec).unwrap();
    }
    ledger
        .append_alarm(&AlarmRecord {
            raised_at: 1_700_000_050.0,
            code: 42,
            kind: "follower".into(),
            text: "Capacitive height fault".into(),
            job_name: "bracket_sheet1".into(),
            ..Default::default()
        })
        .unwrap();

    assert_eq!(ledger.jobs(None).unwrap().len(), 4);
    let prod_only = ledger.production_jobs().unwrap();
    assert_eq!(prod_only.len(), 1);
    assert_eq!(prod_only[0].name, "bracket_sheet1");

    let cost = job_cost(&prod_only[0], &CostRates::default());
    assert!(cost.total > 0.0);

    let s = summary(&prod_only);
    assert_eq!(s.total_jobs, 1);
    assert!((s.total_cut_m - 10.5).abs() < 1e-9);
    assert_eq!(by_day(&prod_only).len(), 1);
    assert_eq!(by_job(&prod_only).len(), 1);
    assert_eq!(ledger.alarms().unwrap().len(), 1);

    let legacy = LegacyReportRecord {
        fields: [
            "2026-01-02".into(),
            "08:00:00".into(),
            "08:02:00".into(),
            "bracket.dxf".into(),
            "120".into(),
            "10.5".into(),
            "20".into(),
            "S235".into(),
            "3.0".into(),
            "OK".into(),
        ],
    };
    let line = format_legacy_line(&legacy);
    assert_eq!(parse_legacy_line(&line).unwrap(), legacy);
}

#[test]
fn csv_export_starts_with_utf8_bom() {
    let rec = ProductionRecord {
        name: "plate_ü".into(),
        material: "S235".into(),
        thickness_mm: 3.0,
        cut_m: 12.25,
        pierces: 8,
        source: RunSource::Real,
        ..Default::default()
    };
    let bytes = export_csv_bom(&[rec]).unwrap();
    assert!(bytes.starts_with(&[0xEF, 0xBB, 0xBF]));
    let text = std::str::from_utf8(&bytes[3..]).unwrap();
    assert!(text.contains("plate_ü"));
    assert!(text.contains("S235"));
}

#[test]
fn pdf_reports_emit_valid_pdf_1_4_header_and_eof() {
    let rec = ProductionRecord {
        start: 1_700_000_000.0,
        end: 1_700_000_090.0,
        name: "demo_job".into(),
        duration_s: 90.0,
        cut_m: 6.4,
        pierces: 12,
        material: "Mild Steel".into(),
        thickness_mm: 3.0,
        source: RunSource::Real,
        ..Default::default()
    };
    let opts = ProductionReportOptions {
        title: "Shift Report".into(),
        machine_name: "MCC100-Sim".into(),
        ..Default::default()
    };
    let single = render_processing_report_pdf(
        &rec,
        &[ReportSection {
            heading: "Notes".into(),
            rows: vec![("Operator".into(), "Training".into())],
        }],
        &opts,
    )
    .unwrap();
    assert!(single.starts_with(b"%PDF-1.4"));
    assert!(single.ends_with(b"%%EOF\n"));

    let prod = render_production_report_pdf(
        &summary(&[rec.clone()]),
        &by_day(&[rec.clone()]).into_values().collect::<Vec<_>>(),
        &[rec],
        &[],
        &opts,
    )
    .unwrap();
    assert!(prod.starts_with(b"%PDF-1.4"));
    assert!(prod.ends_with(b"%%EOF\n"));
}
