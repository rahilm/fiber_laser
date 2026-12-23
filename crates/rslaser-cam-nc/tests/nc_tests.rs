//! Integration tests for NC compilation (`PackedWire` RLE identity, serial vs `rayon`
//! bit-identical compile, `.enc` offline export, and breakpoint resume with re-pierce).

use indexmap::IndexMap;
use rslaser_cam_nc::cam::CamParams;
use rslaser_cam_nc::nc::{
    Machine, PackedWire, ProcessConfig, ResumePoint, compile_from_resume, compile_job,
    compile_job_parallel,
};
use rslaser_model::{Arc, Contour, Craft, Document, LayerParams, Line, Part, Point, Segment};

fn sample_doc() -> Document {
    let sq = Contour::new(
        vec![
            Segment::Line(Line::new(Point::new(0.0, 0.0), Point::new(50.0, 0.0))),
            Segment::Line(Line::new(Point::new(50.0, 0.0), Point::new(50.0, 30.0))),
            Segment::Line(Line::new(Point::new(50.0, 30.0), Point::new(0.0, 30.0))),
            Segment::Line(Line::new(Point::new(0.0, 30.0), Point::new(0.0, 0.0))),
        ],
        true,
    );
    let hole = Contour::new(
        vec![Segment::Arc(Arc::new(
            Point::new(31.0, 15.0),
            Point::new(31.0, 15.0),
            Point::new(25.0, 15.0),
            true,
        ))],
        true,
    );
    let mut layers = IndexMap::new();
    layers.insert(1, LayerParams::new(1));
    Document::new(
        vec![Part::new("p0", vec![sq, hole], Craft::default())],
        layers,
    )
}

#[test]
fn nc_packed_wire_rle_frame_identity() {
    let raw = vec![
        vec![3000u32, 10, 20],
        vec![3000u32, 10, 20],
        vec![3000u32, 10, 20],
        vec![3001u32],
        vec![3000u32, 5, 0],
        vec![3000u32, 5, 0],
    ];
    let packed = PackedWire::encode(&raw);
    assert_eq!(packed.len(), raw.len());
    assert_eq!(packed.decode(), raw);
    assert_eq!(packed.frame_slice(2, 5), raw[2..5].to_vec());
}

#[test]
fn nc_serial_and_rayon_parallel_compile_bit_identical() {
    let doc = sample_doc();
    let cam = CamParams::default();
    let machine = Machine {
        pulses_per_mm_x: 100.0,
        pulses_per_mm_y: 100.0,
        smooth: false,
        ..Machine::default()
    };
    let proc_cfg = ProcessConfig::default();

    let serial = compile_job(&doc, &cam, &machine, &proc_cfg, false).unwrap();
    let parallel = compile_job_parallel(&doc, &cam, &machine, &proc_cfg, false).unwrap();

    assert_eq!(
        serial.wire, parallel.wire,
        "serial vs rayon wire must match frame-for-frame"
    );
    assert_eq!(serial.starts, parallel.starts);
    assert_eq!(
        serial.pulse_carry[0].to_bits(),
        parallel.pulse_carry[0].to_bits()
    );
    assert_eq!(
        serial.pulse_carry[1].to_bits(),
        parallel.pulse_carry[1].to_bits()
    );
    assert_eq!(
        serial.estimate_total_s.to_bits(),
        parallel.estimate_total_s.to_bits()
    );
}

#[test]
fn nc_breakpoint_resume_with_repierce() {
    let doc = sample_doc();
    let cam = CamParams::default();
    let machine = Machine::default();
    let proc_cfg = ProcessConfig {
        enabled: true,
        zf_type: 1,
        ..ProcessConfig::default()
    };
    let resume = ResumePoint {
        part_index: 0,
        contour_index: 0,
        arc_length_mm: 25.0,
        repierce: true,
    };
    let job = compile_from_resume(&doc, &resume, &cam, &machine, &proc_cfg).unwrap();
    assert!(!job.wire.is_empty());
    assert!(job.laser_on_length_mm > 0.0);
}
