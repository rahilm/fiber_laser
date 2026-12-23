//! Read-only LAN Monitor HTTP server (`GET`/`HEAD` `/`, `/status.json`, `/sheet.svg`, `/health`).
//!
//! Mirrors `rebuild/rslaser/web/server.py` using `axum` behind [`CappedListener`].

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use arc_swap::ArcSwap;
use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::watch;

use crate::WebApiError;
use crate::limits::{
    CappedListener, ConnMeta, LimitState, MAX_CONNECTION_S, MAX_CONNECTIONS, MAX_PER_CLIENT,
    RATE_BURST, RATE_PER_S, ServerMetrics, TIMEOUT_S, b64url_encode_nopad, ct_eq_token,
};
use crate::page::render_page;
use uuid::Uuid;

pub const DEFAULT_MONITOR_PORT: u16 = 8765;
pub const READ_METHODS: &[&str] = &["GET", "HEAD"];

#[derive(Debug, Clone)]
pub struct MonitorConfig {
    pub host: String,
    pub port: u16,
    pub token: String,
    pub refresh_s: f64,
    pub timeout_s: f64,
    pub max_connection_s: f64,
    pub max_connections: usize,
    pub max_per_client: usize,
    pub rate_per_s: f64,
    pub rate_burst: f64,
}

impl MonitorConfig {
    pub fn new(host: impl Into<String>, port: u16, token: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            port,
            token: token.into(),
            refresh_s: 2.0,
            timeout_s: TIMEOUT_S,
            max_connection_s: MAX_CONNECTION_S,
            max_connections: MAX_CONNECTIONS,
            max_per_client: MAX_PER_CLIENT,
            rate_per_s: RATE_PER_S,
            rate_burst: RATE_BURST,
        }
    }
}

struct PublishedData {
    snapshot: Value,
    svg: String,
}

struct MonitorInner {
    token: String,
    refresh_s: f64,
    limits: Arc<LimitState>,
    published: ArcSwap<PublishedData>,
}

struct RunningHandle {
    addr: SocketAddr,
    shutdown_tx: watch::Sender<bool>,
    thread: JoinHandle<()>,
}

/// Optional read-only LAN status server holding zero machine/controller references.
pub struct MonitorServer {
    host: String,
    port: u16,
    inner: Arc<MonitorInner>,
    running: Mutex<Option<RunningHandle>>,
}

impl MonitorServer {
    pub fn new(cfg: MonitorConfig) -> Result<Self, WebApiError> {
        if cfg.token.len() < 12 {
            return Err(WebApiError::InvalidToken(
                "the LAN monitor needs an access token of at least 12 characters".into(),
            ));
        }
        let limits = LimitState::new(
            cfg.timeout_s,
            cfg.max_connection_s,
            cfg.max_connection_s,
            cfg.max_connections,
            cfg.max_per_client,
            cfg.rate_per_s,
            cfg.rate_burst,
        );
        let initial = PublishedData {
            snapshot: json!({ "state": "OFFLINE", "published": 0.0 }),
            svg: "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 1 1\"/>".to_string(),
        };
        Ok(Self {
            host: cfg.host,
            port: cfg.port,
            inner: Arc::new(MonitorInner {
                token: cfg.token,
                refresh_s: cfg.refresh_s,
                limits,
                published: ArcSwap::from_pointee(initial),
            }),
            running: Mutex::new(None),
        })
    }

    pub fn token(&self) -> &str {
        &self.inner.token
    }

    pub fn publish(&self, mut snapshot: Value, svg: Option<String>) {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64();
        if let Value::Object(ref mut map) = snapshot {
            map.insert("published".to_string(), json!(ts));
        } else {
            snapshot = json!({ "state": "OFFLINE", "published": ts });
        }
        let new_svg = svg.unwrap_or_else(|| self.inner.published.load().svg.clone());
        self.inner.published.store(Arc::new(PublishedData {
            snapshot,
            svg: new_svg,
        }));
    }

