//! FSCUT / MCC100 `JobBackendCompiler` preserving 0-ULP wire parity with `rslaser-cam-nc`.

use crate::classifier::guarded_mask_from_slice;
use rslaser_cam_nc::cam::CamParams;
use rslaser_cam_nc::nc::{CompiledJob, Machine, ProcessConfig, compile_job};
use rslaser_hal::{
    ArtifactMetadata, CanonicalJobIr, CompiledArtifact, EmissionAudit, HalError,
    JobBackendCompiler, MachineProfile, PreviewPoint,
};
use rslaser_machine::{classify_fifo_items, job_extent_mm};
use rslaser_protocol::enums::{Op, SysCmd};
use rslaser_protocol::frames as F;
use rslaser_toolpath::MotionItem;
use serde::{Deserialize, Serialize};

/// Driver-native compiled artifact payload for the MCC100 step FIFO.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FscutWirePayload {
    pub frames: Vec<Vec<u32>>,
    pub period_ms: f64,
    pub ppm: f64,
    pub starts: Vec<usize>,
    pub start_mm: [f64; 3],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_compiled: Option<CompiledJob>,
}

/// Compiler lowering [`CanonicalJobIr`] into [`FscutWirePayload`].
#[derive(Debug, Default, Clone, Copy)]
pub struct FscutCompiler;

impl FscutCompiler {
    pub const fn new() -> Self {
        Self
    }

    fn machine_from_profile(profile: &MachineProfile) -> Machine {
        let ppm = profile
            .driver_params
            .get("pulses_per_mm")
            .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
            .unwrap_or(100.0);
        let period_ms = profile
            .driver_params
            .get("period_ms")
            .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
            .unwrap_or(1.0);
        Machine {
            pulses_per_mm_x: ppm,
            pulses_per_mm_y: ppm,
            max_step: 127,
            period_ms,
            smooth: true,
            work_width_mm: profile.work_area_mm[0],
            work_height_mm: profile.work_area_mm[1],
        }
    }

