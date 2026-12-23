//! Guided hardware procedure step-machine engine (`Commissioning`, `EdgeSeek`,
//! `FollowerCal`, `FocusHome`, `LaserTest`, simulator dry-run rig) enforcing
//! `abort -> safe_halt()`.

use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ProcedureError {
    #[error("procedure step failed: {0}")]
    StepFailed(String),
    #[error("procedure already finalized in state {0:?}")]
    AlreadyFinished(ProcedureState),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcedureState {
    Idle,
    Running,
    Done,
    Aborted,
    Failed,
}

impl ProcedureState {
    pub const fn is_final(self) -> bool {
        matches!(self, Self::Done | Self::Aborted | Self::Failed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    Info,
    Confirm,
    Action,
    Measure,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcedureStep {
    pub id: String,
    pub title: String,
    pub text: String,
    pub kind: StepKind,
    pub auto_advance: bool,
    pub requires_armed: bool,
}

/// Callback invoked on `Procedure::abort` to guarantee hardware `safe_halt()`.
pub trait HaltCallback: Send {
    fn safe_halt(&mut self, reason: &str);
}

/// Deterministic simulator dry-run rig recording commands and `safe_halt()` invocations.
#[derive(Debug, Clone, Default)]
pub struct SimDryRunRig {
    pub executed_steps: Vec<String>,
    pub safe_halt_calls: Vec<String>,
    pub estop_active: bool,
}

impl HaltCallback for SimDryRunRig {
    fn safe_halt(&mut self, reason: &str) {
        self.safe_halt_calls.push(reason.to_string());
    }
}

/// Generic guided procedure step-machine enforcing `abort -> safe_halt()`.
#[derive(Debug, Clone)]
pub struct Procedure {
    pub id: String,
    pub title: String,
    pub steps: Vec<ProcedureStep>,
    pub current_index: usize,
    pub state: ProcedureState,
    pub error: Option<String>,
}

impl Procedure {
    pub fn new(id: impl Into<String>, title: impl Into<String>, steps: Vec<ProcedureStep>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            steps,
            current_index: 0,
            state: ProcedureState::Idle,
            error: None,
        }
    }

    pub fn current_step(&self) -> Option<&ProcedureStep> {
        self.steps.get(self.current_index)
    }

    pub fn is_finished(&self) -> bool {
        self.state.is_final()
    }

    pub fn progress_fraction(&self) -> f64 {
        if self.steps.is_empty() || self.state == ProcedureState::Done {
            return 1.0;
        }
        if self.state == ProcedureState::Idle {
            return 0.0;
        }
        (self.current_index as f64 / self.steps.len() as f64).clamp(0.0, 1.0)
    }

    pub fn reset(&mut self) {
        self.current_index = 0;
        self.state = ProcedureState::Idle;
        self.error = None;
    }

    pub fn back(&mut self) -> bool {
        if self.state == ProcedureState::Running && self.current_index > 0 {
            self.current_index -= 1;
            true
        } else {
            false
        }
    }

    pub fn execute_current_step(
        &mut self,
        rig: &mut SimDryRunRig,
    ) -> Result<ProcedureState, ProcedureError> {
        if self.state.is_final() {
            return Err(ProcedureError::AlreadyFinished(self.state));
        }
        if rig.estop_active {
            let reason = "emergency stop active during procedure step";
            self.fail(reason, rig);
            return Err(ProcedureError::StepFailed(reason.to_string()));
        }
        if self.state == ProcedureState::Idle {
            self.start()?;
        }
        if let Some(step) = self.current_step() {
            rig.executed_steps.push(format!("{}:{}", self.id, step.id));
        }
        self.advance()
    }

    pub fn start(&mut self) -> Result<(), ProcedureError> {
        if self.state.is_final() {
            return Err(ProcedureError::AlreadyFinished(self.state));
        }
        self.current_index = 0;
        self.error = None;
        self.state = if self.steps.is_empty() {
            ProcedureState::Done
        } else {
            ProcedureState::Running
        };
        Ok(())
    }

    pub fn advance(&mut self) -> Result<ProcedureState, ProcedureError> {
        if self.state.is_final() {
            return Err(ProcedureError::AlreadyFinished(self.state));
        }
        if self.state == ProcedureState::Idle {
            self.start()?;
            return Ok(self.state);
        }
        self.current_index += 1;
        if self.current_index >= self.steps.len() {
            self.state = ProcedureState::Done;
        }
        Ok(self.state)
    }

    pub fn fail(&mut self, reason: impl Into<String>, halter: &mut dyn HaltCallback) {
        let msg = reason.into();
        self.state = ProcedureState::Failed;
        self.error = Some(msg.clone());
        halter.safe_halt(&msg);
    }

    /// Abort the procedure immediately and invoke `halter.safe_halt(...)`.
    pub fn abort(&mut self, reason: impl Into<String>, halter: &mut dyn HaltCallback) {
        let msg = reason.into();
        self.state = ProcedureState::Aborted;
        self.error = Some(msg.clone());
        halter.safe_halt(&msg);
    }
}

fn step(
    id: &str,
    title: &str,
    text: &str,
    kind: StepKind,
    auto_advance: bool,
    requires_armed: bool,
) -> ProcedureStep {
    ProcedureStep {
        id: id.to_string(),
        title: title.to_string(),
        text: text.to_string(),
        kind,
        auto_advance,
        requires_armed,
    }
}

pub fn commissioning_procedure() -> Procedure {
    Procedure::new(
        "commissioning",
        "Machine Commissioning",
        vec![
            step(
                "safety_check",
                "Safety Interlocks",
                "Verify E-stop, chiller, and enclosure interlocks.",
                StepKind::Confirm,
                false,
                false,
            ),
            step(
                "home_axes",
                "Home All Axes",
                "Home Zf, X, and Y axes to establish machine coordinates.",
                StepKind::Action,
                false,
                true,
            ),
            step(
                "limits_check",
                "Soft Limits Check",
                "Confirm travel envelope matches configured table size.",
                StepKind::Measure,
                false,
                false,
            ),
            step(
                "gas_check",
                "Assist Gas Check",
                "Verify assist gas pressure and valve response.",
                StepKind::Confirm,
                false,
                false,
            ),
            step(
                "done",
                "Commissioning Complete",
                "Record commissioning sign-off.",
                StepKind::Info,
                true,
                false,
            ),
        ],
    )
}

pub fn edge_seek_procedure() -> Procedure {
    Procedure::new(
        "edge_seek",
        "Sheet Edge Seek",
        vec![
            step(
                "position",
                "Position Over Corner",
                "Move nozzle near the front-left corner of the sheet.",
                StepKind::Confirm,
                false,
                false,
            ),
            step(
                "probe_x",
                "Probe X Edge",
                "Seek sheet edge along the X axis.",
                StepKind::Action,
                false,
                true,
            ),
            step(
                "probe_y",
                "Probe Y Edge",
                "Seek sheet edge along the Y axis.",
                StepKind::Action,
                false,
                true,
            ),
            step(
                "apply",
                "Apply Sheet Angle",
                "Confirm detected sheet origin and skew angle.",
                StepKind::Measure,
                false,
                false,
            ),
        ],
    )
}

pub fn follower_cal_procedure() -> Procedure {
    Procedure::new(
        "follower_cal",
        "Capacitive Follower Calibration",
        vec![
            step(
                "inspect_nozzle",
                "Inspect Nozzle",
                "Ensure clean, tight nozzle over flat bare metal.",
                StepKind::Confirm,
                false,
                false,
            ),
            step(
                "touch_off",
                "Touch-Off Sweep",
                "Run Zf capacitive capacitance vs height sweep.",
                StepKind::Action,
                false,
                true,
            ),
            step(
                "verify",
                "Verify Linearity",
                "Confirm calibration curve error is within tolerance.",
                StepKind::Measure,
                false,
                false,
            ),
        ],
    )
}

pub fn focus_home_procedure() -> Procedure {
    Procedure::new(
        "focus_home",
        "Focus Axis Homing",
        vec![
            step(
                "clear",
                "Clear Head",
                "Confirm cutting head has clear vertical travel.",
                StepKind::Confirm,
                false,
                false,
            ),
            step(
                "home_af",
                "Home Focus Axis",
                "Drive AF focus lens to upper reference switch.",
                StepKind::Action,
                false,
                true,
            ),
            step(
                "verify_zero",
                "Verify Zero Position",
                "Confirm focus readout matches nominal zero.",
                StepKind::Measure,
                false,
                false,
            ),
        ],
    )
}

pub fn laser_test_procedure() -> Procedure {
    Procedure::new(
        "laser_test",
        "Low-Power Laser Pulse Test",
        vec![
            step(
                "target",
                "Prepare Test Target",
                "Place thermal tape or scrap sheet under nozzle and close guards.",
                StepKind::Confirm,
                false,
                false,
            ),
            step(
                "fire",
                "Test Pulse",
                "Emit brief low-power alignment pulse while armed.",
                StepKind::Action,
                false,
                true,
            ),
            step(
                "center_check",
                "Inspect Centering",
                "Confirm beam mark is centered in nozzle orifice.",
                StepKind::Confirm,
                false,
                false,
            ),
        ],
    )
}

pub fn settings_import_procedure() -> Procedure {
    Procedure::new(
        "settings_import",
        "Settings XML Import",
        vec![
            step(
                "select_file",
                "Select XML Backup",
                "Choose HardPara.xml, ManuPara.xml, or LayerPara.xml backup to import.",
                StepKind::Action,
                false,
                false,
            ),
            step(
                "review_diff",
                "Review Safety Differences",
                "Inspect changed parameters and safety-critical values before applying.",
                StepKind::Measure,
                false,
                false,
            ),
            step(
                "apply",
                "Apply Imported Parameters",
                "Write approved values to the active machine profile configuration.",
                StepKind::Confirm,
                false,
                false,
            ),
        ],
    )
}

pub fn all_procedures() -> Vec<Procedure> {
    vec![
        commissioning_procedure(),
        edge_seek_procedure(),
        follower_cal_procedure(),
        focus_home_procedure(),
        laser_test_procedure(),
        settings_import_procedure(),
    ]
}
