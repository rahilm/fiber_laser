//! Byte-exact peripheral codecs (`RtuCodec`, `StdModbusCodec`, `Ftc61Codec`, `RawCodec`).
//! Mirrors `rebuild/mlaser/devices/codecs.py`.

use thiserror::Error;

pub const FUNC_READ_HOLDING: u8 = 0x03;
pub const FUNC_WRITE_MULTI: u8 = 0x10;
pub const FUNC_BYTES_AT: u8 = 0x26;
pub const FUNC_TUNNEL: u8 = 0x21;
pub const FUNC_TUNNEL_REPLY: u8 = 0x20;
pub const EXCEPTION_FLAG: u8 = 0x80;

pub const ERR_SHORT: i32 = -101;
pub const ERR_LENGTH: i32 = -102;
pub const ERR_SLAVE: i32 = -103;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[error("{message} ({code})")]
pub struct CodecError {
    pub message: String,
    pub code: i32,
}

impl CodecError {
    pub fn new(message: impl Into<String>, code: i32) -> Self {
        Self {
            message: message.into(),
            code,
        }
    }
}

/// 32-bit values -> 16-bit words, **low word first**.
pub fn split_u32(values: &[i64]) -> Vec<u16> {
    let mut out = Vec::with_capacity(values.len() * 2);
    for &v in values {
        let u = (v as u64 & 0xFFFF_FFFF) as u32;
        out.push((u & 0xFFFF) as u16);
        out.push(((u >> 16) & 0xFFFF) as u16);
    }
    out
}

/// Inverse of [`split_u32`]: `(w1 << 16) | w0`.
pub fn join_u32(words: &[u16], signed: bool) -> Vec<i64> {
    let mut out = Vec::with_capacity(words.len() / 2);
    let mut i = 0;
    while i + 1 < words.len() {
        let v = ((words[i + 1] as u32) << 16) | (words[i] as u32);
        if signed && (v & 0x8000_0000) != 0 {
            out.push((v as i32) as i64);
        } else {
            out.push(v as i64);
        }
        i += 2;
    }
    out
}

/// Standard CRC-16/MODBUS, low byte first on the wire.
pub fn rtu_crc(data: &[u8]) -> [u8; 2] {
    let c = mlaser_protocol::frames::crc16_modbus(data);
    [(c & 0xFF) as u8, (c >> 8) as u8]
}

pub fn rtu_crc_ok(frame: &[u8]) -> bool {
    frame.len() >= 3 && rtu_crc(&frame[..frame.len() - 2]) == frame[frame.len() - 2..]
}

/// `CSerialModbus` (slave 1) and `CExtCardModbus` (slave 2), including vendor func `0x26`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RtuCodec {
    pub slave: u8,
}

pub const SERIAL_MODBUS: RtuCodec = RtuCodec { slave: 1 };
pub const EXT_CARD_MODBUS: RtuCodec = RtuCodec { slave: 2 };

impl RtuCodec {
    pub fn encode(&self, vec: &[u32]) -> Result<Vec<u8>, CodecError> {
        if vec.len() < 3 {
            return Err(CodecError::new(
                "request vector needs [func, addr, count]",
                -1,
            ));
        }
        let func = (vec[0] & 0xFF) as u8;
        let addr = vec[1];
        let count = vec[2];
        let mut out = vec![self.slave, func];
        if func == FUNC_READ_HOLDING || func == 0x30 {
            out.extend_from_slice(&(addr as u16).to_be_bytes());
            out.extend_from_slice(&(count as u16).to_be_bytes());
        } else if func == FUNC_WRITE_MULTI {
            let vals = &vec[3..];
            if count as usize != vals.len() {
                return Err(CodecError::new("count != number of words", -1));
            }
            out.extend_from_slice(&(addr as u16).to_be_bytes());
            out.extend_from_slice(&(count as u16).to_be_bytes());
            out.push((2 * count) as u8);
            for &v in vals {
                out.extend_from_slice(&(v as u16).to_be_bytes());
            }
        } else if func == FUNC_BYTES_AT {
            let vals = &vec[3..];
            if count as usize != vals.len() {
                return Err(CodecError::new("count != number of bytes", -1));
            }
            out.extend_from_slice(&addr.to_le_bytes());
            out.extend_from_slice(&(count as u16).to_le_bytes());
            for &v in vals {
                out.push((v & 0xFF) as u8);
            }
        }
        let crc = rtu_crc(&out);
        out.extend_from_slice(&crc);
        Ok(out)
    }

