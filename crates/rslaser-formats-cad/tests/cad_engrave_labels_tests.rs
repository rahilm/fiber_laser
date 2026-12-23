//! Integration tests for CAD primitives/editing/shaping/QR, bit-exact raster engraving,
//! `polylabel` part-ID marking, QR matrices, and `%PDF-1.4` ticket generation.

use base64::Engine as _;
use rslaser_formats_cad::cad::arrange::{AlignMode, DistributeMode, align_parts, distribute_parts};
use rslaser_formats_cad::cad::edit::{chamfer_corner, fillet_corner, split_at_point};
use rslaser_formats_cad::cad::fonts::{
    BundledFont, TextOptions, bundled_font_bytes, shape_text, text_to_contours,
};
use rslaser_formats_cad::cad::intersect::{arc_arc, line_arc, line_line};
use rslaser_formats_cad::cad::primitives;
use rslaser_formats_cad::cad::snap::{SnapKind, snap_point};
use rslaser_formats_cad::engrave::image_ops::{self, GrayImage, RgbImage};
use rslaser_formats_cad::engrave::raster::{
    RasterMode, RasterParams, format_f3, generate_gcode, pixel_power,
};
use rslaser_formats_cad::labels::marking::place_text;
use rslaser_formats_cad::labels::pdf::{PdfDocument, fit_text, text_width, winansi};
use rslaser_formats_cad::labels::qr::qr_matrix;
use rslaser_model::{Arc, Contour, Craft, Document, Line, Part, Point, Segment};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::PathBuf;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../test-fixtures")
}

