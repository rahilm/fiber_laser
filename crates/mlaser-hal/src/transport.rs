//! Transport traits, preemption signaling, real OS transports, deterministic simulators,
//! and the [`SealedTransport`] ownership wrapper.

use crate::clock::{Clock, SystemClock};
use crate::endpoint::{EndpointLockGuard, EndpointUri, SerialFlow, SerialParity};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use thiserror::Error;

/// Unified error type across transports, endpoints, compilers, drivers, and auxiliary devices.
#[derive(Debug, Error)]
pub enum HalError {
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("operation timed out")]
    Timeout,
    #[error("transport is closed")]
    Closed,
    #[error("link is down: {0}")]
    LinkDown(String),
    #[error("operation preempted by halt signal")]
    Preempted,
    #[error("invalid endpoint URI: {0}")]
    InvalidUri(String),
    #[error("endpoint {lock_key} is already locked at {path}")]
    EndpointLocked {
        path: PathBuf,
        lock_key: String,
        owner: Option<String>,
    },
    #[error("unsupported operation: {0}")]
    Unsupported(String),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("safety refused: {0}")]
    SafetyRefused(String),
    #[error("compiled artifact type mismatch: expected {expected}, got {actual}")]
    ArtifactTypeMismatch {
        expected: &'static str,
        actual: &'static str,
    },
    #[error("configuration error: {0}")]
    Config(String),
    #[error("device error: {0}")]
    Device(String),
    #[error("{0}")]
    Other(String),
}

impl HalError {
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::Timeout | Self::LinkDown(_))
    }
}

/// Duplex and preemption topology of a physical or virtual communication channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DuplexKind {
    /// Separate halt and stream channels (e.g., UDP, dual-TCP, USB Cmd+Data endpoints).
    #[default]
    FullDuplexDualChannel,
    /// Shared single port requiring chunked preemptible writes before priority halt.
    HalfDuplexSinglePort,
    /// Strict synchronous request/response bus (e.g., RS-485 Modbus RTU).
    RequestResponse,
    /// Deterministic in-memory simulated channel.
    Sim,
}

/// Counters tracked across any HAL transport link.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct LinkStats {
    pub tx_bytes: u64,
    pub rx_bytes: u64,
    pub tx_frames: u64,
    pub rx_frames: u64,
    pub dropped_frames: u64,
    pub errors: u64,
    pub preemptions: u64,
    pub last_rx_s: f64,
    pub last_tx_s: f64,
}

/// Lock-free atomic preemption signal shared between `SafetySupervisor` and active workers.
///
/// Triggering bumps `epoch` monotonically and latches `preempted = true`.
/// Clearing for an operator reset lowers `preempted` without resetting `epoch`, ensuring any
/// worker that started under an older epoch still observes preemption and exits cleanly.
#[derive(Debug, Default)]
pub struct PreemptSignal {
    epoch: AtomicU64,
    preempted: AtomicBool,
}

impl PreemptSignal {
    pub fn new() -> Self {
        Self {
            epoch: AtomicU64::new(0),
            preempted: AtomicBool::new(false),
        }
    }

    /// Trigger preemption, returning the newly incremented epoch.
    pub fn trigger(&self) -> u64 {
        self.preempted.store(true, Ordering::Release);
        self.epoch.fetch_add(1, Ordering::AcqRel) + 1
    }

    /// Current preemption epoch.
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// True if currently latched or if `trigger()` fired since `start_epoch`.
    pub fn is_preempted(&self, start_epoch: u64) -> bool {
        self.preempted.load(Ordering::Acquire) || self.epoch.load(Ordering::Acquire) != start_epoch
    }

    /// Clear the latched flag after explicit operator recovery (epoch remains monotonic).
    pub fn clear_for_operator(&self) {
        self.preempted.store(false, Ordering::Release);
    }
}

/// Packet/datagram transport (UDP, Ruida framed UDP, MCC100 datagram channel, or sim).
pub trait DatagramTransport: Send {
    fn send(&mut self, data: &[u8]) -> Result<(), HalError>;
    fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, HalError>;
    fn drain(&mut self);
    fn close(&mut self);
    fn stats(&self) -> LinkStats {
        LinkStats::default()
    }
    fn is_open(&self) -> bool {
        true
    }
}

/// Live OS UDP datagram transport.
pub struct UdpDatagramTransport {
    sock: Option<UdpSocket>,
    peer: SocketAddr,
    clock: Arc<dyn Clock>,
    stats: LinkStats,
}

impl UdpDatagramTransport {
    pub fn open(host: &str, port: u16, local_port: Option<u16>) -> Result<Self, HalError> {
        Self::open_with_clock(host, port, local_port, Arc::new(SystemClock::new()))
    }

    pub fn open_with_clock(
        host: &str,
        port: u16,
        local_port: Option<u16>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, HalError> {
        let peer = resolve_first_addr(host, port)?;
        let bind_addr = match (peer, local_port) {
            (SocketAddr::V4(_), Some(lp)) => format!("0.0.0.0:{lp}"),
            (SocketAddr::V4(_), None) => "0.0.0.0:0".to_string(),
            (SocketAddr::V6(_), Some(lp)) => format!("[::]:{lp}"),
            (SocketAddr::V6(_), None) => "[::]:0".to_string(),
        };
        let sock = UdpSocket::bind(&bind_addr)?;
        sock.set_read_timeout(Some(Duration::from_millis(50)))?;
        sock.set_write_timeout(Some(Duration::from_millis(500)))?;
        Ok(Self {
            sock: Some(sock),
            peer,
            clock,
            stats: LinkStats::default(),
        })
    }

    pub fn local_addr(&self) -> Result<SocketAddr, HalError> {
        let sock = self.sock.as_ref().ok_or(HalError::Closed)?;
        Ok(sock.local_addr()?)
    }

    pub fn peer_addr(&self) -> SocketAddr {
        self.peer
    }
}

impl DatagramTransport for UdpDatagramTransport {
    fn send(&mut self, data: &[u8]) -> Result<(), HalError> {
        let sock = self.sock.as_ref().ok_or(HalError::Closed)?;
        match sock.send_to(data, self.peer) {
            Ok(n) => {
                self.stats.tx_bytes += n as u64;
                self.stats.tx_frames += 1;
                self.stats.last_tx_s = self.clock.monotonic();
                Ok(())
            }
            Err(e) => {
                self.stats.errors += 1;
                Err(HalError::Io(e))
            }
        }
    }

    fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, HalError> {
        let sock = self.sock.as_ref().ok_or(HalError::Closed)?;
        sock.set_read_timeout(Some(timeout.max(Duration::from_millis(1))))?;
        let mut buf = [0u8; 4096];
        match sock.recv_from(&mut buf) {
            Ok((n, _)) => {
                self.stats.rx_bytes += n as u64;
                self.stats.rx_frames += 1;
                self.stats.last_rx_s = self.clock.monotonic();
                Ok(Some(buf[..n].to_vec()))
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                Ok(None)
            }
            Err(e) => {
                self.stats.errors += 1;
                Err(HalError::Io(e))
            }
        }
    }

    fn drain(&mut self) {
        let Some(sock) = self.sock.as_ref() else {
            return;
        };
        let _ = sock.set_read_timeout(Some(Duration::from_millis(1)));
        let _ = sock.set_nonblocking(true);
        let mut buf = [0u8; 4096];
        for _ in 0..256 {
            match sock.recv_from(&mut buf) {
                Ok((n, _)) => {
                    self.stats.rx_bytes += n as u64;
                    self.stats.rx_frames += 1;
                }
                Err(_) => break,
            }
        }
        let _ = sock.set_nonblocking(false);
    }

    fn close(&mut self) {
        self.sock = None;
    }

    fn stats(&self) -> LinkStats {
        self.stats
    }

    fn is_open(&self) -> bool {
        self.sock.is_some()
    }
}

struct QueuedDatagram {
    deliver_at_s: f64,
    payload: Vec<u8>,
}

struct SimDatagramShared {
    link_down: bool,
    closed: bool,
    loss_every_n: Option<u64>,
    latency_s: f64,
    tx_attempt: u64,
    host_to_dev: VecDeque<QueuedDatagram>,
    dev_to_host: VecDeque<QueuedDatagram>,
    stats_host: LinkStats,
    stats_dev: LinkStats,
}

/// Deterministic fault-injecting datagram transport driven by an injectable [`Clock`].
#[derive(Clone)]
pub struct SimDatagramTransport {
    shared: Arc<Mutex<SimDatagramShared>>,
    clock: Arc<dyn Clock>,
    is_host: bool,
}

impl SimDatagramTransport {
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        let (host, _dev) = Self::new_pair(clock);
        host
    }

    pub fn new_pair(clock: Arc<dyn Clock>) -> (Self, Self) {
        let shared = Arc::new(Mutex::new(SimDatagramShared {
            link_down: false,
            closed: false,
            loss_every_n: None,
            latency_s: 0.0,
            tx_attempt: 0,
            host_to_dev: VecDeque::new(),
            dev_to_host: VecDeque::new(),
            stats_host: LinkStats::default(),
            stats_dev: LinkStats::default(),
        }));
        (
            Self {
                shared: Arc::clone(&shared),
                clock: Arc::clone(&clock),
                is_host: true,
            },
            Self {
                shared,
                clock,
                is_host: false,
            },
        )
    }

    pub fn set_link_down(&self, down: bool) {
        self.shared.lock().link_down = down;
    }

    pub fn set_loss_every_n(&self, n: Option<u64>) {
        self.shared.lock().loss_every_n = n.filter(|&v| v > 0);
    }

    pub fn set_latency_s(&self, latency_s: f64) {
        self.shared.lock().latency_s = latency_s.max(0.0);
    }

    /// Inject a datagram directly into this endpoint's receive queue.
    pub fn inject_rx(&self, data: Vec<u8>) {
        let mut s = self.shared.lock();
        let deliver_at_s = self.clock.monotonic() + s.latency_s;
        let q = if self.is_host {
            &mut s.dev_to_host
        } else {
            &mut s.host_to_dev
        };
        q.push_back(QueuedDatagram {
            deliver_at_s,
            payload: data,
        });
    }

    /// Drain all datagrams sent by this endpoint (regardless of simulated latency).
    pub fn drain_tx(&self) -> Vec<Vec<u8>> {
        let mut s = self.shared.lock();
        let q = if self.is_host {
            &mut s.host_to_dev
        } else {
            &mut s.dev_to_host
        };
        q.drain(..).map(|d| d.payload).collect()
    }
}

impl DatagramTransport for SimDatagramTransport {
    fn send(&mut self, data: &[u8]) -> Result<(), HalError> {
        let mut s = self.shared.lock();
        if s.closed {
            return Err(HalError::Closed);
        }
        if s.link_down {
            let st = if self.is_host {
                &mut s.stats_host
            } else {
                &mut s.stats_dev
            };
            st.errors += 1;
            return Err(HalError::LinkDown("simulated datagram link down".into()));
        }

        s.tx_attempt += 1;
        let attempt = s.tx_attempt;
        let now = self.clock.monotonic();
        let dropped = s.loss_every_n.is_some_and(|n| attempt.is_multiple_of(n));
        if dropped {
            let st = if self.is_host {
                &mut s.stats_host
            } else {
                &mut s.stats_dev
            };
            st.dropped_frames += 1;
            return Ok(());
        }

        let deliver_at_s = now + s.latency_s;
        if self.is_host {
            s.stats_host.tx_bytes += data.len() as u64;
            s.stats_host.tx_frames += 1;
            s.stats_host.last_tx_s = now;
            s.host_to_dev.push_back(QueuedDatagram {
                deliver_at_s,
                payload: data.to_vec(),
            });
        } else {
            s.stats_dev.tx_bytes += data.len() as u64;
            s.stats_dev.tx_frames += 1;
            s.stats_dev.last_tx_s = now;
            s.dev_to_host.push_back(QueuedDatagram {
                deliver_at_s,
                payload: data.to_vec(),
            });
        }
        Ok(())
    }

