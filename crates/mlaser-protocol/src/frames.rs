//! `CExtModbus` wire codec, CRC-16/MODBUS, FIFO item encoders/decoders, and register map.
//! Mirrors `rebuild/mlaser/protocol/frames.py`.
//!
//! Hardware quirk preserved exactly:
//! - PC -> card requests store `crc16` as **big-endian** `u16` (`CrcOrder::Big`).
//! - Card -> PC replies store `crc16` as **little-endian** `u16` (`CrcOrder::Little`), and the
//!   PC decoder (`FUN_10029a90`) never rejects a reply on CRC mismatch.

use crate::enums::{FifoCtrl, Func, Op, SysCmd, WaitMode, ZfState};
use serde::{Deserialize, Serialize};
use thiserror::Error;

pub const HEADER_LEN: usize = 8;
pub const MAX_FRAME: usize = 0x5A8; // 1448 bytes
pub const EXCEPTION_FLAG: u8 = 0x80;

pub const ERR_OK: i32 = 1;
pub const ERR_ENCODE_BASE: i32 = 1000;
pub const ERR_DECODE_BASE: i32 = 2000;
pub const ERR_EXCEPTION_BASE: i32 = 500;
pub const ERR_MISMATCH: i32 = 603;
pub const ERR_TIMEOUT: i32 = 10060;
pub const ERR_HOST_UNREACHABLE: i32 = 10065;

pub const STEP_FORMAT_STEP_CARD: u32 = 0x6680_0000;
pub const WAIT_DEFAULT_TIMEOUT_MS: u32 = 3000;

pub const N_OUTPUTS: u8 = 26;
pub const N_BASE_OUTPUTS: u8 = 10;
pub const ALL_OUTPUTS_MASK: u32 = (1u32 << N_OUTPUTS) - 1;

// Register map
pub const REG_CONTROL: u32 = 100;
pub const REG_MAILBOX: u32 = 101;
pub const REG_FIFO_DATA: u32 = 102;
pub const REG_FIFO_CTRL: u32 = 103;
pub const FIFO_CLEAR: u32 = FifoCtrl::Clear as u32;
pub const FIFO_START: u32 = FifoCtrl::Start as u32;
pub const FIFO_STOP: u32 = FifoCtrl::Stop as u32;
pub const CONTROL_HELLO: u32 = 8888;
pub const CONTROL_APPLY: u32 = 9999;

pub const REG_STATUS_RO: u32 = 1000;
pub const N_STATUS_RO: usize = 36;
pub const REG_LATCH: u32 = 1050;
pub const REG_AXIS_RO: u32 = 2000;
pub const N_AXES: usize = 5;
pub const AXIS_RO_STRIDE: u32 = 10;
pub const REG_STATUS_RW: u32 = 5000;
pub const REG_ONBZF: u32 = 10000;
pub const N_ONBZF: usize = 18;
pub const REG_SYS_RW: u32 = 50000;
pub const N_SYS_RW: usize = 26;
pub const REG_AXIS_RW: u32 = 50200;
pub const AXIS_RW_STRIDE: u32 = 20;
pub const REG_HWPARAM: u32 = 59600;
pub const REG_FAST: u32 = 60001;
pub const REG_SERVO_INFO: u32 = 63000;

// RO[i] indices inside 1000-block
pub const RO_CONFIG: usize = 0;
pub const RO_VERSION: usize = 1;
pub const RO_INPUTS: usize = 4;
pub const RO_OUTPUTS: usize = 5;
pub const RO_ALARM1: usize = 6;
pub const RO_ALARM2: usize = 7;
pub const RO_FIFO_SEQ: usize = 15;
pub const RO_FIFO_FREE: usize = 16;
pub const RO_RUNNING: usize = 19;
pub const PROC_ACTIVE_MASK: u32 = 0xFF;
pub const PROC_FIFO_DATA: u32 = 0x100;
pub const PROC_EXECUTING: u32 = 0x200;
pub const RO_INPUTS_EXT: usize = 21;
pub const RO_OUTPUTS_EXT: usize = 22;

// Axis RO indices
pub const AX_STATUS: usize = 0;
pub const AX_VELOCITY: usize = 1;
pub const AX_POSITION: usize = 2;
pub const AX_FEEDBACK: usize = 4;
pub const AX_LATCH: usize = 6;
pub const AX_EDGE_LATCH: usize = 7;

/// Byte order of the 16-bit CRC-16/MODBUS field in bytes `[2..4]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrcOrder {
    /// PC -> card TX default.
    Big,
    /// Card -> PC RX default.
    Little,
}

/// Malformed or unexpected frame error carrying the original `NCModule` error code.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[error("{message} (code {code})")]
pub struct FrameError {
    pub message: String,
    pub code: i32,
}

