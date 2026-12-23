use bstr::BString;
use indexmap::IndexMap;
use proptest::prelude::*;
use rslaser_model::{
    Arc, BBox, Contour, CoolPoint, Craft, DEFAULT_JOINT_WIDTH, Document, Glyph, GlyphData,
    GlyphKind, LayerParams, LeadParams, Line, MicroJoint, Part, Point, RasterEngravingData,
    RoundTripTable, Segment, ensure_unique_ids, new_id, py312_fsum, segment_key,
};
use std::f64::consts::{FRAC_PI_2, PI};
use std::sync::Arc as StdArc;

fn rect_contour() -> Contour {
    let pts = [
        Point::new(0.0, 0.0),
        Point::new(10.0, 0.0),
        Point::new(10.0, 5.0),
        Point::new(0.0, 5.0),
    ];
    let segs = (0..4)
        .map(|i| Segment::Line(Line::new(pts[i], pts[(i + 1) % 4])))
        .collect();
    Contour::new(segs, true)
}

#[test]
fn py312_fsum_matches_cpython_and_beats_naive_by_ulp() {
    // Classic 1+ ULP divergence with positive values (like contour segment lengths)
    let tenths = vec![0.1_f64; 10];
    let naive_tenths: f64 = tenths.iter().copied().sum();
    let comp_tenths = py312_fsum(tenths);
    assert_eq!(naive_tenths.to_bits(), 0.9999999999999999_f64.to_bits());
    assert_eq!(comp_tenths.to_bits(), 1.0_f64.to_bits());
    assert_ne!(naive_tenths.to_bits(), comp_tenths.to_bits());

    // [1.0, 1e-16, 1e-16, 1e-16]: naive drops all 1e-16 terms; Neumaier yields 1.0 + 2^-52
    let small_tail = [1.0_f64, 1e-16, 1e-16, 1e-16];
    let naive_tail: f64 = small_tail.iter().copied().sum();
    let comp_tail = py312_fsum(small_tail);
    assert_eq!(naive_tail.to_bits(), 1.0_f64.to_bits());
    assert_eq!(comp_tail.to_bits(), 1.0000000000000002_f64.to_bits());

    // Large cancellation cases checked directly against CPython 3.12.3
    assert_eq!(
        py312_fsum([1.0, 1e100, 1.0, -1e100]).to_bits(),
        2.0_f64.to_bits()
    );
    assert_eq!(
        py312_fsum([1e16, 1.0, 1.0, 1.0, -1e16]).to_bits(),
        3.0_f64.to_bits()
    );
    assert_eq!(
        py312_fsum([1e100, 1.0, 1e-100, -1e100]).to_bits(),
        1.0_f64.to_bits()
    );
    assert_eq!(
        py312_fsum([1e100, 1e-100, -1e100, 1e-100]).to_bits(),
        2e-100_f64.to_bits()
    );
    assert_eq!(
        py312_fsum([1e200, 1e-200, -1e200]).to_bits(),
        1e-200_f64.to_bits()
    );
    assert_eq!(
        py312_fsum([0.3, 0.3, 0.3, 0.1]).to_bits(),
        1.0_f64.to_bits()
    );
    assert_eq!(
        py312_fsum([0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7]).to_bits(),
        2.8_f64.to_bits()
    );

    // Signed zero, inf, nan edge cases matching CPython 3.12.3
    assert_eq!(py312_fsum([-0.0, -0.0]).to_bits(), 0.0_f64.to_bits());
    assert_eq!(py312_fsum([0.0, -0.0]).to_bits(), 0.0_f64.to_bits());
    assert_eq!(py312_fsum([1e308, 1e308, -1e308]), f64::INFINITY);
    assert_eq!(py312_fsum([1e308, -1e308, 1e308]), 1e308);
    assert_eq!(py312_fsum([f64::INFINITY, 1.0]), f64::INFINITY);
    assert!(py312_fsum([f64::INFINITY, f64::NEG_INFINITY]).is_nan());
    assert!(py312_fsum([f64::NAN, 1.0]).is_nan());
    assert_eq!(
        py312_fsum(std::iter::empty::<f64>()).to_bits(),
        0.0_f64.to_bits()
    );
}