    fn recv(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>, HalError> {
        let timeout_s = timeout.as_secs_f64().max(0.0);
        let start_sim = self.clock.monotonic();
        let deadline_sim = start_sim + timeout_s;
        let deadline_wall = Instant::now() + timeout;

        loop {
            let wait_s = {
                let mut s = self.shared.lock();
                if s.closed {
                    return Err(HalError::Closed);
                }
                if s.link_down {
                    let st = if self.is_host {
                        &mut s.stats_host
                    } else {
                        &mut s.stats_dev
                    };
                    st.errors += 1;
                    return Err(HalError::LinkDown("simulated datagram link down".into()));
                }

                let now = self.clock.monotonic();
                let ready = {
                    let q = if self.is_host {
                        &s.dev_to_host
                    } else {
                        &s.host_to_dev
                    };
                    q.front().map(|d| d.deliver_at_s)
                };

                if let Some(deliver_at) = ready {
                    if deliver_at <= now + 1e-12 {
                        let pkt = if self.is_host {
                            s.dev_to_host.pop_front()
                        } else {
                            s.host_to_dev.pop_front()
                        }
                        .expect("front existed");
                        let st = if self.is_host {
                            &mut s.stats_host
                        } else {
                            &mut s.stats_dev
                        };
                        st.rx_bytes += pkt.payload.len() as u64;
                        st.rx_frames += 1;
                        st.last_rx_s = now;
                        return Ok(Some(pkt.payload));
                    }
                    let remaining = (deadline_sim - now).max(0.0);
                    let needed = (deliver_at - now).max(0.0);
                    if self.clock.is_virtual() {
                        if needed <= remaining + 1e-12 {
                            Some(needed)
                        } else {
                            None
                        }
                    } else if Instant::now() < deadline_wall {
                        Some(needed.min(0.002))
                    } else {
                        None
                    }
                } else if self.clock.is_virtual() || Instant::now() >= deadline_wall {
                    None
                } else {
                    Some(0.001)
                }
            };

            match wait_s {
                Some(dt) if dt > 0.0 => self.clock.sleep(dt),
                _ => {
                    if self.clock.is_virtual() {
                        let left = (deadline_sim - self.clock.monotonic()).max(0.0);
                        if left > 0.0 {
                            self.clock.sleep(left);
                        }
                    }
                    return Ok(None);
                }
            }
        }
    }

    fn drain(&mut self) {
        let mut s = self.shared.lock();
        if self.is_host {
            s.dev_to_host.clear();
        } else {
            s.host_to_dev.clear();
        }
    }

    fn close(&mut self) {
        self.shared.lock().closed = true;
    }

    fn stats(&self) -> LinkStats {
        let s = self.shared.lock();
        if self.is_host {
            s.stats_host
        } else {
            s.stats_dev
        }
    }

    fn is_open(&self) -> bool {
        !self.shared.lock().closed
    }
}

/// Byte-stream transport (TCP, USB-CDC/RS-232 serial, or deterministic in-memory pipe).
pub trait StreamTransport: Send {
    fn duplex_kind(&self) -> DuplexKind;

    /// Write `data` in chunks of at most `max_chunk` bytes, aborting immediately with
    /// [`HalError::Preempted`] whenever `preempt.is_preempted(start_epoch)` becomes true.
    fn write_preemptible(
        &mut self,
        data: &[u8],
        max_chunk: usize,
        preempt: &PreemptSignal,
    ) -> Result<usize, HalError>;

    /// Write high-priority halt bytes without checking [`PreemptSignal`].
    fn write_priority_halt(&mut self, data: &[u8]) -> Result<(), HalError>;

    /// Read up to `buf.len()` bytes before `timeout`, returning `0` on timeout.
    fn read_some(&mut self, buf: &mut [u8], timeout: Duration) -> Result<usize, HalError>;

    /// Read a `\n`-terminated line up to `max_bytes` before `timeout`, returning `Ok(None)` on timeout.
    fn read_line_bounded(
        &mut self,
        max_bytes: usize,
        timeout: Duration,
    ) -> Result<Option<Vec<u8>>, HalError>;

    fn flush_output(&mut self) -> Result<(), HalError>;
    fn purge_input(&mut self) -> Result<(), HalError>;
    fn close(&mut self);

    fn stats(&self) -> LinkStats {
        LinkStats::default()
    }

    fn is_open(&self) -> bool {
        true
    }
}

/// Live TCP byte-stream transport with buffered bounded line reading.
pub struct TcpStreamTransport {
    stream: Option<TcpStream>,
    rx_buf: VecDeque<u8>,
    clock: Arc<dyn Clock>,
    stats: LinkStats,
}

impl TcpStreamTransport {
    pub fn open(host: &str, port: u16, connect_timeout: Duration) -> Result<Self, HalError> {
        Self::open_with_clock(host, port, connect_timeout, Arc::new(SystemClock::new()))
    }

    pub fn open_with_clock(
        host: &str,
        port: u16,
        connect_timeout: Duration,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, HalError> {
        let addr = resolve_first_addr(host, port)?;
        let stream = TcpStream::connect_timeout(&addr, connect_timeout)?;
        let _ = stream.set_nodelay(true);
        stream.set_write_timeout(Some(Duration::from_millis(500)))?;
        stream.set_read_timeout(Some(Duration::from_millis(50)))?;
        Ok(Self {
            stream: Some(stream),
            rx_buf: VecDeque::new(),
            clock,
            stats: LinkStats::default(),
        })
    }
}

impl StreamTransport for TcpStreamTransport {
    fn duplex_kind(&self) -> DuplexKind {
        DuplexKind::HalfDuplexSinglePort
    }

    fn write_preemptible(
        &mut self,
        data: &[u8],
        max_chunk: usize,
        preempt: &PreemptSignal,
    ) -> Result<usize, HalError> {
        let stream = self.stream.as_mut().ok_or(HalError::Closed)?;
        let start_epoch = preempt.epoch();
        let chunk_sz = max_chunk.max(1);
        let mut written = 0usize;
        for chunk in data.chunks(chunk_sz) {
            if preempt.is_preempted(start_epoch) {
                self.stats.preemptions += 1;
                return Err(HalError::Preempted);
            }
            if let Err(e) = stream.write_all(chunk) {
                self.stats.errors += 1;
                return Err(HalError::Io(e));
            }
            written += chunk.len();
            self.stats.tx_bytes += chunk.len() as u64;
            self.stats.tx_frames += 1;
            self.stats.last_tx_s = self.clock.monotonic();
        }
        Ok(written)
    }

    fn write_priority_halt(&mut self, data: &[u8]) -> Result<(), HalError> {
        let stream = self.stream.as_mut().ok_or(HalError::Closed)?;
        stream.write_all(data)?;
        stream.flush()?;
        self.stats.tx_bytes += data.len() as u64;
        self.stats.tx_frames += 1;
        self.stats.last_tx_s = self.clock.monotonic();
        Ok(())
    }

