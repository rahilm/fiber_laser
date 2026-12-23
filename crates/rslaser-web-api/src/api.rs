//! Local Automation REST + WebSocket API (`/api/v1/*`).
//!
//! Mirrors `rebuild/rslaser/api/server.py` with zero remote control, strict token
//! auth, all 25 exact `CONTROL_WORDS` refused with `403 no_remote_control`,
//! 20 MiB upload cap, long-poll `/events`, and RFC 6455 `/ws` (max 4 clients,
//! 15 s ping, read-only).

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use arc_swap::ArcSwap;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, FromRequestParts, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::{Notify, watch};

use crate::WebApiError;
use crate::limits::{
    CappedListener, ConnMeta, LimitState, MAX_CONNECTION_S, MAX_CONNECTIONS, MAX_PER_CLIENT,
    RATE_BURST, RATE_PER_S, ServerMetrics, TIMEOUT_S, b64_decode_strict, ct_eq_token,
};
use crate::monitor::query_param;
use crate::openapi::openapi;

pub const PREFIX: &str = "/api/v1";
pub const DEFAULT_API_PORT: u16 = 8766;
pub const MAX_BODY: usize = 1024 * 1024 + 4096;
pub const MAX_UPLOAD: usize = 20 * 1024 * 1024;
pub const EVENT_BUFFER: usize = 1000;
pub const MAX_WS: usize = 4;
pub const WS_LIFETIME_S: f64 = 3600.0;
pub const WS_PING_S: f64 = 15.0;
pub const LONG_POLL_MAX_S: f64 = 20.0;
pub const MAX_CLIENT_FRAME: usize = 4096;

/// Exact 25 control-sounding path words from `rebuild/rslaser/api/server.py`.
pub const CONTROL_WORDS: &[&str] = &[
    "start", "stop", "hold", "pause", "resume", "continue", "arm", "disarm", "move", "jog", "home",
    "frame", "dry_run", "fire", "laser", "reset", "approve", "estop", "e-stop", "abort", "run",
    "cancel", "skip", "outputs", "gas",
];

#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: u16,
    pub code: String,
    pub message: String,
}

impl ApiError {
    pub fn new(status: u16, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            status,
            code: code.into(),
            message: message.into(),
        }
    }
}

pub type SubmitFn = Arc<dyn Fn(Value, &str) -> Result<Value, ApiError> + Send + Sync>;
pub type UploadFn = Arc<dyn Fn(&str, Vec<u8>) -> Result<String, ApiError> + Send + Sync>;

#[derive(Clone)]
pub struct AutomationConfig {
    pub host: String,
    pub port: u16,
    pub token: String,
    pub allow_queue: bool,
    pub max_upload: usize,
    pub max_ws: usize,
    pub ws_lifetime_s: f64,
    pub ws_ping_s: f64,
    pub event_buffer: usize,
    pub timeout_s: f64,
    pub max_connection_s: f64,
    pub max_connections: usize,
    pub max_per_client: usize,
    pub rate_per_s: f64,
    pub rate_burst: f64,
}

impl AutomationConfig {
    pub fn new(host: impl Into<String>, port: u16, token: impl Into<String>) -> Self {
        Self {
            host: host.into(),
            port,
            token: token.into(),
            allow_queue: false,
            max_upload: MAX_UPLOAD,
            max_ws: MAX_WS,
            ws_lifetime_s: WS_LIFETIME_S,
            ws_ping_s: WS_PING_S,
            event_buffer: EVENT_BUFFER,
            timeout_s: TIMEOUT_S,
            max_connection_s: MAX_CONNECTION_S,
            max_connections: MAX_CONNECTIONS,
            max_per_client: MAX_PER_CLIENT,
            rate_per_s: RATE_PER_S,
            rate_burst: RATE_BURST,
        }
    }
}

struct EventBuffer {
    seq: u64,
    cap: usize,
    events: VecDeque<Value>,
}

