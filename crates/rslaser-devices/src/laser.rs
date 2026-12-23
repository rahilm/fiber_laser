//! Laser source command channel (`IpgLaser`, `RaycusLaser`), multi-controller
//! `EmissionGuard` registry, injection defense, and `LaserSimulator`.
//! Mirrors `rebuild/rslaser/devices/laser.py` (`docs/SAFETY.md` §3).

use crate::transport::{LoopbackTransport, NetTransport, Transport, UdpServer};
use parking_lot::Mutex;
use std::sync::Arc;
use thiserror::Error;

pub const ESC: u8 = 0x1B;
pub const CR: u8 = 0x0D;

pub const CONTROL_NONE: i32 = 0;
pub const CONTROL_MCC_SERIAL: i32 = 1;
pub const CONTROL_NET: i32 = 2;
pub const CONTROL_IO: i32 = 3;
pub const CONTROL_PC_SERIAL: i32 = 4;
pub const LASER_RAYCUS: i32 = 0;
pub const LASER_IPG: i32 = 1;

pub const IPG_EMISSION_COMMANDS: &[&str] = &["EMON", "EMOD", "ELE"];
pub const IPG_QUERY_GUARDED: &[&str] = &["EMON", "EMOD", "ELE", "ABN", "EEABC"];
pub const IPG_SEPARATORS: &[char] = &['\r', '\n', ';'];

#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[error("{0}")]
pub struct LaserError(pub String);

pub type EmissionGuardFn = Arc<dyn Fn(bool) -> Result<(), LaserError> + Send + Sync>;

pub struct IpgCommands;

impl IpgCommands {
    pub fn emission_on() -> Vec<u8> {
        b"EMON\r".to_vec()
    }
    pub fn emission_off() -> Vec<u8> {
        b"EMOFF\r".to_vec()
    }
    pub fn aim_on() -> Vec<u8> {
        b"ABN\r".to_vec()
    }
    pub fn aim_off() -> Vec<u8> {
        b"ABF\r".to_vec()
    }
    pub fn modulation_on() -> Vec<u8> {
        b"EMOD\r".to_vec()
    }
    pub fn external_emission_on() -> Vec<u8> {
        b"ELE\r".to_vec()
    }
    pub fn external_emission_off() -> Vec<u8> {
        b"DLE\r".to_vec()
    }
    pub fn external_aim_off() -> Vec<u8> {
        b"DEABC\r".to_vec()
    }
    pub fn external_aim_on() -> Vec<u8> {
        b"EEABC\r".to_vec()
    }
    pub fn set_current(value: i32) -> Vec<u8> {
        format!("SDC{value}\r").into_bytes()
    }
}

pub struct RaycusCommands;

impl RaycusCommands {
    pub fn emission_on() -> Vec<u8> {
        vec![ESC, b'O', CR]
    }
    pub fn emission_off() -> Vec<u8> {
        vec![ESC, b'S', CR]
    }
    pub fn set_power(percent: i32) -> Vec<u8> {
        if (0..=100).contains(&percent) {
            vec![ESC, b'C', b'P', percent as u8, CR]
        } else {
            Vec::new()
        }
    }
    pub fn set_pulse(freq: i32, a: i32, b: i32) -> Vec<u8> {
        if (50..=50000).contains(&freq) && (0..=100).contains(&a) && (0..=100).contains(&b) {
            vec![0u8; 18]
        } else {
            Vec::new()
        }
    }
}

pub fn raycus_status_ok(frame: &[u8]) -> bool {
    frame.len() == 14 && frame[..2] == [0xAA, 0x55] && frame[12..] == [0x55, 0xAA]
}

// ----------------------------------------------------------------------------- multi-controller emission guard
static GUARDS: std::sync::LazyLock<Mutex<Vec<(String, EmissionGuardFn)>>> =
    std::sync::LazyLock::new(|| Mutex::new(Vec::new()));
const DEFAULT_OWNER: &str = "default";

