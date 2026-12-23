//! `UserModeService`: `Operator` / `Engineer` / `Service` tiers with 200,000-iteration
//! salted PBKDF2-HMAC-SHA256 PINs and command minimum-mode gating.

use pbkdf2::pbkdf2_hmac;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use thiserror::Error;
use uuid::Uuid;

/// Required PBKDF2-HMAC-SHA256 iteration count for mode-elevation PINs.
pub const PBKDF2_ITERATIONS: u32 = 200_000;

#[derive(Debug, Error)]
pub enum PinError {
    #[error("PIN required to elevate to {0:?}")]
    PinRequired(UserMode),
    #[error("incorrect PIN for {0:?}")]
    IncorrectPin(UserMode),
    #[error("invalid stored PIN hash format")]
    InvalidHashFormat,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum UserMode {
    Operator = 0,
    #[default]
    Engineer = 1,
    Service = 2,
}

impl UserMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Operator => "operator",
            Self::Engineer => "engineer",
            Self::Service => "service",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "operator" => Self::Operator,
            "service" => Self::Service,
            _ => Self::Engineer,
        }
    }

    pub const fn allows(self, required: Self) -> bool {
        (self as u8) >= (required as u8)
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

fn hex_decode(s: &str) -> Result<Vec<u8>, PinError> {
    if !s.len().is_multiple_of(2) {
        return Err(PinError::InvalidHashFormat);
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let hi = (pair[0] as char)
            .to_digit(16)
            .ok_or(PinError::InvalidHashFormat)?;
        let lo = (pair[1] as char)
            .to_digit(16)
            .ok_or(PinError::InvalidHashFormat)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Ok(out)
}

/// Hash a PIN as `pbkdf2-sha256$<iterations>$<salt_hex>$<hash_hex>`.
pub fn hash_pin(pin: &str, salt: Option<&[u8]>, iterations: u32) -> String {
    let random_salt;
    let salt_bytes: &[u8] = match salt {
        Some(s) => s,
        None => {
            random_salt = *Uuid::new_v4().as_bytes();
            &random_salt
        }
    };
    let mut dk = [0u8; 32];
    pbkdf2_hmac::<Sha256>(pin.as_bytes(), salt_bytes, iterations, &mut dk);
    format!(
        "pbkdf2-sha256${iterations}${}${}",
        hex_encode(salt_bytes),
        hex_encode(&dk)
    )
}

/// Constant-time verification of `pin` against a stored PBKDF2-HMAC-SHA256 hash string.
pub fn verify_pin(pin: &str, stored_hash: &str) -> Result<bool, PinError> {
    let mut parts = stored_hash.split('$');
    let algo = parts.next().ok_or(PinError::InvalidHashFormat)?;
    let iter_str = parts.next().ok_or(PinError::InvalidHashFormat)?;
    let salt_hex = parts.next().ok_or(PinError::InvalidHashFormat)?;
    let hash_hex = parts.next().ok_or(PinError::InvalidHashFormat)?;
    if parts.next().is_some() || algo != "pbkdf2-sha256" {
        return Err(PinError::InvalidHashFormat);
    }
    let iterations: u32 = iter_str
        .parse()
        .ok()
        .filter(|&n| n > 0)
        .ok_or(PinError::InvalidHashFormat)?;
    let salt = hex_decode(salt_hex)?;
    let expected = hex_decode(hash_hex)?;
    let mut derived = vec![0u8; expected.len()];
    pbkdf2_hmac::<Sha256>(pin.as_bytes(), &salt, iterations, &mut derived);
    Ok(bool::from(derived.ct_eq(&expected)))
}

const OPERATOR_IDS: &[&str] = &[
    "file.open",
    "file.task_import",
    "machine.home",
    "machine.home_x",
    "machine.home_y",
    "machine.home_xyz",
    "machine.home_zf_then_xy",
    "machine.home_af",
    "coord.return_origin",
    "view.zoom_in",
    "view.zoom_out",
    "view.zoom_fit",
    "view.fit_table",
    "view.pan_mode",
    "view.select_mode",
    "card.alarms",
    "card.clear_alarms",
    "card.break_resume",
    "diag.log",
    "diag.work_report",
    "diag.work_report_all",
    "app.about",
    "app.help",
    "app.exit",
    "app.import_language",
    "diag.bundle",
    "app.check_updates",
    "hw.connect_sim",
    "hw.reconnect",
    "sim.stop",
    "sim.speed",
    "job.offline",
    "app.options",
    "app.settings",
];

const OPERATOR_PREFIXES: &[&str] = &["run.", "show.", "workspace.", "shell."];

const SERVICE_IDS: &[&str] = &[
    "hw.upgrade",
    "hw.upgrade_ext",
    "hw.upgrade_ftc",
    "hw.restart",
    "hw.options",
    "hw.set_ip",
    "hw.remoter_match",
    "card.params",
    "card.stream_process",
    "param.backup",
    "param.restore",
    "param.backup_hw",
    "param.restore_hw",
    "aux.interferometer",
    "aux.ball_arm",
    "aux.burn_in",
    "aux.custom_io",
    "aux.custom_io_nl",
    "diag.device_report",
    "diag.measure",
    "machine.laser_type",
    "machine.laser_fiber",
    "machine.laser_co2",
    "shell.set_pins",
];

/// Default minimum mode for a built-in command ID.
pub fn default_min_mode(cmd_id: &str) -> UserMode {
    if SERVICE_IDS.contains(&cmd_id) || cmd_id.starts_with("mon.") {
        UserMode::Service
    } else if OPERATOR_IDS.contains(&cmd_id)
        || OPERATOR_PREFIXES.iter().any(|p| cmd_id.starts_with(p))
    {
        UserMode::Operator
    } else {
        UserMode::Engineer
    }
}

#[derive(Debug, Clone)]
pub struct UserModeService {
    mode: UserMode,
    engineer_pin_hash: String,
    service_pin_hash: String,
}

impl Default for UserModeService {
    fn default() -> Self {
        Self::new(UserMode::Engineer, String::new(), String::new())
    }
}

impl UserModeService {
    pub fn new(
        initial_mode: UserMode,
        engineer_pin_hash: String,
        service_pin_hash: String,
    ) -> Self {
        Self {
            mode: initial_mode,
            engineer_pin_hash,
            service_pin_hash,
        }
    }

    pub fn mode(&self) -> UserMode {
        self.mode
    }

    /// Startup mode clamped strictly below the lowest PIN-protected mode.
    pub fn startup_mode(
        requested: UserMode,
        has_engineer_pin: bool,
        has_service_pin: bool,
    ) -> UserMode {
        let mut mode = UserMode::Operator;
        if requested >= UserMode::Engineer && !has_engineer_pin {
            mode = UserMode::Engineer;
            if requested >= UserMode::Service && !has_service_pin {
                mode = UserMode::Service;
            }
        }
        mode
    }

    pub fn set_pin(&mut self, target: UserMode, pin: &str) {
        let hash = if pin.is_empty() {
            String::new()
        } else {
            hash_pin(pin, None, PBKDF2_ITERATIONS)
        };
        match target {
            UserMode::Engineer => self.engineer_pin_hash = hash,
            UserMode::Service => self.service_pin_hash = hash,
            UserMode::Operator => {}
        }
    }

    pub fn engineer_pin_hash(&self) -> &str {
        &self.engineer_pin_hash
    }

    pub fn service_pin_hash(&self) -> &str {
        &self.service_pin_hash
    }

    fn pin_hash_for(&self, mode: UserMode) -> Option<&str> {
        let s = match mode {
            UserMode::Operator => return None,
            UserMode::Engineer => self.engineer_pin_hash.as_str(),
            UserMode::Service => self.service_pin_hash.as_str(),
        };
        if s.is_empty() { None } else { Some(s) }
    }

    pub fn switch_to(&mut self, target: UserMode, pin: Option<&str>) -> Result<(), PinError> {
        if target <= self.mode {
            self.mode = target;
            return Ok(());
        }
        // Check highest PIN-protected mode between current + 1 and target.
        let mut required_hash: Option<&str> = None;
        for m in [UserMode::Engineer, UserMode::Service] {
            if m > self.mode
                && m <= target
                && let Some(h) = self.pin_hash_for(m)
            {
                required_hash = Some(h);
            }
        }
        if let Some(stored) = required_hash {
            let Some(supplied) = pin else {
                return Err(PinError::PinRequired(target));
            };
            if !verify_pin(supplied, stored)? {
                return Err(PinError::IncorrectPin(target));
            }
        }
        self.mode = target;
        Ok(())
    }

    pub fn allows_command(&self, cmd_id: &str, declared_min: Option<UserMode>) -> bool {
        let required = declared_min.unwrap_or_else(|| default_min_mode(cmd_id));
        self.mode.allows(required)
    }
}
