//! Integration tests for all CAM operators against `../../test-fixtures/domain_vectors.json`.

use rslaser_cam_nc::cam::array::{ArrayParams, array_parts};
use rslaser_cam_nc::cam::cleanup::{CleanupParams, cleanup_document};
use rslaser_cam_nc::cam::collision::check_collisions;
use rslaser_cam_nc::cam::commonedge::{CommonEdgeParams, merge_common_edges};
use rslaser_cam_nc::cam::corners::{CornerParams, process_corners};
use rslaser_cam_nc::cam::flycut::{
    CircleFlyParams, LineFlyParams, circle_fly, line_fly, snap_switches,
};
use rslaser_cam_nc::cam::kerf::{kerf_corner_join, offset_contour};
use rslaser_cam_nc::cam::leadplace::place_leads;
use rslaser_cam_nc::cam::leads::{lead_in, lead_out};
use rslaser_cam_nc::cam::manual::{apply_manual_order, set_contour_start};
use rslaser_cam_nc::cam::microjoint::{auto_joints, split_by_joints};
use rslaser_cam_nc::cam::ordering::{order_contours, order_pcatsp, route_rapid};
use rslaser_cam_nc::cam::raster_engraving::compile_raster_engraving;
use rslaser_cam_nc::cam::tipping::{SlatBed, assess_tipping};
use rslaser_cam_nc::cam::toolpath::{CamParams, build_toolpath};
use rslaser_model::{
    Arc, Contour, Craft, Document, LayerParams, LeadParams, Line, Part, Point, RasterEngravingData,
    Segment,
};
use rslaser_parity_ports::circlefit::fit_arcs;
use serde_json::Value;
use std::path::PathBuf;

