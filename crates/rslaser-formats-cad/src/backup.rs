//! `.aut` task container (tag-concatenated & ZIP) and `.enc` plain `NEXCUT_*_END` container.

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::io::{Cursor, Read, Write};
use thiserror::Error;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

pub const TASK_TAGS: &[&[u8]] = &[
    b"TASK_GRAPH",
    b"TASK_LAYER",
    b"TASK_MANU",
    b"TASK_PARAM_ONE",
    b"TASK_PARAM_TWO",
    b"TASK_IS_BREAK",
];

pub const OFFLINE_TAGS: &[(&str, &[u8])] = &[
    ("_tempProcessInfo.olpi", b"NEXCUT_OLPI_END"),
    ("_tempManuItem.olpf", b"NEXCUT_OLPF_END"),
    ("_tempthumbnail.jpg", b"NEXCUT_JPG_END"),
    ("_tempLayer.xml", b"NEXCUT_LAYER_XML_END"),
    ("_tempSource.chf", b"NEXCUT_CHF_END"),
];

const TASK_IMPORT_NAMES: &[&str] = &[
    "tempGraph.chf",
    "tempLayer.xml",
    "ManuContour.dat",
    "AutosaveParam1.ini",
    "AutosaveParam2.ini",
    "tempIsBreak.ini",
];

#[derive(Debug, Error)]
pub enum BackupError {
    #[error("invalid container format: {0}")]
    Format(String),
    #[error("missing tag {0}")]
    MissingTag(String),
    #[error("zip error: {0}")]
    Zip(String),
}

/// `.aut` task backup container (`rslaser.formats.backup.TaskFile`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TaskFile {
    pub chf: Vec<u8>,
    pub layer_xml: Vec<u8>,
    pub manu: Vec<i32>,
    pub only_selected: i32,
    pub autosave1: Vec<u8>,
    pub autosave2: Vec<u8>,
    pub is_break: i32,
    pub laser_type: i32,
}

fn find_subslice(haystack: &[u8], needle: &[u8], start: usize) -> Option<usize> {
    if needle.is_empty() || start >= haystack.len() || needle.len() > haystack.len() - start {
        return None;
    }
    haystack[start..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|rel| start + rel)
}

fn read_scfile_ints(data: &[u8]) -> Result<Vec<i32>, BackupError> {
    let text = String::from_utf8_lossy(data);
    let mut lines = text.split('\n').map(|l| l.trim());
    let Some(hdr) = lines.next() else {
        return Ok(Vec::new());
    };
    if hdr != "scFlie" {
        return Err(BackupError::Format(format!(
            "expected scFlie header, found {hdr:?}"
        )));
    }
    let mut out = Vec::new();
    for line in lines {
        if line == "eof" {
            break;
        }
        if line.is_empty() {
            continue;
        }
        let v = line
            .parse::<i32>()
            .map_err(|e| BackupError::Format(format!("invalid int {line:?}: {e}")))?;
        out.push(v);
    }
    Ok(out)
}

fn write_scfile_ints(values: &[i32]) -> Vec<u8> {
    let mut out = String::from("scFlie\r\n");
    for v in values {
        out.push_str(&v.to_string());
        out.push_str("\r\n");
    }
    out.push_str("eof\r\n");
    out.into_bytes()
}

impl TaskFile {
    pub fn loads(bytes: &[u8]) -> Result<Self, BackupError> {
        let mut parts: IndexMap<&str, &[u8]> = IndexMap::new();
        let mut pos = 0usize;
        for (&tag, &name) in TASK_TAGS.iter().zip(TASK_IMPORT_NAMES.iter()) {
            if let Some(idx) = find_subslice(bytes, tag, pos) {
                parts.insert(name, &bytes[pos..idx]);
                pos = idx + tag.len();
            }
        }
        let mut task = Self {
            chf: parts.get("tempGraph.chf").copied().unwrap_or(&[]).to_vec(),
            layer_xml: parts.get("tempLayer.xml").copied().unwrap_or(&[]).to_vec(),
            autosave1: parts
                .get("AutosaveParam1.ini")
                .copied()
                .unwrap_or(&[])
                .to_vec(),
            autosave2: parts
                .get("AutosaveParam2.ini")
                .copied()
                .unwrap_or(&[])
                .to_vec(),
            ..Self::default()
        };
        if let Some(raw_manu) = parts.get("ManuContour.dat")
            && !raw_manu.is_empty()
        {
            let v = read_scfile_ints(raw_manu)?;
            if let Some(&n) = v.first() {
                let n = n.max(0) as usize;
                let end = (1 + n).min(v.len());
                let body = &v[1..end];
                if let Some((&last, rest)) = body.split_last() {
                    task.manu = rest.to_vec();
                    task.only_selected = last;
                }
            }
        }
        if let Some(raw_brk) = parts.get("tempIsBreak.ini")
            && !raw_brk.is_empty()
        {
            let v = read_scfile_ints(raw_brk)?;
            task.is_break = v.first().copied().unwrap_or(0);
            task.laser_type = v.get(1).copied().unwrap_or(0);
        }
        Ok(task)
    }

