//! Integration tests for upgraded `rslaser-nest` capabilities:
//! - Disjoint multi-piece solids in `jagua_engine`
//! - `nest_with_control` (`Jagua` & `FftBlf`, gravity, grain lock, common-line/kerf, priority,
//!   `max_quantity`, `unplaced`, cancellation, progress callback)
//! - Skeleton `"gaps"` mode and `remnant_rings` separation polygons
//! - Single-sheet `apply_nest_sheet` resolving `layout.sheet_id` and merging `part_extras`

use rslaser_model::{Contour, Craft, Line, Part, Point, Segment};
use rslaser_nest::apply::apply_nest_sheet;
use rslaser_nest::model::{
    GrainAxis, NestEngineKind, NestExecutionConfig, NestGravity, NestJob, NestOptions, NestPart,
    NestSheet, Placement, ScrapCutMode, SheetLayout,
};
use rslaser_nest::nest_with_control;
use rslaser_nest::shapes::{contour_ring, point_in_ring};
use rslaser_nest::skeleton::{gap_positions, remnant_rings, skeleton_gap_cut_lines};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::atomic::AtomicBool;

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
fn jagua_disjoint_multi_piece_solid_prevents_overlap_on_secondary_piece() {
    // Part 1 consists of TWO disjoint 40x40 squares separated by a 60 mm horizontal gap:
    // piece A: [0..40, 0..40], piece B: [100..140, 0..40].
    // Previously jagua_engine dropped piece B, allowing Part 2 to land directly on piece B!
    let twin = NestPart {
        id: 1,
        name: "TwinSolid".into(),
        parts: vec![Part::new(
            "TwinSolid",
            vec![rect(0.0, 0.0, 40.0, 40.0), rect(100.0, 0.0, 140.0, 40.0)],
            Craft::default(),
        )],
        quantity: 1,
        allow_mirror: false,
        rotations_deg: vec![0.0],
        allow_in_hole: false,
    };
    let blocker = NestPart {
        id: 2,
        name: "Block".into(),
        parts: vec![Part::new(
            "Block",
            vec![rect(0.0, 0.0, 35.0, 35.0)],
            Craft::default(),
        )],
        quantity: 2,
        allow_mirror: false,
        rotations_deg: vec![0.0],
        allow_in_hole: false,
    };
    let sheet = NestSheet {
        id: 1,
        name: "Sheet".into(),
        width: 220.0,
        height: 120.0,
        quantity: 1,
        boundary: None,
        holes: Vec::new(),
    };
    let cfg = NestExecutionConfig {
        engine: NestEngineKind::Jagua,
        options: NestOptions {
            spacing_mm: 2.0,
            margin_mm: 5.0,
            rotation_step_deg: 90.0,
            allow_part_in_part: false,
            time_limit_s: 3.0,
        },
        ..NestExecutionConfig::default()
    };
    let rep = nest_with_control(&[twin.clone(), blocker.clone()], &[sheet], &cfg, None, None)
        .expect("nest twin solid");
    assert_eq!(rep.result.placed.get(&1).copied(), Some(1));
    assert_eq!(rep.result.placed.get(&2).copied(), Some(2));

    let lay = &rep.result.layouts[0];
    let twin_pl = lay.placements.iter().find(|p| p.part_id == 1).unwrap();
    let piece_b_ring = contour_ring(&rect(100.0, 0.0, 140.0, 40.0), 0.5)
        .into_iter()
        .map(|xy| {
            let p = twin_pl.apply(Point::new(xy[0], xy[1]));
            [p.x, p.y]
        })
        .collect::<Vec<_>>();
    let block_ring_local = contour_ring(&rect(0.0, 0.0, 35.0, 35.0), 0.5);

    for bl_pl in lay.placements.iter().filter(|p| p.part_id == 2) {
        let b_ring: Vec<[f64; 2]> = block_ring_local
            .iter()
            .map(|xy| {
                let p = bl_pl.apply(Point::new(xy[0], xy[1]));
                [p.x, p.y]
            })
            .collect();
        let center = [
            b_ring.iter().map(|p| p[0]).sum::<f64>() / b_ring.len() as f64,
            b_ring.iter().map(|p| p[1]).sum::<f64>() / b_ring.len() as f64,
        ];
        assert!(
            !point_in_ring(center, &piece_b_ring),
            "Block landed on secondary disjoint piece B of TwinSolid!"
        );
        for pt in &b_ring {
            assert!(
                !point_in_ring(*pt, &piece_b_ring),
                "Block corner {pt:?} overlapped secondary disjoint piece B"
            );
        }
    }
}