    fn lower_plan_to_wire(ir: &CanonicalJobIr, machine: &Machine) -> FscutWirePayload {
        let ppm = machine.pulses_per_mm_x.max(1.0);
        let mut frames: Vec<Vec<u32>> = Vec::new();
        let mut starts: Vec<usize> = Vec::new();
        let mut cur_x = (ir.start_mm[0] * ppm).round_ties_even() as i64;
        let mut cur_y = (ir.start_mm[1] * ppm).round_ties_even() as i64;
        let dry_run = !ir.run_mode.emits_by_intent();

        let push_linear = |frames: &mut Vec<Vec<u32>>,
                           cur_x: &mut i64,
                           cur_y: &mut i64,
                           tx_mm: f64,
                           ty_mm: f64,
                           freq: u16,
                           duty: u8,
                           power: u16| {
            let tx = (tx_mm * ppm).round_ties_even() as i64;
            let ty = (ty_mm * ppm).round_ties_even() as i64;
            let mut rx = tx - *cur_x;
            let mut ry = ty - *cur_y;
            while rx != 0 || ry != 0 {
                let dx = rx.clamp(-127, 127) as i8;
                let dy = ry.clamp(-127, 127) as i8;
                let d = if dry_run { 0 } else { duty };
                let p = if dry_run { 0 } else { power };
                if let Ok(item) = F::encode_step(dx, dy, freq, d, p) {
                    frames.push(item);
                }
                rx -= dx as i64;
                ry -= dy as i64;
                *cur_x += dx as i64;
                *cur_y += dy as i64;
            }
        };

        let mut laser_duty: u8 = 0;
        let mut laser_freq: u16 = 5000;
        let mut laser_power: u16 = 0;
        for item in &ir.plan.items {
            match item {
                MotionItem::Rapid(r) => {
                    push_linear(
                        &mut frames,
                        &mut cur_x,
                        &mut cur_y,
                        r.end.x,
                        r.end.y,
                        laser_freq,
                        0,
                        0,
                    );
                }
                MotionItem::CutMove(m) => {
                    let d = if m.laser && !dry_run {
                        laser_duty.max(100)
                    } else {
                        0
                    };
                    let p = if m.laser && !dry_run {
                        laser_power.max(1000)
                    } else {
                        0
                    };
                    push_linear(
                        &mut frames,
                        &mut cur_x,
                        &mut cur_y,
                        m.end.x,
                        m.end.y,
                        laser_freq,
                        d,
                        p,
                    );
                }
                MotionItem::CutArc(a) => {
                    push_linear(
                        &mut frames,
                        &mut cur_x,
                        &mut cur_y,
                        a.end.x,
                        a.end.y,
                        laser_freq,
                        if a.laser && !dry_run {
                            laser_duty.max(100)
                        } else {
                            0
                        },
                        if a.laser && !dry_run {
                            laser_power.max(1000)
                        } else {
                            0
                        },
                    );
                }
                MotionItem::LaserOn(lo) => {
                    if let Some(lp) = ir.layers.get(&lo.layer) {
                        laser_duty = (lp.duty_pct.round_ties_even() as i32).clamp(0, 100) as u8;
                        laser_freq =
                            (lp.frequency_hz.round_ties_even() as i32).clamp(1, 65535) as u16;
                        laser_power = (lp.power_pct.round_ties_even() as i32).clamp(0, 1000) as u16;
                    } else {
                        laser_duty = 100;
                        laser_freq = 5000;
                        laser_power = 1000;
                    }
                }
                MotionItem::Io(io) => {
                    let port = io.port as u32;
                    if port >= 1 && port <= F::N_OUTPUTS as u32 {
                        let bit_mask = 1u32 << (port - 1);
                        let val_mask = if io.value && !dry_run { bit_mask } else { 0 };
                        for (sub, m16) in F::sub_masks_of_ports(bit_mask) {
                            let v16 = if val_mask != 0 { m16 } else { 0 };
                            frames.push(F::sys_item(sub, &[m16 as u32, v16 as u32]));
                        }
                    }
                }
                MotionItem::Delay(d) => {
                    let ms = (d.seconds * 1000.0).round_ties_even().max(0.0) as u32;
                    if ms > 0 {
                        frames.push(F::wait_ms(ms, ms.saturating_add(3000)));
                    }
                }
                _ => {}
            }
        }

        starts.push(frames.len());
        frames.push(F::encode_end());

        FscutWirePayload {
            frames,
            period_ms: machine.period_ms,
            ppm,
            starts,
            start_mm: ir.start_mm,
            raw_compiled: None,
        }
    }
}

/// Pure-Rust deterministic SHA-256 hex digest (zero extra crate dependencies).
fn sha256_wire_hex(frames: &[Vec<u32>]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut msg = Vec::with_capacity(frames.len() * 12);
    for f in frames {
        msg.extend_from_slice(&(f.len() as u32).to_le_bytes());
        for &w in f {
            msg.extend_from_slice(&w.to_le_bytes());
        }
    }
    let bit_len = (msg.len() as u64) * 8;
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }
    let mut hex = String::with_capacity(64);
    for word in h {
        use std::fmt::Write as _;
        let _ = write!(hex, "{word:08x}");
    }
    hex
}

fn wire_extent(payload: &FscutWirePayload) -> ([f64; 3], [f64; 3]) {
    let start_pulses = (
        (payload.start_mm[0] * payload.ppm).round_ties_even() as i64,
        (payload.start_mm[1] * payload.ppm).round_ties_even() as i64,
    );
    match job_extent_mm(&payload.frames, start_pulses, payload.ppm, payload.ppm) {
        Some((x0, y0, x1, y1)) => ([x0, y0, payload.start_mm[2]], [x1, y1, payload.start_mm[2]]),
        None => (payload.start_mm, payload.start_mm),
    }
}