#[test]
fn contour_length_uses_py312_fsum() {
    let segs: Vec<Segment> = (0..10)
        .map(|i| {
            Segment::Line(Line::new(
                Point::new(i as f64 * 0.1, 0.0),
                Point::new(i as f64 * 0.1 + 0.1, 0.0),
            ))
        })
        .collect();
    // Construct exact 0.1-length horizontal segments so naive sum differs from py312_fsum.
    let exact_tenths: Vec<Segment> = (0..10)
        .map(|_| Segment::Line(Line::new(Point::new(0.0, 0.0), Point::new(0.1, 0.0))))
        .collect();
    let c = Contour::new(exact_tenths, false);
    assert_eq!(c.length().to_bits(), 1.0_f64.to_bits());
    let c2 = Contour::new(segs, false);
    assert!((c2.length() - 1.0).abs() < 1e-12);
}

#[test]
fn glyph_kind_exact_wire_discriminants() {
    assert_eq!(GlyphKind::Point as i32, 1);
    assert_eq!(GlyphKind::Line as i32, 2);
    assert_eq!(GlyphKind::Arc as i32, 3);
    assert_eq!(GlyphKind::Circle as i32, 4);
    assert_eq!(GlyphKind::Ellipse as i32, 5);
    assert_eq!(GlyphKind::LwPoly as i32, 6);
    assert_eq!(GlyphKind::Spline as i32, 7);
    assert_eq!(GlyphKind::from_i32(0), None);
    assert_eq!(GlyphKind::from_i32(8), None);
    for code in 1..=7 {
        let k = GlyphKind::from_i32(code).unwrap();
        assert_eq!(k.code(), code);
        assert_eq!(GlyphKind::try_from(code).unwrap(), k);
    }
}

#[test]
fn arc_sweep_bulge_point_at_and_reverse() {
    let a = Arc::new(
        Point::new(10.0, 0.0),
        Point::new(0.0, 10.0),
        Point::new(0.0, 0.0),
        true,
    );
    assert!((a.radius() - 10.0).abs() < 1e-12);
    assert!((a.sweep() - FRAC_PI_2).abs() < 1e-12);
    assert!((a.sweep_angle() - FRAC_PI_2).abs() < 1e-12);
    assert!((a.bulge() - (FRAC_PI_2 / 4.0).tan()).abs() < 1e-12);
    assert!((a.length() - 5.0 * PI).abs() < 1e-12);
    let mid = a.point_at(0.5);
    let expected = 10.0 * (PI / 4.0).cos();
    assert!((mid.x - expected).abs() < 1e-12);
    assert!((mid.y - expected).abs() < 1e-12);

    let rev = a.reversed();
    assert!(!rev.ccw);
    assert!((rev.sweep() + FRAC_PI_2).abs() < 1e-12);
    assert!((rev.bulge() + (FRAC_PI_2 / 4.0).tan()).abs() < 1e-12);

    // Full circle when start == end
    let circle = Arc::new(
        Point::new(5.0, 0.0),
        Point::new(5.0, 0.0),
        Point::new(0.0, 0.0),
        true,
    );
    assert!((circle.sweep() - 2.0 * PI).abs() < 1e-12);
    assert!((circle.length() - 10.0 * PI).abs() < 1e-12);

    let circle_cw = circle.reversed();
    assert!((circle_cw.sweep() + 2.0 * PI).abs() < 1e-12);

    let constructed = Arc::from_center_radius_angles(Point::new(1.0, 2.0), 3.0, 0.0, PI);
    assert!(constructed.ccw);
    assert!((constructed.start.x - 4.0).abs() < 1e-12);
    assert!((constructed.end.x + 2.0).abs() < 1e-12);
    assert!((constructed.bulge() - 1.0).abs() < 1e-12);
}