fn domain_vectors() -> Value {
    let text = std::fs::read_to_string(fixtures_dir().join("domain_vectors.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn json_u8_matrix(v: &Value) -> Vec<Vec<u8>> {
    v.as_array()
        .unwrap()
        .iter()
        .map(|row| {
            row.as_array()
                .unwrap()
                .iter()
                .map(|c| c.as_u64().unwrap() as u8)
                .collect()
        })
        .collect()
}

#[test]
fn cad_15_primitives_and_edit_ops() {
    assert_eq!(primitives::rect(0.0, 0.0, 10.0, 5.0).segments.len(), 4);
    assert!(primitives::rounded_rect(0.0, 0.0, 20.0, 10.0, 2.0).closed);
    assert_eq!(primitives::circle(5.0, 5.0, 3.0).segments.len(), 1);
    assert!(primitives::ellipse(0.0, 0.0, 10.0, 5.0, 30.0).closed);
    assert_eq!(
        primitives::regular_polygon(0.0, 0.0, 10.0, 6, 0.0)
            .segments
            .len(),
        6
    );
    assert_eq!(primitives::star(0.0, 0.0, 10.0, 5.0, 5).segments.len(), 10);
    assert!(primitives::slot(0.0, 0.0, 20.0, 6.0, 0.0).closed);
    assert_eq!(
        primitives::line(Point::new(0.0, 0.0), Point::new(5.0, 0.0))
            .segments
            .len(),
        1
    );
    assert!(
        primitives::arc_3pt(
            Point::new(0.0, 0.0),
            Point::new(5.0, 5.0),
            Point::new(10.0, 0.0)
        )
        .is_some()
    );
    assert!(!primitives::polyline(&[Point::new(0.0, 0.0), Point::new(10.0, 0.0)], false).closed);
    assert!(primitives::cross(0.0, 0.0, 10.0, 2.0).closed);
    assert!(primitives::keyhole(0.0, 0.0, 5.0, 10.0, 3.0).closed);
    assert_eq!(primitives::washer(0.0, 0.0, 10.0, 5.0).len(), 2);
    assert_eq!(
        primitives::bevel_rect(0.0, 0.0, 20.0, 10.0, 2.0)
            .segments
            .len(),
        8
    );
    assert_eq!(primitives::point(Point::new(1.0, 2.0)).segments.len(), 1);

    let r = primitives::rect(0.0, 0.0, 20.0, 20.0);
    assert_eq!(chamfer_corner(&r, 1, 2.0).segments.len(), 5);
    assert!(
        fillet_corner(&r, 1, 2.0)
            .segments
            .iter()
            .any(Segment::is_arc)
    );
    assert_eq!(split_at_point(&r, Point::new(10.0, 0.0), 0.01).len(), 2);
}

#[test]
fn cad_intersections_snap_and_arrange() {
    let l1 = Line::new(Point::new(0.0, 0.0), Point::new(10.0, 10.0));
    let l2 = Line::new(Point::new(0.0, 10.0), Point::new(10.0, 0.0));
    let pts = line_line(&l1, &l2);
    assert_eq!(pts.len(), 1);
    assert!((pts[0].x - 5.0).abs() < 1e-9);

    let a1 = Arc::from_center_radius_angles(Point::new(0.0, 0.0), 5.0, 0.0, std::f64::consts::PI);
    let a2 = Arc::from_center_radius_angles(Point::new(6.0, 0.0), 5.0, 0.0, std::f64::consts::PI);
    assert_eq!(
        line_arc(
            &Line::new(Point::new(-10.0, 0.0), Point::new(10.0, 0.0)),
            &a1
        )
        .len(),
        2
    );
    assert!(!arc_arc(&a1, &a2).is_empty());

    let p0 = Part::new(
        "a",
        vec![primitives::rect(0.0, 0.0, 10.0, 10.0)],
        Craft::default(),
    );
    let p1 = Part::new(
        "b",
        vec![primitives::rect(30.0, 5.0, 10.0, 10.0)],
        Craft::default(),
    );
    let doc = Document::new(vec![p0.clone(), p1.clone()], Default::default());
    let sn = snap_point(
        &doc,
        Point::new(0.2, 0.1),
        1.0,
        Some(5.0),
        &[SnapKind::Endpoint],
    )
    .unwrap();
    assert_eq!(sn.kind, SnapKind::Endpoint);

    let mut parts = vec![p0, p1];
    align_parts(&mut parts, AlignMode::Top);
    distribute_parts(&mut parts, DistributeMode::HorizontalGap);
}

#[test]
fn cad_text_shaping_bundled_noto_cjk_and_arabic() {
    let sc = bundled_font_bytes(BundledFont::NotoSansSc);
    let ar = bundled_font_bytes(BundledFont::NotoSansArabic);
    assert!(!sc.is_empty() && !ar.is_empty());

    let shaped_sc = shape_text(sc, "激光").unwrap();
    let shaped_ar = shape_text(ar, "مرحبا").unwrap();
    assert!(!shaped_sc.is_empty() && !shaped_ar.is_empty());

    let opts = TextOptions {
        height_mm: 12.0,
        bold_offset_mm: 0.2,
        oblique_deg: 10.0,
        ..TextOptions::default()
    };
    let outlines = text_to_contours(ar, "مرحبا", &opts).unwrap();
    assert!(!outlines.is_empty());
}

#[test]
fn engrave_bit_exact_matrices_f3_and_serpentine_gcode() {
    let dv = domain_vectors();
    let ev = &dv["engrave"];
    let gray = GrayImage::from_rows(json_u8_matrix(&ev["input_gray_12x16"]));

    // Build the exact BGR-rolled synthetic input matching generate_from_python.py line 1463.
    let mut rgb_data = Vec::with_capacity(gray.width * gray.height * 3);
    for y in 0..gray.height {
        for x in 0..gray.width {
            let g0 = gray.data[y * gray.width + x];
            let g1 = gray.data[y * gray.width + (x + gray.width - 1) % gray.width];
            let g2 = gray.data[((y + gray.height - 2) % gray.height) * gray.width + x];
            rgb_data.extend_from_slice(&[g0, g1, g2]);
        }
    }
    let rgb = RgbImage {
        width: gray.width,
        height: gray.height,
        data: rgb_data,
    };

    assert_eq!(
        image_ops::to_gray_15bit(&rgb).to_rows(),
        json_u8_matrix(&ev["input_bgr_to_gray"])
    );
    assert_eq!(
        image_ops::brightness_contrast(&gray, 120, 115).to_rows(),
        json_u8_matrix(&ev["brightness_contrast_120_115"])
    );
    assert_eq!(
        image_ops::binarize(&gray, 128).to_rows(),
        json_u8_matrix(&ev["binarize_128"])
    );
    assert_eq!(
        image_ops::invert(&gray).to_rows(),
        json_u8_matrix(&ev["invert"])
    );
    assert_eq!(
        image_ops::gaussian_blur_7x7(&gray).to_rows(),
        json_u8_matrix(&ev["gaussian_blur"])
    );
    assert_eq!(
        image_ops::flip_h(&gray).to_rows(),
        json_u8_matrix(&ev["flip_h"])
    );
    assert_eq!(
        image_ops::flip_v(&gray).to_rows(),
        json_u8_matrix(&ev["flip_v"])
    );
    assert_eq!(
        image_ops::crop(&gray, 2, 1, 10, 10).to_rows(),
        json_u8_matrix(&ev["crop_2_1_10_10"])
    );
    assert_eq!(
        image_ops::resize_nearest(&gray, 8, 6).to_rows(),
        json_u8_matrix(&ev["resize_nearest_8x6"])
    );
    assert_eq!(
        image_ops::floyd_steinberg(&gray, 128.0).to_rows(),
        json_u8_matrix(&ev["floyd_steinberg_128"])
    );
    assert_eq!(
        image_ops::halftone(&gray).to_rows(),
        json_u8_matrix(&ev["halftone_default"])
    );

    for row in ev["format_f3"].as_array().unwrap() {
        let v: f64 = row["v"].as_str().unwrap().parse().unwrap();
        assert_eq!(format_f3(v), row["f3"].as_str().unwrap(), "format_f3({v})");
    }
    for row in ev["pixel_power"].as_array().unwrap() {
        assert_eq!(
            pixel_power(
                row["pixel"].as_u64().unwrap() as u8,
                row["power"].as_i64().unwrap() as i32
            ),
            row["out"].as_i64().unwrap() as i32
        );
    }

    for (mode, key, pwr) in [
        (RasterMode::None, "gcode_none", 20),
        (RasterMode::Dither, "gcode_dither", 35),
        (RasterMode::Halftone, "gcode_halftone", 50),
    ] {
        let rp = RasterParams {
            mode,
            width_mm: 4.0,
            height_mm: 3.0,
            rho: 2,
            power: pwr,
        };
        assert_eq!(
            generate_gcode(&gray, &rp),
            ev[key].as_str().unwrap(),
            "{key}"
        );
    }
}

#[test]
fn labels_polylabel_qr_and_pdf14_exact_metrics() {
    let dv = domain_vectors();
    let lv = &dv["labels"];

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
    let sq_hole = Part::new(
        "sq_hole",
        vec![
            primitives::rect(0.0, 0.0, 50.0, 30.0),
            Contour::new(
                vec![Segment::Arc(Arc::new(
                    Point::new(31.0, 15.0),
                    Point::new(31.0, 15.0),
                    Point::new(25.0, 15.0),
                    true,
                ))],
                true,
            ),
        ],
        Craft::default(),
    );

    let pl_l = place_text(&Part::new("L", vec![l_shape], Craft::default()), "P1").unwrap();
    let exp_l = &lv["polylabel_l_shape"];
    assert!((pl_l.center.x - exp_l["center"][0]["v"].as_f64().unwrap()).abs() < 1e-6);
    assert!((pl_l.center.y - exp_l["center"][1]["v"].as_f64().unwrap()).abs() < 1e-6);
    assert_eq!(
        pl_l.polylines.len(),
        exp_l["n_strokes"].as_u64().unwrap() as usize
    );
    assert_eq!(pl_l.strokes.len(), 9);

    let pl_sh = place_text(&sq_hole, "A").unwrap();
    let exp_sh = &lv["polylabel_sq_hole"];
    assert!((pl_sh.center.x - exp_sh["center"][0]["v"].as_f64().unwrap()).abs() < 1e-6);
    assert!((pl_sh.center.y - exp_sh["center"][1]["v"].as_f64().unwrap()).abs() < 1e-6);

    for (payload, key) in [
        ("RSLASER-001", "qr_rslaser_001"),
        ("PART:A1|QTY:4", "qr_part_a1"),
    ] {
        let m = qr_matrix(payload).unwrap();
        let rows: Vec<String> = m
            .iter()
            .map(|r| r.iter().map(|&b| if b { '#' } else { '.' }).collect())
            .collect();
        assert_eq!(rows.len(), lv[key]["size"].as_u64().unwrap() as usize);
        assert_eq!(
            rows,
            lv[key]["rows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s.as_str().unwrap().to_string())
                .collect::<Vec<_>>()
        );
    }

    let pdf_exp = &lv["pdf"];
    assert_eq!(
        text_width("PART: A1", 12.0, true).to_bits(),
        pdf_exp["text_width_12pt"]["bits"]
            .as_str()
            .unwrap()
            .parse::<u64>()
            .unwrap()
    );
    assert_eq!(
        fit_text("LONG PART NAME 12345", 30.0, 10.0),
        pdf_exp["fit_text_30pt"].as_str().unwrap()
    );
    let wa_hex: String = winansi("Ø10.5 mm — A1")
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(wa_hex, pdf_exp["winansi_hex"].as_str().unwrap());

    let mut pdoc = PdfDocument::new("rslaser-fixture", "rslaser");
    let pg = pdoc.page(100.0, 60.0);
    pg.text(10.0, 45.0, "PART: A1", 12.0, true);
    pg.rect(5.0, 5.0, 90.0, 50.0, 0.3);
    let pdf_bytes = pdoc.to_bytes();
    let exp_bytes = base64::engine::general_purpose::STANDARD
        .decode(pdf_exp["bytes_b64"].as_str().unwrap())
        .unwrap();
    assert_eq!(pdf_bytes.len(), pdf_exp["size"].as_u64().unwrap() as usize);
    let pdf_hex: String = Sha256::digest(&pdf_bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(pdf_hex, pdf_exp["sha256"].as_str().unwrap());
    assert_eq!(pdf_bytes, exp_bytes);
}
