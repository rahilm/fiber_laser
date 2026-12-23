//! Deep parity & edge-case tests for `rslaser-io` across DXF (Faithful & Modern), SVG, G-code,
//! stroke fonts, TrueType `glyf` outlines, expansion bombs, recovery, and R12/R2000 export.

use rslaser_io::dxf_import::{
    DxfError, DxfImportOptions, DxfMode, boehm_decompose_nurbs, decode_dxf_codepage, export_dxf,
    import_dxf, import_dxf_bytes, mtext_to_plain, read_shx_lff_glyphs, ttf_outline_ggo_bezier,
};
use rslaser_io::gcode::{document_to_gcode, parse_gcode};
use rslaser_io::limits::{ImportLimits, LimitError};
use rslaser_io::svg_import::{SvgError, SvgImportOptions, import_svg, import_svg_bytes};
use rslaser_model::{Document, Point, Segment};
use serde_json::Value;
use std::path::PathBuf;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../test-fixtures")
}

fn parity_samples_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../parity/samples")
}

fn resolve_dxf_sample(filename: &str) -> Option<PathBuf> {
    let bundled = fixtures_dir().join("files/dxf").join(filename);
    if bundled.is_file() {
        return Some(bundled);
    }
    let local_parity = parity_samples_dir().join(filename);
    if local_parity.is_file() {
        return Some(local_parity);
    }
    if filename == "dxfTemplate.dxf" {
        None
    } else {
        panic!("missing MIT sample DXF {filename} in {}", bundled.display());
    }
}

fn fonts_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets/fonts")
}

fn doc_bbox(doc: &Document) -> Option<[f64; 4]> {
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    let mut any = false;
    for p in &doc.parts {
        for c in &p.contours {
            if c.segments.is_empty() {
                continue;
            }
            let bb = c.bbox(0.05);
            min_x = min_x.min(bb.min.x);
            min_y = min_y.min(bb.min.y);
            max_x = max_x.max(bb.max.x);
            max_y = max_y.max(bb.max.y);
            any = true;
        }
    }
    any.then_some([min_x, min_y, max_x, max_y])
}

#[test]
fn dxf_all_12_samples_match_closed_open_length_and_bbox() {
    let text = std::fs::read_to_string(fixtures_dir().join("domain_vectors.json")).unwrap();
    let dv: Value = serde_json::from_str(&text).unwrap();
    let expected_map = dv["dxf_imports"].as_object().unwrap();

    let mut checked = 0usize;
    for (filename, mode_entries) in expected_map {
        let Some(path) = resolve_dxf_sample(filename) else {
            continue;
        };
        checked += 1;
        for (mode_name, mode) in [("faithful", DxfMode::Faithful), ("modern", DxfMode::Modern)] {
            let exp = &mode_entries[mode_name];
            let opts = DxfImportOptions {
                mode,
                units: Some("mm".to_string()),
                ..DxfImportOptions::default()
            };
            let doc = import_dxf(&path, &opts).unwrap();
            let closed: usize = doc
                .parts
                .iter()
                .flat_map(|p| p.contours.iter())
                .filter(|c| c.closed)
                .count();
            let open: usize = doc
                .parts
                .iter()
                .flat_map(|p| p.contours.iter())
                .filter(|c| !c.closed)
                .count();
            let total_len: f64 = doc
                .parts
                .iter()
                .flat_map(|p| p.contours.iter())
                .map(|c| c.length())
                .sum();
            let exp_len = exp["total_length"].as_f64().unwrap();
            assert_eq!(
                closed,
                exp["closed_count"].as_u64().unwrap() as usize,
                "{filename} {mode_name} closed_count"
            );
            assert_eq!(
                open,
                exp["open_count"].as_u64().unwrap() as usize,
                "{filename} {mode_name} open_count"
            );
            assert!(
                (total_len - exp_len).abs() <= 0.15_f64.max(exp_len * 1e-3),
                "{filename} {mode_name} length: got {total_len:.6}, exp {exp_len:.6}"
            );
            let bb = doc_bbox(&doc).unwrap();
            let exp_bb: Vec<f64> = exp["bbox"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_f64().unwrap())
                .collect();
            for i in 0..4 {
                assert!(
                    (bb[i] - exp_bb[i]).abs() <= 0.2,
                    "{filename} {mode_name} bbox[{i}]: got {:.6}, exp {:.6}",
                    bb[i],
                    exp_bb[i]
                );
            }
        }
    }
    assert!(
        checked >= 11,
        "expected at least 11 MIT DXF fixtures, got {checked}"
    );
}

