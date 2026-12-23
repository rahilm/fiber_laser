//! Red-Green TDD integration test suite for `rslaser-cli`.

use rslaser_cli::{
    EXIT_CHECK, EXIT_INPUT, EXIT_OK, EXIT_OUTPUT, EXIT_REFUSED, EXIT_USAGE, parse_cli, run_cli,
};
use serde_json::Value;
use tempfile::tempdir;

#[test]
fn parses_all_subcommands_and_global_flags() {
    assert!(parse_cli(["rslaser-cli", "--json", "compile", "a.dxf", "--dry-run"]).is_ok());
    assert!(parse_cli(["rslaser-cli", "estimate", "a.dxf"]).is_ok());
    assert!(parse_cli(["rslaser-cli", "nest", "a.dxf", "b.dxf"]).is_ok());
    assert!(parse_cli(["rslaser-cli", "validate", "a.dxf", "--strict"]).is_ok());
    assert!(parse_cli(["rslaser-cli", "convert", "a.dxf", "b.gcode"]).is_ok());
    assert!(parse_cli(["rslaser-cli", "queue", "add", "a.dxf"]).is_ok());
    assert!(parse_cli(["rslaser-cli", "queue", "list"]).is_ok());
    assert!(parse_cli(["rslaser-cli", "plugin", "list"]).is_ok());
    assert!(parse_cli(["rslaser-cli", "plugin", "verify", "p.rsplugin"]).is_ok());
    assert!(
        parse_cli([
            "rslaser-cli",
            "plugin",
            "verify",
            "p.rsplugin",
            "--pubkey",
            "p.pub"
        ])
        .is_ok()
    );
    assert!(parse_cli(["rslaser-cli", "plugin", "catalog"]).is_ok());
    assert!(parse_cli(["rslaser-cli", "plugin", "install", "p.rsplugin"]).is_ok());
    assert!(parse_cli(["rslaser-cli", "plugin", "enable", "box_maker"]).is_ok());
    assert!(parse_cli(["rslaser-cli", "plugin", "disable", "box_maker"]).is_ok());
    assert!(parse_cli(["rslaser-cli", "plugin", "uninstall", "box_maker"]).is_ok());
    assert!(parse_cli(["rslaser-cli", "diag-bundle", "out.zip"]).is_ok());
}

#[test]
fn usage_error_returns_exit_2() {
    let out = run_cli(&["rslaser-cli", "--not-a-flag"]);
    assert_eq!(out.exit_code, EXIT_USAGE);
}

#[test]
fn missing_input_file_returns_exit_3_with_json_envelope() {
    let out = run_cli(&[
        "rslaser-cli",
        "--json",
        "validate",
        "/nonexistent/missing.dxf",
    ]);
    assert_eq!(out.exit_code, EXIT_INPUT);
    let env: Value = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(env["ok"], false);
    assert_eq!(env["exit_code"], EXIT_INPUT);
    assert_eq!(env["command"], "validate");
}

#[test]
fn compile_estimate_validate_and_convert_emit_valid_json() {
    let dir = tempdir().unwrap();
    let sample_svg = "../../test-fixtures/files/sample.svg";

    let compile = run_cli(&["rslaser-cli", "--json", "compile", sample_svg, "--dry-run"]);
    assert_eq!(compile.exit_code, EXIT_OK);
    let env: Value = serde_json::from_str(&compile.stdout).unwrap();
    assert_eq!(env["ok"], true);
    assert_eq!(env["command"], "compile");

    let est = run_cli(&["rslaser-cli", "--json", "estimate", sample_svg]);
    assert_eq!(est.exit_code, EXIT_OK);
    assert!(est.envelope.unwrap().data.is_object());

    let val = run_cli(&["rslaser-cli", "--json", "validate", sample_svg]);
    assert!(val.exit_code == EXIT_OK || val.exit_code == EXIT_CHECK);

    let gcode_out = dir.path().join("converted.gcode");
    let conv = run_cli(&[
        "rslaser-cli",
        "--json",
        "convert",
        sample_svg,
        gcode_out.to_str().unwrap(),
    ]);
    assert_eq!(conv.exit_code, EXIT_OK);
    assert!(gcode_out.exists());
}

#[test]
fn nest_and_output_write_failure_return_expected_exit_codes() {
    let sample_svg = "../../test-fixtures/files/sample.svg";
    let nested = run_cli(&[
        "rslaser-cli",
        "--json",
        "nest",
        sample_svg,
        "--sheet-width",
        "1000",
        "--sheet-height",
        "1000",
    ]);
    assert!(nested.exit_code == EXIT_OK || nested.exit_code == EXIT_CHECK);

    let bad_out = run_cli(&[
        "rslaser-cli",
        "--json",
        "convert",
        sample_svg,
        "/nonexistent_dir_xyz/out.gcode",
    ]);
    assert_eq!(bad_out.exit_code, EXIT_OUTPUT);
}

