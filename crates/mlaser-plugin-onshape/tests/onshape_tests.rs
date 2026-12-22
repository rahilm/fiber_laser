//! Comprehensive integration test suite for `mlaser-plugin-onshape`:
//! fixture parity, one-time `SecretStore` + `ConfigService` login persistence,
//! HMAC-SHA256 signing, `/w/`, `/v/`, `/m/` URL parsing, local mock Onshape REST v6 server,
//! largest-surface-area face selection (blind pocket & engraving exclusion),
//! non-solid rejection, clean R12/R2000 DXF + `dxf_sanitize` center-mark stripping,
//! `profile_to_model_part`, non-metal word-boundary fix, and background worker thread.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use mlaser_notify::secrets::SecretStore;
use mlaser_plugin_onshape::{
    BomLine, DocFilter, FaceSelectionMode, MaterialMap, MaterialSpec, OnshapeAuthMode,
    OnshapeClientBuilder, OnshapeCredentialStore, OnshapeCredentials, OnshapeGeometryError,
    OnshapeResourceRef, OnshapeService, OnshapeSessionInfo, OnshapeWorkerEvent,
    OnshapeWorkerRequest, PartSummary, WvmType, build_auth_headers, build_part_preview,
    export_profile_r12_bytes, export_profile_r2000_bytes, extract_profile,
    extract_profile_with_options, format_rfc2822_utc, group_bom_by_material_thickness,
    is_non_metal, parse_document_url, profile_to_dxf_string, profile_to_model_part,
    sanitize_dxf_str, sanitize_model_part, sign_onshape_hmac, strip_thickness, suggest_materials,
};
use mlaser_services::config::ConfigService;
use mlaser_services::orders::OrderBook;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tempfile::tempdir;

fn onshape_cases() -> Vec<Value> {
    let raw = std::fs::read_to_string("../../test-fixtures/domain_vectors.json")
        .expect("domain_vectors.json fixture must exist");
    let v: Value = serde_json::from_str(&raw).unwrap();
    v["onshape_geometry"]["cases"].as_array().unwrap().clone()
}

fn vec3(x: f64, y: f64, z: f64) -> Value {
    json!({"x": x, "y": y, "z": z})
}