pub fn register_emission_guard(owner: impl Into<String>, guard: EmissionGuardFn) {
    let owner = owner.into();
    let mut guards = GUARDS.lock();
    if let Some((_, existing)) = guards.iter_mut().find(|(o, _)| o == &owner) {
        *existing = guard;
    } else {
        guards.push((owner, guard));
    }
}

pub fn unregister_emission_guard(owner: &str) {
    GUARDS.lock().retain(|(o, _)| o != owner);
}

pub fn set_emission_guard(guard: Option<EmissionGuardFn>) {
    match guard {
        Some(g) => register_emission_guard(DEFAULT_OWNER, g),
        None => unregister_emission_guard(DEFAULT_OWNER),
    }
}

pub fn emission_guards_count() -> usize {
    GUARDS.lock().len()
}

/// Refuse emission ON unless the bound guard (if present) permits it, OR at least one
/// global guard is registered and **ALL** registered guards permit emission.
pub fn check_emission(on: bool, bound: Option<&EmissionGuardFn>) -> Result<(), LaserError> {
    if !on {
        return Ok(());
    }
    if let Some(g) = bound {
        return g(true);
    }
    let guards: Vec<EmissionGuardFn> = GUARDS.lock().iter().map(|(_, g)| Arc::clone(g)).collect();
    if guards.is_empty() {
        return Err(LaserError(
            "laser source emission refused: no safety supervisor is armed".into(),
        ));
    }
    for g in guards {
        g(true)?;
    }
    Ok(())
}

pub fn ipg_tokens(text: &str) -> Vec<String> {
    text.split(|c| IPG_SEPARATORS.contains(&c))
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty())
        .collect()
}

pub fn ipg_emits(text: &str, commands: &[&str]) -> bool {
    ipg_tokens(text).into_iter().any(|tok| {
        tok.split_whitespace()
            .next()
            .is_some_and(|head| commands.iter().any(|&cmd| head.starts_with(cmd)))
    })
}

/// Shared laser client trait.
pub trait LaserClient: Send + Sync {
    fn bind_guard(&self, guard: Option<EmissionGuardFn>);
    fn emission(&self, on: bool) -> Result<Vec<u8>, LaserError>;
    fn send(&self, data: &[u8], require_reply: bool) -> Result<Vec<u8>, LaserError>;
    fn close(&self);
}

pub struct IpgLaser {
    transport: Arc<dyn Transport>,
    guard: Mutex<Option<EmissionGuardFn>>,
    last_reply: Mutex<Vec<u8>>,
}

impl IpgLaser {
    pub fn new(transport: Arc<dyn Transport>) -> Self {
        Self {
            transport,
            guard: Mutex::new(None),
            last_reply: Mutex::new(Vec::new()),
        }
    }

    pub fn connect(host: &str, port: u16, access: &str, timeout_ms: u32, max_send: u32) -> Self {
        Self::new(Arc::new(NetTransport::new(
            host, port, access, timeout_ms, max_send, 1, 10,
        )))
    }

    pub fn last_reply(&self) -> Vec<u8> {
        self.last_reply.lock().clone()
    }

    pub fn aiming_beam(&self, on: bool) -> Result<Vec<u8>, LaserError> {
        self.send(
            &if on {
                IpgCommands::aim_on()
            } else {
                IpgCommands::aim_off()
            },
            true,
        )
    }

    pub fn set_current(&self, percent: f64) -> Result<Vec<u8>, LaserError> {
        self.send(
            &IpgCommands::set_current(percent.round_ties_even() as i32),
            true,
        )
    }

    pub fn modulation(&self) -> Result<Vec<u8>, LaserError> {
        self.send(&IpgCommands::modulation_on(), true)
    }

    pub fn external_emission(&self, on: bool) -> Result<Vec<u8>, LaserError> {
        check_emission(on, self.guard.lock().as_ref())?;
        self.send(
            &if on {
                IpgCommands::external_emission_on()
            } else {
                IpgCommands::external_emission_off()
            },
            true,
        )
    }

    pub fn external_aiming(&self, on: bool) -> Result<Vec<u8>, LaserError> {
        self.send(
            &if on {
                IpgCommands::external_aim_on()
            } else {
                IpgCommands::external_aim_off()
            },
            true,
        )
    }

