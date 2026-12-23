//! Manual cutting-order and contour start-point editing helpers.

use rslaser_geom::rotate_start;
use rslaser_model::{Contour, Document, Point, Segment};
use serde::de::{self, DeserializeOwned, SeqAccess, Visitor};
use std::f64::consts::PI;

struct PairItem(usize, usize);

impl<'de> de::Deserializer<'de> for PairItem {
    type Error = de::value::Error;
    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        struct Two(usize, usize, u8);
        impl<'de> SeqAccess<'de> for Two {
            type Error = de::value::Error;
            fn next_element_seed<T: de::DeserializeSeed<'de>>(
                &mut self,
                seed: T,
            ) -> Result<Option<T::Value>, Self::Error> {
                let v = match self.2 {
                    0 => self.0 as u64,
                    1 => self.1 as u64,
                    _ => return Ok(None),
                };
                self.2 += 1;
                seed.deserialize(de::value::U64Deserializer::new(v))
                    .map(Some)
            }
        }
        visitor.visit_seq(Two(self.0, self.1, 0))
    }
    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple
        tuple_struct map struct enum identifier ignored_any
    }
}

fn order_to_extra<V: DeserializeOwned>(order: &[(usize, usize)]) -> Result<V, de::value::Error> {
    struct BorrowedOrder<'a>(&'a [(usize, usize)]);
    impl<'de> de::Deserializer<'de> for BorrowedOrder<'_> {
        type Error = de::value::Error;
        fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
            struct Rows<'b>(&'b [(usize, usize)]);
            impl<'de> SeqAccess<'de> for Rows<'_> {
                type Error = de::value::Error;
                fn next_element_seed<T: de::DeserializeSeed<'de>>(
                    &mut self,
                    seed: T,
                ) -> Result<Option<T::Value>, Self::Error> {
                    let Some((&(a, b), rest)) = self.0.split_first() else {
                        return Ok(None);
                    };
                    self.0 = rest;
                    seed.deserialize(PairItem(a, b)).map(Some)
                }
            }
            visitor.visit_seq(Rows(self.0))
        }
        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
            bytes byte_buf option unit unit_struct newtype_struct seq tuple
            tuple_struct map struct enum identifier ignored_any
        }
    }
    V::deserialize(BorrowedOrder(order))
}

fn project_on_segment(s: &Segment, p: Point) -> (f64, f64) {
    match s {
        Segment::Line(l) => {
            let dx = l.end.x - l.start.x;
            let dy = l.end.y - l.start.y;
            let l2 = dx * dx + dy * dy;
            let u = if l2 <= 0.0 {
                0.0
            } else {
                (((p.x - l.start.x) * dx + (p.y - l.start.y) * dy) / l2).clamp(0.0, 1.0)
            };
            let q = Point::new(l.start.x + dx * u, l.start.y + dy * u);
            (u, p.dist_to(q))
        }
        Segment::Arc(a) => {
            let r = a.radius();
            let sw = a.sweep();
            let a0 = a.start_angle();
            let ap = (p.y - a.center.y).atan2(p.x - a.center.x);
            let d = if sw > 0.0 {
                (ap - a0).rem_euclid(2.0 * PI)
            } else {
                -((a0 - ap).rem_euclid(2.0 * PI))
            };
            let u = if sw != 0.0 { d / sw } else { 0.0 };
            if (0.0..=1.0).contains(&u) {
                let q = Point::new(a.center.x + r * ap.cos(), a.center.y + r * ap.sin());
                (u, p.dist_to(q))
            } else {
                let d0 = p.dist_to(a.start);
                let d1 = p.dist_to(a.end);
                if d0 <= d1 { (0.0, d0) } else { (1.0, d1) }
            }
        }
    }
}

pub fn apply_manual_order(doc: &mut Document, order: &[(usize, usize)]) -> Result<(), String> {
    for &(pi, ci) in order {
        let part = doc
            .parts
            .get(pi)
            .ok_or_else(|| format!("part index {pi} out of range (len {})", doc.parts.len()))?;
        if ci >= part.contours.len() {
            return Err(format!(
                "contour index {ci} out of range for part {pi} (len {})",
                part.contours.len()
            ));
        }
    }
    let val = order_to_extra(order).map_err(|e| e.to_string())?;
    doc.extra.insert("order".to_string(), val);
    Ok(())
}

pub fn set_contour_start(contour: &mut Contour, target: Point) -> f64 {
    if !contour.closed || contour.segments.is_empty() {
        return 0.0;
    }
    let total = contour.length();
    if total <= 0.0 {
        return 0.0;
    }
    let mut best_dist = 0.0;
    let mut best_err = f64::INFINITY;
    let mut acc = 0.0;
    for s in &contour.segments {
        let len = s.length();
        let (u, d) = project_on_segment(s, target);
        if d < best_err {
            best_err = d;
            best_dist = acc + u * len;
        }
        acc += len;
    }
    let rotated = rotate_start(contour, best_dist);
    contour.segments = rotated.segments;
    (best_dist.rem_euclid(total)) / total
}