impl FrameError {
    pub fn new(message: impl Into<String>, code: i32) -> Self {
        Self {
            message: message.into(),
            code,
        }
    }
}

const fn make_crc_table() -> [u16; 256] {
    let mut tab = [0u16; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u16;
        let mut b = 0;
        while b < 8 {
            if (c & 1) != 0 {
                c = (c >> 1) ^ 0xA001;
            } else {
                c >>= 1;
            }
            b += 1;
        }
        tab[i] = c;
        i += 1;
    }
    tab
}

static CRC_TABLE: [u16; 256] = make_crc_table();

/// CRC-16/MODBUS (reflected polynomial `0xA001`, init `0xFFFF`).
pub fn crc16_modbus(data: &[u8]) -> u16 {
    let mut c: u16 = 0xFFFF;
    for &b in data {
        let idx = ((c ^ b as u16) & 0xFF) as usize;
        c = (c >> 8) ^ CRC_TABLE[idx];
    }
    c
}

/// True if `frame[2..4]` matches `crc16_modbus(&frame[4..])` in either big or little endian.
pub fn crc_ok(frame: &[u8]) -> bool {
    if frame.len() < 4 {
        return false;
    }
    let c = crc16_modbus(&frame[4..]);
    let got = [frame[2], frame[3]];
    got == c.to_be_bytes() || got == c.to_le_bytes()
}

/// Decoded PC -> card request.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Request {
    pub func: u8,
    pub addr: u32,
    pub count: u16,
    /// `u32` register words for `0x40`, or raw byte values (`0..=255`) for `0x20`/`0x21`/`0x26`.
    pub values: Vec<u32>,
    pub tid: u16,
}

impl Request {
    pub fn as_dataex(&self) -> Vec<u32> {
        if self.func == Func::Read as u8 {
            vec![self.func as u32, self.addr, self.count as u32]
        } else {
            let mut out = Vec::with_capacity(3 + self.values.len());
            out.push(self.func as u32);
            out.push(self.addr);
            out.push(self.count as u32);
            out.extend_from_slice(&self.values);
            out
        }
    }
}

/// Encode a PC -> card request (`FUN_10028190`). Hardware TX uses `CrcOrder::Big`.
pub fn encode_request(req: &Request, crc_order: CrcOrder) -> Result<Vec<u8>, FrameError> {
    let f = req.func;
    let mut body = Vec::new();
    match f {
        x if x == Func::Read as u8 => {
            body.push(0);
            body.push(f);
            body.extend_from_slice(&req.addr.to_le_bytes());
            body.extend_from_slice(&req.count.to_le_bytes());
        }
        x if x == Func::Write as u8 => {
            if req.count as usize != req.values.len() {
                return Err(FrameError::new("count != len(values)", 2));
            }
            body.push(0);
            body.push(f);
            body.extend_from_slice(&req.addr.to_le_bytes());
            body.extend_from_slice(&req.count.to_le_bytes());
            for &v in &req.values {
                body.extend_from_slice(&v.to_le_bytes());
            }
        }
        x if x == Func::WriteBytes as u8 || x == Func::WriteBytes2 as u8 => {
            if req.count as usize != req.values.len() {
                return Err(FrameError::new("count != len(values)", 2));
            }
            body.push(0);
            body.push(f);
            body.extend_from_slice(&req.count.to_le_bytes());
            for &v in &req.values {
                body.push((v & 0xFF) as u8);
            }
        }
        x if x == Func::WriteBytesAt as u8 => {
            if req.count as usize != req.values.len() {
                return Err(FrameError::new("count != len(values)", 2));
            }
            body.push(0);
            body.push(f);
            body.extend_from_slice(&req.addr.to_le_bytes());
            body.extend_from_slice(&req.count.to_le_bytes());
            for &v in &req.values {
                body.push((v & 0xFF) as u8);
            }
        }
        _ => return Err(FrameError::new(format!("unsupported function {f:#x}"), 1)),
    }

    let mut tail = Vec::with_capacity(2 + body.len());
    tail.extend_from_slice(&(body.len() as u16).to_be_bytes());
    tail.extend_from_slice(&body);
    let crc = crc16_modbus(&tail);
    let crc_bytes = match crc_order {
        CrcOrder::Big => crc.to_be_bytes(),
        CrcOrder::Little => crc.to_le_bytes(),
    };
    let mut frame = Vec::with_capacity(4 + tail.len());
    frame.extend_from_slice(&req.tid.to_be_bytes());
    frame.extend_from_slice(&crc_bytes);
    frame.extend_from_slice(&tail);
    if frame.len() > MAX_FRAME {
        return Err(FrameError::new(
            format!("frame too long ({} > {MAX_FRAME})", frame.len()),
            3,
        ));
    }
    Ok(frame)
}

