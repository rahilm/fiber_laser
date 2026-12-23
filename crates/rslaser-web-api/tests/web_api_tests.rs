//! Exhaustive security, protocol, hardening, and SVG-cache tests for `rslaser-web-api`.
//!
//! Written test-first against the public API derived from `rebuild/rslaser/web/`,
//! `rebuild/rslaser/api/`, `test_web_monitor.py`, `test_web_hardening.py`, and
//! `tests/safety/test_automation_api.py`.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rslaser_web_api::{
    AutomationConfig, AutomationServer, CONTROL_WORDS, DEFAULT_API_PORT, DEFAULT_MONITOR_PORT,
    LABEL_IDS, MAX_CONNECTIONS, MAX_PER_CLIENT, MAX_UPLOAD, MAX_WS, MonitorConfig, MonitorServer,
    PREFIX, RATE_BURST, RATE_PER_S, SheetSvgCache, SvgContour, SvgDocument, SvgPart, SvgPoint,
    SvgSegment, WS_PING_S, ct_eq_token, local_addresses, new_token, openapi, render_page,
    sanitize_log_text, sheet_svg,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const API_TOKEN: &str = "tttttttttttttttttttttttttttttttt"; // 32 chars

// =============================================================================
// Minimal raw HTTP/1.1 + RFC 6455 test client (zero extra dev-dependencies)
// =============================================================================

struct HttpResponse {
    status: u16,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl HttpResponse {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    fn body_str(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|e| panic!("invalid JSON body ({e}): {}", self.body_str()))
    }
}

fn http_req(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
) -> HttpResponse {
    let mut stream = TcpStream::connect(addr).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(10)))
        .unwrap();

    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n");
    let mut has_cl = false;
    let mut has_te = false;
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("content-length") {
            has_cl = true;
        }
        if k.eq_ignore_ascii_case("transfer-encoding") {
            has_te = true;
        }
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(b) = body
        && !has_cl
        && !has_te
    {
        req.push_str(&format!("Content-Length: {}\r\n", b.len()));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).expect("write headers");
    if let Some(b) = body {
        stream.write_all(b).expect("write body");
    }
    stream.flush().unwrap();

    read_http_response(stream, method == "HEAD")
}

fn read_http_response(stream: TcpStream, is_head: bool) -> HttpResponse {
    let mut reader = BufReader::new(stream);
    let mut status_line = String::new();
    reader.read_line(&mut status_line).expect("read status");
    let status_line_trim = status_line.trim_end().to_string();
    let status: u16 = status_line_trim
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| panic!("bad status line: {status_line_trim:?}"));

    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).expect("read header");
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let mut body = Vec::new();
    if !is_head {
        if let Some(cl) = headers
            .get("content-length")
            .and_then(|v| v.parse::<usize>().ok())
        {
            body.resize(cl, 0);
            reader.read_exact(&mut body).expect("read exact body");
        } else {
            let _ = reader.read_to_end(&mut body);
        }
    }

    HttpResponse {
        status,
        headers,
        body,
    }
}

fn raw_exchange(addr: SocketAddr, data: &[u8]) -> Vec<u8> {
    let mut s = TcpStream::connect(addr).expect("connect raw");
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
    s.write_all(data).expect("write raw");
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match s.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => out.extend_from_slice(&buf[..n]),
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                break;
            }
            Err(_) => break,
        }
    }
    out
}

fn wait_until<F: Fn() -> bool>(cond: F, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if cond() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    cond()
}

fn b64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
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
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn sha1_rfc6455_accept(key: &str) -> String {
    // Minimal SHA-1 for RFC 6455 Sec-WebSocket-Accept test verification.
    let mut msg = format!("{}258EAFA5-E914-47DA-95CA-C5AB0DC85B11", key.trim()).into_bytes();
    let bit_len = (msg.len() as u64) * 8;
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    for chunk in msg.chunks(64) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A827999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDCu32),
                _ => (b ^ c ^ d, 0xCA62C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }
    let mut digest = [0u8; 20];
    for (i, val) in h.iter().enumerate() {
        digest[i * 4..i * 4 + 4].copy_from_slice(&val.to_be_bytes());
    }
    b64_encode(&digest)
}

fn ws_handshake(
    addr: SocketAddr,
    token: &str,
    use_query: bool,
) -> (
    BufReader<TcpStream>,
    String,
    HashMap<String, String>,
    String,
) {
    let mut s = TcpStream::connect(addr).expect("ws connect");
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s.set_write_timeout(Some(Duration::from_secs(5))).unwrap();
    let key = "dGhlIHNhbXBsZSBub25jZQ==".to_string(); // 16 decoded bytes
    let path = if use_query {
        format!("/api/v1/ws?token={token}")
    } else {
        "/api/v1/ws".to_string()
    };
    let auth_hdr = if use_query {
        String::new()
    } else {
        format!("Authorization: Bearer {token}\r\n")
    };
    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n{auth_hdr}\r\n"
    );
    s.write_all(req.as_bytes()).expect("ws write handshake");
    let mut reader = BufReader::new(s);
    let mut status_line = String::new();
    reader.read_line(&mut status_line).expect("ws status line");
    let mut headers = HashMap::new();
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).expect("ws header");
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    (reader, status_line, headers, key)
}

fn ws_read_frame(reader: &mut BufReader<TcpStream>) -> (u8, Vec<u8>) {
    let mut head = [0u8; 2];
    reader.read_exact(&mut head).expect("ws frame header");
    let opcode = head[0] & 0x0f;
    let masked = (head[1] & 0x80) != 0;
    let mut len = (head[1] & 0x7f) as usize;
    if len == 126 {
        let mut ext = [0u8; 2];
        reader.read_exact(&mut ext).expect("ws ext16");
        len = u16::from_be_bytes(ext) as usize;
    } else if len == 127 {
        let mut ext = [0u8; 8];
        reader.read_exact(&mut ext).expect("ws ext64");
        len = u64::from_be_bytes(ext) as usize;
    }
    let mask = if masked {
        let mut m = [0u8; 4];
        reader.read_exact(&mut m).expect("ws mask");
        Some(m)
    } else {
        None
    };
    let mut payload = vec![0u8; len];
    if len > 0 {
        reader.read_exact(&mut payload).expect("ws payload");
    }
    if let Some(m) = mask {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= m[i % 4];
        }
    }
    (opcode, payload)
}

