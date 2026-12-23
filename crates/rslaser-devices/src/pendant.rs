//! XHC wireless USB HID handheld pendant (`PHBX.dll` + `MainApp` `CManuPanel`).
//! Mirrors `rebuild/rslaser/devices/pendant.py`.

use parking_lot::Mutex;
use std::collections::VecDeque;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::thread::JoinHandle;

pub const VID: u16 = 0x10CE;

/// All 20 accepted PIDs mapping to XGetVersion model codes (`XOpen 0x100018c0`).
pub const PIDS: &[(u16, u16)] = &[
    (0xEB68, 0x203),
    (0xEB62, 0x200),
    (0xEB8C, 0x2BC),
    (0xEB7C, 0x1FE),
    (0xEB61, 0x1FF),
    (0xEB63, 0x201),
    (0xEB6F, 0x1F4),
    (0xEB66, 0x258),
    (0xEB7D, 0x262),
    (0xEB7E, 0x26C),
    (0xEB6D, 0x26D),
    (0xEB64, 0x26E),
    (0xEB65, 0x263),
    (0xEB6C, 0x1F5),
    (0xEB9A, 0x384),
    (0xEBA0, 0x385),
    (0xEBAA, 0x3C0),
    (0xEB88, 0x3D4),
    (0xEBA1, 0x3C1),
    (0xEB87, 0x38E),
];