fn make_rect_plate_with_blind_pocket(pocket_size_mm: f64, has_through_hole: bool) -> Value {
    // 100 x 60 x 3 mm plate. Top (+Z, z=0.003) has a blind pocket reducing its area.
    // Bottom (-Z, z=0.000) is clean full area 6000 mm^2 (minus through-hole if present).
    let m = 0.001;
    let w = 100.0;
    let h = 60.0;
    let mut vertices = Vec::new();
    let mut edges = Vec::new();
    let mut next_id = 1u32;
    let mut add_line = |a: [f64; 3], b: [f64; 3]| -> String {
        let v1 = format!("V{}", next_id);
        next_id += 1;
        let v2 = format!("V{}", next_id);
        next_id += 1;
        let eid = format!("E{}", next_id);
        next_id += 1;
        vertices.push(json!({"id": v1, "point": vec3(a[0]*m, a[1]*m, a[2]*m)}));
        vertices.push(json!({"id": v2, "point": vec3(b[0]*m, b[1]*m, b[2]*m)}));
        edges.push(json!({
            "id": eid,
            "vertices": [v1, v2],
            "curve": {"type": "LINE"},
            "geometry": {
                "startPoint": vec3(a[0]*m, a[1]*m, a[2]*m),
                "endPoint": vec3(b[0]*m, b[1]*m, b[2]*m)
            }
        }));
        eid
    };
    let mut rect_loop = |x0: f64, y0: f64, x1: f64, y1: f64, z: f64, is_outer: bool| -> Value {
        let e1 = add_line([x0, y0, z], [x1, y0, z]);
        let e2 = add_line([x1, y0, z], [x1, y1, z]);
        let e3 = add_line([x1, y1, z], [x0, y1, z]);
        let e4 = add_line([x0, y1, z], [x0, y0, z]);
        json!({
            "isOuter": is_outer,
            "coedges": [
                {"edgeId": e1}, {"edgeId": e2}, {"edgeId": e3}, {"edgeId": e4}
            ]
        })
    };

    let outer_top = rect_loop(0.0, 0.0, w, h, 3.0, true);
    let pocket_top = rect_loop(
        10.0,
        10.0,
        10.0 + pocket_size_mm,
        10.0 + pocket_size_mm,
        3.0,
        false,
    );
    let pocket_floor = rect_loop(
        10.0,
        10.0,
        10.0 + pocket_size_mm,
        10.0 + pocket_size_mm,
        1.5,
        true,
    );
    let outer_bot = rect_loop(0.0, 0.0, w, h, 0.0, true);

    let mut top_loops = vec![outer_top, pocket_top];
    let mut bot_loops = vec![outer_bot];
    let mut hole_area_mm2 = 0.0;

    if has_through_hole {
        let r = 5.0;
        let eid_t = format!("E{next_id}");
        let eid_b = format!("E{}", next_id + 1);
        edges.push(json!({
            "id": eid_t,
            "vertices": [],
            "curve": {"type": "CIRCLE", "origin": vec3(80.0*m, 30.0*m, 3.0*m), "normal": vec3(0.0, 0.0, 1.0), "radius": r*m},
            "geometry": {}
        }));
        edges.push(json!({
            "id": eid_b,
            "vertices": [],
            "curve": {"type": "CIRCLE", "origin": vec3(80.0*m, 30.0*m, 0.0), "normal": vec3(0.0, 0.0, -1.0), "radius": r*m},
            "geometry": {}
        }));
        top_loops.push(json!({"isOuter": false, "coedges": [{"edgeId": eid_t}]}));
        bot_loops.push(json!({"isOuter": false, "coedges": [{"edgeId": eid_b}]}));
        hole_area_mm2 = std::f64::consts::PI * r * r;
    }

    let pocket_area_mm2 = pocket_size_mm * pocket_size_mm;
    let bot_area_m2 = (w * h - hole_area_mm2) * 1e-6;
    let top_area_m2 = (w * h - hole_area_mm2 - pocket_area_mm2) * 1e-6;
    let floor_area_m2 = pocket_area_mm2 * 1e-6;

    json!({
        "bodies": [{
            "id": "POCKETED",
            "type": "SOLID",
            "properties": {"material": {"displayName": "Aluminum 6061 3mm"}},
            "vertices": vertices,
            "edges": edges,
            "faces": [
                {
                    "id": "F_TOP_POCKETED",
                    "area": top_area_m2,
                    "surface": {"type": "PLANE", "origin": vec3(0.0, 0.0, 3.0*m), "normal": vec3(0.0, 0.0, 1.0)},
                    "loops": top_loops
                },
                {
                    "id": "F_POCKET_FLOOR",
                    "area": floor_area_m2,
                    "surface": {"type": "PLANE", "origin": vec3(0.0, 0.0, 1.5*m), "normal": vec3(0.0, 0.0, 1.0)},
                    "loops": [pocket_floor]
                },
                {
                    "id": "F_BOT_CLEAN",
                    "area": bot_area_m2,
                    "surface": {"type": "PLANE", "origin": vec3(0.0, 0.0, 0.0), "normal": vec3(0.0, 0.0, -1.0)},
                    "loops": bot_loops
                }
            ]
        }]
    })
}

#[test]
fn extracts_plate_with_holes_matching_fixture() {
    let cases = onshape_cases();
    let case = cases
        .iter()
        .find(|c| c["name"] == "plate_with_holes")
        .expect("plate_with_holes fixture case");

    let profile =
        extract_profile(&case["body_response"], case["body_id"].as_str().unwrap()).unwrap();
    assert_eq!(
        profile.chosen_face_id,
        case["chosen_face_id"].as_str().unwrap()
    );
    assert_eq!(profile.face_label, case["face_label"].as_str().unwrap());
    assert_eq!(
        profile.choice_reason,
        case["choice_reason"].as_str().unwrap()
    );
    assert_eq!(
        profile.planar_face_count,
        case["planar_face_count"].as_u64().unwrap() as usize
    );
    let expected_t = case["plane_thickness_mm"]["v"].as_f64().unwrap();
    assert!((profile.plane_thickness_mm.unwrap() - expected_t).abs() < 1e-9);
    assert!((profile.thickness_mm.unwrap() - expected_t).abs() < 1e-9);
    assert_eq!(
        profile.exact_edges,
        case["exact_edges"].as_u64().unwrap() as usize
    );
    assert_eq!(profile.tessellated_edges, 0);
    assert!(profile.closed);
    assert_eq!(profile.holes.len(), case["holes"].as_array().unwrap().len());
    assert_eq!(profile.hole_count, profile.holes.len());
    assert!(profile.face_area_mm2 > 0.0);
    assert!(profile.outer_area_mm2 > profile.face_area_mm2);
    assert!(!profile.available_faces.is_empty());
}

