//! Extended integration tests covering irregular remnant holes, part-in-part nesting,
//! spacing/containment invariants, mirror arc-winding preservation, skeleton cut-up
//! clearance, remnant separation cuts, and GBK `.nestproj` round-trips.

use rslaser_geom::point_in_polygon;
use rslaser_model::{Arc, Contour, CoolPoint, Craft, Line, Part, Point, Segment};
use rslaser_nest::apply::apply_nest_result;
use rslaser_nest::fft_engine::nest_fft_blf;
use rslaser_nest::jagua_engine::nest_jagua;
use rslaser_nest::model::{
    NestJob, NestOptions, NestPart, NestResult, NestSheet, Placement, SheetLayout,
};
use rslaser_nest::project::{dumps_nestproj, load_nestproj, loads_nestproj, save_nestproj};
use rslaser_nest::shapes::{recognize_shapes, transform_part};
use rslaser_nest::skeleton::{
    classify_remnants, classify_remnants_by_dims, remnant_separation_lines, skeleton_cut_lines,
};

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

fn poly(pts: &[(f64, f64)]) -> Contour {
    let mut segs = Vec::with_capacity(pts.len());
    for i in 0..pts.len() {
        let a = pts[i];
        let b = pts[(i + 1) % pts.len()];
        segs.push(Segment::Line(Line::new(
            Point::new(a.0, a.1),
            Point::new(b.0, b.1),
        )));
    }
    Contour::new(segs, true)
}

#[test]
fn recognize_shapes_nested_island_in_hole() {
    let outer = rect(0.0, 0.0, 200.0, 200.0);
    let hole = rect(20.0, 20.0, 180.0, 180.0);
    let island = rect(60.0, 60.0, 140.0, 140.0);
    let shapes = recognize_shapes(&[island, hole, outer]);
    assert_eq!(
        shapes.len(),
        2,
        "outer + island inside hole should be 2 shapes"
    );
    assert_eq!(shapes[0].holes.len(), 1);
    assert!((shapes[0].area - (40000.0 - 25600.0)).abs() < 1e-6);
    assert_eq!(shapes[1].holes.len(), 0);
    assert!((shapes[1].area - 6400.0).abs() < 1e-6);
}