pub const INPUT_REPORT_ID: u8 = 0x04;
pub const INPUT_LEN: usize = 6;
pub const FEATURE_REPORT_ID: u8 = 0x06;
pub const FEATURE_LEN: usize = 8;
pub const POOR_RSSI: u8 = 0x50;
pub const KEY_FN: u8 = 0x0B;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendantAction {
    Named(&'static str),
    Jog(&'static str, i32),
}

pub const KEYMAP: &[(u8, PendantAction)] = &[
    (0x01, PendantAction::Named("follow")),
    (0x02, PendantAction::Named("shutter")),
    (0x03, PendantAction::Named("red_light")),
    (0x04, PendantAction::Named("laser_hold")),
    (0x05, PendantAction::Named("gas")),
    (0x06, PendantAction::Named("frame")),
    (0x08, PendantAction::Named("start")),
    (0x09, PendantAction::Named("pause_resume")),
    (0x0A, PendantAction::Named("stop")),
    (0x0D, PendantAction::Named("toggle_speed")),
    (0x13, PendantAction::Jog("X", 1)),
    (0x11, PendantAction::Jog("X", -1)),
    (0x0F, PendantAction::Jog("Y", 1)),
    (0x12, PendantAction::Jog("Y", -1)),
    (0x10, PendantAction::Jog("Z", 1)),
    (0x0E, PendantAction::Jog("Z", -1)),
];

pub const FN_KEYMAP: &[(u8, PendantAction)] = &[
    (0x07, PendantAction::Named("home")),
    (0x0C, PendantAction::Named("fn_c")),
    (0x0D, PendantAction::Named("toggle_step_mode")),
    (0x10, PendantAction::Jog("W", 1)),
    (0x0E, PendantAction::Jog("W", -1)),
];

/// Lookup model code for a `VID 0x10CE` PID.
pub fn model_for_pid(pid: u16) -> Option<u16> {
    PIDS.iter().find(|&&(p, _)| p == pid).map(|&(_, m)| m)
}

/// UTC day of month (`1..=31`) from `SystemTime::now()` without `chrono`.
pub fn utc_day() -> u8 {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    utc_day_from_unix(secs)
}

/// Howard Hinnant's civil-from-days algorithm.
pub fn utc_day_from_unix(secs: i64) -> u8 {
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    d as u8
}

pub fn checksum_ok(report: &[u8], day: u8) -> bool {
    if report.len() < INPUT_LEN {
        return false;
    }
    let s = report[1];
    let k1 = if report[2] == 0xFF { 0 } else { report[2] };
    let cs = report[5];
    let c = !s;
    let dc = day | c;
    (k1.wrapping_add(c) ^ dc) == cs || (dc.wrapping_add(c) ^ k1) == cs
}

pub fn make_checksum(seed: u8, key1: u8, day: u8) -> u8 {
    let c = !seed;
    key1.wrapping_add(c) ^ (day | c)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PendantEvent {
    pub key1: u8,
    pub key2: u8,
    pub aux: u8,
}

impl PendantEvent {
    pub const fn packed(self) -> u32 {
        (self.key1 as u32) | ((self.key2 as u32) << 8) | ((self.aux as u32) << 16)
    }
    pub const fn down(self) -> bool {
        self.key1 != 0 || self.key2 != 0
    }
    pub const fn is_fn(self) -> bool {
        self.key1 == KEY_FN
    }
    pub const fn key(self) -> u8 {
        if self.key1 == KEY_FN {
            self.key2
        } else {
            self.key1
        }
    }
}

pub fn decode_input(report: &[u8], day: Option<u8>) -> Option<PendantEvent> {
    if report.len() < INPUT_LEN || report[0] != INPUT_REPORT_ID {
        return None;
    }
    if !checksum_ok(report, day.unwrap_or_else(utc_day)) {
        return None;
    }
    let k1 = if report[2] == 0xFF { 0 } else { report[2] };
    let k2 = if report[3] == 0xFF { 0 } else { report[3] };
    let aux = if report[4] > 0 && report[4] < 0x1F {
        report[4]
    } else {
        0
    };
    Some(PendantEvent {
        key1: k1,
        key2: k2,
        aux,
    })
}

pub fn day_sync_report(day: Option<u8>) -> [u8; FEATURE_LEN] {
    [
        FEATURE_REPORT_ID,
        0xFE,
        0xFD,
        day.unwrap_or_else(utc_day),
        0xFF,
        0xFF,
        0,
        0,
    ]
}

/// `XSendOutput` feature report, including exact model `0x26C` (PID `0xEB7E`) LED bit remap.
pub fn output_report(p0: u8, p1: u8, day: Option<u8>, model: u16) -> [u8; FEATURE_LEN] {
    let (mut o0, mut o1) = (p0, p1);
    if model == 0x26C {
        let mut q0 = 0u8;
        let mut q1 = 0u8;
        for &(bit, val) in &[(0u8, 0x02u8), (1, 0x40), (2, 0x10), (4, 0x08), (7, 0x80)] {
            if ((p0 >> bit) & 1) != 0 {
                q1 |= val;
            }
        }
        if (p0 & 0x20) != 0 {
            q0 = 0x40;
        }
        if (p1 & 0x10) != 0 {
            q1 |= 0x20;
        }
        if (p1 & 0x01) != 0 {
            q1 |= 0x01;
        }
        o0 = q0;
        o1 = q1;
    }
    [
        FEATURE_REPORT_ID,
        0xFE,
        0xFD,
        day.unwrap_or_else(utc_day),
        o0,
        o1,
        0,
        0,
    ]
}

pub fn fid_report(fid: u16, day: Option<u8>) -> [u8; FEATURE_LEN] {
    [
        FEATURE_REPORT_ID,
        0xFA,
        0xFB,
        day.unwrap_or_else(utc_day),
        (fid & 0xFF) as u8,
        ((fid >> 8) & 0xFF) as u8,
        0,
        0,
    ]
}

pub fn raw_reports(data: &[u8]) -> Vec<[u8; FEATURE_LEN]> {
    data.chunks(7)
        .map(|chunk| {
            let mut rep = [0u8; FEATURE_LEN];
            rep[0] = FEATURE_REPORT_ID;
            rep[1..1 + chunk.len()].copy_from_slice(chunk);
            rep
        })
        .collect()
}

pub fn led_mask(key: u8, dev_id: u16) -> u8 {
    if (0x9268..=0x9361).contains(&dev_id) {
        match key {
            1 => 0x01,
            2 => 0x02,
            3 => 0x04,
            4 => 0x10,
            5 => 0x20,
            6 => 0x40,
            _ => 0,
        }
    } else {
        match key {
            4 => 0x01,
            5 => 0x02,
            6 => 0x04,
            1 => 0x10,
            2 => 0x20,
            3 => 0x40,
            _ => 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PendantStatus {
    pub dev_id: u16,
    pub channel: u16,
    pub rssi: u8,
    pub fid: u16,
}

impl PendantStatus {
    pub fn parse(feat: &[u8]) -> Self {
        let mut f = [0u8; 8];
        for (i, &b) in feat.iter().take(8).enumerate() {
            f[i] = b;
        }
        Self {
            dev_id: (f[1] as u16) | ((f[2] as u16) << 8),
            channel: ((f[3] as u16) << 8) | (f[4] as u16),
            rssi: f[5],
            fid: (f[6] as u16) | ((f[7] as u16) << 8),
        }
    }

    pub const fn poor_signal(self) -> bool {
        self.rssi >= POOR_RSSI
    }
}

/// Abstract HID interface (implemented by `RealHidDevice` via `hidapi` and `FakeHidDevice`).
pub trait HidDevice: Send + Sync {
    fn read(&self, len: usize, timeout_ms: i32) -> io::Result<Vec<u8>>;
    fn send_feature_report(&self, data: &[u8]) -> io::Result<usize>;
    fn get_feature_report(&self, report_id: u8, len: usize) -> io::Result<Vec<u8>>;
    fn close(&self) {}
}

pub struct RealHidDevice {
    inner: Mutex<Option<hidapi::HidDevice>>,
}

impl RealHidDevice {
    pub fn new(dev: hidapi::HidDevice) -> Self {
        Self {
            inner: Mutex::new(Some(dev)),
        }
    }
}

impl HidDevice for RealHidDevice {
    fn read(&self, len: usize, timeout_ms: i32) -> io::Result<Vec<u8>> {
        let guard = self.inner.lock();
        let dev = guard
            .as_ref()
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected))?;
        let mut buf = vec![0u8; len];
        let n = dev
            .read_timeout(&mut buf, timeout_ms)
            .map_err(|e| io::Error::other(e.to_string()))?;
        buf.truncate(n);
        Ok(buf)
    }

    fn send_feature_report(&self, data: &[u8]) -> io::Result<usize> {
        let guard = self.inner.lock();
        let dev = guard
            .as_ref()
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected))?;
        dev.send_feature_report(data)
            .map_err(|e| io::Error::other(e.to_string()))?;
        Ok(data.len())
    }

    fn get_feature_report(&self, report_id: u8, len: usize) -> io::Result<Vec<u8>> {
        let guard = self.inner.lock();
        let dev = guard
            .as_ref()
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected))?;
        let mut buf = vec![0u8; len];
        buf[0] = report_id;
        let n = dev
            .get_feature_report(&mut buf)
            .map_err(|e| io::Error::other(e.to_string()))?;
        buf.truncate(n);
        Ok(buf)
    }

    fn close(&self) {
        *self.inner.lock() = None;
    }
}