#[test]
fn nest_with_control_supports_both_engines_priority_max_qty_unplaced_cancel_and_grain() {
    let p_high = NestPart {
        id: 1,
        name: "HighPrio".into(),
        parts: vec![Part::new(
            "HighPrio",
            vec![rect(0.0, 0.0, 100.0, 40.0)],
            Craft::default(),
        )],
        quantity: 1,
        allow_mirror: false,
        rotations_deg: vec![0.0, 90.0, 180.0, 270.0],
        allow_in_hole: false,
    };
    let p_too_big = NestPart {
        id: 2,
        name: "TooBig".into(),
        parts: vec![Part::new(
            "TooBig",
            vec![rect(0.0, 0.0, 900.0, 900.0)],
            Craft::default(),
        )],
        quantity: 2,
        allow_mirror: false,
        rotations_deg: vec![0.0],
        allow_in_hole: false,
    };
    let sheet = NestSheet {
        id: 10,
        name: "S10".into(),
        width: 240.0,
        height: 160.0,
        quantity: 1,
        boundary: None,
        holes: Vec::new(),
    };

    let mut progress_events = 0usize;
    let mut cfg = NestExecutionConfig {
        engine: NestEngineKind::Jagua,
        options: NestOptions {
            spacing_mm: 5.0,
            margin_mm: 5.0,
            rotation_step_deg: 90.0,
            allow_part_in_part: false,
            time_limit_s: 2.0,
        },
        gravity: NestGravity::Auto,
        grain_lock: true,
        grain_axis: GrainAxis::X,
        common_line: true,
        kerf_mm: 0.2,
        priority: BTreeMap::from([(1, 10)]),
        max_quantity: BTreeMap::from([(1, 3)]),
        scrap_cut: ScrapCutMode::Gaps,
        scrap_pitch_mm: 60.0,
        scrap_clearance_mm: 0.5,
        scrap_min_length_mm: 5.0,
        remnant_cut: true,
        remnant_min_width_mm: 30.0,
        cell_mm: 2.0,
    };

    let mut on_prog = |_p| {
        progress_events += 1;
    };
    let rep = nest_with_control(
        &[p_high.clone(), p_too_big.clone()],
        &[sheet.clone()],
        &cfg,
        None,
        Some(&mut on_prog),
    )
    .expect("jagua controlled run");
    assert!(progress_events >= 2);
    assert!(rep.result.placed.get(&1).copied().unwrap_or(0) >= 2);
    assert_eq!(rep.unplaced.get(&2).copied(), Some(2));
    assert!(rep.cut_length_mm > 0.0);
    assert!(rep.pierces >= 2);
    for pl in &rep.result.layouts[0].placements {
        if pl.part_id == 1 {
            assert!(
                pl.angle_deg.abs() < 1e-4 || (pl.angle_deg - 180.0).abs() < 1e-4,
                "grain lock X must restrict angles to 0/180, got {}",
                pl.angle_deg
            );
        }
    }

    // FFT BLF dispatch with Right gravity
    cfg.engine = NestEngineKind::FftBlf;
    cfg.gravity = NestGravity::Right;
    cfg.max_quantity.clear();
    let fft_rep = nest_with_control(&[p_high.clone()], &[sheet.clone()], &cfg, None, None).unwrap();
    assert_eq!(fft_rep.result.placed.get(&1).copied(), Some(1));
    assert!(fft_rep.unplaced.is_empty());
    let fft_pl = &fft_rep.result.layouts[0].placements[0];
    assert!(
        fft_pl.x > 100.0,
        "Right gravity must push part toward +X side, got x={}",
        fft_pl.x
    );

    // Pre-cancelled run stops cleanly with "cancelled" note
    let cancel = AtomicBool::new(true);
    let cancelled_rep = nest_with_control(&[p_high], &[sheet], &cfg, Some(&cancel), None).unwrap();
    assert!(cancelled_rep.result.layouts.is_empty());
    assert!(cancelled_rep.notes.iter().any(|n| n.contains("cancelled")));
}