#[test]
fn queue_add_list_and_refusal_exit_code_6() {
    let dir = tempdir().unwrap();
    let sample_svg = "../../test-fixtures/files/sample.svg";
    let added = run_cli(&[
        "rslaser-cli",
        "--json",
        "queue",
        "add",
        sample_svg,
        "--intake-dir",
        dir.path().to_str().unwrap(),
    ]);
    assert!(added.exit_code == EXIT_OK || added.exit_code == EXIT_REFUSED);

    let listed = run_cli(&[
        "rslaser-cli",
        "--json",
        "queue",
        "list",
        "--intake-dir",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(listed.exit_code, EXIT_OK);
}

#[test]
fn plugin_and_diag_bundle_subcommands_produce_expected_output() {
    let dir = tempdir().unwrap();
    let list = run_cli(&[
        "rslaser-cli",
        "--json",
        "plugin",
        "list",
        "--plugin-dir",
        dir.path().to_str().unwrap(),
    ]);
    assert_eq!(list.exit_code, EXIT_OK);

    let bad_pkg = dir.path().join("bad.rsplugin");
    std::fs::write(&bad_pkg, b"invalid").unwrap();
    let verify = run_cli(&[
        "rslaser-cli",
        "--json",
        "plugin",
        "verify",
        bad_pkg.to_str().unwrap(),
    ]);
    assert_ne!(verify.exit_code, EXIT_OK);

    let diag_out = dir.path().join("bundle.zip");
    let diag = run_cli(&[
        "rslaser-cli",
        "--json",
        "diag-bundle",
        diag_out.to_str().unwrap(),
    ]);
    assert_eq!(diag.exit_code, EXIT_OK);
    assert!(diag_out.exists());
}

#[test]
fn plugin_cli_install_verify_enable_disable_uninstall_lifecycle() {
    let dir = tempdir().unwrap();
    let plugins_dir = dir.path().join("plugins");
    let box_pkg = "../../test-fixtures/files/rslaser-box-maker-0.1.0.rsplugin";
    let box_pub = "../../sdk/dist/rslaser-box-maker.pub";

    let verify_ok = run_cli(&[
        "rslaser-cli",
        "--json",
        "plugin",
        "verify",
        box_pkg,
        "--pubkey",
        box_pub,
    ]);
    assert_eq!(verify_ok.exit_code, EXIT_OK);
    let env: Value = serde_json::from_str(&verify_ok.stdout).unwrap();
    assert_eq!(env["data"]["signature_verified"], true);

    let install = run_cli(&[
        "rslaser-cli",
        "--json",
        "plugin",
        "install",
        box_pkg,
        "--plugins-dir",
        plugins_dir.to_str().unwrap(),
    ]);
    assert_eq!(install.exit_code, EXIT_OK);
    let env: Value = serde_json::from_str(&install.stdout).unwrap();
    assert_eq!(env["data"]["id"], "box_maker");
    assert_eq!(env["data"]["enabled"], false);

    let enable = run_cli(&[
        "rslaser-cli",
        "--json",
        "plugin",
        "enable",
        "box_maker",
        "--plugins-dir",
        plugins_dir.to_str().unwrap(),
    ]);
    assert_eq!(enable.exit_code, EXIT_OK);

    let list = run_cli(&[
        "rslaser-cli",
        "--json",
        "plugin",
        "list",
        "--plugins-dir",
        plugins_dir.to_str().unwrap(),
    ]);
    assert_eq!(list.exit_code, EXIT_OK);
    let env: Value = serde_json::from_str(&list.stdout).unwrap();
    assert_eq!(env["data"]["plugins"][0]["enabled"], true);

    let disable = run_cli(&[
        "rslaser-cli",
        "--json",
        "plugin",
        "disable",
        "box_maker",
        "--plugins-dir",
        plugins_dir.to_str().unwrap(),
    ]);
    assert_eq!(disable.exit_code, EXIT_OK);

    let uninstall = run_cli(&[
        "rslaser-cli",
        "--json",
        "plugin",
        "uninstall",
        "box_maker",
        "--plugins-dir",
        plugins_dir.to_str().unwrap(),
    ]);
    assert_eq!(uninstall.exit_code, EXIT_OK);
}
