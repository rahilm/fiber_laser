//! Layer view & pierce stage defaults read by `ManuEncoder`.
//!
//! Mirrors `rebuild/rslaser/parity_ports/mainapp/layer.py`.

use rslaser_model::LayerParams;
use serde::ser::{
    self, SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant, SerializeTuple,
    SerializeTupleStruct, SerializeTupleVariant,
};
use serde::{Deserialize, Serialize};

/// One pierce stage parameter bundle.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Stage {
    pub index: u8,
    pub height: f64,
    pub time_ms: f64,
    pub power_pct: f64,
    pub duty_pct: f64,
    pub freq_hz: f64,
    pub gas: i32,
    pub gas_pressure: f64,
}

/// Normalized view of a [`LayerParams`] record matching `MainApp` defaults.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LayerView {
    pub index: i32,
    pub speed: f64,
    pub power_pct: f64,
    pub frequency_hz: f64,
    pub duty_pct: f64,
    pub cut_height: f64,
    pub stages: Vec<Stage>,
}

/// Minimal dependency-free dynamic value extracted via `serde::Serialize` (avoids adding `serde_json`
/// to runtime dependencies of `rslaser-parity-ports`).
#[derive(Debug, Clone)]
enum DynVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Seq(Vec<DynVal>),
    Map(Vec<(String, DynVal)>),
}

impl DynVal {
    fn from_serialize<T: Serialize>(v: &T) -> Option<Self> {
        v.serialize(DynSer).ok()
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            DynVal::Num(n) => Some(*n),
            DynVal::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
            DynVal::Str(s) => s.parse::<f64>().ok(),
            _ => None,
        }
    }

    fn as_bool(&self) -> Option<bool> {
        match self {
            DynVal::Bool(b) => Some(*b),
            DynVal::Num(n) => Some(*n != 0.0),
            DynVal::Str(s) => match s.as_str() {
                "1" | "true" | "True" => Some(true),
                "0" | "false" | "False" => Some(false),
                _ => s.parse::<f64>().ok().map(|f| f != 0.0),
            },
            _ => None,
        }
    }

    fn get(&self, key: &str) -> Option<&DynVal> {
        match self {
            DynVal::Map(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
}

#[derive(Debug)]
struct DynErr;
impl std::fmt::Display for DynErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("dyn ser error")
    }
}
impl std::error::Error for DynErr {}
impl ser::Error for DynErr {
    fn custom<T: std::fmt::Display>(_msg: T) -> Self {
        DynErr
    }
}

struct DynSer;
struct DynSeq(Vec<DynVal>);
struct DynMap(Vec<(String, DynVal)>, Option<String>);

impl ser::Serializer for DynSer {
    type Ok = DynVal;
    type Error = DynErr;
    type SerializeSeq = DynSeq;
    type SerializeTuple = DynSeq;
    type SerializeTupleStruct = DynSeq;
    type SerializeTupleVariant = DynSeq;
    type SerializeMap = DynMap;
    type SerializeStruct = DynMap;
    type SerializeStructVariant = DynMap;

