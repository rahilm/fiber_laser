//! Integration tests for `rslaser-io`: all 12 `parity/samples/*.dxf` files in BOTH `Faithful` and
//! `Modern` modes, malformed DXF recovery, expansion-bomb limits, `sample.svg` arc preservation,
//! and `sample.gcode` round-trip.

use rslaser_io::dxf_import::{
    DxfImportOptions, DxfMode, boehm_decompose_nurbs, decode_dxf_codepage, import_dxf,
    import_dxf_bytes, insunits_scale, mtext_to_plain, ocs_to_wcs_2d, parse_group_pairs_tolerant,
};
use rslaser_io::gcode::{document_to_gcode, parse_gcode};
use rslaser_io::limits::{ImportLimits, LimitError};
use rslaser_io::svg_import::{SvgImportOptions, import_svg};
use rslaser_model::{Point, Segment};
use serde_json::Value;
use std::path::PathBuf;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../test-fixtures")
}

fn parity_samples_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../parity/samples")
}

fn resolve_dxf_sample(filename: &str) -> Option<PathBuf> {
    let bundled = fixtures_dir().join("files/dxf").join(filename);
    if bundled.is_file() {
        return Some(bundled);
    }
    let local_parity = parity_samples_dir().join(filename);
    if local_parity.is_file() {
        return Some(local_parity);
    }
    // `dxfTemplate.dxf` is a vendor asset intentionally omitted from public git (docs/ASSETS.md).
    if filename == "dxfTemplate.dxf" {
        None
    } else {
        panic!("missing MIT sample DXF {filename} in {}", bundled.display());
    }
}

fn domain_vectors() -> Value {
    let text = std::fs::read_to_string(fixtures_dir().join("domain_vectors.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

#[test]
fn dxf_all_12_parity_samples_faithful_and_modern() {
    let dv = domain_vectors();
    let expected_map = dv["dxf_imports"].as_object().unwrap();
    assert_eq!(expected_map.len(), 12);
    let mut checked = 0usize;

    for (filename, mode_entries) in expected_map {
        let Some(path) = resolve_dxf_sample(filename) else {
            continue;
        };
        checked += 1;
        for (mode_name, mode) in [("faithful", DxfMode::Faithful), ("modern", DxfMode::Modern)] {
            let exp = &mode_entries[mode_name];
            let opts = DxfImportOptions {
                mode,
                units: Some("mm".to_string()),
                ..DxfImportOptions::default()
            };
            let doc = import_dxf(&path, &opts)
                .unwrap_or_else(|e| panic!("{filename} ({mode_name}) failed: {e}"));
            let n_contours: usize = doc.parts.iter().map(|p| p.contours.len()).sum();
            let n_segs: usize = doc
                .parts
                .iter()
                .flat_map(|p| p.contours.iter())
                .map(|c| c.segments.len())
                .sum();
            assert_eq!(
                doc.parts.len(),
                exp["parts_count"].as_u64().unwrap() as usize,
                "{filename} {mode_name} parts"
            );
            assert_eq!(
                n_contours,
                exp["contours_count"].as_u64().unwrap() as usize,
                "{filename} {mode_name} contours"
            );
            assert_eq!(
                n_segs,
                exp["segments_count"].as_u64().unwrap() as usize,
                "{filename} {mode_name} segments"
            );
        }
    }
    assert!(
        checked >= 11,
        "expected at least 11 MIT DXF fixtures, got {checked}"
    );
}

#[test]
fn dxf_helpers_codepage_insunits_malformed_ocs_nurbs_mtext() {
    let (decoded, enc) =
        decode_dxf_codepage(b"0\nSECTION\n9\n$DWGCODEPAGE\n3\nANSI_936\n0\nENDSEC\n");
    assert!(enc.to_ascii_lowercase().contains("gbk") || enc.contains("936"));
    assert!(decoded.contains("$DWGCODEPAGE"));

    assert!((insunits_scale(4) - 1.0).abs() < 1e-12); // mm
    assert!((insunits_scale(1) - 25.4).abs() < 1e-12); // inches

    let pairs = parse_group_pairs_tolerant("bad\nfoo\n0\nLINE\n10\n0.0\n");
    assert!(pairs.iter().any(|(c, v)| *c == 0 && v == "LINE"));

    let (pt, flipped) = ocs_to_wcs_2d(Point::new(5.0, 2.0), [0.0, 0.0, -1.0]);
    assert!(flipped);
    assert!((pt.x + 5.0).abs() < 1e-9);

    let spans = boehm_decompose_nurbs(
        &[
            Point::new(0.0, 0.0),
            Point::new(5.0, 10.0),
            Point::new(10.0, 0.0),
        ],
        &[0.0, 0.0, 0.0, 1.0, 1.0, 1.0],
        &[1.0, 0.7071067811865476, 1.0],
        2,
    );
    assert_eq!(spans.len(), 1);
    assert_eq!(mtext_to_plain("{\\fArial;HELLO}\\PWORLD"), "HELLO\nWORLD");

    // Malformed DXF should recover cleanly instead of panicking.
    let bad = b"0\nSECTION\n2\nENTITIES\nXYZ\nGARBAGE\n0\nENDSEC\n0\nEOF\n";
    let _ = import_dxf_bytes(bad, &DxfImportOptions::default()).unwrap();
}

#[test]
fn dxf_expansion_limits_reject_bomb() {
    let lim = ImportLimits {
        max_input_bytes: 16,
        max_insert_depth: 2,
        ..ImportLimits::default()
    };
    assert_eq!(
        lim.check_bytes(32),
        Err(LimitError::InputTooLarge { got: 32, max: 16 })
    );
    assert_eq!(
        lim.check_depth(3),
        Err(LimitError::MaxDepth { got: 3, max: 2 })
    );
}

#[test]
fn svg_import_preserves_circle_arcs_and_skips_hidden() {
    let dv = domain_vectors();
    let exp = &dv["svg_import"];
    let doc = import_svg(
        &fixtures_dir().join("files/sample.svg"),
        &SvgImportOptions::default(),
    )
    .unwrap();
    assert_eq!(
        doc.parts.len(),
        exp["parts_count"].as_u64().unwrap() as usize
    );
    let has_arc = doc
        .parts
        .iter()
        .flat_map(|p| p.contours.iter())
        .flat_map(|c| c.segments.iter())
        .any(Segment::is_arc);
    assert!(
        has_arc,
        "SVG <circle> must preserve exact circular arc geometry"
    );
}

#[test]
fn gcode_sample_roundtrip_matches_domain_vectors() {
    let dv = domain_vectors();
    let exp = &dv["gcode_io"];
    let raw = std::fs::read_to_string(fixtures_dir().join("files/sample.gcode")).unwrap();
    assert_eq!(raw, exp["gcode_text"].as_str().unwrap());

    let doc = parse_gcode(&raw).unwrap();
    let re_exp = &exp["reimported"];
    assert_eq!(
        doc.parts.len(),
        re_exp["parts_count"].as_u64().unwrap() as usize
    );
    let n_segs: usize = doc
        .parts
        .iter()
        .flat_map(|p| p.contours.iter())
        .map(|c| c.segments.len())
        .sum();
    assert_eq!(n_segs, re_exp["segments_count"].as_u64().unwrap() as usize);

    let exported = document_to_gcode(&doc);
    assert!(exported.contains("G0") && exported.contains("G01") && exported.contains("G03"));
}
