//! Connection caps, lifetime reaping, idle timeouts, per-IP token-bucket rate
//! limiting, constant-time token comparison, and token-redacting log sanitization.

use std::collections::BTreeMap;
use std::io;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::extract::connect_info::Connected;
use axum::serve::{IncomingStream, Listener};
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::time::Sleep;
use uuid::Uuid;

pub const TIMEOUT_S: f64 = 10.0;
pub const MAX_CONNECTION_S: f64 = 30.0;
pub const MAX_CONNECTIONS: usize = 16;
pub const MAX_PER_CLIENT: usize = 4;
pub const RATE_PER_S: f64 = 5.0;
pub const RATE_BURST: f64 = 20.0;
const MAX_CLIENTS_TRACKED: usize = 1024;
const REFUSED_LINGER_S: f64 = 1.0;
const MAX_LINGERING: usize = 64;
const DRAIN_BYTES: usize = 65_536;
const REFUSED_503: &[u8] = b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\
Connection: close\r\nRetry-After: 2\r\n\r\n";

/// Generate a fresh random URL-safe access token (244 bits from two UUIDv4s).
pub fn new_token() -> String {
    let mut raw = [0u8; 32];
    raw[..16].copy_from_slice(Uuid::new_v4().as_bytes());
    raw[16..].copy_from_slice(Uuid::new_v4().as_bytes());
    b64url_encode_nopad(&raw)
}

/// Constant-time token comparison using SHA-256 digests so neither content nor
/// token length leaks through timing.
pub fn ct_eq_token(given: &str, expected: &str) -> bool {
    if given.is_empty() || expected.is_empty() {
        return false;
    }
    let a = Sha256::digest(given.as_bytes());
    let b = Sha256::digest(expected.as_bytes());
    bool::from(a.ct_eq(&b))
}

/// Redact `?t=...`, `&t=...`, `?token=...`, and `&token=...` values in log strings.
pub fn sanitize_log_text(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < bytes.len() {
        let ch = bytes[i];
        if ch == b'?' || ch == b'&' {
            let rest = &input[i + 1..];
            let prefix = if rest.starts_with("token=") {
                Some("token=")
            } else if rest.starts_with("t=") {
                Some("t=")
            } else {
                None
            };
            if let Some(p) = prefix {
                out.push(ch as char);
                out.push_str(p);
                out.push_str("<token>");
                i += 1 + p.len();
                while i < bytes.len()
                    && !matches!(bytes[i], b'&' | b' ' | b'\t' | b'\r' | b'\n' | b'"' | b'\'')
                {
                    i += 1;
                }
                continue;
            }
        }
        let c = input[i..].chars().next().unwrap();
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// Discover local IPv4 addresses (loopback first) without reverse DNS lookups.
pub fn local_addresses() -> Vec<String> {
    let mut out = vec!["127.0.0.1".to_string()];
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0")
        && sock.connect("192.0.2.1:9").is_ok()
        && let Ok(local) = sock.local_addr()
    {
        let ip = local.ip().to_string();
        if !out.contains(&ip) {
            out.push(ip);
        }
    }
    out
}

/// Strict RFC 4648 base64 decoder (matching Python `base64.b64decode(..., validate=True)`).
pub fn b64_decode_strict(input: &str) -> Result<Vec<u8>, ()> {
    if input.is_empty() {
        return Ok(Vec::new());
    }
    let bytes = input.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return Err(());
    }
    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    let num_chunks = bytes.len() / 4;
    for (idx, chunk) in bytes.chunks_exact(4).enumerate() {
        let is_last = idx + 1 == num_chunks;
        let v0 = b64_val(chunk[0]).ok_or(())?;
        let v1 = b64_val(chunk[1]).ok_or(())?;
        let pad2 = chunk[2] == b'=';
        let pad3 = chunk[3] == b'=';
        if (pad2 || pad3) && !is_last {
            return Err(());
        }
        if pad2 && !pad3 {
            return Err(());
        }
        let v2 = if pad2 {
            0
        } else {
            b64_val(chunk[2]).ok_or(())?
        };
        let v3 = if pad3 {
            0
        } else {
            b64_val(chunk[3]).ok_or(())?
        };
        let n = ((v0 as u32) << 18) | ((v1 as u32) << 12) | ((v2 as u32) << 6) | (v3 as u32);
        out.push(((n >> 16) & 0xff) as u8);
        if !pad2 {
            out.push(((n >> 8) & 0xff) as u8);
        }
        if !pad3 {
            out.push((n & 0xff) as u8);
        }
    }
    Ok(out)
}

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

pub fn b64url_encode_nopad(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        }
    }
    out
}

