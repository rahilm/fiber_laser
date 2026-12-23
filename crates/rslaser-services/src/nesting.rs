//! Background nesting worker (`NestService`) with progress polling, cooperative cancellation,
//! and run-comparison history (`NestRunHistory`).
//!
//! Generic over the solver result type `R` so `rslaser-services` stays decoupled from
//! `rslaser-nest` while sharing identical lifecycle and comparison semantics across UI and CLI.

use crossbeam_channel::{Receiver, bounded};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Instant;

/// Live progress snapshot reported by [`NestService::poll_progress`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct NestProgress {
    pub fraction: f64,
    pub message: String,
    pub running: bool,
    pub cancelled: bool,
}

/// Summary metrics for one finished nesting run, used in the comparison table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NestRunSummary {
    pub run_number: u64,
    pub engine: String,
    pub sheets: usize,
    pub utilisation: f64,
    pub placed: usize,
    pub unplaced: usize,
    pub elapsed_s: f64,
    pub spacing_mm: f64,
    pub margin_mm: f64,
    pub rotation_step_deg: f64,
    pub cut_length_mm: f64,
    pub pierces: usize,
    pub common_line: bool,
    pub part_in_hole: bool,
}

impl Default for NestRunSummary {
    fn default() -> Self {
        Self {
            run_number: 0,
            engine: "default".to_string(),
            sheets: 0,
            utilisation: 0.0,
            placed: 0,
            unplaced: 0,
            elapsed_s: 0.0,
            spacing_mm: 0.0,
            margin_mm: 0.0,
            rotation_step_deg: 90.0,
            cut_length_mm: 0.0,
            pierces: 0,
            common_line: false,
            part_in_hole: false,
        }
    }
}

/// Ordered history of completed nesting runs supporting best-run selection.
#[derive(Debug, Clone, Default)]
pub struct NestRunHistory {
    runs: Vec<NestRunSummary>,
    next_number: u64,
}

impl NestRunHistory {
    pub fn new() -> Self {
        Self {
            runs: Vec::new(),
            next_number: 1,
        }
    }

    pub fn record(&mut self, mut summary: NestRunSummary) -> u64 {
        if summary.run_number == 0 {
            summary.run_number = self.next_number;
        }
        self.next_number = self.next_number.max(summary.run_number.saturating_add(1));
        let num = summary.run_number;
        self.runs.push(summary);
        num
    }

    pub fn runs(&self) -> &[NestRunSummary] {
        &self.runs
    }

    pub fn clear(&mut self) {
        self.runs.clear();
    }

    /// Best run: fewest unplaced parts, then fewest sheets, then highest utilisation.
    pub fn best(&self) -> Option<&NestRunSummary> {
        self.runs.iter().min_by(|a, b| {
            a.unplaced
                .cmp(&b.unplaced)
                .then_with(|| a.sheets.cmp(&b.sheets))
                .then_with(|| {
                    b.utilisation
                        .partial_cmp(&a.utilisation)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| a.run_number.cmp(&b.run_number))
        })
    }
}

struct SharedState {
    fraction: f64,
    message: String,
    running: bool,
}

/// Background worker running a nesting closure on a dedicated OS thread.
pub struct NestService<R: Send + 'static> {
    shared: Arc<Mutex<SharedState>>,
    cancel: Arc<AtomicBool>,
    result_rx: Option<Receiver<Result<(R, f64), String>>>,
    thread: Option<JoinHandle<()>>,
    history: NestRunHistory,
}

impl<R: Send + 'static> Default for NestService<R> {
    fn default() -> Self {
        Self::new()
    }
}

impl<R: Send + 'static> std::fmt::Debug for NestService<R> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NestService")
            .field("running", &self.is_running())
            .field("runs", &self.history.runs().len())
            .finish_non_exhaustive()
    }
}