#[test]
fn dxf_gbk_codepage_and_insunits_auto_rules() {
    let (gbk_bytes, _, _) = encoding_rs::GBK.encode(
        "0\nSECTION\n2\nHEADER\n9\n$DWGCODEPAGE\n3\nANSI_936\n0\nENDSEC\n0\nSECTION\n2\nENTITIES\n0\nTEXT\n8\n0\n1\n中文\n10\n0\n20\n0\n40\n5\n0\nENDSEC\n0\nEOF\n",
    );
    let (decoded, enc) = decode_dxf_codepage(&gbk_bytes);
    assert!(enc.to_ascii_lowercase().contains("gbk"));
    assert!(decoded.contains("中文"));

    // Missing header MUST stay mm (not imperial or meters!).
    let no_hdr =
        b"0\nSECTION\n2\nENTITIES\n0\nLINE\n8\n0\n10\n0\n20\n0\n11\n10\n21\n0\n0\nENDSEC\n0\nEOF\n";
    let opts_auto = DxfImportOptions {
        units: Some("auto".to_string()),
        ..DxfImportOptions::default()
    };
    let doc_mm = import_dxf_bytes(no_hdr, &opts_auto).unwrap();
    assert!((doc_mm.parts[0].contours[0].length() - 10.0).abs() < 1e-9);

    // $INSUNITS=1 (inches) scales to 254 mm.
    let inch_dxf = b"0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n1\n0\nENDSEC\n0\nSECTION\n2\nENTITIES\n0\nLINE\n8\n0\n10\n0\n20\n0\n11\n10\n21\n0\n0\nENDSEC\n0\nEOF\n";
    let doc_in = import_dxf_bytes(inch_dxf, &opts_auto).unwrap();
    assert!((doc_in.parts[0].contours[0].length() - 254.0).abs() < 1e-9);

    // Unitless + $MEASUREMENT=0 -> inches.
    let imp_dxf = b"0\nSECTION\n2\nHEADER\n9\n$INSUNITS\n70\n0\n9\n$MEASUREMENT\n70\n0\n0\nENDSEC\n0\nSECTION\n2\nENTITIES\n0\nLINE\n8\n0\n10\n0\n20\n0\n11\n2\n21\n0\n0\nENDSEC\n0\nEOF\n";
    let doc_imp = import_dxf_bytes(imp_dxf, &opts_auto).unwrap();
    assert!((doc_imp.parts[0].contours[0].length() - 50.8).abs() < 1e-9);
}

