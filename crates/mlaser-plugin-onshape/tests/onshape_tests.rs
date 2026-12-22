//! Red-Green TDD integration test suite for `mlaser-plugin-onshape`.

use mlaser_plugin_onshape::{
    BomLine, MaterialMap, MaterialSpec, OnshapeClient, OnshapeCredentials,
    export_profile_r12_bytes, extract_profile, group_bom_by_material_thickness,
};
use serde_json::Value;

fn onshape_cases() -> Vec<Value> {
    let raw = std::fs::read_to_string("../../test-fixtures/domain_vectors.json")
        .expect("domain_vectors.json fixture must exist");
    let v: Value = serde_json::from_str(&raw).unwrap();
    v["onshape_geometry"]["cases"].as_array().unwrap().clone()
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
    assert_eq!(
        profile.exact_edges,
        case["exact_edges"].as_u64().unwrap() as usize
    );
    assert_eq!(profile.tessellated_edges, 0);
    assert_eq!(profile.holes.len(), case["holes"].as_array().unwrap().len());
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
fn exports_projected_profile_as_r12_dxf() {
    let cases = onshape_cases();
    let case = &cases[0];
    let profile = extract_profile(&case["body_response"], "P").unwrap();
    let bytes = export_profile_r12_bytes(&profile).unwrap();
    let text = std::str::from_utf8(&bytes).unwrap();
    assert!(text.contains("AC1009"), "R12 DXF must declare AC1009");
    assert!(text.contains("ENTITIES"));
    assert!(text.contains("EOF"));
}

#[test]
fn groups_bom_by_material_and_thickness_and_normalizes_names() {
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
        },
        BomLine {
            part_id: "p2".into(),
            name: "Plate B".into(),
            part_number: "B-1".into(),
            material: "S235".into(),
            thickness_mm: 3.0,
            quantity: 6,
        },
        BomLine {
            part_id: "p3".into(),
            name: "Plate C".into(),
            part_number: "C-1".into(),
            material: "304".into(),
            thickness_mm: 2.0,
            quantity: 5,
        },
    ]);
    assert_eq!(table.groups.len(), 2);
    let s235 = table.groups.iter().find(|g| g.material == "S235").unwrap();
    assert_eq!(s235.total_quantity, 10);
}

#[test]
fn onshape_client_rejects_plaintext_http_base_url() {
    let err = OnshapeClient::new(OnshapeCredentials {
        access_key: "a".into(),
        secret_key: "b".into(),
        base_url: "http://cad.onshape.com".into(),
    })
    .unwrap_err();
    assert!(err.to_string().contains("HTTPS"));
}
