//! Integration tests for `rslaser-parity`: live Wine DLL comparisons and app-level
//! `MainApp.exe` capture comparisons.

use rslaser_parity::{ParityContext, Status, run_suite, summarize, write_report};

#[test]
fn app_level_captures_decode_roundtrip_and_replay() {
    let parity_dir = ParityContext::default_parity_dir();
    if !parity_dir.join("out").is_dir() {
        return;
    }
    let mut ctx = ParityContext::new(parity_dir, true);
    let areas: Vec<String> = ["appframes", "machine", "chf", "lead"]
        .into_iter()
        .map(String::from)
        .collect();
    let (results, timing) = run_suite(&mut ctx, &areas);
    let (counts, _) = summarize(&results);
    assert_eq!(counts.error, 0, "app-level errors: {results:#?}");
    assert!(counts.r#match > 0, "expected matching app-level results");
    let dir = tempfile::tempdir().unwrap();
    let (json_path, md_path) = write_report(dir.path(), &results, &timing).unwrap();
    assert!(json_path.exists());
    assert!(md_path.exists());
}

#[test]
fn wine_dll_harnesses_run_without_errors() {
    let parity_dir = ParityContext::default_parity_dir();
    let mut ctx = ParityContext::new(parity_dir, false);
    if ctx.wine_available().is_err() {
        return;
    }
    let areas: Vec<String> = [
        "motion",
        "cadmotion",
        "circlefit",
        "dxf",
        "nc",
        "jobcad",
        "jobmainapp",
        "jobnc",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    let (results, _timing) = run_suite(&mut ctx, &areas);
    let errors: Vec<_> = results
        .iter()
        .filter(|r| r.status == Status::Error)
        .collect();
    assert!(errors.is_empty(), "Wine harness errors: {errors:#?}");
    let matched = results.iter().filter(|r| r.status == Status::Match).count();
    assert!(matched > 0, "expected matching Wine DLL checks");
}

#[test]
fn known_diffs_classify_trapezoid_d02() {
    let mut r = rslaser_parity::ParityResult::new(
        "MotionCtrl.segInterp",
        "L=100 vmax=200 vs=0 ve=0 A=2000 J=32000 T=1ms mode=0",
        Status::Differ,
        "<=1e-6",
        serde_json::json!({}),
    );
    rslaser_parity::known_diffs::classify(&mut r);
    assert_eq!(r.status, Status::KnownDiff);
    assert_eq!(r.known_diff_id.as_deref(), Some("D-02"));
}