fn ws_encode_frame(opcode: u8, payload: &[u8], masked: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 14);
    out.push(0x80 | (opcode & 0x0f));
    let mask_bit = if masked { 0x80 } else { 0x00 };
    if payload.len() < 126 {
        out.push(mask_bit | payload.len() as u8);
    } else if payload.len() < 65536 {
        out.push(mask_bit | 126);
        out.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    } else {
        out.push(mask_bit | 127);
        out.extend_from_slice(&(payload.len() as u64).to_be_bytes());
    }
    if masked {
        let mask = [0x12u8, 0x34, 0x56, 0x78];
        out.extend_from_slice(&mask);
        for (i, b) in payload.iter().enumerate() {
            out.push(*b ^ mask[i % 4]);
        }
    } else {
        out.extend_from_slice(payload);
    }
    out
}

fn make_square_part(x: f64, y: f64) -> SvgPart {
    SvgPart::new(vec![SvgContour::new(
        true,
        vec![
            SvgSegment::Line {
                start: SvgPoint { x, y },
                end: SvgPoint { x: x + 10.0, y },
            },
            SvgSegment::Line {
                start: SvgPoint { x: x + 10.0, y },
                end: SvgPoint {
                    x: x + 10.0,
                    y: y + 10.0,
                },
            },
            SvgSegment::Line {
                start: SvgPoint {
                    x: x + 10.0,
                    y: y + 10.0,
                },
                end: SvgPoint { x, y: y + 10.0 },
            },
            SvgSegment::Line {
                start: SvgPoint { x, y: y + 10.0 },
                end: SvgPoint { x, y },
            },
        ],
    )])
}

fn start_monitor(mut cfg: MonitorConfig) -> MonitorServer {
    if cfg.token.is_empty() {
        cfg.token = new_token();
    }
    let srv = MonitorServer::new(cfg)
        .expect("monitor config")
        .start()
        .expect("monitor start");
    srv.publish(
        json!({
            "state": "RUNNING",
            "kind": "running",
            "progress": 0.5,
            "job": "flange.chf",
            "alarms": [{"text": "X servo", "remedy": "check the drive"}],
            "queue": ["a 1/2"]
        }),
        Some("<svg xmlns='http://www.w3.org/2000/svg'/>".to_string()),
    );
    srv
}

fn default_api_cfg() -> AutomationConfig {
    let mut cfg = AutomationConfig::new("127.0.0.1", 0, API_TOKEN);
    cfg.rate_per_s = 0.0;
    cfg.allow_queue = true;
    cfg
}

// =============================================================================
// Constants & helper tests
// =============================================================================

#[test]
fn default_constants_match_spec() {
    assert_eq!(DEFAULT_MONITOR_PORT, 8765);
    assert_eq!(DEFAULT_API_PORT, 8766);
    assert_eq!(MAX_CONNECTIONS, 16);
    assert_eq!(MAX_PER_CLIENT, 4);
    assert_eq!(RATE_PER_S, 5.0);
    assert_eq!(RATE_BURST, 20.0);
    assert_eq!(PREFIX, "/api/v1");
    assert_eq!(MAX_UPLOAD, 20 * 1024 * 1024);
    assert_eq!(MAX_WS, 4);
    assert_eq!(WS_PING_S, 15.0);
    assert_eq!(CONTROL_WORDS.len(), 25);
    assert_eq!(LABEL_IDS.len(), 18);
    // Spot-check exact words from rebuild/rslaser/api/server.py
    for w in [
        "start", "stop", "hold", "pause", "resume", "continue", "arm", "disarm", "move", "jog",
        "home", "frame", "dry_run", "fire", "laser", "reset", "approve", "estop", "e-stop",
        "abort", "run", "cancel", "skip", "outputs", "gas",
    ] {
        assert!(CONTROL_WORDS.contains(&w), "missing control word {w}");
    }
    assert!(local_addresses().contains(&"127.0.0.1".to_string()));
}

#[test]
fn constant_time_token_check_and_log_sanitization() {
    let tok = new_token();
    assert!(tok.len() >= 22);
    assert!(ct_eq_token(&tok, &tok));
    assert!(!ct_eq_token("", &tok));
    assert!(!ct_eq_token(&tok[..tok.len() - 1], &tok));
    let mut flipped = tok.clone().into_bytes();
    flipped[0] ^= 1;
    let flipped_s = String::from_utf8_lossy(&flipped);
    assert!(!ct_eq_token(&flipped_s, &tok));

    let line = format!("GET /api/v1/ws?token={tok}&foo=1 HTTP/1.1");
    let clean = sanitize_log_text(&line);
    assert!(!clean.contains(&tok));
    assert!(clean.contains("?token=<token>&foo=1"));

    let line2 = format!("GET /status.json?t={tok} HTTP/1.1");
    let clean2 = sanitize_log_text(&line2);
    assert!(!clean2.contains(&tok));
    assert!(clean2.contains("?t=<token>"));
}

// =============================================================================
// LAN Monitor tests
// =============================================================================

