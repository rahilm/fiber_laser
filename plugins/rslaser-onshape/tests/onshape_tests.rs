//! Standalone integration tests for `rslaser-onshape` add-on:
//! fixture parity, blind-pocket & tiny-engraving exclusion under `LargestFace`,
//! non-solid rejection, clean R12/R2000 DXF + `dxf_sanitize` center-mark stripping,
//! `dxf` crate load validation, `PartDto` conversion, HMAC-SHA256 & `/w/`/`/v/`/`/m/` URL parsing,
//! `materials` word-boundary fix, and full `OnshapePluginController` UI flow per `PROTOCOL.md`.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use onshape::{
    BomLine, ContourDto, DocFilter, DocumentHost, FaceSelectionMode, HOST_NOW_UNIX_SECS_KEY,
    HostContext, HttpTransport, KeyValueConfig, KeyValueSecrets, LineSegDto, MaterialMap,
    MaterialSpec, NotifyHost, OnshapeAuthMode, OnshapeClient, OnshapeCredentials,
    OnshapeGeometryError, OnshapePluginController, OnshapeResourceRef, OnshapeSessionInfo,
    PartSummary, PointDto, RawHttpResponse, SegmentDto, WvmType, build_auth_headers,
    build_part_preview, export_profile_r12_bytes, export_profile_r2000_bytes, extract_profile,
    extract_profile_with_options, format_rfc2822_utc_secs, group_bom_by_material_thickness,
    is_non_metal, parse_document_url, profile_to_dxf_string, profile_to_part_dto, sanitize_dxf_str,
    sanitize_part_dto, sign_onshape_hmac, strip_thickness, suggest_materials,
};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};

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
    let m = 0.001;
    let w = 100.0;
    let h = 60.0;
    let mut vertices = Vec::new();
    let mut edges = Vec::new();
    let mut next_id = 1u32;
    let mut add_line = |a: [f64; 3], b: [f64; 3]| -> String {
        let v1 = format!("V{next_id}");
        next_id += 1;
        let v2 = format!("V{next_id}");
        next_id += 1;
        let eid = format!("E{next_id}");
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

struct MemSecrets(RefCell<BTreeMap<String, String>>);
impl MemSecrets {
    fn new() -> Self {
        Self(RefCell::new(BTreeMap::new()))
    }
}
impl KeyValueSecrets for MemSecrets {
    fn get_secret(&self, name: &str) -> Result<Option<String>, String> {
        Ok(self.0.borrow().get(name).filter(|s| !s.is_empty()).cloned())
    }
    fn set_secret(&self, name: &str, value: &str) -> Result<(), String> {
        if value.is_empty() {
            self.0.borrow_mut().remove(name);
        } else {
            self.0
                .borrow_mut()
                .insert(name.to_string(), value.to_string());
        }
        Ok(())
    }
}

struct MemConfig(RefCell<BTreeMap<String, String>>);
impl MemConfig {
    fn new(now_secs: u64) -> Self {
        let mut m = BTreeMap::new();
        m.insert(HOST_NOW_UNIX_SECS_KEY.to_string(), now_secs.to_string());
        Self(RefCell::new(m))
    }
}
impl KeyValueConfig for MemConfig {
    fn get_setting(&self, key: &str) -> Result<Option<String>, String> {
        Ok(self.0.borrow().get(key).cloned())
    }
    fn set_plugin_setting(&self, key: &str, json_val: &str) -> Result<(), String> {
        if !key.starts_with("plugin.onshape.") {
            return Err(format!("permission-denied: {key}"));
        }
        self.0
            .borrow_mut()
            .insert(key.to_string(), json_val.to_string());
        Ok(())
    }
}

struct MemDocHost(RefCell<Vec<(String, String)>>);
impl MemDocHost {
    fn new() -> Self {
        Self(RefCell::new(Vec::new()))
    }
}
impl DocumentHost for MemDocHost {
    fn apply_parts_json(&self, label: &str, parts_json: &str) -> Result<(), String> {
        self.0
            .borrow_mut()
            .push((label.to_string(), parts_json.to_string()));
        Ok(())
    }
}

struct MemNotify(RefCell<Vec<(String, String)>>);
impl MemNotify {
    fn new() -> Self {
        Self(RefCell::new(Vec::new()))
    }
}
impl NotifyHost for MemNotify {
    fn notify(&self, level: &str, message: &str) {
        self.0
            .borrow_mut()
            .push((level.to_string(), message.to_string()));
    }
}

struct MockOnshapeHttp {
    body_json: Value,
    png_b64: String,
    saw_hmac: AtomicBool,
    saw_version_path: AtomicBool,
}

impl HttpTransport for MockOnshapeHttp {
    fn request(
        &self,
        _method: &str,
        url: &str,
        headers: &[(String, String)],
        _body: Option<&[u8]>,
    ) -> Result<RawHttpResponse, String> {
        let has_auth = headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("authorization") && v.starts_with("On AK_TEST:"));
        let has_nonce = headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("on-nonce"));
        let has_date = headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("date"));
        if has_auth && has_nonce && has_date {
            self.saw_hmac.store(true, Ordering::Relaxed);
        }
        if url.contains("/v/ver1/") {
            self.saw_version_path.store(true, Ordering::Relaxed);
        }
        let (status, body) = if url.contains("/api/v6/users/sessioninfo") {
            if !has_auth
                && !headers.iter().any(|(k, v)| {
                    k.eq_ignore_ascii_case("authorization") && v.starts_with("Basic ")
                })
            {
                (401, json!({"message": "unauthorized"}).to_string())
            } else {
                (
                    200,
                    json!({"id": "u42", "name": "Ada Lovelace", "email": "ada@example.com"})
                        .to_string(),
                )
            }
        } else if url.contains("/api/v6/documents?") {
            (
                200,
                json!({
                    "items": [{
                        "id": "doc1",
                        "name": "Robot Chassis",
                        "owner": {"name": "Ada Lovelace"},
                        "defaultWorkspace": {"id": "ws1"},
                        "isContainer": false,
                        "jsonType": "document"
                    }],
                    "next": "https://cad.onshape.com/api/v6/documents?offset=20&limit=20"
                })
                .to_string(),
            )
        } else if url.ends_with("/api/v6/documents/doc1") {
            (
                200,
                json!({
                    "id": "doc1",
                    "name": "Robot Chassis",
                    "defaultWorkspace": {"id": "ws1", "name": "Main"}
                })
                .to_string(),
            )
        } else if url.contains("/documents/d/doc1/workspaces") {
            (200, json!([{"id": "ws1", "name": "Main"}]).to_string())
        } else if url.contains("/documents/d/doc1/versions") {
            (
                200,
                json!([{"id": "ver1", "name": "V1 Release"}]).to_string(),
            )
        } else if url.contains("/elements") {
            (
                200,
                json!([{"id": "ps1", "name": "Base Plates", "elementType": "PARTSTUDIO"}])
                    .to_string(),
            )
        } else if url.contains("/bodydetails") {
            (200, self.body_json.to_string())
        } else if url.contains("/massproperties") {
            (
                200,
                json!({"bodies": {"P1": {"volume": [1.776e-5]}}}).to_string(),
            )
        } else if url.contains("/shadedviews") {
            (200, json!({"images": [self.png_b64]}).to_string())
        } else if url.contains("/api/v6/parts/d/doc1/") {
            (
                200,
                json!([{
                    "partId": "P1",
                    "name": "Side Bracket",
                    "bodyType": "solid",
                    "material": {"displayName": "Aluminum 6061 3mm"},
                    "appearance": {"color": {"red": 120, "green": 180, "blue": 220}, "opacity": 255}
                }])
                .to_string(),
            )
        } else {
            (404, json!({"message": "not found"}).to_string())
        };
        Ok(RawHttpResponse {
            status,
            headers: vec![("content-type".to_string(), "application/json".to_string())],
            body: body.into_bytes(),
        })
    }
}