    fn read_some(&mut self, buf: &mut [u8], timeout: Duration) -> Result<usize, HalError> {
        if !self.rx_buf.is_empty() {
            let n = buf.len().min(self.rx_buf.len());
            for slot in &mut buf[..n] {
                *slot = self.rx_buf.pop_front().expect("len checked");
            }
            return Ok(n);
        }
        let stream = self.stream.as_mut().ok_or(HalError::Closed)?;
        stream.set_read_timeout(Some(timeout.max(Duration::from_millis(1))))?;
        match stream.read(buf) {
            Ok(0) => Err(HalError::LinkDown("tcp peer closed connection".into())),
            Ok(n) => {
                self.stats.rx_bytes += n as u64;
                self.stats.last_rx_s = self.clock.monotonic();
                Ok(n)
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                Ok(0)
            }
            Err(e) => {
                self.stats.errors += 1;
                Err(HalError::Io(e))
            }
        }
    }

    fn read_line_bounded(
        &mut self,
        max_bytes: usize,
        timeout: Duration,
    ) -> Result<Option<Vec<u8>>, HalError> {
        let cap = max_bytes.max(1);
        let deadline = Instant::now() + timeout;
        let mut line = Vec::new();
        loop {
            while let Some(b) = self.rx_buf.pop_front() {
                line.push(b);
                if b == b'\n' || line.len() >= cap {
                    self.stats.rx_frames += 1;
                    return Ok(Some(line));
                }
            }
            let now = Instant::now();
            if now >= deadline {
                return if line.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(line))
                };
            }
            let rem = (deadline - now).max(Duration::from_millis(1));
            let mut tmp = [0u8; 256];
            let n = self.read_some(&mut tmp, rem)?;
            if n == 0 {
                continue;
            }
            self.rx_buf.extend(&tmp[..n]);
        }
    }

    fn flush_output(&mut self) -> Result<(), HalError> {
        let stream = self.stream.as_mut().ok_or(HalError::Closed)?;
        stream.flush()?;
        Ok(())
    }

    fn purge_input(&mut self) -> Result<(), HalError> {
        self.rx_buf.clear();
        let Some(stream) = self.stream.as_mut() else {
            return Err(HalError::Closed);
        };
        let _ = stream.set_nonblocking(true);
        let mut tmp = [0u8; 1024];
        let mut drained = 0usize;
        while drained < 65_536 {
            match stream.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => drained += n,
                Err(_) => break,
            }
        }
        let _ = stream.set_nonblocking(false);
        Ok(())
    }

    fn close(&mut self) {
        if let Some(stream) = self.stream.take() {
            let _ = stream.shutdown(Shutdown::Both);
        }
        self.rx_buf.clear();
    }

    fn stats(&self) -> LinkStats {
        self.stats
    }

    fn is_open(&self) -> bool {
        self.stream.is_some()
    }
}

/// Pure-Rust `serialport` transport supporting preemptible chunked writes and priority halt.
pub struct SerialStreamTransport {
    port: Option<Box<dyn serialport::SerialPort>>,
    rx_buf: VecDeque<u8>,
    clock: Arc<dyn Clock>,
    stats: LinkStats,
}

impl SerialStreamTransport {
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        path: &str,
        baud: u32,
        data_bits: u8,
        parity: SerialParity,
        stop_bits: u8,
        flow_control: SerialFlow,
        timeout: Duration,
    ) -> Result<Self, HalError> {
        let db = match data_bits {
            5 => serialport::DataBits::Five,
            6 => serialport::DataBits::Six,
            7 => serialport::DataBits::Seven,
            8 => serialport::DataBits::Eight,
            other => {
                return Err(HalError::Config(format!(
                    "unsupported serial data_bits: {other}"
                )));
            }
        };
        let par = match parity {
            SerialParity::None => serialport::Parity::None,
            SerialParity::Odd => serialport::Parity::Odd,
            SerialParity::Even => serialport::Parity::Even,
        };
        let sb = match stop_bits {
            1 => serialport::StopBits::One,
            2 => serialport::StopBits::Two,
            other => {
                return Err(HalError::Config(format!(
                    "unsupported serial stop_bits: {other}"
                )));
            }
        };
        let fc = match flow_control {
            SerialFlow::None => serialport::FlowControl::None,
            SerialFlow::Software => serialport::FlowControl::Software,
            SerialFlow::Hardware => serialport::FlowControl::Hardware,
        };
        let port = serialport::new(path, baud)
            .data_bits(db)
            .parity(par)
            .stop_bits(sb)
            .flow_control(fc)
            .timeout(timeout.max(Duration::from_millis(1)))
            .open()
            .map_err(|e| HalError::Device(format!("open serial '{path}': {e}")))?;
        Ok(Self {
            port: Some(port),
            rx_buf: VecDeque::new(),
            clock: Arc::new(SystemClock::new()),
            stats: LinkStats::default(),
        })
    }

    pub fn open_endpoint(endpoint: &EndpointUri, timeout: Duration) -> Result<Self, HalError> {
        match endpoint {
            EndpointUri::Serial {
                path,
                baud,
                data_bits,
                parity,
                stop_bits,
                flow_control,
                ..
            } => Self::open(
                path,
                *baud,
                *data_bits,
                *parity,
                *stop_bits,
                *flow_control,
                timeout,
            ),
            other => Err(HalError::InvalidUri(format!(
                "expected serial:// endpoint, got '{other}'"
            ))),
        }
    }
}

impl StreamTransport for SerialStreamTransport {
    fn duplex_kind(&self) -> DuplexKind {
        DuplexKind::HalfDuplexSinglePort
    }

    fn write_preemptible(
        &mut self,
        data: &[u8],
        max_chunk: usize,
        preempt: &PreemptSignal,
    ) -> Result<usize, HalError> {
        let port = self.port.as_mut().ok_or(HalError::Closed)?;
        let start_epoch = preempt.epoch();
        let chunk_sz = max_chunk.max(1);
        let mut written = 0usize;
        for chunk in data.chunks(chunk_sz) {
            if preempt.is_preempted(start_epoch) {
                self.stats.preemptions += 1;
                return Err(HalError::Preempted);
            }
            if let Err(e) = port.write_all(chunk) {
                self.stats.errors += 1;
                return Err(HalError::Io(e));
            }
            written += chunk.len();
            self.stats.tx_bytes += chunk.len() as u64;
            self.stats.tx_frames += 1;
            self.stats.last_tx_s = self.clock.monotonic();
        }
        Ok(written)
    }