#[test]
fn monitor_token_required_and_security_headers() {
    let mut cfg = MonitorConfig::new("127.0.0.1", 0, new_token());
    cfg.rate_burst = 1000.0;
    let srv = start_monitor(cfg);
    let addr = srv.address();
    let t = srv.token().to_string();

    assert_eq!(http_req(addr, "GET", "/", &[], None).status, 403);
    assert_eq!(http_req(addr, "GET", "/status.json", &[], None).status, 403);
    let wrong = format!("/status.json?t=wrong{}", &t[5..]);
    assert_eq!(http_req(addr, "GET", &wrong, &[], None).status, 403);
    assert_eq!(
        http_req(addr, "GET", "/sheet.svg?t=", &[], None).status,
        403
    );
    assert_eq!(srv.metrics().refused, 4);

    let r = http_req(addr, "GET", &format!("/status.json?t={t}"), &[], None);
    assert_eq!(r.status, 200);
    assert_eq!(r.header("cache-control"), Some("no-store"));
    assert_eq!(r.header("referrer-policy"), Some("no-referrer"));
    assert_eq!(r.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(r.header("x-frame-options"), Some("DENY"));
    let snap = r.json();
    assert_eq!(snap["state"], "RUNNING");
    assert!(snap["published"].as_f64().unwrap() > 0.0);

    let health = http_req(addr, "GET", "/health", &[], None);
    assert_eq!(health.status, 200);
    assert_eq!(health.body, b"ok\n");

    srv.stop();
    assert!(!srv.running());
}

#[test]
fn monitor_no_state_changing_endpoints() {
    let mut cfg = MonitorConfig::new("127.0.0.1", 0, new_token());
    cfg.rate_burst = 1000.0;
    let srv = start_monitor(cfg);
    let addr = srv.address();
    let t = srv.token().to_string();

    for method in ["POST", "PUT", "PATCH", "DELETE", "OPTIONS", "TRACE"] {
        for path in [
            "/".to_string(),
            format!("/?t={t}"),
            format!("/status.json?t={t}"),
            format!("/start?t={t}"),
            format!("/stop?t={t}"),
        ] {
            let r = http_req(addr, method, &path, &[], Some(b"{}"));
            assert_eq!(r.status, 405, "{method} {path}");
            assert_eq!(r.header("allow"), Some("GET, HEAD"), "{method} {path}");
        }
    }
    for path in ["/start", "/stop", "/hold", "/api/run", "/../etc/passwd"] {
        let r = http_req(addr, "GET", &format!("{path}?t={t}"), &[], None);
        assert_eq!(r.status, 404, "{path}");
    }
    let head = http_req(addr, "HEAD", &format!("/status.json?t={t}"), &[], None);
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty());

    srv.stop();
}

#[test]
fn monitor_page_is_self_contained_with_strict_nonce_csp_and_xss_safe() {
    let mut cfg = MonitorConfig::new("127.0.0.1", 0, new_token());
    cfg.rate_burst = 1000.0;
    let srv = start_monitor(cfg);
    let addr = srv.address();

    let r = http_req(addr, "GET", &format!("/?t={}", srv.token()), &[], None);
    assert_eq!(r.status, 200);
    assert!(r.header("content-type").unwrap().starts_with("text/html"));
    let csp = r.header("content-security-policy").unwrap();
    let nonce_start = csp.find("'nonce-").expect("nonce in CSP") + 7;
    let nonce_end = nonce_start + csp[nonce_start..].find('\'').unwrap();
    let nonce = &csp[nonce_start..nonce_end];
    assert!(nonce.len() >= 12);
    let page = r.body_str();
    assert!(page.contains(&format!("<script nonce=\"{nonce}\">")));
    assert!(page.contains(&format!("<style nonce=\"{nonce}\">")));
    assert!(csp.contains("form-action 'none'"));
    assert!(csp.contains("frame-ancestors 'none'"));
    assert!(csp.contains("base-uri 'none'"));
    assert!(!page.contains("<form"));
    assert!(!page.contains("<button"));
    assert!(!page.contains("<input"));
    assert!(!page.contains("http://"));
    assert!(!page.contains("https://"));
    assert!(page.contains("name=\"viewport\""));

    let evil = "</script><script>alert(1)</script><!--";
    let rendered = render_page(
        &json!({
            "state": "<b>x</b>",
            "labels": {"web.title": evil, "web.offline": evil}
        }),
        "tok123456789",
        "testnonce",
        2.0,
    );
    assert!(!rendered.contains("<b>x</b>"));
    assert!(rendered.contains("&lt;b&gt;x&lt;/b&gt;"));
    let after_script = rendered
        .split("<script nonce=\"testnonce\">")
        .nth(1)
        .unwrap();
    assert_eq!(after_script.matches("</script>").count(), 1);
    assert!(!after_script.contains("<!--"));
    assert!(after_script.contains("\\u003c/script>"));

    srv.stop();
}

#[test]
fn monitor_token_length_validation_and_url() {
    let bad = MonitorConfig::new("127.0.0.1", 0, "short");
    assert!(MonitorServer::new(bad).is_err());

    let tok = new_token();
    let srv = MonitorServer::new(MonitorConfig::new("127.0.0.1", 0, tok.clone()))
        .unwrap()
        .start()
        .unwrap();
    assert_eq!(srv.address().ip().to_string(), "127.0.0.1");
    let url = srv.url(None);
    assert!(url.starts_with("http://127.0.0.1:"));
    assert!(url.contains(&tok));
    srv.stop();
}

