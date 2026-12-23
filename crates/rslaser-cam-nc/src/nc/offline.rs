//! Offline `.enc` export/import reusing `rslaser_formats_cad::backup::OfflineContainer`.

use crate::nc::compiler::CompiledJob;
use rslaser_formats_cad::backup::{BackupError, OfflineContainer};
use rslaser_model::Document;
use rslaser_protocol::{Op, decode_step};
use std::path::Path;

fn olpf_text(job: &CompiledJob) -> String {
    let mut lines = Vec::new();
    lines.push("Manu_Begin 1 1".to_string());
    let mut count = 0usize;
    for w in &job.wire {
        if let Some(&hdr) = w.first()
            && (hdr & 0xFFFF) == (Op::Step as u32)
            && w.len() >= 3
            && let Ok((dx, dy, freq, duty, power)) = decode_step(&w[1..3])
        {
            lines.push(format!("0 0 {freq} {duty} 0 {dx} {dy} {power} 0"));
            count += 1;
        }
    }
    lines.push("Manu_End".to_string());
    lines.push(format!("Size {count}"));
    lines.join("\n")
}

pub fn export_offline(
    path: &Path,
    job: &CompiledJob,
    _doc: &Document,
    layer_xml: &[u8],
    thumbnail_jpg: &[u8],
) -> Result<(), BackupError> {
    let olpf = olpf_text(job);
    let info = format!(
        "Version=1\nSteps={}\nItems={}\nDuration={:.3}\nLaserType=0\n",
        job.wire.len(),
        job.packed.len(),
        job.estimate_total_s + job.process_time_s
    );
    let mut container = OfflineContainer::default();
    container
        .parts
        .insert("_tempProcessInfo.olpi".to_string(), info.into_bytes());
    container
        .parts
        .insert("_tempManuItem.olpf".to_string(), olpf.into_bytes());
    container
        .parts
        .insert("_tempthumbnail.jpg".to_string(), thumbnail_jpg.to_vec());
    container
        .parts
        .insert("_tempLayer.xml".to_string(), layer_xml.to_vec());
    container
        .parts
        .insert("_tempSource.chf".to_string(), Vec::new());

    let packed = container.pack()?;
    std::fs::write(path, packed).map_err(|e| BackupError::Format(e.to_string()))?;
    Ok(())
}

pub fn unpack_offline(bytes: &[u8]) -> Result<OfflineContainer, BackupError> {
    OfflineContainer::unpack(bytes)
}