#[derive(Debug, Clone)]
pub struct PendantInfo {
    pub path: String,
    pub product_id: u16,
    pub model: u16,
}

pub fn find_pendants() -> Vec<PendantInfo> {
    let Ok(api) = hidapi::HidApi::new() else {
        return Vec::new();
    };
    api.device_list()
        .filter(|d| d.vendor_id() == VID)
        .filter_map(|d| {
            let model = model_for_pid(d.product_id())?;
            Some(PendantInfo {
                path: d.path().to_string_lossy().into_owned(),
                product_id: d.product_id(),
                model,
            })
        })
        .collect()
}

/// Stand-in HID device for tests.
#[derive(Clone)]
pub struct FakeHidDevice {
    inner: Arc<Mutex<FakeHidInner>>,
}

struct FakeHidInner {
    day: Option<u8>,
    queue: VecDeque<Vec<u8>>,
    features: Vec<Vec<u8>>,
    status: [u8; FEATURE_LEN],
    seed: u8,
    fail_reads: bool,
}

impl FakeHidDevice {
    pub fn new(dev_id: u16, rssi: u8, day: Option<u8>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(FakeHidInner {
                day,
                queue: VecDeque::new(),
                features: Vec::new(),
                status: [
                    FEATURE_REPORT_ID,
                    (dev_id & 0xFF) as u8,
                    (dev_id >> 8) as u8,
                    0,
                    5,
                    rssi,
                    0x34,
                    0x12,
                ],
                seed: 0x5A,
                fail_reads: false,
            })),
        }
    }

    pub fn press(&self, key1: u8, key2: u8, aux: u8, bad: bool) {
        let mut inner = self.inner.lock();
        let day = inner.day.unwrap_or_else(utc_day);
        let seed = inner.seed.wrapping_mul(37).wrapping_add(11);
        inner.seed = seed;
        let k1 = if key1 == 0xFF { 0 } else { key1 };
        let cs = make_checksum(seed, k1, day) ^ if bad { 0xFF } else { 0 };
        inner
            .queue
            .push_back(vec![INPUT_REPORT_ID, seed, key1, key2, aux, cs]);
    }

    pub fn set_fail_reads(&self, fail: bool) {
        self.inner.lock().fail_reads = fail;
    }

    pub fn features(&self) -> Vec<Vec<u8>> {
        self.inner.lock().features.clone()
    }
}