struct ApiInner {
    token: String,
    allow_queue: bool,
    max_upload: usize,
    max_ws: usize,
    ws_lifetime_s: f64,
    ws_ping_s: f64,
    limits: Arc<LimitState>,
    status: ArcSwap<Value>,
    events: Mutex<EventBuffer>,
    event_notify: Notify,
    ws_count: AtomicUsize,
    submissions: AtomicU64,
    submit: Mutex<Option<SubmitFn>>,
    upload: Mutex<Option<UploadFn>>,
    closing: watch::Sender<bool>,
}

impl ApiInner {
    fn max_body(&self) -> usize {
        if self.upload.lock().is_some() {
            MAX_BODY.max(self.max_upload * 4 / 3 + 64 * 1024)
        } else {
            MAX_BODY
        }
    }

    fn publish_event(&self, kind: &str, data: Value) -> u64 {
        let ts = unix_now();
        let seq = {
            let mut buf = self.events.lock();
            buf.seq += 1;
            let seq = buf.seq;
            let mut obj = serde_json::Map::new();
            obj.insert("seq".to_string(), json!(seq));
            obj.insert("t".to_string(), json!(ts));
            obj.insert("type".to_string(), json!(kind));
            if let Value::Object(extra) = data {
                for (k, v) in extra {
                    obj.insert(k, v);
                }
            }
            if buf.events.len() >= buf.cap {
                buf.events.pop_front();
            }
            buf.events.push_back(Value::Object(obj));
            seq
        };
        self.event_notify.notify_waiters();
        seq
    }

    fn last_seq(&self) -> u64 {
        self.events.lock().seq
    }

    fn events_after_now(&self, after: u64, limit: usize) -> (Vec<Value>, u64, u64) {
        let buf = self.events.lock();
        let evs: Vec<Value> = buf
            .events
            .iter()
            .filter(|e| e.get("seq").and_then(Value::as_u64).unwrap_or(0) > after)
            .take(limit)
            .cloned()
            .collect();
        let oldest = buf
            .events
            .front()
            .and_then(|e| e.get("seq").and_then(Value::as_u64))
            .unwrap_or(buf.seq + 1);
        let lost = if after < buf.seq {
            oldest.saturating_sub(after + 1)
        } else {
            0
        };
        let next = evs
            .last()
            .and_then(|e| e.get("seq").and_then(Value::as_u64))
            .unwrap_or_else(|| after.min(buf.seq));
        (evs, next, lost)
    }

    async fn events_after(&self, after: u64, limit: usize, wait_s: f64) -> (Vec<Value>, u64, u64) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs_f64(wait_s.max(0.0));
        let mut rx = self.closing.subscribe();
        loop {
            let notified = self.event_notify.notified();
            if self.last_seq() > after || wait_s <= 0.0 || *rx.borrow() {
                break;
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break;
            }
            tokio::select! {
                _ = notified => {}
                _ = tokio::time::sleep_until(deadline) => break,
                _ = rx.changed() => break,
            }
        }
        self.events_after_now(after, limit)
    }

    fn try_ws_enter(self: &Arc<Self>) -> Option<WsSlot> {
        let mut cur = self.ws_count.load(Ordering::Relaxed);
        loop {
            if cur >= self.max_ws {
                return None;
            }
            match self.ws_count.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Some(WsSlot(Arc::clone(self))),
                Err(actual) => cur = actual,
            }
        }
    }
}

struct WsSlot(Arc<ApiInner>);

impl Drop for WsSlot {
    fn drop(&mut self) {
        self.0.ws_count.fetch_sub(1, Ordering::AcqRel);
    }
}

struct RunningApi {
    addr: SocketAddr,
    thread: JoinHandle<()>,
}

/// Opt-in local automation REST + WebSocket server (zero controller references).
pub struct AutomationServer {
    host: String,
    port: u16,
    inner: Arc<ApiInner>,
    running: Mutex<Option<RunningApi>>,
}

