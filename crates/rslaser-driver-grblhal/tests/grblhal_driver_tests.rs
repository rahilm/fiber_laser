//! Comprehensive unit, integration, fault-injection, and property tests for `rslaser-driver-grblhal`.

use proptest::prelude::*;
use rslaser_driver_grblhal::{
    GRBL_DEFAULT_RX_BYTES, GrblCompiledLine, GrblCompiledProgram, GrblHalClassifier,
    GrblHalCompiler, GrblHalDriver, GrblHalSession, GrblHalSimulator, GrblResponse, GrblState,
    RT_CYCLE_START, RT_FEED_HOLD, RT_JOG_CANCEL, RT_SOFT_RESET, RT_STATUS_QUERY,
    alarm_entry_from_code, parse_response_line, parse_status_report, sha256_hex,
};
use rslaser_hal::{
    CanonicalJobIr, Clock, Cmd, CompiledArtifact, DriverCommandClassifier, DriverSession,
    EndpointUri, GuardedLink, HalError, JobBackendCompiler, JobRunMode, MachineDriver, MachineMode,
    MachineProfile, ManualClock, PreemptSignal, SealedTransport, SimBackend, SimStepper,
    SimStreamPair, SimStreamTransport, StartGateToken, StreamOptions, StreamOutcome,
    StreamTransport, StreamUpdate, SystemClock,
};
use rslaser_model::{
    Arc as GeomArc, Contour, Craft, Document, LayerParams, Line, Part, Point, Segment,
};
use rslaser_toolpath::{CutArc, CutBlock, CutMove, MotionItem, Pierce, Rapid, ToolpathPlan};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

/// Test harness implementing [`GuardedLink`] over a [`SealedTransport`] with a controllable
/// armed/disarmed gate matching the Safety Core invariants.
struct TestGuardedLink {
    transport: SealedTransport,
    classifier: Arc<dyn DriverCommandClassifier>,
    guarded_outputs: Vec<u32>,
    armed: bool,
    allow_motion: bool,
    halt_count: AtomicU64,
    preempt: Arc<PreemptSignal>,
    audited: Vec<(Vec<u8>, Cmd)>,
    refused: Vec<(Vec<u8>, Cmd)>,
    max_chunk_seen: usize,
}

impl TestGuardedLink {
    fn new(
        transport: SealedTransport,
        classifier: Arc<dyn DriverCommandClassifier>,
        guarded_outputs: Vec<u32>,
    ) -> Self {
        let preempt = transport.preempt_signal();
        Self {
            transport,
            classifier,
            guarded_outputs,
            armed: true,
            allow_motion: true,
            halt_count: AtomicU64::new(0),
            preempt,
            audited: Vec::new(),
            refused: Vec::new(),
            max_chunk_seen: 0,
        }
    }

    fn set_armed(&mut self, armed: bool, allow_motion: bool) {
        self.armed = armed;
        self.allow_motion = allow_motion;
    }
}

impl GuardedLink for TestGuardedLink {
    fn check_and_audit(&mut self, raw_cmd: &[u8]) -> Result<Cmd, HalError> {
        let cmd = self.classifier.classify_raw(raw_cmd, &self.guarded_outputs);
        self.audited.push((raw_cmd.to_vec(), cmd));
        // HALT and READ are never refused in any safety state.
        if cmd.contains(Cmd::HALT) && !cmd.contains(Cmd::EMISSION) && !cmd.contains(Cmd::MOTION) {
            return Ok(cmd);
        }
        if cmd == Cmd::READ {
            return Ok(cmd);
        }
        if cmd.contains(Cmd::EMISSION) && !self.armed {
            self.refused.push((raw_cmd.to_vec(), cmd));
            return Err(HalError::SafetyRefused(format!(
                "emission refused while disarmed: {}",
                self.classifier.describe_raw(raw_cmd)
            )));
        }
        if cmd.contains(Cmd::MOTION) && !self.allow_motion {
            self.refused.push((raw_cmd.to_vec(), cmd));
            return Err(HalError::SafetyRefused(format!(
                "motion refused while disarmed: {}",
                self.classifier.describe_raw(raw_cmd)
            )));
        }
        Ok(cmd)
    }

    fn can_resend(&self, start_halt_count: u64) -> bool {
        self.halt_count.load(Ordering::Acquire) == start_halt_count
    }

    fn halt_count(&self) -> u64 {
        self.halt_count.load(Ordering::Acquire)
    }

    fn preempt_signal(&self) -> Arc<PreemptSignal> {
        Arc::clone(&self.preempt)
    }

    fn write_stream_preemptible(
        &mut self,
        data: &[u8],
        max_chunk: usize,
    ) -> Result<usize, HalError> {
        if max_chunk > self.max_chunk_seen {
            self.max_chunk_seen = max_chunk;
        }
        let preempt = Arc::clone(&self.preempt);
        let stream = self
            .transport
            .as_stream_mut()
            .ok_or_else(|| HalError::Unsupported("not a stream".into()))?;
        stream.write_preemptible(data, max_chunk, &preempt)
    }

    fn read_stream_line(
        &mut self,
        max_bytes: usize,
        timeout: Duration,
    ) -> Result<Option<Vec<u8>>, HalError> {
        let stream = self
            .transport
            .as_stream_mut()
            .ok_or_else(|| HalError::Unsupported("not a stream".into()))?;
        stream.read_line_bounded(max_bytes, timeout)
    }

    fn write_priority_halt(&mut self, data: &[u8]) -> Result<(), HalError> {
        let stream = self
            .transport
            .as_stream_mut()
            .ok_or_else(|| HalError::Unsupported("not a stream".into()))?;
        stream.write_priority_halt(data)
    }
}

fn sim_profile(id: &str) -> MachineProfile {
    MachineProfile::grblhal_default(
        id,
        "Test grblHAL",
        EndpointUri::Sim {
            instance_id: id.to_string(),
        },
    )
}