#[test]
fn extracts_fixtures_and_excludes_blind_pockets_and_tiny_engravings() {
    let cases = onshape_cases();
    for case_name in ["plate_with_holes", "plate_with_slot"] {
        let case = cases
            .iter()
            .find(|c| c["name"] == case_name)
            .expect("fixture case");
        let prof =
            extract_profile(&case["body_response"], case["body_id"].as_str().unwrap()).unwrap();
        assert_eq!(
            prof.chosen_face_id,
            case["chosen_face_id"].as_str().unwrap()
        );
        assert_eq!(prof.face_label, case["face_label"].as_str().unwrap());
        assert_eq!(prof.choice_reason, case["choice_reason"].as_str().unwrap());
        let expected_t = case["plane_thickness_mm"]["v"].as_f64().unwrap();
        assert!((prof.plane_thickness_mm.unwrap() - expected_t).abs() < 1e-9);
        assert!(prof.closed);
        assert_eq!(prof.holes.len(), case["holes"].as_array().unwrap().len());
    }

    // Blind pocket & tiny 0.27% engraving both lose strictly to full-area -Z face.
    for pocket_mm in [30.0, 4.0] {
        let body = make_rect_plate_with_blind_pocket(pocket_mm, true);
        let prof = extract_profile(&body, "POCKETED").unwrap();
        assert_eq!(prof.chosen_face_id, "F_BOT_CLEAN");
        assert_eq!(prof.holes.len(), 1);
        assert_eq!(prof.body_material, "Aluminum 6061 3mm");
    }

    // Legacy mode still selects pocketed side.
    let body = make_rect_plate_with_blind_pocket(30.0, true);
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

    // Reject non-solid bodies.
    for bt in ["SHEET", "WIRE", "MESH"] {
        let resp =
            json!({"bodies": [{"id": "B", "type": bt, "faces": [], "edges": [], "vertices": []}]});
        assert!(matches!(
            extract_profile(&resp, "B").unwrap_err(),
            OnshapeGeometryError::NoSolidBody(_)
        ));
    }
}

