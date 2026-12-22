//! Clean DXF & `Part` sanitizer removing extraneous drafting features:
//! non-cut entities (`POINT`, `TEXT`, `MTEXT`, `DIMENSION`, `LEADER`, `HATCH`, `VIEWPORT`, ...),
//! non-cut layers (`DEFPOINTS`, `CENTER*`, `BEND*`, `HIDDEN*`, `CONSTRUCTION*`, `SKETCH*`, ...),
//! non-cut linetypes (`CENTER*`, `DASHED*`, `HIDDEN*`, `PHANTOM*`, `DOT*`, ... including BYLAYER),
//! and geometric `+` crosshair / 4-tick circle center marks even when placed on layer `"0"`.

use crate::OnshapeError;
use crate::dxf_out::DxfOutError;
use mlaser_model::{Part, Segment};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

const DEG_TOL: f64 = 1e-6;
const INCIDENCE_GRID_MM: f64 = 0.05;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DxfSanitizeReport {
    pub kept_entities: usize,
    pub stripped_non_cut_entities: usize,
    pub stripped_layers: usize,
    pub stripped_linetypes: usize,
    pub stripped_center_marks: usize,
    pub stripped_degenerate: usize,
}

impl DxfSanitizeReport {
    pub fn total_stripped(&self) -> usize {
        self.stripped_non_cut_entities
            + self.stripped_layers
            + self.stripped_linetypes
            + self.stripped_center_marks
            + self.stripped_degenerate
    }

    pub fn is_clean(&self) -> bool {
        self.total_stripped() == 0
    }
}

type Pair = (i32, String);

#[derive(Clone)]
struct RawEntity {
    entity_type: String,
    pairs: Vec<Pair>,
    // For POLYLINE..SEQEND blocks, keep child entities bundled together.
    children: Vec<Vec<Pair>>,
}

impl RawEntity {
    fn group(&self, code: i32) -> Option<&str> {
        self.pairs
            .iter()
            .find(|(c, _)| *c == code)
            .map(|(_, v)| v.trim())
    }

    fn group_f64(&self, code: i32) -> Option<f64> {
        self.group(code)?.parse::<f64>().ok()
    }

    fn write_to(&self, out: &mut String) {
        for (c, v) in &self.pairs {
            out.push_str(&format!("{c:3}\n{v}\n"));
        }
        for child in &self.children {
            for (c, v) in child {
                out.push_str(&format!("{c:3}\n{v}\n"));
            }
        }
    }
}

fn parse_pairs(input: &str) -> Result<Vec<Pair>, DxfOutError> {
    let lines: Vec<&str> = input.lines().collect();
    let mut pairs = Vec::with_capacity(lines.len() / 2);
    let mut i = 0;
    while i + 1 < lines.len() {
        let code_s = lines[i].trim();
        let val = lines[i + 1].trim_end_matches('\r');
        if code_s.is_empty() && i + 2 >= lines.len() {
            break;
        }
        let code = code_s
            .parse::<i32>()
            .map_err(|e| DxfOutError::InvalidDxf(format!("invalid group code '{code_s}': {e}")))?;
        pairs.push((code, val.to_string()));
        i += 2;
    }
    if pairs.is_empty() {
        return Err(DxfOutError::InvalidDxf("empty DXF input".into()));
    }
    Ok(pairs)
}

fn is_non_cut_entity(etype_upper: &str) -> bool {
    matches!(
        etype_upper,
        "POINT"
            | "TEXT"
            | "MTEXT"
            | "DIMENSION"
            | "LEADER"
            | "MLEADER"
            | "HATCH"
            | "MPOLYGON"
            | "VIEWPORT"
            | "ATTDEF"
            | "ATTRIB"
            | "XLINE"
            | "RAY"
            | "WIPEOUT"
            | "SOLID"
            | "TRACE"
            | "IMAGE"
            | "INSERT"
            | "ELLIPSE_DIM"
    )
}