/// Encode a PC -> card request using the hardware TX default (`CrcOrder::Big`).
pub fn encode_request_tx(req: &Request) -> Result<Vec<u8>, FrameError> {
    encode_request(req, CrcOrder::Big)
}

/// Parse a PC -> card request datagram.
pub fn decode_request(frame: &[u8]) -> Result<Request, FrameError> {
    if frame.len() < HEADER_LEN {
        return Err(FrameError::new("short frame", 2));
    }
    let tid = u16::from_be_bytes([frame[0], frame[1]]);
    let ln = u16::from_be_bytes([frame[4], frame[5]]) as usize;
    let f = frame[7];
    if ln != frame.len() - 6 {
        return Err(FrameError::new(
            format!("LEN {ln} does not match frame size {}", frame.len()),
            5,
        ));
    }
    match f {
        x if x == Func::Read as u8 => {
            if frame.len() < 14 {
                return Err(FrameError::new("short read request", 5));
            }
            let addr = u32::from_le_bytes([frame[8], frame[9], frame[10], frame[11]]);
            let count = u16::from_le_bytes([frame[12], frame[13]]);
            Ok(Request {
                func: f,
                addr,
                count,
                values: Vec::new(),
                tid,
            })
        }
        x if x == Func::Write as u8 => {
            if frame.len() < 14 {
                return Err(FrameError::new("short write request", 5));
            }
            let addr = u32::from_le_bytes([frame[8], frame[9], frame[10], frame[11]]);
            let count = u16::from_le_bytes([frame[12], frame[13]]);
            if frame.len() != 14 + 4 * count as usize {
                return Err(FrameError::new("bad write length", 5));
            }
            let mut values = Vec::with_capacity(count as usize);
            for i in 0..count as usize {
                let off = 14 + 4 * i;
                values.push(u32::from_le_bytes([
                    frame[off],
                    frame[off + 1],
                    frame[off + 2],
                    frame[off + 3],
                ]));
            }
            Ok(Request {
                func: f,
                addr,
                count,
                values,
                tid,
            })
        }
        x if x == Func::WriteBytes as u8 || x == Func::WriteBytes2 as u8 => {
            if frame.len() < 10 {
                return Err(FrameError::new("short byte write request", 5));
            }
            let count = u16::from_le_bytes([frame[8], frame[9]]);
            let end = 10 + count as usize;
            if end > frame.len() {
                return Err(FrameError::new("bad byte write length", 5));
            }
            let values = frame[10..end].iter().map(|&b| b as u32).collect();
            Ok(Request {
                func: f,
                addr: 0,
                count,
                values,
                tid,
            })
        }
        x if x == Func::WriteBytesAt as u8 => {
            if frame.len() < 14 {
                return Err(FrameError::new("short bytes-at write request", 5));
            }
            let addr = u32::from_le_bytes([frame[8], frame[9], frame[10], frame[11]]);
            let count = u16::from_le_bytes([frame[12], frame[13]]);
            let end = 14 + count as usize;
            if end > frame.len() {
                return Err(FrameError::new("bad bytes-at write length", 5));
            }
            let values = frame[14..end].iter().map(|&b| b as u32).collect();
            Ok(Request {
                func: f,
                addr,
                count,
                values,
                tid,
            })
        }
        _ => Err(FrameError::new(format!("unsupported function {f:#x}"), 1)),
    }
}

/// Decoded card -> PC reply.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Response {
    pub func: u8,
    pub tid: u16,
    pub addr: u32,
    pub count: u16,
    pub values: Vec<u32>,
    pub exception: Option<u8>,
    pub data: Option<Vec<u32>>,
}

impl Response {
    #[inline]
    pub fn is_exception(&self) -> bool {
        self.exception.is_some()
    }

    pub fn as_data(&self) -> Vec<u32> {
        if let Some(d) = &self.data {
            return d.clone();
        }
        if let Some(exc) = self.exception {
            return vec![(self.func | EXCEPTION_FLAG) as u32, exc as u32];
        }
        if self.func == Func::Read as u8 {
            let mut out = Vec::with_capacity(3 + self.values.len());
            out.push(self.func as u32);
            out.push(self.addr);
            out.push(self.count as u32);
            out.extend_from_slice(&self.values);
            return out;
        }
        if self.func == Func::Write as u8 || self.func == Func::WriteBytesAt as u8 {
            return vec![self.func as u32, self.addr, self.count as u32];
        }
        if self.func == Func::WriteBytes as u8 {
            return vec![self.func as u32, 0, self.count as u32];
        }
        vec![self.func as u32, self.values.first().copied().unwrap_or(0)]
    }
}

