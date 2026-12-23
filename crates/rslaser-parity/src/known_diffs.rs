//! Known original-DLL discrepancies matching `parity/compare/known_diffs.py`.
//!
//! Discrepancies listed here are classified as `Status::KnownDiff` instead of failing parity.

use crate::{ParityResult, Status};

pub struct KnownDiff {
    pub id: &'static str,
    pub area: &'static str,
    pub matches_case: fn(&str) -> bool,
    pub summary: &'static str,
    pub responsible: &'static str,
}

fn is_trapezoid_100(case: &str) -> bool {
    case.starts_with("L=100 ") && (case.contains("mode=0") || case.contains("mode=1"))
}

fn is_spline_ellipse_or_mix(case: &str) -> bool {
    case.contains("spline_ellipse") || case.contains("mix")
}

fn is_text_points(case: &str) -> bool {
    case.contains("text_points")
}

fn is_batches(case: &str) -> bool {
    case.contains("batches")
}

fn is_rect_hole_kerf(case: &str) -> bool {
    case.contains("rect hole CW 20x10") && case.contains("kerf outer 0.2 + lead")
}

fn is_spline_ellipse_0(case: &str) -> bool {
    case.contains("spline_ellipse.dxf #0")
}

pub const KNOWN: &[KnownDiff] = &[
    KnownDiff {
        id: "D-02",
        area: "MotionCtrl.segInterp",
        matches_case: is_trapezoid_100,
        summary: "ACCEPTED: trapezoid (mode != 2, FUN_1000f5a0 = CAD FUN_10106bb0) stores cruise distance in the cruise-time slot t4; unreachable in shipped app (all MainApp calls pass mode 2)",
        responsible: "rslaser-parity-ports::profile::trapezoid_profile (intentionally not bug-compatible)",
    },
    KnownDiff {
        id: "D-02",
        area: "MotionCtrl.segInterp_time",
        matches_case: is_trapezoid_100,
        summary: "ACCEPTED: trapezoid cruise-time bug in MotionCtrl FUN_1000f5a0 (unreachable in shipped app)",
        responsible: "rslaser-parity-ports::profile::trapezoid_profile (intentionally not bug-compatible)",
    },
    KnownDiff {
        id: "D-02",
        area: "CADModule.segInterp",
        matches_case: is_trapezoid_100,
        summary: "ACCEPTED: CADModule trapezoid copy FUN_10106bb0 has the same cruise-time bug as MotionCtrl (80.2 s / 80.89 s); unreachable in shipped app",
        responsible: "rslaser-parity-ports::profile::trapezoid_profile (intentionally not bug-compatible)",
    },
    KnownDiff {
        id: "D-02",
        area: "CADModule.segInterp_time",
        matches_case: is_trapezoid_100,
        summary: "ACCEPTED: trapezoid cruise-time bug in CADModule FUN_10106bb0",
        responsible: "rslaser-parity-ports::profile::trapezoid_profile (intentionally not bug-compatible)",
    },
    KnownDiff {
        id: "D-08b",
        area: "DxfParse.newDxfFileParse",
        matches_case: is_spline_ellipse_or_mix,
        summary: "Original CADModule FUN_100992d0 converts degree-2 SPLINE with odd ctrl count into cubic Bezier pieces with k=1.882*w/(2w+1) instead of exact 2/3",
        responsible: "original CADModule behavior mirrored in rslaser-io::dxf_import",
    },
    KnownDiff {
        id: "D-08b",
        area: "formats.chf.loads_chf(original file)",
        matches_case: is_spline_ellipse_or_mix,
        summary: "Original .chf stores FUN_100992d0 cubic pieces (0.42 mm spline_ellipse / 2.0 mm mix from DxfParse quadratic SPLINE); loads_chf reproduces the file",
        responsible: "original CADModule behavior (FUN_100992d0)",
    },
    KnownDiff {
        id: "D-16",
        area: "rebuild DXF->.chf vs MainApp DXF->.chf",
        matches_case: is_text_points,
        summary: "TEXT outline coordinates differ due to Wine GDI hinting (WenQuanYi Micro Hei) vs unhinted bundled font outlines",
        responsible: "rslaser-io::dxf_import text outlines",
    },
    KnownDiff {
        id: "D-16",
        area: "rebuild DXF->.chf bytes vs MainApp DXF->.chf",
        matches_case: is_text_points,
        summary: "TEXT outline bytes cannot match hinted Wine GDI outlines",
        responsible: "rslaser-io::dxf_import text outlines",
    },
    KnownDiff {
        id: "JN-09",
        area: "NCModule.FUN_10043c20 frames",
        matches_case: is_batches,
        summary: "ACCEPTED: every FUN_10043c20 call closes its last frame; batching depends on core thread timing in the original",
        responsible: "rslaser-protocol::frames::build_fifo_frames",
    },
    KnownDiff {
        id: "JC-13",
        area: "CADModule job: CInterpMrg samples",
        matches_case: is_rect_hole_kerf,
        summary: "Last-bit input coordinate difference from kerf offset builder (0x1003ad00 -> 0x10038130)",
        responsible: "rslaser-cam-nc::cam::kerf",
    },
    KnownDiff {
        id: "JC-11",
        area: "CADModule job: start point 0x10071f80",
        matches_case: is_spline_ellipse_0,
        summary: "ACCEPTED (last-bit x87 tie): four quarter-spline lengths differ by 1 ulp in x87 arithmetic",
        responsible: "rslaser-parity-ports::ordering::choose_start",
    },
];

pub fn lookup(area: &str, case: &str) -> Option<&'static KnownDiff> {
    KNOWN
        .iter()
        .find(|k| k.area == area && (k.matches_case)(case))
}

/// Reclassify `Status::Differ` to `Status::KnownDiff` when matched by `KNOWN`.
pub fn classify(result: &mut ParityResult) {
    if result.status == Status::Differ
        && let Some(k) = lookup(&result.area, &result.case)
    {
        result.status = Status::KnownDiff;
        result.known_diff_id = Some(k.id.to_string());
        if result.note.is_empty() {
            result.note = k.summary.to_string();
        } else {
            result.note = format!("{} | {}", result.note, k.summary);
        }
        if result.responsible.is_empty() {
            result.responsible = k.responsible.to_string();
        }
    }
}