fn is_non_cut_layer(layer_upper: &str) -> bool {
    if layer_upper == "DEFPOINTS" {
        return true;
    }
    const PREFIXES: &[&str] = &[
        "CENTER",
        "CENTRE",
        "BEND",
        "HIDDEN",
        "CONSTRUCTION",
        "CONSTR",
        "SKETCH",
        "DIM",
        "ANNOTATION",
        "ANNO",
        "TITLE",
        "BORDER",
        "FRAME",
        "IV_BEND",
        "IV_CENTER",
        "COSMETIC",
        "FORMAT",
    ];
    PREFIXES.iter().any(|p| layer_upper.starts_with(p))
}

fn is_non_cut_linetype(ltype_upper: &str) -> bool {
    if ltype_upper.is_empty() || ltype_upper == "CONTINUOUS" || ltype_upper == "BYLAYER" {
        return false;
    }
    const PREFIXES: &[&str] = &[
        "CENTER",
        "CENTRE",
        "DASHED",
        "DASH",
        "HIDDEN",
        "PHANTOM",
        "DOT",
        "BORDER",
        "DIVIDE",
        "CONSTRUCTION",
    ];
    PREFIXES.iter().any(|p| ltype_upper.starts_with(p))
}

fn parse_layer_linetypes(pairs: &[Pair]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let mut in_tables = false;
    let mut in_layer_table = false;
    let mut i = 0;
    while i < pairs.len() {
        let (code, ref val) = pairs[i];
        if code == 0 && val.trim().eq_ignore_ascii_case("SECTION") {
            if let Some((2, name)) = pairs.get(i + 1)
                && name.trim().eq_ignore_ascii_case("TABLES")
            {
                in_tables = true;
            }
        } else if code == 0 && val.trim().eq_ignore_ascii_case("ENDSEC") {
            in_tables = false;
            in_layer_table = false;
        } else if in_tables && code == 0 && val.trim().eq_ignore_ascii_case("TABLE") {
            in_layer_table = pairs
                .get(i + 1)
                .is_some_and(|(c, v)| *c == 2 && v.trim().eq_ignore_ascii_case("LAYER"));
        } else if in_layer_table && code == 0 && val.trim().eq_ignore_ascii_case("ENDTAB") {
            in_layer_table = false;
        } else if in_layer_table && code == 0 && val.trim().eq_ignore_ascii_case("LAYER") {
            let mut lname = String::new();
            let mut ltype = String::new();
            let mut j = i + 1;
            while j < pairs.len() && pairs[j].0 != 0 {
                match pairs[j].0 {
                    2 => lname = pairs[j].1.trim().to_ascii_uppercase(),
                    6 => ltype = pairs[j].1.trim().to_ascii_uppercase(),
                    _ => {}
                }
                j += 1;
            }
            if !lname.is_empty() && !ltype.is_empty() {
                map.insert(lname, ltype);
            }
            i = j;
            continue;
        }
        i += 1;
    }
    map
}

fn quantize_pt(p: [f64; 2]) -> (i64, i64) {
    (
        (p[0] / INCIDENCE_GRID_MM).round_ties_even() as i64,
        (p[1] / INCIDENCE_GRID_MM).round_ties_even() as i64,
    )
}

fn pt_dist(a: [f64; 2], b: [f64; 2]) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

#[derive(Clone, Copy)]
struct LineInfo {
    idx: usize,
    a: [f64; 2],
    b: [f64; 2],
    mid: [f64; 2],
    dir: [f64; 2],
    len: f64,
}

impl LineInfo {
    fn from_pts(idx: usize, a: [f64; 2], b: [f64; 2]) -> Option<Self> {
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let len = dx.hypot(dy);
        if len <= DEG_TOL || !len.is_finite() {
            return None;
        }
        Some(Self {
            idx,
            a,
            b,
            mid: [(a[0] + b[0]) * 0.5, (a[1] + b[1]) * 0.5],
            dir: [dx / len, dy / len],
            len,
        })
    }

    fn dist_to_infinite_line(&self, p: [f64; 2]) -> f64 {
        let vx = p[0] - self.a[0];
        let vy = p[1] - self.a[1];
        (vx * self.dir[1] - vy * self.dir[0]).abs()
    }
}

