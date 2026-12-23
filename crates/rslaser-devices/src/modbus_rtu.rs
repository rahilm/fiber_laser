//! Modbus-RTU-over-network client and register-file simulator for AF and EC heads.
//! Mirrors `rebuild/rslaser/devices/modbus_rtu.py`.

use crate::codecs::RtuCodec;
use crate::transport::{LoopbackTransport, Transport, UdpServer};
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::sync::Arc;
use thiserror::Error;

pub const OK: i32 = 1;
pub const ERR_NO_REPLY: i32 = 2;
pub const ERR_MISMATCH: i32 = 3;
pub const ERR_EXCEPTION_BASE: i32 = 500;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[error("{message} (code {code})")]
pub struct DeviceError {
    pub message: String,
    pub code: i32,
}

impl DeviceError {
    pub fn new(message: impl Into<String>, code: i32) -> Self {
        Self {
            message: message.into(),
            code,
        }
    }
}

pub struct RtuClient {
    transport: Arc<dyn Transport>,
    pub codec: RtuCodec,
    pub name: String,
    pub write_delay_ms: u32,
    last_tx: Mutex<Vec<u8>>,
    last_rx: Mutex<Vec<u8>>,
}

impl RtuClient {
    pub fn new(
        transport: Arc<dyn Transport>,
        codec: RtuCodec,
        name: impl Into<String>,
        write_delay_ms: u32,
    ) -> Self {
        Self {
            transport,
            codec,
            name: name.into(),
            write_delay_ms,
            last_tx: Mutex::new(Vec::new()),
            last_rx: Mutex::new(Vec::new()),
        }
    }

    pub fn close(&self) {
        self.transport.close();
    }

    pub fn last_tx(&self) -> Vec<u8> {
        self.last_tx.lock().clone()
    }

    pub fn last_rx(&self) -> Vec<u8> {
        self.last_rx.lock().clone()
    }

    pub fn request(&self, vec: &[u32], delay_ms: u32) -> Result<Vec<u32>, DeviceError> {
        let tx = self.codec.encode(vec).map_err(|e| {
            DeviceError::new(format!("{}: {}", self.name, e.message), 2000 - e.code)
        })?;
        *self.last_tx.lock() = tx.clone();
        let codec = self.codec;
        let valid = move |rx: &[u8]| codec.decode(rx).is_ok();
        let rx = self
            .transport
            .exchange(
                &tx,
                Some(self.codec.reply_length(vec)),
                Some(&valid),
                delay_ms,
            )
            .ok_or_else(|| {
                DeviceError::new(
                    format!("{}: no reply to {:02x?}", self.name, tx),
                    ERR_NO_REPLY,
                )
            })?;
        *self.last_rx.lock() = rx.clone();
        let rep = self.codec.decode(&rx).map_err(|e| {
            DeviceError::new(
                format!("{}: bad reply {:02x?}", self.name, rx),
                2000 - e.code,
            )
        })?;
        let req_func = vec.first().copied().unwrap_or(0);
        if rep[0] == req_func + crate::codecs::EXCEPTION_FLAG as u32 {
            return Err(DeviceError::new(
                format!("{}: exception {}", self.name, rep[1]),
                ERR_EXCEPTION_BASE + rep[1] as i32,
            ));
        }
        if rep[0] != req_func
            || (req_func == crate::codecs::FUNC_READ_HOLDING as u32
                && rep[1] != 2 * vec.get(2).copied().unwrap_or(0))
        {
            return Err(DeviceError::new(
                format!("{}: mismatched reply {:02x?}", self.name, rx),
                ERR_MISMATCH,
            ));
        }
        Ok(rep)
    }

    pub fn read_words(&self, addr: u16, count: u16) -> Result<Vec<u16>, DeviceError> {
        let rep = self.request(
            &[
                crate::codecs::FUNC_READ_HOLDING as u32,
                addr as u32,
                count as u32,
            ],
            0,
        )?;
        Ok(rep[2..].iter().map(|&w| w as u16).collect())
    }

    pub fn write_words(&self, addr: u16, words: &[u16]) -> Result<(), DeviceError> {
        let mut vec = Vec::with_capacity(3 + words.len());
        vec.push(crate::codecs::FUNC_WRITE_MULTI as u32);
        vec.push(addr as u32);
        vec.push(words.len() as u32);
        for &w in words {
            vec.push(w as u32);
        }
        self.request(&vec, self.write_delay_ms)?;
        Ok(())
    }

    pub fn read_u32(&self, addr: u16, n: u16, signed: bool) -> Result<Vec<i64>, DeviceError> {
        let words = self.read_words(addr, 2 * n)?;
        Ok(crate::codecs::join_u32(&words, signed))
    }

    pub fn write_u32(&self, addr: u16, values: &[i64]) -> Result<(), DeviceError> {
        let words = crate::codecs::split_u32(values);
        self.write_words(addr, &words)
    }
}

