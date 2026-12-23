//! Red-phase regression tests for `.rsz` layer/params persistence, UTF-8-safe
//! schema diagnostics, and multi-segment closed stroke glyphs in `labels::marking`.

use indexmap::IndexMap;
use rslaser_formats_cad::labels::marking::place_text;
use rslaser_formats_cad::project::{
    Project, ZipLimits, load_project_bytes, save_project_bytes, validate_schema,
};
use rslaser_model::{Contour, Craft, Document, LayerParams, Line, Part, Point, Segment};
use serde_json::json;

fn make_rect_part(w: f64, h: f64, name: &str) -> Part {
    let segs = vec![
        Segment::Line(Line::new(Point::new(0.0, 0.0), Point::new(w, 0.0))),
        Segment::Line(Line::new(Point::new(w, 0.0), Point::new(w, h))),
        Segment::Line(Line::new(Point::new(w, h), Point::new(0.0, h))),
        Segment::Line(Line::new(Point::new(0.0, h), Point::new(0.0, 0.0))),
    ];
    Part::new(
        name.to_string(),
        vec![Contour::new(segs, true)],
        Craft::default(),
    )
}

#[test]
fn rsz_roundtrip_preserves_part_layer_contour_layer_and_layer_params_map_with_utf8_names() {
    let utf8_name = "支架_Деталь_45字符测试名称超长验证_支架_Деталь_45字符";
    let mut part = make_rect_part(100.0, 60.0, utf8_name);
    part.layer = Some(3);
    part.contours[0].layer = Some(3);

    let mut lp = LayerParams::new(3);
    lp.params.insert("GP.ManuType".to_string(), 2.0);
    let mut layers = IndexMap::new();
    layers.insert(3, lp);

    let doc = Document::new(vec![part], layers);
    let bytes = save_project_bytes(&Project::new(doc)).expect("save .rsz bytes");
    let loaded = load_project_bytes(&bytes, &ZipLimits::default()).expect("load .rsz bytes");

    let mut failures = Vec::new();
    let loaded_part = &loaded.document.parts[0];
    if loaded_part.name != utf8_name {
        failures.push(format!(
            "part.name mismatch: expected {utf8_name:?}, got {:?}",
            loaded_part.name
        ));
    }
    if loaded_part.layer != Some(3) {
        failures.push(format!(
            "part.layer lost: expected Some(3), got {:?}",
            loaded_part.layer
        ));
    }
    if loaded_part.contours[0].layer != Some(3) {
        failures.push(format!(
            "contour.layer lost: expected Some(3), got {:?}",
            loaded_part.contours[0].layer
        ));
    }
    let manu_type = loaded
        .document
        .layers
        .get(&3)
        .and_then(|l| l.params.get("GP.ManuType"))
        .copied();
    if manu_type != Some(2.0) {
        failures.push(format!(
            "doc.layers[3].params[\"GP.ManuType\"] lost: expected Some(2.0), got {manu_type:?}"
        ));
    }

    // Schema error formatting must truncate long UTF-8 names safely without panicking.
    let schema = json!({ "type": "integer" });
    let utf8_err = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        validate_schema(&schema, &json!(utf8_name))
    }));
    match utf8_err {
        Ok(Err(_)) => {}
        Ok(Ok(())) => failures
            .push("validate_schema unexpectedly accepted UTF-8 string for integer schema".into()),
        Err(_) => failures.push(
            "validate_schema panicked while slicing non-ASCII UTF-8 string in error formatting"
                .into(),
        ),
    }

    assert!(
        failures.is_empty(),
        ".rsz roundtrip / UTF-8 regression failed:\n{}",
        failures.join("\n")
    );
}

#[test]
fn marking_placed_strokes_as_lines_preserves_multi_segment_closed_glyphs() {
    let part = make_rect_part(120.0, 60.0, "Plate");
    let placed = place_text(&part, "O08").expect("O08 should fit inside 120x60 plate");

    let zero_len_count = placed
        .strokes
        .iter()
        .filter(|s| (s.end.x - s.start.x).hypot(s.end.y - s.start.y) <= 1e-6)
        .count();

    assert_eq!(
        zero_len_count,
        0,
        "closed glyphs in \"O08\" must not collapse into zero-length start-to-end chords (got {zero_len_count} degenerate strokes out of {})",
        placed.strokes.len()
    );
    assert!(
        placed.strokes.len() > 10,
        "expected multi-segment strokes for \"O08\", got only {} line(s)",
        placed.strokes.len()
    );
}
