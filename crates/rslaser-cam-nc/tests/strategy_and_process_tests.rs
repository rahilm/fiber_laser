//! Focused tests for multi-stage pierce sequencing, smooth pierce, gas/DA helpers,
//! `SpeedCurve` modulation, lead collision check/fix, auto lead placement, and slat-bed tipping.

use indexmap::{IndexMap, IndexSet};
use rslaser_cam_nc::cam::CamParams;
use rslaser_cam_nc::cam::collision::{
    LeadCheckParams, analyse as analyse_collisions, check_collisions, fix_lead_collisions,
};
use rslaser_cam_nc::cam::leadplace::{LeadRules, auto_place_leads, candidates};
use rslaser_cam_nc::cam::tipping::{
    BedModel, SlatBed, TipStrategy, analyse as analyse_tipping, apply as apply_tipping,
    assess_tipping, check_tipping_risks, fix_tipping_risks,
};
use rslaser_cam_nc::nc::{
    GasConfig, LayerSpeedCurve, Machine, ProcessConfig, ProcessSequencer, SeqState, compile_job,
    layer_curves, parse_curve_nodes_str, pierce_stage_count, slow_start_end,
};
use rslaser_model::{
    Contour, Craft, Document, LayerParams, LeadParams, Line, Part, Point, Segment,
};
use rslaser_protocol::manu::{CLS_PIERCE_END, CLS_PIERCE_START, SUB_DELAY, SUB_LASER};
use serde_json::json;

fn rect_contour(x0: f64, y0: f64, w: f64, h: f64) -> Contour {
    let pts = [
        Point::new(x0, y0),
        Point::new(x0 + w, y0),
        Point::new(x0 + w, y0 + h),
        Point::new(x0, y0 + h),
    ];
    Contour::new(
        (0..4)
            .map(|i| Segment::Line(Line::new(pts[i], pts[(i + 1) % 4])))
            .collect(),
        true,
    )
}

fn rect_part(name: &str, x0: f64, y0: f64, w: f64, h: f64, lead_len: f64) -> Part {
    let mut part = Part::new(
        name,
        vec![rect_contour(x0, y0, w, h)],
        Craft {
            layer: 1,
            lead_in: LeadParams {
                kind: if lead_len > 0.0 { 1 } else { 0 },
                angle_deg: 90.0,
                length: lead_len,
                radius: 1.0,
                at_corner: false,
            },
            ..Craft::default()
        },
    );
    part.layer = Some(1);
    part
}

fn make_colliding_doc() -> Document {
    let mut p0 = rect_part("Plate_A", 0.0, 0.0, 50.0, 30.0, 4.0);
    // Start at midpoint of top edge so a 4 mm outward lead-in reaches Plate_B at y = 33.
    p0.craft.start_param = Some((50.0 + 30.0 + 25.0) / 160.0);
    let p1 = rect_part("Plate_B", 0.0, 33.0, 50.0, 30.0, 4.0);
    let mut layers = IndexMap::new();
    layers.insert(1, LayerParams::new(1));
    Document::new(vec![p0, p1], layers)
}

fn bench_cfg() -> ProcessConfig {
    ProcessConfig {
        enabled: true,
        zf_type: 1,
        af_type: 0,
        af_axis: 4,
        zf_follow_speed: 200.0,
        zf_up_speed: 300.0,
        zf_dock_height: 10.0,
        crash_protect: false,
        crash_up_height: 5.0,
        crash_min_height: 1,
        laser_type: 0,
        laser_control: 1,
        laser_da_port: 1,
        do_laser: 1,
    }
}

fn decode_step_frame(frame: &[u32]) -> Option<(i8, i8, u16, u8, u16)> {
    let hdr = *frame.first()?;
    if (hdr & 0xFFFF) as u16 != 3000 || frame.len() < 3 {
        return None;
    }
    let w1 = frame[1];
    let w2 = frame[2];
    let dx = (w1 & 0xFF) as u8 as i8;
    let dy = ((w1 >> 8) & 0xFF) as u8 as i8;
    let duty = ((w1 >> 16) & 0xFF) as u8;
    let freq = (((w2 & 0xFFFF) << 8) | (w1 >> 24)) as u16;
    let power = (w2 >> 16) as u16;
    Some((dx, dy, freq, duty, power))
}

