//! Job streaming: `JobStreamer` (`1200 ms` FIFO cap, `40 ms` underrun watchdog, mandatory
//! `op 3001` end marker, zero auto-restart, move-only `StartGateToken`) and self-exec
//! `ProcessStreamer` (`--stream-worker` child watching parent pipe `EOF`).
//! Mirrors `rebuild/rslaser/controller/stream.py` (`docs/SAFETY.md` §6).

use crate::gate::StartGateToken;
use rslaser_protocol::frames as F;
use rslaser_supervisor::{
    CardHandle, ChildPolicy, Clock, HaltParams, McStatus, SafetySupervisor, SystemClock,
    TransportConfig,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use thiserror::Error;

pub const FAULT_CODE: i32 = 9200;
pub const DEFAULT_MAX_BUFFER_MS: f64 = 1200.0;
pub const STREAM_PROTO: u32 = 3;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
#[error("{kind}: {detail} (code {code})")]
pub struct StreamFault {
    pub kind: String,
    pub detail: String,
    pub exec_index: i64,
    pub code: i32,
}

impl StreamFault {
    pub fn new(kind: impl Into<String>, detail: impl Into<String>, exec_index: i64) -> Self {
        Self {
            kind: kind.into(),
            detail: detail.into(),
            exec_index,
            code: FAULT_CODE,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StreamStats {
    pub frames: u64,
    pub items: u64,
    pub words: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BufferStats {
    pub capacity: usize,
    pub prefill_ms: f64,
    pub max_buffer_ms: f64,
    pub peak_buffer_ms: f64,
    pub min_buffer_ms: Option<f64>,
    pub min_free: Option<usize>,
    pub watchdog_trips: u64,
    pub restarts: u64,
    pub polls: u64,
    pub samples: Vec<(f64, f64)>,
}

/// Wire representation passed to `JobStreamer` and `ProcessStreamer`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireJob {
    pub wire: Vec<Vec<u32>>,
    pub period_ms: f64,
    pub duration_s: f64,
    pub groups: Option<Vec<usize>>,
}

impl WireJob {
    pub fn new(wire: Vec<Vec<u32>>, period_ms: f64) -> Self {
        Self {
            wire,
            period_ms,
            duration_s: 0.0,
            groups: None,
        }
    }

    pub fn ensure_end_marker(&mut self) {
        if !self.wire.is_empty()
            && self
                .wire
                .last()
                .and_then(|w| w.first())
                .map(|h| (h & 0xFFFF) as u16)
                != Some(rslaser_protocol::Op::Mark as u16)
        {
            self.wire.push(F::encode_mark());
        }
    }

    pub fn frames(&self, first_seq: u32) -> Vec<Vec<u32>> {
        if let Some(starts) = &self.groups {
            let mut groups = Vec::new();
            for w in starts.windows(2) {
                if w[1] > w[0] && w[1] <= self.wire.len() {
                    groups.push(self.wire[w[0]..w[1]].to_vec());
                }
            }
            if let Some(&last) = starts.last()
                && last < self.wire.len()
            {
                groups.push(self.wire[last..].to_vec());
            }
            F::build_fifo_frames_grouped(&groups, first_seq, F::MAX_FRAME - 14)
        } else {
            F::build_fifo_frames(&self.wire, first_seq, F::MAX_FRAME - 14)
        }
    }
}

/// Cumulative bytes and cumulative replay time (ms) after each wire item.
pub fn wire_timing(wire: &[Vec<u32>], period_ms: f64) -> (Vec<usize>, Vec<f64>) {
    let mut cb = Vec::with_capacity(wire.len());
    let mut ct = Vec::with_capacity(wire.len());
    let mut b = 0usize;
    let mut t = 0.0f64;
    for w in wire {
        b += 4 * w.len();
        if w.first()
            .is_some_and(|h| (h & 0xFFFF) as u16 == rslaser_protocol::Op::Step as u16)
        {
            t += period_ms;
        }
        cb.push(b);
        ct.push(t);
    }
    (cb, ct)
}

pub type StreamProgressCb = Arc<dyn Fn(f64, usize) + Send + Sync>;
pub type StreamStatusCb = Arc<dyn Fn(&McStatus) + Send + Sync>;
pub type StreamEventCb = Arc<dyn Fn(&str, f64, usize) + Send + Sync>;

pub struct PreparedJob {
    wire_len: usize,
    cum: Vec<usize>,
    ctime: Vec<f64>,
    frames: Vec<Vec<u32>>,
    frame_end: Vec<usize>,
    frame_bytes: Vec<usize>,
}

/// In-thread FIFO streamer enforcing `max_buffer_ms` (1200 ms), `watchdog_ms` (40 ms),
/// zero auto-restart, and mandatory move-only [`StartGateToken`] on `start()`.
pub struct JobStreamer {
    pub card: CardHandle,
    pub clock: Arc<dyn Clock>,
    pub axis_mask: u32,
    pub max_buffer_ms: Option<f64>,
    pub prefill_ms: Option<f64>,
    pub watchdog_ms: Option<f64>,
    pub pwm_freq: u16,
    pub frames_per_fill: usize,
    pub margin_bytes: usize,
    pub keep_samples: bool,
    pub stats: StreamStats,
    pub buf: BufferStats,
    pub executed: f64,
    pub exec_index: i64,
    pub laser_off_errors: Vec<String>,
    pub on_status: Option<StreamStatusCb>,
    pub on_event: Option<StreamEventCb>,
    prepared: Option<PreparedJob>,
}

impl JobStreamer {
    pub fn new(card: CardHandle, clock: Option<Arc<dyn Clock>>) -> Self {
        Self {
            card,
            clock: clock.unwrap_or_else(|| Arc::new(SystemClock::new())),
            axis_mask: 0x3,
            max_buffer_ms: Some(DEFAULT_MAX_BUFFER_MS),
            prefill_ms: Some(DEFAULT_MAX_BUFFER_MS),
            watchdog_ms: Some(40.0),
            pwm_freq: 5000,
            frames_per_fill: 20,
            margin_bytes: 2000,
            keep_samples: false,
            stats: StreamStats::default(),
            buf: BufferStats::default(),
            executed: 0.0,
            exec_index: -1,
            laser_off_errors: Vec::new(),
            on_status: None,
            on_event: None,
            prepared: None,
        }
    }

    fn safe_laser_off(&mut self) -> bool {
        let mut ok = true;
        let f = self.pwm_freq as u32;
        for r in [
            self.card.fifo_stop(),
            self.card.command(&F::mailbox_sys(
                rslaser_protocol::SysCmd::Pwm as u32,
                &[f, 0, 0],
            )),
            self.card.command(&F::mailbox_sys(
                rslaser_protocol::SysCmd::PwmBus as u32,
                &[f, 0, 0],
            )),
        ] {
            if let Err(e) = r {
                ok = false;
                self.laser_off_errors.push(e.to_string());
            }
        }
        ok
    }

    pub fn prepare(&mut self, job: &WireJob, cancel: Option<&AtomicBool>) {
        use std::sync::atomic::Ordering;
        self.prepared = None;
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return;
        }
        let (cum, ctime) = wire_timing(&job.wire, job.period_ms);
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return;
        }
        let frames = job.frames(0);
        let mut frame_end = Vec::with_capacity(frames.len());
        let mut frame_bytes = Vec::with_capacity(frames.len());
        let mut acc = 0usize;
        let mut k = 0usize;
        for fr in &frames {
            let fb = 4 * fr.len().saturating_sub(1);
            frame_bytes.push(fb);
            acc += fb;
            if !cum.is_empty() {
                while k < cum.len() && cum[k] < acc {
                    k += 1;
                }
                frame_end.push(k.min(cum.len() - 1));
            } else {
                frame_end.push(0);
            }
        }
        if cancel.is_some_and(|c| c.load(Ordering::SeqCst)) {
            return;
        }
        self.prepared = Some(PreparedJob {
            wire_len: job.wire.len(),
            cum,
            ctime,
            frames,
            frame_end,
            frame_bytes,
        });
    }

    /// Consume a verified move-only [`StartGateToken`] and stream `job` to completion.
    #[allow(clippy::too_many_arguments)]
    pub fn start(
        &mut self,
        _token: StartGateToken,
        job: &WireJob,
        progress: Option<&StreamProgressCb>,
        cancel: &AtomicBool,
        hold: &AtomicBool,
        poll_s: f64,
        timeout_s: Option<f64>,
    ) -> Result<StreamStats, StreamFault> {
        self.run_job_unchecked(job, progress, cancel, hold, poll_s, timeout_s)
    }

    /// Internal streaming entry for child worker mode (already gated by parent).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run_job_unchecked(
        &mut self,
        job: &WireJob,
        progress: Option<&StreamProgressCb>,
        cancel: &AtomicBool,
        hold: &AtomicBool,
        poll_s: f64,
        timeout_s: Option<f64>,
    ) -> Result<StreamStats, StreamFault> {
        use std::sync::atomic::Ordering;
        if self.prepared.is_none()
            || self
                .prepared
                .as_ref()
                .is_some_and(|p| p.wire_len != job.wire.len())
        {
            self.prepare(job, None);
        }
        let mut prep = self
            .prepared
            .take()
            .ok_or_else(|| StreamFault::new("refused", "the job was not prepared", -1))?;
        let n_items = prep.cum.len();
        let total_bytes = prep.cum.last().copied().unwrap_or(0);
        let total_ms = prep.ctime.last().copied().unwrap_or(0.0);

        self.card
            .fifo_job_reset()
            .map_err(|e| StreamFault::new("link_lost", e.to_string(), -1))?;
        self.card
            .fifo_clear()
            .map_err(|e| StreamFault::new("link_lost", e.to_string(), -1))?;
        let st0 = self
            .card
            .read_status()
            .map_err(|e| StreamFault::new("link_lost", e.to_string(), -1))?;
        let capacity = st0.fifo_free() as usize;
        let cap_ms = self.max_buffer_ms;
        self.buf = BufferStats {
            capacity,
            max_buffer_ms: cap_ms.unwrap_or(0.0),
            ..BufferStats::default()
        };
        let first = st0.fifo_seq().wrapping_add(1);
        for (j, fr) in prep.frames.iter_mut().enumerate() {
            if let Some(seq) = fr.first_mut() {
                *seq = first.wrapping_add(j as u32);
            }
        }
        self.stats = StreamStats {
            items: job.wire.len() as u64,
            ..StreamStats::default()
        };
        let dur_s = if job.duration_s > 0.0 {
            job.duration_s
        } else {
            total_ms / 1000.0
        };
        let limit = timeout_s.unwrap_or_else(|| (4.0 * dur_s + 30.0).max(60.0));
        let t0 = self.clock.monotonic();
        let mut deadline = t0 + limit;
        let mut last_loop_t = t0;
        let mut prev_hold = false;

        let mut i = 0usize;
        let mut sent_bytes = 0usize;
        let mut started = false;
        let mut held = false;
        let mut grace = 0usize;
        let mut idle_polls = 0usize;

        let executed = |st: &McStatus, sb: usize| -> (usize, i64) {
            let in_fifo = capacity.saturating_sub(st.fifo_free() as usize);
            let done = sb.saturating_sub(in_fifo);
            if n_items == 0 {
                return (done, -1);
            }
            let idx = prep.cum.partition_point(|&c| c < done).min(n_items - 1);
            (done, idx as i64)
        };

        loop {
            let now = self.clock.monotonic();
            let dt = (now - last_loop_t).max(0.0);
            last_loop_t = now;
            if prev_hold {
                deadline += dt;
            }
            if cancel.load(Ordering::SeqCst) {
                break;
            }
            if now > deadline {
                let _ = self.safe_laser_off();
                return Err(StreamFault::new("timeout", "job timeout", self.exec_index));
            }
            let st = self
                .card
                .read_status()
                .map_err(|e| StreamFault::new("link_lost", e.to_string(), self.exec_index))?;
            self.buf.polls += 1;
            if let Some(cb) = &self.on_status {
                cb(&st);
            }
            let (done, idx) = executed(&st, sent_bytes);
            self.exec_index = idx;
            let frac = if total_bytes > 0 {
                (done as f64 / total_bytes as f64).min(1.0)
            } else {
                1.0
            };
            self.executed = frac;
            if let Some(p) = progress {
                p(frac, idx.max(0) as usize);
            }
            if cancel.load(Ordering::SeqCst) {
                break;
            }
            let done_t = if idx >= 0 && n_items > 0 {
                prep.ctime[idx as usize]
            } else {
                0.0
            };
            let sent_ms = if i > 0 {
                prep.ctime[prep.frame_end[i - 1]]
            } else {
                0.0
            };
            let bms = (sent_ms - done_t).max(0.0);
            let h = hold.load(Ordering::SeqCst);
            prev_hold = h;
            if started && i < prep.frames.len() {
                if self.buf.min_buffer_ms.is_none_or(|m| bms < m) {
                    self.buf.min_buffer_ms = Some(bms);
                }
                let ff = st.fifo_free() as usize;
                if self.buf.min_free.is_none_or(|m| ff < m) {
                    self.buf.min_free = Some(ff);
                }
            }
            if self.keep_samples {
                self.buf.samples.push((self.clock.monotonic() - t0, bms));
            }
            if let Some(ev) = &self.on_event {
                ev("buffer", bms, st.fifo_free() as usize);
            }
            if started
                && !h
                && let Some(wd) = self.watchdog_ms
                && i < prep.frames.len()
                && st.running()
                && bms < wd
            {
                let ok = self.safe_laser_off();
                self.buf.watchdog_trips += 1;
                if let Some(ev) = &self.on_event {
                    ev("underrun", bms, idx.max(0) as usize);
                }
                let suffix = if ok {
                    String::new()
                } else {
                    format!(
                        "; laser off failed: {}",
                        self.laser_off_errors
                            .last()
                            .map(String::as_str)
                            .unwrap_or("")
                    )
                };
                return Err(StreamFault::new(
                    "underrun",
                    format!("only {bms:.0} ms of motion buffered at wire {idx}{suffix}"),
                    idx,
                ));
            }

            let mut free = st.fifo_free() as usize;
            let mut sent = 0usize;
            while i < prep.frames.len()
                && sent < self.frames_per_fill
                && !h
                && !hold.load(Ordering::SeqCst)
                && !cancel.load(Ordering::SeqCst)
            {
                let fr = &prep.frames[i];
                if free < 4 * (fr.len() + 3) + self.margin_bytes {
                    break;
                }
                if let Some(cm) = cap_ms
                    && i > 0
                    && prep.ctime[prep.frame_end[i]] - done_t > cm
                {
                    break;
                }
                self.card
                    .fifo_write_frame(fr)
                    .map_err(|e| StreamFault::new("link_lost", e.to_string(), idx))?;
                free = free.saturating_sub(4 * fr.len());
                sent_bytes += prep.frame_bytes[i];
                self.stats.frames += 1;
                self.stats.words += fr.len() as u64;
                i += 1;
                sent += 1;
            }
            let sent_ms_after = if i > 0 {
                prep.ctime[prep.frame_end[i - 1]]
            } else {
                0.0
            };
            let bms_after = (sent_ms_after - done_t).max(0.0);
            if bms_after > self.buf.peak_buffer_ms {
                self.buf.peak_buffer_ms = bms_after;
            }
            if !started && !h && !cancel.load(Ordering::SeqCst) {
                let target = self.prefill_ms.or(cap_ms);
                let full = sent == 0 || i >= prep.frames.len();
                if full || target.is_some_and(|tgt| bms_after >= tgt) {
                    self.buf.prefill_ms = bms_after;
                    self.card
                        .fifo_step_format(self.axis_mask)
                        .map_err(|e| StreamFault::new("link_lost", e.to_string(), idx))?;
                    self.card
                        .fifo_start()
                        .map_err(|e| StreamFault::new("link_lost", e.to_string(), idx))?;
                    started = true;
                    grace = 2;
                    continue;
                }
            }
            if started && held && !h && !cancel.load(Ordering::SeqCst) {
                self.card
                    .fifo_start()
                    .map_err(|e| StreamFault::new("link_lost", e.to_string(), idx))?;
                grace = 2;
            }
            held = h;
            if grace > 0 {
                grace -= 1;
            } else if started && !st.running() && !h {
                if i >= prep.frames.len() && (st.fifo_free() as usize) >= capacity {
                    idle_polls += 1;
                    if idle_polls >= 2 {
                        if !self.safe_laser_off() {
                            return Err(StreamFault::new(
                                "laser_off_failed",
                                format!(
                                    "end of job: FIFO stop / PWM off failed: {}",
                                    self.laser_off_errors.join("; ")
                                ),
                                idx,
                            ));
                        }
                        break;
                    }
                } else {
                    return Err(StreamFault::new(
                        "unexpected_idle",
                        format!(
                            "the card stopped with {} frames left and {} bytes in the FIFO (external stop, alarm or FIFO underrun); not restarted",
                            prep.frames.len() - i,
                            capacity.saturating_sub(st.fifo_free() as usize)
                        ),
                        idx,
                    ));
                }
            } else {
                idle_polls = 0;
            }
            if sent == 0 {
                self.clock.sleep(poll_s);
            }
        }
        if cancel.load(Ordering::SeqCst) {
            let _ = self.safe_laser_off();
        } else {
            self.executed = 1.0;
            self.exec_index = (job.wire.len() as i64) - 1;
            if let Some(p) = progress {
                p(1.0, job.wire.len().saturating_sub(1));
            }
        }
        Ok(self.stats.clone())
    }
}

mod transport_cfg_serde {
    use rslaser_supervisor::{TransportConfig, TransportKind};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    struct Proxy {
        host: String,
        port: u16,
        transport: String,
        timeout_ms: u32,
        fifo_time_ms: u32,
        max_recv: u32,
        send_interval_ms: u32,
        fifo_timeout_ms: u32,
        connect_wait_ms: u32,
    }

    pub fn serialize<S: Serializer>(v: &TransportConfig, s: S) -> Result<S::Ok, S::Error> {
        let transport = match v.transport {
            TransportKind::Udp => "udp",
            TransportKind::Tcp => "tcp",
            TransportKind::Memory => "memory",
        }
        .to_string();
        Proxy {
            host: v.host.clone(),
            port: v.port,
            transport,
            timeout_ms: v.timeout_ms,
            fifo_time_ms: v.fifo_time_ms,
            max_recv: v.max_recv,
            send_interval_ms: v.send_interval_ms,
            fifo_timeout_ms: v.fifo_timeout_ms,
            connect_wait_ms: v.connect_wait_ms,
        }
        .serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<TransportConfig, D::Error> {
        let p = Proxy::deserialize(d)?;
        let transport = match p.transport.as_str() {
            "tcp" => TransportKind::Tcp,
            "memory" => TransportKind::Memory,
            _ => TransportKind::Udp,
        };
        Ok(TransportConfig {
            host: p.host,
            port: p.port,
            transport,
            timeout_ms: p.timeout_ms,
            fifo_time_ms: p.fifo_time_ms,
            max_recv: p.max_recv,
            send_interval_ms: p.send_interval_ms,
            fifo_timeout_ms: p.fifo_timeout_ms,
            connect_wait_ms: p.connect_wait_ms,
        })
    }
}

mod halt_params_serde {
    use rslaser_supervisor::HaltParams;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    struct Proxy {
        decel: i32,
        pwm_freq: u16,
        outputs_mask: u32,
        follower: bool,
    }

    pub fn serialize<S: Serializer>(v: &HaltParams, s: S) -> Result<S::Ok, S::Error> {
        Proxy {
            decel: v.decel,
            pwm_freq: v.pwm_freq,
            outputs_mask: v.outputs_mask,
            follower: v.follower,
        }
        .serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<HaltParams, D::Error> {
        let p = Proxy::deserialize(d)?;
        Ok(HaltParams {
            decel: p.decel,
            pwm_freq: p.pwm_freq,
            outputs_mask: p.outputs_mask,
            follower: p.follower,
        })
    }
}

/// Configuration sent to a `--stream-worker` child process over stdin pipe.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamChildPolicy {
    pub proto: u32,
    #[serde(with = "transport_cfg_serde")]
    pub cfg: TransportConfig,
    pub position_ppm: f64,
    pub armed: bool,
    pub guarded: u32,
    #[serde(with = "halt_params_serde")]
    pub halt: HaltParams,
    pub halt_timeout_ms: u32,
    pub link_deadline_ms: f64,
    pub child_deadline_ms: f64,
    pub read_retry_ms: f64,
    pub max_buffer_ms: Option<f64>,
    pub prefill_ms: Option<f64>,
    pub watchdog_ms: Option<f64>,
    pub orphan_halt_s: f64,
    pub status_every_s: f64,
    pub job: WireJob,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ParentCommand {
    Heartbeat { seq: u64, hold: bool, cancel: bool },
    Hold { on: bool },
    Cancel,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ChildEvent {
    Hello {
        proto: u32,
        pid: u32,
        ok: bool,
        error: String,
    },
    Progress {
        frac: f64,
        idx: i64,
    },
    Status {
        ro: Vec<u32>,
        axes: Vec<Vec<u32>>,
    },
    Fault {
        kind: String,
        why: String,
    },
    Halted {
        kind: String,
        ok: bool,
        steps: Vec<(String, bool)>,
    },
    Done {
        stats: StreamStats,
        buf: BufferStats,
        exec_index: i64,
        cancelled: bool,
    },
    Error {
        kind: String,
        message: String,
        code: i32,
        exec_index: i64,
    },
}

/// Entry point for `--stream-worker` child mode (stdin/stdout JSONL).
/// Reads `StreamChildPolicy`, starts a dedicated stdin reader thread watching for **pipe EOF**
/// (immediate self-halt on parent crash/SIGKILL!), and streams via a sealed `SafetySupervisor`.
pub fn run_stream_worker_stdio() -> i32 {
    use std::io::{BufRead, Write};
    use std::sync::atomic::Ordering;

    let emit = |ev: &ChildEvent| {
        if let Ok(line) = serde_json::to_string(ev) {
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "{line}");
            let _ = out.flush();
        }
    };

    let mut first_line = String::new();
    {
        let mut stdin = std::io::stdin().lock();
        if stdin.read_line(&mut first_line).is_err() || first_line.trim().is_empty() {
            emit(&ChildEvent::Hello {
                proto: STREAM_PROTO,
                pid: std::process::id(),
                ok: false,
                error: "empty policy line".into(),
            });
            return 2;
        }
    }
    let policy: StreamChildPolicy = match serde_json::from_str(&first_line) {
        Ok(p) => p,
        Err(e) => {
            emit(&ChildEvent::Hello {
                proto: STREAM_PROTO,
                pid: std::process::id(),
                ok: false,
                error: e.to_string(),
            });
            return 2;
        }
    };
    if policy.proto != STREAM_PROTO {
        emit(&ChildEvent::Hello {
            proto: STREAM_PROTO,
            pid: std::process::id(),
            ok: false,
            error: format!("protocol {} != {STREAM_PROTO}", policy.proto),
        });
        return 3;
    }

    let cancel = Arc::new(AtomicBool::new(false));
    let hold = Arc::new(AtomicBool::new(false));
    let parent_lost = Arc::new(AtomicBool::new(false));
    let halted_once = Arc::new(AtomicBool::new(false));

    let cp = ChildPolicy {
        armed: policy.armed,
        guarded: policy.guarded,
        halt: policy.halt.clone(),
        halt_timeout_ms: policy.halt_timeout_ms,
        link_deadline_ms: policy.link_deadline_ms,
        child_deadline_ms: policy.child_deadline_ms,
        read_retry_ms: policy.read_retry_ms,
        cancel_flag: None,
    };
    let (sup, card) = SafetySupervisor::open_child(
        policy.cfg.clone(),
        policy.position_ppm,
        cp,
        Arc::clone(&cancel),
        Arc::clone(&halted_once),
    );
    let sup = Arc::new(sup);
    emit(&ChildEvent::Hello {
        proto: STREAM_PROTO,
        pid: std::process::id(),
        ok: true,
        error: String::new(),
    });

    // Dedicated stdin reader thread: ANY pipe EOF triggers immediate self-halt!
    let cancel_io = Arc::clone(&cancel);
    let hold_io = Arc::clone(&hold);
    let lost_io = Arc::clone(&parent_lost);
    let halted_io = Arc::clone(&halted_once);
    let sup_io = Arc::clone(&sup);
    let stdin_thread = std::thread::Builder::new()
        .name("stream-worker-stdin".into())
        .spawn(move || {
            let stdin = std::io::stdin();
            let mut reader = std::io::BufReader::new(stdin.lock());
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) | Err(_) => {
                        lost_io.store(true, Ordering::SeqCst);
                        cancel_io.store(true, Ordering::SeqCst);
                        if !halted_io.swap(true, Ordering::SeqCst) {
                            let res = sup_io.safe_halt("parent_lost", false, true);
                            let steps = res.steps.iter().map(|s| (s.name.clone(), s.ok)).collect();
                            let _ = serde_json::to_string(&ChildEvent::Halted {
                                kind: "parent_lost".into(),
                                ok: res.ok(),
                                steps,
                            })
                            .map(|s| {
                                let mut out = std::io::stdout().lock();
                                let _ = writeln!(out, "{s}");
                                let _ = out.flush();
                            });
                        }
                        break;
                    }
                    Ok(_) => {
                        let Ok(cmd) = serde_json::from_str::<ParentCommand>(&line) else {
                            continue;
                        };
                        match cmd {
                            ParentCommand::Heartbeat {
                                hold: h, cancel: c, ..
                            } => {
                                hold_io.store(h, Ordering::SeqCst);
                                if c {
                                    cancel_io.store(true, Ordering::SeqCst);
                                }
                            }
                            ParentCommand::Hold { on } => hold_io.store(on, Ordering::SeqCst),
                            ParentCommand::Cancel => cancel_io.store(true, Ordering::SeqCst),
                        }
                    }
                }
            }
        })
        .ok();

    let mut streamer = JobStreamer::new(card, None);
    streamer.max_buffer_ms = policy.max_buffer_ms;
    streamer.prefill_ms = policy.prefill_ms;
    streamer.watchdog_ms = policy.watchdog_ms;
    streamer.pwm_freq = policy.halt.pwm_freq;
    let res = streamer.run_job_unchecked(&policy.job, None, &cancel, &hold, 0.01, None);
    if parent_lost.load(Ordering::SeqCst) {
        if !halted_once.swap(true, Ordering::SeqCst) {
            let _ = sup.safe_halt("parent_lost", false, true);
        }
        if let Some(h) = stdin_thread {
            let _ = h.join();
        }
        return 4;
    }
    match res {
        Ok(stats) => {
            if cancel.load(Ordering::SeqCst) && !halted_once.swap(true, Ordering::SeqCst) {
                let _ = sup.safe_halt("cancelled", false, true);
            }
            emit(&ChildEvent::Done {
                stats,
                buf: streamer.buf.clone(),
                exec_index: streamer.exec_index,
                cancelled: cancel.load(Ordering::SeqCst),
            });
            0
        }
        Err(e) => {
            if !halted_once.swap(true, Ordering::SeqCst) {
                let _ = sup.safe_halt(&e.kind, false, true);
            }
            emit(&ChildEvent::Error {
                kind: e.kind,
                message: e.detail,
                code: e.code,
                exec_index: e.exec_index,
            });
            1
        }
    }
}

