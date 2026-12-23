//! Exhaustive tests for `rslaser-notify`: ntfy, HMAC-SHA256 webhook, SMTP
//! (no reverse-DNS `getfqdn()`), rate limiting, quiet hours, non-blocking bounded
//! queue, `SecretStore` (keyring + atomic `0600` file fallback), and `EventWiring`.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use rslaser_notify::{
    AlarmInfo, ChannelConfig, ChannelError, EventWiring, KeyringBackend, MachineEvent,
    Notification, Notifier, NotifySettings, QueueEntryInfo, SIGNATURE_HEADER, SecretStore,
    SenderFn, SmtpSecurity, make_notification, signature,
};
use serde_json::Value;

// =============================================================================
// Local loopback fake HTTP & SMTP servers
// =============================================================================

#[derive(Debug, Clone)]
struct RecordedHttpRequest {
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

struct FakeHttpServer {
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<RecordedHttpRequest>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl FakeHttpServer {
    fn start(status_code: u16) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake http");
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let reqs_bg = requests.clone();
        let stop_bg = stop.clone();

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                        let mut reader = BufReader::new(stream);
                        let mut req_line = String::new();
                        if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
                            continue;
                        }
                        let path = req_line
                            .split_whitespace()
                            .nth(1)
                            .unwrap_or("/")
                            .to_string();
                        let mut headers = HashMap::new();
                        loop {
                            let mut line = String::new();
                            let n = reader.read_line(&mut line).unwrap_or(0);
                            if n == 0 || line == "\r\n" || line == "\n" {
                                break;
                            }
                            if let Some((k, v)) = line.split_once(':') {
                                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                            }
                        }
                        let len: usize = headers
                            .get("content-length")
                            .and_then(|v| v.parse().ok())
                            .unwrap_or(0);
                        let mut body = vec![0u8; len];
                        if len > 0 {
                            let _ = reader.read_exact(&mut body);
                        }
                        reqs_bg.lock().unwrap().push(RecordedHttpRequest {
                            path,
                            headers,
                            body,
                        });
                        let reason = if status_code == 200 { "OK" } else { "Error" };
                        let resp = format!(
                            "HTTP/1.1 {status_code} {reason}\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
                        );
                        let mut s = reader.into_inner();
                        let _ = s.write_all(resp.as_bytes());
                        let _ = s.flush();
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            addr,
            requests,
            stop,
            handle: Some(handle),
        }
    }

    fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn stop(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for FakeHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[derive(Debug, Clone, Default)]
struct RecordedMail {
    ehlo: String,
    mail_from: String,
    rcpt_to: Vec<String>,
    data: String,
}

struct FakeSmtpServer {
    addr: SocketAddr,
    mails: Arc<Mutex<Vec<RecordedMail>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl FakeSmtpServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake smtp");
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let mails = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let mails_bg = mails.clone();
        let stop_bg = stop.clone();

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
                        let _ = stream.write_all(b"220 fake ESMTP\r\n");
                        let _ = stream.flush();
                        let mut reader = BufReader::new(stream.try_clone().unwrap());
                        let mut mail = RecordedMail::default();
                        loop {
                            let mut line = String::new();
                            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                                break;
                            }
                            let cmd = line.trim();
                            let up = cmd.to_ascii_uppercase();
                            if up.starts_with("EHLO ") || up.starts_with("HELO ") {
                                mail.ehlo = cmd[5..].trim().to_string();
                                let _ = stream.write_all(b"250-fake\r\n250 OK\r\n");
                            } else if up.starts_with("MAIL FROM:") {
                                mail.mail_from = cmd[10..].trim().to_string();
                                let _ = stream.write_all(b"250 OK\r\n");
                            } else if up.starts_with("RCPT TO:") {
                                mail.rcpt_to.push(cmd[8..].trim().to_string());
                                let _ = stream.write_all(b"250 OK\r\n");
                            } else if up == "DATA" {
                                let _ = stream.write_all(b"354 go\r\n");
                                let _ = stream.flush();
                                let mut data = String::new();
                                loop {
                                    let mut dl = String::new();
                                    if reader.read_line(&mut dl).unwrap_or(0) == 0
                                        || dl == ".\r\n"
                                        || dl == ".\n"
                                    {
                                        break;
                                    }
                                    data.push_str(&dl);
                                }
                                mail.data = data;
                                mails_bg.lock().unwrap().push(mail.clone());
                                mail = RecordedMail::default();
                                let _ = stream.write_all(b"250 queued\r\n");
                            } else if up == "QUIT" {
                                let _ = stream.write_all(b"221 bye\r\n");
                                let _ = stream.flush();
                                break;
                            } else {
                                let _ = stream.write_all(b"250 OK\r\n");
                            }
                            let _ = stream.flush();
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            addr,
            mails,
            stop,
            handle: Some(handle),
        }
    }

    fn port(&self) -> u16 {
        self.addr.port()
    }
}

