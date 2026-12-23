//! Firmware upgrade (`func 0x26` chunks + `reg 100 := 8888`) for MCC100, AF, and EC.
//! Mirrors `rebuild/rslaser/controller/upgrade.py`.

use rslaser_devices::RtuClient;
use rslaser_supervisor::CardHandle;
use std::path::{Path, PathBuf};
use thiserror::Error;

pub const MIN_FILE_SIZE: usize = 14;
pub const MC_CHUNK: usize = 1400;
pub const MC_UPDATE_TIMEOUT_MS: u32 = 2000;
pub const DEV_CHUNK: usize = 200;
pub const REBOOT_MC: u32 = 8888;
pub const DEV_ENTER_UPDATE: i64 = 8888;
pub const DEV_FINISH: i64 = 6666;

pub const EXTENSIONS: &[(&str, &str)] = &[("mc", ".mcf"), ("af", ".afb"), ("ec", ".efb")];

#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[error("{0}")]
pub struct UpgradeError(pub String);

#[derive(Debug, Clone)]
pub struct FirmwareFile {
    pub path: PathBuf,
    pub data: Vec<u8>,
    pub kind: String,
}

impl FirmwareFile {
    pub fn declared_length(&self) -> Option<u32> {
        if self.data.len() >= 4 {
            Some(u32::from_le_bytes([
                self.data[0],
                self.data[1],
                self.data[2],
                self.data[3],
            ]))
        } else {
            None
        }
    }
}

pub fn check_file(path: impl AsRef<Path>, kind: &str) -> Result<FirmwareFile, UpgradeError> {
    let path = path.as_ref();
    let expected = EXTENSIONS
        .iter()
        .find(|&&(k, _)| k == kind)
        .map(|&(_, ext)| ext)
        .ok_or_else(|| UpgradeError(format!("unknown firmware kind '{kind}'")))?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()))
        .unwrap_or_default();
    if ext != expected {
        return Err(UpgradeError(format!(
            "firmware file must have extension {expected} (got '{ext}')"
        )));
    }
    let data = std::fs::read(path).map_err(|e| UpgradeError(e.to_string()))?;
    if data.len() < MIN_FILE_SIZE {
        return Err(UpgradeError(format!(
            "firmware file too short ({} bytes < {MIN_FILE_SIZE})",
            data.len()
        )));
    }
    Ok(FirmwareFile {
        path: path.to_path_buf(),
        data,
        kind: kind.to_string(),
    })
}

pub fn upload_mc(
    card: &CardHandle,
    fw: &FirmwareFile,
    progress: Option<&dyn Fn(u32)>,
    cancel: Option<&dyn Fn() -> bool>,
    reboot: bool,
) -> Result<usize, UpgradeError> {
    if fw.data.is_empty() {
        return Ok(0);
    }
    let old_tmo = card.cfg().timeout_ms;
    let _ = card.set_timeout(MC_UPDATE_TIMEOUT_MS);
    let total = fw.data.len();
    let mut offset = 0usize;
    let res = (|| -> Result<usize, UpgradeError> {
        for chunk in fw.data.chunks(MC_CHUNK) {
            if cancel.is_some_and(|c| c()) {
                return Err(UpgradeError("upgrade cancelled".into()));
            }
            card.write_bytes_at(offset as u32, chunk)
                .map_err(|e| UpgradeError(e.to_string()))?;
            offset += chunk.len();
            if let Some(p) = progress {
                p(((offset * 100) / total) as u32);
            }
        }
        if reboot {
            card.write_reg(rslaser_protocol::frames::REG_CONTROL, REBOOT_MC)
                .map_err(|e| UpgradeError(e.to_string()))?;
        }
        Ok(offset)
    })();
    let _ = card.set_timeout(old_tmo);
    res
}

pub fn upload_device(
    rtu: &RtuClient,
    fw: &FirmwareFile,
    chunk: usize,
    progress: Option<&dyn Fn(u32)>,
    cancel: Option<&dyn Fn() -> bool>,
) -> Result<usize, UpgradeError> {
    let step = if chunk == 0 { DEV_CHUNK } else { chunk };
    rtu.write_u32(100, &[DEV_ENTER_UPDATE])
        .map_err(|e| UpgradeError(e.to_string()))?;
    let total = fw.data.len().max(1);
    let mut offset = 0usize;
    for part in fw.data.chunks(step) {
        if cancel.is_some_and(|c| c()) {
            return Err(UpgradeError("upgrade cancelled".into()));
        }
        let mut vec = Vec::with_capacity(3 + part.len());
        vec.push(rslaser_devices::codecs::FUNC_BYTES_AT as u32);
        vec.push(offset as u32);
        vec.push(part.len() as u32);
        for &b in part {
            vec.push(b as u32);
        }
        rtu.request(&vec, 0)
            .map_err(|e| UpgradeError(e.to_string()))?;
        offset += part.len();
        if let Some(p) = progress {
            p(((offset * 100) / total) as u32);
        }
    }
    rtu.write_u32(100, &[DEV_FINISH])
        .map_err(|e| UpgradeError(e.to_string()))?;
    Ok(offset)
}

pub fn restart_card(card: &CardHandle) -> Result<(), UpgradeError> {
    card.hello().map_err(|e| UpgradeError(e.to_string()))
}

pub const fn needs_upgrade(version: u32, min_version: u32) -> bool {
    version > 0 && version < min_version
}

pub fn bundled_firmware_name(min_version: u32) -> String {
    format!("MCC100_V{:.2}.mcf", min_version as f64 / 100.0)
}