#[test]
fn dxf_modern_hatch_associative_dimension_solid_fit_spline_and_bombs() {
    // 1. Associative HATCH skipped when source handle exists; non-associative kept.
    let dxf_hatch = "\
0\nSECTION\n2\nENTITIES\n\
0\nLINE\n5\nAA\n8\n0\n10\n0\n20\n0\n11\n10\n21\n0\n\
0\nHATCH\n5\nBB\n8\n0\n71\n1\n91\n1\n92\n2\n72\n0\n73\n1\n93\n3\n10\n0\n20\n0\n10\n10\n20\n0\n10\n5\n20\n10\n97\n1\n330\nAA\n\
0\nHATCH\n5\nCC\n8\n0\n71\n0\n91\n1\n92\n2\n72\n0\n73\n1\n93\n3\n10\n20\n20\n0\n10\n30\n20\n0\n10\n25\n20\n10\n97\n0\n\
0\nSOLID\n5\nDD\n8\n0\n10\n40\n20\n0\n11\n50\n21\n0\n12\n40\n22\n10\n13\n50\n23\n10\n\
0\nDIMENSION\n5\nEE\n8\n0\n2\n*D1\n\
0\nENDSEC\n\
0\nSECTION\n2\nBLOCKS\n\
0\nBLOCK\n8\n0\n2\n*D1\n10\n0\n20\n0\n30\n0\n\
0\nLINE\n8\n0\n10\n60\n20\n0\n11\n70\n21\n0\n\
0\nENDBLK\n\
0\nENDSEC\n0\nEOF\n";
    let doc_mod = import_dxf_bytes(
        dxf_hatch.as_bytes(),
        &DxfImportOptions {
            mode: DxfMode::Modern,
            ..DxfImportOptions::default()
        },
    )
    .unwrap();
    // Expect: LINE AA + non-assoc HATCH CC + SOLID DD + DIMENSION *D1 LINE = 4 parts!
    assert_eq!(doc_mod.parts.len(), 4);

    let doc_faith = import_dxf_bytes(
        dxf_hatch.as_bytes(),
        &DxfImportOptions {
            mode: DxfMode::Faithful,
            ..DxfImportOptions::default()
        },
    )
    .unwrap();
    // Faithful skips HATCH, SOLID, DIMENSION -> only LINE AA!
    assert_eq!(doc_faith.parts.len(), 1);

    // 2. Fit-point cubic B-spline (n_control == 0)
    let fit_dxf = "\
0\nSECTION\n2\nENTITIES\n\
0\nSPLINE\n8\n0\n71\n3\n\
11\n0\n21\n0\n31\n0\n\
11\n10\n21\n15\n31\n0\n\
11\n25\n21\n5\n31\n0\n\
11\n40\n21\n20\n31\n0\n\
0\nENDSEC\n0\nEOF\n";
    let doc_fit = import_dxf_bytes(
        fit_dxf.as_bytes(),
        &DxfImportOptions {
            mode: DxfMode::Modern,
            ..DxfImportOptions::default()
        },
    )
    .unwrap();
    assert_eq!(doc_fit.parts.len(), 1);
    assert!(doc_fit.parts[0].contours[0].length() > 40.0);

    // 3. MINSERT bomb rejected by max_minsert_copies
    let minsert_bomb = "\
0\nSECTION\n2\nBLOCKS\n\
0\nBLOCK\n8\n0\n2\nB\n10\n0\n20\n0\n30\n0\n\
0\nLINE\n8\n0\n10\n0\n20\n0\n11\n1\n21\n0\n\
0\nENDBLK\n0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n\
0\nINSERT\n8\n0\n2\nB\n10\n0\n20\n0\n70\n500\n71\n500\n44\n10\n45\n10\n\
0\nENDSEC\n0\nEOF\n";
    let err = import_dxf_bytes(
        minsert_bomb.as_bytes(),
        &DxfImportOptions {
            mode: DxfMode::Modern,
            ..DxfImportOptions::default()
        },
    )
    .unwrap_err();
    assert!(matches!(
        err,
        DxfError::Limit(LimitError::MaxMinsertCopies { .. })
    ));

    // 4. Exponential nested INSERT DAG bomb rejected by max_entities
    let dag_bomb = "\
0\nSECTION\n2\nBLOCKS\n\
0\nBLOCK\n2\nB1\n0\nINSERT\n2\nB2\n0\nINSERT\n2\nB2\n0\nENDBLK\n\
0\nBLOCK\n2\nB2\n0\nINSERT\n2\nB3\n0\nINSERT\n2\nB3\n0\nENDBLK\n\
0\nBLOCK\n2\nB3\n0\nINSERT\n2\nB4\n0\nINSERT\n2\nB4\n0\nENDBLK\n\
0\nBLOCK\n2\nB4\n0\nLINE\n10\n0\n20\n0\n11\n1\n21\n0\n0\nENDBLK\n\
0\nENDSEC\n\
0\nSECTION\n2\nENTITIES\n0\nINSERT\n2\nB1\n0\nENDSEC\n0\nEOF\n";
    let err2 = import_dxf_bytes(
        dag_bomb.as_bytes(),
        &DxfImportOptions {
            mode: DxfMode::Faithful,
            limits: ImportLimits {
                max_entities: 10,
                ..ImportLimits::default()
            },
            ..DxfImportOptions::default()
        },
    )
    .unwrap_err();
    assert!(matches!(
        err2,
        DxfError::Limit(LimitError::MaxEntities { .. })
    ));
}