/// Parent-side handle spawning `--stream-worker` child process over OS pipes.
pub struct ProcessStreamer {
    pub worker_exe: Option<std::path::PathBuf>,
    pub worker_args: Vec<String>,
    pub cfg: TransportConfig,
    pub position_ppm: f64,
    pub policy: StreamChildPolicy,
    pub stall_s: f64,
    pub startup_s: f64,
    pub executed: f64,
    pub exec_index: i64,
    pub buf: BufferStats,
    pub stats: StreamStats,
    pub child_pid: Option<u32>,
    pub on_status: Option<StreamStatusCb>,
    pub on_alive: Option<Arc<dyn Fn() + Send + Sync>>,
    pub on_fault: Option<Arc<dyn Fn(&str, &str) + Send + Sync>>,
}

impl ProcessStreamer {
    pub fn new(cfg: TransportConfig, position_ppm: f64, policy: StreamChildPolicy) -> Self {
        Self {
            worker_exe: None,
            worker_args: vec!["--stream-worker".to_string()],
            cfg,
            position_ppm,
            policy,
            stall_s: 0.5,
            startup_s: 20.0,
            executed: 0.0,
            exec_index: -1,
            buf: BufferStats::default(),
            stats: StreamStats::default(),
            child_pid: None,
            on_status: None,
            on_alive: None,
            on_fault: None,
        }
    }