#[test]
fn pierce_stages_mapping_and_descending_multistage_emissions() {
    let expected = [
        (0, 0),
        (1, 0),
        (2, 1),
        (3, 2),
        (4, 3),
        (5, 0),
        (6, 4),
        (7, 5),
    ];
    for (mt, n) in expected {
        assert_eq!(pierce_stage_count(mt), n);
    }

    let seq = ProcessSequencer::new(bench_cfg(), false);
    for (manu_type, n_stages) in [(3, 2usize), (4, 3usize), (6, 4usize), (7, 5usize)] {
        let mut lp = LayerParams::new(1);
        let mut pm = IndexMap::new();
        pm.insert("GP.ManuType".to_string(), json!(manu_type));
        for s in 0..n_stages {
            pm.insert(format!("GP.DrillHeight{s}"), json!(2.0 + s as f64));
            pm.insert(format!("GP.DrillFocus{s}"), json!(0.5 * s as f64));
            pm.insert(format!("GP.DrillPower{s}"), json!(50 + s * 10));
            pm.insert(format!("GP.DrillFreq{s}"), json!(500 + s * 250));
            pm.insert(format!("GP.DrillGasType{s}"), json!(1));
            pm.insert(
                format!("GP.DrillGasPressure{s}"),
                json!(0.6 + s as f64 * 0.1),
            );
            pm.insert(format!("GP.DrillDelay{s}"), json!(200 + s * 100));
        }
        lp.extra.insert("process".to_string(), json!(pm));

        let items = seq.pierce_start(&lp);
        let starts: Vec<_> = items.iter().filter(|i| i.cls == CLS_PIERCE_START).collect();
        let ends: Vec<_> = items.iter().filter(|i| i.cls == CLS_PIERCE_END).collect();
        let want: Vec<u8> = (0..n_stages as u8).rev().collect();
        let got: Vec<u8> = starts.iter().map(|i| i.stage()).collect();
        assert_eq!(got, want);
        assert_eq!(ends.len(), n_stages);
        assert_ne!(starts[0].value & 0x100, 0);
        for later in &starts[1..] {
            assert_eq!(later.value & 0x100, 0);
        }
        assert!(
            items
                .iter()
                .filter(|i| i.cls == 1 && i.a == SUB_LASER)
                .count()
                >= n_stages
        );
        assert!(
            items
                .iter()
                .filter(|i| i.cls == 1 && i.a == SUB_DELAY && i.value > 0)
                .count()
                >= n_stages
        );

        let gas_cfg = GasConfig {
            gas_valves: [1, 2, 3, 0, 0, 0],
            ratio_da: [1, 1, 1],
            ..GasConfig::default()
        };
        let mut st = SeqState::default();
        let full = seq.pierce_sequence(&lp, &gas_cfg, &mut st);
        let full_starts: Vec<u8> = full
            .iter()
            .filter(|i| i.cls == CLS_PIERCE_START)
            .map(|i| i.stage())
            .collect();
        assert_eq!(full_starts, want);
        assert!(full.iter().any(|i| i.cls == 1 && i.a == 3 && i.value > 0));
    }
}

#[test]
fn smooth_pierce_slow_start_end_and_speed_curve_modulation() {
    let mut lp = LayerParams::new(2);
    lp.speed = 60.0;
    lp.duty_pct = 100.0;
    lp.frequency_hz = 5000.0;
    lp.extra.insert(
        "process".to_string(),
        json!({
            "GP.EnableSmoothPierce": true,
            "GP.SmoothPierceDrillTime_ms": 150,
            "GP.SmoothPierceDrillPower": 45,
            "GP.SmoothPierceDrillFreq": 800,
            "GP.UD_UpEnable": true,
            "GP.UD_UpLen": 5.0,
            "GP.UD_UpSpeed": 20.0,
            "GP.UD_DownEnable": false,
            "GP.PowerAdjustWithSpeed": true,
            "GP.PWMCurveNodes": "0,20;50,50;100,100",
            "GP.FreqAdjustWithSpeed": true,
            "GP.FreqCurveNodes": "0,25;50,60;100,100"
        }),
    );

    let seq = ProcessSequencer::new(bench_cfg(), false);
    let smooth_items = seq.pierce_start(&lp);
    assert_eq!(smooth_items[0].cls, CLS_PIERCE_START);
    assert_eq!(smooth_items[0].value & 0xF0, 0xE0);
    assert_eq!(smooth_items.last().unwrap().cls, CLS_PIERCE_END);

    let (up, down) = slow_start_end(&lp);
    assert!(up.is_some());
    assert!(down.is_none());
    assert_eq!(
        parse_curve_nodes_str("0,20;50,50;100,100"),
        vec![(0, 20), (50, 50), (100, 100)]
    );

    let collinear = LayerSpeedCurve::new(100.0, 100, &[(0, 0), (50, 50), (100, 100)], true);
    assert_eq!(collinear.segs.len(), 1);
    assert_eq!(collinear.eval(50.0), 50);

    let (dc, fc) = layer_curves(&lp);
    assert!(dc.is_some() && fc.is_some());

    let mut flat = LayerParams::new(1);
    flat.speed = 60.0;
    flat.duty_pct = 100.0;
    flat.frequency_hz = 5000.0;
    let mut curved = flat.clone();
    curved.extra.insert(
        "process".to_string(),
        json!({
            "GP.PowerAdjustWithSpeed": true,
            "GP.PWMCurveNodes": "0,20;50,50;100,100",
            "GP.FreqAdjustWithSpeed": true,
            "GP.FreqCurveNodes": "0,25;50,60;100,100"
        }),
    );

    let mk_doc = |layer: LayerParams| {
        let mut layers = IndexMap::new();
        layers.insert(1, layer);
        Document::new(vec![rect_part("Sq", 0.0, 0.0, 40.0, 40.0, 0.0)], layers)
    };
    let flat_job = compile_job(
        &mk_doc(flat),
        &CamParams::default(),
        &Machine::default(),
        &ProcessConfig::default(),
        false,
    )
    .unwrap();
    let curved_job = compile_job(
        &mk_doc(curved),
        &CamParams::default(),
        &Machine::default(),
        &ProcessConfig::default(),
        false,
    )
    .unwrap();

    let duties_flat: IndexSet<u8> = flat_job
        .wire
        .iter()
        .filter_map(|f| decode_step_frame(f))
        .filter(|(_, _, _, d, _)| *d > 0)
        .map(|(_, _, _, d, _)| d)
        .collect();
    let duties_curved: IndexSet<u8> = curved_job
        .wire
        .iter()
        .filter_map(|f| decode_step_frame(f))
        .filter(|(_, _, _, d, _)| *d > 0)
        .map(|(_, _, _, d, _)| d)
        .collect();
    let freqs_curved: IndexSet<u16> = curved_job
        .wire
        .iter()
        .filter_map(|f| decode_step_frame(f))
        .filter(|(_, _, _, d, _)| *d > 0)
        .map(|(_, _, f, _, _)| f)
        .collect();

    assert_eq!(duties_flat.len(), 1);
    assert!(duties_curved.len() > 1, "duties: {duties_curved:?}");
    assert!(freqs_curved.len() > 1, "freqs: {freqs_curved:?}");
}

