//! Integration tests for `rslaser-nest`: rectangular & irregular remnant-with-hole packing,
//! part-in-part nesting, rotation/mirror constraints, skeleton scrap lines, and `sample.nestproj`.

use rslaser_model::{Contour, Craft, Line, Part, Point, Segment};
use rslaser_nest::apply::apply_nest_result;
use rslaser_nest::fft_engine::nest_fft_blf;
use rslaser_nest::jagua_engine::nest_jagua;
use rslaser_nest::model::{NestJob, NestOptions, NestPart, NestSheet};
use rslaser_nest::project::{dumps_nestproj, loads_nestproj};
use rslaser_nest::shapes::recognize_shapes;
use rslaser_nest::skeleton::{classify_remnants, skeleton_cut_lines};
use serde_json::Value;
use std::path::PathBuf;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../test-fixtures")
}

fn rect(x0: f64, y0: f64, x1: f64, y1: f64) -> Contour {
    Contour::new(
        vec![
            Segment::Line(Line::new(Point::new(x0, y0), Point::new(x1, y0))),
            Segment::Line(Line::new(Point::new(x1, y0), Point::new(x1, y1))),
            Segment::Line(Line::new(Point::new(x1, y1), Point::new(x0, y1))),
            Segment::Line(Line::new(Point::new(x0, y1), Point::new(x0, y0))),
        ],
        true,
    )
}

#[test]
fn nest_recognizes_part_and_interior_hole() {
    let outer = rect(0.0, 0.0, 100.0, 100.0);
    let inner = rect(25.0, 25.0, 75.0, 75.0);
    let shapes = recognize_shapes(&[outer, inner]);
    assert_eq!(shapes.len(), 1);
    assert_eq!(shapes[0].holes.len(), 1);
    assert!((shapes[0].area - 7500.0).abs() < 1e-6);
}

#[test]
fn nest_jagua_irregular_remnant_with_hole_and_part_in_part() {
    let frame_part = NestPart {
        id: 1,
        name: "frame".into(),
        parts: vec![Part::new(
            "frame",
            vec![rect(0.0, 0.0, 120.0, 120.0), rect(20.0, 20.0, 100.0, 100.0)],
            Craft::default(),
        )],
        quantity: 1,
        allow_mirror: false,
        rotations_deg: vec![0.0],
        allow_in_hole: false,
    };
    let small_part = NestPart {
        id: 2,
        name: "plug".into(),
        parts: vec![Part::new(
            "plug",
            vec![rect(0.0, 0.0, 40.0, 40.0)],
            Craft::default(),
        )],
        quantity: 1,
        allow_mirror: true,
        rotations_deg: vec![0.0, 90.0],
        allow_in_hole: true,
    };
    let remnant_sheet = NestSheet {
        id: 0,
        name: "Remnant".into(),
        width: 300.0,
        height: 200.0,
        quantity: 1,
        boundary: Some(rect(0.0, 0.0, 300.0, 200.0)),
        holes: vec![rect(180.0, 50.0, 260.0, 150.0)],
    };
    let opts = NestOptions {
        allow_part_in_part: true,
        ..NestOptions::default()
    };
    let res = nest_jagua(
        &[frame_part.clone(), small_part.clone()],
        &[remnant_sheet.clone()],
        &opts,
    )
    .unwrap();
    assert_eq!(res.placed.get(&1).copied(), Some(1));
    assert_eq!(res.placed.get(&2).copied(), Some(1));

    let lines = skeleton_cut_lines(
        &remnant_sheet,
        &res.layouts[0],
        &[frame_part.clone(), small_part.clone()],
        5.0,
    );
    assert!(!lines.is_empty());
    let remnants = classify_remnants(
        &remnant_sheet,
        &res.layouts[0],
        &[frame_part, small_part],
        100.0,
    );
    assert!(!remnants.is_empty());
}

#[test]
fn nest_fft_blf_respects_rotation_and_mirror_constraints() {
    let p = NestPart {
        id: 1,
        name: "bar".into(),
        parts: vec![Part::new(
            "bar",
            vec![rect(0.0, 0.0, 80.0, 20.0)],
            Craft::default(),
        )],
        quantity: 4,
        allow_mirror: false,
        rotations_deg: vec![0.0],
        allow_in_hole: false,
    };
    let s = NestSheet {
        id: 0,
        name: "S0".into(),
        width: 200.0,
        height: 100.0,
        quantity: 1,
        boundary: None,
        holes: Vec::new(),
    };
    let res = nest_fft_blf(&[p.clone()], &[s.clone()], &NestOptions::default(), 2.0).unwrap();
    assert!(res.placed.get(&1).copied().unwrap_or(0) >= 2);
    for pl in &res.layouts[0].placements {
        assert!(!pl.mirrored);
        assert!((pl.angle_deg - 0.0).abs() < 1e-9);
    }
    let job = NestJob {
        parts: vec![p],
        sheets: vec![s],
        result: res.clone(),
    };
    let doc = apply_nest_result(&job, &res);
    assert!(!doc.parts.is_empty());
}

#[test]
fn nestproj_sample_byte_identical_roundtrip() {
    let dv: Value = serde_json::from_str(
        &std::fs::read_to_string(fixtures_dir().join("domain_vectors.json")).unwrap(),
    )
    .unwrap();
    let raw = std::fs::read(fixtures_dir().join("files/sample.nestproj")).unwrap();
    assert_eq!(
        raw.len(),
        dv["nestproj"]["bytes"].as_u64().unwrap() as usize
    );

    let job = loads_nestproj(&raw).unwrap();
    assert_eq!(
        job.parts.len(),
        dv["nestproj"]["roundtrip_parts"].as_u64().unwrap() as usize
    );
    let rt = dumps_nestproj(&job).unwrap();
    assert_eq!(rt, raw, "sample.nestproj must round-trip byte-identically");
}
