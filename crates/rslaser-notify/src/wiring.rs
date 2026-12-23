//! Machine, queue, and maintenance event wiring into [`Notifier`].
//!
//! Mirrors `rebuild/rslaser/notify/wiring.py`.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

use serde_json::json;

use crate::core::{Notifier, make_notification};

#[derive(Debug, Clone)]
pub struct AlarmInfo {
    pub code: String,
    pub text_en: String,
}

#[derive(Debug, Clone)]
pub enum MachineEvent {
    JobStarted {
        mode: String,
        info: String,
        tracked: bool,
        resume: bool,
    },
    JobFinished {
        mode: String,
        ok: bool,
        reason: String,
        duration_s: f64,
        tracked: bool,
        t: f64,
    },
    AlarmRaised {
        alarms: Vec<AlarmInfo>,
        active: Vec<AlarmInfo>,
    },
    AlarmCleared {
        active: Vec<AlarmInfo>,
    },
    StateChanged {
        new_state: String,
        fault: String,
        reason: String,
    },
}

#[derive(Debug, Clone)]
pub struct QueueEntryInfo {
    pub id: String,
    pub name: String,
    pub done: u32,
    pub quantity: u32,
    pub material: String,
    pub thickness_mm: f64,
    pub sheet: String,
    pub remnant_id: String,
}

/// Translates controller events, queue runner transitions, and maintenance checks
/// into non-blocking [`Notifier::emit`] calls.
pub struct EventWiring {
    notifier: Arc<Notifier>,
    source_fn: Box<dyn Fn(&str) -> String + Send>,
    include_sim_fn: Box<dyn Fn() -> bool + Send>,
    machine_fn: Box<dyn Fn() -> String + Send>,
    job: Option<(String, String)>, // (info, source)
    alarms: BTreeSet<String>,
    fault_latched: bool,
    runner_state: String,
    after_sheet: bool,
}

impl EventWiring {
    pub fn new(
        notifier: Arc<Notifier>,
        source_fn: Box<dyn Fn(&str) -> String + Send>,
        include_sim_fn: Box<dyn Fn() -> bool + Send>,
        machine_fn: Box<dyn Fn() -> String + Send>,
    ) -> Self {
        Self {
            notifier,
            source_fn,
            include_sim_fn,
            machine_fn,
            job: None,
            alarms: BTreeSet::new(),
            fault_latched: false,
            runner_state: String::new(),
            after_sheet: false,
        }
    }

    fn counts(&self, source: &str) -> bool {
        source.is_empty() || source == "real" || (self.include_sim_fn)()
    }

    fn current_source(&self, mode: &str) -> String {
        let s = (self.source_fn)(mode);
        if s.is_empty() { "real".to_string() } else { s }
    }

    fn alarm_counts(&self) -> bool {
        let src = self
            .job
            .as_ref()
            .map(|(_, s)| s.clone())
            .unwrap_or_else(|| self.current_source("process"));
        self.counts(&src)
    }

    fn titled(&self, base: &str) -> String {
        let m = (self.machine_fn)();
        let m = m.trim();
        if m.is_empty() {
            base.to_string()
        } else {
            format!("{m}: {base}")
        }
    }

    pub fn on_machine_event(&mut self, ev: &MachineEvent) {
        match ev {
            MachineEvent::JobStarted {
                mode,
                info,
                tracked,
                resume,
            } => {
                if !tracked || mode != "process" {
                    return;
                }
                if *resume && self.job.is_some() {
                    return;
                }
                self.job = Some((info.clone(), self.current_source(mode)));
            }
            MachineEvent::JobFinished {
                mode,
                ok,
                reason,
                duration_s,
                tracked,
                t,
            } => {
                if !tracked || mode != "process" {
                    return;
                }
                if reason == "paused" || reason.starts_with("fault") {
                    return;
                }
                let Some((info, source)) = self.job.take() else {
                    return;
                };
                if !self.counts(&source) {
                    return;
                }
                let name = Path::new(&info)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("-");
                let (title, msg) = if *ok {
                    (
                        self.titled("Job finished"),
                        format!("{name} finished ({:.1} min).", duration_s / 60.0),
                    )
                } else {
                    let r = if reason.is_empty() {
                        "stopped"
                    } else {
                        reason.as_str()
                    };
                    (self.titled("Job stopped"), format!("{name} stopped: {r}."))
                };
                let key = format!("job:{t}");
                let _ = self.notifier.emit(
                    make_notification(
                        "job_finished",
                        &title,
                        &msg,
                        &key,
                        json!({
                            "ok": ok,
                            "reason": reason,
                            "duration_s": duration_s,
                            "source": source,
                        }),
                    ),
                    false,
                );
            }
            MachineEvent::AlarmRaised { alarms, active } => {
                let new_alarms: Vec<&AlarmInfo> = alarms
                    .iter()
                    .filter(|a| !self.alarms.contains(&a.code))
                    .collect();
                for a in active {
                    self.alarms.insert(a.code.clone());
                }
                for a in alarms {
                    self.alarms.insert(a.code.clone());
                }
                if new_alarms.is_empty() || !self.alarm_counts() {
                    return;
                }
                for a in new_alarms {
                    let title = self.titled(&format!("Alarm {}", a.code));
                    let msg = format!(
                        "Alarm {}: {}. Check the machine; reset it at the machine.",
                        a.code, a.text_en
                    );
                    let key = format!("alarm:{}", a.code);
                    let _ = self.notifier.emit(
                        make_notification(
                            "alarm",
                            &title,
                            &msg,
                            &key,
                            json!({ "code": a.code, "text": a.text_en }),
                        ),
                        false,
                    );
                }
            }
            MachineEvent::AlarmCleared { active } => {
                self.alarms = active.iter().map(|a| a.code.clone()).collect();
            }
            MachineEvent::StateChanged {
                new_state,
                fault,
                reason,
            } => {
                if new_state == "fault" && !self.fault_latched {
                    self.fault_latched = true;
                    if !self.alarm_counts() {
                        return;
                    }
                    let f = if !fault.is_empty() {
                        fault.as_str()
                    } else if !reason.is_empty() {
                        reason.as_str()
                    } else {
                        "fault"
                    };
                    let title = self.titled("FAULT latched");
                    let msg = format!("Fault: {f}. The machine stopped; reset it at the machine.");
                    let key = format!("fault:{f}");
                    let _ = self.notifier.emit(
                        make_notification("alarm", &title, &msg, &key, json!({ "fault": f })),
                        false,
                    );
                } else if new_state != "fault" {
                    self.fault_latched = false;
                }
            }
        }
    }

