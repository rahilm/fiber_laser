//! `rslaser-web-api`: hardened, read-only LAN status monitor and opt-in local
//! automation REST + WebSocket API (with approval-gated queue intake only).
//!
//! Zero controller or motion-card references live in this crate.

pub mod api;
pub mod limits;
pub mod monitor;
pub mod openapi;
pub mod page;
pub mod snapshot;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum WebApiError {
    #[error("{0}")]
    InvalidToken(String),
    #[error("bind failed: {0}")]
    Bind(String),
}

pub use api::{
    ApiError, AutomationConfig, AutomationServer, CONTROL_WORDS, DEFAULT_API_PORT, EVENT_BUFFER,
    LONG_POLL_MAX_S, MAX_BODY, MAX_CLIENT_FRAME, MAX_UPLOAD, MAX_WS, PREFIX, SubmitFn, UploadFn,
    WS_LIFETIME_S, WS_PING_S,
};
pub use limits::{
    MAX_CONNECTION_S, MAX_CONNECTIONS, MAX_PER_CLIENT, RATE_BURST, RATE_PER_S, ServerMetrics,
    TIMEOUT_S, ct_eq_token, local_addresses, new_token, sanitize_log_text,
};
pub use monitor::{DEFAULT_MONITOR_PORT, MonitorConfig, MonitorServer, READ_METHODS};
pub use openapi::{OPENAPI_VERSION, openapi};
pub use page::{LABEL_IDS, labels, render_page};
pub use snapshot::{
    MAX_POINTS, SheetSvgCache, SvgContour, SvgDocument, SvgPart, SvgPoint, SvgSegment, esc,
    sheet_svg,
};