#[test]
fn extracts_plate_with_slot_matching_fixture() {
    let cases = onshape_cases();
    let case = cases
        .iter()
        .find(|c| c["name"] == "plate_with_slot")
        .expect("plate_with_slot fixture case");

    let profile =
        extract_profile(&case["body_response"], case["body_id"].as_str().unwrap()).unwrap();
    assert_eq!(profile.chosen_face_id, "F1");
    assert!((profile.plane_thickness_mm.unwrap() - 3.0).abs() < 1e-9);
    assert_eq!(
        profile.exact_edges,
        case["exact_edges"].as_u64().unwrap() as usize
    );
    assert_eq!(profile.holes.len(), 1);
    assert!(profile.holes[0].prims.iter().any(|p| p.kind == "arc"));
}

#[test]
fn largest_face_excludes_blind_pocket_and_tiny_engraving() {
    // 1. Standard 30x30 mm blind pocket on +Z face (with 1 real through-hole).
    let body = make_rect_plate_with_blind_pocket(30.0, true);
    let clean = extract_profile(&body, "POCKETED").unwrap();
    assert_eq!(
        clean.chosen_face_id, "F_BOT_CLEAN",
        "LargestFace must select un-pocketed back face"
    );
    assert_eq!(
        clean.holes.len(),
        1,
        "only the through-hole should remain (zero blind-pocket loops)"
    );
    assert_eq!(clean.body_material, "Aluminum 6061 3mm");

    // 2. Tiny 4x4 mm (16 mm^2 = 0.27% of 6000 mm^2) blind engraving on +Z must STILL lose to -Z!
    let tiny = make_rect_plate_with_blind_pocket(4.0, true);
    let clean_tiny = extract_profile(&tiny, "POCKETED").unwrap();
    assert_eq!(clean_tiny.chosen_face_id, "F_BOT_CLEAN");
    assert_eq!(clean_tiny.holes.len(), 1);

    // 3. Legacy SideWithFeatures still selects the pocketed +Z side.
    let legacy = extract_profile_with_options(
        &body,
        "POCKETED",
        &FaceSelectionMode::SideWithFeatures,
        None,
        None,
    )
    .unwrap();
    assert_eq!(legacy.chosen_face_id, "F_TOP_POCKETED");
    assert_eq!(legacy.holes.len(), 2);

    // 4. Manual override selects requested face; missing override falls back cleanly.
    let ov = extract_profile_with_options(
        &body,
        "POCKETED",
        &FaceSelectionMode::OverrideFaceId("F_POCKET_FLOOR".into()),
        None,
        None,
    )
    .unwrap();
    assert_eq!(ov.chosen_face_id, "F_POCKET_FLOOR");
    let missing_ov = extract_profile_with_options(
        &body,
        "POCKETED",
        &FaceSelectionMode::OverrideFaceId("NO_SUCH_FACE".into()),
        None,
        None,
    )
    .unwrap();
    assert_eq!(missing_ov.chosen_face_id, "F_BOT_CLEAN");
    assert!(missing_ov.choice_reason.contains("missing"));
}

#[test]
fn rejects_non_solid_sheet_wire_and_mesh_bodies() {
    for body_type in ["SHEET", "WIRE", "MESH"] {
        let resp = json!({
            "bodies": [{
                "id": "NON_SOLID",
                "type": body_type,
                "faces": [],
                "edges": [],
                "vertices": []
            }]
        });
        let err = extract_profile(&resp, "NON_SOLID").unwrap_err();
        assert!(
            matches!(err, OnshapeGeometryError::NoSolidBody(_)),
            "expected NoSolidBody for {body_type}, got {err:?}"
        );
    }
}