    pub fn on_link_lost(&mut self, reason: &str) {
        let f = if reason.is_empty() {
            "link lost"
        } else {
            reason
        };
        self.on_machine_event(&MachineEvent::StateChanged {
            new_state: "fault".to_string(),
            fault: f.to_string(),
            reason: f.to_string(),
        });
    }

    pub fn on_sheet_done(&mut self, entry: &QueueEntryInfo, ok: bool) {
        if !ok || !self.alarm_counts() {
            return;
        }
        self.after_sheet = true;
        let title = self.titled("Sheet done");
        let msg = format!(
            "{}: sheet {}/{} cut.",
            entry.name, entry.done, entry.quantity
        );
        let key = format!("sheet:{}:{}", entry.id, entry.done);
        let _ = self.notifier.emit(
            make_notification(
                "sheet_done",
                &title,
                &msg,
                &key,
                json!({
                    "entry": entry.id,
                    "done": entry.done,
                    "quantity": entry.quantity,
                }),
            ),
            false,
        );
    }

    pub fn on_runner_state_changed(&mut self, state: &str, current: Option<&QueueEntryInfo>) {
        let prev = std::mem::replace(&mut self.runner_state, state.to_string());
        if state == "confirm" && prev == "running" && self.after_sheet {
            self.after_sheet = false;
            let Some(e) = current else {
                return;
            };
            let sheet = if !e.remnant_id.is_empty() {
                e.remnant_id.as_str()
            } else {
                e.sheet.as_str()
            };
            let mut mat_parts = Vec::new();
            if !e.material.is_empty() {
                mat_parts.push(e.material.clone());
            }
            if e.thickness_mm != 0.0 {
                mat_parts.push(format!("{} mm", e.thickness_mm));
            }
            let mat = mat_parts.join(" ");
            let mut detail_parts = Vec::new();
            if !mat.is_empty() {
                detail_parts.push(mat);
            }
            if !sheet.is_empty() {
                detail_parts.push(sheet.to_string());
            }
            let details = detail_parts.join(", ");
            let n = (e.done + 1).min(e.quantity);
            let title = self.titled("Load the next sheet");
            let msg = format!(
                "The queue waits for the next sheet: {} (sheet {}/{}) {}. Load it and confirm at the machine.",
                e.name, n, e.quantity, details
            );
            let key = format!("wait:{}:{}", e.id, e.done);
            let _ = self.notifier.emit(
                make_notification(
                    "queue_waiting",
                    &title,
                    &msg,
                    &key,
                    json!({ "entry": e.id }),
                ),
                false,
            );
        } else if state != "confirm" && state != "running" {
            self.after_sheet = false;
        }
    }

    pub fn maintenance(&self, key: &str, status: &str, message: &str) {
        let title = self.titled("Maintenance due");
        let msg = if message.is_empty() {
            format!("Maintenance due: {key} ({status}).")
        } else {
            message.to_string()
        };
        let dedupe = format!("maint:{key}:{status}");
        let _ = self.notifier.emit(
            make_notification(
                "maintenance_due",
                &title,
                &msg,
                &dedupe,
                json!({ "item": key, "status": status }),
            ),
            false,
        );
    }

    pub fn test(&self) -> bool {
        let title = self.titled("rslaser test notification");
        let msg = "Notifications work. This message was sent from the machine PC; nothing can be controlled by replying.";
        self.notifier.emit(
            make_notification("test", &title, msg, "test", json!({})),
            true,
        )
    }
}