fn is_dangling(line: &LineInfo, incidence: &BTreeMap<(i64, i64), usize>) -> bool {
    let qa = quantize_pt(line.a);
    let qb = quantize_pt(line.b);
    let count_near = |q: (i64, i64)| -> usize {
        let mut total = 0usize;
        for dx in -1..=1 {
            for dy in -1..=1 {
                total += incidence.get(&(q.0 + dx, q.1 + dy)).copied().unwrap_or(0);
            }
        }
        total
    };
    // Only its own endpoint is present at both ends (no connected contour neighbor).
    count_near(qa) <= 1 && count_near(qb) <= 1
}

fn detect_center_marks(
    lines: &[LineInfo],
    circles: &[([f64; 2], f64)],
    incidence: &BTreeMap<(i64, i64), usize>,
) -> BTreeSet<usize> {
    let mut drop_indices = BTreeSet::new();
    let dangling: Vec<&LineInfo> = lines.iter().filter(|l| is_dangling(l, incidence)).collect();
    if dangling.len() < 2 {
        return drop_indices;
    }

    // 1. Crosshair `+` pairs: two nearly perpendicular dangling lines intersecting at midpoints.
    for i in 0..dangling.len() {
        for j in (i + 1)..dangling.len() {
            let a = dangling[i];
            let b = dangling[j];
            let dot = (a.dir[0] * b.dir[0] + a.dir[1] * b.dir[1]).abs();
            if dot > 0.08 {
                continue;
            }
            let min_len = a.len.min(b.len);
            let max_len = a.len.max(b.len);
            let mid_tol = (0.15_f64).max(0.08 * min_len);
            if pt_dist(a.mid, b.mid) > mid_tol {
                continue;
            }
            let centered_on_circle = circles.iter().any(|&(c, r)| {
                pt_dist(a.mid, c) <= (0.2_f64).max(0.12 * r)
                    && pt_dist(b.mid, c) <= (0.2_f64).max(0.12 * r)
                    && max_len <= (r * 3.5).max(10.0)
            });
            let symmetric_small_cross = max_len <= 25.0 && max_len <= min_len * 2.5;
            if centered_on_circle || symmetric_small_cross {
                drop_indices.insert(a.idx);
                drop_indices.insert(b.idx);
            }
        }
    }

    // 2. 4-tick radial circle/arc center marks (dangling radial lines aimed through a circle center
    //    with at least one perpendicular partner aimed through the same center).
    for &(c, r) in circles {
        let line_tol = (0.1_f64).max(0.05 * r);
        let reach = (r * 3.5).max(10.0);
        let radial: Vec<&&LineInfo> = dangling
            .iter()
            .filter(|l| {
                l.dist_to_infinite_line(c) <= line_tol
                    && pt_dist(l.a, c) <= reach
                    && pt_dist(l.b, c) <= reach
            })
            .collect();
        if radial.len() >= 2 {
            let has_perp = radial.iter().enumerate().any(|(i, a)| {
                radial
                    .iter()
                    .skip(i + 1)
                    .any(|b| (a.dir[0] * b.dir[0] + a.dir[1] * b.dir[1]).abs() <= 0.08)
            });
            if has_perp {
                for l in radial {
                    drop_indices.insert(l.idx);
                }
            }
        }
    }

    drop_indices
}

fn lwpolyline_vertices(ent: &RawEntity) -> Vec<[f64; 2]> {
    let mut pts = Vec::new();
    let mut pending_x: Option<f64> = None;
    for &(c, ref v) in &ent.pairs {
        if c == 10 {
            pending_x = v.trim().parse::<f64>().ok();
        } else if c == 20
            && let (Some(x), Ok(y)) = (pending_x.take(), v.trim().parse::<f64>())
        {
            pts.push([x, y]);
        }
    }
    pts
}