    fn write_priority_halt(&mut self, data: &[u8]) -> Result<(), HalError> {
        let port = self.port.as_mut().ok_or(HalError::Closed)?;
        let _ = port.clear(serialport::ClearBuffer::Output);
        port.write_all(data)?;
        port.flush()?;
        self.stats.tx_bytes += data.len() as u64;
        self.stats.tx_frames += 1;
        self.stats.last_tx_s = self.clock.monotonic();
        Ok(())
    }

    fn read_some(&mut self, buf: &mut [u8], timeout: Duration) -> Result<usize, HalError> {
        if !self.rx_buf.is_empty() {
            let n = buf.len().min(self.rx_buf.len());
            for slot in &mut buf[..n] {
                *slot = self.rx_buf.pop_front().expect("len checked");
            }
            return Ok(n);
        }
        let port = self.port.as_mut().ok_or(HalError::Closed)?;
        let _ = port.set_timeout(timeout.max(Duration::from_millis(1)));
        match port.read(buf) {
            Ok(n) => {
                if n > 0 {
                    self.stats.rx_bytes += n as u64;
                    self.stats.last_rx_s = self.clock.monotonic();
                }
                Ok(n)
            }
            Err(e) if e.kind() == io::ErrorKind::TimedOut => Ok(0),
            Err(e) => {
                self.stats.errors += 1;
                Err(HalError::Io(e))
            }
        }
    }

    fn read_line_bounded(
        &mut self,
        max_bytes: usize,
        timeout: Duration,
    ) -> Result<Option<Vec<u8>>, HalError> {
        let cap = max_bytes.max(1);
        let deadline = Instant::now() + timeout;
        let mut line = Vec::new();
        loop {
            while let Some(b) = self.rx_buf.pop_front() {
                line.push(b);
                if b == b'\n' || line.len() >= cap {
                    self.stats.rx_frames += 1;
                    return Ok(Some(line));
                }
            }
            let now = Instant::now();
            if now >= deadline {
                return if line.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(line))
                };
            }
            let rem = (deadline - now).max(Duration::from_millis(1));
            let mut tmp = [0u8; 256];
            let n = self.read_some(&mut tmp, rem)?;
            if n == 0 {
                continue;
            }
            self.rx_buf.extend(&tmp[..n]);
        }
    }

    fn flush_output(&mut self) -> Result<(), HalError> {
        let port = self.port.as_mut().ok_or(HalError::Closed)?;
        port.flush()?;
        Ok(())
    }

    fn purge_input(&mut self) -> Result<(), HalError> {
        self.rx_buf.clear();
        let port = self.port.as_mut().ok_or(HalError::Closed)?;
        let _ = port.clear(serialport::ClearBuffer::Input);
        Ok(())
    }

    fn close(&mut self) {
        self.port = None;
        self.rx_buf.clear();
    }

    fn stats(&self) -> LinkStats {
        self.stats
    }

    fn is_open(&self) -> bool {
        self.port.is_some()
    }
}

pub type TxChunkHook = Arc<dyn Fn(&[u8]) + Send + Sync>;

struct SimStreamShared {
    link_down: bool,
    closed: bool,
    latency_s: f64,
    host_to_dev: VecDeque<u8>,
    dev_to_host: VecDeque<u8>,
    host_tx_history: Vec<Vec<u8>>,
    dev_tx_history: Vec<Vec<u8>>,
    on_host_tx_chunk: Option<TxChunkHook>,
    stats_host: LinkStats,
    stats_dev: LinkStats,
}

/// Helper constructor returning a connected bidirectional pair of [`SimStreamTransport`]s.
pub struct SimStreamPair;

impl SimStreamPair {
    pub fn new(clock: Arc<dyn Clock>) -> (SimStreamTransport, SimStreamTransport) {
        let shared = Arc::new(Mutex::new(SimStreamShared {
            link_down: false,
            closed: false,
            latency_s: 0.0,
            host_to_dev: VecDeque::new(),
            dev_to_host: VecDeque::new(),
            host_tx_history: Vec::new(),
            dev_tx_history: Vec::new(),
            on_host_tx_chunk: None,
            stats_host: LinkStats::default(),
            stats_dev: LinkStats::default(),
        }));
        (
            SimStreamTransport {
                shared: Arc::clone(&shared),
                clock: Arc::clone(&clock),
                is_host: true,
            },
            SimStreamTransport {
                shared,
                clock,
                is_host: false,
            },
        )
    }
}

/// Deterministic in-memory bidirectional stream transport for testing serial/TCP drivers.
#[derive(Clone)]
pub struct SimStreamTransport {
    shared: Arc<Mutex<SimStreamShared>>,
    clock: Arc<dyn Clock>,
    is_host: bool,
}

impl SimStreamTransport {
    pub fn new_host(clock: Arc<dyn Clock>) -> Self {
        SimStreamPair::new(clock).0
    }

    pub fn set_link_down(&self, down: bool) {
        self.shared.lock().link_down = down;
    }

    pub fn set_latency_s(&self, latency_s: f64) {
        self.shared.lock().latency_s = latency_s.max(0.0);
    }

    /// Hook invoked after each chunk written by the host endpoint (ideal for deterministic
    /// mid-transfer preemption testing).
    pub fn set_on_tx_chunk(&self, hook: Option<TxChunkHook>) {
        self.shared.lock().on_host_tx_chunk = hook;
    }

    /// Append bytes into this endpoint's incoming receive pipe.
    pub fn inject_rx_bytes(&self, bytes: &[u8]) {
        let mut s = self.shared.lock();
        if self.is_host {
            s.dev_to_host.extend(bytes.iter().copied());
        } else {
            s.host_to_dev.extend(bytes.iter().copied());
        }
    }

    /// Drain all bytes transmitted by this endpoint.
    pub fn drain_tx_bytes(&self) -> Vec<u8> {
        let mut s = self.shared.lock();
        if self.is_host {
            s.host_to_dev.drain(..).collect()
        } else {
            s.dev_to_host.drain(..).collect()
        }
    }