    pub fn run_job(
        &mut self,
        _token: StartGateToken,
        job: &WireJob,
        progress: Option<&StreamProgressCb>,
        cancel: &AtomicBool,
        hold: &AtomicBool,
    ) -> Result<StreamStats, StreamFault> {
        use std::io::{BufRead, BufReader, Write};
        use std::process::{Command, Stdio};
        use std::sync::atomic::Ordering;

        let exe = match &self.worker_exe {
            Some(p) => p.clone(),
            None => std::env::current_exe()
                .map_err(|e| StreamFault::new("child_died", e.to_string(), -1))?,
        };
        let mut policy = self.policy.clone();
        policy.proto = STREAM_PROTO;
        policy.cfg = self.cfg.clone();
        policy.position_ppm = self.position_ppm;
        policy.job = job.clone();

        let mut child = Command::new(exe)
            .args(&self.worker_args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| StreamFault::new("child_died", e.to_string(), -1))?;
        self.child_pid = Some(child.id());
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| StreamFault::new("child_died", "missing child stdin", -1))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| StreamFault::new("child_died", "missing child stdout", -1))?;
        let line = serde_json::to_string(&policy)
            .map_err(|e| StreamFault::new("protocol", e.to_string(), -1))?;
        writeln!(stdin, "{line}")
            .and_then(|()| stdin.flush())
            .map_err(|e| StreamFault::new("child_died", e.to_string(), -1))?;

        let hb_stop = AtomicBool::new(false);
        let result = std::thread::scope(|scope| {
            let hb_stop_ref = &hb_stop;
            let hb_thread = {
                let mut seq = 0u64;
                std::thread::Builder::new()
                    .name("stream-parent-hb".into())
                    .spawn_scoped(scope, move || {
                        while !hb_stop_ref.load(Ordering::SeqCst) {
                            seq += 1;
                            let cmd = ParentCommand::Heartbeat {
                                seq,
                                hold: hold.load(Ordering::SeqCst),
                                cancel: cancel.load(Ordering::SeqCst),
                            };
                            if let Ok(s) = serde_json::to_string(&cmd)
                                && (writeln!(stdin, "{s}").is_err() || stdin.flush().is_err())
                            {
                                break;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(50));
                        }
                    })
                    .ok()
            };

            let mut reader = BufReader::new(stdout);
            let mut buf_line = String::new();
            let res = loop {
                buf_line.clear();
                match reader.read_line(&mut buf_line) {
                    Ok(0) | Err(_) => {
                        break Err(StreamFault::new(
                            "child_died",
                            "streaming child exited unexpectedly",
                            self.exec_index,
                        ));
                    }
                    Ok(_) => {
                        let Ok(ev) = serde_json::from_str::<ChildEvent>(&buf_line) else {
                            continue;
                        };
                        if let Some(cb) = &self.on_alive {
                            cb();
                        }
                        match ev {
                            ChildEvent::Hello { ok, error, .. } => {
                                if !ok {
                                    break Err(StreamFault::new("protocol", error, -1));
                                }
                            }
                            ChildEvent::Progress { frac, idx } => {
                                self.executed = frac;
                                self.exec_index = idx;
                                if let Some(p) = progress {
                                    p(frac, idx.max(0) as usize);
                                }
                            }
                            ChildEvent::Fault { kind, why } => {
                                if let Some(cb) = &self.on_fault {
                                    cb(&kind, &why);
                                }
                            }
                            ChildEvent::Done {
                                stats,
                                buf,
                                exec_index,
                                cancelled,
                            } => {
                                self.stats = stats.clone();
                                self.buf = buf;
                                self.exec_index = exec_index;
                                if !cancelled {
                                    self.executed = 1.0;
                                }
                                break Ok(stats);
                            }
                            ChildEvent::Error {
                                kind,
                                message,
                                exec_index,
                                ..
                            } => {
                                break Err(StreamFault::new(kind, message, exec_index));
                            }
                            ChildEvent::Status { ro, axes } => {
                                if let Some(cb) = &self.on_status {
                                    let axes_st = axes
                                        .into_iter()
                                        .map(|raw| rslaser_supervisor::AxisStatus { raw })
                                        .collect();
                                    cb(&McStatus {
                                        ro,
                                        axes: axes_st,
                                        pulses_per_mm: self.position_ppm,
                                    });
                                }
                            }
                            ChildEvent::Halted { .. } => {}
                        }
                    }
                }
            };
            hb_stop.store(true, Ordering::SeqCst);
            if let Some(h) = hb_thread {
                let _ = h.join();
            }
            res
        });
        let _ = child.wait();
        result
    }
}
