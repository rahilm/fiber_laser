use proptest::prelude::*;
use rslaser_geom::contour::{
    contour_bbox, contour_contains_contour, ensure_ccw, ensure_cw, is_ccw, locate, point_at,
    point_in_contour, point_in_polygon, polygon_contains_polygon, polyline, rot, rotate_start,
    seg_point, seg_tangent, split_seg, stored_length, sub_path, sub_seg, tangent_at, turn,
};
use rslaser_geom::curves::{
    SPLINE_MAX_ANGLE, SPLINE_MAX_CHORD, SPLINE_SPLIT_ANGLE, arc_to_bulge, bspline_derivative,
    bspline_length, bspline_point, bulge_to_arc, ellipse_points, flatten_bspline,
    flatten_bspline_params, flatten_cubic_bezier, flatten_elliptical_arc, flatten_points,
    flatten_quad_bezier, glyph_endpoints, glyph_length, glyph_segments, join_segments,
    lwpoly_segments, polyline_segments, reverse_contour, segments_bbox, signed_area,
};
use rslaser_model::{Arc, BBox, Contour, Glyph, GlyphData, Line, Point, Segment};
use std::f64::consts::{FRAC_PI_2, PI};

fn square(x0: f64, y0: f64, side: f64) -> Contour {
    let pts = [
        Point::new(x0, y0),
        Point::new(x0 + side, y0),
        Point::new(x0 + side, y0 + side),
        Point::new(x0, y0 + side),
    ];
    let segs = (0..4)
        .map(|i| Segment::Line(Line::new(pts[i], pts[(i + 1) % 4])))
        .collect();
    Contour::new(segs, true)
}

#[test]
fn bulge_to_arc_and_arc_to_bulge_round_trip() {
    let p0 = Point::new(0.0, 0.0);
    let p1 = Point::new(10.0, 0.0);

    // Zero bulge -> Line
    assert!(matches!(bulge_to_arc(p0, p1, 0.0), Segment::Line(_)));
    assert!(matches!(bulge_to_arc(p0, p1, 1e-15), Segment::Line(_)));

    // Semicircle CCW (bulge = 1.0)
    match bulge_to_arc(p0, p1, 1.0) {
        Segment::Arc(a) => {
            assert!(a.ccw);
            assert!((a.center.x - 5.0).abs() < 1e-12);
            assert!((a.center.y - 0.0).abs() < 1e-12);
            assert!((a.radius() - 5.0).abs() < 1e-12);
            assert!((arc_to_bulge(&a) - 1.0).abs() < 1e-12);
        }
        _ => panic!("expected arc"),
    }

    // CW quarter-circle (bulge = -tan(pi/8))
    let b = -(PI / 8.0).tan();
    match bulge_to_arc(p0, p1, b) {
        Segment::Arc(a) => {
            assert!(!a.ccw);
            assert!((a.sweep() + FRAC_PI_2).abs() < 1e-12);
            assert!((arc_to_bulge(&a) - b).abs() < 1e-12);
        }
        _ => panic!("expected arc"),
    }
}

#[test]
fn adaptive_bezier_and_elliptical_arc_flatteners() {
    let q = flatten_quad_bezier(
        Point::new(0.0, 0.0),
        Point::new(5.0, 10.0),
        Point::new(10.0, 0.0),
        0.05,
    );
    assert!(q.len() >= 3);
    assert_eq!(q.first().copied(), Some(Point::new(0.0, 0.0)));
    assert_eq!(q.last().copied(), Some(Point::new(10.0, 0.0)));
    // Midpoint on quadratic bezier at t=0.5 is (5, 5)
    assert!(
        q.iter()
            .any(|p| (p.x - 5.0).abs() < 0.5 && (p.y - 5.0).abs() < 0.2)
    );

    let c = flatten_cubic_bezier(
        Point::new(0.0, 0.0),
        Point::new(0.0, 10.0),
        Point::new(10.0, 10.0),
        Point::new(10.0, 0.0),
        0.05,
    );
    assert!(c.len() >= 4);
    assert_eq!(c.first().copied(), Some(Point::new(0.0, 0.0)));
    assert_eq!(c.last().copied(), Some(Point::new(10.0, 0.0)));
    assert!(c.iter().all(|p| p.y >= -1e-9 && p.y <= 7.51));

    let e_kurbo = flatten_elliptical_arc(
        Point::new(2.0, 3.0),
        Point::new(10.0, 0.0),
        0.5,
        0.0,
        FRAC_PI_2,
        0.05,
    );
    assert!(e_kurbo.len() >= 3);
    assert!((e_kurbo[0].x - 12.0).abs() < 1e-9);
    assert!((e_kurbo[0].y - 3.0).abs() < 1e-9);
    let last = *e_kurbo.last().unwrap();
    assert!((last.x - 2.0).abs() < 1e-9);
    assert!((last.y - 8.0).abs() < 1e-9);

    let e_ref = ellipse_points(Point::new(0.0, 0.0), Point::new(10.0, 0.0), 0.5, 0.0, PI);
    assert!(e_ref.len() >= 9);
    assert!((e_ref[0].x - 10.0).abs() < 1e-12);
    assert!((e_ref.last().unwrap().x + 10.0).abs() < 1e-12);
}

