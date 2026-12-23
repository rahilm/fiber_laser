//! Single ordered FIFO operator command executor off the UI thread.
//! Mirrors `rebuild/rslaser/controller/commands.py` (`docs/SAFETY.md` §4b).

use parking_lot::{Condvar, Mutex};
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::{JoinHandle, ThreadId};
use std::time::Duration;

pub type StaleCheckFn = Arc<dyn Fn(u64) -> Option<String> + Send + Sync>;
pub type CmdChangeFn = Arc<dyn Fn(usize, &str) + Send + Sync>;
pub type CmdDroppedFn = Arc<dyn Fn(&CommandTicket) + Send + Sync>;
pub type CmdWorkFn = Box<dyn FnOnce() -> Result<(), String> + Send>;

struct TicketInner {
    error: Option<String>,
    dropped: String,
    done: bool,
}

#[derive(Clone)]
pub struct CommandTicket {
    pub what: String,
    pub generation: Option<u64>,
    pub drop_if_stale: bool,
    inner: Arc<(Mutex<TicketInner>, Condvar)>,
}

impl CommandTicket {
    pub fn new(what: impl Into<String>, generation: Option<u64>, drop_if_stale: bool) -> Self {
        Self {
            what: what.into(),
            generation,
            drop_if_stale,
            inner: Arc::new((
                Mutex::new(TicketInner {
                    error: None,
                    dropped: String::new(),
                    done: false,
                }),
                Condvar::new(),
            )),
        }
    }

    pub fn is_done(&self) -> bool {
        self.inner.0.lock().done
    }

    pub fn dropped_reason(&self) -> String {
        self.inner.0.lock().dropped.clone()
    }

    pub fn error(&self) -> Option<String> {
        self.inner.0.lock().error.clone()
    }

    pub fn wait(&self, timeout: Duration) -> bool {
        let mut g = self.inner.0.lock();
        if g.done {
            return true;
        }
        let res = self.inner.1.wait_for(&mut g, timeout);
        g.done || !res.timed_out()
    }

    pub(crate) fn finish(&self, dropped: Option<String>, error: Option<String>) {
        let mut g = self.inner.0.lock();
        if let Some(d) = dropped {
            g.dropped = d;
        }
        g.error = error;
        g.done = true;
        self.inner.1.notify_all();
    }
}

struct QueuedCmd {
    ticket: CommandTicket,
    work: CmdWorkFn,
}

struct ExecInner {
    q: VecDeque<QueuedCmd>,
    current: Option<CommandTicket>,
    stop: bool,
    worker_id: Option<ThreadId>,
}

/// Single ordered FIFO worker thread honoring `start_generation` stale dropping.
/// Off-commands (`drop_if_stale = false`) are NEVER dropped.
pub struct CommandExecutor {
    pub name: String,
    stale: Option<StaleCheckFn>,
    on_change: Option<CmdChangeFn>,
    on_dropped: Option<CmdDroppedFn>,
    inner: Arc<(Mutex<ExecInner>, Condvar)>,
    thread: Mutex<Option<JoinHandle<()>>>,
    current_gen: Arc<Mutex<Option<(String, u64)>>>,
    pub completed: Arc<AtomicU64>,
    started: AtomicBool,
}

impl CommandExecutor {
    pub fn new(
        name: impl Into<String>,
        stale: Option<StaleCheckFn>,
        on_change: Option<CmdChangeFn>,
        on_dropped: Option<CmdDroppedFn>,
    ) -> Self {
        Self {
            name: name.into(),
            stale,
            on_change,
            on_dropped,
            inner: Arc::new((
                Mutex::new(ExecInner {
                    q: VecDeque::new(),
                    current: None,
                    stop: false,
                    worker_id: None,
                }),
                Condvar::new(),
            )),
            thread: Mutex::new(None),
            current_gen: Arc::new(Mutex::new(None)),
            completed: Arc::new(AtomicU64::new(0)),
            started: AtomicBool::new(false),
        }
    }