fn open_manual_sim(
    profile: &MachineProfile,
) -> (
    Arc<ManualClock>,
    Arc<GrblHalSimulator>,
    GrblHalSession,
    TestGuardedLink,
    SimStreamTransport,
) {
    let clock = ManualClock::new(1000.0, 0.002);
    let (host, dev) = SimStreamPair::new(Arc::clone(&clock) as Arc<dyn Clock>);
    let host_tap = host.clone();
    let sim = GrblHalSimulator::new(dev, Arc::clone(&clock) as Arc<dyn Clock>, profile);
    clock.attach_stepper(Arc::clone(&sim) as Arc<dyn SimStepper>);

    let driver = GrblHalDriver::new();
    let caps = driver.static_capabilities();
    let session = GrblHalSession::new(
        profile.clone(),
        caps,
        Arc::clone(&clock) as Arc<dyn Clock>,
        None,
    );
    let sealed = SealedTransport::from_stream(profile.endpoint.clone(), Box::new(host));
    let link = TestGuardedLink::new(sealed, driver.classifier(), profile.guarded_outputs.clone());
    (clock, sim, session, link, host_tap)
}

fn make_sample_job_ir(run_mode: JobRunMode, contours: usize) -> CanonicalJobIr {
    let mut layers = BTreeMap::new();
    let mut l1 = LayerParams::new(1);
    l1.speed = 50.0; // 50 mm/s = 3000 mm/min
    l1.power_pct = 60.0;
    layers.insert(1, l1);

    let mut blocks = Vec::new();
    for c in 0..contours {
        let ox = (c as f64) * 25.0;
        let p0 = Point::new(ox, 0.0);
        let p1 = Point::new(ox + 20.0, 0.0);
        let p2 = Point::new(ox + 20.0, 10.0);
        let p3 = Point::new(ox, 10.0);
        let items = vec![
            MotionItem::Rapid(Rapid::new(Point::origin(), p0, true)),
            MotionItem::Pierce(Pierce {
                point: p0,
                layer: 1,
                time_s: 0.02,
                stages: Vec::new(),
            }),
            MotionItem::CutMove(CutMove::new(p0, p1, 50.0, 1, true)),
            MotionItem::CutMove(CutMove::new(p1, p2, 50.0, 1, true)),
            MotionItem::CutMove(CutMove::new(p2, p3, 50.0, 1, false)), // micro-joint -> S0
            MotionItem::CutMove(CutMove::new(p3, p0, 50.0, 1, true)),
            MotionItem::LaserOff,
        ];
        blocks.push(CutBlock::new(0, c, 1, items));
    }

    CanonicalJobIr {
        job_id: "sample-multi".to_string(),
        run_mode,
        selected_only: false,
        document: None,
        plan: ToolpathPlan::from_blocks(blocks),
        layers,
        start_mm: [0.0, 0.0, 0.0],
        speed_override_pct: 100.0,
        power_override_pct: 100.0,
        ..CanonicalJobIr::default()
    }
}

fn make_doc_fallback_ir(run_mode: JobRunMode) -> CanonicalJobIr {
    let mut doc = Document::default();
    let mut l1 = LayerParams::new(1);
    l1.speed = 40.0;
    l1.power_pct = 80.0;
    doc.layers.insert(1, l1);

    // Selected part: CCW semicircle from (10, 0) to (-10, 0) around (0, 0) => max Y = 10.
    let arc_seg = Segment::Arc(GeomArc::new(
        Point::new(10.0, 0.0),
        Point::new(-10.0, 0.0),
        Point::new(0.0, 0.0),
        true,
    ));
    let close_seg = Segment::Line(Line::new(Point::new(-10.0, 0.0), Point::new(10.0, 0.0)));
    let mut p_sel = Part::new(
        "sel",
        vec![Contour::new(vec![arc_seg, close_seg], true)],
        Craft::default(),
    );
    p_sel.selected = true;
    doc.parts.push(p_sel);

    // Unselected part far away (excluded when `selected_only == true`).
    let mut p_unsel = Part::new(
        "unsel",
        vec![Contour::new(
            vec![Segment::Line(Line::new(
                Point::new(200.0, 200.0),
                Point::new(250.0, 200.0),
            ))],
            false,
        )],
        Craft::default(),
    );
    p_unsel.selected = false;
    doc.parts.push(p_unsel);

    CanonicalJobIr {
        job_id: "doc-fallback".to_string(),
        run_mode,
        selected_only: true,
        document: Some(doc),
        plan: ToolpathPlan::default(),
        layers: BTreeMap::new(),
        ..CanonicalJobIr::default()
    }
}

// ---------------------------------------------------------------------------
// 1. Classifier & Fail-Closed Tests
// ---------------------------------------------------------------------------