#[test]
fn monitor_svg_endpoint_and_sheet_svg_cache() {
    let mut cfg = MonitorConfig::new("127.0.0.1", 0, new_token());
    cfg.rate_burst = 1000.0;
    let srv = start_monitor(cfg);
    let r = http_req(
        srv.address(),
        "GET",
        &format!("/sheet.svg?t={}", srv.token()),
        &[],
        None,
    );
    assert_eq!(r.status, 200);
    assert!(
        r.header("content-type")
            .unwrap()
            .starts_with("image/svg+xml")
    );
    assert!(r.body_str().starts_with("<svg"));
    assert_eq!(
        r.header("content-security-policy"),
        Some("default-src 'none'; style-src 'unsafe-inline'")
    );
    srv.stop();

    let circ = SvgPart::new(vec![SvgContour::new(
        true,
        vec![SvgSegment::Arc {
            start: SvgPoint { x: 50.0, y: 5.0 },
            end: SvgPoint { x: 50.0, y: 5.0 },
            center: SvgPoint { x: 45.0, y: 5.0 },
            cw: true,
        }],
    )]);
    let mut doc = SvgDocument::new(vec![
        make_square_part(0.0, 0.0),
        make_square_part(20.0, 0.0),
        circ,
    ]);
    let svg = sheet_svg(
        &doc,
        &[0],
        Some(1),
        Some((25.0, 5.0)),
        480,
        Some((0.0, 0.0, 100.0, 50.0)),
    );
    assert_eq!(svg.matches("class=\"done\"").count(), 1);
    assert_eq!(svg.matches("class=\"cur\"").count(), 1);
    assert_eq!(svg.matches("class=\"todo\"").count(), 1);
    assert!(svg.contains("class=\"head\""));
    assert!(svg.contains("class=\"sheet\""));
    assert!(!svg.contains("<script"));

    let mut cache = SheetSvgCache::new(0.25);
    let a = cache.render(
        &doc,
        &[0, 1],
        Some(2),
        Some((5.0, 5.0)),
        480,
        Some((0.0, 0.0, 200.0, 50.0)),
    );
    assert_eq!(cache.builds, 1);
    let b = cache.render(
        &doc,
        &[1, 0],
        Some(2),
        Some((5.0, 5.0)),
        480,
        Some((0.0, 0.0, 200.0, 50.0)),
    );
    assert_eq!(a, b);
    assert_eq!(cache.builds, 1);
    // Moving only head does not rebuild the body
    let c = cache.render(
        &doc,
        &[0, 1],
        Some(2),
        Some((6.0, 5.0)),
        480,
        Some((0.0, 0.0, 200.0, 50.0)),
    );
    assert_eq!(cache.builds, 1);
    assert_eq!(
        c,
        sheet_svg(
            &doc,
            &[0, 1],
            Some(2),
            Some((6.0, 5.0)),
            480,
            Some((0.0, 0.0, 200.0, 50.0)),
        )
    );
    // Changing done/current rebuilds body without re-flattening unchanged parts
    let misses_before = cache.misses;
    let d = cache.render(
        &doc,
        &[0, 1, 2],
        Some(1),
        Some((6.0, 5.0)),
        480,
        Some((0.0, 0.0, 200.0, 50.0)),
    );
    assert_eq!(cache.builds, 2);
    assert_eq!(cache.misses, misses_before);
    assert_eq!(
        d,
        sheet_svg(
            &doc,
            &[0, 1, 2],
            Some(1),
            Some((6.0, 5.0)),
            480,
            Some((0.0, 0.0, 200.0, 50.0)),
        )
    );

    // Edit within verify_s is deferred until verify_s elapses
    doc.parts[0] = make_square_part(0.0, 40.0);
    let cached_during_window = cache.render(
        &doc,
        &[0, 1, 2],
        Some(1),
        Some((6.0, 5.0)),
        480,
        Some((0.0, 0.0, 200.0, 50.0)),
    );
    assert_eq!(cached_during_window, d);
    std::thread::sleep(Duration::from_millis(300));
    let after_verify = cache.render(
        &doc,
        &[0, 1, 2],
        Some(1),
        Some((6.0, 5.0)),
        480,
        Some((0.0, 0.0, 200.0, 50.0)),
    );
    assert_ne!(after_verify, d);
    assert_eq!(
        after_verify,
        sheet_svg(
            &doc,
            &[0, 1, 2],
            Some(1),
            Some((6.0, 5.0)),
            480,
            Some((0.0, 0.0, 200.0, 50.0)),
        )
    );
}

#[test]
fn monitor_rate_limit_per_client() {
    let mut cfg = MonitorConfig::new("127.0.0.1", 0, new_token());
    cfg.rate_per_s = 1.0;
    cfg.rate_burst = 3.0;
    let srv = start_monitor(cfg);
    let path = format!("/status.json?t={}", srv.token());

    let mut codes = Vec::new();
    let mut retry_after = None;
    for _ in 0..6 {
        let r = http_req(srv.address(), "GET", &path, &[], None);
        if r.status == 429 && retry_after.is_none() {
            retry_after = r.header("retry-after").map(str::to_string);
        }
        codes.push(r.status);
    }
    assert_eq!(&codes[..3], &[200, 200, 200]);
    assert!(codes[3..].contains(&429), "codes={codes:?}");
    assert_eq!(retry_after.as_deref(), Some("1"));
    assert!(srv.metrics().limited >= 1);

    std::thread::sleep(Duration::from_millis(1150));
    assert_eq!(http_req(srv.address(), "GET", &path, &[], None).status, 200);
    srv.stop();
}

#[test]
fn monitor_connection_caps_global_and_per_client() {
    let mut cfg = MonitorConfig::new("127.0.0.1", 0, new_token());
    cfg.timeout_s = 1.5;
    cfg.max_connection_s = 8.0;
    cfg.max_connections = 8;
    cfg.max_per_client = 100;
    let srv = start_monitor(cfg);
    let addr = srv.address();

    let mut socks = Vec::new();
    for _ in 0..32 {
        let mut s = TcpStream::connect(addr).expect("connect");
        let _ = s.set_read_timeout(Some(Duration::from_millis(100)));
        s.write_all(b"GET /status.json?t=").unwrap();
        socks.push(s);
    }
    assert!(wait_until(
        || {
            let m = srv.metrics();
            m.admitted + m.rejected >= 32
        },
        Duration::from_secs(5)
    ));
    let m = srv.metrics();
    assert_eq!(m.admitted + m.rejected, 32);
    assert!(m.peak_connections <= 8, "peak={}", m.peak_connections);
    assert!(m.rejected >= 24, "rejected={}", m.rejected);

    let mut saw_503 = 0;
    for s in &mut socks {
        // On macOS/BSD XNU, `setsockopt(SO_RCVTIMEO)` returns `EINVAL` if the peer has already
        // sent 503 and closed; buffered 503 bytes remain readable without blocking.
        let _ = s.set_read_timeout(Some(Duration::from_millis(100)));
        let mut buf = [0u8; 64];
        if let Ok(n) = s.read(&mut buf)
            && buf[..n].starts_with(b"HTTP/1.1 503")
        {
            saw_503 += 1;
        }
    }
    assert!(
        saw_503 >= m.rejected.saturating_sub(2),
        "saw_503={saw_503}, rejected={}",
        m.rejected
    );
    drop(socks);
    assert!(wait_until(
        || srv.connections() == 0,
        Duration::from_secs(4)
    ));
    assert_eq!(
        http_req(
            addr,
            "GET",
            &format!("/status.json?t={}", srv.token()),
            &[],
            None
        )
        .status,
        200
    );
    srv.stop();

    // Per-client cap = 2
    let mut cfg2 = MonitorConfig::new("127.0.0.1", 0, new_token());
    cfg2.timeout_s = 1.5;
    cfg2.max_connections = 16;
    cfg2.max_per_client = 2;
    let srv2 = start_monitor(cfg2);
    let mut held = Vec::new();
    for _ in 0..4 {
        let mut s = TcpStream::connect(srv2.address()).unwrap();
        s.write_all(b"GET /").unwrap();
        held.push(s);
    }
    assert!(wait_until(
        || srv2.metrics().rejected >= 2,
        Duration::from_secs(4)
    ));
    assert!(srv2.connections() <= 2);
    drop(held);
    srv2.stop();
}