#[test]
fn dxf_boehm_mtext_shx_lff_ttf_and_export_roundtrip() {
    // Boehm multi-span rational NURBS
    let spans = boehm_decompose_nurbs(
        &[
            Point::new(0.0, 0.0),
            Point::new(0.0, 10.0),
            Point::new(10.0, 10.0),
            Point::new(20.0, 10.0),
            Point::new(20.0, 0.0),
        ],
        &[0.0, 0.0, 0.0, 1.0, 1.0, 2.0, 2.0, 2.0],
        &[1.0, 0.7071067811865476, 1.0, 0.7071067811865476, 1.0],
        2,
    );
    assert_eq!(spans.len(), 2);

    assert_eq!(
        mtext_to_plain("{\\H2.0x;\\fArial|b1;AB}\\P\\S1^2;\\U+0041%%d"),
        "AB\n1/2A°"
    );

    // .lff stroke font
    let lff = b"# LetterSpacing: 2.0\n[0041]\n0,0;3,9;6,0\n1.5,4;4.5,4\n";
    let lines = read_shx_lff_glyphs(lff, "A", 9.0);
    assert_eq!(lines.len(), 3);

    // Compact AutoCAD-86 .shx binary stroke font (glyph 'I' = 0x49, vertical stroke length 8 dir 4)
    let mut shx = Vec::from(b"AutoCAD-86 shapes 1.0\r\n\x1A".as_slice());
    shx.extend_from_slice(&0x49u16.to_le_bytes()); // start
    shx.extend_from_slice(&0x49u16.to_le_bytes()); // end
    shx.extend_from_slice(&1u16.to_le_bytes()); // count
    shx.extend_from_slice(&0x49u16.to_le_bytes()); // code 'I'
    shx.extend_from_slice(&5u16.to_le_bytes()); // byte len
    shx.extend_from_slice(&[b'I', 0, 0x84, 0]); // name "I\0", len=8 dir=4 (+Y), end
    shx.push(0); // pad to 5 bytes
    let shx_lines = read_shx_lff_glyphs(&shx, "I", 8.0);
    assert_eq!(shx_lines.len(), 1);
    assert!((shx_lines[0].length() - 8.0).abs() < 1e-9);

    // HATCH edge loop (line + arc edges)
    let edge_hatch = "\
0\nSECTION\n2\nENTITIES\n\
0\nHATCH\n5\nF1\n8\n0\n71\n0\n91\n1\n92\n1\n93\n2\n\
72\n1\n10\n0\n20\n0\n11\n10\n21\n0\n\
72\n2\n10\n5\n20\n0\n40\n5\n50\n0\n51\n180\n73\n1\n\
97\n0\n\
0\nENDSEC\n0\nEOF\n";
    let eh_doc = import_dxf_bytes(
        edge_hatch.as_bytes(),
        &DxfImportOptions {
            mode: DxfMode::Modern,
            ..DxfImportOptions::default()
        },
    )
    .unwrap();
    assert_eq!(eh_doc.parts.len(), 1);
    assert!(eh_doc.parts[0].contours[0].closed);
    assert_eq!(eh_doc.parts[0].contours[0].segments.len(), 2);

    // TrueType glyf (NotoSansArabic TTF) and OpenType/CFF (NotoSansSC OTF)
    let ttf_bytes = std::fs::read(fonts_dir().join("NotoSansArabic-Regular-subset.ttf")).unwrap();
    let arabic_cs = ttf_outline_ggo_bezier(&ttf_bytes, 'ا', 10.0).unwrap();
    assert!(!arabic_cs.is_empty());

    let otf_bytes = std::fs::read(fonts_dir().join("NotoSansSC-Regular-subset.otf")).unwrap();
    let sc_cs = ttf_outline_ggo_bezier(&otf_bytes, 'O', 10.0).unwrap();
    assert_eq!(sc_cs.len(), 2);

    // R12 and R2000 DXF export round-trip
    let doc = import_dxf(
        &fixtures_dir().join("files/dxf/basic_r2000.dxf"),
        &DxfImportOptions::default(),
    )
    .unwrap();
    for r2000 in [false, true] {
        let exported = export_dxf(&doc, r2000);
        let re = import_dxf_bytes(&exported.into_bytes(), &DxfImportOptions::default()).unwrap();
        assert_eq!(re.parts.len(), doc.parts.len());
    }

    // Missing SEQEND recovery
    let broken = b"0\nSECTION\n2\nENTITIES\n0\nPOLYLINE\n8\n0\n70\n1\n0\nVERTEX\n10\n0\n20\n0\n0\nVERTEX\n10\n10\n20\n0\n0\nVERTEX\n10\n10\n20\n10\n0\nLINE\n10\n20\n20\n0\n11\n30\n21\n0\n0\nENDSEC\n0\nEOF\n";
    let rec = import_dxf_bytes(broken, &DxfImportOptions::default()).unwrap();
    assert_eq!(rec.parts.len(), 2);
}

