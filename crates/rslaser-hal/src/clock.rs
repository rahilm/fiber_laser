//! Injectable time sources (`SystemClock` and deterministic thread-free `ManualClock`).
//! Matches `rslaser-supervisor::clock` method-for-method so `rslaser-supervisor` can re-export it.

use parking_lot::{Condvar, Mutex};
use std::cell::Cell;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

pub trait Clock: Send + Sync {
    fn is_virtual(&self) -> bool;
    fn monotonic(&self) -> f64;
    fn sleep(&self, seconds: f64);
}

pub trait SimStepper: Send + Sync {
    fn step(&self, dt: f64);
}

static EPOCH: OnceLock<Instant> = OnceLock::new();

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl SystemClock {
    pub const fn new() -> Self {
        Self
    }

    pub fn now_s() -> f64 {
        EPOCH.get_or_init(Instant::now).elapsed().as_secs_f64()
    }
}

impl Clock for SystemClock {
    fn is_virtual(&self) -> bool {
        false
    }

    fn monotonic(&self) -> f64 {
        Self::now_s()
    }

    fn sleep(&self, seconds: f64) {
        if seconds > 0.0 {
            std::thread::sleep(Duration::from_secs_f64(seconds));
        }
    }
}

pub type ClockListener = Arc<dyn Fn(f64) + Send + Sync>;

thread_local! {
    static IN_LISTENER: Cell<bool> = const { Cell::new(false) };
}

struct ManualInner {
    t: f64,
    slice_s: f64,
    stepper: Option<Arc<dyn SimStepper>>,
    gate: Option<f64>,
    parked: usize,
    parks: usize,
    listeners: Vec<(u64, ClockListener)>,
    next_listener_id: u64,
}

pub struct ManualClock {
    inner: Mutex<ManualInner>,
    cv: Condvar,
}

impl ManualClock {
    pub fn new(start: f64, slice_s: f64) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(ManualInner {
                t: start,
                slice_s: slice_s.max(1e-6),
                stepper: None,
                gate: None,
                parked: 0,
                parks: 0,
                listeners: Vec::new(),
                next_listener_id: 1,
            }),
            cv: Condvar::new(),
        })
    }

    pub fn default_clock() -> Arc<Self> {
        Self::new(1000.0, 0.002)
    }

    pub fn attach_stepper(&self, stepper: Arc<dyn SimStepper>) {
        self.inner.lock().stepper = Some(stepper);
    }

    pub fn add_listener(&self, listener: ClockListener) -> u64 {
        let mut inner = self.inner.lock();
        let id = inner.next_listener_id;
        inner.next_listener_id += 1;
        inner.listeners.push((id, listener));
        id
    }

    pub fn remove_listener(&self, id: u64) {
        self.inner.lock().listeners.retain(|(i, _)| *i != id);
    }

    pub fn parked(&self) -> usize {
        self.inner.lock().parked
    }

    fn step_unlocked(
        stepper: Option<&Arc<dyn SimStepper>>,
        t: &mut f64,
        slice_s: f64,
        mut dt: f64,
    ) {
        while dt > 1e-12 {
            let d = dt.min(slice_s);
            if let Some(s) = stepper {
                s.step(d);
            }
            *t += d;
            dt -= d;
        }
    }

    pub fn advance(&self, seconds: f64) {
        if seconds <= 0.0 {
            return;
        }
        let target = self.inner.lock().t + seconds;
        loop {
            let (now, listeners) = {
                let mut inner = self.inner.lock();
                let left = target - inner.t;
                if left <= 1e-12 {
                    break;
                }
                let mut chunk = left.min(inner.slice_s);
                if let Some(gate) = inner.gate {
                    if inner.t + chunk > gate {
                        let step = (gate - inner.t).max(0.0);
                        let stepper = inner.stepper.clone();
                        let slice = inner.slice_s;
                        let mut t = inner.t;
                        drop(inner);
                        Self::step_unlocked(stepper.as_ref(), &mut t, slice, step);
                        inner = self.inner.lock();
                        inner.t = t;
                        inner.parked += 1;
                        inner.parks += 1;
                        self.cv.notify_all();
                        while let Some(g) = inner.gate {
                            if inner.t >= g {
                                self.cv.wait_for(&mut inner, Duration::from_millis(50));
                            } else {
                                break;
                            }
                        }
                        inner.parked = inner.parked.saturating_sub(1);
                        continue;
                    }
                    chunk = chunk.min((gate - inner.t).max(0.0));
                }
                let stepper = inner.stepper.clone();
                let slice = inner.slice_s;
                let mut t = inner.t;
                drop(inner);
                Self::step_unlocked(stepper.as_ref(), &mut t, slice, chunk);
                inner = self.inner.lock();
                inner.t = t;
                let listeners: Vec<ClockListener> =
                    inner.listeners.iter().map(|(_, f)| Arc::clone(f)).collect();
                (inner.t, listeners)
            };

            if !listeners.is_empty() && !IN_LISTENER.with(|c| c.get()) {
                IN_LISTENER.with(|c| c.set(true));
                for l in listeners {
                    l(now);
                }
                IN_LISTENER.with(|c| c.set(false));
            }
        }
    }

    pub fn hold_at(&self, t: f64) {
        let mut inner = self.inner.lock();
        inner.gate = Some(t);
        self.cv.notify_all();
    }

    pub fn hold_after(&self, seconds: f64) {
        let now = self.monotonic();
        self.hold_at(now + seconds);
    }

    pub fn release(&self) {
        let mut inner = self.inner.lock();
        inner.gate = None;
        self.cv.notify_all();
    }

    pub fn wait_parked(&self, timeout: Duration) -> bool {
        let end = Instant::now() + timeout;
        let mut inner = self.inner.lock();
        while inner.parked == 0 {
            let now = Instant::now();
            if now >= end {
                return false;
            }
            self.cv.wait_for(&mut inner, end - now);
        }
        true
    }

    pub fn run_to_gate(&self, seconds: f64, timeout: Duration) -> bool {
        let target_parks = {
            let mut inner = self.inner.lock();
            let n = inner.parks;
            inner.gate = Some(inner.t + seconds);
            self.cv.notify_all();
            n
        };
        let end = Instant::now() + timeout;
        let mut inner = self.inner.lock();
        while inner.parks <= target_parks {
            let now = Instant::now();
            if now >= end {
                return false;
            }
            self.cv.wait_for(&mut inner, end - now);
        }
        true
    }
}

impl Clock for ManualClock {
    fn is_virtual(&self) -> bool {
        true
    }

    fn monotonic(&self) -> f64 {
        self.inner.lock().t
    }

    fn sleep(&self, seconds: f64) {
        if seconds > 0.0 {
            self.advance(seconds);
        }
        std::thread::yield_now();
    }
}