#[test]
fn classifier_realtime_and_fail_closed_rules() {
    let cls = GrblHalClassifier::new();
    let guarded = [1u32, 2];

    assert_eq!(cls.classify_raw(&[RT_SOFT_RESET], &guarded), Cmd::HALT);
    assert_eq!(cls.classify_raw(&[RT_FEED_HOLD], &guarded), Cmd::HALT);
    assert_eq!(cls.classify_raw(&[RT_JOG_CANCEL], &guarded), Cmd::HALT);
    assert_eq!(cls.classify_raw(&[RT_STATUS_QUERY], &guarded), Cmd::READ);
    assert_eq!(cls.classify_raw(&[RT_CYCLE_START], &guarded), Cmd::MOTION);

    for off in [
        b"M5".as_slice(),
        b"S0",
        b"M5 S0",
        b"M5 S0\n",
        b"M2",
        b"M30",
        b"m5 (ok) s0\r\n",
    ] {
        assert_eq!(cls.classify_raw(off, &guarded), Cmd::HALT, "line={off:?}");
    }

    for q in [b"$$".as_slice(), b"$I", b"$G", b"$#"] {
        assert_eq!(cls.classify_raw(q, &guarded), Cmd::READ);
    }

    assert_eq!(cls.classify_raw(b"M3 S500", &guarded), Cmd::EMISSION);
    assert_eq!(cls.classify_raw(b"M4 S0", &guarded), Cmd::EMISSION);
    assert_eq!(cls.classify_raw(b"M4 S250", &guarded), Cmd::EMISSION);
    assert_eq!(cls.classify_raw(b"S10", &guarded), Cmd::EMISSION);
    assert_eq!(cls.classify_raw(b"M5 S500", &guarded), Cmd::EMISSION);
    assert_eq!(cls.classify_raw(b"M3 M5", &guarded), Cmd::EMISSION);
    assert_eq!(
        cls.classify_raw(b"G1 X10 Y20 F1200 S500", &guarded),
        Cmd::MOTION | Cmd::EMISSION
    );
    assert_eq!(
        cls.classify_raw(b"G2 X10 Y0 I5 J0 F600 S300", &guarded),
        Cmd::MOTION | Cmd::EMISSION
    );

    for m in [
        b"G0 X10 Y20 S0".as_slice(),
        b"G1 X10 Y20 F1200 S0",
        b"G3 X0 Y10 I-5 J0 S0",
        b"$H",
        b"$HX",
        b"$J=G91 G21 X10 F1000",
        b"G28",
        b"G30",
        b"X5 Y5",
        b"G21",
        b"G90",
        b"G91",
        b"G54",
        b"G59.1",
    ] {
        let got = cls.classify_raw(m, &guarded);
        assert!(got.contains(Cmd::MOTION), "line={m:?} got={got:?}");
        assert!(!got.contains(Cmd::EMISSION), "line={m:?} got={got:?}");
        assert!(!got.contains(Cmd::HALT), "line={m:?} got={got:?}");
    }

    for cfg in [
        b"G10 L20 P1 X0 Y0".as_slice(),
        b"G92 X0 Y0",
        b"$32=1",
        b"$130=600.0",
        b"$X",
    ] {
        assert_eq!(cls.classify_raw(cfg, &guarded), Cmd::CONFIG, "line={cfg:?}");
    }

    assert_eq!(cls.classify_raw(b"M7", &guarded), Cmd::IO);
    assert_eq!(cls.classify_raw(b"M8", &guarded), Cmd::IO);
    assert_eq!(cls.classify_raw(b"M9", &guarded), Cmd::IO | Cmd::HALT);
    assert_eq!(cls.classify_raw(b"M64 P3", &guarded), Cmd::IO);
    assert_eq!(cls.classify_raw(b"M65 P3", &guarded), Cmd::IO | Cmd::HALT);
    assert_eq!(cls.classify_raw(b"M64 P1", &guarded), Cmd::EMISSION);
    assert_eq!(cls.classify_raw(b"M62 P2", &guarded), Cmd::EMISSION);
    assert_eq!(cls.classify_raw(b"M65 P1", &guarded), Cmd::IO | Cmd::HALT);
    assert_eq!(cls.classify_raw(b"M7", &[7]), Cmd::EMISSION);
    assert_eq!(cls.classify_raw(b"M8", &[8]), Cmd::EMISSION);

    for bad in [
        b"".as_slice(),
        b"   \t ",
        b"(comment only)",
        b"\xff\xfe\xfd",
        b"M5\nM3 S1000\n",
        b"\x18M5 S0\n",
        b"M5 \x00 S0",
        b"M5 \x85",
        b"G0 X10 !",
        b"G99 X10",
        b"M99",
        b"S-5",
        b"M64",
        b"M64 P1.5",
        b"M5 (M3 S100",
        b"$J=G91 X10 M3 S500",
        b"$J=G1 X10 F1000",
        b"$UNKNOWN",
        b"Q123",
    ] {
        assert_eq!(
            cls.classify_raw(bad, &guarded),
            Cmd::fail_closed(),
            "expected fail_closed for {bad:?}"
        );
    }
}

proptest! {
    #[test]
    fn prop_classifier_never_allows_positive_s_or_m3_m4_as_halt(
        power in 1u32..=1000u32,
        x in -500.0f64..500.0f64,
        y in -500.0f64..500.0f64,
    ) {
        let cls = GrblHalClassifier::new();
        let line = format!("G1 X{x:.3} Y{y:.3} F1200 S{power}");
        let got = cls.classify_raw(line.as_bytes(), &[1, 2]);
        prop_assert!(got.contains(Cmd::EMISSION));
        prop_assert!(got.contains(Cmd::MOTION));
        prop_assert!(!got.contains(Cmd::HALT));

        let m_line = format!("M{} S0", if power & 1 == 0 { 3 } else { 4 });
        let got_m = cls.classify_raw(m_line.as_bytes(), &[1, 2]);
        prop_assert!(got_m.contains(Cmd::EMISSION));
        prop_assert!(!got_m.contains(Cmd::HALT));
    }

    #[test]
    fn prop_classifier_control_bytes_always_fail_closed(
        prefix in "[A-Z0-9 ]{0,8}",
        ctrl in prop_oneof![0x00u8..=0x08u8, 0x0Au8..=0x1Fu8, 0x7Fu8..=0xFFu8],
        suffix in "[A-Z0-9 ]{0,8}",
    ) {
        let mut raw = prefix.into_bytes();
        raw.push(ctrl);
        raw.extend_from_slice(suffix.as_bytes());
        if raw.len() > 1 && !(ctrl == b'\n' && suffix.is_empty()) && !(ctrl == b'\r' && suffix.is_empty()) {
            let cls = GrblHalClassifier::new();
            prop_assert_eq!(cls.classify_raw(&raw, &[1, 2]), Cmd::fail_closed());
        }
    }
}

// ---------------------------------------------------------------------------
// 2. Protocol & SHA-256 Tests
// ---------------------------------------------------------------------------