impl Drop for FakeSmtpServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn b64_decode(s: &str) -> Vec<u8> {
    fn val(b: u8) -> u8 {
        match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => 0,
        }
    }
    let bytes: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    let mut out = Vec::new();
    for c in bytes.chunks(4) {
        if c.len() < 4 {
            break;
        }
        let n = ((val(c[0]) as u32) << 18)
            | ((val(c[1]) as u32) << 12)
            | ((val(c[2]) as u32) << 6)
            | (val(c[3]) as u32);
        out.push(((n >> 16) & 0xff) as u8);
        if c[2] != b'=' {
            out.push(((n >> 8) & 0xff) as u8);
        }
        if c[3] != b'=' {
            out.push((n & 0xff) as u8);
        }
    }
    out
}

struct FakeKeyring {
    store: Mutex<HashMap<(String, String), String>>,
    fail: bool,
}

impl FakeKeyring {
    fn new(fail: bool) -> Self {
        Self {
            store: Mutex::new(HashMap::new()),
            fail,
        }
    }
}

impl KeyringBackend for FakeKeyring {
    fn get_password(&self, service: &str, name: &str) -> Result<Option<String>, String> {
        if self.fail {
            return Err("no keyring backend".to_string());
        }
        Ok(self
            .store
            .lock()
            .unwrap()
            .get(&(service.to_string(), name.to_string()))
            .cloned())
    }

    fn set_password(&self, service: &str, name: &str, value: &str) -> Result<(), String> {
        if self.fail {
            return Err("no keyring backend".to_string());
        }
        self.store
            .lock()
            .unwrap()
            .insert((service.to_string(), name.to_string()), value.to_string());
        Ok(())
    }

    fn delete_password(&self, service: &str, name: &str) -> Result<(), String> {
        if self.fail {
            return Err("no keyring backend".to_string());
        }
        self.store
            .lock()
            .unwrap()
            .remove(&(service.to_string(), name.to_string()));
        Ok(())
    }
}

fn base_settings() -> NotifySettings {
    NotifySettings {
        enabled: true,
        min_interval_s: 0.0,
        max_per_hour: 0.0,
        ..NotifySettings::default()
    }
}

// =============================================================================
// Backend tests: ntfy, HMAC-SHA256 webhook, SMTP
// =============================================================================

#[test]
fn ntfy_headers_body_token_and_rfc2047_title() {
    let http = FakeHttpServer::start(200);
    let tmp = tempfile::tempdir().unwrap();
    let secrets = Arc::new(SecretStore::new(tmp.path().join("secrets.json"), false));
    secrets.set("notify.ntfy_token", "tk_123").unwrap();

    let mut cfg = base_settings();
    cfg.ntfy_enabled = true;
    cfg.ntfy_server = http.url();
    cfg.ntfy_topic = "shop floor".to_string();

    let notifier = Notifier::new(cfg, Some(secrets));
    assert!(notifier.emit(
        make_notification(
            "alarm",
            "Alarm 12 ≥ limit",
            "Follower alarm: check the nozzle",
            "a12",
            serde_json::json!({}),
        ),
        false,
    ));
    assert!(notifier.flush(Duration::from_secs(10)));
    notifier.close(Duration::from_secs(2));

    let reqs = http.requests.lock().unwrap();
    assert_eq!(reqs.len(), 1);
    let req = &reqs[0];
    assert_eq!(req.path, "/shop%20floor");
    assert_eq!(req.headers.get("priority").map(String::as_str), Some("5"));
    assert_eq!(
        req.headers.get("authorization").map(String::as_str),
        Some("Bearer tk_123")
    );
    assert_eq!(
        req.headers.get("tags").map(String::as_str),
        Some("rotating_light")
    );
    let title = req.headers.get("title").unwrap();
    assert!(title.starts_with("=?UTF-8?B?") && title.ends_with("?="));
    let decoded = String::from_utf8(b64_decode(&title[10..title.len() - 2])).unwrap();
    assert_eq!(decoded, "Alarm 12 ≥ limit");
    assert_eq!(req.body, b"Follower alarm: check the nozzle");
    assert_eq!(notifier.counts().sent, 1);
    assert!(notifier.results().back().unwrap().ok);
    drop(reqs);
    http.stop();
}

