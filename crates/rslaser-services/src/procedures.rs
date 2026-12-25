//! Guided hardware procedure step-machine engine (`Commissioning`, `EdgeSeek`,
//! `FollowerCal`, `FocusHome`, `LaserTest`, simulator dry-run rig) enforcing
//! `abort -> safe_halt()`.

use rslaser_machine::api::{MachineCapabilities, MachineProfile};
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

fn format_axes_list(caps: &MachineCapabilities) -> String {
    let mut names: Vec<&str> = caps
        .axes
        .iter()
        .filter(|a| a.can_home)
        .map(|a| a.name.as_str())
        .collect();
    if names.is_empty() {
        names = caps.axes.iter().map(|a| a.name.as_str()).collect();
    }
    match names.as_slice() {
        [] => "X and Y".to_string(),
        [only] => (*only).to_string(),
        [a, b] => format!("{a} and {b}"),
        many => {
            let last = many[many.len() - 1];
            let head = many[..many.len() - 1].join(", ");
            format!("{head}, and {last}")
        }
    }
}

/// Capability- and driver-aware machine commissioning procedure tailored to `profile` and `caps`.
pub fn commissioning_procedure_for(
    profile: &MachineProfile,
    caps: &MachineCapabilities,
) -> Procedure {
    let dk = profile.driver_kind.trim().to_ascii_lowercase();
    let safety_step = match dk.as_str() {
        "grblhal" => step(
            "safety_check",
            "Safety Interlocks & $32=1 Laser Mode",
            &format!(
                "Verify enclosure door switch, E-stop, and confirm grblHAL $32=1 Laser Mode is enabled on {}.",
                profile.name
            ),
            StepKind::Confirm,
            false,
            false,
        ),
        "ruida" => step(
            "safety_check",
            "Safety & Chiller Interlocks",
            &format!(
                "Verify E-stop, lid interlock, WP1 chiller flow switch, and external spool interlock relay on {}.",
                profile.name
            ),
            StepKind::Confirm,
            false,
            false,
        ),
        "galvo" => step(
            "safety_check",
            "Class 1 Enclosure & Source Interlocks",
            &format!(
                "Verify Class 1 enclosure interlock, E-stop, and MO/PA laser safety gate on {}.",
                profile.name
            ),
            StepKind::Confirm,
            false,
            false,
        ),
        _ => step(
            "safety_check",
            "Safety Interlocks",
            &format!(
                "Verify E-stop, chiller, and enclosure interlocks on {}.",
                profile.name
            ),
            StepKind::Confirm,
            false,
            false,
        ),
    };

    let datum_step = if !caps.supports_homing || dk == "galvo" {
        step(
            "field_check",
            "F-Theta Red-Dot Field Check",
            &format!(
                "Project red-dot framing perimeter across the {:.0}×{:.0} mm F-theta scan field and confirm focal plane on {}.",
                profile.work_area_mm[0], profile.work_area_mm[1], profile.name
            ),
            StepKind::Action,
            false,
            false,
        )
    } else {
        let axes_list = format_axes_list(caps);
        step(
            "home_axes",
            "Home All Axes",
            &format!(
                "Home {axes_list} axes to establish machine reference coordinates on {}.",
                profile.name
            ),
            StepKind::Action,
            false,
            false,
        )
    };

    let limits_text = if profile.has_z_axis() && profile.work_area_mm[2] > 0.0 {
        format!(
            "Confirm travel envelope matches {:.0}×{:.0}×{:.0} mm configured bounds on {}.",
            profile.work_area_mm[0], profile.work_area_mm[1], profile.work_area_mm[2], profile.name
        )
    } else {
        format!(
            "Confirm work envelope matches {:.0}×{:.0} mm configured bounds on {}.",
            profile.work_area_mm[0], profile.work_area_mm[1], profile.name
        )
    };
    let limits_step = step(
        "limits_check",
        if dk == "galvo" {
            "Scan Field Envelope Check"
        } else {
            "Soft Limits Check"
        },
        &limits_text,
        StepKind::Measure,
        false,
        false,
    );

    let gas_step = if profile.has_assist_gas() {
        let (title, text) = match dk.as_str() {
            "grblhal" => (
                "Air Assist & Exhaust Check",
                "Verify air assist pump (M8/M9) airflow and fume extraction.",
            ),
            "ruida" => (
                "Air Assist & Exhaust Check",
                "Verify air assist solenoid airflow and exhaust blower response.",
            ),
            _ => (
                "Assist Gas Check",
                "Verify assist gas pressure and proportional valve response.",
            ),
        };
        step("gas_check", title, text, StepKind::Confirm, false, false)
    } else {
        step(
            "gas_check",
            "Fume Extraction & Optics Check",
            "Verify fume extractor airflow and clean protective lens window (assist gas disabled on this profile).",
            StepKind::Confirm,
            false,
            false,
        )
    };

    let done_step = step(
        "done",
        "Commissioning Complete",
        &format!(
            "Record commissioning sign-off for {} ({}, {:.0} W {}).",
            profile.name,
            profile.driver_badge(),
            profile.rated_power_w(),
            profile.laser_source().label()
        ),
        StepKind::Info,
        true,
        false,
    );

    Procedure::new(
        "commissioning",
        format!("Machine Commissioning — {}", profile.name),
        vec![safety_step, datum_step, limits_step, gas_step, done_step],
    )
}

