use proptest::prelude::*;
use rslaser_model::{Point, py312_fsum};
use rslaser_toolpath::{
    CutArc, CutBlock, CutLine, CutMove, CutSpline, Delay, Follow, Io, LaserOn, LayerChange, Marker,
    MotionItem, Pierce, Rapid, ToolpathPlan, path_points,
};
use std::f64::consts::PI;

#[test]
fn all_twelve_motion_item_variants_and_cut_line_alias() {
    let items: Vec<MotionItem> = vec![
        MotionItem::Rapid(Rapid {
            start: Point::new(0.0, 0.0),
            end: Point::new(10.0, 0.0),
            lift: true,
        }),
        MotionItem::Follow(Follow { enable: true }),
        MotionItem::LayerChange(LayerChange { layer: 2 }),
        MotionItem::Pierce(Pierce {
            point: Point::new(10.0, 0.0),
            layer: 2,
            time_s: 0.2,
            stages: Vec::new(),
        }),
        MotionItem::LaserOn(LaserOn { layer: 2 }),
        MotionItem::Delay(Delay { seconds: 0.05 }),
        MotionItem::Io(Io {
            port: 3,
            value: true,
        }),
        MotionItem::CutMove(CutLine {
            start: Point::new(10.0, 0.0),
            end: Point::new(20.0, 0.0),
            feed: 100.0,
            layer: 2,
            laser: true,
        }),
        MotionItem::CutArc(CutArc {
            start: Point::new(20.0, 0.0),
            end: Point::new(10.0, 0.0),
            center: Point::new(15.0, 0.0),
            ccw: true,
            feed: 80.0,
            layer: 2,
            laser: true,
        }),
        MotionItem::CutSpline(CutSpline {
            ctrl: vec![
                Point::new(10.0, 0.0),
                Point::new(12.0, 5.0),
                Point::new(18.0, 5.0),
                Point::new(20.0, 0.0),
            ],
            knots: vec![0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0],
            sampled: vec![
                Point::new(10.0, 0.0),
                Point::new(15.0, 3.75),
                Point::new(20.0, 0.0),
            ],
            feed: 60.0,
            layer: 2,
            laser: true,
        }),
        MotionItem::LaserOff,
        MotionItem::Marker(Marker {
            kind: "contour_end".into(),
            part: 0,
            contour: 0,
            info: None,
        }),
    ];

    assert_eq!(items.iter().filter(|m| m.is_move()).count(), 4);
    assert_eq!(items.len(), 12);

    // JSON serde round-trip
    let json = serde_json::to_string(&items).unwrap();
    let back: Vec<MotionItem> = serde_json::from_str(&json).unwrap();
    assert_eq!(back, items);
}

#[test]
fn cut_block_and_toolpath_plan_metrics_use_py312_fsum() {
    let block1 = CutBlock::new(
        0,
        0,
        1,
        (0..10)
            .map(|_| {
                MotionItem::CutMove(CutMove::new(
                    Point::new(0.0, 0.0),
                    Point::new(0.1, 0.0),
                    50.0,
                    1,
                    true,
                ))
            })
            .collect(),
    );
    assert_eq!(
        block1.cut_length().to_bits(),
        py312_fsum(vec![0.1; 10]).to_bits()
    );
    assert_eq!(block1.cut_length().to_bits(), 1.0_f64.to_bits());

    let block2 = CutBlock::new(
        1,
        0,
        2,
        vec![
            MotionItem::Rapid(Rapid::new(Point::new(0.0, 0.0), Point::new(3.0, 4.0), true)),
            MotionItem::CutArc(CutArc {
                start: Point::new(10.0, 0.0),
                end: Point::new(0.0, 0.0),
                center: Point::new(5.0, 0.0),
                ccw: true,
                feed: 50.0,
                layer: 2,
                laser: true,
            }),
        ],
    );
    assert!((block2.rapid_length() - 5.0).abs() < 1e-12);
    assert!((block2.cut_length() - 5.0 * PI).abs() < 1e-12);

    let plan = ToolpathPlan::from_blocks(vec![block1, block2]);
    assert_eq!(plan.len(), 12);
    assert!((plan.total_rapid_length() - 5.0).abs() < 1e-12);
    assert!((plan.total_cut_length() - (1.0 + 5.0 * PI)).abs() < 1e-12);
    assert_eq!(plan.block_count(), 2);
}

#[test]
fn path_points_emits_expected_flags_for_moves() {
    let items = vec![
        MotionItem::Rapid(Rapid::new(
            Point::new(0.0, 0.0),
            Point::new(10.0, 0.0),
            true,
        )),
        MotionItem::CutMove(CutMove::new(
            Point::new(10.0, 0.0),
            Point::new(20.0, 0.0),
            100.0,
            1,
            true,
        )),
        MotionItem::CutMove(CutMove::new(
            Point::new(20.0, 0.0),
            Point::new(21.0, 0.0),
            100.0,
            1,
            false,
        )),
        MotionItem::CutArc(CutArc {
            start: Point::new(21.0, 0.0),
            end: Point::new(25.0, 0.0),
            center: Point::new(23.0, 0.0),
            ccw: true,
            feed: 80.0,
            layer: 1,
            laser: true,
        }),
        MotionItem::CutSpline(CutSpline {
            ctrl: vec![Point::new(25.0, 0.0), Point::new(30.0, 5.0)],
            knots: vec![0.0, 0.0, 1.0, 1.0],
            sampled: vec![
                Point::new(25.0, 0.0),
                Point::new(27.5, 2.5),
                Point::new(30.0, 5.0),
            ],
            feed: 60.0,
            layer: 1,
            laser: true,
        }),
        MotionItem::LaserOff,
    ];
    let pts = path_points(&items, 0.5);
    assert_eq!(pts[0], (10.0, 0.0, false));
    assert_eq!(pts[1], (20.0, 0.0, true));
    assert_eq!(pts[2], (21.0, 0.0, false));
    assert!(pts.len() > 8);
    assert_eq!(pts.last().copied(), Some((30.0, 5.0, true)));
}

proptest! {
    #[test]
    fn prop_rapid_and_cut_lengths_non_negative(x0 in -1e3_f64..1e3, y0 in -1e3_f64..1e3, x1 in -1e3_f64..1e3, y1 in -1e3_f64..1e3) {
        let m = MotionItem::CutMove(CutMove::new(Point::new(x0, y0), Point::new(x1, y1), 100.0, 1, true));
        let b = CutBlock::new(0, 0, 1, vec![m]);
        prop_assert!(b.cut_length() >= 0.0);
        prop_assert_eq!(b.rapid_length(), 0.0);
    }
}