impl HidDevice for FakeHidDevice {
    fn read(&self, _len: usize, _timeout_ms: i32) -> io::Result<Vec<u8>> {
        let mut inner = self.inner.lock();
        if inner.fail_reads {
            return Err(io::Error::other("HID unplugged"));
        }
        Ok(inner.queue.pop_front().unwrap_or_default())
    }

    fn send_feature_report(&self, data: &[u8]) -> io::Result<usize> {
        let mut inner = self.inner.lock();
        if inner.fail_reads {
            return Err(io::Error::other("HID unplugged"));
        }
        inner.features.push(data.to_vec());
        Ok(data.len())
    }

    fn get_feature_report(&self, _report_id: u8, len: usize) -> io::Result<Vec<u8>> {
        let inner = self.inner.lock();
        if inner.fail_reads {
            return Err(io::Error::other("HID unplugged"));
        }
        Ok(inner.status[..len.min(FEATURE_LEN)].to_vec())
    }
}

pub type PendantEventCb = Arc<dyn Fn(PendantEvent) + Send + Sync>;
pub type PendantErrorCb = Arc<dyn Fn(&str) + Send + Sync>;
pub type PendantTickCb = Arc<dyn Fn() + Send + Sync>;

pub struct Pendant {
    input: Mutex<Option<Arc<dyn HidDevice>>>,
    control: Mutex<Option<Arc<dyn HidDevice>>>,
    injected: Option<(Arc<dyn HidDevice>, Arc<dyn HidDevice>)>,
    pub model: AtomicU32,
    status: Mutex<PendantStatus>,
    on_event: Mutex<Option<PendantEventCb>>,
    on_error: Mutex<Option<PendantErrorCb>>,
    on_tick: Mutex<Option<PendantTickCb>>,
    last_packed: Mutex<Option<u32>>,
    pub bad_reports: AtomicU64,
    pub read_errors: AtomicU64,
    stop: Arc<AtomicBool>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Pendant {
    pub fn new(
        on_event: Option<PendantEventCb>,
        devices: Option<(Arc<dyn HidDevice>, Arc<dyn HidDevice>)>,
    ) -> Arc<Self> {
        Arc::new(Self {
            input: Mutex::new(None),
            control: Mutex::new(None),
            injected: devices,
            model: AtomicU32::new(0),
            status: Mutex::new(PendantStatus::default()),
            on_event: Mutex::new(on_event),
            on_error: Mutex::new(None),
            on_tick: Mutex::new(None),
            last_packed: Mutex::new(None),
            bad_reports: AtomicU64::new(0),
            read_errors: AtomicU64::new(0),
            stop: Arc::new(AtomicBool::new(false)),
            thread: Mutex::new(None),
        })
    }

    pub fn set_on_event(&self, cb: Option<PendantEventCb>) {
        *self.on_event.lock() = cb;
    }

    pub fn set_on_error(&self, cb: Option<PendantErrorCb>) {
        *self.on_error.lock() = cb;
    }

    pub fn set_on_tick(&self, cb: Option<PendantTickCb>) {
        *self.on_tick.lock() = cb;
    }

    pub fn status(&self) -> PendantStatus {
        *self.status.lock()
    }

    pub fn open(&self) -> bool {
        if let Some((inp, ctrl)) = &self.injected {
            *self.input.lock() = Some(Arc::clone(inp));
            *self.control.lock() = Some(Arc::clone(ctrl));
        } else {
            let Ok(api) = hidapi::HidApi::new() else {
                return false;
            };
            let mut input: Option<Arc<dyn HidDevice>> = None;
            let mut control: Option<Arc<dyn HidDevice>> = None;
            for info in find_pendants() {
                let Ok(cpath) = std::ffi::CString::new(info.path.clone()) else {
                    continue;
                };
                let Ok(dev) = api.open_path(&cpath) else {
                    continue;
                };
                self.model.store(info.model as u32, Ordering::SeqCst);
                let mut buf = [0u8; FEATURE_LEN];
                buf[0] = FEATURE_REPORT_ID;
                let is_ctrl = dev
                    .get_feature_report(&mut buf)
                    .is_ok_and(|n| n >= FEATURE_LEN);
                let wrapped: Arc<dyn HidDevice> = Arc::new(RealHidDevice::new(dev));
                if is_ctrl && control.is_none() {
                    control = Some(wrapped);
                } else if input.is_none() {
                    input = Some(wrapped);
                }
            }
            if control.is_none() {
                control = input.clone();
            }
            *self.input.lock() = input;
            *self.control.lock() = control;
        }
        if self.input.lock().is_none() {
            return false;
        }
        let _ = self.sync_day();
        let _ = self.read_status();
        true
    }

    pub fn close(&self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.thread.lock().take() {
            let _ = h.join();
        }
        *self.input.lock() = None;
        *self.control.lock() = None;
    }

    fn send_feature(&self, data: &[u8]) -> bool {
        let Some(ctrl) = self.control.lock().clone() else {
            return false;
        };
        ctrl.send_feature_report(data).is_ok()
    }

    pub fn sync_day(&self) -> bool {
        self.send_feature(&day_sync_report(None))
    }

    pub fn set_leds(&self, p0: u8, p1: u8) -> bool {
        let model = self.model.load(Ordering::SeqCst) as u16;
        self.send_feature(&output_report(p0, p1, None, model))
    }

    pub fn write_fid(&self, fid: u16) -> bool {
        self.send_feature(&fid_report(fid, None))
    }

    pub fn read_status(&self) -> PendantStatus {
        let ctrl = self.control.lock().clone();
        if let Some(c) = ctrl
            && let Ok(feat) = c.get_feature_report(FEATURE_REPORT_ID, FEATURE_LEN)
        {
            *self.status.lock() = PendantStatus::parse(&feat);
        }
        *self.status.lock()
    }

    pub fn poll(&self, timeout_ms: i32) -> io::Result<Option<PendantEvent>> {
        let dev = self
            .input
            .lock()
            .clone()
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected))?;
        let data = dev.read(INPUT_LEN, timeout_ms)?;
        if data.is_empty() {
            return Ok(None);
        }
        let Some(ev) = decode_input(&data, None) else {
            let n = self.bad_reports.fetch_add(1, Ordering::SeqCst) + 1;
            if n % 3 == 0 {
                let _ = self.sync_day();
            }
            return Ok(None);
        };
        {
            let mut last = self.last_packed.lock();
            if *last == Some(ev.packed()) {
                return Ok(None);
            }
            *last = Some(ev.packed());
        }
        let cb = self.on_event.lock().clone();
        if let Some(f) = cb {
            f(ev);
        }
        Ok(Some(ev))
    }

    pub fn start(self: &Arc<Self>) {
        self.stop.store(false, Ordering::SeqCst);
        let this = Arc::clone(self);
        let h = std::thread::Builder::new()
            .name("pendant".into())
            .spawn(move || {
                let mut last_status = std::time::Instant::now()
                    .checked_sub(std::time::Duration::from_secs(2))
                    .unwrap_or_else(std::time::Instant::now);
                while !this.stop.load(Ordering::SeqCst) {
                    match this.poll(80) {
                        Ok(_) => {}
                        Err(e) => {
                            this.read_errors.fetch_add(1, Ordering::SeqCst);
                            let cb = this.on_error.lock().clone();
                            if let Some(f) = cb {
                                f(&e.to_string());
                            }
                            let end =
                                std::time::Instant::now() + std::time::Duration::from_millis(400);
                            while !this.stop.load(Ordering::SeqCst)
                                && std::time::Instant::now() < end
                            {
                                std::thread::sleep(std::time::Duration::from_millis(20));
                            }
                            continue;
                        }
                    }
                    let tick_cb = this.on_tick.lock().clone();
                    if let Some(f) = tick_cb {
                        f();
                    }
                    if last_status.elapsed() >= std::time::Duration::from_secs(1) {
                        let _ = this.read_status();
                        last_status = std::time::Instant::now();
                    }
                }
            })
            .expect("spawn pendant thread");
        *self.thread.lock() = Some(h);
    }
}

