//! NC compiler subsystem (`machine`, `process`, `packed`, `compiler`, `offline`, `resume`).

pub mod compiler;
pub mod machine;
pub mod offline;
pub mod packed;
pub mod process;
pub mod resume;

pub use compiler::{CompileError, CompiledJob, compile_job, compile_job_parallel};
pub use machine::Machine;
pub use packed::PackedWire;
pub use process::{
    GasConfig, LayerSpeedCurve, PierceStageParams, ProcessConfig, ProcessSequencer, SeqState,
    SlowSegment, layer_curves, parse_curve_nodes, parse_curve_nodes_str, pierce_stage_count,
    slow_start_end,
};
pub use resume::{ResumePoint, compile_from_resume};