#[test]
fn micro_joint_width_resolution_and_cool_points() {
    let mut cr = Craft::default();
    cr.push_joint_auto(1.0);
    cr.push_joint_auto(2.0);
    cr.micro_joints.push(MicroJoint::new(3.0, 0.1));
    assert_eq!(
        cr.micro_joints.iter().map(|j| j.width).collect::<Vec<_>>(),
        vec![DEFAULT_JOINT_WIDTH, DEFAULT_JOINT_WIDTH, 0.1]
    );
    cr.set_joint_width(Some(0.8));
    assert_eq!(
        cr.micro_joints.iter().map(|j| j.width).collect::<Vec<_>>(),
        vec![0.8, 0.8, 0.1]
    );
    cr.set_mj_widths(Some(vec![Some(0.2)]));
    assert_eq!(cr.joint_list(), vec![(1.0, 0.2), (2.0, 0.8), (3.0, 0.1)]);

    cr.cool_points.push(CoolPoint::ArcLength(4.0));
    assert_eq!(cr.cool_point(), None);
    cr.set_cool_point(Some(Point::new(1.0, 2.0)));
    assert_eq!(
        cr.cool_points,
        vec![
            CoolPoint::ArcLength(4.0),
            CoolPoint::Point(Point::new(1.0, 2.0))
        ]
    );
    assert_eq!(cr.cool_point(), Some(Point::new(1.0, 2.0)));
    cr.set_cool_point(None);
    assert_eq!(cr.cool_points, vec![CoolPoint::ArcLength(4.0)]);
}

#[test]
fn contour_source_glyphs_fingerprint_and_uid_equality() {
    let mut c1 = rect_contour();
    let c2 = rect_contour();
    assert_ne!(c1.uid, c2.uid);
    assert_eq!(c1, c2); // uid does not participate in equality

    let g = Glyph::new(
        GlyphData::LwPoly {
            flag: 1,
            verts: vec![(Point::new(0.0, 0.0), 0.0), (Point::new(10.0, 0.0), 0.0)],
        },
        1,
    );
    c1.set_source_glyphs(vec![g.clone()]);
    assert!(c1.glyphs_current());
    assert_eq!(c1.glyph_key, Some(segment_key(&c1.segments)));
    assert_eq!(c1.source_glyphs(), Some(std::slice::from_ref(&g)));

    c1.segments[0] = Segment::Line(Line::new(Point::new(0.0, 0.0), Point::new(10.0, 0.001)));
    assert!(!c1.glyphs_current());
    assert_eq!(c1.source_glyphs(), None);
    assert!(c1.glyphs.is_some());
}

#[test]
fn round_trip_table_memoizes_immutable_blobs() {
    let mut tbl = RoundTripTable::new();
    let b1 = BString::from(&b"####Gly\x00\xffraw"[..]);
    let b2 = BString::from(&b"####Other"[..]);
    let id1 = tbl.intern(&b1);
    let id1_dup = tbl.intern_bstring(&b1);
    let id2 = tbl.intern(&b2);
    assert_eq!(id1, id1_dup);
    assert_ne!(id1, id2);
    assert_eq!(tbl.len(), 2);
    assert!(StdArc::ptr_eq(
        tbl.get(id1).unwrap(),
        tbl.get(id1_dup).unwrap()
    ));
    assert_eq!(tbl.get_bstring(id2), Some(b2));
    assert!(tbl.contains(id1));
    tbl.remove(id1);
    assert!(!tbl.contains(id1));
    assert_eq!(tbl.len(), 1);
    let id1_re = tbl.intern(&b1);
    assert_ne!(id1, id1_re);
}