fn polyline_vertices(ent: &RawEntity) -> Vec<[f64; 2]> {
    let mut pts = Vec::new();
    for child in &ent.children {
        if child
            .first()
            .is_some_and(|(c, v)| *c == 0 && v.trim().eq_ignore_ascii_case("VERTEX"))
        {
            let x = child
                .iter()
                .find(|(c, _)| *c == 10)
                .and_then(|(_, v)| v.trim().parse::<f64>().ok());
            let y = child
                .iter()
                .find(|(c, _)| *c == 20)
                .and_then(|(_, v)| v.trim().parse::<f64>().ok());
            if let (Some(xv), Some(yv)) = (x, y) {
                pts.push([xv, yv]);
            }
        }
    }
    pts
}

fn add_incidence(map: &mut BTreeMap<(i64, i64), usize>, p: [f64; 2]) {
    *map.entry(quantize_pt(p)).or_insert(0) += 1;
}

/// Sanitize an ASCII DXF string, stripping non-cut entities, non-cut layers, non-cut linetypes
/// (including `BYLAYER`), degenerate geometry, and geometric `+` / 4-tick center marks on layer `"0"`.
pub fn sanitize_dxf_str(input: &str) -> Result<(String, DxfSanitizeReport), OnshapeError> {
    let pairs = parse_pairs(input)?;
    let layer_ltypes = parse_layer_linetypes(&pairs);
    let mut report = DxfSanitizeReport::default();

    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < pairs.len() {
        let (code, ref val) = pairs[i];
        if code == 0
            && val.trim().eq_ignore_ascii_case("SECTION")
            && pairs
                .get(i + 1)
                .is_some_and(|(c, v)| *c == 2 && v.trim().eq_ignore_ascii_case("ENTITIES"))
        {
            out.push_str("  0\nSECTION\n  2\nENTITIES\n");
            i += 2;

            // Parse all entities in ENTITIES section
            let mut raw_entities: Vec<RawEntity> = Vec::new();
            while i < pairs.len() {
                if pairs[i].0 == 0 && pairs[i].1.trim().eq_ignore_ascii_case("ENDSEC") {
                    i += 1;
                    break;
                }
                if pairs[i].0 != 0 {
                    i += 1;
                    continue;
                }
                let etype = pairs[i].1.trim().to_ascii_uppercase();
                let mut ent_pairs = vec![pairs[i].clone()];
                i += 1;
                while i < pairs.len() && pairs[i].0 != 0 {
                    ent_pairs.push(pairs[i].clone());
                    i += 1;
                }
                let mut children = Vec::new();
                let has_attribs = etype == "INSERT"
                    && ent_pairs
                        .iter()
                        .any(|(c, v)| *c == 66 && v.trim().parse::<i32>().unwrap_or(0) != 0);
                if etype == "POLYLINE" || has_attribs {
                    while i < pairs.len() {
                        if pairs[i].0 == 0 && pairs[i].1.trim().eq_ignore_ascii_case("ENDSEC") {
                            break;
                        }
                        if pairs[i].0 != 0 {
                            i += 1;
                            continue;
                        }
                        let ctype = pairs[i].1.trim().to_ascii_uppercase();
                        let mut cp = vec![pairs[i].clone()];
                        i += 1;
                        while i < pairs.len() && pairs[i].0 != 0 {
                            cp.push(pairs[i].clone());
                            i += 1;
                        }
                        children.push(cp);
                        if ctype == "SEQEND" {
                            break;
                        }
                    }
                }
                raw_entities.push(RawEntity {
                    entity_type: etype,
                    pairs: ent_pairs,
                    children,
                });
            }

            // First pass: entity type, layer, linetype, degenerate filter.
            let mut candidates: Vec<RawEntity> = Vec::with_capacity(raw_entities.len());
            for ent in raw_entities {
                if is_non_cut_entity(&ent.entity_type) {
                    report.stripped_non_cut_entities += 1;
                    continue;
                }
                let layer_upper = ent.group(8).unwrap_or("0").to_ascii_uppercase();
                if is_non_cut_layer(&layer_upper) {
                    report.stripped_layers += 1;
                    continue;
                }
                let explicit_lt = ent.group(6).unwrap_or("").to_ascii_uppercase();
                let effective_lt = if explicit_lt.is_empty() || explicit_lt == "BYLAYER" {
                    layer_ltypes
                        .get(&layer_upper)
                        .map(String::as_str)
                        .unwrap_or("")
                } else {
                    explicit_lt.as_str()
                };
                if is_non_cut_linetype(effective_lt) {
                    report.stripped_linetypes += 1;
                    continue;
                }
                match ent.entity_type.as_str() {
                    "LINE" => {
                        let (Some(x0), Some(y0), Some(x1), Some(y1)) = (
                            ent.group_f64(10),
                            ent.group_f64(20),
                            ent.group_f64(11),
                            ent.group_f64(21),
                        ) else {
                            report.stripped_degenerate += 1;
                            continue;
                        };
                        if pt_dist([x0, y0], [x1, y1]) <= DEG_TOL {
                            report.stripped_degenerate += 1;
                            continue;
                        }
                    }
                    "CIRCLE" | "ARC" => {
                        if ent.group_f64(40).unwrap_or(0.0) <= DEG_TOL {
                            report.stripped_degenerate += 1;
                            continue;
                        }
                    }
                    "LWPOLYLINE" if lwpolyline_vertices(&ent).len() < 2 => {
                        report.stripped_degenerate += 1;
                        continue;
                    }
                    "POLYLINE" if polyline_vertices(&ent).len() < 2 => {
                        report.stripped_degenerate += 1;
                        continue;
                    }
                    _ => {}
                }
                candidates.push(ent);
            }

            // Second pass: geometric center-mark `+` / 4-tick detection on remaining cut entities.
            let mut lines = Vec::new();
            let mut circles = Vec::new();
            let mut incidence: BTreeMap<(i64, i64), usize> = BTreeMap::new();
            for (idx, ent) in candidates.iter().enumerate() {
                match ent.entity_type.as_str() {
                    "LINE" => {
                        let a = [
                            ent.group_f64(10).unwrap_or(0.0),
                            ent.group_f64(20).unwrap_or(0.0),
                        ];
                        let b = [
                            ent.group_f64(11).unwrap_or(0.0),
                            ent.group_f64(21).unwrap_or(0.0),
                        ];
                        if let Some(li) = LineInfo::from_pts(idx, a, b) {
                            add_incidence(&mut incidence, a);
                            add_incidence(&mut incidence, b);
                            lines.push(li);
                        }
                    }
                    "CIRCLE" => {
                        let c = [
                            ent.group_f64(10).unwrap_or(0.0),
                            ent.group_f64(20).unwrap_or(0.0),
                        ];
                        let r = ent.group_f64(40).unwrap_or(0.0);
                        circles.push((c, r));
                    }
                    "ARC" => {
                        let c = [
                            ent.group_f64(10).unwrap_or(0.0),
                            ent.group_f64(20).unwrap_or(0.0),
                        ];
                        let r = ent.group_f64(40).unwrap_or(0.0);
                        let a0 = ent.group_f64(50).unwrap_or(0.0).to_radians();
                        let a1 = ent.group_f64(51).unwrap_or(0.0).to_radians();
                        circles.push((c, r));
                        add_incidence(&mut incidence, [c[0] + r * a0.cos(), c[1] + r * a0.sin()]);
                        add_incidence(&mut incidence, [c[0] + r * a1.cos(), c[1] + r * a1.sin()]);
                    }
                    "LWPOLYLINE" => {
                        let vs = lwpolyline_vertices(ent);
                        let closed = ent
                            .group(70)
                            .and_then(|s| s.parse::<i32>().ok())
                            .unwrap_or(0)
                            & 1
                            != 0;
                        if closed {
                            for &v in &vs {
                                add_incidence(&mut incidence, v);
                            }
                        } else if vs.len() >= 2 {
                            add_incidence(&mut incidence, vs[0]);
                            add_incidence(&mut incidence, vs[vs.len() - 1]);
                        }
                    }
                    "POLYLINE" => {
                        let vs = polyline_vertices(ent);
                        let closed = ent
                            .group(70)
                            .and_then(|s| s.parse::<i32>().ok())
                            .unwrap_or(0)
                            & 1
                            != 0;
                        if closed {
                            for &v in &vs {
                                add_incidence(&mut incidence, v);
                            }
                        } else if vs.len() >= 2 {
                            add_incidence(&mut incidence, vs[0]);
                            add_incidence(&mut incidence, vs[vs.len() - 1]);
                        }
                    }
                    _ => {}
                }
            }

            let center_mark_drops = detect_center_marks(&lines, &circles, &incidence);
            report.stripped_center_marks = center_mark_drops.len();

            for (idx, ent) in candidates.iter().enumerate() {
                if center_mark_drops.contains(&idx) {
                    continue;
                }
                ent.write_to(&mut out);
                report.kept_entities += 1;
            }
            out.push_str("  0\nENDSEC\n");
            continue;
        }

        out.push_str(&format!("{code:3}\n{val}\n"));
        i += 1;
    }

    Ok((out, report))
}