pub type RtuWriteHook = Arc<dyn Fn(u16, &[u16]) + Send + Sync>;
pub type RtuReadableFn = Arc<dyn Fn(u16) -> bool + Send + Sync>;

struct SimInner {
    words: BTreeMap<u16, u16>,
    requests: Vec<Vec<u32>>,
    drop: u32,
    on_write: Option<RtuWriteHook>,
    readable: RtuReadableFn,
}

/// Register-file Modbus-RTU simulator for one slave address.
#[derive(Clone)]
pub struct RtuSimulator {
    pub codec: RtuCodec,
    inner: Arc<Mutex<SimInner>>,
}

impl RtuSimulator {
    pub fn new(slave: u8, on_write: Option<RtuWriteHook>, readable: Option<RtuReadableFn>) -> Self {
        Self {
            codec: RtuCodec { slave },
            inner: Arc::new(Mutex::new(SimInner {
                words: BTreeMap::new(),
                requests: Vec::new(),
                drop: 0,
                on_write,
                readable: readable.unwrap_or_else(|| Arc::new(|_| true)),
            })),
        }
    }

    pub fn set_on_write(&self, hook: Option<RtuWriteHook>) {
        self.inner.lock().on_write = hook;
    }

    pub fn set_readable(&self, readable: RtuReadableFn) {
        self.inner.lock().readable = readable;
    }

    pub fn set_drop(&self, n: u32) {
        self.inner.lock().drop = n;
    }

    pub fn requests(&self) -> Vec<Vec<u32>> {
        self.inner.lock().requests.clone()
    }

    pub fn set_u32(&self, addr: u16, value: i64) {
        let w = crate::codecs::split_u32(&[value]);
        let mut inner = self.inner.lock();
        inner.words.insert(addr, w[0]);
        inner.words.insert(addr.wrapping_add(1), w[1]);
    }

    pub fn get_u32(&self, addr: u16, signed: bool) -> i64 {
        let inner = self.inner.lock();
        let lo = inner.words.get(&addr).copied().unwrap_or(0);
        let hi = inner.words.get(&addr.wrapping_add(1)).copied().unwrap_or(0);
        crate::codecs::join_u32(&[lo, hi], signed)[0]
    }

    pub fn handle(&self, frame: &[u8]) -> Option<Vec<u8>> {
        let req = self.codec.decode_request(frame).ok()?;
        let (reply, hook_call) = {
            let mut inner = self.inner.lock();
            inner.requests.push(req.clone());
            if inner.drop > 0 {
                inner.drop -= 1;
                return None;
            }
            let func = req[0] as u8;
            if func == crate::codecs::FUNC_READ_HOLDING {
                let a = req[1] as u16;
                let n = req[2] as u16;
                if !(0..n).all(|i| (inner.readable)(a.wrapping_add(i))) {
                    return Some(
                        self.codec
                            .encode_reply(&[(func | crate::codecs::EXCEPTION_FLAG) as u32, 2]),
                    );
                }
                let mut rep = Vec::with_capacity(1 + n as usize);
                rep.push(func as u32);
                for i in 0..n {
                    rep.push(inner.words.get(&a.wrapping_add(i)).copied().unwrap_or(0) as u32);
                }
                (self.codec.encode_reply(&rep), None)
            } else if func == crate::codecs::FUNC_WRITE_MULTI {
                let a = req[1] as u16;
                let n = req[2] as u16;
                let vals: Vec<u16> = req[3..].iter().map(|&v| v as u16).collect();
                for (i, &v) in vals.iter().enumerate() {
                    inner.words.insert(a.wrapping_add(i as u16), v);
                }
                let hook = inner.on_write.clone();
                (
                    self.codec.encode_reply(&[func as u32, a as u32, n as u32]),
                    hook.map(|h| (h, a, vals)),
                )
            } else if func == crate::codecs::FUNC_BYTES_AT {
                (
                    self.codec.encode_reply(&[func as u32, req[1], req[2]]),
                    None,
                )
            } else {
                (
                    self.codec
                        .encode_reply(&[(func | crate::codecs::EXCEPTION_FLAG) as u32, 1]),
                    None,
                )
            }
        };
        if let Some((hook, a, vals)) = hook_call {
            hook(a, &vals);
        }
        Some(reply)
    }

    pub fn loopback(&self) -> Arc<LoopbackTransport> {
        let this = self.clone();
        Arc::new(LoopbackTransport::new(
            Arc::new(move |bytes| this.handle(bytes)),
            3,
        ))
    }

    pub fn serve(&self, host: &str, port: u16, transport: &str) -> std::io::Result<UdpServer> {
        let this = self.clone();
        UdpServer::start(
            Arc::new(move |bytes| this.handle(bytes)),
            host,
            port,
            transport,
        )
    }
}