impl JobBackendCompiler for FscutCompiler {
    fn driver_kind(&self) -> &str {
        "fscut"
    }

    fn compile(
        &self,
        ir: &CanonicalJobIr,
        profile: &MachineProfile,
    ) -> Result<CompiledArtifact, HalError> {
        let machine = Self::machine_from_profile(profile);
        let dry_run = !ir.run_mode.emits_by_intent();

        let (payload, est_s, cut_mm, rapid_mm) = if let Some(doc) = &ir.document {
            let compiled = compile_job(
                doc,
                &CamParams::default(),
                &machine,
                &ProcessConfig::default(),
                dry_run,
            )
            .map_err(|e| HalError::Protocol(format!("rslaser-cam-nc compile failed: {e}")))?;
            let est_s = compiled.estimate_total_s;
            let cut_mm = compiled.laser_on_length_mm;
            let rapid_mm = compiled.rapid_length_mm;
            let payload = FscutWirePayload {
                frames: compiled.wire.clone(),
                period_ms: machine.period_ms,
                ppm: machine.pulses_per_mm_x,
                starts: compiled.starts.clone(),
                start_mm: ir.start_mm,
                raw_compiled: Some(compiled),
            };
            (payload, est_s, cut_mm, rapid_mm)
        } else {
            let payload = Self::lower_plan_to_wire(ir, &machine);
            let step_count = payload
                .frames
                .iter()
                .filter(|w| !w.is_empty() && (w[0] & 0xFFFF) as u16 == Op::Step as u16)
                .count();
            let est_s = step_count as f64 * (payload.period_ms * 0.001);
            (payload, est_s, 0.0, 0.0)
        };

        let (extent_min_mm, extent_max_mm) = wire_extent(&payload);
        let byte_len: usize = payload.frames.iter().map(|f| f.len() * 4).sum();
        let sha256_hex = sha256_wire_hex(&payload.frames);

        let meta = ArtifactMetadata {
            driver_kind: "fscut".to_string(),
            run_mode: ir.run_mode,
            estimated_duration_s: est_s,
            total_cut_mm: cut_mm,
            total_rapid_mm: rapid_mm,
            item_count: payload.frames.len(),
            byte_len,
            extent_min_mm,
            extent_max_mm,
            sha256_hex,
            extra: Default::default(),
        };
        Ok(CompiledArtifact::new(meta, payload))
    }

    fn audit_emission(
        &self,
        artifact: &CompiledArtifact,
        guarded_outputs: &[u32],
    ) -> Result<EmissionAudit, HalError> {
        let Some(payload) = artifact.downcast_ref::<FscutWirePayload>() else {
            return Err(HalError::ArtifactTypeMismatch {
                expected: std::any::type_name::<FscutWirePayload>(),
                actual: artifact.type_name(),
            });
        };
        let guarded = guarded_mask_from_slice(guarded_outputs);
        let mut audit = EmissionAudit::non_emitting();
        let mut batch = Vec::with_capacity(256);

        for w in &payload.frames {
            let Some(&hdr) = w.first() else {
                // Empty/malformed frame -> fail closed.
                audit.emits = true;
                audit.reasons.push("malformed empty FIFO frame".to_string());
                continue;
            };
            let op = (hdr & 0xFFFF) as u16;
            let params = &w[1..];
            if op == Op::Step as u16
                && let Ok((_dx, _dy, _freq, duty, power)) = F::decode_step(params)
                && duty != 0
            {
                audit.emits = true;
                audit.has_laser_on = true;
                audit.max_power_pct = audit.max_power_pct.max(power as f64);
                if audit.reasons.is_empty() {
                    audit
                        .reasons
                        .push("op 3000 step carries non-zero duty".to_string());
                }
            } else if op == Op::Sys as u16 && !params.is_empty() {
                let sub = params[0];
                if (sub == SysCmd::Outputs as u32 || sub == SysCmd::OutputsExt as u32)
                    && params.len() >= 3
                {
                    let on = F::ports_of_sub_mask(sub, (params[1] & params[2]) as u16);
                    let hit = on & guarded;
                    if hit != 0 {
                        audit.emits = true;
                        for port in 1..=F::N_OUTPUTS as u32 {
                            if (hit & (1u32 << (port - 1))) != 0
                                && !audit.guarded_outputs_hit.contains(&port)
                            {
                                audit.guarded_outputs_hit.push(port);
                            }
                        }
                    }
                }
            }
            batch.push((op, params.to_vec()));
            if batch.len() >= 256 {
                if classify_fifo_items(&batch, guarded).contains(rslaser_hal::Cmd::EMISSION) {
                    audit.emits = true;
                }
                batch.clear();
            }
        }
        if !batch.is_empty()
            && classify_fifo_items(&batch, guarded).contains(rslaser_hal::Cmd::EMISSION)
        {
            audit.emits = true;
        }
        if audit.emits && audit.reasons.is_empty() {
            audit
                .reasons
                .push("compiled wire contains EMISSION-class command".to_string());
        }
        Ok(audit)
    }