#[test]
fn flatten_bspline_params_matches_python_fun_100953d0_oracle() {
    assert!((SPLINE_MAX_CHORD - (2.0 * 2.0 * 0.1_f64).sqrt()).abs() == 0.0);
    assert!((SPLINE_MAX_ANGLE - (1.0 - 0.1_f64 / 2.0).acos()).abs() == 0.0);
    assert!((SPLINE_SPLIT_ANGLE - 15.0_f64.to_radians()).abs() == 0.0);

    // CASE 1 from rebuild/rslaser/geom/curves.py (Python 3.12 oracle)
    let c1 = [
        Point::new(0.0, 0.0),
        Point::new(10.0, 20.0),
        Point::new(30.0, 20.0),
        Point::new(40.0, 0.0),
    ];
    let k1 = [0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0];
    let p1 = flatten_bspline_params(&c1, &k1);
    assert_eq!(p1.len(), 104);
    assert_eq!(p1[0].0.to_bits(), 0.0_f64.to_bits());
    assert_eq!(p1[0].1, Point::new(0.0, 0.0));
    assert_eq!(p1[1].0.to_bits(), 0.007142857142857143_f64.to_bits());
    assert_eq!(p1[1].1.x.to_bits(), 0.21580903790087463_f64.to_bits());
    assert_eq!(p1[1].1.y.to_bits(), 0.42551020408163265_f64.to_bits());
    assert_eq!(p1[103].0.to_bits(), 1.0_f64.to_bits());
    assert_eq!(p1[103].1, Point::new(40.0, 0.0));

    let mid = bspline_point(&c1, &k1, 0.5);
    assert!((mid.x - 20.0).abs() < 1e-12);
    assert!((mid.y - 15.0).abs() < 1e-12);
    let len1 = bspline_length(&c1, &k1, 8);
    assert_eq!(len1.to_bits(), 52.68365541808824_f64.to_bits());
    let d1 = bspline_derivative(&c1, &k1, 0.5, 1);
    assert!((d1.x - 45.0).abs() < 1e-12 && d1.y.abs() < 1e-12);

    // CASE 2: multi-span S-curve cubic (Python 3.12 oracle: len 188, exact endpoints/mid)
    let c2 = [
        Point::new(0.0, 0.0),
        Point::new(5.0, 25.0),
        Point::new(20.0, -30.0),
        Point::new(35.0, 35.0),
        Point::new(50.0, -15.0),
        Point::new(60.0, 0.0),
    ];
    let k2 = [0.0, 0.0, 0.0, 0.0, 0.3, 0.7, 1.0, 1.0, 1.0, 1.0];
    let p2 = flatten_bspline_params(&c2, &k2);
    assert_eq!(p2.len(), 188);
    assert_eq!(p2[0].0.to_bits(), 0.0_f64.to_bits());
    assert_eq!(p2[1].0.to_bits(), 0.002142857142857143_f64.to_bits());
    assert!((p2[1].1.x - 0.10736069420479566).abs() < 1e-14);
    assert!((p2[1].1.y - 0.5283043114476111).abs() < 1e-14);
    assert_eq!(p2[94].0.to_bits(), 0.485_f64.to_bits());
    assert!((p2[94].1.x - 26.742191964285716).abs() < 1e-13);
    assert!((p2[94].1.y - 1.5859005102040795).abs() < 1e-13);
    assert_eq!(p2[187].0.to_bits(), 1.0_f64.to_bits());
    assert_eq!(p2[187].1, Point::new(60.0, 0.0));
    assert_eq!(flatten_bspline(&c2, &k2).len(), 188);
}