#[test]
fn protocol_parsing_alarms_and_sha256() {
    let st = parse_status_report(
        "<Run|MPos:12.500,34.250,1.000|Bf:14,96|FS:3000,600|Pn:D|Ov:100,100,100>",
    )
    .expect("status");
    assert_eq!(st.state, GrblState::Run);
    assert_eq!(st.machine_pos(), [12.5, 34.25, 1.0]);
    assert_eq!(st.planner_blocks_avail, Some(14));
    assert_eq!(st.rx_bytes_avail, Some(96));
    assert_eq!(st.feed_mm_min, Some(3000.0));
    assert_eq!(st.spindle_s, Some(600.0));
    assert_eq!(st.pins, "D");
    assert_eq!(st.overrides, Some([100.0, 100.0, 100.0]));

    for (raw, expected_mode) in [
        ("<Idle|MPos:0,0,0>", MachineMode::Idle),
        ("<Hold:0|MPos:1,2,0>", MachineMode::Paused),
        ("<Hold:1|MPos:1,2,0>", MachineMode::Paused),
        ("<Jog|MPos:1,2,0>", MachineMode::Jogging),
        ("<Alarm|MPos:1,2,0>", MachineMode::Alarm),
        ("<Door:0|MPos:1,2,0>", MachineMode::Alarm),
        ("<Door:3|MPos:1,2,0>", MachineMode::Alarm),
        ("<Check|MPos:0,0,0>", MachineMode::Idle),
        ("<Home|MPos:0,0,0>", MachineMode::Homing),
        ("<Sleep|MPos:0,0,0>", MachineMode::Offline),
    ] {
        match parse_response_line(raw) {
            GrblResponse::Status(s) => assert_eq!(s.state.to_machine_mode(), expected_mode),
            other => panic!("expected status for {raw}, got {other:?}"),
        }
    }

    assert_eq!(parse_response_line("ok\r\n"), GrblResponse::Ok);
    assert_eq!(parse_response_line("error:11"), GrblResponse::Error(11));
    assert_eq!(parse_response_line("ALARM:1"), GrblResponse::Alarm(1));
    assert_eq!(
        parse_response_line("[MSG:Reset to continue]"),
        GrblResponse::Message("Reset to continue".to_string())
    );
    assert_eq!(
        parse_response_line("$32=1"),
        GrblResponse::Setting {
            id: 32,
            value: 1.0,
            raw: "1".to_string()
        }
    );

    for code in 1..=11u32 {
        let entry = alarm_entry_from_code(code, 42.0);
        assert_eq!(entry.code, code);
        assert!(!entry.text.is_empty());
        assert_eq!(entry.timestamp_s, 42.0);
    }
    assert!(
        alarm_entry_from_code(1, 0.0)
            .text
            .to_lowercase()
            .contains("hard limit")
    );
    assert!(
        alarm_entry_from_code(2, 0.0)
            .text
            .to_lowercase()
            .contains("soft limit")
    );
    assert!(
        alarm_entry_from_code(3, 0.0)
            .text
            .to_lowercase()
            .contains("abort")
    );

    // NIST FIPS 180-4 SHA-256 test vectors.
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

// ---------------------------------------------------------------------------
// 3. Compiler Tests (Cut, DryRun, Frame, Doc Fallback, Arc Extent, Audit)
// ---------------------------------------------------------------------------

#[test]
fn compiler_cut_dryrun_frame_arcs_and_audit() {
    let profile = sim_profile("cmp");
    let compiler = GrblHalCompiler::new();
    assert_eq!(compiler.driver_kind(), "grblhal");

    let cut_ir = make_sample_job_ir(JobRunMode::Cut, 2);
    let cut_art = compiler.compile(&cut_ir, &profile).expect("compile cut");
    let cut_prog = cut_art.downcast_ref::<GrblCompiledProgram>().unwrap();
    assert_eq!(cut_prog.lines[0].text, "G21");
    assert_eq!(cut_prog.lines[1].text, "G90");
    assert_eq!(cut_prog.lines[2].text, "M5 S0");
    assert_eq!(cut_prog.lines.last().unwrap().text, "M5 S0");
    assert!(cut_prog.lines.iter().any(|l| l.text.starts_with("M4 S600")));
    assert!(cut_prog.lines.iter().any(|l| l.text.starts_with("G4 P")));
    assert!(
        cut_prog
            .lines
            .iter()
            .any(|l| l.text.starts_with("G1 ") && l.text.contains("S0"))
    );
    assert_eq!(cut_prog.artifact_digest.len(), 64);
    assert_eq!(cut_prog.artifact_digest, cut_art.metadata().sha256_hex);

    let cut_audit = compiler
        .audit_emission(&cut_art, &profile.guarded_outputs)
        .expect("audit cut");
    assert!(cut_audit.emits);
    assert!(cut_audit.has_laser_on);
    assert!((cut_audit.max_power_pct - 60.0).abs() < 1e-6);

    let samples = compiler.timeline_samples(&cut_art, 40);
    assert_eq!(samples.len(), 40);
    assert!(
        samples
            .iter()
            .any(|p| p.emitting && (p.power_pct - 60.0).abs() < 1e-6)
    );
    assert!(samples.iter().any(|p| !p.emitting));

    // DryRun must be strictly non-emitting.
    let dry_ir = make_sample_job_ir(JobRunMode::DryRun, 2);
    let dry_art = compiler.compile(&dry_ir, &profile).expect("compile dry");
    let dry_audit = compiler
        .audit_emission(&dry_art, &profile.guarded_outputs)
        .expect("audit dry");
    assert!(!dry_audit.emits);
    assert!(!dry_audit.has_laser_on);
    assert_eq!(dry_audit.max_power_pct, 0.0);

    // Frame mode with document fallback and semicircle arc quadrant extremum.
    let doc_frame_ir = make_doc_fallback_ir(JobRunMode::Frame);
    let frame_art = compiler
        .compile(&doc_frame_ir, &profile)
        .expect("compile frame");
    let frame_audit = compiler
        .audit_emission(&frame_art, &profile.guarded_outputs)
        .expect("audit frame");
    assert!(!frame_audit.emits);
    let (ext_min, ext_max) = compiler
        .compiled_extent_mm(&frame_art)
        .expect("frame extent");
    assert!((ext_min[0] - (-10.0)).abs() < 1e-3);
    assert!((ext_min[1] - 0.0).abs() < 1e-3);
    assert!((ext_max[0] - 10.0).abs() < 1e-3);
    assert!((ext_max[1] - 10.0).abs() < 1e-3);

    // Document fallback in Cut mode emits G3 and respects `selected_only`.
    let doc_cut_ir = make_doc_fallback_ir(JobRunMode::Cut);
    let doc_cut_art = compiler
        .compile(&doc_cut_ir, &profile)
        .expect("compile doc cut");
    let doc_prog = doc_cut_art.downcast_ref::<GrblCompiledProgram>().unwrap();
    assert!(doc_prog.lines.iter().any(|l| l.text.starts_with("G3 ")));
    let (_, doc_max) = compiler
        .compiled_extent_mm(&doc_cut_art)
        .expect("doc extent");
    assert!((doc_max[0] - 10.0).abs() < 1e-3);
    assert!((doc_max[1] - 10.0).abs() < 1e-3);

    // Direct ToolpathPlan CutArc covering 3 quadrants.
    let mut arc_ir = CanonicalJobIr::default();
    arc_ir.run_mode = JobRunMode::Cut;
    arc_ir.plan = ToolpathPlan::from_items(vec![
        MotionItem::Rapid(Rapid::new(Point::origin(), Point::new(10.0, 0.0), true)),
        MotionItem::CutArc(CutArc {
            start: Point::new(10.0, 0.0),
            end: Point::new(0.0, -10.0),
            center: Point::new(0.0, 0.0),
            ccw: true,
            feed: 30.0,
            layer: 1,
            laser: true,
        }),
    ]);
    let arc_art = compiler.compile(&arc_ir, &profile).expect("compile arc");
    let (amin, amax) = compiler.compiled_extent_mm(&arc_art).expect("arc extent");
    assert!((amin[0] - (-10.0)).abs() < 1e-3);
    assert!((amin[1] - (-10.0)).abs() < 1e-3);
    assert!((amax[0] - 10.0).abs() < 1e-3);
    assert!((amax[1] - 10.0).abs() < 1e-3);

    // Tampered artifact claiming non-emitting MUST still be caught by independent audit_emission.
    let mut tampered = doc_prog.clone();
    for line in &mut tampered.lines {
        line.emitting = false;
        line.power_pct = 0.0;
    }
    tampered.lines.push(GrblCompiledLine {
        text: "M64 P1".to_string(),
        byte_len: 7,
        dt_s: 0.0,
        cursor: Default::default(),
        power_pct: 0.0,
        emitting: false,
    });
    let tampered_art = CompiledArtifact::new(doc_cut_art.metadata().clone(), tampered);
    let tampered_audit = compiler
        .audit_emission(&tampered_art, &profile.guarded_outputs)
        .expect("audit tampered");
    assert!(tampered_audit.emits);
    assert!(tampered_audit.guarded_outputs_hit.contains(&1));
}

// ---------------------------------------------------------------------------
// 4. Handshake Tests ($32=1 pass, $32=0 refuse, dry_run_only bypass)
// ---------------------------------------------------------------------------

#[test]
fn handshake_verifies_laser_mode_and_soft_limits() {
    let profile = sim_profile("hs-ok");
    let (_clock, sim, mut session, mut link, _tap) = open_manual_sim(&profile);

    let caps = session.handshake(&mut link).expect("handshake $32=1");
    assert!(session.is_handshaked());
    assert_eq!(caps.work_envelope_mm.1, [600.0, 400.0, 80.0]);
    assert_eq!(caps.axis("X").unwrap().max_limit, Some(600.0));
    assert_eq!(caps.axis("Y").unwrap().max_limit, Some(400.0));
    assert_eq!(caps.axis("Z").unwrap().max_limit, Some(80.0));

    // Disable $32 -> handshake MUST refuse unless dry_run_only is true.
    sim.set_laser_mode_setting(false);
    let err = session.handshake(&mut link).expect_err("must refuse $32=0");
    match err {
        HalError::Protocol(msg) => assert!(msg.contains("$32=1"), "got: {msg}"),
        other => panic!("expected Protocol error, got {other:?}"),
    }

    let mut dry_profile = profile.clone();
    dry_profile
        .driver_params
        .insert("dry_run_only".to_string(), toml::Value::Boolean(true));
    let driver = GrblHalDriver::new();
    let mut dry_session = GrblHalSession::new(
        dry_profile,
        driver.static_capabilities(),
        Arc::new(SystemClock::new()),
        None,
    );
    dry_session
        .handshake(&mut link)
        .expect("dry_run_only bypasses $32=0");
}

// ---------------------------------------------------------------------------
// 5. Character-Counting 128-Byte RX Window & PlannerLookaheadCap Streaming
// ---------------------------------------------------------------------------

#[test]
fn streaming_respects_128_byte_rx_window_and_lookahead_cap() {
    let profile = sim_profile("stream-cc");
    let (_clock, sim, mut session, mut link, _tap) = open_manual_sim(&profile);
    session.handshake(&mut link).expect("handshake");

    // 8 contours yields > 1,100 bytes and > 40 motion blocks, stressing both 128 B RX and 16-block planner.
    let compiler = GrblHalCompiler::new();
    let ir = make_sample_job_ir(JobRunMode::Cut, 8);
    let artifact = compiler.compile(&ir, &profile).expect("compile");
    let prog = artifact.downcast_ref::<GrblCompiledProgram>().unwrap();
    assert!(prog.total_wire_bytes() > 800);
    assert!(prog.lines.len() > 40);

    let mut updates: Vec<StreamUpdate> = Vec::new();
    let options = StreamOptions {
        max_buffer_ms: 250,
        chunk_size_bytes: 16,
        poll_interval_ms: 15,
        ..StreamOptions::default()
    };
    let token = StartGateToken::mint_for_gate(1, true);
    let outcome = session
        .stream_job(&mut link, &artifact, options, token, &mut |u| {
            updates.push(u);
        })
        .expect("stream_job");

    assert_eq!(outcome, StreamOutcome::Completed);
    let snap = sim.snapshot();
    assert_eq!(snap.rx_overflow_count, 0, "RX buffer overflowed!");
    assert!(
        snap.peak_rx_bytes <= GRBL_DEFAULT_RX_BYTES,
        "peak RX {} exceeded {GRBL_DEFAULT_RX_BYTES}",
        snap.peak_rx_bytes
    );
    assert!(!snap.emitting, "laser must be off after completion");
    assert_eq!(snap.active_spindle_s, 0.0);
    assert!(!updates.is_empty());
    assert!((updates.last().unwrap().progress - 1.0).abs() < 1e-9);
    for u in &updates {
        if let Some(used) = u.buffer.rx_bytes_used {
            assert!(used <= GRBL_DEFAULT_RX_BYTES);
        }
        if let (Some(used_ms), Some(cap_ms)) = (u.buffer.used_ms, u.buffer.capacity_ms) {
            if u.buffer.queued_blocks.unwrap_or(0) > 1 {
                assert!(
                    used_ms <= cap_ms + 1e-6,
                    "lookahead {used_ms} ms exceeded cap {cap_ms} ms"
                );
            }
        }
    }

    // Dry-run option MUST refuse a Cut artifact with SafetyRefused.
    let dry_opts = StreamOptions {
        dry_run: true,
        ..StreamOptions::default()
    };
    let err = session
        .stream_job(
            &mut link,
            &artifact,
            dry_opts,
            StartGateToken::mint_for_gate(2, false),
            &mut |_| {},
        )
        .expect_err("dry_run must refuse Cut artifact");
    assert!(matches!(err, HalError::SafetyRefused(_)));
}

#[test]
fn simulator_enforces_128_byte_rx_overflow_error_11() {
    let profile = sim_profile("rx-ovf");
    let clock = ManualClock::new(1000.0, 0.002);
    let (mut host, dev) = SimStreamPair::new(Arc::clone(&clock) as Arc<dyn Clock>);
    let sim = GrblHalSimulator::new(dev, Arc::clone(&clock) as Arc<dyn Clock>, &profile);
    let preempt = PreemptSignal::new();

    // Flood 240 bytes in a single unthrottled burst (no credit tracking).
    let mut flood = Vec::new();
    for i in 0..12 {
        flood.extend_from_slice(format!("G1 X{i}.000 Y1.000\n").as_bytes());
    }
    assert!(flood.len() > GRBL_DEFAULT_RX_BYTES);
    host.write_preemptible(&flood, 64, &preempt)
        .expect("flood write");
    SimBackend::step(sim.as_ref(), 0.001);

    assert!(sim.snapshot().rx_overflow_count > 0);
    let mut saw_err_11 = false;
    while let Some(line) = host
        .read_line_bounded(128, Duration::from_millis(5))
        .expect("read")
    {
        if String::from_utf8_lossy(&line).trim() == "error:11" {
            saw_err_11 = true;
            break;
        }
    }
    assert!(saw_err_11, "expected error:11 on RX buffer overflow");
}

// ---------------------------------------------------------------------------
// 6. Half-Duplex PreemptSignal Mid-Chunk Abort & Priority Emergency Halt
// ---------------------------------------------------------------------------

#[test]
fn preempt_aborts_mid_chunk_under_16_bytes_and_injects_soft_reset_plus_m5() {
    let profile = sim_profile("preempt");
    let (_clock, sim, mut session, mut link, host_tap) = open_manual_sim(&profile);
    session.handshake(&mut link).expect("handshake");

    // Pre-fire a Cut job with a long line so it requires multiple <=16 B chunks.
    let mut ir = CanonicalJobIr::default();
    ir.run_mode = JobRunMode::Cut;
    let mut l1 = LayerParams::new(1);
    l1.speed = 20.0;
    l1.power_pct = 90.0;
    ir.layers.insert(1, l1);
    ir.plan = ToolpathPlan::from_items(vec![
        MotionItem::CutMove(CutMove::new(
            Point::origin(),
            Point::new(123.4567, 89.1234),
            20.0,
            1,
            true,
        )),
        MotionItem::CutMove(CutMove::new(
            Point::new(123.4567, 89.1234),
            Point::new(200.0, 200.0),
            20.0,
            1,
            true,
        )),
    ]);
    let artifact = GrblHalCompiler::new()
        .compile(&ir, &profile)
        .expect("compile");

    // Trigger PreemptSignal immediately after the FIRST chunk of the G1 cut line (> 20 B).
    let preempt = link.preempt_signal();
    let fired = Arc::new(AtomicBool::new(false));
    let aborted_chunk_len = Arc::new(AtomicUsize::new(0));
    let fired_cb = Arc::clone(&fired);
    let len_cb = Arc::clone(&aborted_chunk_len);
    host_tap.set_on_tx_chunk(Some(Arc::new(move |chunk: &[u8]| {
        if !fired_cb.load(Ordering::Acquire) && chunk.starts_with(b"G1 ") {
            len_cb.store(chunk.len(), Ordering::Release);
            fired_cb.store(true, Ordering::Release);
            preempt.trigger();
        }
    })));

    let outcome = session
        .stream_job(
            &mut link,
            &artifact,
            StreamOptions {
                chunk_size_bytes: 16,
                ..StreamOptions::default()
            },
            StartGateToken::mint_for_gate(7, true),
            &mut |_| {},
        )
        .expect("preempted stream");

    assert!(
        fired.load(Ordering::Acquire),
        "hook should have fired on G1 chunk"
    );
    let first_chunk = aborted_chunk_len.load(Ordering::Acquire);
    assert!(
        first_chunk > 0 && first_chunk <= 16,
        "aborted chunk must be <= 16 bytes, got {first_chunk}"
    );
    assert!(matches!(outcome, StreamOutcome::Cancelled { .. }));

    // Verify priority halt bytes `[0x18]` followed by `M5 S0\n` were transmitted.
    let history = host_tap.tx_history();
    let reset_pos = history
        .iter()
        .position(|c| c.as_slice() == [RT_SOFT_RESET])
        .expect("expected priority 0x18 soft reset frame");
    let m5_pos = history
        .iter()
        .skip(reset_pos + 1)
        .position(|c| c.as_slice() == b"M5 S0\n");
    assert!(m5_pos.is_some(), "expected M5 S0\\n immediately after 0x18");

    // Step simulator so priority halt bytes are ingested and verify safe state.
    SimBackend::step(sim.as_ref(), 0.002);
    let snap = sim.snapshot();
    assert_eq!(snap.reset_count, 1);
    assert_eq!(snap.planner_len, 0);
    assert!(!snap.emitting);
    assert_eq!(snap.active_spindle_s, 0.0);
    assert_eq!(snap.state, GrblState::Idle);
}

// ---------------------------------------------------------------------------
// 7. Homing, Jogging + 0x85 Cancel, Hold (!), Alarms, IO, GuardedLink, Diag
// ---------------------------------------------------------------------------

#[test]
fn homing_jog_hold_alarm_io_and_guarded_safety_refusal() {
    let profile = sim_profile("ops");
    let (clock, sim, mut session, mut link, _tap) = open_manual_sim(&profile);
    session.handshake(&mut link).expect("handshake");

    // Move away from origin, then home ($H) back to [0, 0, 0].
    session
        .move_to(&mut link, 25.0, 35.0, None)
        .expect("move_to");
    clock.advance(1.0);
    let tel = session.poll_telemetry(&mut link).expect("poll");
    assert!((tel.axes[0].pos_mm - 25.0).abs() < 0.01);
    assert!((tel.axes[1].pos_mm - 35.0).abs() < 0.01);

    session.home(&mut link, "all").expect("home");
    let homed_tel = session.poll_telemetry(&mut link).expect("poll homed");
    assert!(homed_tel.homed);
    assert!(homed_tel.axes[0].pos_mm.abs() < 0.01);
    assert!(homed_tel.axes[1].pos_mm.abs() < 0.01);

    // Jog step +10 mm on Y.
    session
        .jog_step(&mut link, "Y", 1, 10.0, false)
        .expect("jog_step");
    clock.advance(1.5);
    assert!((sim.snapshot().pos_mm[1] - 10.0).abs() < 0.05);

    // Continuous jog_start + mid-motion 0x85 jog_stop preserving position!
    session
        .jog_start(&mut link, "X", 1, true)
        .expect("jog_start");
    clock.advance(0.2);
    assert_eq!(sim.snapshot().state, GrblState::Jog);
    let mid_x = sim.snapshot().pos_mm[0];
    assert!(mid_x > 1.0 && mid_x < 590.0);
    session.jog_stop(&mut link, None).expect("jog_stop 0x85");
    SimBackend::step(sim.as_ref(), 0.002);
    let after_stop = sim.snapshot();
    assert_eq!(after_stop.state, GrblState::Idle);
    assert_eq!(after_stop.jog_cancel_count, 1);
    assert!((after_stop.pos_mm[0] - mid_x).abs() < 0.5);

    // Set origin (G10 L20 P1 X0 Y0).
    session.set_origin(&mut link).expect("set_origin");

    // Unguarded air assist (M8 / M9).
    session
        .set_output(&mut link, "air_assist", true)
        .expect("M8");
    assert_eq!(sim.snapshot().outputs.get(&8).copied(), Some(true));
    session
        .set_output(&mut link, "air_assist", false)
        .expect("M9");
    assert_eq!(sim.snapshot().outputs.get(&8).copied(), Some(false));

    // Pause-only halt ('!') during an active M3 cut transitions to Hold:0 and kills laser emission.
    session.manual_laser(&mut link, 50.0).expect("M3 S500");
    assert!(sim.snapshot().emitting);
    session.move_to(&mut link, 50.0, 10.0, None).expect("move");
    let hold_report = session
        .execute_halt(&mut link, "operator_pause", true)
        .expect("hold");
    assert!(hold_report.pause_only);
    assert!(hold_report.confirmed);
    assert_eq!(hold_report.steps, vec!["feed_hold:ok".to_string()]);
    SimBackend::step(sim.as_ref(), 0.002);
    let hold_snap = sim.snapshot();
    assert_eq!(hold_snap.feed_hold_count, 1);
    assert!(!hold_snap.emitting);
    assert_eq!(hold_snap.active_spindle_s, 0.0);

    // Clear with soft reset halt.
    let halt_report = session
        .execute_halt(&mut link, "estop", false)
        .expect("full halt");
    assert!(halt_report.confirmed);
    assert_eq!(
        halt_report.steps,
        vec!["soft_reset:ok".to_string(), "laser_off:ok".to_string()]
    );
    SimBackend::step(sim.as_ref(), 0.002);

    // Inject ALARM:1 (Hard Limit) -> poll decodes AlarmEntry, stream faults, $X clears it.
    sim.inject_alarm(1);
    let alarm_tel = session.poll_telemetry(&mut link).expect("poll alarm");
    assert_eq!(alarm_tel.mode, MachineMode::Alarm);
    assert!(
        alarm_tel
            .alarms
            .iter()
            .any(|a| a.code == 1 && a.key == "hard_limit")
    );
    session.reset_alarms(&mut link).expect("$X clear");
    let clear_tel = session.poll_telemetry(&mut link).expect("poll cleared");
    assert!(clear_tel.alarms.is_empty());

    // Disarmed GuardedLink refuses emission, motion, and guarded outputs — NEVER refuses halt or read!
    link.set_armed(false, false);
    assert!(matches!(
        session.manual_laser(&mut link, 25.0),
        Err(HalError::SafetyRefused(_))
    ));
    assert!(matches!(
        session.move_to(&mut link, 10.0, 10.0, None),
        Err(HalError::SafetyRefused(_))
    ));
    // Guarded output pin 1 refused when disarmed.
    let mut guarded_profile = profile.clone();
    guarded_profile.io_map.insert("laser_gate".to_string(), 1);
    let mut guarded_session = GrblHalSession::new(
        guarded_profile,
        GrblHalDriver::new().static_capabilities(),
        Arc::clone(&clock) as Arc<dyn Clock>,
        None,
    );
    assert!(matches!(
        guarded_session.set_output(&mut link, "laser_gate", true),
        Err(HalError::SafetyRefused(_))
    ));
    // HALT (M5 S0 / 0x18 / ! / 0x85) and READ (?) remain allowed even while disarmed!
    assert!(session.manual_laser(&mut link, 0.0).is_ok());
    assert!(
        session
            .execute_halt(&mut link, "disarmed_halt", false)
            .is_ok()
    );
    assert!(session.jog_stop(&mut link, None).is_ok());
    assert!(session.poll_telemetry(&mut link).is_ok());

    // Diagnostics sections cover controller, soft limits, live status, and alarms.
    let sections = session.read_diag_sections(&mut link);
    let ids: Vec<&str> = sections.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "grblhal_controller",
            "grblhal_limits",
            "grblhal_status",
            "grblhal_alarms"
        ]
    );

    // Re-arm and test laser_test token enforcement.
    link.set_armed(true, true);
    assert!(matches!(
        session.laser_test(
            &mut link,
            0.05,
            10.0,
            StartGateToken::mint_for_gate(1, false)
        ),
        Err(HalError::SafetyRefused(_))
    ));
    session
        .laser_test(
            &mut link,
            0.02,
            20.0,
            StartGateToken::mint_for_gate(2, true),
        )
        .expect("laser_test");
    SimBackend::step(sim.as_ref(), 0.05);
    assert!(!sim.snapshot().emitting);

    // Fault injection: drop_responses causes clean timeout on poll and link_lost on stream.
    sim.set_drop_responses(true);
    assert!(matches!(
        session.poll_telemetry(&mut link),
        Err(HalError::Timeout)
    ));
    let tiny_art = GrblHalCompiler::new()
        .compile(&make_sample_job_ir(JobRunMode::Cut, 1), &profile)
        .expect("compile");
    let drop_outcome = session
        .stream_job(
            &mut link,
            &tiny_art,
            StreamOptions::default(),
            StartGateToken::mint_for_gate(3, true),
            &mut |_| {},
        )
        .expect("drop stream");
    match drop_outcome {
        StreamOutcome::Faulted(f) => assert!(f.link_lost, "expected link_lost=true"),
        other => panic!("expected Faulted, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// 8. GrblHalDriver::open Factory Coverage (Sim + SystemClock & TCP Loopback)
// ---------------------------------------------------------------------------

#[test]
fn driver_open_sim_with_system_clock_and_tcp_loopback() {
    // A. `EndpointUri::Sim` with `SystemClock` spawns and cleanly stops simulator ticker thread.
    let profile = sim_profile("drv-sys");
    let driver = GrblHalDriver::new();
    let (mut session, sealed) = driver
        .open(&profile, Arc::new(SystemClock::new()), None)
        .expect("open sim");
    let mut link =
        TestGuardedLink::new(sealed, driver.classifier(), profile.guarded_outputs.clone());
    let tel = session.poll_telemetry(&mut link).expect("poll sys sim");
    assert_eq!(tel.mode, MachineMode::Idle);
    session.close();

    // B. `EndpointUri::Tcp` over loopback listener.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind tcp");
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept");
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        for _ in 0..4 {
            line.clear();
            let mut first = [0u8; 1];
            match std::io::Read::read(&mut reader, &mut first) {
                Ok(0) | Err(_) => break,
                Ok(_) if first[0] == RT_STATUS_QUERY => {
                    let _ = stream.write_all(b"<Idle|MPos:0.000,0.000,0.000|Bf:16,128|FS:0,0>\r\n");
                    let _ = stream.flush();
                }
                Ok(_) if first[0] == RT_SOFT_RESET => {
                    let _ = stream.write_all(b"[MSG:Reset to continue]\r\n");
                    let _ = stream.flush();
                }
                Ok(_) => {
                    let _ = reader.read_line(&mut line);
                    let full = format!("{}{}", first[0] as char, line);
                    let trimmed = full.trim();
                    if trimmed == "$$" {
                        let _ = stream.write_all(
                            b"$32=1\r\n$130=500.000\r\n$131=300.000\r\n$132=50.000\r\nok\r\n",
                        );
                    } else {
                        let _ = stream.write_all(b"ok\r\n");
                    }
                    let _ = stream.flush();
                }
            }
        }
    });

    let tcp_profile = MachineProfile::grblhal_default(
        "drv-tcp",
        "TCP grblHAL",
        EndpointUri::Tcp {
            host: "127.0.0.1".to_string(),
            port,
        },
    );
    let (_sess_box, tcp_sealed) = driver
        .open(&tcp_profile, Arc::new(SystemClock::new()), None)
        .expect("open tcp");
    let mut tcp_link = TestGuardedLink::new(
        tcp_sealed,
        driver.classifier(),
        tcp_profile.guarded_outputs.clone(),
    );
    let mut tcp_session = GrblHalSession::new(
        tcp_profile,
        driver.static_capabilities(),
        Arc::new(SystemClock::new()),
        None,
    );
    let tcp_caps = tcp_session.handshake(&mut tcp_link).expect("tcp handshake");
    assert_eq!(tcp_caps.work_envelope_mm.1, [500.0, 300.0, 50.0]);
    let halt = tcp_session
        .execute_halt(&mut tcp_link, "tcp_done", false)
        .expect("tcp halt");
    assert!(halt.confirmed);
    let _ = server.join();
}