/// Capability- and source-aware low-power laser pulse test procedure tailored to `profile` and `caps`.
pub fn laser_test_procedure_for(profile: &MachineProfile, caps: &MachineCapabilities) -> Procedure {
    let uses_cutting_nozzle =
        caps.supports_height_follower || profile.driver_kind.eq_ignore_ascii_case("fscut");
    let watts = profile.rated_power_w();
    let src_label = profile.laser_source().label();

    let (target_title, target_text, inspect_title, inspect_text) = if uses_cutting_nozzle {
        (
            "Prepare Nozzle Tape Target",
            format!(
                "Apply transparent tape across the nozzle tip on {} ({:.0} W {}), place scrap plate beneath, and close guards.",
                profile.name, watts, src_label
            ),
            "Inspect Nozzle Orifice Centering",
            "Confirm beam pin-hole mark is concentric inside the nozzle orifice.".to_string(),
        )
    } else {
        (
            "Prepare Focus Spot Card",
            format!(
                "Place thermal focus spot card or anodized coupon at focal plane on {} ({:.0} W {}), wear rated eyewear, and close enclosure.",
                profile.name, watts, src_label
            ),
            "Inspect Focus Spot Quality",
            "Confirm a crisp, round focal spot mark on the test card without clipping or halo."
                .to_string(),
        )
    };

    Procedure::new(
        "laser_test",
        format!("Low-Power Laser Pulse Test — {}", profile.name),
        vec![
            step(
                "target",
                target_title,
                &target_text,
                StepKind::Confirm,
                false,
                false,
            ),
            step(
                "fire",
                "Test Pulse",
                &format!(
                    "Emit brief low-power test pulse on {} ({:.0} W {} rated) while armed.",
                    profile.name, watts, src_label
                ),
                StepKind::Action,
                false,
                true,
            ),
            step(
                "center_check",
                inspect_title,
                &inspect_text,
                StepKind::Confirm,
                false,
                false,
            ),
        ],
    )
}

/// Driver-aware settings import procedure (`CypCut XML` on `fscut`, `GRBL $$ settings` on
/// `grblhal`, and `Profile TOML parameters` on `ruida` / `galvo` / custom).
pub fn settings_import_procedure_for(profile: &MachineProfile) -> Procedure {
    match profile.driver_kind.trim().to_ascii_lowercase().as_str() {
        "fscut" => Procedure::new(
            "settings_import",
            format!("CypCut XML Import — {}", profile.name),
            vec![
                step(
                    "select_file",
                    "Select CypCut XML Backup",
                    "Choose HardPara.xml, ManuPara.xml, or LayerPara.xml backup to import.",
                    StepKind::Action,
                    false,
                    false,
                ),
                step(
                    "review_diff",
                    "Review Safety Differences",
                    "Inspect changed CypCut parameters and safety-critical values before applying.",
                    StepKind::Measure,
                    false,
                    false,
                ),
                step(
                    "apply",
                    "Apply Imported Parameters",
                    &format!("Write approved CypCut XML values to {}.", profile.name),
                    StepKind::Confirm,
                    false,
                    false,
                ),
            ],
        ),
        "grblhal" => Procedure::new(
            "settings_import",
            format!("GRBL $$ Settings Import — {}", profile.name),
            vec![
                step(
                    "select_file",
                    "Select GRBL $$ Settings",
                    "Load or paste GRBL $$ settings ($0..$132) exported from grblHAL / FluidNC.",
                    StepKind::Action,
                    false,
                    false,
                ),
                step(
                    "review_diff",
                    "Verify $32 Laser Mode & Travel Limits",
                    "Confirm $32=1 Laser Mode, $30 max S value, and $130-$132 soft limits match hardware.",
                    StepKind::Measure,
                    false,
                    false,
                ),
                step(
                    "apply",
                    "Apply GRBL $$ Parameters",
                    &format!("Write approved GRBL $$ settings to {}.", profile.name),
                    StepKind::Confirm,
                    false,
                    false,
                ),
            ],
        ),
        _ => Procedure::new(
            "settings_import",
            format!("Profile TOML Parameters Import — {}", profile.name),
            vec![
                step(
                    "select_file",
                    "Select Profile TOML Parameters",
                    &format!(
                        "Choose a {} Profile TOML parameters backup to import.",
                        profile.driver_badge()
                    ),
                    StepKind::Action,
                    false,
                    false,
                ),
                step(
                    "review_diff",
                    "Review Controller Parameters",
                    "Inspect work envelope, laser power bounds, and safety interlock bindings before applying.",
                    StepKind::Measure,
                    false,
                    false,
                ),
                step(
                    "apply",
                    "Apply Profile TOML Parameters",
                    &format!(
                        "Write approved Profile TOML parameters to {}.",
                        profile.name
                    ),
                    StepKind::Confirm,
                    false,
                    false,
                ),
            ],
        ),
    }
}