/// Controller interface required by [`PendantJogMapper`].
pub trait PendantJogController: Send + Sync {
    fn jog_start(&self, axis: &str, direction: i32, fast: bool);
    fn jog_stop(&self, axis: Option<&str>);
    fn jog_keepalive(&self);
}

pub type ActionFn = Arc<dyn Fn() + Send + Sync>;

struct MapperInner {
    fast: bool,
    step_mode: bool,
    jogging: Option<&'static str>,
    laser_held: bool,
}

pub struct PendantJogMapper {
    ctl: Arc<dyn PendantJogController>,
    actions: Mutex<std::collections::BTreeMap<String, ActionFn>>,
    busy: Arc<dyn Fn() -> bool + Send + Sync>,
    leds: Option<Arc<dyn Fn(u8) + Send + Sync>>,
    dev_id: Arc<dyn Fn() -> u16 + Send + Sync>,
    inner: Mutex<MapperInner>,
}

impl PendantJogMapper {
    pub fn new(
        ctl: Arc<dyn PendantJogController>,
        busy: Arc<dyn Fn() -> bool + Send + Sync>,
        leds: Option<Arc<dyn Fn(u8) + Send + Sync>>,
        dev_id: Arc<dyn Fn() -> u16 + Send + Sync>,
    ) -> Arc<Self> {
        Arc::new(Self {
            ctl,
            actions: Mutex::new(std::collections::BTreeMap::new()),
            busy,
            leds,
            dev_id,
            inner: Mutex::new(MapperInner {
                fast: false,
                step_mode: false,
                jogging: None,
                laser_held: false,
            }),
        })
    }