#[test]
fn exports_clean_dxf_and_model_part_with_closed_loops() {
    let cases = onshape_cases();
    let profile = extract_profile(&cases[0]["body_response"], "P").unwrap();

    let r12 = export_profile_r12_bytes(&profile).unwrap();
    let r12_str = std::str::from_utf8(&r12).unwrap();
    assert!(r12_str.contains("AC1009"));
    assert!(r12_str.contains("ENTITIES"));
    assert!(r12_str.contains("EOF"));

    let r2000 = export_profile_r2000_bytes(&profile).unwrap();
    let r2000_str = std::str::from_utf8(&r2000).unwrap();
    assert!(r2000_str.contains("AC1015"));
    assert!(r2000_str.contains("$INSUNITS"));

    let (_, report) = sanitize_dxf_str(r12_str).unwrap();
    assert!(
        report.is_clean(),
        "B-rep DXF must already be 100% clean: {report:?}"
    );

    let part = profile_to_model_part(&profile, 42);
    assert_eq!(part.uid, 42);
    assert_eq!(part.contours.len(), 1 + profile.holes.len());
    assert!(part.contours.iter().all(|c| c.closed));
    let bb = part.bbox();
    assert!((bb.min.x - 0.0).abs() < 1e-6);
    assert!((bb.min.y - 0.0).abs() < 1e-6);
    assert!((bb.max.x - 100.0).abs() < 1e-4);
    assert!((bb.max.y - 60.0).abs() < 1e-4);

    // Closed polyline (ellipse/spline) must emit DXF flag 70 = 1.
    let mut poly_prof = profile.clone();
    poly_prof.outer.prims = vec![mlaser_plugin_onshape::ProjectedPrim {
        kind: "poly".into(),
        center: [0.0, 0.0],
        radius: 0.0,
        a0: 0.0,
        a1: 0.0,
        pts: vec![
            [0.0, 0.0],
            [10.0, 0.0],
            [10.0, 10.0],
            [0.0, 10.0],
            [0.0, 0.0],
        ],
        reversed: false,
    }];
    let dxf_poly = profile_to_dxf_string(&poly_prof).unwrap();
    assert!(
        dxf_poly.contains(" 70\n     1\n"),
        "closed poly must set flag 70=1"
    );
}

#[test]
fn sanitizer_strips_center_marks_layers_linetypes_and_annotations_preserving_cut_loops() {
    let dirty_dxf = "\
  0
SECTION
  2
TABLES
  0
TABLE
  2
LAYER
 70
     3
  0
LAYER
  2
0
 70
     0
 62
     7
  6
CONTINUOUS
  0
LAYER
  2
MY_DASHED_REF
 70
     0
 62
     1
  6
DASHED
  0
ENDTAB
  0
ENDSEC
  0
SECTION
  2
ENTITIES
  0
LINE
  8
0
 10
0.0
 20
0.0
 30
0.0
 11
100.0
 21
0.0
 31
0.0
  0
LINE
  8
0
 10
100.0
 20
0.0
 30
0.0
 11
100.0
 21
60.0
 31
0.0
  0
LINE
  8
0
 10
100.0
 20
60.0
 30
0.0
 11
0.0
 21
60.0
 31
0.0
  0
LINE
  8
0
 10
0.0
 20
60.0
 30
0.0
 11
0.0
 21
0.0
 31
0.0
  0
CIRCLE
  8
0
 10
50.0
 20
30.0
 30
0.0
 40
10.0
  0
LINE
  8
0
 10
44.0
 20
30.0
 30
0.0
 11
56.0
 21
30.0
 31
0.0
  0
LINE
  8
0
 10
50.0
 20
24.0
 30
0.0
 11
50.0
 21
36.0
 31
0.0
  0
LINE
  8
CENTERLINES
 10
0.0
 20
30.0
 30
0.0
 11
100.0
 21
30.0
 31
0.0
  0
LINE
  8
BEND_UP
 10
20.0
 20
0.0
 30
0.0
 11
20.0
 21
60.0
 31
0.0
  0
LINE
  8
DEFPOINTS
 10
0.0
 20
0.0
 30
0.0
 11
100.0
 21
60.0
 31
0.0
  0
LINE
  8
MY_DASHED_REF
 10
0.0
 20
10.0
 30
0.0
 11
100.0
 21
10.0
 31
0.0
  0
TEXT
  8
0
 10
10.0
 20
10.0
 30
0.0
  1
PART A
  0
DIMENSION
  8
0
 10
0.0
 20
0.0
 30
0.0
  0
POINT
  8
0
 10
50.0
 20
30.0
 30
0.0
  0
MTEXT
  8
0
 10
5.0
 20
5.0
 30
0.0
  1
BEND 90
  0
LINE
  8
0
 10
70.0
 20
20.0
 30
0.0
 11
70.0
 21
20.0
 31
0.0
  0
ENDSEC
  0
EOF
";
    let (clean, report) = sanitize_dxf_str(dirty_dxf).unwrap();
    assert_eq!(report.kept_entities, 5, "4 outer lines + 1 hole circle");
    assert_eq!(
        report.stripped_center_marks, 2,
        "geometric + crosshair on layer 0"
    );
    assert_eq!(report.stripped_layers, 3, "CENTERLINES, BEND_UP, DEFPOINTS");
    assert_eq!(report.stripped_linetypes, 1, "BYLAYER DASHED");
    assert_eq!(
        report.stripped_non_cut_entities, 4,
        "TEXT, DIMENSION, POINT, MTEXT"
    );
    assert_eq!(report.stripped_degenerate, 1, "zero-length LINE");
    assert!(!clean.contains("CENTERLINES"));
    assert!(!clean.contains("BEND_UP"));
    assert!(!clean.contains("DEFPOINTS"));
    assert!(!clean.contains("PART A"));
    assert!(!clean.contains("44.0"));
    assert!(clean.contains("CIRCLE"));

    // Verify sanitize_model_part also removes isolated + crosshair contours cleanly.
    let mut part = profile_to_model_part(
        &extract_profile(&onshape_cases()[0]["body_response"], "P").unwrap(),
        99,
    );
    let before = part.contours.len();
    part.contours.push(mlaser_model::Contour::new(
        vec![mlaser_model::Segment::Line(mlaser_model::Line::new(
            mlaser_model::Point::new(15.0, 30.0),
            mlaser_model::Point::new(25.0, 30.0),
        ))],
        false,
    ));
    part.contours.push(mlaser_model::Contour::new(
        vec![mlaser_model::Segment::Line(mlaser_model::Line::new(
            mlaser_model::Point::new(20.0, 25.0),
            mlaser_model::Point::new(20.0, 35.0),
        ))],
        false,
    ));
    let (cleaned, preport) = sanitize_model_part(&part);
    assert_eq!(preport.stripped_center_marks, 2);
    assert_eq!(cleaned.contours.len(), before);
}