    pub fn decode(&self, frame: &[u8]) -> Result<Vec<u32>, CodecError> {
        if frame.len() < 3 || !rtu_crc_ok(frame) {
            return Err(CodecError::new("short frame or bad CRC", ERR_SHORT));
        }
        if frame[0] != self.slave {
            return Err(CodecError::new(
                format!("slave {} != {}", frame[0], self.slave),
                ERR_SLAVE,
            ));
        }
        let func = frame[1];
        if func == FUNC_READ_HOLDING {
            let n = frame[2] as usize;
            if n != frame.len() - 5 {
                return Err(CodecError::new("byte count mismatch", ERR_LENGTH));
            }
            let mut out = vec![func as u32, n as u32];
            for i in 0..(n / 2) {
                let w = u16::from_be_bytes([frame[3 + 2 * i], frame[4 + 2 * i]]);
                out.push(w as u32);
            }
            return Ok(out);
        }
        if func == FUNC_WRITE_MULTI {
            if frame.len() < 8 {
                return Err(CodecError::new("short write reply", ERR_SHORT));
            }
            let a = u16::from_be_bytes([frame[2], frame[3]]) as u32;
            let c = u16::from_be_bytes([frame[4], frame[5]]) as u32;
            return Ok(vec![func as u32, a, c]);
        }
        if func == FUNC_BYTES_AT {
            if frame.len() < 10 {
                return Err(CodecError::new("short 0x26 reply", ERR_SHORT));
            }
            let a = u32::from_le_bytes([frame[2], frame[3], frame[4], frame[5]]);
            let c = u16::from_le_bytes([frame[6], frame[7]]) as u32;
            return Ok(vec![func as u32, a, c]);
        }
        if frame.len() < 5 {
            return Err(CodecError::new("short exception frame", ERR_SHORT));
        }
        Ok(vec![func as u32, frame[2] as u32])
    }

    pub fn reply_length(&self, vec: &[u32]) -> usize {
        if vec.first() == Some(&(FUNC_READ_HOLDING as u32)) {
            2 * vec.get(2).copied().unwrap_or(0) as usize + 5
        } else {
            8
        }
    }

    pub fn decode_request(&self, frame: &[u8]) -> Result<Vec<u32>, CodecError> {
        if frame.len() < 4 || !rtu_crc_ok(frame) || frame[0] != self.slave {
            return Err(CodecError::new("bad request", ERR_SHORT));
        }
        let func = frame[1];
        if func == FUNC_READ_HOLDING {
            if frame.len() < 8 {
                return Err(CodecError::new("short read request", ERR_SHORT));
            }
            let a = u16::from_be_bytes([frame[2], frame[3]]) as u32;
            let c = u16::from_be_bytes([frame[4], frame[5]]) as u32;
            return Ok(vec![func as u32, a, c]);
        }
        if func == FUNC_WRITE_MULTI {
            if frame.len() < 9 {
                return Err(CodecError::new("short write request", ERR_SHORT));
            }
            let a = u16::from_be_bytes([frame[2], frame[3]]) as u32;
            let c = u16::from_be_bytes([frame[4], frame[5]]) as u32;
            if frame.len() < 9 + 2 * c as usize {
                return Err(CodecError::new("truncated write request", ERR_SHORT));
            }
            let mut out = vec![func as u32, a, c];
            for i in 0..(c as usize) {
                let w = u16::from_be_bytes([frame[7 + 2 * i], frame[8 + 2 * i]]);
                out.push(w as u32);
            }
            return Ok(out);
        }
        if func == FUNC_BYTES_AT {
            if frame.len() < 10 {
                return Err(CodecError::new("short 0x26 request", ERR_SHORT));
            }
            let a = u32::from_le_bytes([frame[2], frame[3], frame[4], frame[5]]);
            let c = u16::from_le_bytes([frame[6], frame[7]]) as u32;
            let end = 8 + c as usize;
            if frame.len() < end + 2 {
                return Err(CodecError::new("truncated 0x26 request", ERR_SHORT));
            }
            let mut out = vec![func as u32, a, c];
            for &b in &frame[8..end] {
                out.push(b as u32);
            }
            return Ok(out);
        }
        Ok(vec![func as u32])
    }

    pub fn encode_reply(&self, vec: &[u32]) -> Vec<u8> {
        let func = (vec.first().copied().unwrap_or(0) & 0xFF) as u8;
        let mut out = vec![self.slave, func];
        if (func & EXCEPTION_FLAG) != 0 {
            out.push((vec.get(1).copied().unwrap_or(0) & 0xFF) as u8);
        } else if func == FUNC_READ_HOLDING {
            let words = &vec[1..];
            out.push((2 * words.len()) as u8);
            for &w in words {
                out.extend_from_slice(&(w as u16).to_be_bytes());
            }
        } else if func == FUNC_WRITE_MULTI {
            out.extend_from_slice(&(vec.get(1).copied().unwrap_or(0) as u16).to_be_bytes());
            out.extend_from_slice(&(vec.get(2).copied().unwrap_or(0) as u16).to_be_bytes());
        } else if func == FUNC_BYTES_AT {
            out.extend_from_slice(&vec.get(1).copied().unwrap_or(0).to_le_bytes());
            out.extend_from_slice(&(vec.get(2).copied().unwrap_or(0) as u16).to_le_bytes());
        }
        let crc = rtu_crc(&out);
        out.extend_from_slice(&crc);
        out
    }
}