#[test]
fn webhook_json_and_hmac_sha256_signature() {
    let http = FakeHttpServer::start(200);
    let tmp = tempfile::tempdir().unwrap();
    let secrets = Arc::new(SecretStore::new(tmp.path().join("secrets.json"), false));
    secrets.set("notify.webhook_secret", "s3cret").unwrap();

    let mut cfg = base_settings();
    cfg.webhook_enabled = true;
    cfg.webhook_url = format!("{}/hook", http.url());
    cfg.machine_name = "Laser 1".to_string();

    let notifier = Notifier::new(cfg, Some(secrets));
    assert!(notifier.emit(
        make_notification(
            "sheet_done",
            "Sheet done",
            "flange: sheet 1/3 cut",
            "e1:1",
            serde_json::json!({"entry": "e1"}),
        ),
        false,
    ));
    assert!(notifier.flush(Duration::from_secs(10)));
    notifier.close(Duration::from_secs(2));

    let reqs = http.requests.lock().unwrap();
    assert_eq!(reqs.len(), 1);
    let req = &reqs[0];
    assert_eq!(req.path, "/hook");
    let body: Value = serde_json::from_slice(&req.body).unwrap();
    assert_eq!(body["event"], "sheet_done");
    assert_eq!(body["machine"], "Laser 1");
    assert_eq!(body["data"]["entry"], "e1");
    assert_eq!(
        req.headers.get("x-rslaser-event").map(String::as_str),
        Some("sheet_done")
    );
    let expected = signature(&req.body, "s3cret");
    assert!(expected.starts_with("sha256=") && expected.len() == 7 + 64);
    assert_eq!(
        req.headers
            .get(&SIGNATURE_HEADER.to_ascii_lowercase())
            .map(String::as_str),
        Some(expected.as_str())
    );
    drop(reqs);
    http.stop();
}

#[test]
fn email_through_local_smtp_uses_explicit_client_id() {
    let smtp = FakeSmtpServer::start();
    let mut cfg = base_settings();
    cfg.email_enabled = true;
    cfg.smtp_host = "127.0.0.1".to_string();
    cfg.smtp_port = smtp.port();
    cfg.smtp_security = SmtpSecurity::None;
    cfg.email_from = "laser@shop.example".to_string();
    cfg.email_to = "a@shop.example, b@shop.example".to_string();

    let t0 = Instant::now();
    let notifier = Notifier::new(cfg, None);
    assert!(notifier.emit(
        make_notification(
            "maintenance_due",
            "Maintenance due",
            "Lens cleaning (due)",
            "maint:lens",
            serde_json::json!({}),
        ),
        false,
    ));
    assert!(notifier.flush(Duration::from_secs(10)));
    notifier.close(Duration::from_secs(2));
    assert!(
        t0.elapsed() < Duration::from_secs(5),
        "SMTP stalled: {:?}",
        t0.elapsed()
    );

    let mails = smtp.mails.lock().unwrap();
    assert_eq!(mails.len(), 1, "results={:?}", notifier.results());
    let mail = &mails[0];
    assert!(!mail.ehlo.is_empty());
    assert!(mail.rcpt_to.iter().any(|r| r.contains("a@shop.example")));
    assert!(mail.rcpt_to.iter().any(|r| r.contains("b@shop.example")));
    assert!(mail.data.contains("Subject: Maintenance due"));
    assert!(mail.data.contains("X-Rslaser-Event: maintenance_due"));
    assert!(mail.data.contains("Lens cleaning"));
    assert!(mail.data.contains("@shop.example>"));
    assert!(notifier.results().back().unwrap().ok);
}

