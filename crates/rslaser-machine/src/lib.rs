//! Core machine-control traits, safety state machine, pre-flight validator,
//! job lifecycle, event bus, non-blocking JSONL audit logger, exit-hook lifecycle
//! registry, cross-platform OS file lock, and sleep inhibitor.

pub mod api;
pub mod audit;
pub mod demo;
pub mod events;
pub mod fault_text;
pub mod jobphase;
pub mod lifecycle;
pub mod oslock;
pub mod preflight;
pub mod safety;
pub mod sleep_inhibit;

pub use api::{
    AlarmEntry, ControllerShared, EndpointUri, JobSpec, MachineApi, MachineCapabilities,
    MachineProfile, MachineState, OUTPUTS, PLUGIN_PRIVILEGED, PluginPolicy, START_POSITION_TOL_MM,
};
pub use audit::{AuditLevel, AuditLogger, AuditRecord, WriteHook, audit_global, set_audit_global};
pub use demo::DemoController;
pub use events::{EventBus, EventEnvelope, MachineEvent, SubscriptionId};
pub use fault_text::{
    DEFAULT_ID as DEFAULT_FAULT_HEADLINE_ID, HEADLINE_IDS, headline, headline_id,
};
pub use jobphase::{JobLifecycle, JobPhase, PhaseState, allowed_transition, derive_mode};
pub use lifecycle::{HaltTarget, LifecycleCall, LifecycleRegistry};
pub use oslock::{LockError, OsFileLock, OwnerInfo, read_owner, runtime_dir};
pub use preflight::{
    Action as PreflightAction, Issue, IssueCode, MAX_CUT_ISSUES, PreflightError, PreflightInput,
    PreflightReport, Severity, TravelLimits, check as preflight_check, check_geometry,
    cutting_issues, demote_cutting_only, job_extent_mm, layer_is_defined,
    merge as merge_preflights, used_layers,
};
pub use rslaser_model::Document;
pub use safety::{
    CMD_FOLLOWER_CANCEL, Cmd, FOLLOW_STOP, FaultRecord, OP_HOME, SYS_RESET, SafetyFsm,
    SafetyRefused, SafetyState, SafetyStatus, TransitionRecord, classify_fifo_items,
    classify_mailbox, classify_request, classify_sys, guarded_mask_fail_closed, verdict,
    wire_emits,
};
pub use sleep_inhibit::SleepInhibitor;
