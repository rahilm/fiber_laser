//! Generalized physical endpoint URI parsing, canonical lock keys, and cross-OS file locks.

use crate::transport::HalError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Serial line parity configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SerialParity {
    #[default]
    None,
    Odd,
    Even,
}

impl SerialParity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Odd => "odd",
            Self::Even => "even",
        }
    }
}

impl fmt::Display for SerialParity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Serial flow control mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SerialFlow {
    #[default]
    None,
    Software,
    Hardware,
}

impl SerialFlow {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Software => "software",
            Self::Hardware => "hardware",
        }
    }
}

impl fmt::Display for SerialFlow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Transport-agnostic physical or virtual endpoint address.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "scheme", rename_all = "snake_case")]
pub enum EndpointUri {
    Udp {
        host: String,
        port: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        local_port: Option<u16>,
    },
    Tcp {
        host: String,
        port: u16,
    },
    Serial {
        path: String,
        baud: u32,
        data_bits: u8,
        parity: SerialParity,
        stop_bits: u8,
        flow_control: SerialFlow,
        #[serde(default)]
        rs485_rts_toggle: bool,
    },
    UsbBulk {
        vid: u16,
        pid: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        serial: Option<String>,
        interface: u8,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ep_out: Option<u8>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ep_in: Option<u8>,
    },
    UsbHid {
        vid: u16,
        pid: u16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        serial: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        interface: Option<i32>,
    },
    EtherCat {
        interface: String,
        slave_pos: u16,
    },
    Ipc {
        path: String,
    },
    Sim {
        instance_id: String,
    },
}

impl fmt::Display for EndpointUri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.display_uri())
    }
}