#[test]
fn failures_are_recorded_not_panicking() {
    let http = FakeHttpServer::start(500);
    let mut cfg = base_settings();
    cfg.webhook_enabled = true;
    cfg.webhook_url = http.url();
    cfg.ntfy_enabled = true;
    cfg.ntfy_server = "ftp://nope".to_string();
    cfg.ntfy_topic = "x".to_string();

    let notifier = Notifier::new(cfg, None);
    assert!(notifier.emit(
        make_notification(
            "job_finished",
            "Job finished",
            "x",
            "j1",
            serde_json::json!({})
        ),
        false,
    ));
    assert!(notifier.flush(Duration::from_secs(10)));
    notifier.close(Duration::from_secs(2));

    let results: HashMap<String, _> = notifier
        .results()
        .into_iter()
        .map(|r| (r.channel.clone(), r))
        .collect();
    assert!(!results["webhook"].ok);
    assert!(results["webhook"].detail.contains("500"));
    assert!(!results["ntfy"].ok);
    assert!(results["ntfy"].detail.contains("URL"));
    assert_eq!(notifier.counts().failed, 2);
}

// =============================================================================
// Filtering, routing, rate limits, quiet hours, bounded non-blocking queue
// =============================================================================

#[test]
fn channel_routing_per_event_and_global_switches() {
    let sent = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let mut senders: HashMap<String, SenderFn> = HashMap::new();
    for ch in ["ntfy", "email", "webhook"] {
        let s = sent.clone();
        let ch_name = ch.to_string();
        senders.insert(
            ch_name.clone(),
            Arc::new(
                move |n: &Notification, _cfg: &ChannelConfig, _sec: &str, _t: f64| {
                    s.lock().unwrap().push((n.kind.clone(), ch_name.clone()));
                    Ok("ok".to_string())
                },
            ),
        );
    }

    let mut cfg = base_settings();
    cfg.ntfy_enabled = true;
    cfg.email_enabled = true;
    cfg.webhook_enabled = false;
    cfg.channels_per_event
        .insert("alarm".to_string(), "ntfy, webhook".to_string());
    cfg.channels_per_event
        .insert("sheet_done".to_string(), "email".to_string());

    let notifier = Notifier::with_custom(cfg, None, senders, Arc::new(|| 1000.0), 64, 8.0);
    notifier.emit(
        make_notification("alarm", "a", "b", "a1", serde_json::json!({})),
        false,
    );
    notifier.emit(
        make_notification("sheet_done", "a", "b", "s1", serde_json::json!({})),
        false,
    );
    notifier.emit(
        make_notification("job_finished", "a", "b", "j1", serde_json::json!({})),
        false,
    );
    assert!(notifier.flush(Duration::from_secs(5)));
    notifier.close(Duration::from_secs(2));

    let mut got = sent.lock().unwrap().clone();
    got.sort();
    let mut want = vec![
        ("alarm".to_string(), "ntfy".to_string()),
        ("job_finished".to_string(), "email".to_string()),
        ("job_finished".to_string(), "ntfy".to_string()),
        ("sheet_done".to_string(), "email".to_string()),
    ];
    want.sort();
    assert_eq!(got, want);

    // Global & per-event switches
    let sent2 = Arc::new(Mutex::new(Vec::<String>::new()));
    let s2 = sent2.clone();
    let mut senders2 = HashMap::new();
    senders2.insert(
        "webhook".to_string(),
        Arc::new(
            move |n: &Notification, _cfg: &ChannelConfig, _sec: &str, _t: f64| {
                s2.lock().unwrap().push(n.kind.clone());
                Ok("ok".to_string())
            },
        ) as SenderFn,
    );
    let mut cfg2 = base_settings();
    cfg2.enabled = false;
    cfg2.webhook_enabled = true;
    cfg2.event_switches.insert("alarm".to_string(), false);
    let n2 = Notifier::with_custom(cfg2, None, senders2, Arc::new(|| 1000.0), 64, 8.0);
    assert!(!n2.emit(
        make_notification("job_finished", "a", "b", "j1", serde_json::json!({})),
        false
    ));
    n2.update_settings(|s| s.enabled = true);
    assert!(!n2.emit(
        make_notification("alarm", "a", "b", "a1", serde_json::json!({})),
        false
    ));
    assert!(n2.emit(
        make_notification("job_finished", "a", "b", "j1", serde_json::json!({})),
        false
    ));
    assert!(n2.emit(
        make_notification("test", "t", "x", "t1", serde_json::json!({})),
        true
    ));
    assert!(n2.flush(Duration::from_secs(5)));
    n2.close(Duration::from_secs(2));
    assert_eq!(*sent2.lock().unwrap(), vec!["job_finished", "test"]);
    assert_eq!(n2.counts().suppressed, 2);
}

