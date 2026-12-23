//! Integration tests for `rslaser-ops`: document transforms, alignments, craft mutations,
//! and CAM op orchestrators.

use rslaser_cam_nc::cam::array::ArrayParams;
use rslaser_cam_nc::cam::cleanup::CleanupParams;
use rslaser_cam_nc::cam::commonedge::CommonEdgeParams;
use rslaser_cam_nc::cam::flycut::CircleFlyParams;
use rslaser_model::{Contour, Craft, Document, LeadParams, Line, Part, Point, Segment};
use rslaser_ops::cam::{apply_array, apply_common_edge, apply_flycut, apply_sort, run_cleanup};
use rslaser_ops::craft::{
    apply_kerf, apply_leads, apply_microjoints, assign_layer, reverse_contour,
};
use rslaser_ops::document::{
    AlignAxis, DistributeAxis, align, distribute, mirror, rotate, scale, translate,
};

fn rect_part(name: &str, x: f64, y: f64, w: f64, h: f64) -> Part {
    Part::new(
        name,
        vec![Contour::new(
            vec![
                Segment::Line(Line::new(Point::new(x, y), Point::new(x + w, y))),
                Segment::Line(Line::new(Point::new(x + w, y), Point::new(x + w, y + h))),
                Segment::Line(Line::new(Point::new(x + w, y + h), Point::new(x, y + h))),
                Segment::Line(Line::new(Point::new(x, y + h), Point::new(x, y))),
            ],
            true,
        )],
        Craft::default(),
    )
}

#[test]
fn ops_document_transforms_align_and_distribute() {
    let mut doc = Document::new(
        vec![
            rect_part("a", 0.0, 0.0, 10.0, 10.0),
            rect_part("b", 40.0, 20.0, 10.0, 10.0),
            rect_part("c", 100.0, 5.0, 10.0, 10.0),
        ],
        Default::default(),
    );

    translate(&mut doc, &[0], 5.0, -3.0);
    assert!((doc.parts[0].bbox().min_x() - 5.0).abs() < 1e-9);
    assert!((doc.parts[0].bbox().min_y() + 3.0).abs() < 1e-9);

    scale(&mut doc, &[0], 2.0, 2.0, Point::new(5.0, -3.0));
    assert!((doc.parts[0].bbox().width() - 20.0).abs() < 1e-9);

    let c0 = doc.parts[0].bbox().center();
    rotate(&mut doc, &[0], 90.0, c0);
    let c1 = doc.parts[0].bbox().center();
    mirror(&mut doc, &[0], true, c1);

    align(&mut doc, &[0, 1, 2], AlignAxis::Bottom);
    let y0 = doc.parts[0].bbox().min_y();
    assert!((doc.parts[1].bbox().min_y() - y0).abs() < 1e-9);
    assert!((doc.parts[2].bbox().min_y() - y0).abs() < 1e-9);

    distribute(&mut doc, &[0, 1, 2], DistributeAxis::Horizontal);
    let gap01 = doc.parts[1].bbox().min_x() - doc.parts[0].bbox().max_x();
    let gap12 = doc.parts[2].bbox().min_x() - doc.parts[1].bbox().max_x();
    assert!((gap01 - gap12).abs() < 1e-9);
}

#[test]
fn ops_craft_mutations() {
    let mut doc = Document::new(
        vec![rect_part("p0", 0.0, 0.0, 40.0, 20.0)],
        Default::default(),
    );
    assign_layer(&mut doc, &[0], 3);
    assert_eq!(doc.parts[0].craft.layer, 3);

    let li = LeadParams {
        kind: 1,
        length: 2.5,
        ..LeadParams::default()
    };
    apply_leads(&mut doc, &[0], li, LeadParams::default());
    assert_eq!(doc.parts[0].craft.lead_in.kind, 1);

    apply_kerf(&mut doc, &[0], 0.2, 1);
    assert_eq!(doc.parts[0].craft.kerf_comp, 1);
    assert!((doc.parts[0].craft.kerf_width - 0.2).abs() < 1e-9);

    apply_microjoints(&mut doc, &[0], Some(2), None, 0.8);
    assert_eq!(doc.parts[0].craft.micro_joints.len(), 2);

    let orig_start = doc.parts[0].contours[0].segments[0].start();
    reverse_contour(&mut doc, 0, 0);
    let rev_end = doc.parts[0].contours[0].segments.last().unwrap().end();
    assert_eq!(orig_start, rev_end);
}

#[test]
fn ops_cam_orchestrators() {
    let mut doc = Document::new(
        vec![
            rect_part("a", 0.0, 0.0, 20.0, 20.0),
            rect_part("b", 20.0, 0.0, 20.0, 20.0),
        ],
        Default::default(),
    );
    let _rep = run_cleanup(&mut doc, &CleanupParams::default());
    let ord = apply_sort(&mut doc, 0, true);
    assert_eq!(ord.len(), 2);
    let added = apply_array(
        &mut doc,
        &[0],
        &ArrayParams {
            rows: 2,
            cols: 2,
            spacing_x: 30.0,
            spacing_y: 30.0,
        },
    );
    assert_eq!(added, 3);
    let _merged = apply_common_edge(&mut doc, &CommonEdgeParams::default());
    let _fly = apply_flycut(&mut doc, Some(&CircleFlyParams::default()), None);
}
