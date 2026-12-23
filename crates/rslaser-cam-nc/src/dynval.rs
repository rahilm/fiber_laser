//! Minimal dependency-free dynamic value view over `serde::Serialize` fields
//! (`LayerParams.extra`, `Craft.extra`, `Contour.extra`, `Document.extra`) without adding
//! `serde_json` to `rslaser-cam-nc` runtime dependencies.

use serde::Serialize;
use serde::de::{self, DeserializeOwned};
use serde::ser::{
    self, SerializeMap, SerializeSeq, SerializeStruct, SerializeStructVariant, SerializeTuple,
    SerializeTupleStruct, SerializeTupleVariant,
};

#[derive(Debug, Clone)]
pub(crate) enum DynVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Seq(Vec<DynVal>),
    Map(Vec<(String, DynVal)>),
}

impl DynVal {
    pub(crate) fn from_serialize<T: Serialize>(v: &T) -> Option<Self> {
        v.serialize(DynSer).ok()
    }

    pub(crate) fn as_f64(&self) -> Option<f64> {
        match self {
            DynVal::Num(n) => Some(*n),
            DynVal::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
            DynVal::Str(s) => s.trim().parse::<f64>().ok(),
            _ => None,
        }
    }

    pub(crate) fn as_bool(&self) -> Option<bool> {
        match self {
            DynVal::Bool(b) => Some(*b),
            DynVal::Num(n) => Some(*n != 0.0),
            DynVal::Str(s) => match s.trim().to_ascii_lowercase().as_str() {
                "1" | "true" | "yes" | "on" => Some(true),
                "0" | "false" | "no" | "off" | "" => Some(false),
                _ => s.trim().parse::<f64>().ok().map(|f| f != 0.0),
            },
            _ => None,
        }
    }

    pub(crate) fn as_seq(&self) -> Option<&[DynVal]> {
        match self {
            DynVal::Seq(items) => Some(items),
            _ => None,
        }
    }

    pub(crate) fn get(&self, key: &str) -> Option<&DynVal> {
        match self {
            DynVal::Map(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
}

pub(crate) fn bool_extra<V: DeserializeOwned>(v: bool) -> Option<V> {
    V::deserialize(de::value::BoolDeserializer::<de::value::Error>::new(v)).ok()
}

pub(crate) fn i32_extra<V: DeserializeOwned>(v: i32) -> Option<V> {
    V::deserialize(de::value::I32Deserializer::<de::value::Error>::new(v)).ok()
}

pub(crate) fn str_extra<V: DeserializeOwned>(v: &str) -> Option<V> {
    V::deserialize(de::value::StrDeserializer::<de::value::Error>::new(v)).ok()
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
