//! `.rsz` project archive tests: `mimetype` ordering, tagged JSON (`-0.0`/`$npy`),
//! draft 2020-12 schema subset, v0->v1 migration, zip-bomb rejection, atomic save & autosave.

use rslaser_formats_cad::project::{
    Autosave, PROJECT_VERSION, ProjectError, RSZ_MIMETYPE, ZipLimits, decode_tagged_json,
    encode_tagged_json, load_project, load_project_bytes, migrate_v0_to_v1, save_project,
    save_project_bytes, validate_schema,
};
use serde_json::{Value, json};
use std::io::Write;
use std::path::PathBuf;
use zip::CompressionMethod;
use zip::write::SimpleFileOptions;

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../test-fixtures")
}

fn domain_vectors() -> Value {
    let text = std::fs::read_to_string(fixtures_dir().join("domain_vectors.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

#[test]
fn rsz_current_has_stored_mimetype_first_and_roundtrips() {
    let dv = domain_vectors();
    let info = &dv["rsz_project"];
    let path = fixtures_dir().join("files/sample_current.rsz");
    let raw = std::fs::read(&path).unwrap();

    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(&raw)).unwrap();
    let first = archive.by_index(0).unwrap();
    assert_eq!(first.name().unwrap().as_ref(), "mimetype");
    assert_eq!(first.compression(), CompressionMethod::Stored);
    drop(first);
    drop(archive);

    let proj = load_project(&path).unwrap();
    assert_eq!(proj.version, PROJECT_VERSION);
    assert_eq!(
        proj.document.parts.len(),
        info["current_parts"].as_u64().unwrap() as usize
    );

    let saved = save_project_bytes(&proj).unwrap();
    let mut a2 = zip::ZipArchive::new(std::io::Cursor::new(&saved)).unwrap();
    let mut mt = Vec::new();
    std::io::Read::read_to_end(&mut a2.by_index(0).unwrap(), &mut mt).unwrap();
    assert_eq!(mt, RSZ_MIMETYPE);
}

#[test]
fn rsz_v0_migrates_to_v1() {
    let dv = domain_vectors();
    let proj = load_project(&fixtures_dir().join("files/v0_sample.rsz")).unwrap();
    assert_eq!(
        proj.document.parts.len(),
        dv["rsz_project"]["v0_loaded_parts"].as_u64().unwrap() as usize
    );
    let migrated = migrate_v0_to_v1(&json!({"format_version": 0, "parts": []})).unwrap();
    assert_eq!(migrated["format_version"].as_i64(), Some(1));
}

#[test]
fn rsz_tagged_json_preserves_negative_zero_and_npy() {
    let val = json!({"z": {"$float": "-0.0"}, "arr": {"$npy": "AA=="}});
    let enc = encode_tagged_json(&val).unwrap();
    let dec = decode_tagged_json(&enc).unwrap();
    assert_eq!(dec, val);
    let schema = json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "required": ["version"],
        "properties": { "version": { "type": "integer", "minimum": 1 } }
    });
    assert!(validate_schema(&schema, &json!({"version": 1})).is_ok());
    assert!(validate_schema(&schema, &json!({"version": 0})).is_err());
}

#[test]
fn rsz_rejects_zip_bomb_member_and_byte_limits() {
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut zw = zip::ZipWriter::new(&mut buf);
        zw.start_file(
            "mimetype",
            SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
        )
        .unwrap();
        zw.write_all(RSZ_MIMETYPE).unwrap();
        zw.start_file(
            "document.json",
            SimpleFileOptions::default().compression_method(CompressionMethod::Deflated),
        )
        .unwrap();
        zw.write_all(&vec![b' '; 64 * 1024]).unwrap();
        zw.finish().unwrap();
    }
    let tight = ZipLimits {
        max_members: 4,
        max_member_bytes: 1024,
        max_total_bytes: 2048,
        max_compression_ratio: 10,
    };
    let err = load_project_bytes(buf.get_ref(), &tight).unwrap_err();
    assert!(
        matches!(err, ProjectError::LimitExceeded(_)),
        "unexpected err: {err:?}"
    );
}

#[test]
fn rsz_atomic_save_and_autosave_rotation() {
    let td = tempfile::tempdir().unwrap();
    let proj = load_project(&fixtures_dir().join("files/sample_current.rsz")).unwrap();
    let dst = td.path().join("out.rsz");
    save_project(&dst, &proj).unwrap();
    assert_eq!(
        load_project(&dst).unwrap().document.parts.len(),
        proj.document.parts.len()
    );

    let auto = Autosave::new(td.path().join("autosave"), 2);
    let _p1 = auto.write_snapshot(&proj).unwrap();
    let _p2 = auto.write_snapshot(&proj).unwrap();
    let p3 = auto.write_snapshot(&proj).unwrap();
    assert_eq!(auto.latest().unwrap(), Some(p3));
}