#[test]
fn credential_store_persists_once_redacts_debug_and_signs_out() {
    let dir = tempdir().unwrap();
    let secrets = Arc::new(SecretStore::new(dir.path().join("secrets.json"), false));
    let store = OnshapeCredentialStore::new(secrets);
    let mut cfg = ConfigService::new("params");

    assert!(!store.has_saved_credentials());
    let creds = OnshapeCredentials::new("AK_TEST_123", "SK_SUPER_SECRET_XYZ")
        .with_base_url("https://acme.onshape.com")
        .with_api_version("v6")
        .with_auth_mode(OnshapeAuthMode::HmacSha256);

    let dbg = format!("{creds:?}");
    assert!(dbg.contains("AK_TEST_123"));
    assert!(dbg.contains("[REDACTED]"));
    assert!(!dbg.contains("SK_SUPER_SECRET_XYZ"));

    store.save(&creds, &mut cfg).unwrap();
    store
        .save_session_metadata(
            &OnshapeSessionInfo {
                user_id: "u1".into(),
                name: "Ada Lovelace".into(),
                email: "ada@example.com".into(),
                company_name: "Analytical".into(),
            },
            &mut cfg,
        )
        .unwrap();

    let cfg_path = dir.path().join("config.json");
    cfg.save_json(&cfg_path).unwrap();
    let cfg_text = std::fs::read_to_string(&cfg_path).unwrap();
    assert!(!cfg_text.contains("SK_SUPER_SECRET_XYZ"));
    assert!(!cfg_text.contains("AK_TEST_123"));

    // Reload from disk simulating second launch.
    let mut cfg2 = ConfigService::new("params");
    cfg2.register_onshape_defaults();
    cfg2.load_json(&cfg_path).unwrap();
    assert!(store.has_saved_credentials());
    let loaded = store.load(&cfg2).unwrap();
    assert_eq!(loaded, creds);
    assert_eq!(
        store.saved_session_label(&cfg2),
        Some(("Ada Lovelace".into(), "ada@example.com".into()))
    );

    store.sign_out(&mut cfg2).unwrap();
    assert!(!store.has_saved_credentials());
    assert!(store.load(&cfg2).is_none());
    assert!(store.saved_session_label(&cfg2).is_none());
}