    fn compiled_extent_mm(
        &self,
        artifact: &CompiledArtifact,
    ) -> Result<([f64; 3], [f64; 3]), HalError> {
        let Some(payload) = artifact.downcast_ref::<FscutWirePayload>() else {
            return Err(HalError::ArtifactTypeMismatch {
                expected: std::any::type_name::<FscutWirePayload>(),
                actual: artifact.type_name(),
            });
        };
        Ok(wire_extent(payload))
    }

    fn timeline_samples(
        &self,
        artifact: &CompiledArtifact,
        max_samples: usize,
    ) -> Vec<PreviewPoint> {
        let Some(payload) = artifact.downcast_ref::<FscutWirePayload>() else {
            return Vec::new();
        };
        if max_samples == 0 || payload.ppm <= 0.0 {
            return Vec::new();
        }
        let mut raw = Vec::new();
        let mut t_s = 0.0;
        let mut x = (payload.start_mm[0] * payload.ppm).round_ties_even() as i64;
        let mut y = (payload.start_mm[1] * payload.ppm).round_ties_even() as i64;
        let mut sys_power = 0.0f64;
        let dt_s = payload.period_ms * 0.001;

        for w in &payload.frames {
            let Some(&hdr) = w.first() else { continue };
            let op = (hdr & 0xFFFF) as u16;
            let params = &w[1..];
            if op == Op::Step as u16 {
                if let Ok((dx, dy, _freq, duty, power)) = F::decode_step(params) {
                    x += dx as i64;
                    y += dy as i64;
                    t_s += dt_s;
                    let emitting = duty > 0;
                    raw.push(PreviewPoint {
                        t_s,
                        x_mm: x as f64 / payload.ppm,
                        y_mm: y as f64 / payload.ppm,
                        power_pct: if emitting {
                            (power as f64 / 10.0).clamp(0.0, 100.0)
                        } else {
                            sys_power
                        },
                        emitting,
                    });
                }
            } else if op == Op::Wait as u16 {
                if let Ok(F::DecodedWait::Time { ms, .. }) = F::decode_wait(params) {
                    t_s += ms as f64 * 0.001;
                }
            } else if op == Op::Sys as u16
                && params.len() >= 3
                && (params[0] == SysCmd::Pwm as u32 || params[0] == SysCmd::PwmBus as u32)
            {
                sys_power = (params[2] as f64 / 10.0).clamp(0.0, 100.0);
            }
        }

        if raw.len() <= max_samples {
            return raw;
        }
        let step = (raw.len() - 1) as f64 / (max_samples - 1).max(1) as f64;
        (0..max_samples)
            .map(|i| {
                let idx = ((i as f64 * step).round_ties_even() as usize).min(raw.len() - 1);
                raw[idx]
            })
            .collect()
    }
}