#[test]
fn raster_engraving_validation_and_signed_zero_rows() {
    let r = RasterEngravingData::from_segments(
        &[0.0, 1.0, 2.0],
        &[5.0, 6.0, 7.0],
        &[0.0, -0.0, 1.0],
        Some(&[100, 200, 300]),
    )
    .unwrap();
    // Bitwise row grouping keeps 0.0 and -0.0 distinct just like raster_engraving.py
    assert_eq!(r.len(), 3);
    assert_eq!(r.row_y.len(), 3);
    assert_eq!(r.row.as_ref(), &[0, 1, 2]);
    assert_eq!(r.frame, BBox::from_coords(0.0, 0.0, 7.0, 1.0));

    // Validation errors
    assert!(
        RasterEngravingData::new(vec![0.0], vec![1.0, 2.0], vec![0], vec![0.0], vec![10]).is_err()
    );
    assert!(RasterEngravingData::new(vec![0.0], vec![1.0], vec![1], vec![0.0], vec![10]).is_err());
}

#[test]
fn layer_params_document_bbox_ensure_unique_ids_and_serde() {
    let mut layer = LayerParams::new(2);
    layer.color = "#00ff00".to_string();
    layer.params.insert("custom_a".into(), 1.5);
    layer.params.insert("custom_b".into(), 2.5);
    let mut layers = IndexMap::new();
    layers.insert(2, layer);

    let p1 = Part::new(
        "part1",
        vec![rect_contour()],
        Craft {
            layer: 2,
            ..Craft::default()
        },
    );
    let mut p2 = p1.clone();
    assert_eq!(p1.uid, p2.uid);
    let keep_p = p1.uid;
    let keep_c = p1.contours[0].uid;
    p2.contours[0].segments = vec![Segment::Line(Line::new(
        Point::new(20.0, 10.0),
        Point::new(30.0, 25.0),
    ))];
    let mut doc = Document::new(vec![p1, p2], layers);
    let reassigned = ensure_unique_ids(&mut doc, &[keep_p], &[keep_c]);
    assert_eq!(reassigned, 2);
    assert_eq!(doc.parts[0].uid, keep_p);
    assert_ne!(doc.parts[0].uid, doc.parts[1].uid);
    assert_ne!(doc.parts[0].contours[0].uid, doc.parts[1].contours[0].uid);
    assert_eq!(doc.bbox(), BBox::from_coords(0.0, 0.0, 30.0, 25.0));

    let id_a = new_id();
    let id_b = new_id();
    assert!(id_b > id_a);

    // JSON round-trip preserves IndexMap order and typed fields
    let json = serde_json::to_string(&doc).unwrap();
    let back: Document = serde_json::from_str(&json).unwrap();
    assert_eq!(back.version, 9);
    let keys: Vec<&String> = back.layers[&2].params.keys().collect();
    assert_eq!(keys, vec!["custom_a", "custom_b"]);
    assert_eq!(back.parts[0].craft.lead_in, LeadParams::default());
}

proptest! {
    #[test]
    fn prop_line_reverse_involutive(x0 in -1e4_f64..1e4, y0 in -1e4_f64..1e4, x1 in -1e4_f64..1e4, y1 in -1e4_f64..1e4) {
        let l = Line::new(Point::new(x0, y0), Point::new(x1, y1));
        prop_assert_eq!(l.reversed().reversed(), l);
        prop_assert!((l.length() - l.reversed().length()).abs() <= 1e-12);
    }

    #[test]
    fn prop_py312_fsum_matches_neumaier_and_handles_cancellation(
        vals in prop::collection::vec(-1e6_f64..1e6, 0..64)
    ) {
        let mut with_cancel = vec![1e100_f64];
        with_cancel.extend(vals.iter().copied());
        with_cancel.push(-1e100_f64);
        let s1 = py312_fsum(vals.iter().copied());
        let s2 = py312_fsum(with_cancel);
        prop_assert!((s1 - s2).abs() <= 1e-6 * s1.abs().max(1.0));
    }
}