/// Encode a card -> PC reply. Hardware RX uses `CrcOrder::Little`.
pub fn encode_response(resp: &Response, crc_order: CrcOrder) -> Result<Vec<u8>, FrameError> {
    let f = resp.func;
    let mut body = Vec::new();
    if let Some(exc) = resp.exception {
        body.push(0);
        body.push(f | EXCEPTION_FLAG);
        body.push(exc);
    } else if f == Func::Read as u8 {
        body.push(0);
        body.push(f);
        body.extend_from_slice(&resp.addr.to_le_bytes());
        body.extend_from_slice(&(resp.values.len() as u16).to_le_bytes());
        for &v in &resp.values {
            body.extend_from_slice(&v.to_le_bytes());
        }
    } else if f == Func::Write as u8 || f == Func::WriteBytesAt as u8 {
        body.push(0);
        body.push(f);
        body.extend_from_slice(&resp.addr.to_le_bytes());
        body.extend_from_slice(&resp.count.to_le_bytes());
    } else if f == Func::WriteBytes as u8 || f == Func::WriteBytes2 as u8 {
        body.push(0);
        body.push(f);
        body.extend_from_slice(&(resp.values.len() as u16).to_le_bytes());
        for &v in &resp.values {
            body.push((v & 0xFF) as u8);
        }
    } else {
        return Err(FrameError::new(format!("unsupported function {f:#x}"), 1));
    }

    let mut tail = Vec::with_capacity(2 + body.len());
    tail.extend_from_slice(&(body.len() as u16).to_be_bytes());
    tail.extend_from_slice(&body);
    let crc = crc16_modbus(&tail);
    let crc_bytes = match crc_order {
        CrcOrder::Big => crc.to_be_bytes(),
        CrcOrder::Little => crc.to_le_bytes(),
    };
    let mut out = Vec::with_capacity(4 + tail.len());
    out.extend_from_slice(&resp.tid.to_be_bytes());
    out.extend_from_slice(&crc_bytes);
    out.extend_from_slice(&tail);
    Ok(out)
}

/// Encode a card -> PC reply using the hardware RX default (`CrcOrder::Little`).
pub fn encode_response_rx(resp: &Response) -> Result<Vec<u8>, FrameError> {
    encode_response(resp, CrcOrder::Little)
}

/// Decode a card -> PC reply (`FUN_10029a90`). CRC is intentionally NOT verified.
pub fn decode_response(frame: &[u8], expected_tid: Option<u16>) -> Result<Response, FrameError> {
    if frame.len() < HEADER_LEN {
        return Err(FrameError::new("short reply", 2));
    }
    let tid = u16::from_be_bytes([frame[0], frame[1]]);
    if let Some(exp) = expected_tid
        && tid != exp
    {
        return Err(FrameError::new(format!("tid {tid:#x} != {exp:#x}"), 4));
    }
    let n = frame.len();
    let f = frame[7];
    let mut pad = Vec::with_capacity(n.max(14));
    pad.extend_from_slice(frame);
    if n < 14 {
        pad.resize(14, 0);
    }

    if f == Func::Read as u8 {
        let addr = u32::from_le_bytes([pad[8], pad[9], pad[10], pad[11]]);
        let cnt = u16::from_le_bytes([pad[12], pad[13]]);
        if n < 14 || cnt as usize * 4 != n - 14 {
            return Err(FrameError::new("read reply length mismatch", 5));
        }
        let mut vals = Vec::with_capacity(cnt as usize);
        for i in 0..cnt as usize {
            let off = 14 + 4 * i;
            vals.push(u32::from_le_bytes([
                frame[off],
                frame[off + 1],
                frame[off + 2],
                frame[off + 3],
            ]));
        }
        let mut data = Vec::with_capacity(3 + vals.len());
        data.push(f as u32);
        data.push(addr);
        data.push(cnt as u32);
        data.extend_from_slice(&vals);
        return Ok(Response {
            func: f,
            tid,
            addr,
            count: cnt,
            values: vals,
            exception: None,
            data: Some(data),
        });
    }

    if f == Func::Write as u8 || f == Func::WriteBytesAt as u8 {
        let addr = u32::from_le_bytes([pad[8], pad[9], pad[10], pad[11]]);
        let cnt = u16::from_le_bytes([pad[12], pad[13]]);
        return Ok(Response {
            func: f,
            tid,
            addr,
            count: cnt,
            values: Vec::new(),
            exception: None,
            data: Some(vec![f as u32, addr, cnt as u32]),
        });
    }

    if f == Func::WriteBytes as u8 {
        let cnt = u16::from_le_bytes([pad[8], pad[9]]);
        if n < 10 || cnt as usize != n - 10 {
            return Err(FrameError::new("byte reply length mismatch", 6));
        }
        let values = frame[10..].iter().map(|&b| b as u32).collect();
        return Ok(Response {
            func: f,
            tid,
            addr: 0,
            count: cnt,
            values,
            exception: None,
            data: Some(vec![f as u32, 0, cnt as u32]),
        });
    }

    let code = if n > 8 { frame[8] } else { 0 };
    if (f & EXCEPTION_FLAG) != 0 {
        Ok(Response {
            func: f & 0x7F,
            tid,
            addr: 0,
            count: 0,
            values: Vec::new(),
            exception: Some(code),
            data: Some(vec![f as u32, code as u32]),
        })
    } else {
        Ok(Response {
            func: f,
            tid,
            addr: 0,
            count: 0,
            values: vec![code as u32],
            exception: None,
            data: Some(vec![f as u32, code as u32]),
        })
    }
}

