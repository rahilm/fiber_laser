//! Manual cutting-order and contour start-point editing helpers.

use crate::cam::leads::side_flag;
use crate::cam::ordering::build_tree;
use rslaser_geom::{is_ccw, point_at, rotate_start, tangent_at};
use rslaser_model::{Contour, Craft, Document, Part, Point, Segment};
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

/// Set a straight manual lead-in (`kind = 1`) from clicked `pierce_pt` to the nearest point on
/// closed contour `ci`, snapping `start_param`, `length`, and signed `angle_deg` to match
/// [`side_flag`] (matching Python `manual.py:313-344`).
pub fn manual_lead(part: &mut Part, ci: usize, pierce_pt: Point, invert: bool) -> bool {
    let Some(c) = part.contours.get(ci) else {
        return false;
    };
    if !c.closed || c.segments.is_empty() {
        return false;
    }
    let total = c.length();
    if total <= 0.0 {
        return false;
    }

    let mut best_dist = 0.0;
    let mut best_err = f64::INFINITY;
    let mut acc = 0.0;
    for s in &c.segments {
        let len = s.length();
        let (u, d) = project_on_segment(s, pierce_pt);
        if d < best_err {
            best_err = d;
            best_dist = acc + u * len;
        }
        acc += len;
    }

    let dist_mod = best_dist.rem_euclid(total);
    let snap = point_at(c, dist_mod);
    let d = tangent_at(c, dist_mod);
    let vx = snap.x - pierce_pt.x;
    let vy = snap.y - pierce_pt.y;
    let len = vx.hypot(vy);
    let ccw = is_ccw(c, 0.02);

    let items_meta: Vec<(Contour, (usize, usize), i32)> = part
        .contours
        .iter()
        .enumerate()
        .filter(|(_, cont)| !cont.segments.is_empty())
        .map(|(i, cont)| {
            let layer = cont.craft.as_ref().map_or(part.craft.layer, |cr| cr.layer);
            (cont.clone(), (0, i), layer)
        })
        .collect();
    let depth = build_tree(&items_meta)
        .into_iter()
        .find(|n| n.key == (0, ci))
        .map_or(1, |n| n.depth);

    let start_frac = dist_mod / total;
    let apply = |cr: &mut Craft| {
        cr.start_param = Some(start_frac);
        if len < 0.01 {
            cr.lead_in.kind = 0;
        } else {
            let a = (d.x * vy - d.y * vx).atan2(d.x * vx + d.y * vy);
            let flag = side_flag(depth, ccw, invert);
            cr.lead_in.kind = 1;
            cr.lead_in.length = len;
            cr.lead_in.angle_deg = if flag { -a } else { a }.to_degrees();
        }
    };

    if part.contours.len() <= 1 {
        apply(&mut part.craft);
        if let Some(ref mut cr) = part.contours[ci].craft {
            apply(cr);
        }
    } else {
        let base = part.craft.clone();
        let cr = part.contours[ci].craft.get_or_insert(base);
        apply(cr);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cam::toolpath::{CamParams, build_toolpath_annotated};
    use indexmap::IndexMap;
    use rslaser_model::{LayerParams, Line};
    use rslaser_toolpath::{LeadRole, MotionItem};

    fn rect_ccw(x0: f64, y0: f64, x1: f64, y1: f64) -> Contour {
        Contour::new(
            vec![
                Segment::Line(Line::new(Point::new(x0, y0), Point::new(x1, y0))),
                Segment::Line(Line::new(Point::new(x1, y0), Point::new(x1, y1))),
                Segment::Line(Line::new(Point::new(x1, y1), Point::new(x0, y1))),
                Segment::Line(Line::new(Point::new(x0, y1), Point::new(x0, y0))),
            ],
            true,
        )
    }

    #[test]
    fn manual_lead_matches_clicked_pierce_point_for_outer_and_hole() {
        let outer = rect_ccw(0.0, 0.0, 40.0, 40.0);
        let hole = rslaser_geom::reverse_contour(&rect_ccw(10.0, 10.0, 30.0, 30.0));
        let mut part = Part::new("plate", vec![outer, hole], Craft::default());
        let p_outer = Point::new(20.0, -5.0);
        let p_hole = Point::new(20.0, 14.0);
        assert!(manual_lead(&mut part, 0, p_outer, false));
        assert!(manual_lead(&mut part, 1, p_hole, false));
        assert!(!manual_lead(&mut part, 5, p_outer, false));

        let mut layers = IndexMap::new();
        layers.insert(1, LayerParams::new(1));
        let doc = Document::new(vec![part], layers);
        let ann = build_toolpath_annotated(&doc, &CamParams::default());
        for (ci, expected_pierce) in [(0usize, p_outer), (1usize, p_hole)] {
            let mark = ann
                .contour_marks
                .iter()
                .find(|m| m.contour_index == ci)
                .unwrap();
            assert!(
                mark.pierce.dist_to(expected_pierce) < 1e-6,
                "ci={ci}: expected {expected_pierce:?}, got {:?}",
                mark.pierce
            );
            let lin = ann
                .moves
                .iter()
                .find(|m| m.contour_index == Some(ci) && m.lead == LeadRole::In)
                .unwrap();
            match lin.item {
                MotionItem::CutMove(mv) => {
                    assert!(mv.start.dist_to(expected_pierce) < 1e-6);
                    assert!(mv.end.dist_to(mark.body_start) < 1e-6);
                }
                ref other => panic!("expected CutMove for manual lead, got {other:?}"),
            }
        }

        // Clicking right on the contour disables lead-in (`kind = 0`).
        let mut single = Part::new("sq", vec![rect_ccw(0.0, 0.0, 20.0, 20.0)], Craft::default());
        assert!(manual_lead(&mut single, 0, Point::new(10.0, 0.0), false));
        assert_eq!(single.craft.lead_in.kind, 0);
    }
}