#[test]
fn parses_wvm_urls_with_configuration_and_signs_hmac() {
    let w = parse_document_url(
        "https://cad.onshape.com/documents/doc1/w/ws1/e/elem1?configuration=default&linkDocumentId=ld1",
    )
    .unwrap();
    assert_eq!(w.document_id, "doc1");
    assert_eq!(w.wvm_type, WvmType::Workspace);
    assert_eq!(w.wvm_id, "ws1");
    assert_eq!(w.element_id, "elem1");
    assert_eq!(w.configuration, "default");
    assert_eq!(w.link_document_id, "ld1");

    let v = parse_document_url("https://acme.onshape.com/documents/d2/v/ver9/e/e2").unwrap();
    assert_eq!(v.wvm_type, WvmType::Version);
    assert_eq!(v.wvm_id, "ver9");

    let m = parse_document_url("https://cad.onshape.com/documents/d3/m/mv7/e/e3").unwrap();
    assert_eq!(m.wvm_type, WvmType::Microversion);
    assert_eq!(m.wvm_id, "mv7");

    assert!(parse_document_url("http://cad.onshape.com/documents/d/w/w/e/e").is_err());
    assert!(parse_document_url("https://evil.example.com/documents/d/w/w/e/e").is_err());

    let creds = OnshapeCredentials::new("access1", "secret1");
    let date = format_rfc2822_utc(UNIX_EPOCH + Duration::from_secs(1_700_000_000));
    assert!(date.ends_with("GMT"));
    let sig1 = sign_onshape_hmac(
        &creds,
        "GET",
        "/api/v6/users/sessioninfo",
        "",
        "application/json",
        "NONCE12345678901234567890",
        &date,
    );
    assert!(sig1.starts_with("On access1:"));
    let headers = build_auth_headers(
        &creds,
        "GET",
        "/api/v6/users/sessioninfo",
        "",
        "application/json",
    );
    assert!(headers.iter().any(|(k, _)| k == "On-Nonce"));
    assert!(headers.iter().any(|(k, _)| k == "Date"));
    assert!(
        headers
            .iter()
            .any(|(k, v)| k == "Authorization" && v.starts_with("On access1:"))
    );
}