#[test]
fn skeleton_gap_mode_and_remnant_rings_work_properly() {
    let pos = gap_positions(0.0, 1000.0, 400.0, &[(0.0, 200.0), (260.0, 460.0)]);
    assert!(!pos.is_empty());
    assert!(
        (pos[0] - 230.0).abs() < 1e-6,
        "expected first gap cut at midpoint 230.0, got {pos:?}"
    );

    let p = NestPart {
        id: 1,
        name: "Tile".into(),
        parts: vec![Part::new(
            "Tile",
            vec![rect(0.0, 0.0, 100.0, 100.0)],
            Craft::default(),
        )],
        quantity: 2,
        allow_mirror: false,
        rotations_deg: vec![0.0],
        allow_in_hole: false,
    };
    let sheet = NestSheet {
        id: 1,
        name: "Sheet".into(),
        width: 500.0,
        height: 300.0,
        quantity: 1,
        boundary: None,
        holes: Vec::new(),
    };
    let layout = SheetLayout {
        sheet_id: 1,
        placements: vec![
            Placement {
                part_id: 1,
                x: 10.0,
                y: 10.0,
                angle_deg: 0.0,
                mirrored: false,
            },
            Placement {
                part_id: 1,
                x: 140.0,
                y: 10.0,
                angle_deg: 0.0,
                mirrored: false,
            },
        ],
        utilization: 0.13,
    };
    let rings = remnant_rings(&sheet, &layout, &[p.clone()], NestGravity::Left, 100.0, 0.2);
    assert!(!rings.is_empty());
    assert!(rings[0].len() >= 4);

    let rem_shape = rings.clone();
    let lines = skeleton_gap_cut_lines(
        &sheet,
        &layout,
        &[p],
        120.0,
        0.5,
        0.2,
        5.0,
        Some(&rem_shape),
    );
    assert!(!lines.is_empty());
    for ln in &lines {
        let mid_x = 0.5 * (ln.start.x + ln.end.x);
        let mid_y = 0.5 * (ln.start.y + ln.end.y);
        assert!(
            !(mid_x > 10.0 && mid_x < 110.0 && mid_y > 10.0 && mid_y < 110.0),
            "gap line cut through part 1"
        );
    }
}

#[test]
fn apply_nest_sheet_exports_selected_sheet_at_origin_with_metadata_and_resolves_sheet_id() {
    let job = NestJob {
        parts: vec![NestPart {
            id: 7,
            name: "Bracket".into(),
            parts: vec![Part::new(
                "Bracket",
                vec![rect(0.0, 0.0, 80.0, 40.0)],
                Craft::default(),
            )],
            quantity: 2,
            allow_mirror: false,
            rotations_deg: vec![0.0],
            allow_in_hole: false,
        }],
        sheets: vec![
            NestSheet {
                id: 1,
                name: "SmallSheet".into(),
                width: 200.0,
                height: 150.0,
                quantity: 1,
                boundary: None,
                holes: Vec::new(),
            },
            NestSheet {
                id: 2,
                name: "WideSheet".into(),
                width: 600.0,
                height: 300.0,
                quantity: 1,
                boundary: None,
                holes: Vec::new(),
            },
        ],
        result: Default::default(),
    };
    let result = rslaser_nest::NestResult {
        layouts: vec![
            SheetLayout {
                sheet_id: 1,
                placements: vec![Placement {
                    part_id: 7,
                    x: 10.0,
                    y: 10.0,
                    angle_deg: 0.0,
                    mirrored: false,
                }],
                utilization: 0.1,
            },
            SheetLayout {
                sheet_id: 2,
                placements: vec![Placement {
                    part_id: 7,
                    x: 20.0,
                    y: 30.0,
                    angle_deg: 90.0,
                    mirrored: false,
                }],
                utilization: 0.02,
            },
        ],
        placed: BTreeMap::from([(7, 2)]),
    };

    let extras = BTreeMap::from([(
        7,
        json!({
            "order_ref": "AUF-900",
            "orders": [{"order": "AUF-900", "qty": 2}]
        }),
    )]);
    let doc = apply_nest_sheet(&job, &result, Some(1), true, Some(&extras));
    // 1 sheet frame (WideSheet 600x300, NOT SmallSheet 200x150!) + 1 placed part
    assert_eq!(doc.parts.len(), 2);
    let frame = &doc.parts[0];
    assert_eq!(frame.name, "WideSheet");
    assert_eq!(frame.extra.get("nest_sheet"), Some(&json!(2)));
    let fbb = frame.bbox();
    assert!((fbb.min.x - 0.0).abs() < 1e-6);
    assert!((fbb.max.x - 600.0).abs() < 1e-6);
    assert!((fbb.max.y - 300.0).abs() < 1e-6);

    let placed = &doc.parts[1];
    assert_eq!(placed.extra["nest"]["part_id"], json!(7));
    assert_eq!(placed.extra["nest"]["sheet_id"], json!(2));
    assert_eq!(placed.extra["nest"]["layout_index"], json!(1));
    assert_eq!(placed.extra["nest"]["angle_deg"], json!(90.0));
    assert_eq!(placed.extra["order_ref"], json!("AUF-900"));
    assert_eq!(placed.extra["orders"][0]["order"], json!("AUF-900"));
}