    /// Return the exact sequence of chunk slices transmitted by this endpoint.
    pub fn tx_history(&self) -> Vec<Vec<u8>> {
        let s = self.shared.lock();
        if self.is_host {
            s.host_tx_history.clone()
        } else {
            s.dev_tx_history.clone()
        }
    }
}

impl StreamTransport for SimStreamTransport {
    fn duplex_kind(&self) -> DuplexKind {
        DuplexKind::Sim
    }

    fn write_preemptible(
        &mut self,
        data: &[u8],
        max_chunk: usize,
        preempt: &PreemptSignal,
    ) -> Result<usize, HalError> {
        let start_epoch = preempt.epoch();
        let chunk_sz = max_chunk.max(1);
        let mut written = 0usize;

        for chunk in data.chunks(chunk_sz) {
            if preempt.is_preempted(start_epoch) {
                let mut s = self.shared.lock();
                if self.is_host {
                    s.stats_host.preemptions += 1;
                } else {
                    s.stats_dev.preemptions += 1;
                }
                return Err(HalError::Preempted);
            }

            let (latency_s, hook) = {
                let mut s = self.shared.lock();
                if s.closed {
                    return Err(HalError::Closed);
                }
                if s.link_down {
                    if self.is_host {
                        s.stats_host.errors += 1;
                    } else {
                        s.stats_dev.errors += 1;
                    }
                    return Err(HalError::LinkDown("simulated stream link down".into()));
                }
                let now = self.clock.monotonic();
                if self.is_host {
                    s.host_to_dev.extend(chunk.iter().copied());
                    s.host_tx_history.push(chunk.to_vec());
                    s.stats_host.tx_bytes += chunk.len() as u64;
                    s.stats_host.tx_frames += 1;
                    s.stats_host.last_tx_s = now;
                    (s.latency_s, s.on_host_tx_chunk.clone())
                } else {
                    s.dev_to_host.extend(chunk.iter().copied());
                    s.dev_tx_history.push(chunk.to_vec());
                    s.stats_dev.tx_bytes += chunk.len() as u64;
                    s.stats_dev.tx_frames += 1;
                    s.stats_dev.last_tx_s = now;
                    (s.latency_s, None)
                }
            };

            written += chunk.len();
            if latency_s > 0.0 {
                self.clock.sleep(latency_s);
            }
            if let Some(cb) = hook {
                cb(chunk);
            }
        }
        Ok(written)
    }

    fn write_priority_halt(&mut self, data: &[u8]) -> Result<(), HalError> {
        let mut s = self.shared.lock();
        if s.closed {
            return Err(HalError::Closed);
        }
        if s.link_down {
            if self.is_host {
                s.stats_host.errors += 1;
            } else {
                s.stats_dev.errors += 1;
            }
            return Err(HalError::LinkDown("simulated stream link down".into()));
        }
        let now = self.clock.monotonic();
        if self.is_host {
            s.host_to_dev.extend(data.iter().copied());
            s.host_tx_history.push(data.to_vec());
            s.stats_host.tx_bytes += data.len() as u64;
            s.stats_host.tx_frames += 1;
            s.stats_host.last_tx_s = now;
        } else {
            s.dev_to_host.extend(data.iter().copied());
            s.dev_tx_history.push(data.to_vec());
            s.stats_dev.tx_bytes += data.len() as u64;
            s.stats_dev.tx_frames += 1;
            s.stats_dev.last_tx_s = now;
        }
        Ok(())
    }

    fn read_some(&mut self, buf: &mut [u8], timeout: Duration) -> Result<usize, HalError> {
        let timeout_s = timeout.as_secs_f64().max(0.0);
        let deadline_sim = self.clock.monotonic() + timeout_s;
        let deadline_wall = Instant::now() + timeout;

        loop {
            {
                let mut s = self.shared.lock();
                if s.closed {
                    return Err(HalError::Closed);
                }
                if s.link_down {
                    return Err(HalError::LinkDown("simulated stream link down".into()));
                }
                let q_len = if self.is_host {
                    s.dev_to_host.len()
                } else {
                    s.host_to_dev.len()
                };
                if q_len > 0 {
                    let n = buf.len().min(q_len);
                    for slot in &mut buf[..n] {
                        *slot = if self.is_host {
                            s.dev_to_host.pop_front().expect("len checked")
                        } else {
                            s.host_to_dev.pop_front().expect("len checked")
                        };
                    }
                    let now = self.clock.monotonic();
                    if self.is_host {
                        s.stats_host.rx_bytes += n as u64;
                        s.stats_host.last_rx_s = now;
                    } else {
                        s.stats_dev.rx_bytes += n as u64;
                        s.stats_dev.last_rx_s = now;
                    }
                    return Ok(n);
                }
            }

            if self.clock.is_virtual() {
                let left = (deadline_sim - self.clock.monotonic()).max(0.0);
                if left > 0.0 {
                    self.clock.sleep(left);
                }
                return Ok(0);
            }
            if Instant::now() >= deadline_wall {
                return Ok(0);
            }
            self.clock.sleep(0.001);
        }
    }

    fn read_line_bounded(
        &mut self,
        max_bytes: usize,
        timeout: Duration,
    ) -> Result<Option<Vec<u8>>, HalError> {
        let cap = max_bytes.max(1);
        let timeout_s = timeout.as_secs_f64().max(0.0);
        let deadline_sim = self.clock.monotonic() + timeout_s;
        let deadline_wall = Instant::now() + timeout;
        let mut line = Vec::new();

        loop {
            {
                let mut s = self.shared.lock();
                if s.closed {
                    return Err(HalError::Closed);
                }
                if s.link_down {
                    return Err(HalError::LinkDown("simulated stream link down".into()));
                }
                let q = if self.is_host {
                    &mut s.dev_to_host
                } else {
                    &mut s.host_to_dev
                };
                while let Some(b) = q.pop_front() {
                    line.push(b);
                    if b == b'\n' || line.len() >= cap {
                        let now = self.clock.monotonic();
                        let len = line.len() as u64;
                        let st = if self.is_host {
                            &mut s.stats_host
                        } else {
                            &mut s.stats_dev
                        };
                        st.rx_bytes += len;
                        st.rx_frames += 1;
                        st.last_rx_s = now;
                        return Ok(Some(line));
                    }
                }
            }

            if self.clock.is_virtual() {
                let left = (deadline_sim - self.clock.monotonic()).max(0.0);
                if left > 0.0 {
                    self.clock.sleep(left);
                }
                return if line.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(line))
                };
            }
            if Instant::now() >= deadline_wall {
                return if line.is_empty() {
                    Ok(None)
                } else {
                    Ok(Some(line))
                };
            }
            self.clock.sleep(0.001);
        }
    }

    fn flush_output(&mut self) -> Result<(), HalError> {
        if self.shared.lock().closed {
            return Err(HalError::Closed);
        }
        Ok(())
    }

    fn purge_input(&mut self) -> Result<(), HalError> {
        let mut s = self.shared.lock();
        if s.closed {
            return Err(HalError::Closed);
        }
        if self.is_host {
            s.dev_to_host.clear();
        } else {
            s.host_to_dev.clear();
        }
        Ok(())
    }

    fn close(&mut self) {
        self.shared.lock().closed = true;
    }

    fn stats(&self) -> LinkStats {
        let s = self.shared.lock();
        if self.is_host {
            s.stats_host
        } else {
            s.stats_dev
        }
    }

    fn is_open(&self) -> bool {
        !self.shared.lock().closed
    }
}