#[test]
fn rate_limit_per_key_and_token_bucket() {
    let now_bits = Arc::new(AtomicU64::new(1000.0f64.to_bits()));
    let now_cb = now_bits.clone();
    let clock = Arc::new(move || f64::from_bits(now_cb.load(Ordering::Relaxed)));

    let mut senders = HashMap::new();
    senders.insert(
        "webhook".to_string(),
        Arc::new(
            |_n: &Notification, _cfg: &ChannelConfig, _sec: &str, _t: f64| Ok("ok".to_string()),
        ) as SenderFn,
    );
    let mut cfg = base_settings();
    cfg.webhook_enabled = true;
    cfg.min_interval_s = 60.0;
    cfg.max_per_hour = 360.0;

    let n = Notifier::with_custom(cfg, None, senders, clock, 64, 8.0);
    assert!(n.emit(
        make_notification("alarm", "a", "b", "a1", serde_json::json!({})),
        false
    ));
    assert!(!n.emit(
        make_notification("alarm", "a", "b", "a1", serde_json::json!({})),
        false
    ));
    assert!(n.emit(
        make_notification("alarm", "a", "b", "a2", serde_json::json!({})),
        false
    ));

    now_bits.store((1061.0f64).to_bits(), Ordering::Relaxed);
    assert!(n.emit(
        make_notification("alarm", "a", "b", "a1", serde_json::json!({})),
        false
    ));
    let mut ok = 0;
    for i in 0..20 {
        if n.emit(
            make_notification(
                "sheet_done",
                "s",
                "x",
                &format!("s{i}"),
                serde_json::json!({}),
            ),
            false,
        ) {
            ok += 1;
        }
    }
    assert_eq!(ok, 9);
    assert!(!n.emit(
        make_notification("sheet_done", "s", "x", "late", serde_json::json!({})),
        false
    ));
    now_bits.store((1071.5f64).to_bits(), Ordering::Relaxed);
    assert!(n.emit(
        make_notification("sheet_done", "s", "x", "later", serde_json::json!({})),
        false
    ));
    assert!(n.flush(Duration::from_secs(5)));
    n.close(Duration::from_secs(2));
    assert_eq!(n.counts().limited, 1 + 11 + 1);
}

#[test]
fn quiet_hours_wrap_midnight_and_keep_alarms() {
    // 23:30 UTC (explicit tz offset 0 -> 23*60 + 30 = 1410 min)
    let t_2330 = 23.0 * 3600.0 + 30.0 * 60.0;
    let mut senders = HashMap::new();
    senders.insert(
        "webhook".to_string(),
        Arc::new(
            |_n: &Notification, _cfg: &ChannelConfig, _sec: &str, _t: f64| Ok("ok".to_string()),
        ) as SenderFn,
    );
    let mut cfg = base_settings();
    cfg.webhook_enabled = true;
    cfg.quiet_start = "22:00".to_string();
    cfg.quiet_end = "06:00".to_string();
    cfg.quiet_alarms = true;

    let n = Notifier::with_custom(cfg, None, senders, Arc::new(move || t_2330), 64, 8.0);
    assert!(!n.emit(
        make_notification("sheet_done", "s", "x", "s1", serde_json::json!({})),
        false
    ));
    assert!(n.emit(
        make_notification("alarm", "a", "x", "a1", serde_json::json!({})),
        false
    ));
    n.update_settings(|s| s.quiet_alarms = false);
    assert!(!n.emit(
        make_notification("alarm", "a", "y", "a2", serde_json::json!({})),
        false
    ));
    n.update_settings(|s| s.quiet_start.clear());
    assert!(n.emit(
        make_notification("sheet_done", "s", "x", "s2", serde_json::json!({})),
        false
    ));
    assert!(n.flush(Duration::from_secs(5)));
    n.close(Duration::from_secs(2));
}

