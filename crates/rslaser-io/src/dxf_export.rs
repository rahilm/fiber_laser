//! R12 (`AC1009`) and R2000 (`AC1015`) DXF exporter for clipboard / Onshape / CAD exchange.

use rslaser_model::{Document, Segment};

/// Export a [`Document`] as ASCII DXF. When `r2000` is true, writes `AC1015` with `$INSUNITS=4`
/// (mm), handles, and `LWPOLYLINE`/`CIRCLE`/`ARC`/`LINE`; otherwise writes minimal R12 `AC1009`
/// using `POLYLINE`/`VERTEX`/`SEQEND`.
pub fn export_dxf(doc: &Document, r2000: bool) -> String {
    let mut out = String::with_capacity(4096);
    let mut handle = 0x30u64;
    let mut next_h = || {
        let h = format!("{handle:X}");
        handle += 1;
        h
    };

    // HEADER
    out.push_str("0\nSECTION\n2\nHEADER\n");
    if r2000 {
        out.push_str("9\n$ACADVER\n1\nAC1015\n");
        out.push_str("9\n$INSUNITS\n70\n4\n");
        out.push_str("9\n$MEASUREMENT\n70\n1\n");
        out.push_str("9\n$DWGCODEPAGE\n3\nANSI_1252\n");
    } else {
        out.push_str("9\n$ACADVER\n1\nAC1009\n");
    }
    out.push_str("0\nENDSEC\n");

    // ENTITIES
    out.push_str("0\nSECTION\n2\nENTITIES\n");
    for part in &doc.parts {
        for c in &part.contours {
            if c.segments.is_empty() {
                continue;
            }
            let layer_idx = c
                .layer
                .or_else(|| c.craft.as_ref().map(|cr| cr.layer))
                .or(part.layer)
                .unwrap_or(part.craft.layer);
            let layer = layer_idx.to_string();
            if c.segments.len() == 1 {
                match c.segments[0] {
                    Segment::Line(l) => {
                        out.push_str("0\nLINE\n");
                        if r2000 {
                            out.push_str(&format!("5\n{}\n100\nAcDbEntity\n", next_h()));
                        }
                        out.push_str(&format!("8\n{layer}\n"));
                        if r2000 {
                            out.push_str("100\nAcDbLine\n");
                        }
                        out.push_str(&format!(
                            "10\n{:.6}\n20\n{:.6}\n30\n0.0\n11\n{:.6}\n21\n{:.6}\n31\n0.0\n",
                            l.start.x, l.start.y, l.end.x, l.end.y
                        ));
                    }
                    Segment::Arc(a) if a.start.dist_to(a.end) < 1e-9 => {
                        out.push_str("0\nCIRCLE\n");
                        if r2000 {
                            out.push_str(&format!("5\n{}\n100\nAcDbEntity\n", next_h()));
                        }
                        out.push_str(&format!("8\n{layer}\n"));
                        if r2000 {
                            out.push_str("100\nAcDbCircle\n");
                        }
                        out.push_str(&format!(
                            "10\n{:.6}\n20\n{:.6}\n30\n0.0\n40\n{:.6}\n",
                            a.center.x,
                            a.center.y,
                            a.radius()
                        ));
                    }
                    Segment::Arc(a) => {
                        let (a0, a1) = if a.ccw {
                            (a.start_angle(), a.end_angle())
                        } else {
                            (a.end_angle(), a.start_angle())
                        };
                        let d0 = a0.to_degrees().rem_euclid(360.0);
                        let d1 = a1.to_degrees().rem_euclid(360.0);
                        out.push_str("0\nARC\n");
                        if r2000 {
                            out.push_str(&format!("5\n{}\n100\nAcDbEntity\n", next_h()));
                        }
                        out.push_str(&format!("8\n{layer}\n"));
                        if r2000 {
                            out.push_str("100\nAcDbCircle\n");
                        }
                        out.push_str(&format!(
                            "10\n{:.6}\n20\n{:.6}\n30\n0.0\n40\n{:.6}\n",
                            a.center.x,
                            a.center.y,
                            a.radius()
                        ));
                        if r2000 {
                            out.push_str("100\nAcDbArc\n");
                        }
                        out.push_str(&format!("50\n{d0:.6}\n51\n{d1:.6}\n"));
                    }
                }
                continue;
            }

            // Multi-segment contour -> LWPOLYLINE (R2000) or POLYLINE/VERTEX/SEQEND (R12)
            let mut verts = Vec::with_capacity(c.segments.len() + 1);
            for s in &c.segments {
                match s {
                    Segment::Line(l) => verts.push((l.start, 0.0)),
                    Segment::Arc(a)
                        if a.start.dist_to(a.end) < 1e-9
                            || a.sweep().abs() >= 2.0 * std::f64::consts::PI - 1e-6
                            || !a.bulge().is_finite() =>
                    {
                        let half_bulge = if a.ccw { 1.0 } else { -1.0 };
                        let mid = rslaser_model::Point::new(
                            2.0 * a.center.x - a.start.x,
                            2.0 * a.center.y - a.start.y,
                        );
                        verts.push((a.start, half_bulge));
                        verts.push((mid, half_bulge));
                    }
                    Segment::Arc(a) => verts.push((a.start, a.bulge())),
                }
            }
            if !c.closed {
                verts.push((c.segments.last().unwrap().end(), 0.0));
            }

            if r2000 {
                out.push_str("0\nLWPOLYLINE\n");
                out.push_str(&format!("5\n{}\n100\nAcDbEntity\n", next_h()));
                out.push_str(&format!("8\n{layer}\n100\nAcDbPolyline\n"));
                out.push_str(&format!(
                    "90\n{}\n70\n{}\n",
                    verts.len(),
                    i32::from(c.closed)
                ));
                for (p, b) in verts {
                    out.push_str(&format!("10\n{:.6}\n20\n{:.6}\n", p.x, p.y));
                    if b.abs() > 1e-12 {
                        out.push_str(&format!("42\n{b:.12}\n"));
                    }
                }
            } else {
                out.push_str("0\nPOLYLINE\n");
                out.push_str(&format!(
                    "8\n{layer}\n66\n1\n70\n{}\n10\n0.0\n20\n0.0\n30\n0.0\n",
                    i32::from(c.closed)
                ));
                for (p, b) in verts {
                    out.push_str(&format!(
                        "0\nVERTEX\n8\n{layer}\n10\n{:.6}\n20\n{:.6}\n30\n0.0\n",
                        p.x, p.y
                    ));
                    if b.abs() > 1e-12 {
                        out.push_str(&format!("42\n{b:.12}\n"));
                    }
                }
                out.push_str(&format!("0\nSEQEND\n8\n{layer}\n"));
            }
        }
    }
    out.push_str("0\nENDSEC\n0\nEOF\n");
    out
}