impl AutomationServer {
    pub fn new(cfg: AutomationConfig) -> Result<Self, WebApiError> {
        if cfg.token.len() < 24 {
            return Err(WebApiError::InvalidToken(
                "the automation API needs a token of at least 24 characters".into(),
            ));
        }
        let limits = LimitState::new(
            cfg.timeout_s,
            cfg.max_connection_s,
            cfg.ws_lifetime_s + 30.0,
            cfg.max_connections,
            cfg.max_per_client,
            cfg.rate_per_s,
            cfg.rate_burst,
        );
        let (closing, _rx) = watch::channel(false);
        Ok(Self {
            host: cfg.host,
            port: cfg.port,
            inner: Arc::new(ApiInner {
                token: cfg.token,
                allow_queue: cfg.allow_queue,
                max_upload: cfg.max_upload,
                max_ws: cfg.max_ws.max(1),
                ws_lifetime_s: cfg.ws_lifetime_s.max(0.1),
                ws_ping_s: cfg.ws_ping_s.max(0.05),
                limits,
                status: ArcSwap::from_pointee(json!({ "state": "offline", "published": 0.0 })),
                events: Mutex::new(EventBuffer {
                    seq: 0,
                    cap: cfg.event_buffer.max(10),
                    events: VecDeque::new(),
                }),
                event_notify: Notify::new(),
                ws_count: AtomicUsize::new(0),
                submissions: AtomicU64::new(0),
                submit: Mutex::new(None),
                upload: Mutex::new(None),
                closing,
            }),
            running: Mutex::new(None),
        })
    }

    pub fn with_submit(self, submit: SubmitFn) -> Self {
        *self.inner.submit.lock() = Some(submit);
        self
    }

    pub fn with_upload(self, upload: UploadFn) -> Self {
        *self.inner.upload.lock() = Some(upload);
        self
    }

    pub fn publish_status(&self, mut status: Value) {
        let ts = unix_now();
        if let Value::Object(ref mut map) = status {
            map.insert("published".to_string(), json!(ts));
        } else {
            status = json!({ "state": "offline", "published": ts });
        }
        self.inner.status.store(Arc::new(status));
    }

    pub fn publish_event(&self, kind: &str, data: Value) -> u64 {
        self.inner.publish_event(kind, data)
    }

    pub fn streams(&self) -> usize {
        self.inner.ws_count.load(Ordering::Acquire)
    }

    pub fn submissions(&self) -> u64 {
        self.inner.submissions.load(Ordering::Relaxed)
    }

