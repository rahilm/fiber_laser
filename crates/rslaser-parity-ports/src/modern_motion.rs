//! Modern pure-Rust 1-DOF time-optimal jerk-limited motion profile backed by `rsruckig`.

use rsruckig::prelude::*;
use serde::{Deserialize, Serialize};

/// Input constraints for a 1-DOF `rsruckig` trajectory.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Ruckig1DRequest {
    pub current_position: f64,
    pub current_velocity: f64,
    pub current_acceleration: f64,
    pub target_position: f64,
    pub target_velocity: f64,
    pub target_acceleration: f64,
    pub max_velocity: f64,
    pub max_acceleration: f64,
    pub max_jerk: f64,
    pub delta_time: f64,
}

/// Sampled 1-DOF `rsruckig` result.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Ruckig1DResult {
    pub duration: f64,
    pub positions: Vec<f64>,
    pub velocities: Vec<f64>,
    pub accelerations: Vec<f64>,
}

/// Compute a 1-DOF jerk-limited profile using `rsruckig`.
pub fn plan_ruckig_1d(req: &Ruckig1DRequest) -> Result<Ruckig1DResult, String> {
    if !(req.delta_time > 0.0 && req.delta_time.is_finite()) {
        return Err("delta_time must be finite and positive".to_string());
    }
    let mut otg = Ruckig::<1, ThrowErrorHandler>::new(None, req.delta_time);
    let mut input = InputParameter::<1>::new(None);
    input.current_position = daov_stack![req.current_position];
    input.current_velocity = daov_stack![req.current_velocity];
    input.current_acceleration = daov_stack![req.current_acceleration];
    input.target_position = daov_stack![req.target_position];
    input.target_velocity = daov_stack![req.target_velocity];
    input.target_acceleration = daov_stack![req.target_acceleration];
    input.max_velocity = daov_stack![req.max_velocity];
    input.max_acceleration = daov_stack![req.max_acceleration];
    input.max_jerk = daov_stack![req.max_jerk];

    let mut traj = Trajectory::<1>::new(None);
    let res = otg
        .calculate(&input, &mut traj)
        .map_err(|e| format!("rsruckig calculate failed: {e:?}"))?;
    if !matches!(res, RuckigResult::Working | RuckigResult::Finished) {
        return Err(format!("rsruckig returned non-success result: {res:?}"));
    }

    let duration = traj.get_duration();
    if !duration.is_finite() || duration < 0.0 {
        return Err(format!("rsruckig returned invalid duration: {duration}"));
    }
    let mut positions = Vec::new();
    let mut velocities = Vec::new();
    let mut accelerations = Vec::new();
    let mut t = 0.0;
    while t < duration {
        let st = traj.state_at(t);
        positions.push(st.position[0]);
        velocities.push(st.velocity[0]);
        accelerations.push(st.acceleration[0]);
        let next_t = t + req.delta_time;
        if !(next_t > t) {
            break;
        }
        t = next_t;
    }
    let end = traj.state_at(duration);
    positions.push(end.position[0]);
    velocities.push(end.velocity[0]);
    accelerations.push(end.acceleration[0]);

    Ok(Ruckig1DResult {
        duration,
        positions,
        velocities,
        accelerations,
    })
}