/// Result code like `FUN_1001d6d0`: 1 ok, `500 + exc` for exception, 603 mismatch.
pub fn check_reply(req: &Request, resp: &Response) -> i32 {
    if let Some(exc) = resp.exception {
        return if resp.func == req.func {
            ERR_EXCEPTION_BASE + exc as i32
        } else {
            ERR_MISMATCH
        };
    }
    if resp.func == req.func && resp.addr == req.addr {
        ERR_OK
    } else {
        ERR_MISMATCH
    }
}

/// Parse space-separated hex bytes (log `Buffer:` field).
pub fn parse_hex(s: &str) -> Result<Vec<u8>, FrameError> {
    s.split_whitespace()
        .map(|tok| {
            u8::from_str_radix(tok, 16)
                .map_err(|_| FrameError::new(format!("invalid hex byte '{tok}'"), 1))
        })
        .collect()
}

/// Parse log `DataEx:` hex words (`func addr count values...`) into a [`Request`].
pub fn parse_dataex(s: &str) -> Result<Request, FrameError> {
    let words: Result<Vec<u32>, _> = s
        .split_whitespace()
        .map(|tok| {
            u32::from_str_radix(tok, 16)
                .map_err(|_| FrameError::new(format!("invalid hex word '{tok}'"), 1))
        })
        .collect();
    let w = words?;
    if w.len() < 3 {
        return Err(FrameError::new("DataEx requires at least 3 words", 2));
    }
    Ok(Request {
        func: w[0] as u8,
        addr: w[1],
        count: w[2] as u16,
        values: w[3..].to_vec(),
        tid: 0,
    })
}

/// FIFO item header word = `(param_bytes << 16) | opcode`.
#[inline]
pub const fn item_header(op: u16, nparams: usize) -> u32 {
    (((nparams * 4) as u32) << 16) | (op as u32)
}

/// Build one FIFO item: header word followed by 32-bit parameter words.
pub fn fifo_item(op: u16, params: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(1 + params.len());
    out.push(item_header(op, params.len()));
    out.extend_from_slice(params);
    out
}

/// Split a FIFO payload (after frame sequence word) into `(op, params)` pairs.
pub fn parse_fifo_items(words: &[u32]) -> Result<Vec<(u16, Vec<u32>)>, FrameError> {
    let mut out = Vec::new();
    let mut i = 0usize;
    let n = words.len();
    while i < n {
        let hdr = words[i];
        let op = (hdr & 0xFFFF) as u16;
        let nbytes = (hdr >> 16) as usize;
        let k = nbytes / 4;
        if nbytes % 4 != 0 || i + 1 + k > n {
            return Err(FrameError::new(
                format!("bad FIFO item header {hdr:#x} at word {i}"),
                7,
            ));
        }
        out.push((op, words[i + 1..i + 1 + k].to_vec()));
        i += 1 + k;
    }
    Ok(out)
}

/// Interpolation step item, op 3000 (`0x80BB8`), matching `FUN_10043c20` (non-bus branch).
pub fn encode_step(
    dx: i8,
    dy: i8,
    freq: u16,
    duty: u8,
    power: u16,
) -> Result<Vec<u32>, FrameError> {
    if dx == i8::MIN || dy == i8::MIN {
        return Err(FrameError::new(
            "step increments must satisfy |d| <= 127",
            1,
        ));
    }
    let f = if freq == 0 { 5000u32 } else { freq as u32 };
    let d = duty as u32;
    let w1 = ((f & 0xFF) << 24) | (d << 16) | (((dy as u8) as u32) << 8) | ((dx as u8) as u32);
    let w2 = ((if duty != 0 { power as u32 } else { 0 }) << 16) | (f >> 8);
    Ok(vec![item_header(Op::Step as u16, 2), w1, w2])
}