    /// Sends one ASCII command terminated with `\r`.
    /// Rejects CR, LF, `;`, control characters (`< 0x20` or `0x7F`), non-ASCII, and empty strings.
    /// Guards `EMON`, `EMOD`, `ELE`, `ABN`, and `EEABC`.
    pub fn query(&self, text: &str) -> Result<String, LaserError> {
        if text
            .chars()
            .any(|ch| (ch as u32) < 0x20 || ch as u32 == 0x7F || ch == ';')
        {
            return Err(LaserError(
                "laser query refused: one command only (no CR, LF, ';' or control characters)"
                    .into(),
            ));
        }
        if !text.is_ascii() {
            return Err(LaserError(
                "laser query refused: ASCII commands only".into(),
            ));
        }
        let raw = text.trim();
        if raw.is_empty() {
            return Err(LaserError("laser query refused: empty command".into()));
        }
        if ipg_emits(raw, IPG_QUERY_GUARDED) {
            check_emission(true, self.guard.lock().as_ref())?;
        }
        let mut wire = raw.as_bytes().to_vec();
        wire.push(CR);
        let rx = self.send(&wire, true)?;
        Ok(String::from_utf8_lossy(&rx).trim().to_string())
    }
}

impl LaserClient for IpgLaser {
    fn bind_guard(&self, guard: Option<EmissionGuardFn>) {
        *self.guard.lock() = guard;
    }

    fn emission(&self, on: bool) -> Result<Vec<u8>, LaserError> {
        check_emission(on, self.guard.lock().as_ref())?;
        let data = if on {
            IpgCommands::emission_on()
        } else {
            IpgCommands::emission_off()
        };
        self.send(&data, true)
    }

    fn send(&self, data: &[u8], require_reply: bool) -> Result<Vec<u8>, LaserError> {
        if data.is_empty() {
            return Ok(Vec::new());
        }
        let text = String::from_utf8_lossy(data);
        if ipg_emits(&text, IPG_EMISSION_COMMANDS) {
            check_emission(true, self.guard.lock().as_ref())?;
        }
        if !require_reply {
            self.transport
                .send_only(data)
                .map_err(|e| LaserError(e.to_string()))?;
            return Ok(Vec::new());
        }
        let nonempty = |r: &[u8]| !r.is_empty();
        let rx = self
            .transport
            .exchange(data, None, Some(&nonempty), 0)
            .ok_or_else(|| LaserError(format!("laser: no reply to {data:?}")))?;
        *self.last_reply.lock() = rx.clone();
        Ok(rx)
    }

    fn close(&self) {
        self.transport.close();
    }
}

pub struct RaycusLaser {
    transport: Arc<dyn Transport>,
    guard: Mutex<Option<EmissionGuardFn>>,
    last_reply: Mutex<Vec<u8>>,
}

impl RaycusLaser {
    pub fn new(transport: Arc<dyn Transport>) -> Self {
        Self {
            transport,
            guard: Mutex::new(None),
            last_reply: Mutex::new(Vec::new()),
        }
    }

    pub fn connect(host: &str, port: u16, access: &str, timeout_ms: u32, max_send: u32) -> Self {
        Self::new(Arc::new(NetTransport::new(
            host, port, access, timeout_ms, max_send, 1, 10,
        )))
    }

    pub fn last_reply(&self) -> Vec<u8> {
        self.last_reply.lock().clone()
    }

    pub fn set_power(&self, percent: f64) -> Result<Vec<u8>, LaserError> {
        self.send(
            &RaycusCommands::set_power(percent.round_ties_even() as i32),
            true,
        )
    }
}

impl LaserClient for RaycusLaser {
    fn bind_guard(&self, guard: Option<EmissionGuardFn>) {
        *self.guard.lock() = guard;
    }

    fn emission(&self, on: bool) -> Result<Vec<u8>, LaserError> {
        check_emission(on, self.guard.lock().as_ref())?;
        let data = if on {
            RaycusCommands::emission_on()
        } else {
            RaycusCommands::emission_off()
        };
        self.send(&data, true)
    }