#[test]
fn glyph_expansion_endpoints_length_and_reversal() {
    let glyphs = vec![
        Glyph::new(
            GlyphData::Point {
                p: Point::new(1.0, 2.0),
            },
            1,
        ),
        Glyph::new(
            GlyphData::Line {
                start: Point::new(0.0, 0.0),
                end: Point::new(3.0, 4.0),
            },
            1,
        ),
        Glyph::new(
            GlyphData::Arc {
                center: Point::new(0.0, 0.0),
                radius: 5.0,
                a0: 0.0,
                a1: FRAC_PI_2,
            },
            1,
        ),
        Glyph::new(
            GlyphData::Circle {
                center: Point::new(1.0, 1.0),
                radius: 2.0,
            },
            1,
        ),
        Glyph::new(
            GlyphData::Ellipse {
                center: Point::new(0.0, 0.0),
                axis: Point::new(10.0, 0.0),
                ratio: 0.5,
                t0: 0.0,
                t1: PI,
            },
            1,
        ),
        Glyph::new(
            GlyphData::LwPoly {
                flag: 1,
                verts: vec![
                    (Point::new(0.0, 0.0), 0.0),
                    (Point::new(10.0, 0.0), 1.0),
                    (Point::new(10.0, 10.0), 0.0),
                ],
            },
            1,
        ),
        Glyph::new(
            GlyphData::Spline {
                ctrl: vec![
                    Point::new(0.0, 0.0),
                    Point::new(10.0, 20.0),
                    Point::new(30.0, 20.0),
                    Point::new(40.0, 0.0),
                ],
                knots: vec![0.0, 0.0, 0.0, 0.0, 1.0, 1.0, 1.0, 1.0],
                u0: 0,
                u1: 0,
            },
            1,
        ),
    ];

    for g in &glyphs {
        let segs = glyph_segments(g);
        assert!(!segs.is_empty());
        let (s, e) = glyph_endpoints(g);
        assert!(segs[0].start().dist_to(s) < 1e-6);
        assert!(segs.last().unwrap().end().dist_to(e) < 1e-6);

        let mut rev_g = g.clone();
        rev_g.dir = -1;
        let rev_segs = glyph_segments(&rev_g);
        assert_eq!(rev_segs.len(), segs.len());
        assert!(rev_segs[0].start().dist_to(segs.last().unwrap().end()) < 1e-12);
    }

    assert!((glyph_length(&glyphs[1]) - 5.0).abs() < 1e-12);
    assert!((glyph_length(&glyphs[3]) - 4.0 * PI).abs() < 1e-12);
    assert_eq!(
        lwpoly_segments(
            &[(Point::new(0.0, 0.0), 0.0), (Point::new(5.0, 0.0), 0.0)],
            false
        )
        .len(),
        1
    );
    assert_eq!(
        polyline_segments(
            &[
                Point::new(0.0, 0.0),
                Point::new(1.0, 0.0),
                Point::new(1.0, 1.0)
            ],
            true
        )
        .len(),
        3
    );
}

#[test]
fn join_segments_chains_and_closes_loops() {
    // Out-of-order, one reversed edge of a 10x10 square
    let segs = vec![
        Segment::Line(Line::new(Point::new(0.0, 0.0), Point::new(10.0, 0.0))),
        Segment::Line(Line::new(Point::new(10.0, 10.0), Point::new(10.0, 0.0))), // reversed
        Segment::Line(Line::new(Point::new(0.0, 10.0), Point::new(10.0, 10.0))), // reversed
        Segment::Line(Line::new(Point::new(0.0, 10.0), Point::new(0.0, 0.0))),
    ];
    let cs = join_segments(&segs, 0.05);
    assert_eq!(cs.len(), 1);
    assert!(cs[0].closed);
    assert_eq!(cs[0].segments.len(), 4);
    assert!((cs[0].length() - 40.0).abs() < 1e-9);

    // Single full-circle arc becomes a closed contour
    let circle = Segment::Arc(Arc::new(
        Point::new(5.0, 0.0),
        Point::new(5.0, 0.0),
        Point::new(0.0, 0.0),
        true,
    ));
    let cs2 = join_segments(&[circle], 0.05);
    assert_eq!(cs2.len(), 1);
    assert!(cs2[0].closed);
}

#[test]
fn exact_segments_bbox_includes_arc_cardinal_extrema() {
    // Upper semicircle from (10, 0) CCW to (-10, 0) around origin -> ymax = +10
    let a = Arc::new(
        Point::new(10.0, 0.0),
        Point::new(-10.0, 0.0),
        Point::new(0.0, 0.0),
        true,
    );
    let bb = segments_bbox(&[Segment::Arc(a)]);
    assert!((bb.min_x() + 10.0).abs() < 1e-12);
    assert!((bb.max_x() - 10.0).abs() < 1e-12);
    assert!((bb.min_y() - 0.0).abs() < 1e-12);
    assert!((bb.max_y() - 10.0).abs() < 1e-12);

    // Full circle
    let c = Arc::new(
        Point::new(3.0, 4.0),
        Point::new(3.0, 4.0),
        Point::new(1.0, 4.0),
        true,
    );
    assert_eq!(
        segments_bbox(&[Segment::Arc(c)]),
        BBox::from_coords(-1.0, 2.0, 3.0, 6.0)
    );
}