    pub fn dumps(&self) -> Result<Vec<u8>, BackupError> {
        let mut manu_vals = Vec::with_capacity(self.manu.len() + 2);
        manu_vals.push((self.manu.len() + 1) as i32);
        manu_vals.extend_from_slice(&self.manu);
        manu_vals.push(self.only_selected);
        let manu_bytes = write_scfile_ints(&manu_vals);
        let brk_bytes = write_scfile_ints(&[self.is_break, self.laser_type]);

        let mut out = Vec::with_capacity(
            self.chf.len()
                + self.layer_xml.len()
                + manu_bytes.len()
                + self.autosave1.len()
                + self.autosave2.len()
                + brk_bytes.len()
                + 128,
        );
        out.extend_from_slice(&self.chf);
        out.extend_from_slice(TASK_TAGS[0]);
        out.extend_from_slice(&self.layer_xml);
        out.extend_from_slice(TASK_TAGS[1]);
        out.extend_from_slice(&manu_bytes);
        out.extend_from_slice(TASK_TAGS[2]);
        if !self.autosave1.is_empty() {
            out.extend_from_slice(&self.autosave1);
            out.extend_from_slice(TASK_TAGS[3]);
        }
        if !self.autosave2.is_empty() {
            out.extend_from_slice(&self.autosave2);
            out.extend_from_slice(TASK_TAGS[4]);
        }
        out.extend_from_slice(&brk_bytes);
        out.extend_from_slice(TASK_TAGS[5]);
        Ok(out)
    }

    /// Pack as a `.aut` ZIP archive.
    pub fn dumps_zip(&self) -> Result<Vec<u8>, BackupError> {
        let mut manu_vals = Vec::with_capacity(self.manu.len() + 2);
        manu_vals.push((self.manu.len() + 1) as i32);
        manu_vals.extend_from_slice(&self.manu);
        manu_vals.push(self.only_selected);
        let manu_bytes = write_scfile_ints(&manu_vals);
        let brk_bytes = write_scfile_ints(&[self.is_break, self.laser_type]);

        let mut buf = Cursor::new(Vec::new());
        {
            let mut zw = ZipWriter::new(&mut buf);
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            for (name, data) in [
                ("tempGraph.chf", self.chf.as_slice()),
                ("tempLayer.xml", self.layer_xml.as_slice()),
                ("ManuContour.dat", manu_bytes.as_slice()),
                ("AutosaveParam1.ini", self.autosave1.as_slice()),
                ("AutosaveParam2.ini", self.autosave2.as_slice()),
                ("tempIsBreak.ini", brk_bytes.as_slice()),
            ] {
                zw.start_file(name, opts)
                    .map_err(|e| BackupError::Zip(e.to_string()))?;
                zw.write_all(data)
                    .map_err(|e| BackupError::Zip(e.to_string()))?;
            }
            zw.finish().map_err(|e| BackupError::Zip(e.to_string()))?;
        }
        Ok(buf.into_inner())
    }

    /// Load a `.aut` ZIP archive.
    pub fn loads_zip(bytes: &[u8]) -> Result<Self, BackupError> {
        let mut za =
            ZipArchive::new(Cursor::new(bytes)).map_err(|e| BackupError::Zip(e.to_string()))?;
        let mut read_entry = |name: &str| -> Result<Option<Vec<u8>>, BackupError> {
            match za.by_name(name) {
                Ok(mut f) => {
                    let mut out = Vec::new();
                    f.read_to_end(&mut out)
                        .map_err(|e| BackupError::Zip(e.to_string()))?;
                    Ok(Some(out))
                }
                Err(zip::result::ZipError::FileNotFound) => Ok(None),
                Err(e) => Err(BackupError::Zip(e.to_string())),
            }
        };
        let chf = read_entry("tempGraph.chf")?.unwrap_or_default();
        let layer_xml = read_entry("tempLayer.xml")?.unwrap_or_default();
        let manu_raw = match read_entry("ManuContour.dat")? {
            Some(v) => Some(v),
            None => read_entry("tempManu.ini")?,
        };
        let autosave1 = read_entry("AutosaveParam1.ini")?.unwrap_or_default();
        let autosave2 = read_entry("AutosaveParam2.ini")?.unwrap_or_default();
        let brk_raw = read_entry("tempIsBreak.ini")?;

        let mut task = Self {
            chf,
            layer_xml,
            autosave1,
            autosave2,
            ..Self::default()
        };
        if let Some(raw_manu) = manu_raw
            && !raw_manu.is_empty()
        {
            let v = read_scfile_ints(&raw_manu)?;
            if let Some(&n) = v.first() {
                let n = n.max(0) as usize;
                let end = (1 + n).min(v.len());
                let body = &v[1..end];
                if let Some((&last, rest)) = body.split_last() {
                    task.manu = rest.to_vec();
                    task.only_selected = last;
                }
            }
        }
        if let Some(raw_brk) = brk_raw
            && !raw_brk.is_empty()
        {
            let v = read_scfile_ints(&raw_brk)?;
            task.is_break = v.first().copied().unwrap_or(0);
            task.laser_type = v.get(1).copied().unwrap_or(0);
        }
        Ok(task)
    }
}

/// Plain tag-concatenated offline `.enc` container (`NEXCUT_*_END`, no XOR/zlib in rebuild).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OfflineContainer {
    pub parts: IndexMap<String, Vec<u8>>,
}

impl OfflineContainer {
    pub fn unpack(bytes: &[u8]) -> Result<Self, BackupError> {
        let mut parts = IndexMap::new();
        let mut pos = 0usize;
        for &(name, tag) in OFFLINE_TAGS {
            if let Some(idx) = find_subslice(bytes, tag, pos) {
                parts.insert(name.to_string(), bytes[pos..idx].to_vec());
                pos = idx + tag.len();
            }
        }
        if parts.is_empty() && !bytes.is_empty() {
            return Err(BackupError::Format(
                "no NEXCUT_*_END tags found in offline container".to_string(),
            ));
        }
        Ok(Self { parts })
    }

    pub fn pack(&self) -> Result<Vec<u8>, BackupError> {
        let mut out = Vec::new();
        for &(name, tag) in OFFLINE_TAGS {
            if let Some(data) = self.parts.get(name) {
                out.extend_from_slice(data);
                out.extend_from_slice(tag);
            }
        }
        Ok(out)
    }
}
