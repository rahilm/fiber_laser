//! MCC100 alarm words (`RO[6]`, `RO[7]`, per-axis status bits 0..5) and messages.
//! Mirrors `rebuild/rslaser/controller/alarms.py`.

use rslaser_machine::AlarmEntry;
use rslaser_protocol::enums::{AlarmWord1Bit, AlarmWord2Bit, AxisAlarmBit};
use rslaser_protocol::frames as F;
use rslaser_supervisor::McStatus;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const CODE_WORD1: u32 = 8000;
pub const CODE_AXIS: u32 = 8100;
pub const CODE_WORD2: u32 = 9000;

pub const AXIS_ALARM_MASK: u32 = 0x3F;
pub const DISARM_KINDS: &[&str] = &["estop", "servo"];

pub const DEFAULT_AXIS_NAMES: &[(usize, &str)] =
    &[(0, "X"), (1, "Y1"), (2, "Y2"), (3, "W"), (4, "Z")];

pub const AXIS_KEYS: [&str; 6] = [
    "EtherCATAxisErrorInfo_0",
    "EtherCATAxisErrorInfo_1",
    "EtherCATAxisErrorInfo_2",
    "EtherCATAxisErrorInfo_3",
    "EtherCATAxisErrorInfo_4",
    "EtherCATAxisErrorInfo_5",
];

pub const AXIS_TEXT: [&str; 6] = [
    "%s hard positive limit alarm",
    "%s hard negative limit alarm",
    "%s soft positive limit alarm",
    "%s soft negative limit alarm",
    "%s servo input alarm",
    "%s dual drive alarm",
];

pub const WORD2_KEYS: [&str; 8] = [
    "EtherCATErrorInfo_2_00",
    "EtherCATErrorInfo_2_01",
    "EtherCATErrorInfo_2_02",
    "EtherCATErrorInfo_2_03",
    "EtherCATErrorInfo_2_04",
    "EtherCATErrorInfo_2_05",
    "A250822_0",
    "A250822_1",
];

pub const WORD2_TEXT: [&str; 8] = [
    "Illegal command",
    "The interpolation data content length is abnormal",
    "Axis control command execution exception",
    "FTC order execution exception",
    "PLC command execution exception",
    "FIFO starvation",
    "Immediate instruction exception",
    "Overspeed",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Alarm {
    pub code: u32,
    pub key: String,
    pub text_en: String,
    pub axis: Option<usize>,
    pub kind: String,
}

impl Alarm {
    pub fn to_entry(&self, timestamp_s: f64) -> AlarmEntry {
        AlarmEntry {
            code: self.code,
            key: self.key.clone(),
            text: self.text_en.clone(),
            axis: self.axis,
            kind: self.kind.clone(),
            timestamp_s,
        }
    }
}

pub fn blocks_arming(alarms: &[Alarm]) -> Vec<Alarm> {
    alarms
        .iter()
        .filter(|a| DISARM_KINDS.contains(&a.kind.as_str()))
        .cloned()
        .collect()
}

pub fn decode(
    word1: u32,
    word2: u32,
    axis_status: &[u32],
    axis_names: Option<&BTreeMap<usize, String>>,
) -> Vec<Alarm> {
    let mut out = Vec::new();
    for b in 0..32usize {
        if ((word1 >> b) & 1) == 0 {
            continue;
        }
        if b <= 24 {
            let st = axis_status.get(b).copied().unwrap_or(0);
            for k in 0..6u32 {
                if ((st >> k) & 1) != 0 {
                    let nm = axis_names
                        .and_then(|m| m.get(&b).map(String::as_str))
                        .or_else(|| {
                            DEFAULT_AXIS_NAMES
                                .iter()
                                .find(|&&(idx, _)| idx == b)
                                .map(|&(_, s)| s)
                        })
                        .map(str::to_string)
                        .unwrap_or_else(|| format!("axis {b}"));
                    let kind = if k <= AxisAlarmBit::SoftNeg as u32 {
                        "limit"
                    } else if k == AxisAlarmBit::Servo as u32 {
                        "servo"
                    } else {
                        "axis"
                    };
                    out.push(Alarm {
                        code: CODE_AXIS + 32 * b as u32 + k,
                        key: AXIS_KEYS[k as usize].to_string(),
                        text_en: AXIS_TEXT[k as usize].replace("%s", &nm),
                        axis: Some(b),
                        kind: kind.to_string(),
                    });
                }
            }
        } else {
            let (key, text, kind) = match b as u32 {
                25 => ("EtherCATErrorInfo_1_25", "Bus Fault".to_string(), "card"),
                26 => ("EtherCATErrorInfo_1_26", "Output Fault".to_string(), "card"),
                x if x == AlarmWord1Bit::Servo as u32 => (
                    "EtherCATErrorInfo_1_29",
                    "Servo input alarm".to_string(),
                    "servo",
                ),
                x if x == AlarmWord1Bit::Estop as u32 => (
                    "EtherCATErrorInfo_1_30",
                    "Emergency stop alarm".to_string(),
                    "estop",
                ),
                _ => {
                    out.push(Alarm {
                        code: CODE_WORD1 + b as u32,
                        key: format!("EtherCATErrorInfo_1_{b:02}"),
                        text_en: format!("Card alarm 1.{b}"),
                        axis: None,
                        kind: "card".to_string(),
                    });
                    continue;
                }
            };
            out.push(Alarm {
                code: CODE_WORD1 + b as u32,
                key: key.to_string(),
                text_en: text,
                axis: None,
                kind: kind.to_string(),
            });
        }
    }
    for b in 0..8usize {
        if ((word2 >> b) & 1) != 0 {
            let kind = if b as u32 == AlarmWord2Bit::FifoStarvation as u32 {
                "fifo"
            } else if b as u32 == AlarmWord2Bit::Overspeed as u32 {
                "overspeed"
            } else {
                "card"
            };
            out.push(Alarm {
                code: CODE_WORD2 + b as u32,
                key: WORD2_KEYS[b].to_string(),
                text_en: WORD2_TEXT[b].to_string(),
                axis: None,
                kind: kind.to_string(),
            });
        }
    }
    out
}

pub fn from_status(st: &McStatus) -> Vec<Alarm> {
    let ax_st: Vec<u32> = st.axes.iter().map(|a| a.status()).collect();
    decode(
        st.ro.get(F::RO_ALARM1).copied().unwrap_or(0),
        st.ro.get(F::RO_ALARM2).copied().unwrap_or(0),
        &ax_st,
        None,
    )
}

pub fn diff(old: &[Alarm], new: &[Alarm]) -> (Vec<Alarm>, Vec<Alarm>) {
    let raised: Vec<Alarm> = new
        .iter()
        .filter(|a| !old.iter().any(|o| o.code == a.code))
        .cloned()
        .collect();
    let cleared: Vec<Alarm> = old
        .iter()
        .filter(|a| !new.iter().any(|n| n.code == a.code))
        .cloned()
        .collect();
    (raised, cleared)
}