/// Bulk USB transport (e.g., galvo scan-head controllers).
pub trait UsbBulkTransport: Send {
    fn bulk_write(&mut self, ep: u8, data: &[u8], timeout: Duration) -> Result<usize, HalError>;
    fn bulk_read(&mut self, ep: u8, buf: &mut [u8], timeout: Duration) -> Result<usize, HalError>;
    fn write_priority_halt(
        &mut self,
        ep: u8,
        data: &[u8],
        timeout: Duration,
    ) -> Result<(), HalError>;
    fn reset_endpoint(&mut self, ep: u8) -> Result<(), HalError>;
    fn close(&mut self);
    fn stats(&self) -> LinkStats {
        LinkStats::default()
    }
    fn is_open(&self) -> bool {
        true
    }
}

/// USB HID report transport (e.g., pendants, safety interlock modules, compact stages).
pub trait UsbHidTransport: Send {
    fn write_report(&mut self, data: &[u8]) -> Result<usize, HalError>;
    fn read_report(&mut self, buf: &mut [u8], timeout: Duration) -> Result<usize, HalError>;
    fn send_feature_report(&mut self, data: &[u8]) -> Result<(), HalError>;
    fn get_feature_report(&mut self, buf: &mut [u8]) -> Result<usize, HalError>;
    fn close(&mut self);
    fn stats(&self) -> LinkStats {
        LinkStats::default()
    }
    fn is_open(&self) -> bool {
        true
    }
}

/// Concrete `hidapi`-backed [`UsbHidTransport`].
pub struct HidApiTransport {
    device: Option<hidapi::HidDevice>,
    stats: LinkStats,
}

impl HidApiTransport {
    pub fn open(vid: u16, pid: u16, serial: Option<&str>) -> Result<Self, HalError> {
        let api = hidapi::HidApi::new()
            .map_err(|e| HalError::Device(format!("hidapi init failed: {e}")))?;
        let device = match serial {
            Some(sn) => api.open_serial(vid, pid, sn),
            None => api.open(vid, pid),
        }
        .map_err(|e| HalError::Device(format!("hidapi open {vid:04x}:{pid:04x}: {e}")))?;
        Ok(Self {
            device: Some(device),
            stats: LinkStats::default(),
        })
    }

    pub fn open_endpoint(endpoint: &EndpointUri) -> Result<Self, HalError> {
        match endpoint {
            EndpointUri::UsbHid {
                vid, pid, serial, ..
            } => Self::open(*vid, *pid, serial.as_deref()),
            other => Err(HalError::InvalidUri(format!(
                "expected usb_hid:// endpoint, got '{other}'"
            ))),
        }
    }
}

impl UsbHidTransport for HidApiTransport {
    fn write_report(&mut self, data: &[u8]) -> Result<usize, HalError> {
        let dev = self.device.as_ref().ok_or(HalError::Closed)?;
        let n = dev
            .write(data)
            .map_err(|e| HalError::Device(format!("hid write failed: {e}")))?;
        self.stats.tx_bytes += n as u64;
        self.stats.tx_frames += 1;
        Ok(n)
    }

    fn read_report(&mut self, buf: &mut [u8], timeout: Duration) -> Result<usize, HalError> {
        let dev = self.device.as_ref().ok_or(HalError::Closed)?;
        let ms = timeout.as_millis().min(i32::MAX as u128) as i32;
        let n = dev
            .read_timeout(buf, ms)
            .map_err(|e| HalError::Device(format!("hid read failed: {e}")))?;
        if n > 0 {
            self.stats.rx_bytes += n as u64;
            self.stats.rx_frames += 1;
        }
        Ok(n)
    }

    fn send_feature_report(&mut self, data: &[u8]) -> Result<(), HalError> {
        let dev = self.device.as_ref().ok_or(HalError::Closed)?;
        dev.send_feature_report(data)
            .map_err(|e| HalError::Device(format!("hid send_feature_report failed: {e}")))
    }

    fn get_feature_report(&mut self, buf: &mut [u8]) -> Result<usize, HalError> {
        let dev = self.device.as_ref().ok_or(HalError::Closed)?;
        dev.get_feature_report(buf)
            .map_err(|e| HalError::Device(format!("hid get_feature_report failed: {e}")))
    }

    fn close(&mut self) {
        self.device = None;
    }

    fn stats(&self) -> LinkStats {
        self.stats
    }

    fn is_open(&self) -> bool {
        self.device.is_some()
    }
}

/// Cyclic industrial fieldbus transport (e.g., EtherCAT process data + SDO mailbox).
pub trait FieldbusTransport: Send {
    fn cycle_exchange(
        &mut self,
        tx_pd: &[u8],
        rx_pd: &mut [u8],
        timeout: Duration,
    ) -> Result<usize, HalError>;
    fn read_sdo(
        &mut self,
        index: u16,
        subindex: u8,
        timeout: Duration,
    ) -> Result<Vec<u8>, HalError>;
    fn write_sdo(
        &mut self,
        index: u16,
        subindex: u8,
        data: &[u8],
        timeout: Duration,
    ) -> Result<(), HalError>;
    fn write_safe_state(&mut self) -> Result<(), HalError>;
    fn close(&mut self);
    fn stats(&self) -> LinkStats {
        LinkStats::default()
    }
    fn is_open(&self) -> bool {
        true
    }
}