fn domain_vectors() -> Value {
    let p =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../test-fixtures/domain_vectors.json");
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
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

fn assert_seg_matches_json(got: &Segment, exp: &Value, ctx: &str) {
    let kind = exp["kind"].as_str().unwrap();
    match (got, kind) {
        (Segment::Line(l), "line") => {
            assert!(
                (l.start.x - exp["start"][0].as_f64().unwrap()).abs() < 1e-6,
                "{ctx} start.x"
            );
            assert!(
                (l.start.y - exp["start"][1].as_f64().unwrap()).abs() < 1e-6,
                "{ctx} start.y"
            );
            assert!(
                (l.end.x - exp["end"][0].as_f64().unwrap()).abs() < 1e-6,
                "{ctx} end.x"
            );
            assert!(
                (l.end.y - exp["end"][1].as_f64().unwrap()).abs() < 1e-6,
                "{ctx} end.y"
            );
        }
        (Segment::Arc(a), "arc") => {
            assert_eq!(a.ccw, exp["ccw"].as_bool().unwrap(), "{ctx} ccw");
            assert!(
                (a.center.x - exp["center"][0].as_f64().unwrap()).abs() < 1e-6,
                "{ctx} cx"
            );
            assert!(
                (a.center.y - exp["center"][1].as_f64().unwrap()).abs() < 1e-6,
                "{ctx} cy"
            );
            assert!(
                (a.start.x - exp["start"][0].as_f64().unwrap()).abs() < 1e-6,
                "{ctx} sx"
            );
            assert!(
                (a.end.x - exp["end"][0].as_f64().unwrap()).abs() < 1e-6,
                "{ctx} ex"
            );
        }
        _ => panic!("{ctx}: segment kind mismatch: got {got:?}, expected {kind}"),
    }
}

fn ordering_fixture_doc() -> Document {
    let mut layers = indexmap::IndexMap::new();
    layers.insert(1, LayerParams::new(1));
    Document::new(
        vec![
            Part::new(
                "outer_with_hole",
                vec![
                    rect(0.0, 0.0, 40.0, 40.0),
                    Contour::new(
                        vec![Segment::Arc(Arc::new(
                            Point::new(25.0, 20.0),
                            Point::new(25.0, 20.0),
                            Point::new(20.0, 20.0),
                            true,
                        ))],
                        true,
                    ),
                ],
                Craft::default(),
            ),
            Part::new("p1", vec![rect(60.0, 0.0, 80.0, 20.0)], Craft::default()),
            Part::new("p2", vec![rect(0.0, 60.0, 15.0, 75.0)], Craft::default()),
            Part::new(
                "p3",
                vec![Contour::new(
                    vec![Segment::Arc(Arc::new(
                        Point::new(75.0, 70.0),
                        Point::new(75.0, 70.0),
                        Point::new(70.0, 70.0),
                        true,
                    ))],
                    true,
                )],
                Craft::default(),
            ),
        ],
        layers,
    )
}

#[test]
fn cam_kerf_analytic_and_corner_join_match_vectors() {
    let dv = domain_vectors();
    let kv = &dv["cam_kerf"];
    let sq = rect(0.0, 0.0, 50.0, 30.0);
    let hole = Contour::new(
        vec![Segment::Arc(Arc::new(
            Point::new(31.0, 15.0),
            Point::new(31.0, 15.0),
            Point::new(25.0, 15.0),
            true,
        ))],
        true,
    );
    let l_shape = Contour::new(
        vec![
            Segment::Line(Line::new(Point::new(0.0, 0.0), Point::new(40.0, 0.0))),
            Segment::Line(Line::new(Point::new(40.0, 0.0), Point::new(40.0, 15.0))),
            Segment::Line(Line::new(Point::new(40.0, 15.0), Point::new(15.0, 15.0))),
            Segment::Line(Line::new(Point::new(15.0, 15.0), Point::new(15.0, 40.0))),
            Segment::Line(Line::new(Point::new(15.0, 40.0), Point::new(0.0, 40.0))),
            Segment::Line(Line::new(Point::new(0.0, 40.0), Point::new(0.0, 0.0))),
        ],
        true,
    );

    for (got, key) in [
        (offset_contour(&sq, 0.5).segments, "offset_square_out"),
        (offset_contour(&sq, -0.5).segments, "offset_square_in"),
        (offset_contour(&l_shape, 1.0).segments, "offset_l_shape_out"),
        (offset_contour(&hole, -0.5).segments, "offset_circle_in"),
    ] {
        let exp = kv[key].as_array().unwrap();
        assert_eq!(got.len(), exp.len(), "{key} len");
        for (i, (g, e)) in got.iter().zip(exp.iter()).enumerate() {
            assert_seg_matches_json(g, e, &format!("{key}[{i}]"));
        }
    }

    let j90 = kerf_corner_join(
        Point::new(10.0, 0.0),
        Point::new(1.0, 0.0),
        Point::new(12.0, 2.0),
        Point::new(0.0, 1.0),
    );
    assert_eq!(j90.len(), kv["corner_join_90"].as_array().unwrap().len());
    assert_seg_matches_json(&j90[0], &kv["corner_join_90"][0], "corner_join_90[0]");

    let jskew = kerf_corner_join(
        Point::new(10.0, 0.0),
        Point::new(1.0, 0.0),
        Point::new(11.0, 3.0),
        Point::new(0.3, 0.9539392014169457),
    );
    assert_eq!(
        jskew.len(),
        kv["corner_join_skew"].as_array().unwrap().len()
    );
}

#[test]
fn cam_leads_kind_0_to_3_match_vectors() {
    let dv = domain_vectors();
    let lv = &dv["cam_leads"];
    for k in 0..=3 {
        for fl in [false, true] {
            let key = format!("kind{k}_flag{}", fl as i32);
            let lp = LeadParams {
                kind: k,
                angle_deg: 60.0,
                length: 3.0,
                radius: 1.5,
                at_corner: false,
            };
            let got = lead_in(Point::new(0.0, 0.0), Point::new(1.0, 0.0), &lp, fl);
            let exp = lv["lead_in"][&key].as_array().unwrap();
            assert_eq!(got.len(), exp.len(), "lead_in {key}");
            for (i, (g, e)) in got.iter().zip(exp.iter()).enumerate() {
                assert_seg_matches_json(g, e, &format!("lead_in {key}[{i}]"));
            }
        }
    }
    for k in 0..=2 {
        for fl in [false, true] {
            let key = format!("kind{k}_flag{}", fl as i32);
            let lp = LeadParams {
                kind: k,
                angle_deg: 60.0,
                length: 2.0,
                radius: 1.0,
                at_corner: false,
            };
            let got = lead_out(Point::new(10.0, 0.0), Point::new(1.0, 0.0), &lp, fl);
            let exp = lv["lead_out"][&key].as_array().unwrap();
            assert_eq!(got.len(), exp.len(), "lead_out {key}");
            for (i, (g, e)) in got.iter().zip(exp.iter()).enumerate() {
                assert_seg_matches_json(g, e, &format!("lead_out {key}[{i}]"));
            }
        }
    }
}

#[test]
fn cam_circle_fit_matches_vectors() {
    let dv = domain_vectors();
    let cf = &dv["circle_fit"];
    let c_pts: Vec<Point> = (0..36)
        .map(|i| {
            let a = 2.0 * std::f64::consts::PI * (i as f64) / 36.0;
            Point::new(10.0 * a.cos(), 10.0 * a.sin())
        })
        .collect();
    let got_c = fit_arcs(&c_pts, true);
    assert_eq!(
        got_c.len(),
        cf["closed_circle_36pts"].as_array().unwrap().len()
    );

    let mut open_pts = vec![
        Point::new(0.0, 0.0),
        Point::new(5.0, 0.0),
        Point::new(10.0, 0.0),
    ];
    for i in 1..=16 {
        let a = -std::f64::consts::FRAC_PI_2 + std::f64::consts::PI * (i as f64) / 16.0;
        open_pts.push(Point::new(10.0 + 5.0 * a.cos(), 5.0 + 5.0 * a.sin()));
    }
    open_pts.push(Point::new(5.0, 10.0));
    open_pts.push(Point::new(0.0, 10.0));
    let got_o = fit_arcs(&open_pts, false);
    assert_eq!(
        got_o.len(),
        cf["open_line_arc_line"].as_array().unwrap().len()
    );
}

#[test]
fn cam_ordering_modes_0_to_7_20_21_and_child_before_parent() {
    let dv = domain_vectors();
    let doc = ordering_fixture_doc();
    for mode in [0, 1, 2, 3, 4, 5, 6, 7, 20, 21] {
        for sf in [false, true] {
            let key = format!("mode{mode}_small{}", sf as i32);
            let exp: Vec<(usize, usize)> = dv["ordering"][&key]
                .as_array()
                .unwrap()
                .iter()
                .map(|p| {
                    (
                        p[0].as_u64().unwrap() as usize,
                        p[1].as_u64().unwrap() as usize,
                    )
                })
                .collect();
            let got = order_contours(&doc, mode, sf);
            assert_eq!(got, exp, "ordering {key}");

            // Child-before-parent precedence invariant: inner hole (0,1) before outer rect (0,0).
            let pos_hole = got.iter().position(|&x| x == (0, 1)).unwrap();
            let pos_outer = got.iter().position(|&x| x == (0, 0)).unwrap();
            assert!(
                pos_hole < pos_outer,
                "{key}: hole must be cut before outer boundary"
            );
        }
    }
    let pc = order_pcatsp(&doc, true);
    assert_eq!(pc.len(), 5);
    let rapid = route_rapid(
        Point::new(0.0, 0.0),
        Point::new(80.0, 80.0),
        &[rect(20.0, 20.0, 60.0, 60.0)],
        2.0,
    );
    assert!(rapid.len() >= 2);
}

#[test]
fn cam_flycut_and_snap_switches_match_vectors() {
    let dv = domain_vectors();
    let fv = &dv["flycut"];

    let mut circles = Vec::new();
    for cy in [10.0, 25.0] {
        for cx in [10.0, 25.0, 40.0] {
            circles.push(Contour::new(
                vec![Segment::Arc(Arc::new(
                    Point::new(cx + 5.0, cy),
                    Point::new(cx + 5.0, cy),
                    Point::new(cx, cy),
                    true,
                ))],
                true,
            ));
        }
    }
    let (cp, ci) = circle_fly(&circles, &CircleFlyParams::default());
    assert_eq!(
        cp.len(),
        fv["circle_fly"]["n_paths"].as_u64().unwrap() as usize
    );
    assert_eq!(
        ci.len(),
        fv["circle_fly"]["indices"].as_array().unwrap().len()
    );

    let mut lines = Vec::new();
    for y in [0.0, 5.0, 10.0] {
        lines.push(Contour::new(
            vec![Segment::Line(Line::new(
                Point::new(0.0, y),
                Point::new(20.0, y),
            ))],
            false,
        ));
    }
    for x in [0.0, 10.0, 20.0] {
        lines.push(Contour::new(
            vec![Segment::Line(Line::new(
                Point::new(x, 0.0),
                Point::new(x, 10.0),
            ))],
            false,
        ));
    }
    let (lp, li) = line_fly(&lines, &LineFlyParams::default());
    assert_eq!(
        lp.len(),
        fv["line_fly"]["n_paths"].as_u64().unwrap() as usize
    );
    assert_eq!(
        li.len(),
        fv["line_fly"]["indices"].as_array().unwrap().len()
    );

    for (idx, sc) in fv["snap_switches"].as_array().unwrap().iter().enumerate() {
        let sw: Vec<f64> = sc["sw"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap())
            .collect();
        let bounds: Vec<f64> = sc["bounds"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap())
            .collect();
        let exp: Vec<f64> = sc["result"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_f64().unwrap())
            .collect();
        let got = snap_switches(&sw, sc["stored_len"].as_f64().unwrap(), &bounds);
        assert_eq!(got, exp, "snap_switches[{idx}]");
    }
}

#[test]
fn cam_microjoint_tipping_collision_cleanup_commonedge_array_and_raster() {
    let dv = domain_vectors();
    let sq = rect(0.0, 0.0, 50.0, 30.0);

    let j4 = auto_joints(&sq, Some(4), None, 1.0, false);
    assert_eq!(
        j4.len(),
        dv["microjoint"]["auto_count_4"].as_array().unwrap().len()
    );
    let jsp = auto_joints(&sq, None, Some(35.0), 0.8, true);
    assert_eq!(
        jsp.len(),
        dv["microjoint"]["auto_spacing_35_head"]
            .as_array()
            .unwrap()
            .len()
    );
    let split = split_by_joints(&sq, &j4);
    assert_eq!(
        split.len(),
        dv["microjoint"]["split_by_joints"]
            .as_array()
            .unwrap()
            .len()
    );

    let risk = assess_tipping(&rect(10.0, 0.0, 20.0, 10.0), &SlatBed::default());
    assert!(risk.will_tip || risk.support_contacts <= 1);

    let mut doc = ordering_fixture_doc();
    let _ = cleanup_document(&mut doc, &CleanupParams::default());
    let _ = merge_common_edges(&mut doc, &CommonEdgeParams::default());
    let _ = place_leads(
        &mut doc,
        &LeadParams {
            kind: 1,
            ..Default::default()
        },
        0.5,
    );
    let _ = process_corners(&sq, &CornerParams::default());
    let arrayed = array_parts(
        &doc.parts[..1],
        &ArrayParams {
            rows: 2,
            cols: 3,
            spacing_x: 50.0,
            spacing_y: 50.0,
        },
    );
    assert_eq!(arrayed.len(), 6);
    let _ = check_collisions(&doc, &[(0, 1), (0, 0)], 2.0);
    let mut c = sq.clone();
    let _ = set_contour_start(&mut c, Point::new(25.0, 0.0));
    apply_manual_order(&mut doc, &[(0, 1), (0, 0)]).unwrap();

    let tp = build_toolpath(&doc, &CamParams::default());
    assert!(!tp.is_empty());

    let rd =
        RasterEngravingData::new(vec![0.0], vec![10.0], vec![0], vec![0.0], vec![100]).unwrap();
    assert!(!compile_raster_engraving(&rd, 200.0).is_empty());
}