impl EndpointUri {
    /// Short lowercase scheme identifier (`"udp"`, `"tcp"`, `"serial"`, ...).
    pub const fn scheme(&self) -> &'static str {
        match self {
            Self::Udp { .. } => "udp",
            Self::Tcp { .. } => "tcp",
            Self::Serial { .. } => "serial",
            Self::UsbBulk { .. } => "usb_bulk",
            Self::UsbHid { .. } => "usb_hid",
            Self::EtherCat { .. } => "ethercat",
            Self::Ipc { .. } => "ipc",
            Self::Sim { .. } => "sim",
        }
    }

    /// Construct a standard 8N1 serial endpoint with no flow control.
    pub fn serial_8n1(path: impl Into<String>, baud: u32) -> Self {
        Self::Serial {
            path: path.into(),
            baud,
            data_bits: 8,
            parity: SerialParity::None,
            stop_bits: 1,
            flow_control: SerialFlow::None,
            rs485_rts_toggle: false,
        }
    }

    /// Parse a URI string into a strongly-typed [`EndpointUri`].
    pub fn parse_uri(raw: &str) -> Result<Self, HalError> {
        let trimmed = raw.trim();
        let (scheme_raw, rest) = trimmed
            .split_once("://")
            .ok_or_else(|| HalError::InvalidUri(format!("missing scheme separator in '{raw}'")))?;
        let scheme = scheme_raw.to_ascii_lowercase();
        let (path_part, query_part) = match rest.split_once('?') {
            Some((p, q)) => (p, q),
            None => (rest, ""),
        };
        let params = parse_query(query_part)?;

        match scheme.as_str() {
            "udp" => {
                let (host, port) = parse_host_port(path_part, raw)?;
                let local_port = match params.get("local_port") {
                    Some(v) => Some(
                        v.parse::<u16>()
                            .map_err(|_| HalError::InvalidUri(format!("bad local_port '{v}'")))?,
                    ),
                    None => None,
                };
                Ok(Self::Udp {
                    host,
                    port,
                    local_port,
                })
            }
            "tcp" => {
                let (host, port) = parse_host_port(path_part, raw)?;
                Ok(Self::Tcp { host, port })
            }
            "serial" => {
                if path_part.is_empty() {
                    return Err(HalError::InvalidUri(format!(
                        "empty serial path in '{raw}'"
                    )));
                }
                let baud = match params.get("baud") {
                    Some(v) => v
                        .parse::<u32>()
                        .map_err(|_| HalError::InvalidUri(format!("bad baud '{v}'")))?,
                    None => 115_200,
                };
                if baud == 0 {
                    return Err(HalError::InvalidUri("serial baud must be > 0".into()));
                }
                let data_bits = match params.get("data_bits") {
                    Some(v) => v
                        .parse::<u8>()
                        .map_err(|_| HalError::InvalidUri(format!("bad data_bits '{v}'")))?,
                    None => 8,
                };
                if !(5..=8).contains(&data_bits) {
                    return Err(HalError::InvalidUri(format!(
                        "serial data_bits must be 5..=8, got {data_bits}"
                    )));
                }
                let parity = match params.get("parity").map(|s| s.to_ascii_lowercase()) {
                    None => SerialParity::None,
                    Some(ref s) if s == "none" || s == "n" => SerialParity::None,
                    Some(ref s) if s == "odd" || s == "o" => SerialParity::Odd,
                    Some(ref s) if s == "even" || s == "e" => SerialParity::Even,
                    Some(s) => {
                        return Err(HalError::InvalidUri(format!("bad serial parity '{s}'")));
                    }
                };
                let stop_bits = match params.get("stop_bits") {
                    Some(v) => v
                        .parse::<u8>()
                        .map_err(|_| HalError::InvalidUri(format!("bad stop_bits '{v}'")))?,
                    None => 1,
                };
                if stop_bits != 1 && stop_bits != 2 {
                    return Err(HalError::InvalidUri(format!(
                        "serial stop_bits must be 1 or 2, got {stop_bits}"
                    )));
                }
                let flow_val = params
                    .get("flow_control")
                    .or_else(|| params.get("flow"))
                    .map(|s| s.to_ascii_lowercase());
                let flow_control = match flow_val {
                    None => SerialFlow::None,
                    Some(ref s) if s == "none" || s == "n" => SerialFlow::None,
                    Some(ref s) if s == "software" || s == "sw" || s == "xonxoff" => {
                        SerialFlow::Software
                    }
                    Some(ref s) if s == "hardware" || s == "hw" || s == "rtscts" => {
                        SerialFlow::Hardware
                    }
                    Some(s) => {
                        return Err(HalError::InvalidUri(format!("bad flow_control '{s}'")));
                    }
                };
                let rs485_val = params
                    .get("rs485_rts_toggle")
                    .or_else(|| params.get("rs485"));
                let rs485_rts_toggle = match rs485_val {
                    None => false,
                    Some(v) => parse_bool(v, "rs485_rts_toggle")?,
                };
                Ok(Self::Serial {
                    path: path_part.to_string(),
                    baud,
                    data_bits,
                    parity,
                    stop_bits,
                    flow_control,
                    rs485_rts_toggle,
                })
            }
            "usb_bulk" | "usb-bulk" | "usb" => {
                let (vid, pid) = parse_vid_pid(path_part, raw)?;
                let serial = params.get("serial").cloned().filter(|s| !s.is_empty());
                let interface = match params.get("interface") {
                    Some(v) => parse_u8_any(v, "interface")?,
                    None => 0,
                };
                let ep_out = match params.get("ep_out") {
                    Some(v) => Some(parse_u8_any(v, "ep_out")?),
                    None => None,
                };
                let ep_in = match params.get("ep_in") {
                    Some(v) => Some(parse_u8_any(v, "ep_in")?),
                    None => None,
                };
                Ok(Self::UsbBulk {
                    vid,
                    pid,
                    serial,
                    interface,
                    ep_out,
                    ep_in,
                })
            }
            "usb_hid" | "usb-hid" | "hid" => {
                let (vid, pid) = parse_vid_pid(path_part, raw)?;
                let serial = params.get("serial").cloned().filter(|s| !s.is_empty());
                let interface = match params.get("interface") {
                    Some(v) => Some(
                        v.parse::<i32>()
                            .map_err(|_| HalError::InvalidUri(format!("bad interface '{v}'")))?,
                    ),
                    None => None,
                };
                Ok(Self::UsbHid {
                    vid,
                    pid,
                    serial,
                    interface,
                })
            }
            "ethercat" => {
                let (iface, slave_s) = path_part
                    .rsplit_once('/')
                    .or_else(|| path_part.rsplit_once(':'))
                    .ok_or_else(|| {
                        HalError::InvalidUri(format!(
                            "ethercat URI must be ethercat://<iface>/<slave_pos>, got '{raw}'"
                        ))
                    })?;
                if iface.is_empty() {
                    return Err(HalError::InvalidUri(format!(
                        "empty ethercat interface in '{raw}'"
                    )));
                }
                let slave_pos = slave_s
                    .parse::<u16>()
                    .map_err(|_| HalError::InvalidUri(format!("bad slave_pos '{slave_s}'")))?;
                Ok(Self::EtherCat {
                    interface: iface.to_string(),
                    slave_pos,
                })
            }
            "ipc" => {
                if path_part.is_empty() {
                    return Err(HalError::InvalidUri(format!("empty ipc path in '{raw}'")));
                }
                Ok(Self::Ipc {
                    path: path_part.to_string(),
                })
            }
            "sim" => {
                if path_part.is_empty() {
                    return Err(HalError::InvalidUri(format!(
                        "empty sim instance_id in '{raw}'"
                    )));
                }
                Ok(Self::Sim {
                    instance_id: path_part.to_string(),
                })
            }
            other => Err(HalError::InvalidUri(format!(
                "unsupported endpoint scheme '{other}' in '{raw}'"
            ))),
        }
    }

    /// Format this endpoint as a canonical, re-parseable URI string.
    pub fn display_uri(&self) -> String {
        match self {
            Self::Udp {
                host,
                port,
                local_port,
            } => {
                let host_fmt = format_host(host);
                match local_port {
                    Some(lp) => format!("udp://{host_fmt}:{port}?local_port={lp}"),
                    None => format!("udp://{host_fmt}:{port}"),
                }
            }
            Self::Tcp { host, port } => {
                format!("tcp://{}:{port}", format_host(host))
            }
            Self::Serial {
                path,
                baud,
                data_bits,
                parity,
                stop_bits,
                flow_control,
                rs485_rts_toggle,
            } => {
                let mut uri = format!(
                    "serial://{path}?baud={baud}&data_bits={data_bits}&parity={parity}&stop_bits={stop_bits}&flow_control={flow_control}"
                );
                if *rs485_rts_toggle {
                    uri.push_str("&rs485_rts_toggle=true");
                }
                uri
            }
            Self::UsbBulk {
                vid,
                pid,
                serial,
                interface,
                ep_out,
                ep_in,
            } => {
                let mut q = vec![format!("interface={interface}")];
                if let Some(s) = serial {
                    q.push(format!("serial={s}"));
                }
                if let Some(ep) = ep_out {
                    q.push(format!("ep_out=0x{ep:02x}"));
                }
                if let Some(ep) = ep_in {
                    q.push(format!("ep_in=0x{ep:02x}"));
                }
                format!("usb_bulk://{vid:04x}:{pid:04x}?{}", q.join("&"))
            }
            Self::UsbHid {
                vid,
                pid,
                serial,
                interface,
            } => {
                let mut q = Vec::new();
                if let Some(s) = serial {
                    q.push(format!("serial={s}"));
                }
                if let Some(iface) = interface {
                    q.push(format!("interface={iface}"));
                }
                if q.is_empty() {
                    format!("usb_hid://{vid:04x}:{pid:04x}")
                } else {
                    format!("usb_hid://{vid:04x}:{pid:04x}?{}", q.join("&"))
                }
            }
            Self::EtherCat {
                interface,
                slave_pos,
            } => format!("ethercat://{interface}/{slave_pos}"),
            Self::Ipc { path } => format!("ipc://{path}"),
            Self::Sim { instance_id } => format!("sim://{instance_id}"),
        }
    }

    /// Normalize the endpoint into a collision-safe physical lock key.
    ///
    /// - Maps `localhost` -> `127.0.0.1` and lowercases hostnames.
    /// - Strips ephemeral `local_port` on UDP and line settings (`baud`, parity, etc.) on serial.
    /// - Normalizes Windows `COM*` (and `\\.\COM*`) ports to uppercase `COM<digits>`.
    /// - Canonicalizes existing filesystem paths (e.g., Linux `/dev/serial/by-id/*` symlinks).
    pub fn canonical_lock_key(&self) -> String {
        match self {
            Self::Udp { host, port, .. } => {
                let h = normalize_host(host);
                format!("udp://{}:{port}", format_host(&h))
            }
            Self::Tcp { host, port } => {
                let h = normalize_host(host);
                format!("tcp://{}:{port}", format_host(&h))
            }
            Self::Serial { path, .. } => {
                let norm = normalize_serial_path(path);
                format!("serial://{norm}")
            }
            Self::UsbBulk {
                vid,
                pid,
                serial,
                interface,
                ..
            } => {
                let ser = serial
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| format!(":{}", s.to_ascii_lowercase()))
                    .unwrap_or_default();
                format!("usb_bulk://{vid:04x}:{pid:04x}:{interface}{ser}")
            }
            Self::UsbHid {
                vid,
                pid,
                serial,
                interface,
            } => {
                let iface = interface
                    .map(|i| i.to_string())
                    .unwrap_or_else(|| "any".to_string());
                let ser = serial
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| format!(":{}", s.to_ascii_lowercase()))
                    .unwrap_or_default();
                format!("usb_hid://{vid:04x}:{pid:04x}:{iface}{ser}")
            }
            Self::EtherCat {
                interface,
                slave_pos,
            } => format!(
                "ethercat://{}:{slave_pos}",
                interface.trim().to_ascii_lowercase()
            ),
            Self::Ipc { path } => {
                let norm = normalize_fs_path(path);
                format!("ipc://{norm}")
            }
            Self::Sim { instance_id } => format!("sim://{}", instance_id.trim()),
        }
    }

    /// Derive a deterministic lock file path inside `runtime_dir` for this endpoint.
    pub fn lock_file_path(&self, runtime_dir: &Path) -> PathBuf {
        let key = self.canonical_lock_key();
        let digest = Sha256::digest(key.as_bytes());
        let mut hex = String::with_capacity(24);
        for b in &digest[..12] {
            use fmt::Write as _;
            let _ = write!(hex, "{b:02x}");
        }
        runtime_dir.join(format!("{}-{hex}.lock", self.scheme()))
    }
}