/// Snapshot of runtime server counters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ServerMetrics {
    pub requests: u64,
    pub refused: u64,
    pub rejected: u64,
    pub admitted: u64,
    pub peak_connections: usize,
    pub limited: u64,
    pub reaped: u64,
}

#[derive(Default)]
struct ActiveConns {
    total: usize,
    per_ip: BTreeMap<IpAddr, usize>,
    peak: usize,
}

/// Shared hardening state for connection caps, lifetimes, rate limits, and metrics.
pub struct LimitState {
    pub timeout: Duration,
    pub max_connection: Duration,
    pub ws_lifetime: Duration,
    pub max_connections: usize,
    pub max_per_client: usize,
    pub rate_per_s: f64,
    pub rate_burst: f64,

    active: Mutex<ActiveConns>,
    buckets: Mutex<BTreeMap<IpAddr, (f64, Instant)>>,
    lingering: AtomicUsize,

    pub requests: AtomicU64,
    pub refused: AtomicU64,
    pub rejected: AtomicU64,
    pub admitted: AtomicU64,
    pub limited: AtomicU64,
    pub reaped: AtomicU64,
}

impl LimitState {
    pub fn new(
        timeout_s: f64,
        max_connection_s: f64,
        ws_lifetime_s: f64,
        max_connections: usize,
        max_per_client: usize,
        rate_per_s: f64,
        rate_burst: f64,
    ) -> Arc<Self> {
        Arc::new(Self {
            timeout: Duration::from_secs_f64(timeout_s.max(0.05)),
            max_connection: Duration::from_secs_f64(max_connection_s.max(0.1)),
            ws_lifetime: Duration::from_secs_f64(ws_lifetime_s.max(0.1)),
            max_connections: max_connections.max(1),
            max_per_client: max_per_client.max(1),
            rate_per_s,
            rate_burst: rate_burst.max(1.0),
            active: Mutex::new(ActiveConns::default()),
            buckets: Mutex::new(BTreeMap::new()),
            lingering: AtomicUsize::new(0),
            requests: AtomicU64::new(0),
            refused: AtomicU64::new(0),
            rejected: AtomicU64::new(0),
            admitted: AtomicU64::new(0),
            limited: AtomicU64::new(0),
            reaped: AtomicU64::new(0),
        })
    }

    pub fn connections(&self) -> usize {
        self.active.lock().total
    }

    pub fn metrics(&self) -> ServerMetrics {
        let peak_connections = self.active.lock().peak;
        ServerMetrics {
            requests: self.requests.load(Ordering::Relaxed),
            refused: self.refused.load(Ordering::Relaxed),
            rejected: self.rejected.load(Ordering::Relaxed),
            admitted: self.admitted.load(Ordering::Relaxed),
            peak_connections,
            limited: self.limited.load(Ordering::Relaxed),
            reaped: self.reaped.load(Ordering::Relaxed),
        }
    }

    pub fn try_enter(self: &Arc<Self>, ip: IpAddr) -> Option<ConnSlot> {
        let mut active = self.active.lock();
        let cur_ip = active.per_ip.get(&ip).copied().unwrap_or(0);
        if active.total >= self.max_connections || cur_ip >= self.max_per_client {
            return None;
        }
        active.total += 1;
        active.per_ip.insert(ip, cur_ip + 1);
        if active.total > active.peak {
            active.peak = active.total;
        }
        self.admitted.fetch_add(1, Ordering::Relaxed);
        Some(ConnSlot {
            state: Arc::clone(self),
            ip,
            is_ws: Arc::new(AtomicBool::new(false)),
            reaped_counted: AtomicBool::new(false),
        })
    }

