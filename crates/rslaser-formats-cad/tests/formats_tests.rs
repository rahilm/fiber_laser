//! Ground-truth tests for `.chf`, `rslaser_params.json`, parameter XMLs, `.ini`, `.aut`, and `.enc`.

use rslaser_formats_cad::backup::{OFFLINE_TAGS, OfflineContainer, TASK_TAGS, TaskFile};
use rslaser_formats_cad::chf::{dumps_chf, loads_chf};
use rslaser_formats_cad::params::{IniFile, MachineParams, ParamRegistry, XmlParamFile};
use rslaser_model::{Arc, Contour, Point, Segment};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::PathBuf;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../test-fixtures")
}

fn assets_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets")
}

fn domain_vectors() -> Value {
    let text = std::fs::read_to_string(fixtures_dir().join("domain_vectors.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[test]
fn chf_opaque_roundtrip_and_single_contour_edit_grafting() {
    let dv = domain_vectors();
    let rt_exp = &dv["chf_roundtrip"];

    let orig_bytes =
        std::fs::read(fixtures_dir().join("files/sample_opaque_roundtrip.chf")).unwrap();
    assert_eq!(
        sha256_hex(&orig_bytes),
        rt_exp["opaque_orig_sha256"].as_str().unwrap()
    );

    let reloaded = loads_chf(&orig_bytes).unwrap();
    assert_eq!(reloaded.parts.len(), 2);
    assert!(reloaded.parts[0].extra.contains_key("chf"));
    assert!(reloaded.parts[1].extra.contains_key("chf"));

    let reserialized = dumps_chf(&reloaded, reloaded.version).unwrap();
    assert_eq!(
        reserialized, orig_bytes,
        "opaque .chf must round-trip byte-identically"
    );

    // Graft single-contour edit (shift hole by +2, +1), leaving part[1] untouched.
    let mut edited = loads_chf(&orig_bytes).unwrap();
    edited.parts[0].contours[1] = Contour::new(
        vec![Segment::Arc(Arc::new(
            Point::new(33.0, 16.0),
            Point::new(33.0, 16.0),
            Point::new(27.0, 16.0),
            true,
        ))],
        true,
    );
    let edited_bytes = dumps_chf(&edited, edited.version).unwrap();
    let exp_edited = std::fs::read(fixtures_dir().join("files/sample_opaque_edited.chf")).unwrap();
    assert_ne!(edited_bytes, orig_bytes);
    assert_eq!(
        sha256_hex(&exp_edited),
        rt_exp["opaque_edited_sha256"].as_str().unwrap()
    );
    assert_eq!(edited_bytes, exp_edited);

    let edited_reloaded = loads_chf(&edited_bytes).unwrap();
    assert_eq!(
        edited_reloaded.parts[1].contours[0].bbox(0.05),
        reloaded.parts[1].contours[0].bbox(0.05)
    );
}

#[test]
fn chf_v5_and_v9_samples_match_domain_vectors() {
    let dv = domain_vectors();
    for (name, key) in [("sample_v5.chf", "v5"), ("sample_v9.chf", "v9")] {
        let bytes = std::fs::read(fixtures_dir().join("files").join(name)).unwrap();
        let doc = loads_chf(&bytes).unwrap();
        let exp = &dv["chf_roundtrip"][key];
        assert_eq!(
            doc.parts.len(),
            exp["parts_count"].as_u64().unwrap() as usize,
            "{name}"
        );
        let n_contours: usize = doc.parts.iter().map(|p| p.contours.len()).sum();
        assert_eq!(
            n_contours,
            exp["contours_count"].as_u64().unwrap() as usize,
            "{name}"
        );
        let rt = dumps_chf(&doc, doc.version).unwrap();
        assert_eq!(rt, bytes, "{name} byte-exact round-trip");
    }
}

#[test]
fn param_registry_loads_all_1129_entries() {
    let reg =
        ParamRegistry::load_default_from_path(&assets_dir().join("params/rslaser_params.json"))
            .unwrap();
    assert_eq!(reg.len(), 1129);
    let p = reg
        .get("HardPara.xml", "A0.EnableType")
        .expect("A0.EnableType");
    assert_eq!(p.category, "AxisParam");
}

#[test]
fn param_xml_preserves_unknown_attributes_and_matches_fixtures() {
    let dv = domain_vectors();
    let files_dir = fixtures_dir().join("files");
    for name in ["HardPara.xml", "ManuPara.xml", "LayerPara.xml"] {
        let raw = std::fs::read(files_dir.join(name)).unwrap();
        assert_eq!(
            sha256_hex(&raw),
            dv["param_xml"][name]["sha256"].as_str().unwrap(),
            "{name} fixture hash"
        );
        let parsed = XmlParamFile::from_bytes(&raw).unwrap();
        let out = parsed.to_bytes().unwrap();
        assert_eq!(
            out, raw,
            "{name} unmodified XML must round-trip byte-identically"
        );
    }

    // Inject unknown attribute and verify in-place edit preserves it.
    let xml = b"<Root><AxisParam><Item Key=\"A0.EnableType\" Value=\"0\" VendorTag=\"keep-me\" /></AxisParam></Root>";
    let mut pf = XmlParamFile::from_bytes(xml).unwrap();
    pf.set_raw("AxisParam", "A0.EnableType", "1");
    let saved = String::from_utf8(pf.to_bytes().unwrap()).unwrap();
    assert!(
        saved.contains("VendorTag=\"keep-me\""),
        "unknown attr dropped: {saved}"
    );
    assert!(saved.contains("Value=\"1\""), "value not updated: {saved}");

    let td = tempfile::tempdir().unwrap();
    let mp = MachineParams::load_dir(&files_dir).unwrap();
    mp.save_dir(td.path()).unwrap();
    assert!(td.path().join("HardPara.xml").exists());
    assert!(td.path().join("ManuPara.xml").exists());
    assert!(td.path().join("LayerPara.xml").exists());
}

#[test]
fn ini_roundtrip_preserves_sections_and_order() {
    let src = "[General]\nUnit=mm\nSpeed=120\n[Laser]\nFreq=5000\n";
    let mut ini = IniFile::parse(src).unwrap();
    assert_eq!(ini.get("General", "Unit"), Some("mm"));
    ini.set("Laser", "Duty", "80");
    let out = ini.to_string_lossless();
    let reparsed = IniFile::parse(&out).unwrap();
    assert_eq!(reparsed.get("Laser", "Duty"), Some("80"));
    assert_eq!(reparsed.get("General", "Speed"), Some("120"));
}

#[test]
fn aut_task_and_zip_roundtrip() {
    let dv = domain_vectors();
    let raw = std::fs::read(fixtures_dir().join("files/sample.aut")).unwrap();
    assert_eq!(sha256_hex(&raw), dv["aut_task"]["sha256"].as_str().unwrap());
    assert_eq!(TASK_TAGS.len(), 6);

    let task = TaskFile::loads(&raw).unwrap();
    assert_eq!(
        task.is_break,
        dv["aut_task"]["is_break"].as_i64().unwrap() as i32
    );
    assert_eq!(
        task.laser_type,
        dv["aut_task"]["laser_type"].as_i64().unwrap() as i32
    );
    assert_eq!(task.dumps().unwrap(), raw);

    let zipped = task.dumps_zip().unwrap();
    let unzipped = TaskFile::loads_zip(&zipped).unwrap();
    assert_eq!(unzipped, task);
}

#[test]
fn enc_offline_plain_container_roundtrip() {
    let dv = domain_vectors();
    let raw = std::fs::read(fixtures_dir().join("files/sample.enc")).unwrap();
    assert_eq!(
        sha256_hex(&raw),
        dv["enc_offline"]["sha256"].as_str().unwrap()
    );
    assert_eq!(OFFLINE_TAGS.len(), 5);

    let pkg = OfflineContainer::unpack(&raw).unwrap();
    for (part_name, exp_len) in dv["enc_offline"]["parts"].as_object().unwrap() {
        assert_eq!(
            pkg.parts[part_name].len(),
            exp_len.as_u64().unwrap() as usize,
            "enc part {part_name}"
        );
    }
    assert_eq!(pkg.pack().unwrap(), raw);
}

#[test]
fn param_registry_preserves_layer_options_and_manu_type_range() {
    let reg = ParamRegistry::embedded().unwrap();
    assert_eq!(reg.len(), 1129);
    let layer = reg.layer_params();
    assert_eq!(layer.len(), 164);
    let with_opts: Vec<_> = layer.iter().filter(|d| !d.options.is_empty()).collect();
    assert_eq!(with_opts.len(), 11);

    let gas = reg.get("LayerPara.xml", "GP.CutGasType").unwrap();
    assert!(gas.is_enum());
    assert_eq!(gas.options.len(), 3);
    assert_eq!(gas.option_label(0), Some("A260905_1"));
    assert_eq!(gas.option_label(1), Some("A260905_2"));
    assert_eq!(gas.option_label(2), Some("A260905_3"));

    let manu = reg.get("LayerPara.xml", "GP.ManuType").unwrap();
    assert!(manu.is_enum());
    assert_eq!(manu.options.len(), 4);
    assert_eq!(manu.min, Some(0.0));
    assert_eq!(manu.max, Some(7.0));
    assert_eq!(manu.effective_range(), (Some(0.0), Some(7.0)));
    assert_eq!(reg.co2_layer_params().len(), 22);
}