fn parse_query(query: &str) -> Result<BTreeMap<String, String>, HalError> {
    let mut map = BTreeMap::new();
    if query.is_empty() {
        return Ok(map);
    }
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = pair
            .split_once('=')
            .ok_or_else(|| HalError::InvalidUri(format!("malformed query param '{pair}'")))?;
        map.insert(k.to_ascii_lowercase(), v.to_string());
    }
    Ok(map)
}

fn parse_host_port(authority: &str, full: &str) -> Result<(String, u16), HalError> {
    let (host_raw, port_str) = if let Some(rest) = authority.strip_prefix('[') {
        let (addr, after) = rest
            .split_once("]:")
            .ok_or_else(|| HalError::InvalidUri(format!("bad IPv6 host:port in '{full}'")))?;
        (addr, after)
    } else {
        authority
            .rsplit_once(':')
            .ok_or_else(|| HalError::InvalidUri(format!("missing port in '{full}'")))?
    };
    let host = host_raw.trim();
    if host.is_empty() {
        return Err(HalError::InvalidUri(format!("empty host in '{full}'")));
    }
    let port = port_str
        .parse::<u16>()
        .map_err(|_| HalError::InvalidUri(format!("invalid port '{port_str}' in '{full}'")))?;
    if port == 0 {
        return Err(HalError::InvalidUri(format!(
            "port must be > 0 in '{full}'"
        )));
    }
    Ok((host.to_string(), port))
}

