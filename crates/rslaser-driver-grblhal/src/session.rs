//! Supervised `grblHAL` / FluidNC [`DriverSession`] implementing handshake, character-counting +
//! `PlannerLookaheadCap` streaming, preemptive halt, jogging, homing, IO, and diagnostics.

use crate::classifier::GrblHalClassifier;
use crate::compiler::GrblCompiledProgram;
use crate::protocol::{
    GRBL_DEFAULT_MAX_S, GRBL_DEFAULT_PLANNER_BLOCKS, GRBL_DEFAULT_RX_BYTES,
    GRBL_PREEMPT_CHUNK_BYTES, GrblResponse, GrblState, GrblStatusReport, RT_FEED_HOLD,
    RT_JOG_CANCEL, RT_SOFT_RESET, RT_STATUS_QUERY, alarm_entry_from_code, error_description,
    fmt_feed, fmt_mm, fmt_s, parse_response_line,
};
use rslaser_hal::{
    AlarmEntry, AxisTelemetry, BufferTelemetry, Clock, Cmd, CompiledArtifact, DiagSection,
    DriverCommandClassifier, DriverSession, DriverTelemetry, GuardedLink, HalError, HaltReport,
    JobCursor, MachineCapabilities, MachineMode, MachineProfile, SimBackend, StartGateToken,
    StreamFault, StreamOptions, StreamOutcome, StreamUpdate,
};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

/// Active `grblHAL` / G-code controller session operating strictly through a [`GuardedLink`].
pub struct GrblHalSession {
    profile: MachineProfile,
    caps: MachineCapabilities,
    clock: Arc<dyn Clock>,
    rx_buffer_bytes: usize,
    max_s_value: f64,
    default_max_buffer_ms: u32,
    dry_run_only: bool,
    jog_fast_feed_mm_min: f64,
    jog_slow_feed_mm_min: f64,
    link_timeout: Duration,
    poll_slice: Duration,
    handshaked: bool,
    homing_known: bool,
    settings: BTreeMap<u32, f64>,
    last_status: Option<GrblStatusReport>,
    last_telemetry: DriverTelemetry,
    alarms: Vec<AlarmEntry>,
    outputs: BTreeMap<String, bool>,
    background_sim: Option<Arc<dyn SimBackend>>,
    classifier: GrblHalClassifier,
}

impl GrblHalSession {
    /// Construct a new session bound to `profile`, its initial `caps`, and an injectable `clock`.
    pub fn new(
        profile: MachineProfile,
        mut caps: MachineCapabilities,
        clock: Arc<dyn Clock>,
        background_sim: Option<Arc<dyn SimBackend>>,
    ) -> Self {
        let rx_buffer_bytes = profile
            .driver_params
            .get("rx_buffer_bytes")
            .and_then(|v| v.as_integer())
            .filter(|v| *v > 0)
            .map(|v| v as usize)
            .unwrap_or(GRBL_DEFAULT_RX_BYTES);
        let max_s_value = profile
            .driver_params
            .get("max_s_value")
            .and_then(|v| match v {
                toml::Value::Float(f) => Some(*f),
                toml::Value::Integer(i) => Some(*i as f64),
                _ => None,
            })
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(GRBL_DEFAULT_MAX_S);
        let dry_run_only = profile
            .driver_params
            .get("dry_run_only")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let jog_fast_feed_mm_min = profile
            .driver_params
            .get("jog_fast_feed_mm_min")
            .and_then(|v| match v {
                toml::Value::Float(f) => Some(*f),
                toml::Value::Integer(i) => Some(*i as f64),
                _ => None,
            })
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(3000.0);
        let jog_slow_feed_mm_min = profile
            .driver_params
            .get("jog_slow_feed_mm_min")
            .and_then(|v| match v {
                toml::Value::Float(f) => Some(*f),
                toml::Value::Integer(i) => Some(*i as f64),
                _ => None,
            })
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(600.0);

        let default_max_buffer_ms = profile.safety_deadlines.max_buffer_ms.max(20);
        caps.buffer_bound = rslaser_hal::BufferBoundModel::PlannerLookaheadCap {
            default_ms: default_max_buffer_ms,
            rx_bytes: rx_buffer_bytes,
        };
        caps.default_max_buffer_ms = Some(default_max_buffer_ms);
        caps.work_envelope_mm = ([0.0, 0.0, 0.0], profile.work_area_mm);
        for axis in caps.axes.iter_mut().take(3) {
            axis.min_limit = Some(0.0);
        }
        profile.apply_capability_overrides(&mut caps);

        let link_timeout =
            Duration::from_millis(u64::from(profile.safety_deadlines.link_timeout_ms.max(100)));
        let poll_slice = Duration::from_millis(5);

        Self {
            profile,
            caps,
            clock,
            rx_buffer_bytes,
            max_s_value,
            default_max_buffer_ms,
            dry_run_only,
            jog_fast_feed_mm_min,
            jog_slow_feed_mm_min,
            link_timeout,
            poll_slice,
            handshaked: false,
            homing_known: false,
            settings: BTreeMap::new(),
            last_status: None,
            last_telemetry: DriverTelemetry::default(),
            alarms: Vec::new(),
            outputs: BTreeMap::new(),
            background_sim,
            classifier: GrblHalClassifier::new(),
        }
    }

    /// True if [`Self::handshake`] has completed successfully on this session.
    pub fn is_handshaked(&self) -> bool {
        self.handshaked
    }

    /// Cached `$<id>=<val>` settings map populated during [`Self::handshake`].
    pub fn settings(&self) -> &BTreeMap<u32, f64> {
        &self.settings
    }