#[test]
fn collision_check_fix_and_auto_place_leads_resolve_close_parts() {
    let mut doc = make_colliding_doc();
    let before = check_collisions(&doc, &[], 0.5);
    assert!(!before.is_empty(), "expected initial lead-in collision");
    assert!(!analyse_collisions(&doc, None, &LeadCheckParams::default()).is_empty());

    let rep = fix_lead_collisions(&mut doc, &LeadCheckParams::default(), None);
    assert!(!rep.found.is_empty());
    assert!(rep.remaining.is_empty(), "remaining: {:?}", rep.remaining);
    assert!(check_collisions(&doc, &[], 0.5).is_empty());

    let mut doc2 = make_colliding_doc();
    let old_start = doc2.parts[0].craft.start_param;
    let cands = candidates(&doc2.parts[0].contours[0], &LeadRules::default());
    assert!(!cands.is_empty());
    let changed = auto_place_leads(&mut doc2, &LeadRules::default(), 0.5, true);
    assert!(changed >= 1);
    assert_ne!(doc2.parts[0].craft.start_param, old_start);
    assert!(check_collisions(&doc2, &[], 0.5).is_empty());
}

#[test]
fn tipping_check_and_fix_mitigate_narrow_high_aspect_part() {
    let narrow = rect_part("NarrowStrip", 19.0, 0.0, 12.0, 90.0, 1.5);
    let bed = SlatBed::default();
    let risk = assess_tipping(&narrow.contours[0], &bed);
    assert!(risk.will_tip);

    let mut layers = IndexMap::new();
    layers.insert(1, LayerParams::new(1));
    let mut doc = Document::new(vec![narrow], layers);

    let risks = check_tipping_risks(&doc, &bed);
    assert_eq!(risks.len(), 1);
    assert!(risks[0].needs_mitigation());

    let model = BedModel::default();
    let analysed = analyse_tipping(&doc, &model);
    assert_eq!(analysed.len(), 1);
    assert!(analysed[0].at_risk());

    let rep = fix_tipping_risks(&mut doc, &bed, TipStrategy::Joint, 0.5, true);
    assert_eq!(rep.joints.len(), 1);
    assert!(!doc.parts[0].craft.micro_joints.is_empty());
    assert_eq!(
        doc.parts[0].craft.extra.get("tip_mitigation"),
        Some(&json!("joint"))
    );
    assert!(check_tipping_risks(&doc, &bed).is_empty());

    let mut doc_last = Document::new(
        vec![rect_part("NarrowStrip2", 19.0, 0.0, 12.0, 90.0, 1.5)],
        IndexMap::new(),
    );
    let rep_last = apply_tipping(&mut doc_last, &model, TipStrategy::Last, 0.5, true);
    assert_eq!(rep_last.last, vec![0]);
    assert_eq!(doc_last.parts[0].extra.get("cut_phase"), Some(&json!(1)));
}
