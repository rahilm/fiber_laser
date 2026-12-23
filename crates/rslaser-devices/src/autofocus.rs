//! Autofocus head (`AutoFocus` slave 1, `CardAutoFocus`, and `AFSimulator`).
//! Mirrors `rebuild/rslaser/devices/autofocus.py`.

use crate::codecs::SERIAL_MODBUS;
use crate::follower::CardRegAccess;
use crate::modbus_rtu::{DeviceError, RtuClient, RtuSimulator};
use crate::transport::{NetTransport, Transport};
use rslaser_supervisor::ControllerError;
use std::sync::Arc;

pub const REG_STATUS: u16 = 1000;
pub const N_STATUS: u16 = 14;
pub const REG_PROPS: u16 = 2000;
pub const CARD_REG_STATUS: u32 = 13000;
pub const CARD_REG_PROPS: u32 = 13200;
pub const REG_COMMAND: u16 = 101;
pub const REG_CONTROL: u16 = 100;
pub const REG_ORIGIN: u16 = 2020;
pub const CMD_STOP: i64 = 1;
pub const CMD_HOME: i64 = 2;
pub const CMD_ABS: i64 = 3;
pub const CMD_MOVE: i64 = 4;
pub const CMD_5: i64 = 5;
pub const CONTROL_SAVE: i64 = 9999;
pub const CONTROL_HELLO: i64 = 8888;

pub struct AutoFocus {
    pub rtu: RtuClient,
}

impl AutoFocus {
    pub fn new(transport: Arc<dyn Transport>) -> Self {
        Self {
            rtu: RtuClient::new(transport, SERIAL_MODBUS, "AF", 0),
        }
    }

    pub fn connect(host: &str, port: u16, access: &str, timeout_ms: u32) -> Self {
        Self::new(Arc::new(NetTransport::new(
            host, port, access, timeout_ms, 3, 1, 10,
        )))
    }

    pub fn close(&self) {
        self.rtu.close();
    }

    pub fn read_reg(&self, addr: u16) -> Result<i64, DeviceError> {
        Ok(self.rtu.read_u32(addr, 1, true)?[0])
    }

    pub fn write_reg(&self, addr: u16, value: i64, retries: usize) -> Result<(), DeviceError> {
        let n = retries.max(1);
        for i in 0..n {
            match self.rtu.write_u32(addr, &[value]) {
                Ok(()) => return Ok(()),
                Err(e) if e.code == crate::modbus_rtu::ERR_MISMATCH && i + 1 < n => {
                    std::thread::sleep(std::time::Duration::from_millis(30));
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    pub fn read_status(&self) -> Result<Vec<i64>, DeviceError> {
        self.rtu.read_u32(REG_STATUS, N_STATUS, true)
    }

    pub fn read_props(&self, n: u16) -> Result<Vec<i64>, DeviceError> {
        self.rtu.read_u32(REG_PROPS, n, true)
    }

    pub fn stop(&self) -> Result<(), DeviceError> {
        self.write_reg(REG_COMMAND, CMD_STOP, 3)
    }

    pub fn home(&self) -> Result<(), DeviceError> {
        self.write_reg(REG_COMMAND, CMD_HOME, 3)
    }

    pub fn move_to(&self, position_mm: f64, speed: f64) -> Result<(), DeviceError> {
        self.rtu.write_u32(
            REG_COMMAND,
            &[
                CMD_MOVE,
                (position_mm * 1000.0).round_ties_even() as i64,
                (speed * 1000.0).round_ties_even() as i64,
            ],
        )
    }

    pub fn position_mm(&self) -> Result<f64, DeviceError> {
        Ok(self.read_status()?[7] as f64 * 0.001)
    }

    pub fn homed(&self) -> Result<bool, DeviceError> {
        Ok((self.read_status()?[5] as u32 & 0x8000_0000) != 0)
    }

    pub fn save(&self) -> Result<(), DeviceError> {
        self.write_reg(REG_CONTROL, CONTROL_SAVE, 3)
    }

    pub fn set_origin_offset(&self, value: i64) -> Result<(), DeviceError> {
        if !(-18000..=18000).contains(&value) {
            return Err(DeviceError::new("origin offset limited to 18000", 1));
        }
        self.write_reg(REG_ORIGIN, value, 3)?;
        self.write_reg(REG_CONTROL, CONTROL_SAVE, 3)?;
        self.write_reg(REG_CONTROL, CONTROL_HELLO, 3)
    }
}

pub struct CardAutoFocus<C: CardRegAccess> {
    pub card: C,
}

impl<C: CardRegAccess> CardAutoFocus<C> {
    pub fn new(card: C) -> Self {
        Self { card }
    }

    pub fn read_status(&self) -> Result<Vec<u32>, ControllerError> {
        self.card.read_regs(CARD_REG_STATUS, N_STATUS)
    }

    pub fn read_props(&self, n: u16) -> Result<Vec<u32>, ControllerError> {
        self.card.read_regs(CARD_REG_PROPS, n)
    }
}

#[derive(Clone)]
pub struct AFSimulator {
    pub rtu: RtuSimulator,
}

impl Default for AFSimulator {
    fn default() -> Self {
        Self::new()
    }
}

impl AFSimulator {
    pub fn new() -> Self {
        let rtu = RtuSimulator::new(1, None, None);
        let sim = Self { rtu };
        let rtu_c = sim.rtu.clone();
        sim.rtu.set_on_write(Some(Arc::new(move |addr, words| {
            if addr != REG_COMMAND {
                return;
            }
            let v = crate::codecs::join_u32(words, true);
            if let Some(&cmd) = v.first() {
                if cmd == CMD_MOVE && v.len() >= 2 {
                    rtu_c.set_u32(REG_STATUS + 2 * 7, v[1]);
                } else if cmd == CMD_HOME {
                    rtu_c.set_u32(REG_STATUS + 2 * 7, 0);
                    rtu_c.set_u32(REG_STATUS + 2 * 5, 0x8000_0000u32 as i64);
                }
            }
        })));
        sim
    }

    pub fn set_status(&self, i: u16, value: i64) {
        self.rtu.set_u32(REG_STATUS + 2 * i, value);
    }
}