    /// Perform controller handshake: query `?` and `$$`, verify `$32=1` laser mode
    /// (unless `dry_run_only` is set in `profile.driver_params`), and populate `$130..$132`
    /// soft travel limits into [`MachineCapabilities`].
    pub fn handshake(
        &mut self,
        link: &mut dyn GuardedLink,
    ) -> Result<MachineCapabilities, HalError> {
        // 1. Query real-time status.
        self.send_checked_rt(link, RT_STATUS_QUERY)?;
        let status = self.wait_for_status(link, self.link_timeout)?;
        self.update_telemetry_from_status(&status);

        // 2. Query controller settings (`$$`).
        self.send_checked_line(link, "$$")?;
        let mut parsed_settings = BTreeMap::new();
        let deadline_s = self.clock.monotonic() + self.link_timeout.as_secs_f64();
        let mut got_ok = false;

        while self.clock.monotonic() <= deadline_s {
            let Some(line) = self.read_line_slice(link, self.poll_slice)? else {
                continue;
            };
            match parse_response_line(&line) {
                GrblResponse::Setting { id, value, .. } => {
                    parsed_settings.insert(id, value);
                }
                GrblResponse::Ok => {
                    got_ok = true;
                    break;
                }
                GrblResponse::Error(code) => {
                    return Err(HalError::Protocol(format!(
                        "grblHAL '$$' failed with error:{code}: {}",
                        error_description(code)
                    )));
                }
                GrblResponse::Alarm(code) => {
                    self.record_alarm(code);
                }
                GrblResponse::Status(st) => {
                    self.update_telemetry_from_status(&st);
                }
                _ => {}
            }
        }

        if !got_ok {
            return Err(HalError::Timeout);
        }

        self.settings = parsed_settings;

        // 3. Verify `$32=1` laser mode unless profile explicitly allows dry-run-only operation.
        let laser_mode = self.settings.get(&32).copied().unwrap_or(0.0) >= 0.5;
        if !laser_mode && !self.dry_run_only {
            return Err(HalError::Protocol(
                "grblHAL $32=1 laser mode is disabled".to_string(),
            ));
        }

        // 4. Populate soft limits `$130..$132` and max rates `$110..$112` into capabilities.
        let mut env_max = self.caps.work_envelope_mm.1;
        for (idx, setting_id) in [130u32, 131, 132].iter().enumerate() {
            if let Some(&val) = self.settings.get(setting_id) {
                if val.is_finite() && val > 0.0 {
                    if idx < 2 || self.profile.has_z_axis() {
                        env_max[idx] = val;
                    }
                    if let Some(axis) = self.caps.axes.get_mut(idx) {
                        axis.min_limit = Some(0.0);
                        axis.max_limit = Some(val);
                    }
                }
            }
        }
        self.caps.work_envelope_mm = ([0.0, 0.0, 0.0], env_max);
        for (idx, setting_id) in [110u32, 111, 112].iter().enumerate() {
            if let Some(&val) = self.settings.get(setting_id) {
                if val.is_finite() && val > 0.0 {
                    if let Some(axis) = self.caps.axes.get_mut(idx) {
                        axis.max_speed = Some(val / 60.0);
                    }
                }
            }
        }
        if let Some(&s30) = self.settings.get(&30) {
            if s30.is_finite() && s30 > 0.0 {
                self.max_s_value = s30;
            }
        }

        self.handshaked = true;
        Ok(self.caps.clone())
    }

    /// Guarded manual laser power control (`M3 S<val>` when `power_pct > 0`, `M5 S0` otherwise).
    pub fn manual_laser(
        &mut self,
        link: &mut dyn GuardedLink,
        power_pct: f64,
    ) -> Result<(), HalError> {
        self.set_laser_power(link, power_pct)
    }

    /// Clear latched GRBL alarms via `$X` (audited through [`GuardedLink`]).
    pub fn reset_alarms(&mut self, link: &mut dyn GuardedLink) -> Result<(), HalError> {
        self.clear_alarms(link)
    }

    /// Structured controller diagnostics (delegates to [`DriverSession::diagnostic_sections`]).
    pub fn read_diag_sections(&mut self, link: &mut dyn GuardedLink) -> Vec<DiagSection> {
        self.diagnostic_sections(link)
    }

    fn send_checked_line(
        &mut self,
        link: &mut dyn GuardedLink,
        line: &str,
    ) -> Result<(), HalError> {
        let wire = format!("{line}\n");
        let cmd = link.check_and_audit(wire.as_bytes())?;
        match link.write_stream_preemptible(wire.as_bytes(), GRBL_PREEMPT_CHUNK_BYTES) {
            Ok(_) => {}
            Err(HalError::Preempted) if cmd == Cmd::READ => {
                link.write_priority_halt(wire.as_bytes())?;
            }
            Err(e) => return Err(e),
        }
        Ok(())
    }

