//! Rate-limited, quiet-hours-aware, non-blocking notification dispatcher with
//! one dedicated background sender thread.
//!
//! Mirrors `rebuild/rslaser/notify/core.py`.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use parking_lot::{Condvar, Mutex};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::backends::{
    CHANNELS, ChannelConfig, ChannelError, SenderFn, TIMEOUT_S, default_senders,
};
use crate::secrets::SecretStore;

pub const EVENTS: &[&str] = &[
    "sheet_done",
    "queue_waiting",
    "alarm",
    "job_finished",
    "maintenance_due",
];
pub const TEST: &str = "test";
pub const QUEUE_SIZE: usize = 64;
pub const BURST: f64 = 10.0;
const MAX_RESULTS: usize = 50;
const MAX_DEDUPE_KEYS: usize = 512;

pub fn event_priority(kind: &str) -> u8 {
    match kind {
        "alarm" => 5,
        "queue_waiting" => 4,
        "sheet_done" | "job_finished" | "maintenance_due" => 3,
        "test" => 2,
        _ => 3,
    }
}

pub fn event_tags(kind: &str) -> Vec<String> {
    match kind {
        "alarm" => vec!["rotating_light".to_string()],
        "queue_waiting" => vec!["hourglass".to_string()],
        "sheet_done" => vec!["white_check_mark".to_string()],
        "job_finished" => vec!["checkered_flag".to_string()],
        "maintenance_due" => vec!["wrench".to_string()],
        "test" => vec!["test_tube".to_string()],
        _ => Vec::new(),
    }
}

pub fn secret_name_for_channel(channel: &str) -> Option<&'static str> {
    match channel {
        "ntfy" => Some("notify.ntfy_token"),
        "email" => Some("notify.smtp_password"),
        "webhook" => Some("notify.webhook_secret"),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum SmtpSecurity {
    #[default]
    StartTls = 0,
    Ssl = 1,
    None = 2,
}

/// Typed notification settings (holds NO secrets; secrets live in [`SecretStore`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotifySettings {
    pub enabled: bool,
    pub machine_name: String,
    pub include_simulator: bool,

    pub ntfy_enabled: bool,
    pub ntfy_server: String,
    pub ntfy_topic: String,

    pub email_enabled: bool,
    pub smtp_host: String,
    pub smtp_port: u16,
    pub smtp_security: SmtpSecurity,
    pub smtp_user: String,
    pub email_from: String,
    pub email_to: String,

    pub webhook_enabled: bool,
    pub webhook_url: String,

    pub min_interval_s: f64,
    pub max_per_hour: f64,
    pub quiet_start: String,
    pub quiet_end: String,
    pub quiet_alarms: bool,
    /// Fixed UTC offset in seconds used when computing `HH:MM` quiet hours.
    pub tz_offset_s: i32,

    pub event_switches: BTreeMap<String, bool>,
    pub channels_per_event: BTreeMap<String, String>,
}

impl Default for NotifySettings {
    fn default() -> Self {
        let mut event_switches = BTreeMap::new();
        let mut channels_per_event = BTreeMap::new();
        for &ev in EVENTS {
            event_switches.insert(ev.to_string(), true);
            channels_per_event.insert(ev.to_string(), "all".to_string());
        }
        Self {
            enabled: false,
            machine_name: String::new(),
            include_simulator: false,
            ntfy_enabled: false,
            ntfy_server: "https://ntfy.sh".to_string(),
            ntfy_topic: String::new(),
            email_enabled: false,
            smtp_host: String::new(),
            smtp_port: 587,
            smtp_security: SmtpSecurity::StartTls,
            smtp_user: String::new(),
            email_from: String::new(),
            email_to: String::new(),
            webhook_enabled: false,
            webhook_url: String::new(),
            min_interval_s: 60.0,
            max_per_hour: 60.0,
            quiet_start: String::new(),
            quiet_end: String::new(),
            quiet_alarms: true,
            tz_offset_s: 0,
            event_switches,
            channels_per_event,
        }
    }
}

impl NotifySettings {
    pub fn event_enabled(&self, kind: &str) -> bool {
        if kind == TEST {
            return true;
        }
        self.event_switches.get(kind).copied().unwrap_or(true)
    }

    pub fn channel_enabled(&self, channel: &str) -> bool {
        match channel {
            "ntfy" => self.ntfy_enabled,
            "email" => self.email_enabled,
            "webhook" => self.webhook_enabled,
            _ => false,
        }
    }

