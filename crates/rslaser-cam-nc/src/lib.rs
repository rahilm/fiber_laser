//! `rslaser-cam-nc`: motion planning facade, full CAM operator suite, and NC compiler
//! (serial & `rayon` parallel, `PackedWire` RLE, offline `.enc`, breakpoint resume with re-pierce).

pub mod cam;
pub(crate) mod dynval;
pub mod motion;
pub mod nc;

#[cfg(test)]
mod unit_tests {
    use crate::cam::array::{ArrayParams, array_parts, circular_array_parts, fill_polygon_array};
    use crate::cam::kerf::{apply_kerf, offset_contour};
    use crate::cam::ordering::{order_pcatsp, route_rapid};
    use crate::cam::tipping::{SlatBed, assess_tipping};
    use crate::cam::{CamParams, build_toolpath};
    use crate::motion::{MotionConfig, estimate_time, plan_path, simulate};
    use crate::nc::offline::{export_offline, unpack_offline};
    use crate::nc::{Machine, PackedWire, ProcessConfig, compile_job};
    use indexmap::IndexMap;
    use rslaser_model::{Arc, Contour, Craft, Document, LayerParams, Line, Part, Point, Segment};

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
    fn motion_plan_simulate_and_estimate_work() {
        let mut layers = IndexMap::new();
        layers.insert(1, LayerParams::new(1));
        let doc = Document::new(
            vec![Part::new(
                "sq",
                vec![rect(0.0, 0.0, 40.0, 20.0)],
                Craft::default(),
            )],
            layers,
        );
        let items = build_toolpath(&doc, &CamParams::default());
        let cfg = MotionConfig::default();
        let plan = plan_path(&items, &cfg);
        assert!(plan.total_length_mm > 100.0);
        assert!(plan.total_time_s > 0.0);
        let sim = simulate(&items, &cfg);
        assert!(sim.cut_time_s > 0.0);
        assert!(!sim.trace.is_empty());
        let est = estimate_time(&items, &cfg);
        assert!(est > 0.0);
    }

    #[test]
    fn kerf_fallback_and_apply_kerf_preserve_closed_contour() {
        // Collapsing inner fillet arc forces fallback away from naive single-arc offset.
        let slot = Contour::new(
            vec![
                Segment::Line(Line::new(Point::new(0.0, 0.0), Point::new(20.0, 0.0))),
                Segment::Arc(Arc::new(
                    Point::new(20.0, 0.0),
                    Point::new(20.0, 2.0),
                    Point::new(20.0, 1.0),
                    true,
                )),
                Segment::Line(Line::new(Point::new(20.0, 2.0), Point::new(0.0, 2.0))),
                Segment::Arc(Arc::new(
                    Point::new(0.0, 2.0),
                    Point::new(0.0, 0.0),
                    Point::new(0.0, 1.0),
                    true,
                )),
            ],
            true,
        );
        let shrunk = offset_contour(&slot, -1.5);
        assert!(!shrunk.segments.is_empty());

        let sq = rect(0.0, 0.0, 40.0, 40.0);
        let exp = apply_kerf(&sq, 0.5, 1);
        assert!(exp.bbox(0.05).width() > 40.5);
        let unchanged = apply_kerf(&sq, 0.5, -1);
        assert_eq!(unchanged.segments, sq.segments);
    }

    #[test]
    fn pcatsp_large_gls_preserves_precedence_and_route_rapid_detours() {
        let mut parts = Vec::new();
        for row in 0..3 {
            for col in 0..3 {
                let x = (col as f64) * 60.0;
                let y = (row as f64) * 60.0;
                let outer = rect(x, y, x + 40.0, y + 40.0);
                let hole = rect(x + 12.0, y + 12.0, x + 28.0, y + 28.0);
                parts.push(Part::new(
                    format!("p_{row}_{col}"),
                    vec![outer, hole],
                    Craft::default(),
                ));
            }
        }
        let doc = Document::new(parts, IndexMap::new());
        let ord = order_pcatsp(&doc, false);
        assert_eq!(ord.len(), 18);
        for pi in 0..9 {
            let hole_pos = ord.iter().position(|&k| k == (pi, 1)).unwrap();
            let outer_pos = ord.iter().position(|&k| k == (pi, 0)).unwrap();
            assert!(hole_pos < outer_pos, "part {pi}: hole must precede outer");
        }

        let obs = rect(20.0, 20.0, 60.0, 60.0);
        let path = route_rapid(Point::new(0.0, 40.0), Point::new(80.0, 40.0), &[obs], 2.0);
        assert!(
            path.len() >= 3,
            "rapid must detour around blocking obstacle: {path:?}"
        );
        assert_eq!(path[0], Point::new(0.0, 40.0));
        assert_eq!(*path.last().unwrap(), Point::new(80.0, 40.0));
    }

    #[test]
    fn tipping_stable_vs_tip_and_arrays_and_offline_roundtrip() {
        let bed = SlatBed {
            pitch_mm: 50.0,
            thickness_mm: 4.0,
            offset_mm: 0.0,
            angle_deg: 0.0,
        };
        let wide = rect(-10.0, 0.0, 60.0, 40.0);
        let r_ok = assess_tipping(&wide, &bed);
        assert!(r_ok.support_contacts >= 2 && !r_ok.will_tip);

        let gap = rect(10.0, 0.0, 20.0, 10.0);
        let r_tip = assess_tipping(&gap, &bed);
        assert_eq!(r_tip.support_contacts, 0);
        assert!(r_tip.will_tip);

        let p = Part::new("tile", vec![rect(0.0, 0.0, 10.0, 10.0)], Craft::default());
        assert_eq!(
            array_parts(
                &[p.clone()],
                &ArrayParams {
                    rows: 2,
                    cols: 3,
                    spacing_x: 15.0,
                    spacing_y: 15.0
                }
            )
            .len(),
            6
        );
        assert_eq!(
            circular_array_parts(&[p.clone()], 4, Point::new(50.0, 50.0), 360.0).len(),
            4
        );
        let sheet = rect(0.0, 0.0, 45.0, 25.0);
        assert!(!fill_polygon_array(&[p.clone()], &sheet, 2.0).is_empty());

        let mut layers = IndexMap::new();
        layers.insert(1, LayerParams::new(1));
        let doc = Document::new(vec![p], layers);
        let job = compile_job(
            &doc,
            &CamParams::default(),
            &Machine::default(),
            &ProcessConfig::default(),
            false,
        )
        .unwrap();
        let iter_decoded: Vec<Vec<u32>> = job.packed.iter_frames().map(|s| s.to_vec()).collect();
        assert_eq!(iter_decoded, job.packed.decode());
        assert_eq!(PackedWire::encode(&job.wire).decode(), job.wire);

        let tmp = tempfile::tempdir().unwrap();
        let enc_path = tmp.path().join("job.enc");
        export_offline(&enc_path, &job, &doc, b"<layers/>", b"jpg").unwrap();
        let bytes = std::fs::read(&enc_path).unwrap();
        let unpacked = unpack_offline(&bytes).unwrap();
        assert!(unpacked.parts.contains_key("_tempManuItem.olpf"));
        assert!(unpacked.parts.contains_key("_tempProcessInfo.olpi"));
    }
}