enum TransportInner {
    Datagram(Box<dyn DatagramTransport>),
    Stream(Box<dyn StreamTransport>),
    UsbBulk(Box<dyn UsbBulkTransport>),
    UsbHid(Box<dyn UsbHidTransport>),
    Fieldbus(Box<dyn FieldbusTransport>),
    Closed,
}

/// Ownership-sealed handle wrapping any concrete HAL transport plus its optional OS endpoint lock.
///
/// Closing or dropping `SealedTransport` closes the physical transport before releasing
/// the associated [`EndpointLockGuard`].
pub struct SealedTransport {
    endpoint: EndpointUri,
    duplex: DuplexKind,
    preempt: Arc<PreemptSignal>,
    inner: TransportInner,
    lock: Option<EndpointLockGuard>,
}

impl SealedTransport {
    pub fn from_datagram(
        endpoint: EndpointUri,
        duplex: DuplexKind,
        transport: Box<dyn DatagramTransport>,
    ) -> Self {
        Self {
            endpoint,
            duplex,
            preempt: Arc::new(PreemptSignal::new()),
            inner: TransportInner::Datagram(transport),
            lock: None,
        }
    }

    pub fn from_stream(endpoint: EndpointUri, transport: Box<dyn StreamTransport>) -> Self {
        let duplex = transport.duplex_kind();
        Self {
            endpoint,
            duplex,
            preempt: Arc::new(PreemptSignal::new()),
            inner: TransportInner::Stream(transport),
            lock: None,
        }
    }

    pub fn from_usb_bulk(
        endpoint: EndpointUri,
        duplex: DuplexKind,
        transport: Box<dyn UsbBulkTransport>,
    ) -> Self {
        Self {
            endpoint,
            duplex,
            preempt: Arc::new(PreemptSignal::new()),
            inner: TransportInner::UsbBulk(transport),
            lock: None,
        }
    }

    pub fn from_usb_hid(
        endpoint: EndpointUri,
        duplex: DuplexKind,
        transport: Box<dyn UsbHidTransport>,
    ) -> Self {
        Self {
            endpoint,
            duplex,
            preempt: Arc::new(PreemptSignal::new()),
            inner: TransportInner::UsbHid(transport),
            lock: None,
        }
    }

    pub fn from_fieldbus(endpoint: EndpointUri, transport: Box<dyn FieldbusTransport>) -> Self {
        Self {
            endpoint,
            duplex: DuplexKind::RequestResponse,
            preempt: Arc::new(PreemptSignal::new()),
            inner: TransportInner::Fieldbus(transport),
            lock: None,
        }
    }

    pub fn with_lock(mut self, guard: EndpointLockGuard) -> Self {
        self.lock = Some(guard);
        self
    }

    pub fn attach_lock(&mut self, guard: EndpointLockGuard) {
        self.lock = Some(guard);
    }

    pub fn with_preempt_signal(mut self, signal: Arc<PreemptSignal>) -> Self {
        self.preempt = signal;
        self
    }

    pub fn endpoint(&self) -> &EndpointUri {
        &self.endpoint
    }

    pub fn duplex_kind(&self) -> DuplexKind {
        self.duplex
    }

    pub fn preempt_signal(&self) -> Arc<PreemptSignal> {
        Arc::clone(&self.preempt)
    }

    pub fn is_open(&self) -> bool {
        match &self.inner {
            TransportInner::Datagram(t) => t.is_open(),
            TransportInner::Stream(t) => t.is_open(),
            TransportInner::UsbBulk(t) => t.is_open(),
            TransportInner::UsbHid(t) => t.is_open(),
            TransportInner::Fieldbus(t) => t.is_open(),
            TransportInner::Closed => false,
        }
    }

    pub fn stats(&self) -> LinkStats {
        match &self.inner {
            TransportInner::Datagram(t) => t.stats(),
            TransportInner::Stream(t) => t.stats(),
            TransportInner::UsbBulk(t) => t.stats(),
            TransportInner::UsbHid(t) => t.stats(),
            TransportInner::Fieldbus(t) => t.stats(),
            TransportInner::Closed => LinkStats::default(),
        }
    }

    pub fn as_datagram_mut(&mut self) -> Option<&mut (dyn DatagramTransport + '_)> {
        match &mut self.inner {
            TransportInner::Datagram(t) => Some(t.as_mut()),
            _ => None,
        }
    }

    pub fn as_stream_mut(&mut self) -> Option<&mut (dyn StreamTransport + '_)> {
        match &mut self.inner {
            TransportInner::Stream(t) => Some(t.as_mut()),
            _ => None,
        }
    }

    pub fn as_usb_bulk_mut(&mut self) -> Option<&mut (dyn UsbBulkTransport + '_)> {
        match &mut self.inner {
            TransportInner::UsbBulk(t) => Some(t.as_mut()),
            _ => None,
        }
    }

    pub fn as_usb_hid_mut(&mut self) -> Option<&mut (dyn UsbHidTransport + '_)> {
        match &mut self.inner {
            TransportInner::UsbHid(t) => Some(t.as_mut()),
            _ => None,
        }
    }

    pub fn as_fieldbus_mut(&mut self) -> Option<&mut (dyn FieldbusTransport + '_)> {
        match &mut self.inner {
            TransportInner::Fieldbus(t) => Some(t.as_mut()),
            _ => None,
        }
    }

    pub fn close(&mut self) {
        match &mut self.inner {
            TransportInner::Datagram(t) => t.close(),
            TransportInner::Stream(t) => t.close(),
            TransportInner::UsbBulk(t) => t.close(),
            TransportInner::UsbHid(t) => t.close(),
            TransportInner::Fieldbus(t) => t.close(),
            TransportInner::Closed => {}
        }
        self.inner = TransportInner::Closed;
        if let Some(mut guard) = self.lock.take() {
            guard.release();
        }
    }
}

impl Drop for SealedTransport {
    fn drop(&mut self) {
        self.close();
    }
}

fn resolve_first_addr(host: &str, port: u16) -> Result<SocketAddr, HalError> {
    (host, port)
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| HalError::InvalidUri(format!("cannot resolve host '{host}:{port}'")))
}