    pub fn channel_config(&self, channel: &str) -> ChannelConfig {
        match channel {
            "ntfy" => ChannelConfig {
                server: self.ntfy_server.clone(),
                topic: self.ntfy_topic.clone(),
                ..ChannelConfig::default()
            },
            "email" => ChannelConfig {
                host: self.smtp_host.clone(),
                port: self.smtp_port,
                security: self.smtp_security,
                user: self.smtp_user.clone(),
                from: self.email_from.clone(),
                to: self.email_to.clone(),
                ..ChannelConfig::default()
            },
            "webhook" => ChannelConfig {
                url: self.webhook_url.clone(),
                machine: self.machine_name.clone(),
                ..ChannelConfig::default()
            },
            _ => ChannelConfig::default(),
        }
    }

    pub fn channels_for(&self, kind: &str) -> Vec<String> {
        let on: Vec<&str> = CHANNELS
            .iter()
            .copied()
            .filter(|c| self.channel_enabled(c))
            .collect();
        if kind == TEST {
            return on.into_iter().map(str::to_string).collect();
        }
        let want = self
            .channels_per_event
            .get(kind)
            .map(String::as_str)
            .unwrap_or("all")
            .trim()
            .to_ascii_lowercase();
        if want.is_empty() || want == "all" || want == "*" {
            return on.into_iter().map(str::to_string).collect();
        }
        let names: BTreeSet<String> = want
            .replace(';', ",")
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        on.into_iter()
            .filter(|c| names.contains(*c))
            .map(str::to_string)
            .collect()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Notification {
    pub kind: String,
    pub title: String,
    pub message: String,
    pub key: String,
    pub priority: u8,
    pub tags: Vec<String>,
    pub data: Value,
    pub t: f64,
}

pub fn make_notification(
    kind: &str,
    title: &str,
    message: &str,
    key: &str,
    data: Value,
) -> Notification {
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    Notification {
        kind: kind.to_string(),
        title: title.to_string(),
        message: message.to_string(),
        key: if key.is_empty() {
            kind.to_string()
        } else {
            key.to_string()
        },
        priority: event_priority(kind),
        tags: event_tags(kind),
        data,
        t,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NotifyResult {
    pub t: f64,
    pub kind: String,
    pub channel: String,
    pub ok: bool,
    pub detail: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NotifyCounts {
    pub queued: u64,
    pub sent: u64,
    pub failed: u64,
    pub dropped: u64,
    pub limited: u64,
    pub suppressed: u64,
}

pub type ClockFn = Arc<dyn Fn() -> f64 + Send + Sync>;
pub type ResultListener = Arc<dyn Fn(&NotifyResult) + Send + Sync>;

enum WorkItem {
    Send {
        notification: Notification,
        channels: Vec<(String, ChannelConfig)>,
    },
    Stop,
}

struct NotifierState {
    settings: NotifySettings,
    counts: NotifyCounts,
    results: VecDeque<NotifyResult>,
    listeners: Vec<ResultListener>,
    last_sent: BTreeMap<String, f64>,
    tokens: f64,
    t_tokens: f64,
    busy: usize,
    closed: bool,
}

struct Shared {
    state: Mutex<NotifierState>,
    idle_cv: Condvar,
    secrets: Option<Arc<SecretStore>>,
    senders: HashMap<String, SenderFn>,
    clock: ClockFn,
    timeout_s: f64,
}

fn parse_hhmm(s: &str) -> Option<u32> {
    let (h_s, m_s) = s.trim().split_once(':')?;
    let h: u32 = h_s.parse().ok()?;
    let m: u32 = m_s.parse().ok()?;
    if h < 24 && m < 60 {
        Some(h * 60 + m)
    } else {
        None
    }
}

fn minute_of_day(unix_s: f64, tz_offset_s: i32) -> u32 {
    let shifted = (unix_s.floor() as i64) + (tz_offset_s as i64);
    let secs_in_day = shifted.rem_euclid(86_400);
    (secs_in_day / 60) as u32
}

/// Non-blocking, rate-limited notification queue backed by one worker thread.
pub struct Notifier {
    shared: Arc<Shared>,
    tx: Sender<WorkItem>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl Notifier {
    pub fn new(settings: NotifySettings, secrets: Option<Arc<SecretStore>>) -> Self {
        let clock: ClockFn = Arc::new(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs_f64()
        });
        Self::with_custom(
            settings,
            secrets,
            default_senders(),
            clock,
            QUEUE_SIZE,
            TIMEOUT_S,
        )
    }

    pub fn with_custom(
        settings: NotifySettings,
        secrets: Option<Arc<SecretStore>>,
        senders: HashMap<String, SenderFn>,
        clock: ClockFn,
        queue_size: usize,
        timeout_s: f64,
    ) -> Self {
        let now = clock();
        let (tx, rx) = bounded(queue_size.max(1));
        let shared = Arc::new(Shared {
            state: Mutex::new(NotifierState {
                settings,
                counts: NotifyCounts::default(),
                results: VecDeque::with_capacity(MAX_RESULTS),
                listeners: Vec::new(),
                last_sent: BTreeMap::new(),
                tokens: BURST,
                t_tokens: now,
                busy: 0,
                closed: false,
            }),
            idle_cv: Condvar::new(),
            secrets,
            senders,
            clock,
            timeout_s,
        });
        let worker_shared = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("rslaser-notify".to_string())
            .spawn(move || worker_loop(worker_shared, rx))
            .expect("spawn rslaser-notify worker");
        Self {
            shared,
            tx,
            worker: Mutex::new(Some(handle)),
        }
    }

    pub fn update_settings<F: FnOnce(&mut NotifySettings)>(&self, f: F) {
        let mut st = self.shared.state.lock();
        f(&mut st.settings);
    }

    pub fn add_listener(&self, listener: ResultListener) {
        self.shared.state.lock().listeners.push(listener);
    }

    pub fn counts(&self) -> NotifyCounts {
        self.shared.state.lock().counts.clone()
    }

    pub fn results(&self) -> VecDeque<NotifyResult> {
        self.shared.state.lock().results.clone()
    }

    pub fn quiet_now(&self, kind: &str) -> bool {
        let (a, b, alarms_allowed, tz_offset_s) = {
            let st = self.shared.state.lock();
            (
                parse_hhmm(&st.settings.quiet_start),
                parse_hhmm(&st.settings.quiet_end),
                st.settings.quiet_alarms,
                st.settings.tz_offset_s,
            )
        };
        let (Some(a), Some(b)) = (a, b) else {
            return false;
        };
        if a == b {
            return false;
        }
        if kind == "alarm" && alarms_allowed {
            return false;
        }
        let now = minute_of_day((self.shared.clock)(), tz_offset_s);
        if a < b {
            now >= a && now < b
        } else {
            now >= a || now < b
        }
    }

    /// Enqueue `n` without blocking. Returns `true` when queued.
    /// `force` (for test notifications) bypasses switches, quiet hours, and rate limits.
    pub fn emit(&self, n: Notification, force: bool) -> bool {
        let now = (self.shared.clock)();
        let channels = {
            let mut st = self.shared.state.lock();
            if st.closed {
                return false;
            }
            if !force {
                if !st.settings.enabled || !st.settings.event_enabled(&n.kind) {
                    st.counts.suppressed += 1;
                    return false;
                }
                if is_quiet_locked(&st.settings, &n.kind, now) {
                    st.counts.suppressed += 1;
                    return false;
                }
            }
            let ch_names = st.settings.channels_for(&n.kind);
            if ch_names.is_empty() {
                st.counts.suppressed += 1;
                return false;
            }
            if !force && !rate_ok_locked(&mut st, &n, now) {
                st.counts.limited += 1;
                return false;
            }
            let cfgs: Vec<(String, ChannelConfig)> = ch_names
                .into_iter()
                .map(|c| {
                    let cfg = st.settings.channel_config(&c);
                    (c, cfg)
                })
                .collect();
            st.busy += 1;
            cfgs
        };

        match self.tx.try_send(WorkItem::Send {
            notification: n,
            channels,
        }) {
            Ok(()) => {
                self.shared.state.lock().counts.queued += 1;
                true
            }
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                let mut st = self.shared.state.lock();
                st.busy = st.busy.saturating_sub(1);
                if st.busy == 0 {
                    self.shared.idle_cv.notify_all();
                }
                st.counts.dropped += 1;
                false
            }
        }
    }

    /// Block until every queued notification has been processed or `timeout` elapses.
    pub fn flush(&self, timeout: Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        let mut st = self.shared.state.lock();
        while st.busy > 0 {
            let now = std::time::Instant::now();
            if now >= deadline {
                return false;
            }
            let wait = deadline.saturating_duration_since(now);
            let res = self.shared.idle_cv.wait_for(&mut st, wait);
            if res.timed_out() && st.busy > 0 {
                return false;
            }
        }
        true
    }

    /// Stop accepting new notifications and join the worker thread.
    pub fn close(&self, timeout: Duration) {
        {
            let mut st = self.shared.state.lock();
            st.closed = true;
            st.busy += 1;
        }
        if self.tx.try_send(WorkItem::Stop).is_err() {
            let mut st = self.shared.state.lock();
            st.busy = st.busy.saturating_sub(1);
            if st.busy == 0 {
                self.shared.idle_cv.notify_all();
            }
        }
        let _ = self.flush(timeout);
        if let Some(handle) = self.worker.lock().take() {
            let _ = handle.join();
        }
    }
}

impl Drop for Notifier {
    fn drop(&mut self) {
        self.close(Duration::from_secs(2));
    }
}

fn is_quiet_locked(settings: &NotifySettings, kind: &str, now_unix: f64) -> bool {
    let (Some(a), Some(b)) = (
        parse_hhmm(&settings.quiet_start),
        parse_hhmm(&settings.quiet_end),
    ) else {
        return false;
    };
    if a == b {
        return false;
    }
    if kind == "alarm" && settings.quiet_alarms {
        return false;
    }
    let now = minute_of_day(now_unix, settings.tz_offset_s);
    if a < b {
        now >= a && now < b
    } else {
        now >= a || now < b
    }
}

fn rate_ok_locked(st: &mut NotifierState, n: &Notification, now: f64) -> bool {
    let key = format!(
        "{}:{}",
        n.kind,
        if n.key.is_empty() { &n.kind } else { &n.key }
    );
    let interval = st.settings.min_interval_s.max(0.0);
    if let Some(&last) = st.last_sent.get(&key)
        && now - last < interval
    {
        return false;
    }
    let per_h = st.settings.max_per_hour;
    if per_h > 0.0 {
        let refill = (now - st.t_tokens) * per_h / 3600.0;
        st.tokens = (st.tokens + refill).min(BURST);
        st.t_tokens = now;
        if st.tokens < 1.0 {
            return false;
        }
        st.tokens -= 1.0;
    }
    st.last_sent.insert(key, now);
    if st.last_sent.len() > MAX_DEDUPE_KEYS {
        let mut by_time: Vec<(String, f64)> =
            st.last_sent.iter().map(|(k, &v)| (k.clone(), v)).collect();
        by_time.sort_by(|a, b| a.1.total_cmp(&b.1));
        for (k, _) in by_time.into_iter().take(MAX_DEDUPE_KEYS / 2) {
            st.last_sent.remove(&k);
        }
    }
    true
}

fn worker_loop(shared: Arc<Shared>, rx: Receiver<WorkItem>) {
    while let Ok(item) = rx.recv() {
        match item {
            WorkItem::Stop => {
                done_one(&shared);
                return;
            }
            WorkItem::Send {
                notification,
                channels,
            } => {
                for (channel, cfg) in channels {
                    dispatch_one(&shared, &notification, &channel, &cfg);
                }
                done_one(&shared);
            }
        }
    }
}

fn done_one(shared: &Arc<Shared>) {
    let mut st = shared.state.lock();
    st.busy = st.busy.saturating_sub(1);
    if st.busy == 0 {
        shared.idle_cv.notify_all();
    }
}

fn dispatch_one(shared: &Arc<Shared>, n: &Notification, channel: &str, cfg: &ChannelConfig) {
    let send_res = match shared.senders.get(channel) {
        None => Err(ChannelError::Config(format!("unknown channel {channel}"))),
        Some(sender) => {
            let secret = match (&shared.secrets, secret_name_for_channel(channel)) {
                (Some(store), Some(name)) => store.get(name),
                _ => String::new(),
            };
            sender(n, cfg, &secret, shared.timeout_s)
        }
    };
    let res = match send_res {
        Ok(detail) => NotifyResult {
            t: (shared.clock)(),
            kind: n.kind.clone(),
            channel: channel.to_string(),
            ok: true,
            detail: if detail.is_empty() {
                "ok".to_string()
            } else {
                detail
            },
        },
        Err(err) => NotifyResult {
            t: (shared.clock)(),
            kind: n.kind.clone(),
            channel: channel.to_string(),
            ok: false,
            detail: err.to_string(),
        },
    };
    let listeners = {
        let mut st = shared.state.lock();
        if res.ok {
            st.counts.sent += 1;
        } else {
            st.counts.failed += 1;
        }
        if st.results.len() >= MAX_RESULTS {
            st.results.pop_front();
        }
        st.results.push_back(res.clone());
        st.listeners.clone()
    };
    for listener in listeners {
        listener(&res);
    }
}