    pub fn connections(&self) -> usize {
        self.inner.limits.connections()
    }

    pub fn metrics(&self) -> ServerMetrics {
        self.inner.limits.metrics()
    }

    pub fn running(&self) -> bool {
        self.running.lock().is_some()
    }

    pub fn address(&self) -> SocketAddr {
        if let Some(ref h) = *self.running.lock() {
            return h.addr;
        }
        format!("{}:{}", self.host, self.port)
            .parse()
            .unwrap_or_else(|_| SocketAddr::from(([127, 0, 0, 1], self.port)))
    }

    pub fn url(&self, host_override: Option<&str>) -> String {
        let addr = self.address();
        let h = host_override
            .map(str::to_string)
            .unwrap_or_else(|| addr.ip().to_string());
        if h.contains(':') {
            format!("http://[{h}]:{}/?t={}", addr.port(), self.inner.token)
        } else {
            format!("http://{h}:{}/?t={}", addr.port(), self.inner.token)
        }
    }

    pub fn start(self) -> Result<Self, WebApiError> {
        {
            let mut guard = self.running.lock();
            if guard.is_some() {
                drop(guard);
                return Ok(self);
            }
            let bind_addr: SocketAddr = format!("{}:{}", self.host, self.port)
                .parse()
                .map_err(|e| WebApiError::Bind(format!("invalid bind address: {e}")))?;
            let std_listener = std::net::TcpListener::bind(bind_addr)
                .map_err(|e| WebApiError::Bind(e.to_string()))?;
            std_listener
                .set_nonblocking(true)
                .map_err(|e| WebApiError::Bind(e.to_string()))?;
            let local_addr = std_listener
                .local_addr()
                .map_err(|e| WebApiError::Bind(e.to_string()))?;

            let (shutdown_tx, shutdown_rx) = watch::channel(false);
            let inner = Arc::clone(&self.inner);

            let thread = std::thread::Builder::new()
                .name("rslaser-lan-monitor".to_string())
                .spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("monitor tokio runtime");
                    rt.block_on(async move {
                        let listener = TcpListener::from_std(std_listener).expect("tokio listener");
                        let capped = CappedListener::new(
                            listener,
                            Arc::clone(&inner.limits),
                            shutdown_rx.clone(),
                        );
                        let app = Router::new()
                            .fallback(handle_monitor)
                            .layer(middleware::from_fn_with_state(
                                Arc::clone(&inner),
                                rate_limit_mw,
                            ))
                            .with_state(inner);
                        let mut rx = shutdown_rx;
                        let _ = axum::serve(
                            capped,
                            app.into_make_service_with_connect_info::<ConnMeta>(),
                        )
                        .with_graceful_shutdown(async move {
                            while !*rx.borrow() {
                                if rx.changed().await.is_err() {
                                    break;
                                }
                            }
                        })
                        .await;
                    });
                })
                .map_err(|e| WebApiError::Bind(format!("spawn failed: {e}")))?;

            *guard = Some(RunningHandle {
                addr: local_addr,
                shutdown_tx,
                thread,
            });
        }
        Ok(self)
    }

    pub fn stop(&self) {
        let handle = self.running.lock().take();
        if let Some(h) = handle {
            let _ = h.shutdown_tx.send(true);
            let _ = h.thread.join();
        }
    }
}

impl Drop for MonitorServer {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn rate_limit_mw(
    State(inner): State<Arc<MonitorInner>>,
    ConnectInfo(meta): ConnectInfo<ConnMeta>,
    req: Request,
    next: Next,
) -> Response {
    if !inner.limits.allow_ip(meta.remote_addr.ip()) {
        let mut resp = make_response(
            StatusCode::TOO_MANY_REQUESTS,
            "text/plain; charset=utf-8",
            b"too many requests\n".to_vec(),
            false,
        );
        resp.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        resp.headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("close"));
        return resp;
    }
    let _ = Duration::from_secs(0);
    next.run(req).await
}