    pub fn start(&self) {
        if self
            .started
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }
        let shared = Arc::clone(&self.inner);
        let stale = self.stale.clone();
        let on_change = self.on_change.clone();
        let on_dropped = self.on_dropped.clone();
        let current_gen = Arc::clone(&self.current_gen);
        let completed = Arc::clone(&self.completed);
        let name = self.name.clone();
        let handle = std::thread::Builder::new()
            .name(name)
            .spawn(move || {
                shared.0.lock().worker_id = Some(std::thread::current().id());
                loop {
                    let (item, pending_now) = {
                        let mut g = shared.0.lock();
                        while g.q.is_empty() && !g.stop {
                            shared.1.wait(&mut g);
                        }
                        if g.q.is_empty() && g.stop {
                            g.worker_id = None;
                            shared.1.notify_all();
                            break;
                        }
                        let item = g.q.pop_front().unwrap();
                        g.current = Some(item.ticket.clone());
                        let pending_now = g.q.len() + 1;
                        (item, pending_now)
                    };
                    if let Some(cb) = &on_change {
                        cb(pending_now, &item.ticket.what);
                    }
                    let drop_reason = if item.ticket.drop_if_stale
                        && let Some(g) = item.ticket.generation
                        && let Some(check) = &stale
                    {
                        check(g)
                    } else {
                        None
                    };
                    if let Some(reason) = drop_reason {
                        item.ticket.finish(Some(reason), None);
                        if let Some(cb) = &on_dropped {
                            cb(&item.ticket);
                        }
                    } else {
                        if let Some(g) = item.ticket.generation {
                            *current_gen.lock() = Some((item.ticket.what.clone(), g));
                        } else {
                            *current_gen.lock() = None;
                        }
                        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(item.work));
                        *current_gen.lock() = None;
                        match res {
                            Ok(Ok(())) => item.ticket.finish(None, None),
                            Ok(Err(e)) => item.ticket.finish(None, Some(e)),
                            Err(_) => item
                                .ticket
                                .finish(None, Some("command panicked".to_string())),
                        }
                    }
                    completed.fetch_add(1, Ordering::SeqCst);
                    let (pending_after, empty) = {
                        let mut g = shared.0.lock();
                        g.current = None;
                        let empty = g.q.is_empty();
                        if empty {
                            shared.1.notify_all();
                        }
                        (g.q.len(), empty)
                    };
                    if let Some(cb) = &on_change {
                        let what = if empty { "" } else { &item.ticket.what };
                        cb(pending_after, what);
                    }
                }
            })
            .expect("spawn command executor thread");
        *self.thread.lock() = Some(handle);
    }

    pub fn on_worker(&self) -> bool {
        self.inner.0.lock().worker_id == Some(std::thread::current().id())
    }

    pub fn pending(&self) -> usize {
        let g = self.inner.0.lock();
        g.q.len() + usize::from(g.current.is_some())
    }

    pub fn submit(
        &self,
        what: impl Into<String>,
        generation: Option<u64>,
        drop_if_stale: bool,
        work: CmdWorkFn,
    ) -> CommandTicket {
        self.start();
        let ticket = CommandTicket::new(what, generation, drop_if_stale);
        let pending = {
            let mut g = self.inner.0.lock();
            g.q.push_back(QueuedCmd {
                ticket: ticket.clone(),
                work,
            });
            let p = g.q.len() + usize::from(g.current.is_some());
            self.inner.1.notify_one();
            p
        };
        if let Some(cb) = &self.on_change {
            cb(pending, &ticket.what);
        }
        ticket
    }

    /// Returns a veto reason if the command currently running on the worker thread has a stale
    /// `start_generation` (so motion/emission requests emitted mid-command are blocked!).
    pub fn stale_reason(&self) -> Option<String> {
        if !self.on_worker() {
            return None;
        }
        let (what, generation) = self.current_gen.lock().clone()?;
        let why = self.stale.as_ref()?(generation)?;
        Some(format!("{what}: {why}"))
    }

    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let mut g = self.inner.0.lock();
        let deadline = std::time::Instant::now() + timeout;
        while !g.q.is_empty() || g.current.is_some() {
            let rem = deadline.saturating_duration_since(std::time::Instant::now());
            if rem.is_zero() {
                return false;
            }
            if self.inner.1.wait_for(&mut g, rem).timed_out()
                && (!g.q.is_empty() || g.current.is_some())
            {
                return false;
            }
        }
        true
    }

    pub fn shutdown(&self) {
        let mut g = self.inner.0.lock();
        g.stop = true;
        self.inner.1.notify_all();
        drop(g);
        if let Some(h) = self.thread.lock().take() {
            let _ = h.join();
        }
        self.started.store(false, Ordering::SeqCst);
    }
}

impl Drop for CommandExecutor {
    fn drop(&mut self) {
        self.shutdown();
    }
}