#[test]
fn emit_never_blocks_on_slow_channel_and_drops_when_full() {
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let started = Arc::new((Mutex::new(false), Condvar::new()));
    let gate_bg = gate.clone();
    let started_bg = started.clone();

    let mut senders = HashMap::new();
    senders.insert(
        "webhook".to_string(),
        Arc::new(
            move |_n: &Notification, _cfg: &ChannelConfig, _sec: &str, _t: f64| {
                {
                    let (lock, cv) = &*started_bg;
                    *lock.lock().unwrap() = true;
                    cv.notify_all();
                }
                let (lock, cv) = &*gate_bg;
                let mut open = lock.lock().unwrap();
                while !*open {
                    let (g, _) = cv.wait_timeout(open, Duration::from_secs(10)).unwrap();
                    open = g;
                }
                Ok("ok".to_string())
            },
        ) as SenderFn,
    );
    let mut cfg = base_settings();
    cfg.webhook_enabled = true;
    let n = Notifier::with_custom(cfg, None, senders, Arc::new(|| 1000.0), 4, 8.0);
    assert!(n.emit(
        make_notification("test", "t", "x", "0", serde_json::json!({})),
        true
    ));
    {
        let (lock, cv) = &*started;
        let mut s = lock.lock().unwrap();
        while !*s {
            let (g, _) = cv.wait_timeout(s, Duration::from_secs(5)).unwrap();
            s = g;
        }
    }
    let t0 = Instant::now();
    let mut accepted = 0;
    for i in 0..50 {
        if n.emit(
            make_notification(
                "test",
                "t",
                &i.to_string(),
                &i.to_string(),
                serde_json::json!({}),
            ),
            true,
        ) {
            accepted += 1;
        }
    }
    assert!(t0.elapsed() < Duration::from_secs(1));
    assert_eq!(accepted, 4);
    assert_eq!(n.counts().dropped, 46);

    {
        let (lock, cv) = &*gate;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }
    assert!(n.flush(Duration::from_secs(10)));
    n.close(Duration::from_secs(2));
    assert_eq!(n.counts().sent, 5);
}

// =============================================================================
// SecretStore tests (atomic 0600 file + keyring fallback)
// =============================================================================

#[test]
fn secret_store_file_permissions_atomic_and_repaired_on_read() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("cfg").join("secrets.json");
    let s = SecretStore::new(&p, false);
    assert_eq!(s.backend(), "file");
    assert_eq!(s.get("notify.smtp_password"), "");
    s.set("notify.smtp_password", "pa55").unwrap();
    assert_eq!(s.get("notify.smtp_password"), "pa55");
    assert!(s.has("notify.smtp_password"));

    #[cfg(unix)]
    {
        let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        // Widen permissions and confirm read tightens them back to 0600
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    let s2 = SecretStore::new(&p, false);
    assert_eq!(s2.get("notify.smtp_password"), "pa55");
    #[cfg(unix)]
    {
        let repaired = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        assert_eq!(repaired, 0o600);
    }

    // Deleting removes key atomically
    s2.set("notify.smtp_password", "").unwrap();
    let contents = std::fs::read_to_string(&p).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&contents).unwrap(),
        serde_json::json!({})
    );
}

#[test]
fn secret_store_keyring_and_fallback_to_file() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("secrets.json");
    let kr = Arc::new(FakeKeyring::new(false));
    let s = SecretStore::with_keyring_backend(&p, kr.clone());
    assert_eq!(s.backend(), "keyring");
    s.set("notify.ntfy_token", "tok").unwrap();
    assert_eq!(s.get("notify.ntfy_token"), "tok");
    assert!(!p.exists());
    assert_eq!(
        kr.store
            .lock()
            .unwrap()
            .get(&("rslaser".to_string(), "notify.ntfy_token".to_string()))
            .map(String::as_str),
        Some("tok")
    );
    s.set("notify.ntfy_token", "").unwrap();
    assert!(!s.has("notify.ntfy_token"));

    // Failing keyring falls back cleanly to 0600 file
    let p2 = tmp.path().join("fallback.json");
    let s2 = SecretStore::with_keyring_backend(&p2, Arc::new(FakeKeyring::new(true)));
    s2.set("notify.webhook_secret", "w").unwrap();
    assert_eq!(s2.backend(), "file");
    assert_eq!(s2.get("notify.webhook_secret"), "w");
    #[cfg(unix)]
    {
        let mode = std::fs::metadata(&p2).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // Also silence unused ChannelError import if not explicitly matched
    let _ = ChannelError::Config("x".into());
}