impl<R: Send + 'static> NestService<R> {
    pub fn new() -> Self {
        Self {
            shared: Arc::new(Mutex::new(SharedState {
                fraction: 0.0,
                message: String::new(),
                running: false,
            })),
            cancel: Arc::new(AtomicBool::new(false)),
            result_rx: None,
            thread: None,
            history: NestRunHistory::new(),
        }
    }

    pub fn is_running(&self) -> bool {
        self.shared.lock().running
    }

    pub fn history(&self) -> &NestRunHistory {
        &self.history
    }

    pub fn history_mut(&mut self) -> &mut NestRunHistory {
        &mut self.history
    }

    pub fn record_summary(&mut self, summary: NestRunSummary) -> u64 {
        self.history.record(summary)
    }

    /// Launch `work(cancel_flag, progress_cb)` on a background OS thread.
    /// Returns `false` if a run is already active.
    pub fn start_async<F>(&mut self, work: F) -> bool
    where
        F: FnOnce(&AtomicBool, &dyn Fn(f64, &str)) -> Result<R, String> + Send + 'static,
    {
        if self.is_running() {
            return false;
        }
        // Clean up any finished previous handle.
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        self.cancel.store(false, Ordering::Release);
        {
            let mut st = self.shared.lock();
            st.fraction = 0.0;
            st.message.clear();
            st.running = true;
        }

        let (tx, rx) = bounded(1);
        let shared = Arc::clone(&self.shared);
        let cancel = Arc::clone(&self.cancel);
        let handle = std::thread::Builder::new()
            .name("rslaser-nest".to_string())
            .spawn(move || {
                let t0 = Instant::now();
                let shared_prog = Arc::clone(&shared);
                let report = |frac: f64, msg: &str| {
                    let mut st = shared_prog.lock();
                    st.fraction = frac.clamp(0.0, 1.0);
                    st.message = msg.to_string();
                };
                let outcome = work(&cancel, &report).map(|val| (val, t0.elapsed().as_secs_f64()));
                {
                    let mut st = shared.lock();
                    if outcome.is_ok() {
                        st.fraction = 1.0;
                    }
                    st.running = false;
                }
                let _ = tx.send(outcome);
            });

        match handle {
            Ok(h) => {
                self.result_rx = Some(rx);
                self.thread = Some(h);
                true
            }
            Err(_) => {
                self.shared.lock().running = false;
                false
            }
        }
    }

    /// Signal cooperative cancellation to the running worker.
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    /// Poll current progress and retrieve the finished result if ready.
    pub fn poll_progress(&mut self) -> (NestProgress, Option<Result<R, String>>) {
        let maybe_done = if let Some(rx) = &self.result_rx {
            match rx.try_recv() {
                Ok(res) => Some(res),
                Err(crossbeam_channel::TryRecvError::Empty) => None,
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    Some(Err("nest worker terminated unexpectedly".to_string()))
                }
            }
        } else {
            None
        };

        let result = if let Some(res) = maybe_done {
            self.result_rx = None;
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
            self.shared.lock().running = false;
            Some(res.map(|(val, _elapsed)| val))
        } else {
            None
        };

        let st = self.shared.lock();
        let prog = NestProgress {
            fraction: st.fraction,
            message: st.message.clone(),
            running: st.running,
            cancelled: self.cancel.load(Ordering::Acquire),
        };
        (prog, result)
    }

    /// Block until the active background worker finishes and return its result.
    pub fn wait(&mut self) -> Option<Result<R, String>> {
        let rx = self.result_rx.take()?;
        let res = rx
            .recv()
            .unwrap_or_else(|_| Err("nest worker disconnected".to_string()));
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        self.shared.lock().running = false;
        Some(res.map(|(val, _elapsed)| val))
    }
}

impl<R: Send + 'static> Drop for NestService<R> {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn nest_service_runs_async_reports_progress_and_cancels() {
        let mut svc: NestService<usize> = NestService::new();
        assert!(svc.start_async(|cancel, prog| {
            for step in 1..=5 {
                if cancel.load(Ordering::Acquire) {
                    return Err("cancelled".to_string());
                }
                prog(step as f64 / 5.0, &format!("step {step}"));
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(42)
        }));
        assert!(!svc.start_async(|_, _| Ok(0))); // busy refusal
        assert_eq!(svc.wait(), Some(Ok(42)));
        let (p, _) = svc.poll_progress();
        assert!(!p.running);
        assert!((p.fraction - 1.0).abs() < 1e-9);

        // Cancel test
        assert!(svc.start_async(|cancel, prog| {
            for step in 0..200 {
                if cancel.load(Ordering::Acquire) {
                    return Err("cancelled".to_string());
                }
                prog(step as f64 / 200.0, "working");
                std::thread::sleep(Duration::from_millis(2));
            }
            Ok(99)
        }));
        svc.cancel();
        assert_eq!(svc.wait(), Some(Err("cancelled".to_string())));
    }

    #[test]
    fn nest_run_history_ranks_unplaced_then_sheets_then_utilisation() {
        let mut h = NestRunHistory::new();
        h.record(NestRunSummary {
            engine: "a".into(),
            sheets: 2,
            utilisation: 0.90,
            unplaced: 1,
            ..Default::default()
        });
        h.record(NestRunSummary {
            engine: "b".into(),
            sheets: 2,
            utilisation: 0.65,
            unplaced: 0,
            ..Default::default()
        });
        let best_id = h.record(NestRunSummary {
            engine: "c".into(),
            sheets: 2,
            utilisation: 0.78,
            unplaced: 0,
            ..Default::default()
        });
        assert_eq!(h.best().unwrap().run_number, best_id);
        assert_eq!(h.best().unwrap().engine, "c");
    }
}