#[test]
fn contour_arc_length_rotation_subpath_orientation_and_containment() {
    let sq = square(0.0, 0.0, 10.0);
    assert!(is_ccw(&sq, 0.01));
    assert!((signed_area(&sq, 0.01) - 100.0).abs() < 1e-9);

    let cw = ensure_cw(&sq, 0.01);
    assert!(!is_ccw(&cw, 0.01));
    assert!((signed_area(&cw, 0.01) + 100.0).abs() < 1e-9);
    assert!(is_ccw(&ensure_ccw(&cw, 0.01), 0.01));
    assert!((signed_area(&reverse_contour(&sq), 0.01) + 100.0).abs() < 1e-9);

    let (idx, u) = locate(&sq, 15.0);
    assert_eq!(idx, 1);
    assert!((u - 0.5).abs() < 1e-12);
    assert!(point_at(&sq, 15.0).dist_to(Point::new(10.0, 5.0)) < 1e-12);
    assert!(tangent_at(&sq, 15.0).dist_to(Point::new(0.0, 1.0)) < 1e-12);

    let r = rot(Point::new(1.0, 0.0), FRAC_PI_2);
    assert!(r.dist_to(Point::new(0.0, 1.0)) < 1e-12);
    let (s0, s1) = split_seg(&sq.segments[0], 0.3);
    assert!(seg_point(&s0, 1.0).dist_to(Point::new(3.0, 0.0)) < 1e-12);
    assert!(seg_point(&s1, 0.0).dist_to(Point::new(3.0, 0.0)) < 1e-12);
    assert!(
        seg_tangent(&sub_seg(&sq.segments[0], 0.1, 0.9), 0.5).dist_to(Point::new(1.0, 0.0)) < 1e-12
    );

    let rotated = rotate_start(&sq, 15.0);
    assert!(
        rotated
            .start_point()
            .unwrap()
            .dist_to(Point::new(10.0, 5.0))
            < 1e-12
    );
    assert!((rotated.length() - 40.0).abs() < 1e-12);

    // Overcut wrapping past contour length 40 -> 45
    let sp = sub_path(&sq, 35.0, 45.0);
    let sp_len: f64 = sp.iter().map(Segment::length).sum();
    assert!((sp_len - 10.0).abs() < 1e-12);

    // Turn left = +pi/2
    assert!((turn(Point::new(1.0, 0.0), Point::new(0.0, 1.0)) - FRAC_PI_2).abs() < 1e-12);

    // Point-in-polygon & polygon containment
    let poly = polyline(&sq, 0.02);
    assert_eq!(contour_bbox(&sq), BBox::from_coords(0.0, 0.0, 10.0, 10.0));
    assert!(point_in_polygon(Point::new(5.0, 5.0), &poly));
    assert!(!point_in_polygon(Point::new(15.0, 5.0), &poly));
    assert!(point_in_contour(Point::new(1.0, 1.0), &sq, None));

    let inner = square(2.0, 2.0, 4.0);
    let disjoint = square(20.0, 20.0, 4.0);
    let overlap = square(8.0, 2.0, 5.0);
    assert!(contour_contains_contour(&sq, &inner, 0.02));
    assert!(!contour_contains_contour(&inner, &sq, 0.02));
    assert!(!contour_contains_contour(&sq, &disjoint, 0.02));
    assert!(!contour_contains_contour(&sq, &overlap, 0.02));
    assert!(polygon_contains_polygon(&poly, &polyline(&inner, 0.02)));

    // stored_length uses extra.chf_length only when glyphs are current and within 1e-4
    let mut sq_chf = sq.clone();
    sq_chf
        .extra
        .insert("chf_length".into(), serde_json::json!(40.0005));
    assert!((stored_length(&sq_chf) - 40.0).abs() < 1e-12); // no glyphs attached
    sq_chf.set_source_glyphs(vec![Glyph::new(
        GlyphData::Line {
            start: Point::new(0.0, 0.0),
            end: Point::new(10.0, 0.0),
        },
        1,
    )]);
    assert!((stored_length(&sq_chf) - 40.0005).abs() < 1e-12);
    sq_chf
        .extra
        .insert("chf_length".into(), serde_json::json!(45.0)); // disagrees > 1e-4
    assert!((stored_length(&sq_chf) - 40.0).abs() < 1e-12);

    assert_eq!(flatten_points(&sq, 0.05).len(), 5);
}

proptest! {
    #[test]
    fn prop_bulge_round_trip(bulge in -5.0_f64..5.0) {
        prop_assume!(bulge.abs() > 1e-3);
        let seg = bulge_to_arc(Point::new(0.0, 0.0), Point::new(10.0, 0.0), bulge);
        if let Segment::Arc(a) = seg {
            let b2 = arc_to_bulge(&a);
            prop_assert!((b2 - bulge).abs() < 1e-9 * bulge.abs().max(1.0));
        } else {
            prop_assert!(false, "expected arc for non-zero bulge");
        }
    }
}