    fn serialize_bool(self, v: bool) -> Result<DynVal, DynErr> {
        Ok(DynVal::Bool(v))
    }
    fn serialize_i8(self, v: i8) -> Result<DynVal, DynErr> {
        Ok(DynVal::Num(v as f64))
    }
    fn serialize_i16(self, v: i16) -> Result<DynVal, DynErr> {
        Ok(DynVal::Num(v as f64))
    }
    fn serialize_i32(self, v: i32) -> Result<DynVal, DynErr> {
        Ok(DynVal::Num(v as f64))
    }
    fn serialize_i64(self, v: i64) -> Result<DynVal, DynErr> {
        Ok(DynVal::Num(v as f64))
    }
    fn serialize_u8(self, v: u8) -> Result<DynVal, DynErr> {
        Ok(DynVal::Num(v as f64))
    }
    fn serialize_u16(self, v: u16) -> Result<DynVal, DynErr> {
        Ok(DynVal::Num(v as f64))
    }
    fn serialize_u32(self, v: u32) -> Result<DynVal, DynErr> {
        Ok(DynVal::Num(v as f64))
    }
    fn serialize_u64(self, v: u64) -> Result<DynVal, DynErr> {
        Ok(DynVal::Num(v as f64))
    }
    fn serialize_f32(self, v: f32) -> Result<DynVal, DynErr> {
        Ok(DynVal::Num(v as f64))
    }
    fn serialize_f64(self, v: f64) -> Result<DynVal, DynErr> {
        Ok(DynVal::Num(v))
    }
    fn serialize_char(self, v: char) -> Result<DynVal, DynErr> {
        Ok(DynVal::Str(v.to_string()))
    }
    fn serialize_str(self, v: &str) -> Result<DynVal, DynErr> {
        Ok(DynVal::Str(v.to_string()))
    }
    fn serialize_bytes(self, _v: &[u8]) -> Result<DynVal, DynErr> {
        Ok(DynVal::Null)
    }
    fn serialize_none(self) -> Result<DynVal, DynErr> {
        Ok(DynVal::Null)
    }
    fn serialize_some<T: ?Sized + Serialize>(self, v: &T) -> Result<DynVal, DynErr> {
        v.serialize(self)
    }
    fn serialize_unit(self) -> Result<DynVal, DynErr> {
        Ok(DynVal::Null)
    }
    fn serialize_unit_struct(self, _name: &'static str) -> Result<DynVal, DynErr> {
        Ok(DynVal::Null)
    }
    fn serialize_unit_variant(
        self,
        _n: &'static str,
        _i: u32,
        v: &'static str,
    ) -> Result<DynVal, DynErr> {
        Ok(DynVal::Str(v.to_string()))
    }
    fn serialize_newtype_struct<T: ?Sized + Serialize>(
        self,
        _n: &'static str,
        v: &T,
    ) -> Result<DynVal, DynErr> {
        v.serialize(self)
    }
    fn serialize_newtype_variant<T: ?Sized + Serialize>(
        self,
        _n: &'static str,
        _i: u32,
        _v: &'static str,
        val: &T,
    ) -> Result<DynVal, DynErr> {
        val.serialize(self)
    }
    fn serialize_seq(self, len: Option<usize>) -> Result<DynSeq, DynErr> {
        Ok(DynSeq(Vec::with_capacity(len.unwrap_or(0))))
    }
    fn serialize_tuple(self, len: usize) -> Result<DynSeq, DynErr> {
        Ok(DynSeq(Vec::with_capacity(len)))
    }
    fn serialize_tuple_struct(self, _n: &'static str, len: usize) -> Result<DynSeq, DynErr> {
        Ok(DynSeq(Vec::with_capacity(len)))
    }
    fn serialize_tuple_variant(
        self,
        _n: &'static str,
        _i: u32,
        _v: &'static str,
        len: usize,
    ) -> Result<DynSeq, DynErr> {
        Ok(DynSeq(Vec::with_capacity(len)))
    }
    fn serialize_map(self, len: Option<usize>) -> Result<DynMap, DynErr> {
        Ok(DynMap(Vec::with_capacity(len.unwrap_or(0)), None))
    }
    fn serialize_struct(self, _n: &'static str, len: usize) -> Result<DynMap, DynErr> {
        Ok(DynMap(Vec::with_capacity(len), None))
    }
    fn serialize_struct_variant(
        self,
        _n: &'static str,
        _i: u32,
        _v: &'static str,
        len: usize,
    ) -> Result<DynMap, DynErr> {
        Ok(DynMap(Vec::with_capacity(len), None))
    }
}

impl SerializeSeq for DynSeq {
    type Ok = DynVal;
    type Error = DynErr;
    fn serialize_element<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), DynErr> {
        self.0.push(v.serialize(DynSer)?);
        Ok(())
    }
    fn end(self) -> Result<DynVal, DynErr> {
        Ok(DynVal::Seq(self.0))
    }
}
impl SerializeTuple for DynSeq {
    type Ok = DynVal;
    type Error = DynErr;
    fn serialize_element<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), DynErr> {
        self.0.push(v.serialize(DynSer)?);
        Ok(())
    }
    fn end(self) -> Result<DynVal, DynErr> {
        Ok(DynVal::Seq(self.0))
    }
}
impl SerializeTupleStruct for DynSeq {
    type Ok = DynVal;
    type Error = DynErr;
    fn serialize_field<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), DynErr> {
        self.0.push(v.serialize(DynSer)?);
        Ok(())
    }
    fn end(self) -> Result<DynVal, DynErr> {
        Ok(DynVal::Seq(self.0))
    }
}
impl SerializeTupleVariant for DynSeq {
    type Ok = DynVal;
    type Error = DynErr;
    fn serialize_field<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), DynErr> {
        self.0.push(v.serialize(DynSer)?);
        Ok(())
    }
    fn end(self) -> Result<DynVal, DynErr> {
        Ok(DynVal::Seq(self.0))
    }
}
impl SerializeMap for DynMap {
    type Ok = DynVal;
    type Error = DynErr;
    fn serialize_key<T: ?Sized + Serialize>(&mut self, k: &T) -> Result<(), DynErr> {
        self.1 = match k.serialize(DynSer)? {
            DynVal::Str(s) => Some(s),
            _ => None,
        };
        Ok(())
    }
    fn serialize_value<T: ?Sized + Serialize>(&mut self, v: &T) -> Result<(), DynErr> {
        let val = v.serialize(DynSer)?;
        if let Some(k) = self.1.take() {
            self.0.push((k, val));
        }
        Ok(())
    }
    fn end(self) -> Result<DynVal, DynErr> {
        Ok(DynVal::Map(self.0))
    }
}
impl SerializeStruct for DynMap {
    type Ok = DynVal;
    type Error = DynErr;
    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        k: &'static str,
        v: &T,
    ) -> Result<(), DynErr> {
        self.0.push((k.to_string(), v.serialize(DynSer)?));
        Ok(())
    }
    fn end(self) -> Result<DynVal, DynErr> {
        Ok(DynVal::Map(self.0))
    }
}
impl SerializeStructVariant for DynMap {
    type Ok = DynVal;
    type Error = DynErr;
    fn serialize_field<T: ?Sized + Serialize>(
        &mut self,
        k: &'static str,
        v: &T,
    ) -> Result<(), DynErr> {
        self.0.push((k.to_string(), v.serialize(DynSer)?));
        Ok(())
    }
    fn end(self) -> Result<DynVal, DynErr> {
        Ok(DynVal::Map(self.0))
    }
}

