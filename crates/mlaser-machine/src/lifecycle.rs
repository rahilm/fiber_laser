//! Process-exit and panic/signal hooks ensuring every connected controller halts.
//! Mirrors `rebuild/mlaser/machine/lifecycle.py` (`docs/SAFETY.md` §3).

use crate::audit::{AuditLevel, audit_global};
use parking_lot::Mutex;
use serde_json::json;
use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::{Arc, Weak};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub trait HaltTarget: Send + Sync {
    fn safe_halt(&self, reason: &str);
    fn raise_fault(&self, reason: &str);
    fn wait_commands(&self, _timeout: Duration) {}
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LifecycleCall {
    pub path: String,
    pub reason: String,
}

thread_local! {
    static SYNC_DEPTH: Cell<usize> = const { Cell::new(0) };
}

pub struct LifecycleRegistry {
    targets: Mutex<Vec<Weak<dyn HaltTarget>>>,
    calls: Mutex<Vec<LifecycleCall>>,
    installed: Mutex<bool>,
    sig_thread: Mutex<Option<JoinHandle<()>>>,
}

impl Default for LifecycleRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl LifecycleRegistry {
    pub fn new() -> Self {
        Self {
            targets: Mutex::new(Vec::new()),
            calls: Mutex::new(Vec::new()),
            installed: Mutex::new(false),
            sig_thread: Mutex::new(None),
        }
    }

    pub fn register(&self, target: &Arc<dyn HaltTarget>) {
        let mut list = self.targets.lock();
        list.retain(|w| w.strong_count() > 0);
        let ptr = Arc::as_ptr(target) as *const () as usize;
        if !list.iter().any(|w| {
            w.upgrade()
                .is_some_and(|a| Arc::as_ptr(&a) as *const () as usize == ptr)
        }) {
            list.push(Arc::downgrade(target));
        }
    }

    pub fn unregister(&self, target: &Arc<dyn HaltTarget>) {
        let ptr = Arc::as_ptr(target) as *const () as usize;
        self.targets.lock().retain(|w| {
            w.upgrade()
                .is_some_and(|a| Arc::as_ptr(&a) as *const () as usize != ptr)
        });
    }

    pub fn targets(&self) -> Vec<Arc<dyn HaltTarget>> {
        let mut list = self.targets.lock();
        let mut out = Vec::new();
        list.retain(|w| {
            if let Some(arc) = w.upgrade() {
                out.push(arc);
                true
            } else {
                false
            }
        });
        out
    }

    pub fn calls(&self) -> Vec<LifecycleCall> {
        self.calls.lock().clone()
    }

    pub fn synchronous() -> bool {
        SYNC_DEPTH.with(|c| c.get() > 0)
    }

    pub fn halt_all(&self, path: &str, reason: &str, fault: bool) -> usize {
        SYNC_DEPTH.with(|c| c.set(c.get() + 1));
        let n = self.halt_all_inner(path, reason, fault);
        SYNC_DEPTH.with(|c| c.set(c.get().saturating_sub(1)));
        n
    }

    fn halt_all_inner(&self, path: &str, reason: &str, fault: bool) -> usize {
        {
            let mut calls = self.calls.lock();
            calls.push(LifecycleCall {
                path: path.to_string(),
                reason: reason.to_string(),
            });
            if calls.len() > 50 {
                let extra = calls.len() - 50;
                calls.drain(0..extra);
            }
        }
        let mut n = 0usize;
        for tgt in self.targets() {
            if fault {
                tgt.raise_fault(reason);
            } else {
                tgt.safe_halt(reason);
            }
            n += 1;
        }
        if n > 0
            && let Some(aud) = audit_global()
        {
            let mut fields = BTreeMap::new();
            fields.insert("path".into(), json!(path));
            fields.insert("reason".into(), json!(reason));
            fields.insert("controllers".into(), json!(n));
            aud.log_event("halt_all", AuditLevel::Warning, fields);
        }
        n
    }

    pub fn install(self: &Arc<Self>, install_signals: bool) {
        let mut installed = self.installed.lock();
        if *installed {
            return;
        }
        *installed = true;
        drop(installed);

        // Install unwinding panic hook (preserves `panic = "unwind"` Drop guards!)
        let prev = std::panic::take_hook();
        let reg_panic = Arc::clone(self);
        std::panic::set_hook(Box::new(move |info| {
            let msg = format!("uncaught panic: {info}");
            if let Some(aud) = audit_global() {
                aud.write_crash(&msg);
                let mut fields = BTreeMap::new();
                fields.insert("error".into(), json!(msg));
                aud.log_event("crash", AuditLevel::Critical, fields);
            }
            reg_panic.halt_all("panic_hook", &msg, true);
            if let Some(aud) = audit_global() {
                let _ = aud.drain_for_exit(Duration::from_secs(1));
            }
            prev(info);
        }));

        #[cfg(unix)]
        if install_signals {
            use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};
            use signal_hook::iterator::Signals;
            if let Ok(mut signals) = Signals::new([SIGINT, SIGTERM, SIGHUP]) {
                let reg_sig = Arc::clone(self);
                if let Ok(handle) = thread::Builder::new()
                    .name("mlaser-signals".to_string())
                    .spawn(move || {
                        for sig in signals.forever() {
                            let name = match sig {
                                SIGINT => "SIGINT",
                                SIGTERM => "SIGTERM",
                                SIGHUP => "SIGHUP",
                                _ => "SIGNAL",
                            };
                            reg_sig.halt_all("signal", &format!("signal {name}"), false);
                            if let Some(aud) = audit_global() {
                                let _ = aud.drain_for_exit(Duration::from_secs(1));
                            }
                            break;
                        }
                    })
                {
                    *self.sig_thread.lock() = Some(handle);
                }
            }
        }
        #[cfg(not(unix))]
        let _ = install_signals;
    }

    pub fn uninstall(&self) {
        let _ = self.sig_thread.lock().take();
        *self.installed.lock() = false;
    }

    pub fn is_installed(&self) -> bool {
        *self.installed.lock()
    }
}