/// Return all supported procedures adapted to `profile` and `caps`.
pub fn all_procedures_for(profile: &MachineProfile, caps: &MachineCapabilities) -> Vec<Procedure> {
    let mut out = vec![commissioning_procedure_for(profile, caps)];
    if caps.supports_edge_seek {
        out.push(edge_seek_procedure());
    }
    if caps.supports_height_follower {
        out.push(follower_cal_procedure());
    }
    if caps.supports_autofocus {
        out.push(focus_home_procedure());
    }
    if caps.supports_laser_test {
        out.push(laser_test_procedure_for(profile, caps));
    }
    out.push(settings_import_procedure_for(profile));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rslaser_machine::api::EndpointUri;

    #[test]
    fn profile_aware_procedures_adapt_to_fscut_grblhal_ruida_and_galvo() {
        let fscut =
            MachineProfile::fscut_default("fscut-main", "Fiber Laser (FSCUT)", "10.1.1.168", 502);
        let fcaps = fscut.default_capabilities();
        let f_comm = commissioning_procedure_for(&fscut, &fcaps);
        let f_home = f_comm.steps.iter().find(|s| s.id == "home_axes").unwrap();
        assert!(!f_home.requires_armed);
        assert!(f_home.text.contains("X, Y, Z, and W"));
        let f_lt = laser_test_procedure_for(&fscut, &fcaps);
        assert!(f_lt.steps[2].text.contains("nozzle orifice"));
        let f_imp = settings_import_procedure_for(&fscut);
        assert!(f_imp.title.contains("CypCut XML"));

        let grbl = MachineProfile::grblhal_default(
            "grbl-bench",
            "Bench G-Code Laser",
            EndpointUri::serial_8n1("/dev/ttyUSB0", 115_200),
        );
        let gcaps = grbl.default_capabilities();
        let g_comm = commissioning_procedure_for(&grbl, &gcaps);
        assert!(g_comm.steps[0].title.contains("$32=1"));
        let g_home = g_comm.steps.iter().find(|s| s.id == "home_axes").unwrap();
        assert!(!g_home.requires_armed);
        assert!(g_home.text.contains("X, Y, and Z"));
        let g_lt = laser_test_procedure_for(&grbl, &gcaps);
        assert!(g_lt.steps[0].text.contains("20 W Diode"));
        assert!(g_lt.steps[2].text.contains("focal spot"));
        let g_imp = settings_import_procedure_for(&grbl);
        assert!(g_imp.title.contains("GRBL $$"));

        let galvo = MachineProfile::galvo_default(
            "galvo-1",
            "Galvo MOPA 30W",
            EndpointUri::Sim {
                instance_id: "glv".into(),
            },
        );
        let vcaps = galvo.default_capabilities();
        let v_comm = commissioning_procedure_for(&galvo, &vcaps);
        assert!(v_comm.steps.iter().any(|s| s.id == "field_check"));
        assert!(v_comm.steps.iter().all(|s| s.id != "home_axes"));
        assert!(
            v_comm
                .steps
                .iter()
                .find(|s| s.id == "gas_check")
                .unwrap()
                .text
                .contains("assist gas disabled")
        );
        let v_imp = settings_import_procedure_for(&galvo);
        assert!(v_imp.title.contains("Profile TOML"));
    }
}