#[test]
fn mock_onshape_v6_server_end_to_end_and_worker() {
    let body_fixture = make_rect_plate_with_blind_pocket(25.0, true);
    let png_b64 = BASE64.encode([137u8, 80, 78, 71, 13, 10, 26, 10]);
    let seen_hmac = Arc::new(AtomicBool::new(false));
    let seen_version_path = Arc::new(AtomicBool::new(false));
    let seen_hmac_t = seen_hmac.clone();
    let seen_ver_t = seen_version_path.clone();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_t = stop.clone();
    listener.set_nonblocking(true).unwrap();

    let srv = std::thread::spawn(move || {
        while !stop_t.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                    let mut buf = [0u8; 8192];
                    let mut total = 0usize;
                    while total < buf.len() {
                        match stream.read(&mut buf[total..]) {
                            Ok(0) => break,
                            Ok(k) => {
                                total += k;
                                if buf[..total].windows(4).any(|w| w == b"\r\n\r\n") {
                                    break;
                                }
                            }
                            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                            Err(_) => break,
                        }
                    }
                    if total == 0 {
                        continue;
                    }
                    let req = String::from_utf8_lossy(&buf[..total]);
                    let first = req.lines().next().unwrap_or("");
                    let path_q = first.split_whitespace().nth(1).unwrap_or("/");
                    let lower = req.to_ascii_lowercase();
                    if lower.contains("authorization: on ak: ")
                        || lower.contains("authorization: on ak:")
                    {
                        if lower.contains("on-nonce:") {
                            seen_hmac_t.store(true, Ordering::Relaxed);
                        }
                    }
                    if path_q.contains("/v/ver1/") {
                        seen_ver_t.store(true, Ordering::Relaxed);
                    }
                    let (status, resp_body) = if path_q.starts_with("/api/v6/users/sessioninfo") {
                        (
                            "200 OK",
                            json!({"id": "u42", "name": "Grace Hopper", "email": "grace@example.com"}).to_string(),
                        )
                    } else if path_q.starts_with("/api/v6/documents?") {
                        (
                            "200 OK",
                            json!({
                                "items": [{
                                    "id": "doc1",
                                    "name": "Robot Bracket",
                                    "defaultWorkspace": {"id": "ws1"},
                                    "owner": {"name": "Grace"},
                                    "isContainer": false,
                                    "jsonType": "document"
                                }],
                                "next": "http://127.0.0.1/api/v6/documents?offset=20&limit=20"
                            })
                            .to_string(),
                        )
                    } else if path_q == "/api/v6/documents/doc1" {
                        (
                            "200 OK",
                            json!({"id": "doc1", "name": "Robot Bracket", "defaultWorkspace": {"id": "ws1", "name": "Main"}}).to_string(),
                        )
                    } else if path_q == "/api/v6/documents/d/doc1/workspaces" {
                        ("200 OK", json!([{"id": "ws1", "name": "Main"}]).to_string())
                    } else if path_q == "/api/v6/documents/d/doc1/versions" {
                        ("200 OK", json!([{"id": "ver1", "name": "V1"}]).to_string())
                    } else if path_q.contains("/currentmicroversion") {
                        ("200 OK", json!({"microversion": "mv123"}).to_string())
                    } else if path_q.contains("/elements") {
                        (
                            "200 OK",
                            json!([{"id": "ps1", "name": "Part Studio 1", "elementType": "PARTSTUDIO"}]).to_string(),
                        )
                    } else if path_q.contains("/bodydetails") {
                        ("200 OK", body_fixture.to_string())
                    } else if path_q.contains("/massproperties") {
                        (
                            "200 OK",
                            json!({"bodies": {"P1": {"volume": [1.8e-5]}}}).to_string(),
                        )
                    } else if path_q.contains("/shadedviews") {
                        ("200 OK", json!({"images": [png_b64]}).to_string())
                    } else if path_q.starts_with("/api/v6/parts/d/doc1/") {
                        (
                            "200 OK",
                            json!([{
                                "partId": "P1",
                                "name": "Plate",
                                "bodyType": "solid",
                                "material": {"displayName": "Aluminum 6061 3mm"},
                                "appearance": {"color": {"red": 120, "green": 180, "blue": 220}, "opacity": 255}
                            }])
                            .to_string(),
                        )
                    } else {
                        ("404 Not Found", json!({"message": "not found"}).to_string())
                    };
                    let resp = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_body}",
                        resp_body.len()
                    );
                    let _ = stream.write_all(resp.as_bytes());
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });

    let base_url = format!("http://{addr}");
    let creds = OnshapeCredentials::new("AK", "SK")
        .with_base_url(&base_url)
        .with_api_version("v6")
        .with_auth_mode(OnshapeAuthMode::HmacSha256);
    let cache = tempdir().unwrap();
    let client = OnshapeClientBuilder::new(creds.clone())
        .allow_insecure_localhost_for_tests(true)
        .cache_dir(cache.path().join("cache"))
        .build()
        .unwrap();

    // Direct version resource verifies /v/ver1/ path is preserved (no hardcoded /w/).
    let ver_res = OnshapeResourceRef::new("doc1", WvmType::Version, "ver1", "ps1");
    let parts = client.list_parts(&ver_res).unwrap();
    assert_eq!(parts.len(), 1);
    assert!(parts[0].is_solid);
    assert_eq!(parts[0].color_rgba, Some([120, 180, 220, 255]));
    assert!(seen_hmac.load(Ordering::Relaxed));
    assert!(seen_version_path.load(Ordering::Relaxed));

    // Cache hit check on immutable version bodydetails.
    let _ = client.fetch_part_bodies(&ver_res, "P1").unwrap();
    let calls_after_first = client.api_calls();
    let _ = client.fetch_part_bodies(&ver_res, "P1").unwrap();
    assert_eq!(client.api_calls(), calls_after_first);
    assert!(client.cache_hits() >= 1);

    // Non-blocking worker roundtrip.
    let svc = OnshapeService::new();
    svc.set_cache_dir(Some(cache.path().join("svc_cache")));
    let worker = svc.start_worker();
    assert!(worker.send(OnshapeWorkerRequest::VerifyLogin {
        creds,
        allow_localhost: true,
    }));
    let wait_evt = |pred: &dyn Fn(&OnshapeWorkerEvent) -> bool| -> OnshapeWorkerEvent {
        let deadline = SystemTime::now() + Duration::from_secs(5);
        loop {
            for e in worker.poll_events() {
                if pred(&e) {
                    return e;
                }
            }
            assert!(
                SystemTime::now() < deadline,
                "timed out waiting for worker event"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let ev = wait_evt(&|e| matches!(e, OnshapeWorkerEvent::LoginVerified { .. }));
    assert!(matches!(ev, OnshapeWorkerEvent::LoginVerified { .. }));

    worker.send(OnshapeWorkerRequest::ListDocuments {
        filter: DocFilter::Recent,
        query: "Robot".into(),
        offset: 0,
        limit: 20,
        append: false,
    });
    let ev = wait_evt(&|e| matches!(e, OnshapeWorkerEvent::DocumentsLoaded { .. }));
    let OnshapeWorkerEvent::DocumentsLoaded { page, .. } = ev else {
        panic!("expected DocumentsLoaded");
    };
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.next_offset, Some(20));

    let part = PartSummary {
        part_id: "P1".into(),
        name: "Plate".into(),
        is_solid: true,
        material: Some("Aluminum 6061 3mm".into()),
        ..Default::default()
    };
    worker.send(OnshapeWorkerRequest::FetchPreview {
        request_id: 1,
        resource: ver_res.clone(),
        part: part.clone(),
        face_mode: FaceSelectionMode::LargestFace,
        fetch_thumbnail: true,
    });
    let ev = wait_evt(&|e| matches!(e, OnshapeWorkerEvent::PreviewReady { .. }));
    let OnshapeWorkerEvent::PreviewReady { preview, .. } = ev else {
        panic!("expected PreviewReady");
    };
    assert!(preview.feature_free_verified);
    assert_eq!(preview.profile.chosen_face_id, "F_BOT_CLEAN");
    assert_eq!(preview.profile.hole_count, 1);
    assert!(preview.shaded_png.is_some());

    let out_dxf = cache.path().join("exports").join("plate.dxf");
    worker.send(OnshapeWorkerRequest::ExportCleanDxf {
        resource: ver_res,
        part,
        face_mode: FaceSelectionMode::LargestFace,
        out_path: out_dxf.clone(),
    });
    let _ = wait_evt(&|e| matches!(e, OnshapeWorkerEvent::DxfExported { .. }));
    assert!(out_dxf.exists());

    worker.send(OnshapeWorkerRequest::SignOut);
    let _ = wait_evt(&|e| matches!(e, OnshapeWorkerEvent::SignedOut));

    stop.store(true, Ordering::Relaxed);
    drop(worker);
    let _ = srv.join();
}

#[test]
fn materials_word_boundary_bom_and_preview_bundle() {
    assert!(
        !is_non_metal("Plate 3mm"),
        "\"Plate\" must not match \"pla\""
    );
    assert!(!is_non_metal("Steel Plate"));
    assert!(!is_non_metal("Aluminum 5052 1/8\""));
    assert!(is_non_metal("PLA filament"));
    assert!(is_non_metal("Acrylic 3mm"));
    assert!(is_non_metal("Plywood 6mm"));
    assert_eq!(strip_thickness("Aluminum 5052 1/8\""), "Aluminum 5052");

    let tech = vec!["AL 5052".into(), "SS 304".into(), "Mild Steel".into()];
    let sugg = suggest_materials("Aluminum 5052 3mm", &tech, 2);
    assert_eq!(sugg.first().map(String::as_str), Some("AL 5052"));

    let mut map = MaterialMap::new();
    map.insert(MaterialSpec {
        onshape_name: "Stainless Steel - 304".into(),
        mlaser_material: "304".into(),
        density_kg_m3: Some(8000.0),
    });
    assert_eq!(
        map.resolve("stainless steel - 304")
            .unwrap()
            .mlaser_material,
        "304"
    );

    let table = group_bom_by_material_thickness(&[
        BomLine {
            part_id: "p1".into(),
            name: "Plate A".into(),
            part_number: "A-1".into(),
            material: "S235".into(),
            thickness_mm: 3.0,
            quantity: 4,
            description: String::new(),
            processes: Default::default(),
            source: None,
        },
        BomLine {
            part_id: "p2".into(),
            name: "Plate B".into(),
            part_number: "B-1".into(),
            material: "S235".into(),
            thickness_mm: 3.0,
            quantity: 6,
            description: String::new(),
            processes: Default::default(),
            source: None,
        },
    ]);
    assert_eq!(table.groups.len(), 1);
    assert_eq!(table.groups[0].total_quantity, 10);

    let body = make_rect_plate_with_blind_pocket(20.0, true);
    let profile = extract_profile(&body, "POCKETED").unwrap();
    let preview = build_part_preview(
        OnshapeResourceRef::new("d", WvmType::Workspace, "w", "e"),
        PartSummary {
            part_id: "P1".into(),
            name: "Bracket".into(),
            is_solid: true,
            material: Some("Aluminum 5052 3mm".into()),
            ..Default::default()
        },
        profile,
        None,
        &map,
        &tech,
    )
    .unwrap();
    assert!(preview.feature_free_verified);
    assert_eq!(preview.suggested_material.as_deref(), Some("AL 5052"));

    // Idempotent order-book replacement test.
    let mut book = OrderBook::new();
    let mut ws = mlaser_plugin_onshape::OnshapeWorkspaceState::default();
    ws.document_name = "Robot".into();
    let out = tempdir().unwrap();
    let prof = extract_profile(&body, "POCKETED").unwrap();
    ws.export_profiles_to_orders(&[(&prof, "S235", 2)], out.path(), &map, &mut book);
    ws.export_profiles_to_orders(&[(&prof, "S235", 5)], out.path(), &map, &mut book);
    assert_eq!(book.lines().len(), 1);
    assert_eq!(book.lines()[0].quantity, 5);
}

#[test]
fn onshape_client_rejects_plaintext_http_base_url() {
    let err = OnshapeClientBuilder::new(
        OnshapeCredentials::new("a", "b").with_base_url("http://cad.onshape.com"),
    )
    .build()
    .unwrap_err();
    assert!(err.to_string().contains("HTTPS"));
}
