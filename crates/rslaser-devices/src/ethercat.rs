//! EtherCAT / extension card bridge (`EtherCatBridge` slave 2) and `EcSimulator`.
//! Mirrors `rebuild/rslaser/devices/ethercat.py`.

use crate::codecs::EXT_CARD_MODBUS;
use crate::modbus_rtu::{DeviceError, RtuClient, RtuSimulator};
use crate::transport::{NetTransport, Transport};
use parking_lot::Mutex;
use std::sync::Arc;

pub const REG_MAILBOX: u16 = 101;
pub const REG_STATUS: u16 = 1000;
pub const N_STATUS: u16 = 15;
pub const REG_PROPS: u16 = 2000;
pub const HIGH_OFFSET: u16 = 50000;

pub const CMD_STOP: i64 = 1;
pub const CMD_HOME: i64 = 2;
pub const CMD_JOG: i64 = 4;
pub const CMD_7: i64 = 7;
pub const REG_CONTROL: u16 = 100;
pub const REG_PWM_FREQ: u16 = 104;
pub const REG_PWM_DUTY: u16 = 105;

pub struct EtherCatBridge {
    pub high: bool,
    pub rtu: RtuClient,
}

impl EtherCatBridge {
    pub fn new(transport: Arc<dyn Transport>, high: bool) -> Self {
        Self {
            high,
            rtu: RtuClient::new(transport, EXT_CARD_MODBUS, "EC", if high { 0 } else { 500 }),
        }
    }

    pub fn connect(host: &str, port: u16, access: &str, timeout_ms: u32, high: bool) -> Self {
        Self::new(
            Arc::new(NetTransport::new(host, port, access, timeout_ms, 3, 1, 10)),
            high,
        )
    }

    pub fn close(&self) {
        self.rtu.close();
    }

    pub fn addr(&self, a: u16) -> u16 {
        if self.high { a + HIGH_OFFSET } else { a }
    }

    pub fn write_reg(&self, addr: u16, value: i64) -> Result<(), DeviceError> {
        self.rtu.write_u32(self.addr(addr), &[value])
    }

    pub fn write_regs(&self, addr: u16, values: &[i64]) -> Result<(), DeviceError> {
        self.rtu.write_u32(self.addr(addr), values)
    }

    pub fn read_regs(&self, addr: u16, n: u16) -> Result<Vec<i64>, DeviceError> {
        self.rtu.read_u32(self.addr(addr), n, true)
    }

    pub fn jog(&self, speed: f64, length: f64) -> Result<(), DeviceError> {
        if speed <= 0.0 {
            return Ok(());
        }
        self.write_regs(
            REG_MAILBOX,
            &[
                CMD_JOG,
                (speed * 1000.0).round_ties_even() as i64,
                (length * 1000.0).round_ties_even() as i64,
            ],
        )
    }

    pub fn pulse_jog(&self, speed: i64, length: i64) -> Result<(), DeviceError> {
        if speed <= 0 {
            return Ok(());
        }
        self.write_regs(REG_MAILBOX, &[CMD_JOG, speed, length])
    }

    pub fn stop(&self) -> Result<(), DeviceError> {
        self.write_reg(REG_MAILBOX, CMD_STOP)
    }

    pub fn home(&self, positive: bool) -> Result<(), DeviceError> {
        self.write_regs(REG_MAILBOX, &[CMD_HOME, i64::from(positive)])
    }

    pub fn set_pwm(&self, frequency: i64, duty: i64) -> Result<(), DeviceError> {
        self.write_reg(REG_PWM_FREQ, frequency)?;
        self.write_reg(REG_PWM_DUTY, duty)
    }

    pub fn save(&self) -> Result<(), DeviceError> {
        self.write_reg(REG_CONTROL, 9999)
    }

    pub fn read_status(&self) -> Result<Vec<i64>, DeviceError> {
        self.read_regs(REG_STATUS, N_STATUS)
    }

    pub fn position(&self) -> Result<f64, DeviceError> {
        Ok(self.read_status()?[7] as f64 * 0.001)
    }

    pub fn read_props(&self, n: u16) -> Result<Vec<i64>, DeviceError> {
        self.read_regs(REG_PROPS, n)
    }
}

#[derive(Clone)]
pub struct EcSimulator {
    pub rtu: RtuSimulator,
    pub base: u16,
    state: Arc<Mutex<(i64, Vec<Vec<i64>>)>>,
}

impl EcSimulator {
    pub fn new(high: bool) -> Self {
        let base = if high { HIGH_OFFSET } else { 0 };
        let rtu = RtuSimulator::new(2, None, None);
        let state = Arc::new(Mutex::new((0i64, Vec::new())));
        let rtu_c = rtu.clone();
        let st_c = Arc::clone(&state);
        rtu.set_on_write(Some(Arc::new(move |addr, words| {
            if addr != base + REG_MAILBOX {
                return;
            }
            let vals = crate::codecs::join_u32(words, true);
            let mut st = st_c.lock();
            st.1.push(vals.clone());
            if let Some(&cmd) = vals.first() {
                if cmd == CMD_JOG && vals.len() >= 3 {
                    st.0 += vals[2];
                } else if cmd == CMD_HOME {
                    st.0 = 0;
                }
            }
            rtu_c.set_u32(base + REG_STATUS + 14, st.0);
        })));
        Self { rtu, base, state }
    }

    pub fn position(&self) -> i64 {
        self.state.lock().0
    }

    pub fn commands(&self) -> Vec<Vec<i64>> {
        self.state.lock().1.clone()
    }
}