/// `CStdModbus` (preserves observed `2 * len(vec)` length quirk on writes).
#[derive(Debug, Clone, Copy, Default)]
pub struct StdModbusCodec;

pub const STD_MODBUS: StdModbusCodec = StdModbusCodec;

impl StdModbusCodec {
    pub fn encode(&self, vec: &[u32]) -> Result<Vec<u8>, CodecError> {
        if vec.len() < 3 {
            return Err(CodecError::new(
                "request vector needs [func, addr, count]",
                -1,
            ));
        }
        let func = (vec[0] & 0xFF) as u8;
        let addr = vec[1] as u16;
        let count = vec[2] as u16;
        let mut out = vec![0, 0, 0, 0];
        out.extend_from_slice(&((2 * vec.len()) as u16).to_be_bytes());
        out.push(0);
        out.push(func);
        out.extend_from_slice(&addr.to_be_bytes());
        out.extend_from_slice(&count.to_be_bytes());
        if func == FUNC_WRITE_MULTI {
            let vals = &vec[3..];
            out.push((2 * vals.len()) as u8);
            for &v in vals {
                out.extend_from_slice(&(v as u16).to_be_bytes());
            }
        }
        Ok(out)
    }

    pub fn decode(&self, frame: &[u8]) -> Result<Vec<u32>, CodecError> {
        if frame.len() < 9 {
            return Err(CodecError::new("short frame", ERR_SHORT));
        }
        let func = frame[7];
        if func == FUNC_READ_HOLDING {
            let n = frame[8] as usize;
            if n != frame.len() - 9 {
                return Err(CodecError::new("byte count mismatch", ERR_LENGTH));
            }
            let mut out = vec![func as u32, n as u32];
            for i in 0..(n / 2) {
                out.push(u16::from_be_bytes([frame[9 + 2 * i], frame[10 + 2 * i]]) as u32);
            }
            return Ok(out);
        }
        if func == FUNC_WRITE_MULTI {
            if frame.len() < 12 {
                return Err(CodecError::new("short write reply", ERR_SHORT));
            }
            let a = u16::from_be_bytes([frame[8], frame[9]]) as u32;
            let c = u16::from_be_bytes([frame[10], frame[11]]) as u32;
            return Ok(vec![func as u32, a, c]);
        }
        Ok(vec![func as u32, frame[8] as u32])
    }

    pub fn decode_request(&self, frame: &[u8]) -> Result<Vec<u32>, CodecError> {
        if frame.len() < 12 {
            return Err(CodecError::new("short request", ERR_SHORT));
        }
        let func = frame[7];
        let a = u16::from_be_bytes([frame[8], frame[9]]) as u32;
        let c = u16::from_be_bytes([frame[10], frame[11]]) as u32;
        let mut out = vec![func as u32, a, c];
        if func == FUNC_WRITE_MULTI {
            if frame.len() < 13 + 2 * c as usize {
                return Err(CodecError::new("short write request", ERR_SHORT));
            }
            for i in 0..(c as usize) {
                out.push(u16::from_be_bytes([frame[13 + 2 * i], frame[14 + 2 * i]]) as u32);
            }
        }
        Ok(out)
    }

    pub fn encode_reply(&self, vec: &[u32]) -> Vec<u8> {
        let func = (vec.first().copied().unwrap_or(0) & 0xFF) as u8;
        let mut body = vec![0, func];
        if func == FUNC_READ_HOLDING {
            let words = &vec[1..];
            body.push((2 * words.len()) as u8);
            for &w in words {
                body.extend_from_slice(&(w as u16).to_be_bytes());
            }
        } else if func == FUNC_WRITE_MULTI {
            body.extend_from_slice(&(vec.get(1).copied().unwrap_or(0) as u16).to_be_bytes());
            body.extend_from_slice(&(vec.get(2).copied().unwrap_or(0) as u16).to_be_bytes());
        } else {
            body.push((vec.get(1).copied().unwrap_or(0) & 0xFF) as u8);
        }
        let mut out = vec![0, 0, 0, 0];
        out.extend_from_slice(&(body.len() as u16).to_be_bytes());
        out.extend_from_slice(&body);
        out
    }
}

pub fn encode_std_modbus(func: u8, addr: u16, values: &[u16], count: Option<u16>) -> Vec<u8> {
    let mut vec = Vec::with_capacity(3 + values.len());
    vec.push(func as u32);
    vec.push(addr as u32);
    vec.push(count.unwrap_or(values.len() as u16) as u32);
    for &v in values {
        vec.push(v as u32);
    }
    STD_MODBUS.encode(&vec).unwrap_or_default()
}