/// Inverse of [`encode_step`] -> `(dx, dy, freq, duty, power)`.
pub fn decode_step(params: &[u32]) -> Result<(i8, i8, u16, u8, u16), FrameError> {
    if params.len() < 2 {
        return Err(FrameError::new("step item requires 2 parameters", 7));
    }
    let w1 = params[0];
    let w2 = params[1];
    let dx = (w1 & 0xFF) as u8 as i8;
    let dy = ((w1 >> 8) & 0xFF) as u8 as i8;
    let duty = ((w1 >> 16) & 0xFF) as u8;
    let freq = (((w2 & 0xFFFF) << 8) | (w1 >> 24)) as u16;
    let power = (w2 >> 16) as u16;
    Ok((dx, dy, freq, duty, power))
}

/// FIFO system item (op 9999).
pub fn sys_item(sub: u32, params: &[u32]) -> Vec<u32> {
    let mut all = Vec::with_capacity(1 + params.len());
    all.push(sub);
    all.extend_from_slice(params);
    fifo_item(Op::Sys as u16, &all)
}

/// Immediate system command written to mailbox register 101.
pub fn mailbox_sys(sub: u32, params: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(2 + params.len());
    out.push(Op::Sys as u32);
    out.push(sub);
    out.extend_from_slice(params);
    out
}

/// MSVC `_ftol`: truncate toward zero.
#[inline]
pub fn ftol(x: f64) -> i32 {
    x as i32
}

/// Sign-interpret a `u32` register word as `i32`.
#[inline]
pub const fn s32(v: u32) -> i32 {
    v as i32
}

/// Wait item op 2001 (`FUN_1003ec20`). Unknown modes return an empty vector.
pub fn encode_wait(mode: u32, a: u32, b: u32, c: u32, timeout_ms: u32) -> Vec<u32> {
    let cond = match mode {
        x if x == WaitMode::Time as u32 => a,
        x if x == WaitMode::Input as u32 => ((b | 0x1_0000) << 8) | (c & 0xFF),
        x if x == WaitMode::Axis as u32 => ((b | 0x2_0000) << 8) | (c & 0xFF),
        x if x == WaitMode::Zf as u32 => c | 0x300_0000,
        _ => return Vec::new(),
    };
    fifo_item(Op::Wait as u16, &[cond, timeout_ms])
}

/// Decoded op 2001 wait item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodedWait {
    Time {
        ms: u32,
        timeout_ms: u32,
    },
    Input {
        input: u16,
        value: u8,
        timeout_ms: u32,
    },
    Axis {
        axis: u16,
        value: u8,
        timeout_ms: u32,
    },
    Zf {
        state: u32,
        timeout_ms: u32,
    },
}

pub fn decode_wait(params: &[u32]) -> Result<DecodedWait, FrameError> {
    if params.len() < 2 {
        return Err(FrameError::new("wait item requires 2 parameters", 7));
    }
    let cond = params[0];
    let timeout_ms = params[1];
    match cond >> 24 {
        3 => Ok(DecodedWait::Zf {
            state: cond & 0x00FF_FFFF,
            timeout_ms,
        }),
        2 => Ok(DecodedWait::Axis {
            axis: ((cond >> 8) & 0xFFFF) as u16,
            value: (cond & 0xFF) as u8,
            timeout_ms,
        }),
        1 => Ok(DecodedWait::Input {
            input: ((cond >> 8) & 0xFFFF) as u16,
            value: (cond & 0xFF) as u8,
            timeout_ms,
        }),
        _ => Ok(DecodedWait::Time {
            ms: cond,
            timeout_ms,
        }),
    }
}

pub fn wait_ms(ms: u32, timeout_ms: u32) -> Vec<u32> {
    encode_wait(WaitMode::Time as u32, ms, 0, 0, timeout_ms)
}

pub fn wait_zf(state: ZfState, timeout_ms: u32) -> Vec<u32> {
    encode_wait(WaitMode::Zf as u32, 0, 0, state as u32, timeout_ms)
}

#[inline]
pub const fn follower_word(height_units: u32, vib_thin: u8, vib_thick: u8) -> u32 {
    ((((vib_thick as u32) << 8) | (vib_thin as u32)) << 16) | (height_units & 0xFFFF)
}

#[inline]
pub const fn split_follower_word(w: u32) -> (u16, u8, u8) {
    (
        (w & 0xFFFF) as u16,
        ((w >> 16) & 0xFF) as u8,
        ((w >> 24) & 0xFF) as u8,
    )
}

pub fn encode_z_abs(speed_mm_s: f64, z_mm: f64) -> Vec<u32> {
    fifo_item(
        Op::ZAbs as u16,
        &[ftol(speed_mm_s * 10.0) as u32, ftol(z_mm * 1000.0) as u32],
    )
}