impl LayerView {
    pub fn from_layer(layer: Option<&LayerParams>, index: i32) -> Self {
        let mut stages = Vec::new();
        if let Some(lp) = layer {
            if let Some(val) = lp.pierce.get("stages").and_then(DynVal::from_serialize) {
                if let DynVal::Seq(arr) = val {
                    for (i, item) in arr.iter().enumerate() {
                        if matches!(item, DynVal::Map(_)) {
                            let get = |k: &str, k2: &str, d: f64| {
                                item.get(k)
                                    .or_else(|| item.get(k2))
                                    .and_then(DynVal::as_f64)
                                    .unwrap_or(d)
                            };
                            let time_ms =
                                if let Some(ts) = item.get("time_s").and_then(DynVal::as_f64) {
                                    ts * 1000.0
                                } else {
                                    get("time_ms", "DrillDelay", 1000.0)
                                };
                            stages.push(Stage {
                                index: i as u8,
                                height: get("height", "DrillHeight", 5.0),
                                time_ms,
                                power_pct: get("peak", "DrillPeakCurrent", 100.0),
                                duty_pct: get("duty", "DrillPower", 50.0),
                                freq_hz: get("freq", "DrillFreq", 500.0),
                                gas: get("gas", "DrillGasType", 0.0) as i32,
                                gas_pressure: get("pressure", "DrillGasPressure", 5.0),
                            });
                        }
                    }
                }
            }
        }
        Self {
            index,
            speed: layer.map_or(100.0, |l| l.speed),
            power_pct: layer.map_or(100.0, |l| l.power_pct),
            frequency_hz: layer.map_or(5000.0, |l| l.frequency_hz),
            duty_pct: layer.map_or(100.0, |l| l.duty_pct),
            cut_height: layer.map_or(1.0, |l| l.cut_height),
            stages,
        }
    }

    pub fn manu_type_from_layer(layer: Option<&LayerParams>) -> i32 {
        let Some(lp) = layer else {
            return 0;
        };
        if let Some(t) = lp
            .pierce
            .get("type")
            .and_then(DynVal::from_serialize)
            .and_then(|v| v.as_f64())
        {
            return t as i32;
        }
        if let Some(DynVal::Seq(arr)) = lp.pierce.get("stages").and_then(DynVal::from_serialize) {
            if !arr.is_empty() {
                return match arr.len().min(5) {
                    1 => 2,
                    2 => 3,
                    3 => 4,
                    4 => 6,
                    5 => 7,
                    _ => 0,
                };
            }
        }
        gp_f64(lp, "GP.ManuType", 0.0) as i32
    }

    pub fn n_stages(layer: Option<&LayerParams>) -> usize {
        match Self::manu_type_from_layer(layer) {
            2 => 1,
            3 => 2,
            4 => 3,
            6 => 4,
            7 => 5,
            _ => 0,
        }
    }
}

/// Read a `GP.*` key from `layer.extra["process"]` > `layer.extra["values"]` > `default`.
pub(crate) fn gp_f64(lp: &LayerParams, key: &str, default: f64) -> f64 {
    let full = if key.starts_with("GP.") {
        key.to_string()
    } else {
        format!("GP.{key}")
    };
    for sub in ["process", "values"] {
        if let Some(v) = lp
            .extra
            .get(sub)
            .and_then(DynVal::from_serialize)
            .and_then(|m| m.get(&full).and_then(DynVal::as_f64))
        {
            return v;
        }
    }
    default
}

pub(crate) fn gp_bool(lp: &LayerParams, key: &str, default: bool) -> bool {
    let full = if key.starts_with("GP.") {
        key.to_string()
    } else {
        format!("GP.{key}")
    };
    for sub in ["process", "values"] {
        if let Some(v) = lp
            .extra
            .get(sub)
            .and_then(DynVal::from_serialize)
            .and_then(|m| m.get(&full).and_then(DynVal::as_bool))
        {
            return v;
        }
    }
    default
}

/// Populate default layer attributes matching `rslaser.parity_ports.mainapp.layer`.
pub fn set_layer_defaults(layer: &mut LayerParams) {
    if layer.color.is_empty() {
        layer.color = "#ffffff".to_string();
    }
    if layer.speed <= 0.0 {
        layer.speed = 100.0;
    }
    if layer.power_pct <= 0.0 {
        layer.power_pct = 100.0;
    }
    if layer.frequency_hz <= 0.0 {
        layer.frequency_hz = 5000.0;
    }
    if layer.duty_pct <= 0.0 {
        layer.duty_pct = 100.0;
    }
    if layer.cut_height <= 0.0 {
        layer.cut_height = 1.0;
    }
}