    fn send(&self, data: &[u8], require_reply: bool) -> Result<Vec<u8>, LaserError> {
        if data.is_empty() {
            return Ok(Vec::new());
        }
        let emon = RaycusCommands::emission_on();
        if data.windows(emon.len()).any(|w| w == emon.as_slice()) {
            check_emission(true, self.guard.lock().as_ref())?;
        }
        if !require_reply {
            self.transport
                .send_only(data)
                .map_err(|e| LaserError(e.to_string()))?;
            return Ok(Vec::new());
        }
        let nonempty = |r: &[u8]| !r.is_empty();
        let rx = self
            .transport
            .exchange(data, None, Some(&nonempty), 0)
            .ok_or_else(|| LaserError(format!("laser: no reply to {data:?}")))?;
        *self.last_reply.lock() = rx.clone();
        Ok(rx)
    }

    fn close(&self) {
        self.transport.close();
    }
}

struct LaserSimInner {
    kind: String,
    emission: bool,
    aiming: bool,
    current: f64,
    power: u8,
    log: Vec<Vec<u8>>,
    drop: u32,
}

#[derive(Clone)]
pub struct LaserSimulator {
    inner: Arc<Mutex<LaserSimInner>>,
}

impl LaserSimulator {
    pub fn new(kind: impl Into<String>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(LaserSimInner {
                kind: kind.into(),
                emission: false,
                aiming: false,
                current: 0.0,
                power: 0,
                log: Vec::new(),
                drop: 0,
            })),
        }
    }

    pub fn set_drop(&self, n: u32) {
        self.inner.lock().drop = n;
    }

    pub fn emission(&self) -> bool {
        self.inner.lock().emission
    }

    pub fn aiming(&self) -> bool {
        self.inner.lock().aiming
    }

    pub fn current(&self) -> f64 {
        self.inner.lock().current
    }

    pub fn power(&self) -> u8 {
        self.inner.lock().power
    }

    pub fn log(&self) -> Vec<Vec<u8>> {
        self.inner.lock().log.clone()
    }

    pub fn handle(&self, data: &[u8]) -> Option<Vec<u8>> {
        let mut inner = self.inner.lock();
        inner.log.push(data.to_vec());
        if inner.drop > 0 {
            inner.drop -= 1;
            return None;
        }
        if inner.kind == "raycus" {
            if data == RaycusCommands::emission_on().as_slice() {
                inner.emission = true;
            } else if data == RaycusCommands::emission_off().as_slice() {
                inner.emission = false;
            } else if data.len() == 5 && &data[..3] == b"\x1bCP" && data[4] == CR {
                inner.power = data[3];
            } else {
                return None;
            }
            return Some(data.to_vec());
        }
        let text = String::from_utf8_lossy(data).trim().to_string();
        match text.as_str() {
            "EMON" => inner.emission = true,
            "EMOFF" => inner.emission = false,
            "ABN" => inner.aiming = true,
            "ABF" => inner.aiming = false,
            "STA" => {
                let bits =
                    (if inner.emission { 4 } else { 0 }) | (if inner.aiming { 256 } else { 0 });
                return Some(format!("STA: {bits}\r").into_bytes());
            }
            t if t.starts_with("SDC") => {
                let Ok(v) = t[3..].parse::<f64>() else {
                    return Some(b"ERR\r".to_vec());
                };
                inner.current = v;
                return Some(format!("SDC: {v}\r").into_bytes());
            }
            "EMOD" | "ELE" | "DLE" | "DEABC" | "EEABC" => {}
            _ => return Some(b"BCMD\r".to_vec()),
        }
        Some(format!("{text}\r").into_bytes())
    }

    pub fn loopback(&self) -> Arc<LoopbackTransport> {
        let this = self.clone();
        Arc::new(LoopbackTransport::new(Arc::new(move |b| this.handle(b)), 3))
    }

    pub fn serve(&self, host: &str, port: u16, transport: &str) -> std::io::Result<UdpServer> {
        let this = self.clone();
        UdpServer::start(Arc::new(move |b| this.handle(b)), host, port, transport)
    }
}