#[test]
fn clean_dxf_sanitizer_strips_center_marks_and_loads_in_dxf_crate() {
    let profile = extract_profile(&onshape_cases()[0]["body_response"], "P").unwrap();
    let r12 = std::str::from_utf8(&export_profile_r12_bytes(&profile).unwrap())
        .unwrap()
        .to_string();
    let r2000 = std::str::from_utf8(&export_profile_r2000_bytes(&profile).unwrap())
        .unwrap()
        .to_string();
    assert!(r12.contains("AC1009"));
    assert!(r2000.contains("AC1015"));
    assert!(r2000.contains("$INSUNITS"));

    let mut cur = std::io::Cursor::new(r12.as_bytes());
    let loaded = dxf::Drawing::load(&mut cur).expect("R12 DXF must parse via dxf crate");
    assert!(loaded.entities().count() >= 5);

    let (_, clean_report) = sanitize_dxf_str(&r12).unwrap();
    assert!(clean_report.is_clean());

    // Closed polyline emits flag 70 = 1.
    let mut poly_prof = profile.clone();
    poly_prof.outer.prims = vec![onshape::ProjectedPrim {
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
    assert!(
        profile_to_dxf_string(&poly_prof)
            .unwrap()
            .contains(" 70\n     1\n")
    );

    // Dirty DXF with geometric + center marks on layer 0, BYLAYER dashed, bend/center/defpoints, annotations.
    let dirty = "\
  0
SECTION
  2
TABLES
  0
TABLE
  2
LAYER
 70
     2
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
ENDSEC
  0
EOF
";
    let (clean, report) = sanitize_dxf_str(dirty).unwrap();
    assert_eq!(report.kept_entities, 5);
    assert_eq!(report.stripped_center_marks, 2);
    assert_eq!(report.stripped_layers, 3);
    assert_eq!(report.stripped_linetypes, 1);
    assert_eq!(report.stripped_non_cut_entities, 4);
    assert!(!clean.contains("CENTERLINES"));
    assert!(!clean.contains("PART A"));

    // PartDto conversion + center-mark stripping
    let mut dto = profile_to_part_dto(&profile, "P1", "Plate");
    let before = dto.contours.len();
    dto.contours.push(ContourDto {
        closed: false,
        segments: vec![SegmentDto::Line(LineSegDto::new(
            PointDto::new(15.0, 30.0),
            PointDto::new(25.0, 30.0),
        ))],
    });
    dto.contours.push(ContourDto {
        closed: false,
        segments: vec![SegmentDto::Line(LineSegDto::new(
            PointDto::new(20.0, 25.0),
            PointDto::new(20.0, 35.0),
        ))],
    });
    let (clean_dto, pr) = sanitize_part_dto(&dto);
    assert_eq!(pr.stripped_center_marks, 2);
    assert_eq!(clean_dto.contours.len(), before);
}

#[test]
fn urls_hmac_credentials_materials_and_bom() {
    let w = parse_document_url(
        "https://cad.onshape.com/documents/doc1/w/ws1/e/e1?configuration=default&linkDocumentId=ld1",
    )
    .unwrap();
    assert_eq!(w.wvm_type, WvmType::Workspace);
    assert_eq!(w.configuration, "default");
    assert_eq!(w.link_document_id, "ld1");
    let v = parse_document_url("https://acme.onshape.com/documents/d2/v/ver9/e/e2").unwrap();
    assert_eq!(v.wvm_type, WvmType::Version);
    assert!(parse_document_url("http://cad.onshape.com/documents/d/w/w/e/e").is_err());

    let creds = OnshapeCredentials::new("AK", "SECRET_VALUE");
    assert!(!format!("{creds:?}").contains("SECRET_VALUE"));
    assert!(format!("{creds:?}").contains("[REDACTED]"));
    let date = format_rfc2822_utc_secs(1_700_000_000);
    assert!(date.ends_with("GMT"));
    assert!(
        sign_onshape_hmac(
            &creds,
            "GET",
            "/api/v6/users/sessioninfo",
            "",
            "application/json",
            "NONCE",
            &date,
        )
        .starts_with("On AK:")
    );
    let hdrs = build_auth_headers(
        &creds,
        "GET",
        "/api/v6/users/sessioninfo",
        "",
        "application/json",
        1_700_000_000,
    );
    assert!(hdrs.iter().any(|(k, _)| k == "On-Nonce"));

    assert!(!is_non_metal("Plate 3mm"));
    assert!(!is_non_metal("Steel Plate"));
    assert!(is_non_metal("PLA filament"));
    assert_eq!(strip_thickness("Aluminum 5052 1/8\""), "Aluminum 5052");
    let tech = vec!["AL 5052".into(), "SS 304".into()];
    assert_eq!(
        suggest_materials("Aluminum 5052 3mm", &tech, 1)[0],
        "AL 5052"
    );

    let mut map = MaterialMap::new();
    map.insert(MaterialSpec {
        onshape_name: "Al 5052".into(),
        rslaser_material: "AL 5052".into(),
        density_kg_m3: None,
    });
    assert_eq!(map.resolve("al 5052").unwrap().rslaser_material, "AL 5052");
    let table = group_bom_by_material_thickness(&[BomLine {
        part_id: "p1".into(),
        name: "A".into(),
        part_number: "A-1".into(),
        material: "S235".into(),
        thickness_mm: 3.0,
        quantity: 4,
        description: String::new(),
        processes: Default::default(),
        source: None,
    }]);
    assert_eq!(table.groups[0].total_quantity, 4);

    // Ensure OnshapeClient preserves /v/ path over mock transport.
    let http = MockOnshapeHttp {
        body_json: make_rect_plate_with_blind_pocket(20.0, true),
        png_b64: BASE64.encode([137u8, 80, 78, 71]),
        saw_hmac: AtomicBool::new(false),
        saw_version_path: AtomicBool::new(false),
    };
    let client = OnshapeClient::new(
        OnshapeCredentials::new("AK_TEST", "SK_TEST").with_auth_mode(OnshapeAuthMode::HmacSha256),
        &http,
        1_766_444_700,
        false,
    )
    .unwrap();
    let res = OnshapeResourceRef::new("doc1", WvmType::Version, "ver1", "ps1");
    let parts = client.list_parts(&res).unwrap();
    assert_eq!(parts.len(), 1);
    assert!(http.saw_hmac.load(Ordering::Relaxed));
    assert!(http.saw_version_path.load(Ordering::Relaxed));

    let preview = build_part_preview(
        res,
        PartSummary {
            part_id: "P1".into(),
            name: "Plate".into(),
            is_solid: true,
            material: Some("Aluminum 6061 3mm".into()),
            ..Default::default()
        },
        extract_profile(&http.body_json, "POCKETED").unwrap(),
        None,
        &map,
        &tech,
    )
    .unwrap();
    assert!(preview.feature_free_verified);
    assert_eq!(OnshapeSessionInfo::default().display_label(), "Connected");
    let _ = DocFilter::ALL;
}

#[test]
fn full_controller_protocol_flow_login_browse_preview_nest_and_relaunch() {
    let http = MockOnshapeHttp {
        body_json: make_rect_plate_with_blind_pocket(25.0, true),
        png_b64: BASE64.encode([137u8, 80, 78, 71, 13, 10, 26, 10]),
        saw_hmac: AtomicBool::new(false),
        saw_version_path: AtomicBool::new(false),
    };
    let secrets = MemSecrets::new();
    let config = MemConfig::new(1_766_444_700);
    let doc_host = MemDocHost::new();
    let notify = MemNotify::new();
    let host = HostContext {
        http: &http,
        secrets: &secrets,
        config: &config,
        document: &doc_host,
        notify: &notify,
        allow_localhost: false,
    };

    // 1. Unauthenticated first launch renders single-column login setup.
    let mut ctrl = OnshapePluginController::new();
    let panel: Value = serde_json::from_str(&ctrl.render_workspace(&host, "{}")).unwrap();
    assert_eq!(panel["title"], "Connect to Onshape (One-Time Setup)");
    assert_eq!(panel["left_elements"].as_array().unwrap().len(), 0);

    // 2. Sign in verifies sessioninfo, persists keys & metadata, auto-transitions to browser.
    let ev = json!({
        "type": "button",
        "id": "sign_in",
        "values": {
            "access_key": "AK_TEST",
            "secret_key": "SK_TEST",
            "base_url": "https://cad.onshape.com",
            "auth_mode": "HMAC-SHA256"
        }
    });
    let panel: Value =
        serde_json::from_str(&ctrl.on_ui_event(&host, &ev.to_string()).unwrap()).unwrap();
    assert_eq!(panel["title"], "Import from Onshape");
    assert!(panel["subtitle"].as_str().unwrap().contains("Ada Lovelace"));
    assert!(panel["left_elements"].as_array().unwrap().len() > 0);
    assert!(http.saw_hmac.load(Ordering::Relaxed));
    assert!(secrets.get_secret("access_key").unwrap().is_some());

    // 3. Subsequent launch skips login automatically!
    let mut ctrl2 = OnshapePluginController::new();
    let panel2: Value = serde_json::from_str(&ctrl2.render_workspace(&host, "{}")).unwrap();
    assert_eq!(panel2["title"], "Import from Onshape");
    assert!(
        panel2["subtitle"]
            .as_str()
            .unwrap()
            .contains("Ada Lovelace")
    );

    // 4. Open document -> single solid part auto-extracts clean largest-face DXF preview!
    let open_ev = json!({"type": "row_select", "table_id": "documents_table", "row_id": "doc1"});
    let panel3: Value =
        serde_json::from_str(&ctrl2.on_ui_event(&host, &open_ev.to_string()).unwrap()).unwrap();
    let right = panel3["elements"].as_array().unwrap();
    assert!(right.iter().any(|e| e.get("vector_preview").is_some()));
    assert!(right.iter().any(|e| e.get("image_png_base64").is_some()));
    let vp = right
        .iter()
        .find_map(|e| e.get("vector_preview"))
        .expect("vector_preview element");
    assert_eq!(vp["hole_count"], 1, "blind pocket must be excluded");
    assert!(vp["caption"].as_str().unwrap().contains("100.0 × 60.0 mm"));

    // 5. Add to Nesting sends PROTOCOL.md §4 payload & closes modal.
    let add_ev = json!({
        "type": "button",
        "id": "add_to_nesting",
        "values": {"quantity": 3, "allow_rotations": true}
    });
    let panel4: Value =
        serde_json::from_str(&ctrl2.on_ui_event(&host, &add_ev.to_string()).unwrap()).unwrap();
    assert_eq!(panel4["close_modal"], true);
    let calls = doc_host.0.borrow();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "nest:add");
    let payload: Value = serde_json::from_str(&calls[0].1).unwrap();
    assert_eq!(payload["target"], "nest");
    assert_eq!(payload["name"], "Side Bracket");
    assert_eq!(payload["quantity"], 3);
    assert_eq!(payload["allow_rotations"], true);
    assert_eq!(payload["parts"].as_array().unwrap().len(), 1);

    // 6. Sign out clears secrets and returns to one-time login screen.
    let out_ev = json!({"type": "button", "id": "sign_out"});
    let panel5: Value =
        serde_json::from_str(&ctrl2.on_ui_event(&host, &out_ev.to_string()).unwrap()).unwrap();
    assert_eq!(panel5["title"], "Connect to Onshape (One-Time Setup)");
    assert!(secrets.get_secret("access_key").unwrap().is_none());
}