fn parse_vid_pid(spec: &str, full: &str) -> Result<(u16, u16), HalError> {
    let (v, p) = spec
        .split_once(':')
        .ok_or_else(|| HalError::InvalidUri(format!("expected vid:pid in '{full}'")))?;
    let vid = parse_u16_hex(v, "vid")?;
    let pid = parse_u16_hex(p, "pid")?;
    Ok((vid, pid))
}

fn parse_u16_hex(s: &str, field: &str) -> Result<u16, HalError> {
    let stripped = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .unwrap_or(s);
    u16::from_str_radix(stripped, 16)
        .map_err(|_| HalError::InvalidUri(format!("invalid hex {field} '{s}'")))
}

fn parse_u8_any(s: &str, field: &str) -> Result<u8, HalError> {
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u8::from_str_radix(hex, 16)
            .map_err(|_| HalError::InvalidUri(format!("invalid hex {field} '{s}'")))
    } else {
        s.parse::<u8>()
            .map_err(|_| HalError::InvalidUri(format!("invalid {field} '{s}'")))
    }
}

fn parse_bool(s: &str, field: &str) -> Result<bool, HalError> {
    match s.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" => Ok(true),
        "0" | "false" | "no" => Ok(false),
        _ => Err(HalError::InvalidUri(format!(
            "invalid boolean {field} '{s}'"
        ))),
    }
}