#[test]
fn svg_path_arc_css_use_symbol_usvg_and_bomb_limit() {
    // sample.svg deep check
    let doc = import_svg(
        &fixtures_dir().join("files/sample.svg"),
        &SvgImportOptions {
            tol: 0.01,
            ..SvgImportOptions::default()
        },
    )
    .unwrap();
    assert_eq!(doc.parts.len(), 4);
    let total_len: f64 = doc
        .parts
        .iter()
        .flat_map(|p| &p.contours)
        .map(|c| c.length())
        .sum();
    assert!((total_len - 324.6326817818658).abs() < 0.1);

    // Path arc preservation + CSS display:none + <use> of <symbol>
    let svg = r##"<svg xmlns="http://www.w3.org/2000/svg" width="100mm" height="100mm" viewBox="0 0 100 100">
      <style>.hide { display: none; }</style>
      <defs>
        <symbol id="s1" viewBox="0 0 20 20">
          <path d="M 0 10 A 10 10 0 0 1 20 10" fill="none" stroke="black"/>
        </symbol>
      </defs>
      <use href="#s1" x="10" y="10" width="20" height="20"/>
      <rect class="hide" x="0" y="0" width="50" height="50"/>
    </svg>"##;
    let doc2 = import_svg_bytes(svg.as_bytes(), &SvgImportOptions::default()).unwrap();
    assert_eq!(doc2.parts.len(), 1);
    assert!(
        doc2.parts[0].contours[0]
            .segments
            .iter()
            .any(Segment::is_arc)
    );

    // usvg fallback when preserve_arcs == false
    let doc3 = import_svg_bytes(
        svg.as_bytes(),
        &SvgImportOptions {
            preserve_arcs: false,
            ..SvgImportOptions::default()
        },
    )
    .unwrap();
    assert!(!doc3.parts.is_empty());
    assert!(
        doc3.parts
            .iter()
            .flat_map(|p| &p.contours)
            .flat_map(|c| &c.segments)
            .all(Segment::is_line)
    );

    // Nested <use> expansion bomb rejected
    let bomb = r##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">
      <defs>
        <g id="a"><use href="#b"/><use href="#b"/></g>
        <g id="b"><use href="#c"/><use href="#c"/></g>
        <g id="c"><use href="#d"/><use href="#d"/></g>
        <g id="d"><rect width="1" height="1"/></g>
      </defs>
      <use href="#a"/>
    </svg>"##;
    let err = import_svg_bytes(
        bomb.as_bytes(),
        &SvgImportOptions {
            limits: ImportLimits {
                max_entities: 10,
                ..ImportLimits::default()
            },
            ..SvgImportOptions::default()
        },
    )
    .unwrap_err();
    assert!(matches!(
        err,
        SvgError::Limit(LimitError::MaxEntities { .. })
    ));
}

#[test]
fn gcode_modal_g20_g91_m3_m5_r_arcs_and_comments() {
    let nc = "\
(inch square with R arc)
G20 ; inches
G90
M3 S800
G1 X1 Y0 F200
G3 X0 Y1 R1
G91
G1 X0 Y-1
M5
";
    let doc = parse_gcode(nc).unwrap();
    assert_eq!(doc.parts.len(), 1);
    let c = &doc.parts[0].contours[0];
    assert!(c.closed);
    assert_eq!(c.segments.len(), 3);
    assert!(c.segments[1].is_arc());
    let expected_len = 25.4 + 25.4 * std::f64::consts::FRAC_PI_2 + 25.4;
    assert!((c.length() - expected_len).abs() < 1e-6);

    // Round-trip sample.gcode length and CRLF
    let raw = std::fs::read_to_string(fixtures_dir().join("files/sample.gcode")).unwrap();
    let sample_doc = parse_gcode(&raw).unwrap();
    let len: f64 = sample_doc
        .parts
        .iter()
        .flat_map(|p| &p.contours)
        .map(|c| c.length())
        .sum();
    assert!((len - 317.6991118430775).abs() < 1e-6);
    let out = document_to_gcode(&sample_doc);
    assert!(out.contains("\r\n"));
}
