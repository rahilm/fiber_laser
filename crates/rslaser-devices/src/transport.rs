//! Injectable transports shared by peripheral clients (`NetTransport`, `SerialTransport`,
//! `LoopbackTransport`, and test `UdpServer`).
//! Mirrors `rebuild/rslaser/devices/transport.py`.

use parking_lot::Mutex;
use std::io;
use std::net::{TcpStream, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::thread::JoinHandle;
use thiserror::Error;

pub const SERIAL_BAUDS: [u32; 5] = [9600, 19200, 38400, 57600, 115200];

#[derive(Debug, Error)]
pub enum TransportError {
    #[error("transport IO error: {0}")]
    Io(#[from] io::Error),
    #[error("transport operation preempted")]
    Preempted,
    #[error("transport error: {0}")]
    Message(String),
}

pub type Validator = dyn Fn(&[u8]) -> bool + Send + Sync;

/// Endpoints and retry knobs from `File/ipAdd.ini`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceSettings {
    pub card: (String, u16),
    pub zf: (String, u16),
    pub onb_zf: (String, u16),
    pub laser: (String, u16),
    pub onb_laser: (String, u16),
    pub af: (String, u16),
    pub adv_af: (String, u16),
    pub ec: (String, u16),
    pub adv_ec: (String, u16),
    pub ec3710: (String, u16),
    pub access: String,
    pub zf_timeout_ms: u32,
    pub zf_serial_timeout_ms: u32,
    pub zf_max_send: u32,
    pub zf_max_recv: u32,
    pub zf_send_interval_ms: u32,
    pub laser_timeout_ms: u32,
    pub laser_max_send: u32,
    pub laser_max_recv: u32,
    pub laser_send_interval_ms: u32,
    pub serial_timeout_ms: u32,
    pub serial_max_send: u32,
    pub serial_max_recv: u32,
    pub serial_send_interval_ms: u32,
    pub af_timeout_ms: u32,
    pub af_max_send: u32,
    pub af_max_recv: u32,
    pub af_send_interval_ms: u32,
    pub ec_timeout_ms: u32,
    pub ec_max_send: u32,
    pub ec_max_recv: u32,
    pub ec_send_interval_ms: u32,
}

impl Default for DeviceSettings {
    fn default() -> Self {
        Self {
            card: ("10.1.1.168".into(), 502),
            zf: ("10.1.1.169".into(), 502),
            onb_zf: ("10.1.1.168".into(), 999),
            laser: ("10.1.1.170".into(), 10001),
            onb_laser: ("10.1.1.168".into(), 888),
            af: ("10.1.1.168".into(), 888),
            adv_af: ("10.1.1.168".into(), 666),
            ec: ("10.1.1.168".into(), 888),
            adv_ec: ("10.1.1.168".into(), 666),
            ec3710: ("10.1.1.170".into(), 502),
            access: "udp".into(),
            zf_timeout_ms: 500,
            zf_serial_timeout_ms: 500,
            zf_max_send: 3,
            zf_max_recv: 1,
            zf_send_interval_ms: 10,
            laser_timeout_ms: 100,
            laser_max_send: 5,
            laser_max_recv: 1,
            laser_send_interval_ms: 10,
            serial_timeout_ms: 20,
            serial_max_send: 3,
            serial_max_recv: 1,
            serial_send_interval_ms: 10,
            af_timeout_ms: 500,
            af_max_send: 3,
            af_max_recv: 1,
            af_send_interval_ms: 10,
            ec_timeout_ms: 500,
            ec_max_send: 3,
            ec_max_recv: 1,
            ec_send_interval_ms: 10,
        }
    }
}

impl DeviceSettings {
    pub fn from_ini(path: impl AsRef<std::path::Path>) -> io::Result<Self> {
        let bytes = std::fs::read(path)?;
        let raw = String::from_utf8_lossy(&bytes);
        let mut vals = std::collections::BTreeMap::<String, String>::new();
        for line in raw.lines() {
            if !line.trim_start().starts_with(';')
                && let Some((k, v)) = line.split_once('=')
            {
                vals.insert(k.trim().to_string(), v.trim().to_string());
            }
        }
        let mut s = Self::default();
        let ep = |name: &str, cur: (String, u16)| -> (String, u16) {
            let ip = vals.get(&format!("{name}IP")).cloned().unwrap_or(cur.0);
            let port = vals
                .get(&format!("{name}Port"))
                .and_then(|v| v.parse().ok())
                .unwrap_or(cur.1);
            (ip, port)
        };
        s.card = ep("Card", s.card);
        s.zf = ep("ZF", s.zf);
        s.onb_zf = ep("OnBZF", s.onb_zf);
        s.laser = ep("Laser", s.laser);
        s.onb_laser = ep("OnBLaser", s.onb_laser);
        s.af = ep("AF", s.af);
        s.adv_af = ep("AdvAF", s.adv_af);
        s.ec = ep("EC", s.ec);
        s.adv_ec = ep("AdvEC", s.adv_ec);
        s.ec3710 = ep("EC3710", s.ec3710);
        if vals.get("AccessType").map(String::as_str) == Some("0") {
            s.access = "tcp".into();
        }
        let parse_u32 = |key: &str, cur: u32| -> u32 {
            vals.get(key).and_then(|v| v.parse().ok()).unwrap_or(cur)
        };
        s.zf_timeout_ms = parse_u32("ZFTimeout", s.zf_timeout_ms);
        s.zf_serial_timeout_ms = parse_u32("ZFSerialTimeout", s.zf_serial_timeout_ms);
        s.zf_max_send = parse_u32("ZFMaxSendTime", s.zf_max_send);
        s.zf_max_recv = parse_u32("ZFMaxRecvTime", s.zf_max_recv);
        s.zf_send_interval_ms = parse_u32("ZFSendInterval", s.zf_send_interval_ms);
        s.laser_timeout_ms = parse_u32("LaserTimeout", s.laser_timeout_ms);
        s.laser_max_send = parse_u32("LaserMaxSendTime", s.laser_max_send);
        s.laser_max_recv = parse_u32("LaserMaxRecvTime", s.laser_max_recv);
        s.laser_send_interval_ms = parse_u32("LaserSendInterval", s.laser_send_interval_ms);
        s.serial_timeout_ms = parse_u32("SerialTimeout", s.serial_timeout_ms);
        s.serial_max_send = parse_u32("SerialMaxSendTime", s.serial_max_send);
        s.serial_max_recv = parse_u32("SerialMaxRecvTime", s.serial_max_recv);
        s.serial_send_interval_ms = parse_u32("SerialSendInterval", s.serial_send_interval_ms);
        s.af_timeout_ms = parse_u32("AFTimeout", s.af_timeout_ms);
        s.af_max_send = parse_u32("AFMaxSendTime", s.af_max_send);
        s.af_max_recv = parse_u32("AFMaxRecvTime", s.af_max_recv);
        s.af_send_interval_ms = parse_u32("AFSendInterval", s.af_send_interval_ms);
        s.ec_timeout_ms = parse_u32("ECTimeout", s.ec_timeout_ms);
        s.ec_max_send = parse_u32("ECMaxSendTime", s.ec_max_send);
        s.ec_max_recv = parse_u32("ECMaxRecvTime", s.ec_max_recv);
        s.ec_send_interval_ms = parse_u32("ECSendInterval", s.ec_send_interval_ms);
        Ok(s)
    }
}

/// Injectable peripheral byte transport.
pub trait Transport: Send + Sync {
    fn open(&self) -> Result<(), TransportError> {
        Ok(())
    }
    fn close(&self) {}
    fn send_only(&self, data: &[u8]) -> Result<(), TransportError>;
    fn exchange(
        &self,
        data: &[u8],
        expect_len: Option<usize>,
        validator: Option<&Validator>,
        delay_ms: u32,
    ) -> Option<Vec<u8>>;
}

enum NetSock {
    Udp(UdpSocket),
    Tcp(TcpStream),
}

pub struct NetTransport {
    pub host: String,
    pub port: u16,
    pub access: String,
    pub timeout_ms: u32,
    pub max_send: u32,
    pub max_recv: u32,
    pub interval_ms: u32,
    sock: Mutex<Option<NetSock>>,
}

impl NetTransport {
    pub fn new(
        host: impl Into<String>,
        port: u16,
        access: impl Into<String>,
        timeout_ms: u32,
        max_send: u32,
        max_recv: u32,
        interval_ms: u32,
    ) -> Self {
        Self {
            host: host.into(),
            port,
            access: access.into(),
            timeout_ms,
            max_send,
            max_recv,
            interval_ms,
            sock: Mutex::new(None),
        }
    }

    pub fn recv_only(&self) -> Option<Vec<u8>> {
        if self.open().is_err() {
            return None;
        }
        self.recv_once()
    }

    fn drain_one(&self) {
        if self.access != "udp" {
            return;
        }
        let guard = self.sock.lock();
        if let Some(NetSock::Udp(u)) = guard.as_ref() {
            let _ = u.set_nonblocking(true);
            let mut buf = [0u8; 4096];
            let _ = u.recv(&mut buf);
            let _ = u.set_nonblocking(false);
            let _ = u.set_read_timeout(Some(std::time::Duration::from_millis(
                self.timeout_ms.max(1) as u64,
            )));
        }
    }

    fn recv_once(&self) -> Option<Vec<u8>> {
        use std::io::Read;
        let mut guard = self.sock.lock();
        let mut buf = [0u8; 4096];
        match guard.as_mut()? {
            NetSock::Udp(u) => {
                let n = u.recv(&mut buf).ok()?;
                Some(buf[..n].to_vec())
            }
            NetSock::Tcp(t) => {
                let n = t.read(&mut buf).ok()?;
                if n == 0 {
                    None
                } else {
                    Some(buf[..n].to_vec())
                }
            }
        }
    }
}

impl Transport for NetTransport {
    fn open(&self) -> Result<(), TransportError> {
        use std::net::ToSocketAddrs;
        let mut guard = self.sock.lock();
        if guard.is_some() {
            return Ok(());
        }
        let timeout = std::time::Duration::from_millis(self.timeout_ms.max(1) as u64);
        if self.access == "tcp" {
            let addr = (self.host.as_str(), self.port)
                .to_socket_addrs()?
                .next()
                .ok_or_else(|| TransportError::Message("cannot resolve address".into()))?;
            let t = TcpStream::connect_timeout(&addr, timeout)?;
            let _ = t.set_read_timeout(Some(timeout));
            let _ = t.set_write_timeout(Some(timeout));
            let _ = t.set_nodelay(true);
            *guard = Some(NetSock::Tcp(t));
        } else {
            let u = UdpSocket::bind("0.0.0.0:0")?;
            let _ = u.set_read_timeout(Some(timeout));
            let _ = u.set_write_timeout(Some(timeout));
            *guard = Some(NetSock::Udp(u));
        }
        Ok(())
    }

    fn close(&self) {
        *self.sock.lock() = None;
    }

    fn send_only(&self, data: &[u8]) -> Result<(), TransportError> {
        use std::io::Write;
        self.open()?;
        let mut guard = self.sock.lock();
        match guard.as_mut() {
            Some(NetSock::Udp(u)) => {
                u.send_to(data, (self.host.as_str(), self.port))?;
                Ok(())
            }
            Some(NetSock::Tcp(t)) => {
                t.write_all(data)?;
                Ok(())
            }
            None => Err(TransportError::Message("transport closed".into())),
        }
    }

    fn exchange(
        &self,
        data: &[u8],
        _expect_len: Option<usize>,
        validator: Option<&Validator>,
        delay_ms: u32,
    ) -> Option<Vec<u8>> {
        if self.open().is_err() {
            return None;
        }
        self.drain_one();
        let sends = self.max_send.max(1);
        let recvs = self.max_recv.max(1);
        for _ in 0..sends {
            if self.send_only(data).is_err() {
                return None;
            }
            if delay_ms > 0 {
                std::thread::sleep(std::time::Duration::from_millis(delay_ms as u64));
            }
            for _ in 0..recvs {
                if let Some(rx) = self.recv_once()
                    && validator.is_none_or(|v| v(&rx))
                {
                    return Some(rx);
                }
            }
            if self.interval_ms > 0 {
                std::thread::sleep(std::time::Duration::from_millis(self.interval_ms as u64));
            }
        }
        None
    }
}

/// Pure-Rust `serialport` transport (8N1, 20ms inter-byte loop, purge before write).
pub struct SerialTransport {
    pub port_name: String,
    pub baud: u32,
    pub timeout_ms: u32,
    pub max_send: u32,
    pub interval_ms: u32,
    pub no_reply: bool,
    port: Mutex<Option<Box<dyn serialport::SerialPort>>>,
}

impl SerialTransport {
    pub fn new(
        port_name: impl Into<String>,
        baud_index: usize,
        timeout_ms: u32,
        max_send: u32,
        interval_ms: u32,
        no_reply: bool,
    ) -> Self {
        let baud = SERIAL_BAUDS
            .get(baud_index)
            .copied()
            .unwrap_or(SERIAL_BAUDS[0]);
        Self {
            port_name: port_name.into(),
            baud,
            timeout_ms,
            max_send,
            interval_ms,
            no_reply,
            port: Mutex::new(None),
        }
    }

    /// Write `data` in chunks of at most `max_chunk` bytes, aborting immediately with
    /// [`TransportError::Preempted`] whenever `preempt` triggers or advances epoch.
    pub fn write_preemptible(
        &self,
        data: &[u8],
        max_chunk: usize,
        preempt: &rslaser_hal::PreemptSignal,
    ) -> Result<usize, TransportError> {
        use std::io::Write;
        self.open()?;
        let start_epoch = preempt.epoch();
        let chunk_sz = max_chunk.max(1);
        let mut written = 0usize;
        for chunk in data.chunks(chunk_sz) {
            if preempt.is_preempted(start_epoch) {
                return Err(TransportError::Preempted);
            }
            let mut guard = self.port.lock();
            let port = guard
                .as_mut()
                .ok_or_else(|| TransportError::Message("serial port closed".into()))?;
            port.write_all(chunk)?;
            written += chunk.len();
        }
        Ok(written)
    }

    /// Write urgent halt bytes without checking any preemption signal.
    pub fn write_priority_halt(&self, data: &[u8]) -> Result<(), TransportError> {
        use std::io::Write;
        self.open()?;
        let mut guard = self.port.lock();
        let port = guard
            .as_mut()
            .ok_or_else(|| TransportError::Message("serial port closed".into()))?;
        port.write_all(data)?;
        port.flush()?;
        Ok(())
    }
}

impl Transport for SerialTransport {
    fn open(&self) -> Result<(), TransportError> {
        let mut guard = self.port.lock();
        if guard.is_some() {
            return Ok(());
        }
        let p = serialport::new(&self.port_name, self.baud)
            .data_bits(serialport::DataBits::Eight)
            .parity(serialport::Parity::None)
            .stop_bits(serialport::StopBits::One)
            .flow_control(serialport::FlowControl::None)
            .timeout(std::time::Duration::from_millis(
                self.timeout_ms.max(1) as u64
            ))
            .open()
            .map_err(|e| TransportError::Message(e.to_string()))?;
        *guard = Some(p);
        Ok(())
    }

    fn close(&self) {
        *self.port.lock() = None;
    }

    fn send_only(&self, data: &[u8]) -> Result<(), TransportError> {
        use std::io::Write;
        self.open()?;
        let mut guard = self.port.lock();
        let port = guard
            .as_mut()
            .ok_or_else(|| TransportError::Message("serial port closed".into()))?;
        let _ = port.clear(serialport::ClearBuffer::Input);
        port.write_all(data)?;
        Ok(())
    }

    fn exchange(
        &self,
        data: &[u8],
        expect_len: Option<usize>,
        validator: Option<&Validator>,
        delay_ms: u32,
    ) -> Option<Vec<u8>> {
        use std::io::Read;
        let target = expect_len.unwrap_or(256);
        let inter_byte = std::time::Duration::from_millis(self.timeout_ms.max(1) as u64);
        let total_budget = inter_byte * 10;
        for _ in 0..self.max_send.max(1) {
            if self.send_only(data).is_err() {
                return None;
            }
            if self.no_reply {
                return Some(Vec::new());
            }
            if delay_ms > 0 {
                std::thread::sleep(std::time::Duration::from_millis(delay_ms as u64));
            }
            let mut rx = Vec::with_capacity(target);
            let start = std::time::Instant::now();
            let mut last_rx = start;
            let mut tmp = [0u8; 256];
            loop {
                let mut guard = self.port.lock();
                let Some(port) = guard.as_mut() else {
                    return None;
                };
                let want = (target.saturating_sub(rx.len())).clamp(1, tmp.len());
                match port.read(&mut tmp[..want]) {
                    Ok(n) if n > 0 => {
                        rx.extend_from_slice(&tmp[..n]);
                        last_rx = std::time::Instant::now();
                        if rx.len() >= target {
                            break;
                        }
                    }
                    Ok(_) => {
                        if (!rx.is_empty() && last_rx.elapsed() >= inter_byte)
                            || start.elapsed() >= total_budget
                        {
                            break;
                        }
                    }
                    Err(ref e) if e.kind() == io::ErrorKind::TimedOut => {
                        if (!rx.is_empty() && last_rx.elapsed() >= inter_byte)
                            || start.elapsed() >= total_budget
                        {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            if !rx.is_empty() && validator.is_none_or(|v| v(&rx)) {
                return Some(rx);
            }
            if self.interval_ms > 0 {
                std::thread::sleep(std::time::Duration::from_millis(self.interval_ms as u64));
            }
        }
        None
    }
}

pub type LoopbackHandler = Arc<dyn Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync>;

/// In-process transport for deterministic device tests.
pub struct LoopbackTransport {
    handler: LoopbackHandler,
    pub max_send: u32,
    sent: Mutex<Vec<Vec<u8>>>,
}

impl LoopbackTransport {
    pub fn new(handler: LoopbackHandler, max_send: u32) -> Self {
        Self {
            handler,
            max_send: max_send.max(1),
            sent: Mutex::new(Vec::new()),
        }
    }

    pub fn sent(&self) -> Vec<Vec<u8>> {
        self.sent.lock().clone()
    }
}

impl Transport for LoopbackTransport {
    fn send_only(&self, data: &[u8]) -> Result<(), TransportError> {
        self.sent.lock().push(data.to_vec());
        let _ = (self.handler)(data);
        Ok(())
    }

    fn exchange(
        &self,
        data: &[u8],
        _expect_len: Option<usize>,
        validator: Option<&Validator>,
        _delay_ms: u32,
    ) -> Option<Vec<u8>> {
        for _ in 0..self.max_send {
            self.sent.lock().push(data.to_vec());
            if let Some(rx) = (self.handler)(data)
                && validator.is_none_or(|v| v(&rx))
            {
                return Some(rx);
            }
        }
        None
    }
}

/// Threaded UDP/TCP test server around a byte handler.
pub struct UdpServer {
    pub host: String,
    pub port: u16,
    pub transport: String,
    #[allow(dead_code)]
    handler: LoopbackHandler,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl UdpServer {
    pub fn start(
        handler: LoopbackHandler,
        host: impl Into<String>,
        port: u16,
        transport: impl Into<String>,
    ) -> io::Result<Self> {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::atomic::Ordering;
        let host = host.into();
        let transport = transport.into();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_t = Arc::clone(&stop);
        let h_t = Arc::clone(&handler);
        let (actual_port, thread) = if transport == "tcp" {
            let listener = TcpListener::bind((host.as_str(), port))?;
            let actual_port = listener.local_addr()?.port();
            listener.set_nonblocking(true)?;
            let th = std::thread::Builder::new()
                .name("dev-sim-tcp".into())
                .spawn(move || {
                    while !stop_t.load(Ordering::SeqCst) {
                        match listener.accept() {
                            Ok((mut stream, _)) => {
                                let _ = stream.set_nonblocking(false);
                                let _ = stream
                                    .set_read_timeout(Some(std::time::Duration::from_millis(50)));
                                let st = Arc::clone(&stop_t);
                                let h_c = Arc::clone(&h_t);
                                let _ = std::thread::spawn(move || {
                                    let mut buf = [0u8; 4096];
                                    while !st.load(Ordering::SeqCst) {
                                        match stream.read(&mut buf) {
                                            Ok(0) => break,
                                            Ok(n) => {
                                                if let Some(out) = h_c(&buf[..n])
                                                    && stream.write_all(&out).is_err()
                                                {
                                                    break;
                                                }
                                            }
                                            Err(ref e)
                                                if e.kind() == io::ErrorKind::WouldBlock
                                                    || e.kind() == io::ErrorKind::TimedOut =>
                                            {
                                                continue;
                                            }
                                            Err(_) => break,
                                        }
                                    }
                                });
                            }
                            Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                                std::thread::sleep(std::time::Duration::from_millis(10));
                            }
                            Err(_) => break,
                        }
                    }
                })?;
            (actual_port, th)
        } else {
            let sock = UdpSocket::bind((host.as_str(), port))?;
            let actual_port = sock.local_addr()?.port();
            sock.set_read_timeout(Some(std::time::Duration::from_millis(50)))?;
            let th = std::thread::Builder::new()
                .name("dev-sim-udp".into())
                .spawn(move || {
                    let mut buf = [0u8; 4096];
                    while !stop_t.load(Ordering::SeqCst) {
                        match sock.recv_from(&mut buf) {
                            Ok((n, peer)) => {
                                if let Some(out) = h_t(&buf[..n]) {
                                    let _ = sock.send_to(&out, peer);
                                }
                            }
                            Err(ref e)
                                if e.kind() == io::ErrorKind::WouldBlock
                                    || e.kind() == io::ErrorKind::TimedOut =>
                            {
                                continue;
                            }
                            Err(_) => break,
                        }
                    }
                })?;
            (actual_port, th)
        };
        Ok(Self {
            host,
            port: actual_port,
            transport,
            handler,
            stop,
            thread: Some(thread),
        })
    }

    pub fn address(&self) -> (&str, u16) {
        (&self.host, self.port)
    }

    pub fn stop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for UdpServer {
    fn drop(&mut self) {
        self.stop();
    }
}