#[test]
fn monitor_slow_client_reaped_at_lifetime() {
    let mut cfg = MonitorConfig::new("127.0.0.1", 0, new_token());
    cfg.timeout_s = 0.6;
    cfg.max_connection_s = 0.9;
    let srv = start_monitor(cfg);
    let mut s = TcpStream::connect(srv.address()).unwrap();
    s.set_read_timeout(Some(Duration::from_millis(180)))
        .unwrap();
    let t0 = Instant::now();
    let mut closed = false;
    let req = format!("GET /status.json?t={}", srv.token());
    for ch in req.bytes() {
        if s.write_all(&[ch]).is_err() {
            closed = true;
            break;
        }
        let mut buf = [0u8; 32];
        match s.read(&mut buf) {
            Ok(0) => {
                closed = true;
                break;
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(_) => {
                closed = true;
                break;
            }
            Ok(_) => {}
        }
        if t0.elapsed() > Duration::from_secs(4) {
            break;
        }
    }
    assert!(
        closed && t0.elapsed() < Duration::from_secs(3),
        "elapsed={:?}",
        t0.elapsed()
    );
    assert!(wait_until(
        || srv.connections() == 0 && srv.metrics().reaped >= 1,
        Duration::from_secs(3)
    ));
    srv.stop();
}

// =============================================================================
// Automation API tests
// =============================================================================

#[test]
fn api_auth_and_token_min_length() {
    assert!(AutomationServer::new(AutomationConfig::new("127.0.0.1", 0, "short")).is_err());

    let calls = Arc::new(Mutex::new(Vec::<(Value, String)>::new()));
    let calls_cb = calls.clone();
    let srv = AutomationServer::new(default_api_cfg())
        .unwrap()
        .with_submit(Arc::new(move |req, client| {
            calls_cb.lock().unwrap().push((req, client.to_string()));
            Ok(json!({"id": "x1", "status": "pending_approval"}))
        }))
        .start()
        .unwrap();
    let addr = srv.address();

    assert_eq!(
        http_req(addr, "GET", "/api/v1/health", &[], None).status,
        200
    );
    let spec = http_req(addr, "GET", "/api/v1/openapi.json", &[], None);
    assert_eq!(spec.status, 200);
    let spec_json = spec.json();
    assert!(spec_json["openapi"].as_str().unwrap().starts_with("3.1"));
    assert!(spec_json["paths"]["/queue"].is_object());

    for path in ["/api/v1/status", "/api/v1/queue", "/api/v1/events"] {
        for tok in [
            "",
            "wrong",
            &API_TOKEN[..API_TOKEN.len() - 1],
            "ttttttttttttttttttttttttttttttttx",
        ] {
            let hdrs = if tok.is_empty() {
                vec![]
            } else {
                vec![("Authorization", tok)]
            };
            let auth_val = format!("Bearer {tok}");
            let r = if hdrs.is_empty() {
                http_req(addr, "GET", path, &[], None)
            } else {
                http_req(addr, "GET", path, &[("Authorization", &auth_val)], None)
            };
            assert_eq!(r.status, 401, "{path} {tok}");
            assert_eq!(r.json()["error"]["code"], "unauthorized");
            assert_eq!(
                r.header("www-authenticate"),
                Some("Bearer realm=\"rslaser\"")
            );
        }
        let ok = http_req(
            addr,
            "GET",
            path,
            &[("Authorization", &format!("Bearer {API_TOKEN}"))],
            None,
        );
        assert_eq!(ok.status, 200, "{path}");
    }

    // REST does NOT accept ?token= in URL
    let q_rest = http_req(
        addr,
        "GET",
        &format!("/api/v1/status?token={API_TOKEN}"),
        &[],
        None,
    );
    assert_eq!(q_rest.status, 401);

    // POST /queue without token is refused and never invokes submit
    let unauth_post = http_req(
        addr,
        "POST",
        "/api/v1/queue",
        &[("Content-Type", "application/json")],
        Some(br#"{"path":"x.dxf"}"#),
    );
    assert_eq!(unauth_post.status, 401);
    assert!(calls.lock().unwrap().is_empty());

    // Bad WS token -> 401
    let (_r, st, _, _) = ws_handshake(addr, "nope", true);
    assert!(st.contains("401"), "status={st}");

    srv.stop();
}

#[test]
fn api_all_25_control_words_refused_403_no_remote_control() {
    let calls = Arc::new(Mutex::new(0usize));
    let calls_cb = calls.clone();
    let srv = AutomationServer::new(default_api_cfg())
        .unwrap()
        .with_submit(Arc::new(move |_req, _client| {
            *calls_cb.lock().unwrap() += 1;
            Ok(json!({"id": "x1", "status": "pending_approval"}))
        }))
        .start()
        .unwrap();
    let addr = srv.address();
    let auth = format!("Bearer {API_TOKEN}");

    for word in CONTROL_WORDS {
        for method in ["GET", "POST", "PUT", "PATCH", "DELETE"] {
            let body = if matches!(method, "POST" | "PUT" | "PATCH") {
                Some(&b"{}"[..])
            } else {
                None
            };
            let r = http_req(
                addr,
                method,
                &format!("/api/v1/{word}"),
                &[
                    ("Authorization", &auth),
                    ("Content-Type", "application/json"),
                ],
                body,
            );
            assert_eq!(r.status, 403, "{method} /api/v1/{word}");
            assert_eq!(
                r.json()["error"]["code"],
                "no_remote_control",
                "{method} /api/v1/{word}"
            );
        }
    }
    for nested in [
        "/api/v1/machine/start",
        "/api/v1/outputs/gas",
        "/api/v1/queue/abc/approve",
    ] {
        let r = http_req(
            addr,
            "POST",
            nested,
            &[("Authorization", &auth)],
            Some(b"{}"),
        );
        assert_eq!(r.status, 403, "{nested}");
        assert_eq!(r.json()["error"]["code"], "no_remote_control");
    }
    assert_eq!(*calls.lock().unwrap(), 0);
    srv.stop();
}

#[test]
fn api_read_only_matrix_and_refused_body_drain() {
    let srv = AutomationServer::new(default_api_cfg())
        .unwrap()
        .with_submit(Arc::new(|_req, _client| {
            panic!("submit must never be called by read-only matrix");
        }))
        .start()
        .unwrap();
    let addr = srv.address();
    let auth = format!("Bearer {API_TOKEN}");

    let paths = [
        "/",
        "/api",
        "/api/v1",
        "/api/v1/status",
        "/api/v1/queue",
        "/api/v1/events",
        "/api/v1/ws",
        "/api/v1/health",
        "/api/v1/openapi.json",
        "/api/v1/queue/abc",
        "/status.json",
    ];
    let methods = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"];
    for path in paths {
        for method in methods {
            if method == "POST" && path == "/api/v1/queue" {
                continue;
            }
            let body = if matches!(method, "POST" | "PUT" | "PATCH") {
                Some(&b"{}"[..])
            } else {
                None
            };
            let r = http_req(
                addr,
                method,
                path,
                &[
                    ("Authorization", &auth),
                    ("Content-Type", "application/json"),
                ],
                body,
            );
            if matches!(method, "GET" | "HEAD")
                && matches!(
                    path,
                    "/api/v1/status"
                        | "/api/v1/queue"
                        | "/api/v1/events"
                        | "/api/v1/health"
                        | "/api/v1/openapi.json"
                )
            {
                assert_eq!(r.status, 200, "{method} {path}");
            } else {
                assert!(
                    matches!(r.status, 400 | 403 | 404 | 405 | 426),
                    "{method} {path} -> {}",
                    r.status
                );
            }
        }
    }

    // Large refused body (60 KiB) must still receive JSON error cleanly (no TCP reset)
    let big_body = format!("{{{}}}", " ".repeat(60_000));
    for (path, expected) in [
        ("/api/v1/arm", 403),
        ("/api/v1/status", 405),
        ("/api/v1/start", 403),
    ] {
        for method in ["POST", "PUT"] {
            let r = http_req(
                addr,
                method,
                path,
                &[
                    ("Authorization", &auth),
                    ("Content-Type", "application/json"),
                ],
                Some(big_body.as_bytes()),
            );
            assert_eq!(r.status, expected, "{method} {path}");
            assert!(r.json()["error"].is_object());
        }
    }
    srv.stop();
}

#[test]
fn api_queue_intake_validation_and_upload_limits() {
    // Queue intake disabled -> 403 queue_intake_off
    let mut off_cfg = default_api_cfg();
    off_cfg.allow_queue = false;
    let srv_off = AutomationServer::new(off_cfg).unwrap().start().unwrap();
    let auth = format!("Bearer {API_TOKEN}");
    let r = http_req(
        srv_off.address(),
        "POST",
        "/api/v1/queue",
        &[
            ("Authorization", &auth),
            ("Content-Type", "application/json"),
        ],
        Some(br#"{"path":"x.dxf"}"#),
    );
    assert_eq!(r.status, 403);
    assert_eq!(r.json()["error"]["code"], "queue_intake_off");
    srv_off.stop();

    // Queue intake enabled with upload cap
    let calls = Arc::new(Mutex::new(Vec::<(Value, String)>::new()));
    let stored = Arc::new(Mutex::new(Vec::<(String, Vec<u8>)>::new()));
    let calls_cb = calls.clone();
    let stored_cb = stored.clone();
    let mut cfg = default_api_cfg();
    cfg.max_upload = 1000;
    let srv = AutomationServer::new(cfg)
        .unwrap()
        .with_submit(Arc::new(move |req, client| {
            calls_cb.lock().unwrap().push((req, client.to_string()));
            Ok(json!({"id": "job-1", "status": "pending_approval", "source": "api"}))
        }))
        .with_upload(Arc::new(move |name, data| {
            stored_cb.lock().unwrap().push((name.to_string(), data));
            Ok(format!("/intake/{name}"))
        }))
        .start()
        .unwrap();
    let addr = srv.address();

    assert_eq!(
        http_req(
            addr,
            "POST",
            "/api/v1/queue",
            &[("Authorization", &auth), ("Content-Type", "text/plain")],
            Some(br#"{"path":"x.dxf"}"#),
        )
        .status,
        415
    );
    assert_eq!(
        http_req(
            addr,
            "POST",
            "/api/v1/queue",
            &[
                ("Authorization", &auth),
                ("Content-Type", "application/json"),
            ],
            Some(b"{nope"),
        )
        .status,
        400
    );
    assert_eq!(
        http_req(
            addr,
            "POST",
            "/api/v1/queue",
            &[
                ("Authorization", &auth),
                ("Content-Type", "application/json"),
            ],
            Some(b"[1, 2]"),
        )
        .status,
        400
    );

    // Chunked transfer encoding -> 411
    let chunked = format!(
        "POST /api/v1/queue HTTP/1.1\r\nHost: x\r\nAuthorization: {auth}\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n{{}}\r\n0\r\n\r\n"
    );
    assert!(raw_exchange(addr, chunked.as_bytes()).starts_with(b"HTTP/1.1 411"));

    // Oversized Content-Length -> 413
    let huge = format!(
        "POST /api/v1/queue HTTP/1.1\r\nHost: x\r\nAuthorization: {auth}\r\nContent-Type: application/json\r\nContent-Length: 999999999\r\n\r\n{{"
    );
    assert!(raw_exchange(addr, huge.as_bytes()).starts_with(b"HTTP/1.1 413"));

    // Valid path submission -> 202 pending_approval + intake_submitted event
    let ok_path = br#"{"path":"x.dxf","quantity":2}"#;
    let r = http_req(
        addr,
        "POST",
        "/api/v1/queue",
        &[
            ("Authorization", &auth),
            ("Content-Type", "application/json"),
        ],
        Some(ok_path),
    );
    assert_eq!(r.status, 202);
    assert_eq!(r.header("location"), Some("/api/v1/queue"));
    assert_eq!(r.json()["status"], "pending_approval");
    assert_eq!(calls.lock().unwrap().len(), 1);
    assert_eq!(calls.lock().unwrap()[0].1, "127.0.0.1");

    // Valid base64 upload
    let ok_up = json!({
        "filename": "a.dxf",
        "content_base64": b64_encode(b"0\nEOF\n")
    })
    .to_string();
    assert_eq!(
        http_req(
            addr,
            "POST",
            "/api/v1/queue",
            &[
                ("Authorization", &auth),
                ("Content-Type", "application/json"),
            ],
            Some(ok_up.as_bytes()),
        )
        .status,
        202
    );
    assert_eq!(stored.lock().unwrap().len(), 1);
    assert_eq!(stored.lock().unwrap()[0].1, b"0\nEOF\n");

    // Decoded upload > max_upload -> 413
    let too_big = json!({
        "filename": "big.dxf",
        "content_base64": b64_encode(&vec![b'x'; 1001])
    })
    .to_string();
    assert_eq!(
        http_req(
            addr,
            "POST",
            "/api/v1/queue",
            &[
                ("Authorization", &auth),
                ("Content-Type", "application/json"),
            ],
            Some(too_big.as_bytes()),
        )
        .status,
        413
    );

    // Invalid base64 -> 400
    let bad_b64 = r#"{"filename":"a.dxf","content_base64":"%%%"}"#;
    assert_eq!(
        http_req(
            addr,
            "POST",
            "/api/v1/queue",
            &[
                ("Authorization", &auth),
                ("Content-Type", "application/json"),
            ],
            Some(bad_b64.as_bytes()),
        )
        .status,
        400
    );

    // Both path and content_base64 -> 400
    let both = r#"{"filename":"a.dxf","content_base64":"AAAA","path":"/etc/x.dxf"}"#;
    assert_eq!(
        http_req(
            addr,
            "POST",
            "/api/v1/queue",
            &[
                ("Authorization", &auth),
                ("Content-Type", "application/json"),
            ],
            Some(both.as_bytes()),
        )
        .status,
        400
    );

    // Verify intake_submitted events recorded
    let evs = http_req(
        addr,
        "GET",
        "/api/v1/events?after=0",
        &[("Authorization", &auth)],
        None,
    )
    .json();
    let types: Vec<&str> = evs["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["type"].as_str().unwrap())
        .collect();
    assert_eq!(types, vec!["intake_submitted", "intake_submitted"]);

    // Verify 20 MiB default upload cap refuses 20 MiB + 1 byte decoded payload
    let cfg_20m = default_api_cfg();
    assert_eq!(cfg_20m.max_upload, 20 * 1024 * 1024);
    let srv_20m = AutomationServer::new(cfg_20m)
        .unwrap()
        .with_submit(Arc::new(|_, _| {
            Ok(json!({"id": "z", "status": "pending_approval"}))
        }))
        .with_upload(Arc::new(|name, _| Ok(format!("/x/{name}"))))
        .start()
        .unwrap();
    let over_20m = json!({
        "filename": "huge.dxf",
        "content_base64": b64_encode(&vec![b'a'; 20 * 1024 * 1024 + 1])
    })
    .to_string();
    let r20 = http_req(
        srv_20m.address(),
        "POST",
        "/api/v1/queue",
        &[
            ("Authorization", &auth),
            ("Content-Type", "application/json"),
        ],
        Some(over_20m.as_bytes()),
    );
    assert_eq!(r20.status, 413);
    srv_20m.stop();
    srv.stop();
}

#[test]
fn api_events_long_poll_and_lost_count() {
    let mut cfg = default_api_cfg();
    cfg.event_buffer = 10;
    let srv = AutomationServer::new(cfg).unwrap().start().unwrap();
    let auth = format!("Bearer {API_TOKEN}");

    srv.publish_event("job_started", json!({"mode": "process", "source": "real"}));
    let e1 = http_req(
        srv.address(),
        "GET",
        "/api/v1/events?after=0",
        &[("Authorization", &auth)],
        None,
    )
    .json();
    assert_eq!(e1["events"][0]["type"], "job_started");
    assert_eq!(e1["next"], 1);
    assert_eq!(e1["lost"], 0);

    let t0 = Instant::now();
    let e2 = http_req(
        srv.address(),
        "GET",
        "/api/v1/events?after=1&wait=0.3",
        &[("Authorization", &auth)],
        None,
    )
    .json();
    assert_eq!(e2["events"].as_array().unwrap().len(), 0);
    assert_eq!(e2["next"], 1);
    assert!(t0.elapsed() >= Duration::from_millis(250));

    for i in 0..25 {
        srv.publish_event("tick", json!({"i": i}));
    }
    let e3 = http_req(
        srv.address(),
        "GET",
        "/api/v1/events?after=1&limit=500",
        &[("Authorization", &auth)],
        None,
    )
    .json();
    assert_eq!(e3["lost"], 15);
    let seqs: Vec<u64> = e3["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["seq"].as_u64().unwrap())
        .collect();
    assert_eq!(seqs, (17..=26).collect::<Vec<_>>());
    srv.stop();
}

#[test]
fn api_websocket_events_ping_pong_readonly_and_max_4_clients() {
    let mut cfg = default_api_cfg();
    cfg.ws_ping_s = 0.25;
    cfg.max_ws = 4;
    cfg.max_per_client = 8;
    let srv = AutomationServer::new(cfg).unwrap().start().unwrap();
    srv.publish_status(json!({"state": "ready", "remote_control": false}));
    srv.publish_event("job_started", json!({"source": "real"}));

    let (mut r1, st1, h1, k1) = ws_handshake(srv.address(), API_TOKEN, false);
    assert!(st1.contains("101"), "status={st1}");
    assert_eq!(
        h1.get("sec-websocket-accept").map(String::as_str),
        Some(sha1_rfc6455_accept(&k1).as_str())
    );
    let (op, hello_bytes) = ws_read_frame(&mut r1);
    assert_eq!(op, 0x1);
    let hello: Value = serde_json::from_slice(&hello_bytes).unwrap();
    assert_eq!(hello["type"], "hello");
    assert_eq!(hello["seq"], 1);
    assert_eq!(hello["status"]["state"], "ready");

    // Push event
    srv.publish_event("alarm", json!({"code": "5"}));
    let (op, ev_bytes) = ws_read_frame(&mut r1);
    assert_eq!(op, 0x1);
    let ev: Value = serde_json::from_slice(&ev_bytes).unwrap();
    assert_eq!(ev["type"], "alarm");
    assert_eq!(ev["seq"], 2);

    // Client data frame ignored; answer server ping with pong
    r1.get_mut()
        .write_all(&ws_encode_frame(0x1, br#"{"cmd":"start"}"#, true))
        .unwrap();
    let mut saw_ping = false;
    for _ in 0..4 {
        let (op, data) = ws_read_frame(&mut r1);
        if op == 0x9 {
            saw_ping = true;
            r1.get_mut()
                .write_all(&ws_encode_frame(0xA, &data, true))
                .unwrap();
            break;
        }
    }
    assert!(saw_ping, "expected server ping frame");

    // Open 3 more streams (total = 4 == MAX_WS)
    let (r2, st2, _, _) = ws_handshake(srv.address(), API_TOKEN, true);
    let (r3, st3, _, _) = ws_handshake(srv.address(), API_TOKEN, true);
    let (r4, st4, _, _) = ws_handshake(srv.address(), API_TOKEN, true);
    assert!(st2.contains("101") && st3.contains("101") && st4.contains("101"));

    // 5th stream must be rejected with 503 too_many_streams
    let (_r5, st5, _, _) = ws_handshake(srv.address(), API_TOKEN, true);
    assert!(st5.contains("503"), "expected 503 for 5th WS, got {st5}");

    drop(r4);
    drop(r3);
    drop(r2);
    drop(r1);
    assert!(wait_until(|| srv.streams() == 0, Duration::from_secs(3)));

    // Unmasked client frame closes the connection with protocol error
    let (mut ru, stu, _, _) = ws_handshake(srv.address(), API_TOKEN, true);
    assert!(stu.contains("101"));
    let _hello = ws_read_frame(&mut ru);
    ru.get_mut()
        .write_all(&ws_encode_frame(0x1, b"unmasked", false))
        .unwrap();
    let mut closed = false;
    for _ in 0..4 {
        let (op, _data) = ws_read_frame(&mut ru);
        if op == 0x8 {
            closed = true;
            break;
        }
    }
    assert!(closed, "unmasked frame must close WS");
    srv.stop();
}

#[test]
fn api_rate_limit_and_refused_503_graceful_and_openapi_flag() {
    let mut cfg = default_api_cfg();
    cfg.rate_per_s = 0.5;
    cfg.rate_burst = 3.0;
    let srv = AutomationServer::new(cfg).unwrap().start().unwrap();
    let auth = format!("Bearer {API_TOKEN}");
    let mut codes = Vec::new();
    for _ in 0..5 {
        codes.push(
            http_req(
                srv.address(),
                "GET",
                "/api/v1/status",
                &[("Authorization", &auth)],
                None,
            )
            .status,
        );
    }
    assert_eq!(&codes[..3], &[200, 200, 200]);
    assert!(codes[3..].contains(&429));
    srv.stop();

    // Refused connection over per-client cap receives HTTP 503 with Retry-After
    let mut cap_cfg = default_api_cfg();
    cap_cfg.max_per_client = 1;
    let srv2 = AutomationServer::new(cap_cfg).unwrap().start().unwrap();
    let _held = TcpStream::connect(srv2.address()).unwrap();
    std::thread::sleep(Duration::from_millis(120));
    let mut s = TcpStream::connect(srv2.address()).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    s.write_all(b"GET /api/v1/health HTTP/1.1\r\nHost: x\r\n\r\n")
        .unwrap();
    let mut out = Vec::new();
    let _ = s.read_to_end(&mut out);
    let txt = String::from_utf8_lossy(&out);
    assert!(txt.starts_with("HTTP/1.1 503"), "got: {txt:?}");
    assert!(txt.contains("Retry-After"));
    srv2.stop();

    let s_on = openapi(true);
    let s_off = openapi(false);
    assert!(
        s_off["paths"]["/queue"]["post"]["description"]
            .as_str()
            .unwrap()
            .contains("queue_intake_off")
    );
    assert!(
        !s_on["paths"]["/queue"]["post"]["description"]
            .as_str()
            .unwrap()
            .contains("queue_intake_off")
    );

    // Silence unused Sha256 import check if refactored
    let _ = Sha256::digest(b"rslaser");
}