fn circle_contour(cx: f64, cy: f64, r: f64) -> Contour {
    let arc = rslaser_model::Arc::from_center_radius_angles(
        Point::new(cx, cy),
        r,
        0.0,
        2.0 * std::f64::consts::PI,
    );
    Contour::new(vec![Segment::Arc(arc)], true)
}

#[test]
fn jagua_part_in_hole_places_plug_inside_circular_ring_bore() {
    let ring = NestPart {
        id: 1,
        name: "BigRing".into(),
        parts: vec![Part::new(
            "BigRing",
            vec![
                circle_contour(70.0, 70.0, 70.0),
                circle_contour(70.0, 70.0, 45.0),
            ],
            Craft::default(),
        )],
        quantity: 1,
        allow_mirror: false,
        rotations_deg: vec![0.0],
        allow_in_hole: false,
    };
    let plug = NestPart {
        id: 2,
        name: "HolePlug".into(),
        parts: vec![Part::new(
            "HolePlug",
            vec![rect(0.0, 0.0, 40.0, 40.0)],
            Craft::default(),
        )],
        quantity: 1,
        allow_mirror: false,
        rotations_deg: vec![0.0],
        allow_in_hole: true,
    };
    let sheet = NestSheet {
        id: 1,
        name: "TightSheet".into(),
        width: 160.0,
        height: 160.0,
        quantity: 1,
        boundary: None,
        holes: Vec::new(),
    };
    let cfg = NestExecutionConfig {
        engine: NestEngineKind::Jagua,
        options: NestOptions {
            spacing_mm: 2.0,
            margin_mm: 5.0,
            rotation_step_deg: 90.0,
            allow_part_in_part: true,
            time_limit_s: 3.0,
        },
        ..NestExecutionConfig::default()
    };
    let rep = nest_with_control(&[ring, plug], &[sheet], &cfg, None, None)
        .expect("nest plug inside circular ring bore");
    assert_eq!(rep.result.placed.get(&1).copied(), Some(1));
    assert_eq!(rep.result.placed.get(&2).copied(), Some(1));
    let layout = &rep.result.layouts[0];
    let ring_pl = layout.placements.iter().find(|p| p.part_id == 1).unwrap();
    let plug_pl = layout.placements.iter().find(|p| p.part_id == 2).unwrap();
    let ring_center = ring_pl.apply(Point::new(70.0, 70.0));
    let plug_center = plug_pl.apply(Point::new(20.0, 20.0));
    assert!(
        ring_center.dist_to(plug_center) < 45.0,
        "HolePlug center ({plug_center:?}) must sit inside BigRing 45mm bore around ({ring_center:?})"
    );
}
