//! Thread-safe typed event bus (`rebuild/rslaser/machine/events.py`).

use crate::safety::unix_now_s;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

pub const DEFAULT_HISTORY_LEN: usize = 200;

/// Typed machine event matching `rebuild/rslaser/machine/events.py`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum MachineEvent {
    JobStarted {
        mode: String,
        info: String,
        resume: bool,
        tracked: bool,
    },
    JobProgress {
        mode: String,
        fraction: f64,
        index: i64,
    },
    JobFinished {
        mode: String,
        ok: bool,
        reason: String,
        resume: bool,
        tracked: bool,
        duration_s: f64,
    },
    AlarmRaised {
        alarms: Vec<String>,
        active: Vec<String>,
    },
    AlarmCleared {
        alarms: Vec<String>,
        active: Vec<String>,
    },
    LinkLost {
        reason: String,
        during_job: bool,
    },
    LinkRestored,
    Armed,
    Disarmed {
        reason: String,
    },
    StateChanged {
        old: String,
        new: String,
        reason: String,
        fault: String,
    },
    Log {
        message: String,
        level: u8,
        detail: String,
    },
    CommandsPending {
        pending: usize,
        what: String,
    },
    BreakpointChanged {
        present: bool,
        index: Option<usize>,
        x: Option<f64>,
        y: Option<f64>,
    },
    HomingDone {
        ok: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub timestamp_s: f64,
    pub event: MachineEvent,
}

impl EventEnvelope {
    pub fn now(event: MachineEvent) -> Self {
        Self {
            timestamp_s: unix_now_s(),
            event,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SubscriptionId(pub u64);

pub type EventHandler = Arc<dyn Fn(&EventEnvelope) + Send + Sync>;
pub type DispatcherFn = Arc<dyn Fn(Box<dyn FnOnce() + Send>) + Send + Sync>;

struct Subscriber {
    id: SubscriptionId,
    handler: EventHandler,
}

/// Publish/subscribe event bus where panicking handlers never break publishers
/// or other subscribers.
pub struct EventBus {
    subs: Mutex<Vec<Subscriber>>,
    history: Mutex<VecDeque<EventEnvelope>>,
    history_len: usize,
    dispatcher: Mutex<Option<DispatcherFn>>,
    next_id: AtomicU64,
    handler_errors: AtomicUsize,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}

impl EventBus {
    pub fn new() -> Self {
        Self {
            subs: Mutex::new(Vec::new()),
            history: Mutex::new(VecDeque::with_capacity(DEFAULT_HISTORY_LEN)),
            history_len: DEFAULT_HISTORY_LEN,
            dispatcher: Mutex::new(None),
            next_id: AtomicU64::new(1),
            handler_errors: AtomicUsize::new(0),
        }
    }

    pub fn subscribe(&self, handler: EventHandler) -> SubscriptionId {
        let id = SubscriptionId(self.next_id.fetch_add(1, Ordering::Relaxed));
        self.subs.lock().push(Subscriber { id, handler });
        id
    }

    pub fn unsubscribe(&self, id: SubscriptionId) {
        self.subs.lock().retain(|s| s.id != id);
    }

    pub fn set_dispatcher(&self, dispatcher: Option<DispatcherFn>) {
        *self.dispatcher.lock() = dispatcher;
    }

    pub fn handler_errors(&self) -> usize {
        self.handler_errors.load(Ordering::Relaxed)
    }

    pub fn publish(&self, event: MachineEvent) {
        let env = Arc::new(EventEnvelope::now(event));
        let handlers: Vec<EventHandler> = {
            let subs = self.subs.lock();
            subs.iter().map(|s| Arc::clone(&s.handler)).collect()
        };
        {
            let mut hist = self.history.lock();
            hist.push_back((*env).clone());
            while hist.len() > self.history_len {
                hist.pop_front();
            }
        }
        if handlers.is_empty() {
            return;
        }
        let disp = self.dispatcher.lock().clone();
        if let Some(d) = disp {
            let env_c = Arc::clone(&env);
            let count = Arc::new(AtomicUsize::new(0));
            let count_c = Arc::clone(&count);
            let res = catch_unwind(AssertUnwindSafe(move || {
                d(Box::new(move || {
                    deliver(&handlers, &env_c, &count_c);
                }));
            }));
            if res.is_err() {
                self.handler_errors.fetch_add(1, Ordering::Relaxed);
            }
            let errs = count.load(Ordering::Relaxed);
            if errs > 0 {
                self.handler_errors.fetch_add(errs, Ordering::Relaxed);
            }
        } else {
            let count = AtomicUsize::new(0);
            deliver(&handlers, &env, &count);
            let errs = count.load(Ordering::Relaxed);
            if errs > 0 {
                self.handler_errors.fetch_add(errs, Ordering::Relaxed);
            }
        }
    }

    pub fn history(&self) -> Vec<EventEnvelope> {
        self.history.lock().iter().cloned().collect()
    }

    pub fn last_matching<F>(&self, pred: F) -> Option<EventEnvelope>
    where
        F: Fn(&MachineEvent) -> bool,
    {
        self.history
            .lock()
            .iter()
            .rev()
            .find(|e| pred(&e.event))
            .cloned()
    }
}

fn deliver(handlers: &[EventHandler], env: &EventEnvelope, errs: &AtomicUsize) {
    for h in handlers {
        if catch_unwind(AssertUnwindSafe(|| h(env))).is_err() {
            errs.fetch_add(1, Ordering::Relaxed);
        }
    }
}