    pub fn set_action(&self, name: impl Into<String>, cb: ActionFn) {
        self.actions.lock().insert(name.into(), cb);
    }

    pub fn set_jogging_for_test(&self, axis: Option<&'static str>) {
        self.inner.lock().jogging = axis;
    }

    pub fn is_fast(&self) -> bool {
        self.inner.lock().fast
    }

    pub fn is_step_mode(&self) -> bool {
        self.inner.lock().step_mode
    }

    /// Attach dead-man callbacks: immediate `jog_stop` + `laser_release` on HID error,
    /// `jog_keepalive` on every clean reader cycle while held.
    pub fn attach(self: &Arc<Self>, pendant: &Arc<Pendant>) {
        let m1 = Arc::clone(self);
        pendant.set_on_error(Some(Arc::new(move |_err| {
            m1.release();
        })));
        let m2 = Arc::clone(self);
        pendant.set_on_tick(Some(Arc::new(move || {
            m2.tick();
        })));
    }

    pub fn tick(&self) {
        let jogging = self.inner.lock().jogging.is_some();
        if jogging {
            self.ctl.jog_keepalive();
        }
    }

    pub fn release(&self) {
        let (jog, laser_fn) = {
            let mut st = self.inner.lock();
            let jog = st.jogging.take();
            let lf = if st.laser_held {
                st.laser_held = false;
                self.actions.lock().get("laser_release").cloned()
            } else {
                None
            };
            (jog, lf)
        };
        if let Some(axis) = jog {
            self.ctl.jog_stop(Some(axis));
        }
        if let Some(f) = laser_fn {
            f();
        }
    }

    pub fn handle(&self, ev: PendantEvent) -> Option<PendantAction> {
        let key = ev.key();
        if let Some(leds) = &self.leds {
            leds(if ev.down() {
                led_mask(key, (self.dev_id)())
            } else {
                0
            });
        }
        if (self.busy)() {
            self.release();
            if key == 0x0A {
                let stop_cb = self.actions.lock().get("stop").cloned();
                if let Some(f) = stop_cb {
                    f();
                }
                return Some(PendantAction::Named("stop"));
            }
            return None;
        }
        self.release();
        if !ev.down() {
            return None;
        }
        let table = if ev.is_fn() { FN_KEYMAP } else { KEYMAP };
        let act = table.iter().find(|&&(k, _)| k == key).map(|&(_, a)| a)?;
        match act {
            PendantAction::Jog(axis, dir) => {
                let fast = {
                    let mut st = self.inner.lock();
                    st.jogging = Some(axis);
                    st.fast
                };
                self.ctl.jog_start(axis, dir, fast);
                Some(act)
            }
            PendantAction::Named(name) => {
                {
                    let mut st = self.inner.lock();
                    match name {
                        "toggle_speed" => st.fast = !st.fast,
                        "toggle_step_mode" => st.step_mode = !st.step_mode,
                        "laser_hold" => st.laser_held = true,
                        _ => {}
                    }
                }
                let cb = self.actions.lock().get(name).cloned();
                if let Some(f) = cb {
                    f();
                }
                Some(act)
            }
        }
    }
}