// =============================================================================
// EventWiring tests
// =============================================================================

#[test]
fn event_wiring_job_alarm_fault_link_lost_and_queue_sheet() {
    let sent = Arc::new(Mutex::new(Vec::<Notification>::new()));
    let s = sent.clone();
    let mut senders = HashMap::new();
    senders.insert(
        "webhook".to_string(),
        Arc::new(
            move |n: &Notification, _cfg: &ChannelConfig, _sec: &str, _t: f64| {
                s.lock().unwrap().push(n.clone());
                Ok("ok".to_string())
            },
        ) as SenderFn,
    );
    let mut cfg = base_settings();
    cfg.webhook_enabled = true;
    let notifier = Arc::new(Notifier::with_custom(
        cfg,
        None,
        senders,
        Arc::new(|| 1000.0),
        64,
        8.0,
    ));

    let mut wiring = EventWiring::new(
        notifier.clone(),
        Box::new(|_mode| "real".to_string()),
        Box::new(|| false),
        Box::new(|| "Laser 2".to_string()),
    );

    // Tracked job finished (pause keeps job open; untracked frame ignored)
    wiring.on_machine_event(&MachineEvent::JobStarted {
        mode: "process".into(),
        info: "/jobs/flange.chf".into(),
        tracked: true,
        resume: false,
    });
    wiring.on_machine_event(&MachineEvent::JobFinished {
        mode: "process".into(),
        ok: false,
        reason: "paused".into(),
        duration_s: 10.0,
        tracked: true,
        t: 1001.0,
    });
    wiring.on_machine_event(&MachineEvent::JobStarted {
        mode: "process".into(),
        info: "resume".into(),
        tracked: true,
        resume: true,
    });
    wiring.on_machine_event(&MachineEvent::JobFinished {
        mode: "process".into(),
        ok: true,
        reason: "done".into(),
        duration_s: 120.0,
        tracked: true,
        t: 1002.0,
    });
    wiring.on_machine_event(&MachineEvent::JobStarted {
        mode: "frame".into(),
        info: "".into(),
        tracked: false,
        resume: false,
    });
    wiring.on_machine_event(&MachineEvent::JobFinished {
        mode: "frame".into(),
        ok: true,
        reason: "done".into(),
        duration_s: 5.0,
        tracked: false,
        t: 1003.0,
    });

    // Alarm once per code until cleared; fault/link-lost once until leaving fault
    let a17 = AlarmInfo {
        code: "17".into(),
        text_en: "X servo alarm".into(),
    };
    wiring.on_machine_event(&MachineEvent::AlarmRaised {
        alarms: vec![a17.clone()],
        active: vec![a17.clone()],
    });
    wiring.on_machine_event(&MachineEvent::AlarmRaised {
        alarms: vec![a17.clone()],
        active: vec![a17.clone()],
    });
    wiring.on_machine_event(&MachineEvent::AlarmCleared { active: vec![] });
    wiring.on_machine_event(&MachineEvent::AlarmRaised {
        alarms: vec![a17.clone()],
        active: vec![a17],
    });
    wiring.on_machine_event(&MachineEvent::StateChanged {
        new_state: "fault".into(),
        fault: "link lost".into(),
        reason: "".into(),
    });
    wiring.on_machine_event(&MachineEvent::StateChanged {
        new_state: "fault".into(),
        fault: "link lost".into(),
        reason: "".into(),
    });
    wiring.on_machine_event(&MachineEvent::StateChanged {
        new_state: "disarmed".into(),
        fault: "".into(),
        reason: "".into(),
    });
    wiring.on_machine_event(&MachineEvent::StateChanged {
        new_state: "fault".into(),
        fault: "link lost".into(),
        reason: "".into(),
    });

    // Queue sheet done + waiting on running -> confirm
    let entry = QueueEntryInfo {
        id: "q1".into(),
        name: "flange".into(),
        done: 1,
        quantity: 2,
        material: "S235".into(),
        thickness_mm: 3.0,
        sheet: "sheet-A".into(),
        remnant_id: "".into(),
    };
    wiring.on_runner_state_changed("running", Some(&entry));
    wiring.on_sheet_done(&entry, true);
    wiring.on_runner_state_changed("confirm", Some(&entry));
    // Re-entering confirm without sheet_done emits nothing
    wiring.on_runner_state_changed("idle", None);
    wiring.on_runner_state_changed("confirm", Some(&entry));

    wiring.maintenance("lens", "due", "");
    assert!(wiring.test());

    assert!(notifier.flush(Duration::from_secs(5)));
    notifier.close(Duration::from_secs(2));

    let got = sent.lock().unwrap();
    let pairs: Vec<(&str, &str)> = got
        .iter()
        .map(|n| (n.kind.as_str(), n.key.as_str()))
        .collect();
    assert_eq!(
        pairs,
        vec![
            ("job_finished", "job:1002"),
            ("alarm", "alarm:17"),
            ("alarm", "alarm:17"),
            ("alarm", "fault:link lost"),
            ("alarm", "fault:link lost"),
            ("sheet_done", "sheet:q1:1"),
            ("queue_waiting", "wait:q1:1"),
            ("maintenance_due", "maint:lens:due"),
            ("test", "test"),
        ]
    );
    assert!(got[0].message.contains("flange.chf") && got[0].message.contains("2.0 min"));
    assert_eq!(got[0].title, "Laser 2: Job finished");
    assert!(got[1].message.contains("X servo alarm"));
    assert!(got[6].message.contains("S235 3 mm") && got[6].message.contains("2/2"));
}