    /// Token-bucket rate limiter per client IP.
    pub fn allow_ip(&self, ip: IpAddr) -> bool {
        if self.rate_per_s <= 0.0 {
            return true;
        }
        let now = Instant::now();
        let mut buckets = self.buckets.lock();
        if !buckets.contains_key(&ip) && buckets.len() >= MAX_CLIENTS_TRACKED {
            if let Some((&oldest, _)) = buckets.iter().min_by(|a, b| a.1.1.cmp(&b.1.1)) {
                buckets.remove(&oldest);
            }
        }
        let entry = buckets.entry(ip).or_insert((self.rate_burst, now));
        let elapsed = now.saturating_duration_since(entry.1).as_secs_f64();
        entry.0 = (entry.0 + elapsed * self.rate_per_s).min(self.rate_burst);
        entry.1 = now;
        if entry.0 < 1.0 {
            self.limited.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        entry.0 -= 1.0;
        true
    }
}

pub struct ConnSlot {
    state: Arc<LimitState>,
    ip: IpAddr,
    is_ws: Arc<AtomicBool>,
    reaped_counted: AtomicBool,
}

impl ConnSlot {
    fn mark_reaped(&self) {
        if !self.reaped_counted.swap(true, Ordering::Relaxed) {
            self.state.reaped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl Drop for ConnSlot {
    fn drop(&mut self) {
        let mut active = self.state.active.lock();
        active.total = active.total.saturating_sub(1);
        if let Some(cnt) = active.per_ip.get_mut(&self.ip) {
            if *cnt <= 1 {
                active.per_ip.remove(&self.ip);
            } else {
                *cnt -= 1;
            }
        }
    }
}

/// Per-connection metadata injected into axum handlers via `ConnectInfo<ConnMeta>`.
#[derive(Clone, Debug)]
pub struct ConnMeta {
    pub remote_addr: SocketAddr,
    pub is_ws: Arc<AtomicBool>,
}

/// Accepted TCP stream wrapped with active-slot accounting, idle timeout, and total lifetime.
pub struct TrackedStream {
    inner: TcpStream,
    pub remote_addr: SocketAddr,
    slot: ConnSlot,
    accepted_at: Instant,
    idle_deadline: Instant,
    timer: Pin<Box<Sleep>>,
    shutdown_rx: watch::Receiver<bool>,
}

impl TrackedStream {
    fn new(
        inner: TcpStream,
        remote_addr: SocketAddr,
        slot: ConnSlot,
        shutdown_rx: watch::Receiver<bool>,
    ) -> Self {
        let now = Instant::now();
        let idle_deadline = now + slot.state.timeout;
        let life_deadline = now + slot.state.max_connection;
        let next = idle_deadline.min(life_deadline);
        Self {
            inner,
            remote_addr,
            slot,
            accepted_at: now,
            idle_deadline,
            timer: Box::pin(tokio::time::sleep_until(next.into())),
            shutdown_rx,
        }
    }

    fn lifetime_deadline(&self) -> Instant {
        let cap = if self.slot.is_ws.load(Ordering::Relaxed) {
            self.slot.state.ws_lifetime
        } else {
            self.slot.state.max_connection
        };
        self.accepted_at + cap
    }
}

impl AsyncRead for TrackedStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if *self.shutdown_rx.borrow() {
            return Poll::Ready(Ok(()));
        }
        let now = Instant::now();
        let life_deadline = self.lifetime_deadline();
        if now >= life_deadline {
            self.slot.mark_reaped();
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "connection lifetime exceeded",
            )));
        }
        let is_ws = self.slot.is_ws.load(Ordering::Relaxed);
        if !is_ws && now >= self.idle_deadline {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "connection idle timeout",
            )));
        }

        let before = buf.filled().len();
        match Pin::new(&mut self.inner).poll_read(cx, buf) {
            Poll::Ready(Ok(())) => {
                if buf.filled().len() > before {
                    self.idle_deadline = Instant::now() + self.slot.state.timeout;
                }
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(e)) => Poll::Ready(Err(e)),
            Poll::Pending => {
                let target = if is_ws {
                    life_deadline
                } else {
                    self.idle_deadline.min(life_deadline)
                };
                self.timer.as_mut().reset(target.into());
                if self.timer.as_mut().poll(cx).is_ready() {
                    let check = Instant::now();
                    if check >= self.lifetime_deadline() {
                        self.slot.mark_reaped();
                        return Poll::Ready(Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "connection lifetime exceeded",
                        )));
                    }
                    if !is_ws && check >= self.idle_deadline {
                        return Poll::Ready(Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "connection idle timeout",
                        )));
                    }
                }
                Poll::Pending
            }
        }
    }
}

