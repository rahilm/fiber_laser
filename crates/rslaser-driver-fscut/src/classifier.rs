//! Fail-closed MCC100 outgoing-command classifier implementing `DriverCommandClassifier`.

use rslaser_hal::{Cmd, DriverCommandClassifier};
use rslaser_machine::classify_request;
use rslaser_protocol::enums::{Func, Op, SysCmd};
use rslaser_protocol::frames::{self as F};

/// Convert a slice of guarded 1-based output port numbers (`1..=26`) into a bitmask.
pub fn guarded_mask_from_slice(guarded_outputs: &[u32]) -> u32 {
    let mut mask = 0u32;
    for &port in guarded_outputs {
        if (1..=F::N_OUTPUTS as u32).contains(&port) {
            mask |= 1u32 << (port - 1);
        }
    }
    mask
}

/// Fail-closed classifier for raw MCC100 UDP/TCP request frames.
#[derive(Debug, Default, Clone, Copy)]
pub struct FscutClassifier;

impl FscutClassifier {
    pub const fn new() -> Self {
        Self
    }

    /// Return `true` iff `raw_cmd` is strictly a write toggling the dedicated heartbeat output.
    pub fn is_heartbeat_packet(&self, raw_cmd: &[u8], heartbeat_output: u8) -> bool {
        if !(1..=F::N_OUTPUTS).contains(&heartbeat_output) {
            return false;
        }
        let Ok(req) = F::decode_request(raw_cmd) else {
            return false;
        };
        if req.func != Func::Write as u8 || req.addr != F::REG_MAILBOX {
            return false;
        }
        if req.values.len() < 4 || req.values[0] != Op::Sys as u32 {
            return false;
        }
        let sub = req.values[1];
        if sub != SysCmd::Outputs as u32 && sub != SysCmd::OutputsExt as u32 {
            return false;
        }
        let mask_ports = F::ports_of_sub_mask(sub, (req.values[2] & 0xFFFF) as u16);
        mask_ports == (1u32 << (heartbeat_output - 1))
    }
}

impl DriverCommandClassifier for FscutClassifier {
    fn driver_kind(&self) -> &str {
        "fscut"
    }

    fn classify_raw(&self, raw_cmd: &[u8], guarded_outputs: &[u32]) -> Cmd {
        let Ok(req) = F::decode_request(raw_cmd) else {
            return Cmd::fail_closed();
        };
        let mask = guarded_mask_from_slice(guarded_outputs);
        classify_request(&req, mask)
    }

    fn describe_raw(&self, raw_cmd: &[u8]) -> String {
        match F::decode_request(raw_cmd) {
            Ok(req) => format!(
                "fscut func=0x{:02X} addr={} count={} tid={}",
                req.func, req.addr, req.count, req.tid
            ),
            Err(_) => format!("fscut malformed frame ({} bytes)", raw_cmd.len()),
        }
    }
}