fn format_host(host: &str) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]")
    } else {
        host.to_string()
    }
}

fn normalize_host(host: &str) -> String {
    let trimmed = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if trimmed == "localhost" {
        "127.0.0.1".to_string()
    } else {
        trimmed
    }
}

fn normalize_serial_path(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_win_ns = trimmed
        .strip_prefix(r"\\.\")
        .or_else(|| trimmed.strip_prefix("//./"))
        .unwrap_or(trimmed);
    if without_win_ns.len() >= 4
        && without_win_ns[..3].eq_ignore_ascii_case("com")
        && without_win_ns[3..].bytes().all(|b| b.is_ascii_digit())
    {
        return format!("COM{}", &without_win_ns[3..]);
    }
    normalize_fs_path(trimmed)
}

fn normalize_fs_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Ok(canon) = fs::canonicalize(trimmed) {
        canon.to_string_lossy().into_owned()
    } else {
        trimmed.to_string()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct OwnerNote {
    pid: u32,
    host: String,
    time_s: f64,
    lock_key: String,
    uri: String,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

fn unix_now_s() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

fn hostname_best_effort() -> String {
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| "localhost".to_string())
}

fn read_owner_note(path: &Path) -> Option<String> {
    let mut f = File::open(path).ok()?;
    let mut buf = String::new();
    let _ = (&mut f).take(4096).read_to_string(&mut buf);
    let trimmed = buf.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Cross-process exclusive OS file lock bound to a canonical [`EndpointUri`].
///
/// - On Unix/macOS (`#[cfg(not(windows))]`): non-blocking `fs4::FileExt::try_lock`.
/// - On Windows (`#[cfg(windows)]`): pure-Rust Win32 `LockFileEx` locking 1 byte at offset `1 << 20`
///   (matching `rslaser-machine::oslock`), allowing peer processes to read the JSON owner note at
///   offset `0..4096` while automatically releasing on process exit or crash.
pub struct EndpointLockGuard {
    endpoint: EndpointUri,
    lock_key: String,
    path: PathBuf,
    file: Option<File>,
}

impl EndpointLockGuard {
    pub fn acquire(endpoint: &EndpointUri, runtime_dir: &Path) -> Result<Self, HalError> {
        Self::acquire_with_info(endpoint, runtime_dir, BTreeMap::new())
    }

    pub fn acquire_with_info(
        endpoint: &EndpointUri,
        runtime_dir: &Path,
        extra: BTreeMap<String, Value>,
    ) -> Result<Self, HalError> {
        let lock_key = endpoint.canonical_lock_key();
        let path = endpoint.lock_file_path(runtime_dir);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;

        match try_lock_file(&file) {
            Ok(()) => {}
            Err(TryLockErr::WouldBlock) => {
                return Err(HalError::EndpointLocked {
                    path: path.clone(),
                    lock_key,
                    owner: read_owner_note(&path),
                });
            }
            Err(TryLockErr::Io(e)) => return Err(HalError::Io(e)),
        }

        let note = OwnerNote {
            pid: std::process::id(),
            host: hostname_best_effort(),
            time_s: unix_now_s(),
            lock_key: lock_key.clone(),
            uri: endpoint.display_uri(),
            extra,
        };
        if let Ok(raw) = serde_json::to_string(&note) {
            let _ = file.set_len(0);
            let _ = file.seek(SeekFrom::Start(0));
            let _ = file.write_all(raw.as_bytes());
            let _ = file.write_all(b"\n");
            let _ = file.flush();
        }

        Ok(Self {
            endpoint: endpoint.clone(),
            lock_key,
            path,
            file: Some(file),
        })
    }

    pub fn endpoint(&self) -> &EndpointUri {
        &self.endpoint
    }

    pub fn lock_key(&self) -> &str {
        &self.lock_key
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn is_held(&self) -> bool {
        self.file.is_some()
    }

    pub fn release(&mut self) {
        if let Some(file) = self.file.take() {
            unlock_file(&file);
        }
    }
}

impl Drop for EndpointLockGuard {
    fn drop(&mut self) {
        self.release();
    }
}

enum TryLockErr {
    WouldBlock,
    Io(std::io::Error),
}

#[cfg(not(windows))]
fn try_lock_file(file: &File) -> Result<(), TryLockErr> {
    match fs4::FileExt::try_lock(file) {
        Ok(()) => Ok(()),
        Err(fs4::TryLockError::WouldBlock) => Err(TryLockErr::WouldBlock),
        Err(fs4::TryLockError::Error(e)) => Err(TryLockErr::Io(e)),
    }
}

#[cfg(not(windows))]
fn unlock_file(file: &File) {
    let _ = fs4::FileExt::unlock(file);
}

#[cfg(windows)]
fn try_lock_file(file: &File) -> Result<(), TryLockErr> {
    win_lock::try_lock_offset_byte(file)
}

#[cfg(windows)]
fn unlock_file(file: &File) {
    win_lock::unlock_offset_byte(file);
}

#[cfg(windows)]
mod win_lock {
    use super::TryLockErr;
    use std::fs::File;
    use std::io;
    use std::os::windows::io::{AsRawHandle, RawHandle};

    const LOCKFILE_FAIL_IMMEDIATELY: u32 = 0x0000_0001;
    const LOCKFILE_EXCLUSIVE_LOCK: u32 = 0x0000_0002;
    const ERROR_SHARING_VIOLATION: i32 = 32;
    const ERROR_LOCK_VIOLATION: i32 = 33;
    const ERROR_IO_PENDING: i32 = 997;
    const WIN_LOCK_OFFSET: u32 = 1 << 20;

    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        h_event: RawHandle,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LockFileEx(
            h_file: RawHandle,
            dw_flags: u32,
            dw_reserved: u32,
            n_number_of_bytes_to_lock_low: u32,
            n_number_of_bytes_to_lock_high: u32,
            lp_overlapped: *mut Overlapped,
        ) -> i32;

        fn UnlockFileEx(
            h_file: RawHandle,
            dw_reserved: u32,
            n_number_of_bytes_to_unlock_low: u32,
            n_number_of_bytes_to_unlock_high: u32,
            lp_overlapped: *mut Overlapped,
        ) -> i32;
    }

    pub fn try_lock_offset_byte(file: &File) -> Result<(), TryLockErr> {
        let mut ov = Overlapped {
            internal: 0,
            internal_high: 0,
            offset: WIN_LOCK_OFFSET,
            offset_high: 0,
            h_event: std::ptr::null_mut(),
        };
        let ok = unsafe {
            LockFileEx(
                file.as_raw_handle(),
                LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                0,
                1,
                0,
                &mut ov,
            )
        };
        if ok != 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if matches!(
            err.raw_os_error(),
            Some(ERROR_LOCK_VIOLATION | ERROR_SHARING_VIOLATION | ERROR_IO_PENDING)
        ) || err.kind() == io::ErrorKind::WouldBlock
        {
            Err(TryLockErr::WouldBlock)
        } else {
            Err(TryLockErr::Io(err))
        }
    }

    pub fn unlock_offset_byte(file: &File) {
        let mut ov = Overlapped {
            internal: 0,
            internal_high: 0,
            offset: WIN_LOCK_OFFSET,
            offset_high: 0,
            h_event: std::ptr::null_mut(),
        };
        unsafe {
            let _ = UnlockFileEx(file.as_raw_handle(), 0, 1, 0, &mut ov);
        }
    }
}