pub fn encode_follow_on(
    speed_mm_s: f64,
    height_units: u32,
    vib_thin: u8,
    vib_thick: u8,
) -> Vec<u32> {
    fifo_item(
        Op::FollowOn as u16,
        &[
            ftol(speed_mm_s * 10.0) as u32,
            follower_word(height_units, vib_thin, vib_thick),
        ],
    )
}

pub fn encode_follow_to(
    follow_speed: f64,
    height_mm: f64,
    up_speed: f64,
    rest_mm: f64,
    vib_thin: u8,
    vib_thick: u8,
) -> Vec<u32> {
    fifo_item(
        Op::FollowTo as u16,
        &[
            ftol(follow_speed * 10.0) as u32,
            follower_word(ftol(height_mm * 1000.0) as u32, vib_thin, vib_thick),
            ftol(up_speed * 10.0) as u32,
            ftol(rest_mm * 1000.0) as u32,
        ],
    )
}

pub fn encode_z_gradual(speed_mm_s: f64, delta_mm: f64, target_mm: f64) -> Vec<u32> {
    fifo_item(
        Op::ZGradual as u16,
        &[
            ftol(speed_mm_s * 10.0) as u32,
            ftol(delta_mm * 1000.0) as u32,
            ftol(target_mm * 1000.0) as u32,
            1,
        ],
    )
}

pub fn encode_z_rel(speed_mm_s: f64, delta_mm: f64) -> Vec<u32> {
    fifo_item(
        Op::ZRel as u16,
        &[
            ftol(speed_mm_s * 10.0) as u32,
            ftol(delta_mm * 1000.0) as u32,
        ],
    )
}

pub fn encode_frog_jump(p0: u32, p1: u32, p2: u32, p4: u16, word: u32) -> Vec<u32> {
    fifo_item(Op::FrogJump as u16, &[p0, p1, p2, 0, p4 as u32, word])
}

pub fn encode_crash_protect(min_height: u32, up_height_mm: f64) -> Vec<u32> {
    fifo_item(
        Op::Follow as u16,
        &[4, min_height, ftol(up_height_mm) as u32],
    )
}

pub fn encode_laser(freq: u16, duty: u8, bus: bool) -> Vec<u32> {
    let sub = if bus { SysCmd::PwmBus } else { SysCmd::Pwm } as u32;
    sys_item(sub, &[freq as u32, duty as u32, u32::from(duty != 0)])
}

pub fn encode_da(channel: u32, value: u32) -> Vec<u32> {
    sys_item(SysCmd::Da as u32, &[channel, value])
}

/// 1-based output `port` (`1..=26`) -> `(SysCmd sub, bit)`.
/// Ports `1..=10` map to `(2, port - 1)`; ports `11..=26` map to `(13, port - 11)`.
pub fn output_bit(port: u8) -> Result<(u32, u8), FrameError> {
    if (1..=N_BASE_OUTPUTS).contains(&port) {
        Ok((SysCmd::Outputs as u32, port - 1))
    } else if (N_BASE_OUTPUTS + 1..=N_OUTPUTS).contains(&port) {
        Ok((SysCmd::OutputsExt as u32, port - N_BASE_OUTPUTS - 1))
    } else {
        Err(FrameError::new(
            format!("output {port} out of range 1..={N_OUTPUTS}"),
            1,
        ))
    }
}

/// Port mask (bit `n-1` = output `n`) addressed by a sub-2 or sub-13 16-bit mask.
/// Fails closed: sub-2 bits `10..=15` map to ports `11..=16`.
pub const fn ports_of_sub_mask(sub: u32, mask16: u16) -> u32 {
    let m = mask16 as u32;
    if sub == SysCmd::Outputs as u32 {
        m
    } else if sub == SysCmd::OutputsExt as u32 {
        m << N_BASE_OUTPUTS
    } else {
        0
    }
}

/// Convert a 26-port mask into non-empty `(sub, mask16)` pairs.
pub fn sub_masks_of_ports(port_mask: u32) -> Vec<(u32, u16)> {
    let pm = port_mask & ALL_OUTPUTS_MASK;
    let base = (pm & ((1u32 << N_BASE_OUTPUTS) - 1)) as u16;
    let ext = ((pm >> N_BASE_OUTPUTS) & 0xFFFF) as u16;
    let mut out = Vec::with_capacity(2);
    if base != 0 {
        out.push((SysCmd::Outputs as u32, base));
    }
    if ext != 0 {
        out.push((SysCmd::OutputsExt as u32, ext));
    }
    out
}

/// Encode a 0-based digital output (`0..=25`). Returns empty for out-of-range ports.
pub fn encode_output(port0: u8, on: bool) -> Vec<u32> {
    let val = u32::from(on);
    if port0 < N_BASE_OUTPUTS {
        sys_item(SysCmd::Outputs as u32, &[1u32 << port0, val << port0])
    } else if port0 < N_OUTPUTS {
        let bit = port0 - N_BASE_OUTPUTS;
        sys_item(SysCmd::OutputsExt as u32, &[1u32 << bit, val << bit])
    } else {
        Vec::new()
    }
}