    pub fn metrics(&self) -> ServerMetrics {
        self.inner.limits.metrics()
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
            format!("http://[{h}]:{}{PREFIX}/", addr.port())
        } else {
            format!("http://{h}:{}{PREFIX}/", addr.port())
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

            let _ = self.inner.closing.send(false);
            let shutdown_rx = self.inner.closing.subscribe();
            let inner = Arc::clone(&self.inner);

            let thread = std::thread::Builder::new()
                .name("rslaser-automation-api".to_string())
                .spawn(move || {
                    let rt = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("api tokio runtime");
                    rt.block_on(async move {
                        let listener = TcpListener::from_std(std_listener).expect("tokio listener");
                        let capped = CappedListener::new(
                            listener,
                            Arc::clone(&inner.limits),
                            shutdown_rx.clone(),
                        );
                        let app = Router::new()
                            .fallback(handle_api)
                            .layer(middleware::from_fn_with_state(
                                Arc::clone(&inner),
                                api_rate_limit_mw,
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

            *guard = Some(RunningApi {
                addr: local_addr,
                thread,
            });
        }
        Ok(self)
    }

    pub fn stop(&self) {
        let _ = self.inner.closing.send(true);
        self.inner.event_notify.notify_waiters();
        if let Some(h) = self.running.lock().take() {
            let _ = h.thread.join();
        }
    }
}

impl Drop for AutomationServer {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn api_rate_limit_mw(
    State(inner): State<Arc<ApiInner>>,
    ConnectInfo(meta): ConnectInfo<ConnMeta>,
    req: Request,
    next: Next,
) -> Response {
    if !inner.limits.allow_ip(meta.remote_addr.ip()) {
        let mut resp = api_json(
            StatusCode::TOO_MANY_REQUESTS,
            &json!({"error": {"code": "rate_limited", "message": "too many requests"}}),
            false,
            None,
        );
        resp.headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        resp.headers_mut()
            .insert(header::CONNECTION, HeaderValue::from_static("close"));
        return resp;
    }
    next.run(req).await
}

fn is_control_path(path: &str) -> bool {
    path.split('/').filter(|w| !w.is_empty()).any(|w| {
        let low = w.to_ascii_lowercase();
        CONTROL_WORDS.contains(&low.as_str())
    })
}

fn control_refusal_err() -> ApiError {
    ApiError::new(
        403,
        "no_remote_control",
        "the automation API cannot control the machine: no remote start, stop, hold, arm, move or approval. Start and stop at the machine; the e-stop chain is hardware.",
    )
}

fn token_ok(
    req_headers: &axum::http::HeaderMap,
    query: Option<&str>,
    expected: &str,
    allow_query: bool,
) -> bool {
    if let Some(auth) = req_headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        && auth.len() >= 7
        && auth[..7].eq_ignore_ascii_case("bearer ")
    {
        let given = auth[7..].trim();
        if ct_eq_token(given, expected) {
            return true;
        }
    }
    if allow_query
        && let Some(qtok) = query_param(query, "token")
        && ct_eq_token(&qtok, expected)
    {
        return true;
    }
    false
}

async fn discard_bounded(req: Request, max_body: usize) {
    if req.headers().contains_key(header::TRANSFER_ENCODING) {
        return;
    }
    let cl = req
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);
    if cl > 0 && cl <= max_body {
        let _ = to_bytes(req.into_body(), max_body).await;
    }
}

async fn handle_api(
    State(inner): State<Arc<ApiInner>>,
    ConnectInfo(meta): ConnectInfo<ConnMeta>,
    req: Request,
) -> Response {
    let method = req.method().clone();
    let is_head = method == Method::HEAD;
    let raw_path = req.uri().path().to_string();
    let trimmed = raw_path.trim_end_matches('/');
    let path = if trimmed.is_empty() { "/" } else { trimmed };
    let query = req.uri().query().map(str::to_string);

    if method == Method::GET || is_head {
        if path == format!("{PREFIX}/health") {
            return api_json(
                StatusCode::OK,
                &json!({"ok": true, "api": "rslaser-automation/1"}),
                is_head,
                None,
            );
        }
        if path == format!("{PREFIX}/openapi.json") {
            return api_json(StatusCode::OK, &openapi(inner.allow_queue), is_head, None);
        }
        if !path.starts_with(&format!("{PREFIX}/")) {
            return api_error_resp(
                &inner,
                ApiError::new(
                    404,
                    "not_found",
                    "unknown resource (see /api/v1/openapi.json)",
                ),
                is_head,
                None,
            );
        }
        if is_control_path(path) {
            return api_error_resp(&inner, control_refusal_err(), is_head, None);
        }
        if path == format!("{PREFIX}/ws") {
            if !token_ok(req.headers(), query.as_deref(), &inner.token, true) {
                return api_error_resp(
                    &inner,
                    ApiError::new(
                        401,
                        "unauthorized",
                        "a valid token is required (Authorization: Bearer <token>)",
                    ),
                    is_head,
                    None,
                );
            }
            return handle_ws(inner, meta.is_ws, req).await;
        }
        if !token_ok(req.headers(), query.as_deref(), &inner.token, false) {
            return api_error_resp(
                &inner,
                ApiError::new(
                    401,
                    "unauthorized",
                    "a valid token is required (Authorization: Bearer <token>)",
                ),
                is_head,
                None,
            );
        }
        inner.limits.requests.fetch_add(1, Ordering::Relaxed);
        if path == format!("{PREFIX}/status") {
            let st = inner.status.load();
            return api_json(StatusCode::OK, &st, is_head, None);
        }
        if path == format!("{PREFIX}/queue") {
            let st = inner.status.load();
            let entries = st.get("queue").cloned().unwrap_or_else(|| json!([]));
            let pending = st
                .get("pending_approval")
                .cloned()
                .unwrap_or_else(|| json!([]));
            let published = st.get("published").cloned().unwrap_or(Value::Null);
            return api_json(
                StatusCode::OK,
                &json!({
                    "entries": entries,
                    "pending_approval": pending,
                    "queue_intake": inner.allow_queue,
                    "published": published,
                }),
                is_head,
                None,
            );
        }
        if path == format!("{PREFIX}/events") {
            let q = query.as_deref();
            let after: u64 = match query_param(q, "after") {
                Some(s) => match s.parse() {
                    Ok(v) => v,
                    Err(_) => {
                        return api_error_resp(
                            &inner,
                            ApiError::new(
                                400,
                                "bad_request",
                                "after, limit and wait must be numbers",
                            ),
                            is_head,
                            None,
                        );
                    }
                },
                None => 0,
            };
            let limit: usize = match query_param(q, "limit") {
                Some(s) => match s.parse::<i64>() {
                    Ok(v) => v.clamp(1, 500) as usize,
                    Err(_) => {
                        return api_error_resp(
                            &inner,
                            ApiError::new(
                                400,
                                "bad_request",
                                "after, limit and wait must be numbers",
                            ),
                            is_head,
                            None,
                        );
                    }
                },
                None => 100,
            };
            let wait: f64 = match query_param(q, "wait") {
                Some(s) => match s.parse::<f64>() {
                    Ok(v) if v.is_finite() => v.clamp(0.0, LONG_POLL_MAX_S),
                    _ => {
                        return api_error_resp(
                            &inner,
                            ApiError::new(
                                400,
                                "bad_request",
                                "after, limit and wait must be numbers",
                            ),
                            is_head,
                            None,
                        );
                    }
                },
                None => 0.0,
            };
            let (evs, next, lost) = inner.events_after(after, limit, wait).await;
            return api_json(
                StatusCode::OK,
                &json!({ "events": evs, "next": next, "lost": lost }),
                is_head,
                None,
            );
        }
        return api_error_resp(
            &inner,
            ApiError::new(
                404,
                "not_found",
                "unknown resource (see /api/v1/openapi.json)",
            ),
            is_head,
            None,
        );
    }

    let max_body = inner.max_body();
    if method == Method::POST {
        if is_control_path(path) {
            discard_bounded(req, max_body).await;
            return api_error_resp(&inner, control_refusal_err(), false, Some("close"));
        }
        if path != format!("{PREFIX}/queue") {
            let err = if !path.starts_with(&format!("{PREFIX}/")) {
                ApiError::new(
                    404,
                    "not_found",
                    "unknown resource (see /api/v1/openapi.json)",
                )
            } else {
                ApiError::new(
                    405,
                    "method_not_allowed",
                    "the only write is POST /api/v1/queue (submit a job for approval)",
                )
            };
            let allow = if err.status == 405 {
                Some("GET, HEAD")
            } else {
                None
            };
            discard_bounded(req, max_body).await;
            let mut resp = api_error_resp(&inner, err, false, Some("close"));
            if let Some(a) = allow {
                resp.headers_mut()
                    .insert(header::ALLOW, HeaderValue::from_static(a));
            }
            return resp;
        }
        if !token_ok(req.headers(), query.as_deref(), &inner.token, false) {
            discard_bounded(req, max_body).await;
            return api_error_resp(
                &inner,
                ApiError::new(
                    401,
                    "unauthorized",
                    "a valid token is required (Authorization: Bearer <token>)",
                ),
                false,
                Some("close"),
            );
        }
        if !inner.allow_queue || inner.submit.lock().is_none() {
            discard_bounded(req, max_body).await;
            return api_error_resp(
                &inner,
                ApiError::new(
                    403,
                    "queue_intake_off",
                    "queue intake is switched off in the API settings",
                ),
                false,
                Some("close"),
            );
        }
        if req.headers().contains_key(header::TRANSFER_ENCODING) {
            return api_error_resp(
                &inner,
                ApiError::new(
                    411,
                    "length_required",
                    "send the body with Content-Length (no chunked encoding)",
                ),
                false,
                Some("close"),
            );
        }
        let cl: usize = match req
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse().ok())
        {
            Some(n) => n,
            None => {
                return api_error_resp(
                    &inner,
                    ApiError::new(411, "length_required", "Content-Length is required"),
                    false,
                    Some("close"),
                );
            }
        };
        if cl > max_body {
            return api_error_resp(
                &inner,
                ApiError::new(
                    413,
                    "too_large",
                    format!("the body is limited to {max_body} bytes"),
                ),
                false,
                Some("close"),
            );
        }
        let ctype = req
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if ctype != "application/json" {
            discard_bounded(req, max_body).await;
            return api_error_resp(
                &inner,
                ApiError::new(415, "unsupported_media_type", "send application/json"),
                false,
                Some("close"),
            );
        }
        let raw = match to_bytes(req.into_body(), max_body).await {
            Ok(b) => b,
            Err(_) => {
                return api_error_resp(
                    &inner,
                    ApiError::new(
                        413,
                        "too_large",
                        format!("the body is limited to {max_body} bytes"),
                    ),
                    false,
                    Some("close"),
                );
            }
        };
        if raw.len() < cl {
            return api_error_resp(
                &inner,
                ApiError::new(400, "bad_request", "the body ended early"),
                false,
                Some("close"),
            );
        }
        let val: Value = match serde_json::from_slice(&raw) {
            Ok(v) => v,
            Err(_) => {
                return api_error_resp(
                    &inner,
                    ApiError::new(400, "bad_json", "the body is not valid JSON"),
                    false,
                    Some("close"),
                );
            }
        };
        let obj = match val {
            Value::Object(m) => m,
            _ => {
                return api_error_resp(
                    &inner,
                    ApiError::new(400, "bad_request", "the body must be a JSON object"),
                    false,
                    Some("close"),
                );
            }
        };
        inner.limits.requests.fetch_add(1, Ordering::Relaxed);
        let client_ip = meta.remote_addr.ip().to_string();
        match handle_submission(&inner, obj, &client_ip) {
            Ok(result) => {
                let mut resp = api_json(StatusCode::ACCEPTED, &result, false, None);
                resp.headers_mut()
                    .insert(header::LOCATION, HeaderValue::from_static("/api/v1/queue"));
                resp
            }
            Err(err) => api_error_resp(&inner, err, false, Some("close")),
        }
    } else {
        let is_ctrl = is_control_path(path);
        let is_queue = path == format!("{PREFIX}/queue");
        discard_bounded(req, max_body).await;
        if is_ctrl {
            return api_error_resp(&inner, control_refusal_err(), false, Some("close"));
        }
        let mut resp = api_error_resp(
            &inner,
            ApiError::new(
                405,
                "method_not_allowed",
                "read-only API: only GET, and POST /api/v1/queue",
            ),
            false,
            Some("close"),
        );
        resp.headers_mut().insert(
            header::ALLOW,
            HeaderValue::from_static(if is_queue {
                "GET, HEAD, POST"
            } else {
                "GET, HEAD"
            }),
        );
        resp
    }
}

fn handle_submission(
    inner: &ApiInner,
    mut req: serde_json::Map<String, Value>,
    client: &str,
) -> Result<Value, ApiError> {
    let submit =
        inner.submit.lock().clone().ok_or_else(|| {
            ApiError::new(403, "queue_intake_off", "queue intake is switched off")
        })?;

    let content = req.remove("content_base64");
    let filename = req.remove("filename");

    if let Some(content_val) = content {
        let upload = inner.upload.lock().clone().ok_or_else(|| {
            ApiError::new(
                403,
                "upload_off",
                "uploads are switched off: give a path in a job folder",
            )
        })?;
        let content_s = content_val.as_str().ok_or_else(|| {
            ApiError::new(
                400,
                "bad_request",
                "filename and content_base64 must be strings",
            )
        })?;
        let filename_s = filename.as_ref().and_then(Value::as_str).ok_or_else(|| {
            ApiError::new(
                400,
                "bad_request",
                "filename and content_base64 must be strings",
            )
        })?;
        let decoded = b64_decode_strict(content_s)
            .map_err(|_| ApiError::new(400, "bad_base64", "content_base64 is not valid base64"))?;
        if decoded.len() > inner.max_upload {
            return Err(ApiError::new(
                413,
                "too_large",
                format!("uploads are limited to {} bytes", inner.max_upload),
            ));
        }
        if req.contains_key("path") {
            return Err(ApiError::new(
                400,
                "bad_request",
                "give either path or filename + content_base64",
            ));
        }
        let stored_path = upload(filename_s, decoded)?;
        req.insert("path".to_string(), Value::String(stored_path));
    } else if filename.is_some() {
        return Err(ApiError::new(
            400,
            "bad_request",
            "filename without content_base64",
        ));
    }

    let result = submit(Value::Object(req), client)?;
    inner.submissions.fetch_add(1, Ordering::Relaxed);
    inner.publish_event("intake_submitted", json!({ "job": result }));
    Ok(result)
}

async fn handle_ws(inner: Arc<ApiInner>, is_ws_flag: Arc<AtomicBool>, req: Request) -> Response {
    let upgrade_ok = req
        .headers()
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("websocket"));
    let conn_ok = req
        .headers()
        .get(header::CONNECTION)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.to_ascii_lowercase().contains("upgrade"));
    if !upgrade_ok || !conn_ok {
        return api_error_resp(
            &inner,
            ApiError::new(426, "upgrade_required", "connect with a WebSocket client"),
            false,
            None,
        );
    }
    let key_valid = req
        .headers()
        .get("sec-websocket-key")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| b64_decode_strict(s.trim()).ok())
        .is_some_and(|b| b.len() == 16);
    let ver_ok = req
        .headers()
        .get("sec-websocket-version")
        .and_then(|v| v.to_str().ok())
        == Some("13");
    if !key_valid || !ver_ok {
        return api_error_resp(
            &inner,
            ApiError::new(400, "bad_handshake", "bad Sec-WebSocket-Key or version"),
            false,
            None,
        );
    }

    let Some(ws_slot) = inner.try_ws_enter() else {
        return api_error_resp(
            &inner,
            ApiError::new(
                503,
                "too_many_streams",
                format!("at most {} event streams at once", inner.max_ws),
            ),
            false,
            Some("close"),
        );
    };

    let (mut parts, _body) = req.into_parts();
    let ws = match WebSocketUpgrade::from_request_parts(&mut parts, &inner).await {
        Ok(ws) => ws,
        Err(_) => {
            return api_error_resp(
                &inner,
                ApiError::new(400, "bad_handshake", "bad WebSocket upgrade request"),
                false,
                None,
            );
        }
    };

    is_ws_flag.store(true, Ordering::Relaxed);
    inner.limits.requests.fetch_add(1, Ordering::Relaxed);

    ws.max_frame_size(MAX_CLIENT_FRAME)
        .max_message_size(MAX_CLIENT_FRAME)
        .on_upgrade(move |socket| ws_loop(socket, inner, ws_slot))
}

async fn ws_loop(mut socket: WebSocket, inner: Arc<ApiInner>, _slot: WsSlot) {
    let mut seq = inner.last_seq();
    let hello = json!({
        "type": "hello",
        "seq": seq,
        "status": *inner.status.load(),
    });
    if socket
        .send(Message::Text(hello.to_string().into()))
        .await
        .is_err()
    {
        return;
    }

    let lifetime = Duration::from_secs_f64(inner.ws_lifetime_s);
    let ping_interval = Duration::from_secs_f64(inner.ws_ping_s);
    let started = Instant::now();
    let mut last_ping = started;
    let mut last_pong = started;
    let mut ping_tick = tokio::time::interval(ping_interval);
    ping_tick.tick().await; // consume immediate first tick
    let mut rx = inner.closing.subscribe();

    loop {
        if started.elapsed() > lifetime {
            let _ = socket
                .send(Message::Close(Some(CloseFrame {
                    code: 1013,
                    reason: "lifetime reached: reconnect".into(),
                })))
                .await;
            return;
        }
        if *rx.borrow() {
            let _ = socket.send(Message::Close(None)).await;
            return;
        }

        let notified = inner.event_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let (evs, next, lost) = inner.events_after_now(seq, 100);
        if lost > 0
            && socket
                .send(Message::Text(
                    json!({"type": "lost", "events": lost}).to_string().into(),
                ))
                .await
                .is_err()
        {
            return;
        }
        if !evs.is_empty() {
            for ev in evs {
                if socket
                    .send(Message::Text(ev.to_string().into()))
                    .await
                    .is_err()
                {
                    return;
                }
            }
            seq = next;
            continue;
        }
        tokio::select! {
            _ = rx.changed() => {
                let _ = socket.send(Message::Close(None)).await;
                return;
            }
            _ = notified => {}
            _ = ping_tick.tick() => {
                if last_pong < last_ping {
                    let _ = socket
                        .send(Message::Close(Some(CloseFrame {
                            code: 1008,
                            reason: "no pong".into(),
                        })))
                        .await;
                    return;
                }
                if socket.send(Message::Ping(b"rslaser".to_vec().into())).await.is_err() {
                    return;
                }
                last_ping = Instant::now();
            }
            msg = socket.recv() => {
                match msg {
                    Some(Ok(Message::Pong(_))) => {
                        last_pong = Instant::now();
                    }
                    Some(Ok(Message::Ping(data))) => {
                        if socket.send(Message::Pong(data)).await.is_err() {
                            return;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        return;
                    }
                    Some(Ok(Message::Text(_))) | Some(Ok(Message::Binary(_))) => {
                        // Read-only stream: client data frames are ignored.
                    }
                    Some(Err(_)) => {
                        let _ = socket
                            .send(Message::Close(Some(CloseFrame {
                                code: 1002,
                                reason: "protocol error".into(),
                            })))
                            .await;
                        return;
                    }
                }
            }
        }
    }
}

fn api_error_resp(
    inner: &ApiInner,
    err: ApiError,
    is_head: bool,
    connection: Option<&str>,
) -> Response {
    if matches!(err.status, 401 | 403 | 405) {
        inner.limits.refused.fetch_add(1, Ordering::Relaxed);
    }
    let status = StatusCode::from_u16(err.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let body = json!({
        "error": {
            "code": err.code,
            "message": err.message
        }
    });
    let mut resp = api_json(status, &body, is_head, connection);
    if err.status == 401 {
        resp.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Bearer realm=\"rslaser\""),
        );
    }
    resp
}

fn api_json(status: StatusCode, val: &Value, is_head: bool, connection: Option<&str>) -> Response {
    let bytes = serde_json::to_vec(val).unwrap_or_else(|_| b"{}".to_vec());
    let len = bytes.len();
    let payload = if is_head {
        Body::empty()
    } else {
        Body::from(bytes)
    };
    let mut resp = (status, payload).into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    if let Ok(v) = HeaderValue::from_str(&len.to_string()) {
        h.insert(header::CONTENT_LENGTH, v);
    }
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; frame-ancestors 'none'"),
    );
    if let Some(conn) = connection
        && let Ok(v) = HeaderValue::from_str(conn)
    {
        h.insert(header::CONNECTION, v);
    }
    resp
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}