/// `CFTC61Modbus` tunnel (`0x21` request / `0x20` reply wrapping RTU bytes).
#[derive(Debug, Clone, Copy, Default)]
pub struct Ftc61Codec;

pub const FTC61_MODBUS: Ftc61Codec = Ftc61Codec;

impl Ftc61Codec {
    pub fn encode(&self, vec: &[u32]) -> Result<Vec<u8>, CodecError> {
        let rtu = SERIAL_MODBUS.encode(vec)?;
        let n = rtu.len();
        let mut out = vec![0, 0, 0, 0];
        out.extend_from_slice(&((n + 4) as u16).to_be_bytes());
        out.push(0);
        out.push(FUNC_TUNNEL);
        out.extend_from_slice(&(n as u16).to_le_bytes());
        out.extend_from_slice(&rtu);
        Ok(out)
    }

    pub fn decode(&self, frame: &[u8]) -> Result<Vec<u32>, CodecError> {
        if frame.len() < 8 {
            return Err(CodecError::new("short frame", -1));
        }
        let func = frame[7];
        if func == FUNC_TUNNEL_REPLY {
            if frame.len() < 10 {
                return Err(CodecError::new("short tunnel reply", -1));
            }
            let n = u16::from_le_bytes([frame[8], frame[9]]) as usize;
            if n != frame.len() - 10 {
                return Err(CodecError::new("count mismatch", -1));
            }
            let mut out = vec![func as u32, n as u32];
            for &b in &frame[10..10 + n] {
                out.push(b as u32);
            }
            return Ok(out);
        }
        if func == FUNC_BYTES_AT || func == 0x40 {
            if frame.len() < 14 {
                return Err(CodecError::new("short frame", -1));
            }
            let a = u32::from_le_bytes([frame[8], frame[9], frame[10], frame[11]]);
            let c = u16::from_le_bytes([frame[12], frame[13]]) as u32;
            return Ok(vec![func as u32, a, c]);
        }
        if func == 0x30 {
            if frame.len() < 14 {
                return Err(CodecError::new("short frame", -1));
            }
            let a = u32::from_le_bytes([frame[8], frame[9], frame[10], frame[11]]);
            let c = u16::from_le_bytes([frame[12], frame[13]]) as usize;
            if 4 * c != frame.len() - 14 {
                return Err(CodecError::new("count mismatch", -1));
            }
            let mut out = vec![func as u32, a, c as u32];
            for i in 0..c {
                let off = 14 + 4 * i;
                out.push(u32::from_le_bytes([
                    frame[off],
                    frame[off + 1],
                    frame[off + 2],
                    frame[off + 3],
                ]));
            }
            return Ok(out);
        }
        if frame.len() < 9 {
            return Err(CodecError::new("short frame", -1));
        }
        Ok(vec![func as u32, frame[8] as u32])
    }

    pub fn tunnel_payload(frame: &[u8]) -> Result<Vec<u8>, CodecError> {
        if frame.len() < 10 {
            return Err(CodecError::new("short tunnel request", -1));
        }
        let n = u16::from_le_bytes([frame[8], frame[9]]) as usize;
        if frame.len() < 10 + n {
            return Err(CodecError::new("truncated tunnel payload", -1));
        }
        Ok(frame[10..10 + n].to_vec())
    }

    pub fn encode_tunnel_reply(rtu: &[u8]) -> Vec<u8> {
        let n = rtu.len();
        let mut out = vec![0, 0, 0, 0];
        out.extend_from_slice(&((n + 4) as u16).to_be_bytes());
        out.push(0);
        out.push(FUNC_TUNNEL_REPLY);
        out.extend_from_slice(&(n as u16).to_le_bytes());
        out.extend_from_slice(rtu);
        out
    }
}

/// `CIPGModbus` / `CRaycusModbus` raw byte passthrough codecs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RawCodec {
    pub min_request: usize,
    pub min_reply: usize,
}

pub const IPG_RAW: RawCodec = RawCodec {
    min_request: 1,
    min_reply: 3,
};
pub const RAYCUS_RAW: RawCodec = RawCodec {
    min_request: 3,
    min_reply: 0,
};

impl RawCodec {
    pub fn encode(&self, vec: &[u8]) -> Result<Vec<u8>, CodecError> {
        if vec.len() < self.min_request {
            return Err(CodecError::new("request too short", -1));
        }
        Ok(vec.to_vec())
    }

    pub fn decode(&self, frame: &[u8]) -> Result<Vec<u8>, CodecError> {
        if frame.len() < self.min_reply {
            return Err(CodecError::new("reply too short", -1));
        }
        Ok(frame.to_vec())
    }
}