pub fn encode_laser_sync(src: u32) -> Vec<u32> {
    sys_item(SysCmd::LaserSync as u32, &[src])
}

pub fn encode_axis_move(axis: u32, speed_pulses: u32, acc: u32, pos_pulses: i32) -> Vec<u32> {
    fifo_item(
        Op::AxisMove as u16,
        &[
            (axis & 0x7FFF_FFFF) | 0x8000_0000,
            speed_pulses,
            acc,
            acc.wrapping_mul(10),
            pos_pulses as u32,
        ],
    )
}

/// Encode op 2004 register op (`sub`: 0 write, 1 wait).
pub fn encode_reg(sub: u32, reg: u32, words: &[u32]) -> Vec<u32> {
    let mut params = Vec::with_capacity(3 + words.len());
    params.push(sub);
    params.push(reg);
    params.push((words.len() * 4) as u32);
    params.extend_from_slice(words);
    fifo_item(Op::Reg as u16, &params)
}

pub fn encode_reg_write(reg: u32, words: &[u32]) -> Vec<u32> {
    encode_reg(0, reg, words)
}

pub fn encode_reg_wait(reg: u32, value: u32, flags: u32) -> Vec<u32> {
    fifo_item(Op::Reg as u16, &[1, reg, 4, value, flags])
}

/// Encode op 3001 motion-block end marker (no parameters).
pub fn encode_end() -> Vec<u32> {
    fifo_item(Op::Mark as u16, &[])
}

/// Alias for [`encode_end`] matching `frames.encode_mark`.
#[inline]
pub fn encode_mark() -> Vec<u32> {
    encode_end()
}

/// Pack encoded FIFO items into `REG_FIFO_DATA` frames `[seq, items...]`.
pub fn build_fifo_frames(items: &[Vec<u32>], first_seq: u32, max_bytes: usize) -> Vec<Vec<u32>> {
    let mut frames = Vec::new();
    let mut cur = Vec::new();
    let mut seq = first_seq;
    for it in items {
        cur.extend_from_slice(it);
        if (cur.len() + 4) * 4 > max_bytes.saturating_sub(1) {
            let mut frame = Vec::with_capacity(1 + cur.len());
            frame.push(seq);
            frame.append(&mut cur);
            frames.push(frame);
            seq = seq.wrapping_add(1);
        }
    }
    if !cur.is_empty() {
        let mut frame = Vec::with_capacity(1 + cur.len());
        frame.push(seq);
        frame.append(&mut cur);
        frames.push(frame);
    }
    frames
}

/// Pack grouped FIFO items (one slice of items per `ManuItem` expansion) so a frame never splits
/// a single `ManuItem`'s expansion.
pub fn build_fifo_frames_grouped(
    groups: &[Vec<Vec<u32>>],
    first_seq: u32,
    max_bytes: usize,
) -> Vec<Vec<u32>> {
    let mut frames = Vec::new();
    let mut cur = Vec::new();
    let mut seq = first_seq;
    for grp in groups {
        for it in grp {
            cur.extend_from_slice(it);
        }
        if (cur.len() + 4) * 4 > max_bytes.saturating_sub(1) {
            let mut frame = Vec::with_capacity(1 + cur.len());
            frame.push(seq);
            frame.append(&mut cur);
            frames.push(frame);
            seq = seq.wrapping_add(1);
        }
    }
    if !cur.is_empty() {
        let mut frame = Vec::with_capacity(1 + cur.len());
        frame.push(seq);
        frame.append(&mut cur);
        frames.push(frame);
    }
    frames
}

/// `CMCHalAPI` write filter (`FUN_10022710`): true means the write is silently dropped.
pub const fn is_write_filtered(addr: u32) -> bool {
    if addr > 0x69 && addr < 5000 && addr != 150 && addr != 151 {
        return true;
    }
    if addr > 5008 && addr < 6000 {
        return true;
    }
    if addr > 51000 && addr < 59000 {
        return true;
    }
    false
}

/// `CMCHalAPI` read filter (`FUN_10022590`): `None` = really sent, else faked status code.
pub const fn read_filter(addr: u32) -> Option<i32> {
    if addr > 0x68 && addr < 1000 && addr != 150 && addr != 151 {
        return Some(0);
    }
    if (addr > 1100 && addr < 2000)
        || (addr > 3000 && addr < 5000)
        || (addr > 5008 && addr < 6000)
        || (addr > 51000 && addr < 59000)
    {
        return Some(1);
    }
    None
}