#[test]
fn jagua_l_shaped_remnant_with_hole_excludes_defect_and_nests_in_hole() {
    // L-shaped remnant: [0,0]->[320,0]->[320,140]->[180,140]->[180,220]->[0,220]
    let l_boundary = poly(&[
        (0.0, 0.0),
        (320.0, 0.0),
        (320.0, 140.0),
        (180.0, 140.0),
        (180.0, 220.0),
        (0.0, 220.0),
    ]);
    let defect_hole = rect(210.0, 30.0, 280.0, 110.0);
    let remnant = NestSheet {
        id: 7,
        name: "L-Remnant".into(),
        width: 320.0,
        height: 220.0,
        quantity: 1,
        boundary: Some(l_boundary.clone()),
        holes: vec![defect_hole.clone()],
    };
    let frame = NestPart {
        id: 10,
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
    let plug = NestPart {
        id: 20,
        name: "plug".into(),
        parts: vec![Part::new(
            "plug",
            vec![rect(0.0, 0.0, 35.0, 35.0)],
            Craft::default(),
        )],
        quantity: 1,
        allow_mirror: false,
        rotations_deg: vec![0.0, 90.0],
        allow_in_hole: true,
    };
    let opts = NestOptions {
        spacing_mm: 2.0,
        margin_mm: 5.0,
        rotation_step_deg: 90.0,
        allow_part_in_part: true,
        time_limit_s: 3.0,
    };
    let res = nest_jagua(&[frame.clone(), plug.clone()], &[remnant.clone()], &opts).unwrap();
    assert_eq!(res.placed.get(&10).copied(), Some(1));
    assert_eq!(res.placed.get(&20).copied(), Some(1));

    let lay = &res.layouts[0];
    let outer_ring = l_boundary.points(0.1);
    let defect_ring = defect_hole.points(0.1);

    let mut frame_hole_ring = Vec::new();
    let mut plug_center = Point::origin();

    for pl in &lay.placements {
        if pl.part_id == 10 {
            let tf = transform_part(&frame.parts[0], pl);
            for p in tf.contours[0].points(0.1) {
                assert!(
                    point_in_polygon(p, &outer_ring),
                    "frame vertex outside remnant: {p:?}"
                );
                assert!(
                    !point_in_polygon(p, &defect_ring),
                    "frame vertex inside defect hole: {p:?}"
                );
            }
            frame_hole_ring = tf.contours[1].points(0.1);
        } else if pl.part_id == 20 {
            let tp = transform_part(&plug.parts[0], pl);
            let bb = tp.bbox();
            plug_center = bb.center();
            for p in tp.contours[0].points(0.1) {
                assert!(
                    point_in_polygon(p, &outer_ring),
                    "plug vertex outside remnant: {p:?}"
                );
                assert!(
                    !point_in_polygon(p, &defect_ring),
                    "plug vertex inside defect hole: {p:?}"
                );
            }
        }
    }
    assert!(
        point_in_polygon(plug_center, &frame_hole_ring),
        "expected plug center {plug_center:?} to be nested inside frame hole"
    );

    let sep = remnant_separation_lines(&remnant, lay, &[frame.clone(), plug.clone()], 50.0, 0.2);
    assert!(
        !sep.is_empty(),
        "expected remnant separation cut line for free right strip"
    );

    let by_dims = classify_remnants_by_dims(&remnant, lay, &[frame, plug], 40.0, 40.0);
    assert!(by_dims.iter().any(|r| r.reusable));
}

#[test]
fn jagua_multi_sheet_overflow_and_empty_edge_cases() {
    let part = NestPart {
        id: 1,
        name: "tile".into(),
        parts: vec![Part::new(
            "tile",
            vec![rect(0.0, 0.0, 60.0, 60.0)],
            Craft::default(),
        )],
        quantity: 4,
        allow_mirror: false,
        rotations_deg: vec![0.0],
        allow_in_hole: false,
    };
    let sheet = NestSheet {
        id: 0,
        name: "small".into(),
        width: 100.0,
        height: 100.0,
        quantity: 4,
        boundary: None,
        holes: Vec::new(),
    };
    let opts = NestOptions {
        spacing_mm: 2.0,
        margin_mm: 5.0,
        rotation_step_deg: 90.0,
        allow_part_in_part: false,
        time_limit_s: 3.0,
    };
    let res = nest_jagua(&[part], &[sheet.clone()], &opts).unwrap();
    assert_eq!(res.placed.get(&1).copied(), Some(4));
    assert_eq!(res.layouts.len(), 4);

    // Empty parts
    let empty_res = nest_jagua(&[], &[sheet], &opts).unwrap();
    assert!(empty_res.layouts.is_empty());
}

#[test]
fn fft_part_in_part_and_skeleton_cut_clearance() {
    let frame = NestPart {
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
    let plug = NestPart {
        id: 2,
        name: "plug".into(),
        parts: vec![Part::new(
            "plug",
            vec![rect(0.0, 0.0, 30.0, 30.0)],
            Craft::default(),
        )],
        quantity: 1,
        allow_mirror: false,
        rotations_deg: vec![0.0],
        allow_in_hole: true,
    };
    let sheet = NestSheet {
        id: 0,
        name: "S0".into(),
        width: 240.0,
        height: 160.0,
        quantity: 1,
        boundary: None,
        holes: Vec::new(),
    };
    let opts = NestOptions {
        spacing_mm: 2.0,
        margin_mm: 5.0,
        rotation_step_deg: 90.0,
        allow_part_in_part: true,
        time_limit_s: 3.0,
    };
    let res = nest_fft_blf(&[frame.clone(), plug.clone()], &[sheet.clone()], &opts, 2.0).unwrap();
    assert_eq!(res.placed.get(&1).copied(), Some(1));
    assert_eq!(res.placed.get(&2).copied(), Some(1));

    let lay = &res.layouts[0];
    let frame_outer = lay
        .placements
        .iter()
        .find(|p| p.part_id == 1)
        .map(|pl| transform_part(&frame.parts[0], pl).contours[0].points(0.1))
        .unwrap();
    let lines = skeleton_cut_lines(&sheet, lay, &[frame.clone(), plug.clone()], 20.0);
    assert!(!lines.is_empty());
    for l in &lines {
        let mid = Point::new(0.5 * (l.start.x + l.end.x), 0.5 * (l.start.y + l.end.y));
        assert!(
            !point_in_polygon(mid, &frame_outer),
            "scrap line midpoint {mid:?} must not cut through placed frame"
        );
    }

    let rems = classify_remnants(&sheet, lay, &[frame, plug], 1000.0);
    assert!(!rems.is_empty());
    assert!(rems.iter().any(|r| r.reusable));
}

#[test]
fn apply_mirror_flips_arc_ccw_and_keeps_arc_length_cool_point() {
    let arc = Arc::new(
        Point::new(10.0, 0.0),
        Point::new(0.0, 10.0),
        Point::new(0.0, 0.0),
        true,
    );
    let mut craft = Craft::default();
    craft.cool_points = vec![
        CoolPoint::ArcLength(5.0),
        CoolPoint::Point(Point::new(10.0, 0.0)),
    ];
    let p = Part::new(
        "arc_part",
        vec![Contour::new(vec![Segment::Arc(arc)], false)],
        craft,
    );
    let pl = Placement {
        part_id: 1,
        x: 50.0,
        y: 20.0,
        angle_deg: 0.0,
        mirrored: true,
    };
    let tp = transform_part(&p, &pl);
    let ta = tp.contours[0].segments[0].as_arc().unwrap();
    assert!(
        !ta.ccw,
        "mirroring must flip Arc::ccw so the drawn curve mirrors properly"
    );
    assert!((ta.start.x - 40.0).abs() < 1e-9);
    assert!((ta.start.y - 20.0).abs() < 1e-9);
    assert!((ta.end.x - 50.0).abs() < 1e-9);
    assert!((ta.end.y - 30.0).abs() < 1e-9);
    assert_eq!(tp.craft.cool_points[0], CoolPoint::ArcLength(5.0));
    assert_eq!(
        tp.craft.cool_points[1],
        CoolPoint::Point(Point::new(40.0, 20.0))
    );

    let job = NestJob {
        parts: vec![NestPart {
            id: 1,
            name: "arc_part".into(),
            parts: vec![p],
            quantity: 1,
            allow_mirror: true,
            rotations_deg: vec![0.0],
            allow_in_hole: false,
        }],
        sheets: vec![
            NestSheet {
                id: 0,
                name: "S0".into(),
                width: 100.0,
                height: 100.0,
                quantity: 1,
                boundary: None,
                holes: Vec::new(),
            },
            NestSheet {
                id: 1,
                name: "S1".into(),
                width: 100.0,
                height: 100.0,
                quantity: 1,
                boundary: None,
                holes: Vec::new(),
            },
        ],
        result: NestResult::default(),
    };
    let res = NestResult {
        layouts: vec![
            SheetLayout {
                sheet_id: 0,
                placements: vec![pl],
                utilization: 0.1,
            },
            SheetLayout {
                sheet_id: 1,
                placements: vec![pl],
                utilization: 0.1,
            },
        ],
        placed: [(1, 2)].into_iter().collect(),
    };
    let doc = apply_nest_result(&job, &res);
    assert_eq!(doc.parts.len(), 2);
    let b0 = doc.parts[0].bbox();
    let b1 = doc.parts[1].bbox();
    assert!(
        ((b1.min.x - b0.min.x) - 150.0).abs() < 1e-6,
        "second sheet offset must be width + 50 gap"
    );
}

#[test]
fn nestproj_gbk_chinese_and_remnant_roundtrip() {
    let part = NestPart {
        id: 1,
        name: "支架零件".into(),
        parts: vec![Part::new(
            "支架零件",
            vec![rect(0.0, 0.0, 40.0, 25.0)],
            Craft::default(),
        )],
        quantity: 2,
        allow_mirror: false,
        rotations_deg: vec![0.0, 90.0, 180.0, 270.0],
        allow_in_hole: false,
    };
    let remnant = NestSheet {
        id: 2,
        name: "余料板".into(),
        width: 300.0,
        height: 200.0,
        quantity: 1,
        boundary: Some(rect(0.0, 0.0, 300.0, 200.0)),
        holes: vec![rect(100.0, 50.0, 160.0, 110.0)],
    };
    let std_sheet = NestSheet {
        id: 0,
        name: "Rect Sheet".into(),
        width: 1000.0,
        height: 500.0,
        quantity: 10_000,
        boundary: None,
        holes: Vec::new(),
    };
    let job = NestJob {
        parts: vec![part],
        sheets: vec![std_sheet, remnant],
        result: NestResult {
            layouts: vec![SheetLayout {
                sheet_id: 2,
                placements: vec![Placement {
                    part_id: 1,
                    x: 15.0,
                    y: 20.0,
                    angle_deg: 0.0,
                    mirrored: false,
                }],
                utilization: 0.0,
            }],
            placed: [(1, 1)].into_iter().collect(),
        },
    };
    let bytes = dumps_nestproj(&job).unwrap();
    let rt = loads_nestproj(&bytes).unwrap();
    assert_eq!(rt.parts[0].name, "支架零件");
    assert_eq!(rt.sheets[1].name, "余料板");
    assert!(rt.sheets[1].boundary.is_some());
    assert_eq!(rt.sheets[1].holes.len(), 1);
    assert_eq!(rt.result.placed.get(&1).copied(), Some(1));

    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("test.nestproj");
    save_nestproj(&p, &job).unwrap();
    let loaded = load_nestproj(&p).unwrap();
    assert_eq!(loaded.parts[0].name, "支架零件");
}