impl AsyncWrite for TrackedStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// `axum::serve::Listener` wrapper enforcing global/per-IP caps with graceful `503` refusal.
pub struct CappedListener {
    inner: TcpListener,
    limits: Arc<LimitState>,
    shutdown_rx: watch::Receiver<bool>,
}

impl CappedListener {
    pub fn new(
        inner: TcpListener,
        limits: Arc<LimitState>,
        shutdown_rx: watch::Receiver<bool>,
    ) -> Self {
        Self {
            inner,
            limits,
            shutdown_rx,
        }
    }
}

impl Listener for CappedListener {
    type Io = TrackedStream;
    type Addr = ConnMeta;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.inner.accept().await {
                Ok((stream, addr)) => {
                    let _ = stream.set_nodelay(true);
                    if let Some(slot) = self.limits.try_enter(addr.ip()) {
                        let is_ws = Arc::clone(&slot.is_ws);
                        let tracked =
                            TrackedStream::new(stream, addr, slot, self.shutdown_rx.clone());
                        let meta = ConnMeta {
                            remote_addr: addr,
                            is_ws,
                        };
                        return (tracked, meta);
                    }
                    self.limits.rejected.fetch_add(1, Ordering::Relaxed);
                    refuse_gracefully(stream, Arc::clone(&self.limits));
                }
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        let addr = self.inner.local_addr()?;
        Ok(ConnMeta {
            remote_addr: addr,
            is_ws: Arc::new(AtomicBool::new(false)),
        })
    }
}

impl Connected<IncomingStream<'_, CappedListener>> for ConnMeta {
    fn connect_info(stream: IncomingStream<'_, CappedListener>) -> Self {
        stream.remote_addr().clone()
    }
}

fn refuse_gracefully(stream: TcpStream, limits: Arc<LimitState>) {
    let std_stream = match stream.into_std() {
        Ok(s) => s,
        Err(_) => return,
    };
    let _ = std_stream.set_nonblocking(true);
    let eof = drain_nonblocking(&std_stream);
    let _ = io::Write::write_all(&mut &std_stream, REFUSED_503);
    let _ = std_stream.shutdown(std::net::Shutdown::Write);

    let max_linger = limits.max_connections.min(MAX_LINGERING);
    let cur_lingering = limits.lingering.load(Ordering::Relaxed);
    if eof || limits.connections() + cur_lingering >= max_linger {
        drop(std_stream);
        return;
    }
    limits.lingering.fetch_add(1, Ordering::Relaxed);
    tokio::spawn(async move {
        let deadline = Instant::now() + Duration::from_secs_f64(REFUSED_LINGER_S);
        while Instant::now() < deadline {
            if drain_nonblocking(&std_stream) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        drop(std_stream);
        limits.lingering.fetch_sub(1, Ordering::Relaxed);
    });
}

fn drain_nonblocking(stream: &std::net::TcpStream) -> bool {
    let mut total = 0usize;
    let mut buf = [0u8; 4096];
    while total < DRAIN_BYTES {
        match io::Read::read(&mut &*stream, &mut buf) {
            Ok(0) => return true,
            Ok(n) => total += n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return false,
            Err(_) => return true,
        }
    }
    false
}