async fn handle_monitor(State(inner): State<Arc<MonitorInner>>, req: Request) -> Response {
    let method = req.method().clone();
    let is_head = method == Method::HEAD;
    if method != Method::GET && !is_head {
        inner.limits.refused.fetch_add(1, Ordering::Relaxed);
        let mut resp = make_response(
            StatusCode::METHOD_NOT_ALLOWED,
            "text/plain; charset=utf-8",
            b"read-only monitor: method not allowed\n".to_vec(),
            is_head,
        );
        resp.headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return resp;
    }

    let raw_path = req.uri().path();
    let trimmed = raw_path.trim_end_matches('/');
    let path = if trimmed.is_empty() { "/" } else { trimmed };

    if path == "/health" {
        return make_response(
            StatusCode::OK,
            "text/plain; charset=utf-8",
            b"ok\n".to_vec(),
            is_head,
        );
    }

    if !matches!(path, "/" | "/status.json" | "/sheet.svg") {
        return make_response(
            StatusCode::NOT_FOUND,
            "text/plain; charset=utf-8",
            b"not found\n".to_vec(),
            is_head,
        );
    }

    let token_q = query_param(req.uri().query(), "t").unwrap_or_default();
    if !ct_eq_token(&token_q, &inner.token) {
        inner.limits.refused.fetch_add(1, Ordering::Relaxed);
        return make_response(
            StatusCode::FORBIDDEN,
            "text/plain; charset=utf-8",
            b"forbidden: open the monitor link with its access token\n".to_vec(),
            is_head,
        );
    }

    inner.limits.requests.fetch_add(1, Ordering::Relaxed);
    let data = inner.published.load();

    match path {
        "/status.json" => {
            let body = serde_json::to_vec(&data.snapshot).unwrap_or_else(|_| b"{}".to_vec());
            make_response(
                StatusCode::OK,
                "application/json; charset=utf-8",
                body,
                is_head,
            )
        }
        "/sheet.svg" => {
            let mut resp = make_response(
                StatusCode::OK,
                "image/svg+xml; charset=utf-8",
                data.svg.as_bytes().to_vec(),
                is_head,
            );
            resp.headers_mut().insert(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static("default-src 'none'; style-src 'unsafe-inline'"),
            );
            resp
        }
        _ => {
            let nonce = b64url_encode_nopad(&Uuid::new_v4().as_bytes()[..12]);
            let html = render_page(&data.snapshot, &inner.token, &nonce, inner.refresh_s);
            let csp = format!(
                "default-src 'none'; script-src 'nonce-{nonce}'; style-src 'nonce-{nonce}'; \
img-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"
            );
            let mut resp = make_response(
                StatusCode::OK,
                "text/html; charset=utf-8",
                html.into_bytes(),
                is_head,
            );
            if let Ok(val) = HeaderValue::from_str(&csp) {
                resp.headers_mut()
                    .insert(header::CONTENT_SECURITY_POLICY, val);
            }
            resp
        }
    }
}

fn make_response(status: StatusCode, ctype: &str, body: Vec<u8>, is_head: bool) -> Response {
    let len = body.len();
    let payload = if is_head {
        Body::empty()
    } else {
        Body::from(body)
    };
    let mut resp = (status, payload).into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(ctype).unwrap_or_else(|_| HeaderValue::from_static("text/plain")),
    );
    if let Ok(v) = HeaderValue::from_str(&len.to_string()) {
        h.insert(header::CONTENT_LENGTH, v);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    resp
}

pub(crate) fn query_param(query: Option<&str>, key: &str) -> Option<String> {
    let q = query?;
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(percent_decode(v));
            }
        } else if pair == key {
            return Some(String::new());
        }
    }
    None
}

pub(crate) fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