/// Sanitize an `mlaser_model::Part`, stripping degenerate zero-length segments, empty contours,
/// and isolated geometric `+` / 4-tick center-mark line contours.
pub fn sanitize_model_part(part: &Part) -> (Part, DxfSanitizeReport) {
    let mut report = DxfSanitizeReport::default();
    let mut clean_contours = Vec::with_capacity(part.contours.len());
    let mut lines = Vec::new();
    let mut circles = Vec::new();
    let mut incidence: BTreeMap<(i64, i64), usize> = BTreeMap::new();

    for c in &part.contours {
        let mut segs = Vec::with_capacity(c.segments.len());
        for s in &c.segments {
            if s.length() <= DEG_TOL {
                report.stripped_degenerate += 1;
                continue;
            }
            segs.push(*s);
        }
        if segs.is_empty() {
            report.stripped_degenerate += 1;
            continue;
        }
        let mut cc = c.clone();
        cc.segments = segs;
        let idx = clean_contours.len();
        if cc.segments.len() == 1 {
            match cc.segments[0] {
                Segment::Line(l) => {
                    let a = [l.start.x, l.start.y];
                    let b = [l.end.x, l.end.y];
                    add_incidence(&mut incidence, a);
                    add_incidence(&mut incidence, b);
                    if let Some(li) = LineInfo::from_pts(idx, a, b) {
                        lines.push(li);
                    }
                }
                Segment::Arc(a) => {
                    circles.push(([a.center.x, a.center.y], a.radius()));
                    if !cc.closed {
                        add_incidence(&mut incidence, [a.start.x, a.start.y]);
                        add_incidence(&mut incidence, [a.end.x, a.end.y]);
                    }
                }
            }
        } else if cc.closed {
            for s in &cc.segments {
                add_incidence(&mut incidence, [s.start().x, s.start().y]);
                add_incidence(&mut incidence, [s.end().x, s.end().y]);
            }
        } else {
            let first = cc.segments.first().unwrap().start();
            let last = cc.segments.last().unwrap().end();
            add_incidence(&mut incidence, [first.x, first.y]);
            add_incidence(&mut incidence, [last.x, last.y]);
        }
        clean_contours.push(cc);
    }

    let drops = detect_center_marks(&lines, &circles, &incidence);
    report.stripped_center_marks = drops.len();

    let mut out = part.clone();
    out.contours = clean_contours
        .into_iter()
        .enumerate()
        .filter(|(idx, _)| !drops.contains(idx))
        .map(|(_, c)| c)
        .collect();
    report.kept_entities = out.contours.len();
    (out, report)
}

/// Parse an ASCII DXF string via the `dxf` crate to confirm structural validity,
/// returning the parsed entity count.
pub fn validate_dxf_loads(dxf_str: &str) -> Result<usize, DxfOutError> {
    let mut cursor = std::io::Cursor::new(dxf_str.as_bytes());
    let drawing =
        dxf::Drawing::load(&mut cursor).map_err(|e| DxfOutError::InvalidDxf(e.to_string()))?;
    Ok(drawing.entities().count())
}