    fn send_checked_rt(&mut self, link: &mut dyn GuardedLink, byte: u8) -> Result<(), HalError> {
        let buf = [byte];
        let cmd = link.check_and_audit(&buf)?;
        if matches!(byte, RT_SOFT_RESET | RT_FEED_HOLD | RT_JOG_CANCEL) {
            link.write_priority_halt(&buf)?;
        } else {
            match link.write_stream_preemptible(&buf, 1) {
                Ok(_) => {}
                Err(HalError::Preempted) if cmd == Cmd::READ => {
                    link.write_priority_halt(&buf)?;
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn read_line_slice(
        &mut self,
        link: &mut dyn GuardedLink,
        slice: Duration,
    ) -> Result<Option<String>, HalError> {
        let Some(bytes) = link.read_stream_line(512, slice)? else {
            return Ok(None);
        };
        let s = String::from_utf8_lossy(&bytes)
            .trim_end_matches(['\r', '\n'])
            .to_string();
        Ok(Some(s))
    }

    fn wait_for_ok(
        &mut self,
        link: &mut dyn GuardedLink,
        timeout: Duration,
    ) -> Result<(), HalError> {
        let deadline_s = self.clock.monotonic() + timeout.as_secs_f64();
        while self.clock.monotonic() <= deadline_s {
            let Some(line) = self.read_line_slice(link, self.poll_slice)? else {
                continue;
            };
            match parse_response_line(&line) {
                GrblResponse::Ok => return Ok(()),
                GrblResponse::Error(code) => {
                    return Err(HalError::Protocol(format!(
                        "grblHAL error:{code}: {}",
                        error_description(code)
                    )));
                }
                GrblResponse::Alarm(code) => {
                    let entry = self.record_alarm(code);
                    return Err(HalError::Device(format!(
                        "grblHAL ALARM:{code}: {}",
                        entry.text
                    )));
                }
                GrblResponse::Status(st) => {
                    self.update_telemetry_from_status(&st);
                }
                _ => {}
            }
        }
        Err(HalError::Timeout)
    }

    fn wait_for_status(
        &mut self,
        link: &mut dyn GuardedLink,
        timeout: Duration,
    ) -> Result<GrblStatusReport, HalError> {
        let deadline_s = self.clock.monotonic() + timeout.as_secs_f64();
        while self.clock.monotonic() <= deadline_s {
            let Some(line) = self.read_line_slice(link, self.poll_slice)? else {
                continue;
            };
            match parse_response_line(&line) {
                GrblResponse::Status(st) => return Ok(st),
                GrblResponse::Alarm(code) => {
                    self.record_alarm(code);
                }
                _ => {}
            }
        }
        Err(HalError::Timeout)
    }

    fn record_alarm(&mut self, code: u32) -> AlarmEntry {
        let entry = alarm_entry_from_code(code, self.clock.monotonic());
        if !self.alarms.iter().any(|a| a.code == code) {
            self.alarms.push(entry.clone());
        }
        self.last_telemetry.alarms = self.alarms.clone();
        self.last_telemetry.mode = MachineMode::Alarm;
        self.last_telemetry.emitting = false;
        self.last_telemetry.power_pct = 0.0;
        entry
    }

    fn update_telemetry_from_status(&mut self, st: &GrblStatusReport) {
        let now = self.clock.monotonic();
        let pos = st.machine_pos();
        let spindle = st.spindle_s.unwrap_or(0.0);
        let mode = st.state.to_machine_mode();
        let emitting = matches!(st.state, GrblState::Run | GrblState::Jog | GrblState::Idle)
            && spindle > 0.0
            && !matches!(
                st.state,
                GrblState::Hold(_) | GrblState::Alarm | GrblState::Door(_)
            );
        let power_pct = if emitting {
            (spindle / self.max_s_value * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        let speed_mm_s = st.feed_mm_min.unwrap_or(0.0) / 60.0;
        let axes = vec![
            AxisTelemetry {
                name: "X".to_string(),
                pos_mm: pos[0],
                vel_mm_s: 0.0,
                target_mm: None,
                homed: self.homing_known,
                limit_neg: false,
                limit_pos: st.pins.contains('X'),
                alarm: matches!(st.state, GrblState::Alarm),
                raw_counts: None,
            },
            AxisTelemetry {
                name: "Y".to_string(),
                pos_mm: pos[1],
                vel_mm_s: 0.0,
                target_mm: None,
                homed: self.homing_known,
                limit_neg: false,
                limit_pos: st.pins.contains('Y'),
                alarm: matches!(st.state, GrblState::Alarm),
                raw_counts: None,
            },
            AxisTelemetry {
                name: "Z".to_string(),
                pos_mm: pos[2],
                vel_mm_s: 0.0,
                target_mm: None,
                homed: self.homing_known,
                limit_neg: false,
                limit_pos: st.pins.contains('Z'),
                alarm: matches!(st.state, GrblState::Alarm),
                raw_counts: None,
            },
        ];

        let mut inputs = BTreeMap::new();
        inputs.insert(
            "door".to_string(),
            st.pins.contains('D') || matches!(st.state, GrblState::Door(_)),
        );
        inputs.insert("limit_x".to_string(), st.pins.contains('X'));
        inputs.insert("limit_y".to_string(), st.pins.contains('Y'));
        inputs.insert("limit_z".to_string(), st.pins.contains('Z'));

        let rx_bytes_used = st
            .rx_bytes_avail
            .map(|avail| self.rx_buffer_bytes.saturating_sub(avail));
        let queued_blocks = st
            .planner_blocks_avail
            .map(|avail| GRBL_DEFAULT_PLANNER_BLOCKS.saturating_sub(avail));

        let mut driver_status = BTreeMap::new();
        driver_status.insert(
            "grbl_state".to_string(),
            serde_json::Value::String(st.state.format_grbl()),
        );
        driver_status.insert(
            "pins".to_string(),
            serde_json::Value::String(st.pins.clone()),
        );
        driver_status.insert(
            "handshaked".to_string(),
            serde_json::Value::Bool(self.handshaked),
        );
        if let Some(&s32) = self.settings.get(&32) {
            driver_status.insert(
                "laser_mode_s32".to_string(),
                serde_json::Value::Bool(s32 >= 0.5),
            );
        }

        self.last_status = Some(st.clone());
        self.last_telemetry = DriverTelemetry {
            timestamp_s: now,
            connected: true,
            link_ok: true,
            mode,
            homed: self.homing_known,
            emitting,
            speed_mm_s,
            power_pct,
            axes,
            outputs: self.outputs.clone(),
            inputs,
            follower: None,
            buffer: BufferTelemetry {
                used_ms: None,
                capacity_ms: Some(f64::from(self.default_max_buffer_ms)),
                rx_bytes_used,
                rx_bytes_capacity: Some(self.rx_buffer_bytes),
                queued_blocks,
                underrun_count: 0,
            },
            alarms: self.alarms.clone(),
            cursor: None,
            progress: 0.0,
            driver_status,
        };
    }

    fn resolve_axis_letter(axis: &str) -> Result<char, HalError> {
        let up = axis.trim().to_ascii_uppercase();
        match up.as_str() {
            "X" => Ok('X'),
            "Y" => Ok('Y'),
            "Z" => Ok('Z'),
            other => Err(HalError::Config(format!("unsupported axis '{other}'"))),
        }
    }

    fn resolve_output_pin(&self, logical_name: &str) -> Result<u32, HalError> {
        if let Some(&pin) = self.profile.io_map.get(logical_name) {
            return Ok(pin);
        }
        match logical_name {
            "air_assist" => Ok(8),
            "coolant" => Ok(7),
            other => Err(HalError::Config(format!(
                "unknown logical output '{other}'"
            ))),
        }
    }

    fn best_effort_halt(&mut self, link: &mut dyn GuardedLink, reason: &str) {
        let _ = self.execute_halt(link, reason, false);
    }

    fn best_effort_laser_off(&mut self, link: &mut dyn GuardedLink) {
        if link.check_and_audit(b"M5 S0\n").is_ok() {
            if link.write_priority_halt(b"M5 S0\n").is_ok() {
                let _ = self.wait_for_ok(link, Duration::from_millis(50));
            }
        }
    }
}

impl DriverSession for GrblHalSession {
    fn driver_kind(&self) -> &str {
        "grblhal"
    }

    fn capabilities(&self) -> MachineCapabilities {
        self.caps.clone()
    }

    fn poll_telemetry(&mut self, link: &mut dyn GuardedLink) -> Result<DriverTelemetry, HalError> {
        if !self.handshaked {
            self.handshake(link)?;
        }
        let buf = [RT_STATUS_QUERY];
        let cmd = link.check_and_audit(&buf)?;
        match link.write_stream_preemptible(&buf, 1) {
            Ok(_) => {}
            Err(HalError::Preempted) if cmd == Cmd::READ => {
                // Keep read-only 1-byte '?' status polling responsive while halt-latched / idle.
                link.write_priority_halt(&buf)?;
            }
            Err(e) => return Err(e),
        }
        let st = self.wait_for_status(link, self.link_timeout)?;
        self.update_telemetry_from_status(&st);
        Ok(self.last_telemetry.clone())
    }

    fn execute_halt(
        &mut self,
        link: &mut dyn GuardedLink,
        reason: &str,
        pause_only: bool,
    ) -> Result<HaltReport, HalError> {
        let start_s = self.clock.monotonic();
        let mut steps = Vec::new();
        let mut confirmed = true;

        if pause_only {
            let audit_res = link.check_and_audit(&[RT_FEED_HOLD]);
            let write_res = audit_res.and_then(|_| link.write_priority_halt(&[RT_FEED_HOLD]));
            match write_res {
                Ok(()) => steps.push("feed_hold:ok".to_string()),
                Err(e) => {
                    confirmed = false;
                    steps.push(format!("feed_hold:err({e})"));
                }
            }
            self.last_telemetry.mode = MachineMode::Paused;
            self.last_telemetry.emitting = false;
            self.last_telemetry.power_pct = 0.0;
        } else {
            let reset_res = link
                .check_and_audit(&[RT_SOFT_RESET])
                .and_then(|_| link.write_priority_halt(&[RT_SOFT_RESET]));
            match reset_res {
                Ok(()) => steps.push("soft_reset:ok".to_string()),
                Err(e) => {
                    confirmed = false;
                    steps.push(format!("soft_reset:err({e})"));
                }
            }

            let off_res = link
                .check_and_audit(b"M5 S0\n")
                .and_then(|_| link.write_priority_halt(b"M5 S0\n"));
            match off_res {
                Ok(()) => steps.push("laser_off:ok".to_string()),
                Err(e) => {
                    confirmed = false;
                    steps.push(format!("laser_off:err({e})"));
                }
            }

            // Briefly drain stale soft-reset banners / `ok` replies so the next stream_job's
            // character-counting `ok` tracker stays synchronized.
            let drain_deadline = self.clock.monotonic() + 0.05;
            for _ in 0..32 {
                if self.clock.monotonic() > drain_deadline {
                    break;
                }
                match self.read_line_slice(link, Duration::from_millis(5)) {
                    Ok(Some(_)) => continue,
                    Ok(None) | Err(_) => break,
                }
            }

            self.last_telemetry.mode = MachineMode::Idle;
            self.last_telemetry.emitting = false;
            self.last_telemetry.power_pct = 0.0;
            self.last_telemetry.speed_mm_s = 0.0;
            self.last_telemetry.buffer.rx_bytes_used = Some(0);
            self.last_telemetry.buffer.queued_blocks = Some(0);
        }

        let duration_ms = ((self.clock.monotonic() - start_s) * 1000.0).max(0.0);
        Ok(HaltReport {
            reason: reason.to_string(),
            pause_only,
            steps,
            duration_ms,
            confirmed,
            attempts: 1,
        })
    }

    fn home(&mut self, link: &mut dyn GuardedLink, axes: &str) -> Result<(), HalError> {
        let cmd = match axes.trim().to_ascii_lowercase().as_str() {
            "" | "all" | "xyz" => "$H",
            "x" => "$HX",
            "y" => "$HY",
            "z" => "$HZ",
            other => {
                return Err(HalError::Config(format!(
                    "unsupported homing axes selector '{other}'"
                )));
            }
        };
        self.send_checked_line(link, cmd)?;
        self.wait_for_ok(link, self.link_timeout)?;

        // Poll until homing motion completes (or alarm/timeout).
        let deadline_s = self.clock.monotonic() + (self.link_timeout.as_secs_f64() * 20.0).max(2.0);
        while self.clock.monotonic() <= deadline_s {
            let st = self.poll_telemetry(link)?;
            match st.mode {
                MachineMode::Homing => {
                    self.clock.sleep(0.01);
                }
                MachineMode::Alarm => {
                    return Err(HalError::Device(
                        "grblHAL entered Alarm state during homing".to_string(),
                    ));
                }
                _ => {
                    self.homing_known = true;
                    self.last_telemetry.homed = true;
                    return Ok(());
                }
            }
        }
        Err(HalError::Timeout)
    }

    fn jog_start(
        &mut self,
        link: &mut dyn GuardedLink,
        axis: &str,
        dir: i32,
        fast: bool,
    ) -> Result<(), HalError> {
        if dir == 0 {
            return Err(HalError::Config("jog dir must be non-zero".to_string()));
        }
        let ax = Self::resolve_axis_letter(axis)?;
        let idx = match ax {
            'X' => 0,
            'Y' => 1,
            _ => 2,
        };
        let extent = self.caps.work_envelope_mm.1[idx].max(10.0);
        let dist = extent * f64::from(dir.signum());
        let feed = if fast {
            self.jog_fast_feed_mm_min
        } else {
            self.jog_slow_feed_mm_min
        };
        let cmd = format!("$J=G91 G21 {ax}{} F{}", fmt_mm(dist), fmt_feed(feed));
        self.send_checked_line(link, &cmd)?;
        self.wait_for_ok(link, self.link_timeout)
    }

    fn jog_stop(
        &mut self,
        link: &mut dyn GuardedLink,
        _axis: Option<&str>,
    ) -> Result<(), HalError> {
        self.send_checked_rt(link, RT_JOG_CANCEL)
    }

    fn jog_step(
        &mut self,
        link: &mut dyn GuardedLink,
        axis: &str,
        dir: i32,
        step_mm: f64,
        fast: bool,
    ) -> Result<(), HalError> {
        if dir == 0 {
            return Err(HalError::Config("jog dir must be non-zero".to_string()));
        }
        if !step_mm.is_finite() || step_mm <= 0.0 {
            return Err(HalError::Config(
                "jog step_mm must be finite and positive".to_string(),
            ));
        }
        let ax = Self::resolve_axis_letter(axis)?;
        let dist = step_mm * f64::from(dir.signum());
        let feed = if fast {
            self.jog_fast_feed_mm_min
        } else {
            self.jog_slow_feed_mm_min
        };
        let cmd = format!("$J=G91 G21 {ax}{} F{}", fmt_mm(dist), fmt_feed(feed));
        self.send_checked_line(link, &cmd)?;
        self.wait_for_ok(link, self.link_timeout)
    }

    fn move_to(
        &mut self,
        link: &mut dyn GuardedLink,
        x: f64,
        y: f64,
        z: Option<f64>,
    ) -> Result<(), HalError> {
        if !x.is_finite() || !y.is_finite() || z.is_some_and(|v| !v.is_finite()) {
            return Err(HalError::Config(
                "move_to target must be finite".to_string(),
            ));
        }
        let cmd = match z {
            Some(zv) => format!("G90 G0 X{} Y{} Z{}", fmt_mm(x), fmt_mm(y), fmt_mm(zv)),
            None => format!("G90 G0 X{} Y{}", fmt_mm(x), fmt_mm(y)),
        };
        self.send_checked_line(link, &cmd)?;
        self.wait_for_ok(link, self.link_timeout)
    }

    fn set_origin(&mut self, link: &mut dyn GuardedLink) -> Result<(), HalError> {
        self.send_checked_line(link, "G10 L20 P1 X0 Y0")?;
        self.wait_for_ok(link, self.link_timeout)
    }

    fn set_output(
        &mut self,
        link: &mut dyn GuardedLink,
        logical_name: &str,
        on: bool,
    ) -> Result<(), HalError> {
        let pin = self.resolve_output_pin(logical_name)?;
        let cmd = match (pin, on) {
            (7, true) => "M7".to_string(),
            (8, true) => "M8".to_string(),
            (7 | 8, false) => "M9".to_string(),
            (p, true) => format!("M64 P{p}"),
            (p, false) => format!("M65 P{p}"),
        };
        self.send_checked_line(link, &cmd)?;
        self.wait_for_ok(link, self.link_timeout)?;
        self.outputs.insert(logical_name.to_string(), on);
        self.last_telemetry.outputs = self.outputs.clone();
        Ok(())
    }

    fn set_laser_power(&mut self, link: &mut dyn GuardedLink, pct: f64) -> Result<(), HalError> {
        if !pct.is_finite() {
            return Err(HalError::Config("laser power must be finite".to_string()));
        }
        if pct <= 0.0 {
            self.send_checked_line(link, "M5 S0")?;
            self.wait_for_ok(link, self.link_timeout)?;
            self.last_telemetry.emitting = false;
            self.last_telemetry.power_pct = 0.0;
            return Ok(());
        }
        let clamped = pct.clamp(0.0, 100.0);
        let s_val = (clamped / 100.0) * self.max_s_value;
        let cmd = format!("M3 S{}", fmt_s(s_val));
        self.send_checked_line(link, &cmd)?;
        self.wait_for_ok(link, self.link_timeout)?;
        self.last_telemetry.emitting = true;
        self.last_telemetry.power_pct = clamped;
        Ok(())
    }

    fn laser_test(
        &mut self,
        link: &mut dyn GuardedLink,
        duration_s: f64,
        power_pct: f64,
        token: StartGateToken,
    ) -> Result<(), HalError> {
        if !token.emits() {
            return Err(HalError::SafetyRefused(
                "laser_test requires an emitting StartGateToken".to_string(),
            ));
        }
        if !duration_s.is_finite() || duration_s <= 0.0 {
            return Err(HalError::Config(
                "laser_test duration_s must be finite and positive".to_string(),
            ));
        }
        let clamped = power_pct.clamp(0.0, 100.0);
        if clamped <= 0.0 {
            self.best_effort_laser_off(link);
            return Ok(());
        }
        let s_val = (clamped / 100.0) * self.max_s_value;
        let start_epoch = link.preempt_signal().epoch();
        let on_cmd = format!("M3 S{}", fmt_s(s_val));
        let dwell_cmd = format!("G4 P{}", fmt_mm(duration_s));

        let res = (|| -> Result<(), HalError> {
            self.send_checked_line(link, &on_cmd)?;
            self.wait_for_ok(link, self.link_timeout)?;
            self.send_checked_line(link, &dwell_cmd)?;
            self.wait_for_ok(link, self.link_timeout)?;
            let deadline_s = self.clock.monotonic() + duration_s + self.link_timeout.as_secs_f64();
            while self.clock.monotonic() <= deadline_s {
                if link.preempt_signal().is_preempted(start_epoch) {
                    return Err(HalError::Preempted);
                }
                let st = self.poll_telemetry(link)?;
                if st.mode == MachineMode::Idle {
                    break;
                }
                self.clock.sleep(0.005);
            }
            Ok(())
        })();

        // Always turn off emission on exit, error, or preemption.
        self.best_effort_laser_off(link);
        res
    }

    fn stream_job(
        &mut self,
        link: &mut dyn GuardedLink,
        artifact: &CompiledArtifact,
        options: StreamOptions,
        token: StartGateToken,
        on_update: &mut dyn FnMut(StreamUpdate),
    ) -> Result<StreamOutcome, HalError> {
        let program = artifact
            .downcast_ref::<GrblCompiledProgram>()
            .ok_or_else(|| HalError::ArtifactTypeMismatch {
                expected: std::any::type_name::<GrblCompiledProgram>(),
                actual: artifact.type_name(),
            })?;

        let forbid_emission = options.dry_run || options.frame_only || !token.emits();
        if forbid_emission {
            for (idx, line) in program.lines.iter().enumerate() {
                let cmd = self
                    .classifier
                    .classify_raw(line.text.as_bytes(), &self.profile.guarded_outputs);
                if cmd.contains(Cmd::EMISSION) {
                    return Err(HalError::SafetyRefused(format!(
                        "non-emitting stream refused line {idx} ('{}'): {}",
                        line.text,
                        cmd.label()
                    )));
                }
            }
        }

        let active_lines: Vec<&crate::compiler::GrblCompiledLine> =
            if let Some(resume) = &options.resume_from {
                let last_idx = program.lines.len().saturating_sub(1);
                let mut out = Vec::new();
                for (idx, line) in program.lines.iter().enumerate() {
                    let upper = line.text.trim().to_ascii_uppercase();
                    let is_modal_header = idx < 4
                        && matches!(
                            upper.as_str(),
                            "G21" | "G20" | "G90" | "G91" | "G17" | "G94"
                        );
                    let is_safe_footer = idx == last_idx && upper.starts_with("M5");
                    let keep = if is_modal_header || is_safe_footer {
                        true
                    } else if resume.block_index > 0 || resume.contour_index > 0 {
                        line.cursor.block_index > resume.block_index
                            || (line.cursor.block_index == resume.block_index
                                && line.cursor.contour_index >= resume.contour_index)
                    } else if let Some(native) = resume.driver_native_index {
                        idx >= native as usize
                    } else {
                        true
                    };
                    if keep {
                        out.push(line);
                    }
                }
                out
            } else {
                program.lines.iter().collect()
            };

        let total_lines = active_lines.len();
        if total_lines == 0 {
            self.best_effort_laser_off(link);
            return Ok(StreamOutcome::Completed);
        }

        let rx_cap = self.rx_buffer_bytes;
        let max_buf_ms = if options.max_buffer_ms > 0 {
            f64::from(options.max_buffer_ms)
        } else {
            f64::from(self.default_max_buffer_ms)
        };
        let chunk_sz = options.chunk_size_bytes.clamp(1, GRBL_PREEMPT_CHUNK_BYTES);
        let poll_interval_s = (options.poll_interval_ms.max(5) as f64) / 1000.0;
        let link_timeout_s = self.link_timeout.as_secs_f64();

        let start_epoch = link.preempt_signal().epoch();
        let start_halt = link.halt_count();
        let start_s = self.clock.monotonic();
        let mut last_poll_s = start_s;
        let mut last_rx_s = start_s;

        let mut in_flight: VecDeque<(usize, f64, JobCursor)> = VecDeque::new();
        let mut in_flight_bytes: usize = 0;
        let mut in_flight_ms: f64 = 0.0;
        let mut next_idx: usize = 0;
        let mut completed_lines: usize = 0;
        let mut last_cursor: Option<JobCursor> = None;

        while next_idx < total_lines || !in_flight.is_empty() {
            if link.preempt_signal().is_preempted(start_epoch) || !link.can_resend(start_halt) {
                self.best_effort_halt(link, "stream_preempted");
                return Ok(StreamOutcome::Cancelled {
                    cursor: last_cursor,
                });
            }

            // Fill both character-counting RX window AND PlannerLookaheadCap duration window.
            while next_idx < total_lines {
                let line = active_lines[next_idx];
                let wire = format!("{}\n", line.text);
                let wire_len = wire.len();
                let line_ms = (line.dt_s * 1000.0).max(0.0);

                if wire_len > rx_cap {
                    self.best_effort_halt(link, "line_exceeds_rx_buffer");
                    return Err(HalError::Protocol(format!(
                        "G-code line {} ({wire_len} B) exceeds controller RX buffer ({rx_cap} B)",
                        next_idx
                    )));
                }
                if in_flight_bytes + wire_len > rx_cap {
                    break;
                }
                if !in_flight.is_empty() && in_flight_ms + line_ms > max_buf_ms {
                    break;
                }

                let cmd = match link.check_and_audit(wire.as_bytes()) {
                    Ok(c) => c,
                    Err(e) => {
                        self.best_effort_halt(link, "audit_refused");
                        return Err(e);
                    }
                };
                if forbid_emission && cmd.contains(Cmd::EMISSION) {
                    self.best_effort_halt(link, "unexpected_emission");
                    return Err(HalError::SafetyRefused(format!(
                        "line {next_idx} ('{}') attempted emission without token",
                        line.text
                    )));
                }

                match link.write_stream_preemptible(wire.as_bytes(), chunk_sz) {
                    Ok(_) => {
                        in_flight.push_back((wire_len, line_ms, line.cursor.clone()));
                        in_flight_bytes += wire_len;
                        in_flight_ms += line_ms;
                        next_idx += 1;
                    }
                    Err(HalError::Preempted) => {
                        self.best_effort_halt(link, "write_preempted");
                        return Ok(StreamOutcome::Cancelled {
                            cursor: last_cursor,
                        });
                    }
                    Err(e) => {
                        let link_lost = matches!(
                            e,
                            HalError::LinkDown(_) | HalError::Closed | HalError::Timeout
                        );
                        self.best_effort_halt(link, "write_error");
                        return Ok(StreamOutcome::Faulted(StreamFault {
                            reason: e.to_string(),
                            code: None,
                            cursor: last_cursor,
                            link_lost,
                        }));
                    }
                }
            }

            // Periodically query `?` for live position/laser/buffer telemetry.
            let now_s = self.clock.monotonic();
            if now_s - last_poll_s >= poll_interval_s {
                last_poll_s = now_s;
                match self.send_checked_rt(link, RT_STATUS_QUERY) {
                    Ok(()) => {}
                    Err(HalError::Preempted) => {
                        self.best_effort_halt(link, "poll_preempted");
                        return Ok(StreamOutcome::Cancelled {
                            cursor: last_cursor,
                        });
                    }
                    Err(e) => {
                        let link_lost = matches!(e, HalError::LinkDown(_) | HalError::Closed);
                        self.best_effort_halt(link, "poll_error");
                        return Ok(StreamOutcome::Faulted(StreamFault {
                            reason: e.to_string(),
                            code: None,
                            cursor: last_cursor,
                            link_lost,
                        }));
                    }
                }
            }

            // Drain incoming response line(s).
            match self.read_line_slice(link, self.poll_slice) {
                Ok(Some(resp_line)) => {
                    last_rx_s = self.clock.monotonic();
                    match parse_response_line(&resp_line) {
                        GrblResponse::Ok => {
                            if let Some((wire_len, line_ms, cur)) = in_flight.pop_front() {
                                in_flight_bytes = in_flight_bytes.saturating_sub(wire_len);
                                in_flight_ms = (in_flight_ms - line_ms).max(0.0);
                                last_cursor = Some(cur.clone());
                                completed_lines += 1;
                                let progress = (completed_lines as f64) / (total_lines as f64);
                                on_update(StreamUpdate {
                                    progress,
                                    cursor: Some(cur),
                                    elapsed_s: (last_rx_s - start_s).max(0.0),
                                    buffer: BufferTelemetry {
                                        used_ms: Some(in_flight_ms),
                                        capacity_ms: Some(max_buf_ms),
                                        rx_bytes_used: Some(in_flight_bytes),
                                        rx_bytes_capacity: Some(rx_cap),
                                        queued_blocks: Some(in_flight.len()),
                                        underrun_count: 0,
                                    },
                                    emitting: self.last_telemetry.emitting,
                                    message: None,
                                });
                            }
                        }
                        GrblResponse::Error(code) => {
                            let reason = format!("error:{code}: {}", error_description(code));
                            self.best_effort_halt(link, &reason);
                            return Ok(StreamOutcome::Faulted(StreamFault {
                                reason,
                                code: Some(code),
                                cursor: last_cursor,
                                link_lost: false,
                            }));
                        }
                        GrblResponse::Alarm(code) => {
                            let entry = self.record_alarm(code);
                            let reason = format!("ALARM:{code}: {}", entry.text);
                            self.best_effort_halt(link, &reason);
                            return Ok(StreamOutcome::Faulted(StreamFault {
                                reason,
                                code: Some(code),
                                cursor: last_cursor,
                                link_lost: false,
                            }));
                        }
                        GrblResponse::Status(st) => {
                            self.update_telemetry_from_status(&st);
                            let progress = (completed_lines as f64) / (total_lines as f64);
                            on_update(StreamUpdate {
                                progress,
                                cursor: last_cursor.clone(),
                                elapsed_s: (last_rx_s - start_s).max(0.0),
                                buffer: BufferTelemetry {
                                    used_ms: Some(in_flight_ms),
                                    capacity_ms: Some(max_buf_ms),
                                    rx_bytes_used: Some(in_flight_bytes),
                                    rx_bytes_capacity: Some(rx_cap),
                                    queued_blocks: Some(in_flight.len()),
                                    underrun_count: 0,
                                },
                                emitting: self.last_telemetry.emitting,
                                message: None,
                            });
                            if matches!(st.state, GrblState::Hold(_)) {
                                self.best_effort_laser_off(link);
                                return Ok(StreamOutcome::Paused {
                                    cursor: last_cursor.unwrap_or_default(),
                                });
                            }
                        }
                        GrblResponse::Message(msg) => {
                            let progress = (completed_lines as f64) / (total_lines as f64);
                            on_update(StreamUpdate {
                                progress,
                                cursor: last_cursor.clone(),
                                elapsed_s: (last_rx_s - start_s).max(0.0),
                                buffer: BufferTelemetry {
                                    used_ms: Some(in_flight_ms),
                                    capacity_ms: Some(max_buf_ms),
                                    rx_bytes_used: Some(in_flight_bytes),
                                    rx_bytes_capacity: Some(rx_cap),
                                    queued_blocks: Some(in_flight.len()),
                                    underrun_count: 0,
                                },
                                emitting: self.last_telemetry.emitting,
                                message: Some(msg),
                            });
                        }
                        _ => {}
                    }
                }
                Ok(None) => {
                    if self.clock.monotonic() - last_rx_s > (link_timeout_s * 4.0).max(2.0) {
                        self.best_effort_halt(link, "stream_response_timeout");
                        return Ok(StreamOutcome::Faulted(StreamFault {
                            reason: "timed out waiting for grblHAL ok/status response".to_string(),
                            code: None,
                            cursor: last_cursor,
                            link_lost: true,
                        }));
                    }
                }
                Err(e) => {
                    let link_lost = matches!(e, HalError::LinkDown(_) | HalError::Closed);
                    self.best_effort_halt(link, "read_error");
                    return Ok(StreamOutcome::Faulted(StreamFault {
                        reason: e.to_string(),
                        code: None,
                        cursor: last_cursor,
                        link_lost,
                    }));
                }
            }
        }

        // Wait for any remaining lookahead blocks in the controller planner to finish
        // while staying responsive to preemption, Hold, Alarm, and link loss.
        let mut last_drain_rx_s = self.clock.monotonic();
        loop {
            if link.preempt_signal().is_preempted(start_epoch) || !link.can_resend(start_halt) {
                self.best_effort_halt(link, "drain_preempted");
                return Ok(StreamOutcome::Cancelled {
                    cursor: last_cursor,
                });
            }
            match self.send_checked_rt(link, RT_STATUS_QUERY) {
                Ok(()) => {}
                Err(HalError::Preempted) => {
                    self.best_effort_halt(link, "drain_poll_preempted");
                    return Ok(StreamOutcome::Cancelled {
                        cursor: last_cursor,
                    });
                }
                Err(e) => {
                    let link_lost = matches!(e, HalError::LinkDown(_) | HalError::Closed);
                    self.best_effort_halt(link, "drain_poll_error");
                    return Ok(StreamOutcome::Faulted(StreamFault {
                        reason: e.to_string(),
                        code: None,
                        cursor: last_cursor,
                        link_lost,
                    }));
                }
            }
            match self.wait_for_status(link, self.link_timeout) {
                Ok(st) => {
                    last_drain_rx_s = self.clock.monotonic();
                    self.update_telemetry_from_status(&st);
                    match st.state {
                        GrblState::Run | GrblState::Jog | GrblState::Home => {
                            self.clock.sleep(poll_interval_s.min(0.02));
                        }
                        GrblState::Hold(_) => {
                            self.best_effort_laser_off(link);
                            return Ok(StreamOutcome::Paused {
                                cursor: last_cursor.unwrap_or_default(),
                            });
                        }
                        GrblState::Alarm | GrblState::Door(_) => {
                            let reason = format!(
                                "controller entered {} during stream drain",
                                st.state.format_grbl()
                            );
                            self.best_effort_halt(link, &reason);
                            return Ok(StreamOutcome::Faulted(StreamFault {
                                reason,
                                code: self.alarms.last().map(|a| a.code),
                                cursor: last_cursor,
                                link_lost: false,
                            }));
                        }
                        _ => break,
                    }
                }
                Err(HalError::Timeout) => {
                    if self.clock.monotonic() - last_drain_rx_s > (link_timeout_s * 4.0).max(2.0) {
                        self.best_effort_halt(link, "drain_timeout");
                        return Ok(StreamOutcome::Faulted(StreamFault {
                            reason: "timed out waiting for grblHAL planner to go Idle".to_string(),
                            code: None,
                            cursor: last_cursor,
                            link_lost: true,
                        }));
                    }
                }
                Err(e) => {
                    let link_lost = matches!(e, HalError::LinkDown(_) | HalError::Closed);
                    self.best_effort_halt(link, "drain_error");
                    return Ok(StreamOutcome::Faulted(StreamFault {
                        reason: e.to_string(),
                        code: None,
                        cursor: last_cursor,
                        link_lost,
                    }));
                }
            }
        }

        // Always enforce laser-off at normal stream completion.
        self.best_effort_laser_off(link);
        let final_elapsed = (self.clock.monotonic() - start_s).max(0.0);
        on_update(StreamUpdate {
            progress: 1.0,
            cursor: last_cursor,
            elapsed_s: final_elapsed,
            buffer: BufferTelemetry {
                used_ms: Some(0.0),
                capacity_ms: Some(max_buf_ms),
                rx_bytes_used: Some(0),
                rx_bytes_capacity: Some(rx_cap),
                queued_blocks: Some(0),
                underrun_count: 0,
            },
            emitting: false,
            message: Some("completed".to_string()),
        });
        Ok(StreamOutcome::Completed)
    }

    fn clear_alarms(&mut self, link: &mut dyn GuardedLink) -> Result<(), HalError> {
        self.send_checked_line(link, "$X")?;
        self.wait_for_ok(link, self.link_timeout)?;
        self.alarms.clear();
        self.last_telemetry.alarms.clear();
        if self.last_telemetry.mode == MachineMode::Alarm {
            self.last_telemetry.mode = MachineMode::Idle;
        }
        Ok(())
    }

    fn diagnostic_sections(&mut self, _link: &mut dyn GuardedLink) -> Vec<DiagSection> {
        let mut controller_rows = vec![
            (
                "Endpoint".to_string(),
                self.profile.endpoint.display_uri(),
                "info".to_string(),
            ),
            (
                "Handshaked".to_string(),
                if self.handshaked { "yes" } else { "no" }.to_string(),
                if self.handshaked { "ok" } else { "pending" }.to_string(),
            ),
            (
                "RX Buffer (bytes)".to_string(),
                self.rx_buffer_bytes.to_string(),
                "character_counting".to_string(),
            ),
            (
                "Max S Value ($30)".to_string(),
                fmt_s(self.max_s_value),
                "pwm".to_string(),
            ),
            (
                "Laser Mode ($32)".to_string(),
                self.settings
                    .get(&32)
                    .map(|v| {
                        if *v >= 0.5 {
                            "1 (enabled)"
                        } else {
                            "0 (disabled)"
                        }
                    })
                    .unwrap_or("unknown")
                    .to_string(),
                if self.settings.get(&32).copied().unwrap_or(0.0) >= 0.5 {
                    "ok"
                } else {
                    "warn"
                }
                .to_string(),
            ),
        ];
        if self.dry_run_only {
            controller_rows.push((
                "Dry-Run Only".to_string(),
                "true".to_string(),
                "policy".to_string(),
            ));
        }

        let mut limit_rows = Vec::new();
        for (axis, id) in [("X", 130u32), ("Y", 131), ("Z", 132)] {
            let val = self
                .settings
                .get(&id)
                .map(|v| format!("{v:.3} mm"))
                .unwrap_or_else(|| "unset".to_string());
            limit_rows.push((
                format!("${id} ({axis} max travel)"),
                val,
                "soft_limit".to_string(),
            ));
        }

        let mut status_rows = Vec::new();
        if let Some(st) = &self.last_status {
            let pos = st.machine_pos();
            status_rows.push((
                "State".to_string(),
                st.state.format_grbl(),
                "live".to_string(),
            ));
            status_rows.push((
                "MPos (mm)".to_string(),
                format!("{:.3}, {:.3}, {:.3}", pos[0], pos[1], pos[2]),
                "mm".to_string(),
            ));
            status_rows.push((
                "Feed / S".to_string(),
                format!(
                    "{:.0} mm/min / S{:.0}",
                    st.feed_mm_min.unwrap_or(0.0),
                    st.spindle_s.unwrap_or(0.0)
                ),
                "FS".to_string(),
            ));
            status_rows.push((
                "Buffer Avail".to_string(),
                format!(
                    "{} blocks / {} B RX",
                    st.planner_blocks_avail.unwrap_or(0),
                    st.rx_bytes_avail.unwrap_or(0)
                ),
                "Bf".to_string(),
            ));
            if !st.pins.is_empty() {
                status_rows.push(("Active Pins".to_string(), st.pins.clone(), "Pn".to_string()));
            }
        } else {
            status_rows.push((
                "State".to_string(),
                "no report yet".to_string(),
                "idle".to_string(),
            ));
        }

        let alarm_rows = if self.alarms.is_empty() {
            vec![(
                "Active Alarms".to_string(),
                "none".to_string(),
                "ok".to_string(),
            )]
        } else {
            self.alarms
                .iter()
                .map(|a| (format!("ALARM:{}", a.code), a.text.clone(), a.kind.clone()))
                .collect()
        };

        vec![
            DiagSection {
                id: "grblhal_controller".to_string(),
                title: "grblHAL Controller".to_string(),
                rows: controller_rows,
            },
            DiagSection {
                id: "grblhal_limits".to_string(),
                title: "Soft Travel Limits".to_string(),
                rows: limit_rows,
            },
            DiagSection {
                id: "grblhal_status".to_string(),
                title: "Real-Time Status".to_string(),
                rows: status_rows,
            },
            DiagSection {
                id: "grblhal_alarms".to_string(),
                title: "Alarms".to_string(),
                rows: alarm_rows,
            },
        ]
    }

    fn close(&mut self) {
        if let Some(sim) = self.background_sim.take() {
            sim.stop();
        }
    }
}

impl Drop for GrblHalSession {
    fn drop(&mut self) {
        self.close();
    }
}