#[test]
fn event_wiring_skips_simulator_unless_enabled() {
    let sent = Arc::new(Mutex::new(Vec::<String>::new()));
    let s = sent.clone();
    let mut senders = HashMap::new();
    senders.insert(
        "webhook".to_string(),
        Arc::new(
            move |n: &Notification, _cfg: &ChannelConfig, _sec: &str, _t: f64| {
                s.lock().unwrap().push(n.kind.clone());
                Ok("ok".to_string())
            },
        ) as SenderFn,
    );
    let mut cfg = base_settings();
    cfg.webhook_enabled = true;
    let notifier = Arc::new(Notifier::with_custom(
        cfg,
        None,
        senders,
        Arc::new(|| 1000.0),
        64,
        8.0,
    ));
    let mut w = EventWiring::new(
        notifier.clone(),
        Box::new(|_| "simulator".to_string()),
        Box::new(|| false),
        Box::new(|| String::new()),
    );
    w.on_machine_event(&MachineEvent::JobStarted {
        mode: "process".into(),
        info: "sim.chf".into(),
        tracked: true,
        resume: false,
    });
    w.on_machine_event(&MachineEvent::JobFinished {
        mode: "process".into(),
        ok: true,
        reason: "done".into(),
        duration_s: 30.0,
        tracked: true,
        t: 1.0,
    });
    w.on_machine_event(&MachineEvent::AlarmRaised {
        alarms: vec![AlarmInfo {
            code: "A1".into(),
            text_en: "sim alarm".into(),
        }],
        active: vec![AlarmInfo {
            code: "A1".into(),
            text_en: "sim alarm".into(),
        }],
    });
    assert!(notifier.flush(Duration::from_secs(5)));
    assert!(sent.lock().unwrap().is_empty());

    let mut w_inc = EventWiring::new(
        notifier.clone(),
        Box::new(|_| "practice".to_string()),
        Box::new(|| true),
        Box::new(|| String::new()),
    );
    w_inc.on_machine_event(&MachineEvent::JobStarted {
        mode: "process".into(),
        info: "p.chf".into(),
        tracked: true,
        resume: false,
    });
    w_inc.on_machine_event(&MachineEvent::JobFinished {
        mode: "process".into(),
        ok: true,
        reason: "done".into(),
        duration_s: 30.0,
        tracked: true,
        t: 2.0,
    });
    assert!(notifier.flush(Duration::from_secs(5)));
    notifier.close(Duration::from_secs(2));
    assert_eq!(*sent.lock().unwrap(), vec!["job_finished"]);
}
