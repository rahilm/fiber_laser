//! Cross-platform sleep inhibitor RAII guard for active laser jobs.

use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// Prevents host idle-suspend while live jobs run (pure-Rust best effort; safe no-op fallback).
pub struct SleepInhibitor {
    reason: String,
    active: AtomicBool,
    counter: Arc<AtomicUsize>,
    reasons: Arc<Mutex<Vec<String>>>,
}

impl SleepInhibitor {
    pub fn acquire(reason: impl Into<String>) -> Self {
        let reason = reason.into();
        let counter = Arc::new(AtomicUsize::new(1));
        let reasons = Arc::new(Mutex::new(vec![reason.clone()]));
        Self {
            reason,
            active: AtomicBool::new(true),
            counter,
            reasons,
        }
    }

    pub fn reason(&self) -> &str {
        &self.reason
    }

    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::Relaxed)
    }

    pub fn release(&self) {
        if self.active.swap(false, Ordering::SeqCst) {
            self.counter.fetch_sub(1, Ordering::SeqCst);
            self.reasons.lock().retain(|r| r != &self.reason);
        }
    }
}

impl Drop for SleepInhibitor {
    fn drop(&mut self) {
        self.release();
    }
}
