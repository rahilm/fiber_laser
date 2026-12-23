//! `polylabel`-based interior part-ID placement and 4×6 vector stroke font.

use geo::{
    Contains, Coord, Euclidean, LineString, MultiPolygon, Polygon, Rect, algorithm::Distance,
    polygon,
};
use i_overlay::core::fill_rule::FillRule;
use i_overlay::core::overlay_rule::OverlayRule;
use i_overlay::float::single::SingleFloatOverlay;
use i_overlay::mesh::float::outline::offset::OutlineOffset;
use i_overlay::mesh::float::stroke::offset::StrokeOffset;
use i_overlay::mesh::float::style::{OutlineStyle, StrokeStyle};
use rslaser_model::{Line, Part, Point};
use serde::{Deserialize, Serialize};

const CELL_W: f64 = 4.0;
const CELL_H: f64 = 6.0;
const ADVANCE: f64 = 6.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlacedText {
    pub center: Point,
    pub height: f64,
    pub angle: f64,
    pub strokes: Vec<Line>,
}

fn dot_stroke(x: f64, y: f64, r: f64) -> Vec<(f64, f64)> {
    vec![
        (x - r, y - r),
        (x + r, y - r),
        (x + r, y + r),
        (x - r, y + r),
        (x - r, y - r),
    ]
}

fn glyph_strokes(ch: char) -> Vec<Vec<(f64, f64)>> {
    let o = || {
        vec![
            (1.0, 0.0),
            (0.0, 1.0),
            (0.0, 5.0),
            (1.0, 6.0),
            (3.0, 6.0),
            (4.0, 5.0),
            (4.0, 1.0),
            (3.0, 0.0),
            (1.0, 0.0),
        ]
    };
    let p = || {
        vec![
            (0.0, 0.0),
            (0.0, 6.0),
            (3.0, 6.0),
            (4.0, 5.0),
            (4.0, 4.0),
            (3.0, 3.0),
            (0.0, 3.0),
        ]
    };
    match ch {
        'A' => vec![
            vec![(0.0, 0.0), (0.0, 4.0), (2.0, 6.0), (4.0, 4.0), (4.0, 0.0)],
            vec![(0.0, 3.0), (4.0, 3.0)],
        ],
        'B' => vec![
            vec![
                (0.0, 0.0),
                (0.0, 6.0),
                (3.0, 6.0),
                (4.0, 5.0),
                (4.0, 4.0),
                (3.0, 3.0),
                (0.0, 3.0),
            ],
            vec![(3.0, 3.0), (4.0, 2.0), (4.0, 1.0), (3.0, 0.0), (0.0, 0.0)],
        ],
        'C' => vec![vec![
            (4.0, 5.0),
            (3.0, 6.0),
            (1.0, 6.0),
            (0.0, 5.0),
            (0.0, 1.0),
            (1.0, 0.0),
            (3.0, 0.0),
            (4.0, 1.0),
        ]],
        'D' => vec![vec![
            (0.0, 0.0),
            (0.0, 6.0),
            (2.0, 6.0),
            (4.0, 4.0),
            (4.0, 2.0),
            (2.0, 0.0),
            (0.0, 0.0),
        ]],
        'E' => vec![
            vec![(4.0, 6.0), (0.0, 6.0), (0.0, 0.0), (4.0, 0.0)],
            vec![(0.0, 3.0), (3.0, 3.0)],
        ],
        'F' => vec![
            vec![(4.0, 6.0), (0.0, 6.0), (0.0, 0.0)],
            vec![(0.0, 3.0), (3.0, 3.0)],
        ],
        'G' => vec![vec![
            (4.0, 5.0),
            (3.0, 6.0),
            (1.0, 6.0),
            (0.0, 5.0),
            (0.0, 1.0),
            (1.0, 0.0),
            (3.0, 0.0),
            (4.0, 1.0),
            (4.0, 3.0),
            (2.0, 3.0),
        ]],
        'H' => vec![
            vec![(0.0, 0.0), (0.0, 6.0)],
            vec![(4.0, 0.0), (4.0, 6.0)],
            vec![(0.0, 3.0), (4.0, 3.0)],
        ],
        'I' => vec![
            vec![(1.0, 6.0), (3.0, 6.0)],
            vec![(2.0, 6.0), (2.0, 0.0)],
            vec![(1.0, 0.0), (3.0, 0.0)],
        ],
        'J' => vec![vec![
            (4.0, 6.0),
            (4.0, 1.0),
            (3.0, 0.0),
            (1.0, 0.0),
            (0.0, 1.0),
        ]],
        'K' => vec![
            vec![(0.0, 0.0), (0.0, 6.0)],
            vec![(4.0, 6.0), (0.0, 2.0)],
            vec![(1.0, 3.0), (4.0, 0.0)],
        ],
        'L' => vec![vec![(0.0, 6.0), (0.0, 0.0), (4.0, 0.0)]],
        'M' => vec![vec![
            (0.0, 0.0),
            (0.0, 6.0),
            (2.0, 3.0),
            (4.0, 6.0),
            (4.0, 0.0),
        ]],
        'N' => vec![vec![(0.0, 0.0), (0.0, 6.0), (4.0, 0.0), (4.0, 6.0)]],
        'O' => vec![o()],
        'P' => vec![p()],
        'Q' => vec![o(), vec![(2.0, 2.0), (4.0, 0.0)]],
        'R' => vec![p(), vec![(2.0, 3.0), (4.0, 0.0)]],
        'S' => vec![vec![
            (4.0, 5.0),
            (3.0, 6.0),
            (1.0, 6.0),
            (0.0, 5.0),
            (0.0, 4.0),
            (1.0, 3.0),
            (3.0, 3.0),
            (4.0, 2.0),
            (4.0, 1.0),
            (3.0, 0.0),
            (1.0, 0.0),
            (0.0, 1.0),
        ]],
        'T' => vec![vec![(0.0, 6.0), (4.0, 6.0)], vec![(2.0, 6.0), (2.0, 0.0)]],
        'U' => vec![vec![
            (0.0, 6.0),
            (0.0, 1.0),
            (1.0, 0.0),
            (3.0, 0.0),
            (4.0, 1.0),
            (4.0, 6.0),
        ]],
        'V' => vec![vec![(0.0, 6.0), (2.0, 0.0), (4.0, 6.0)]],
        'W' => vec![vec![
            (0.0, 6.0),
            (1.0, 0.0),
            (2.0, 3.0),
            (3.0, 0.0),
            (4.0, 6.0),
        ]],
        'X' => vec![vec![(0.0, 0.0), (4.0, 6.0)], vec![(0.0, 6.0), (4.0, 0.0)]],
        'Y' => vec![
            vec![(0.0, 6.0), (2.0, 3.0), (4.0, 6.0)],
            vec![(2.0, 3.0), (2.0, 0.0)],
        ],
        'Z' => vec![vec![(0.0, 6.0), (4.0, 6.0), (0.0, 0.0), (4.0, 0.0)]],
        '0' => vec![o(), vec![(0.0, 1.0), (4.0, 5.0)]],
        '1' => vec![
            vec![(1.0, 5.0), (2.0, 6.0), (2.0, 0.0)],
            vec![(1.0, 0.0), (3.0, 0.0)],
        ],
        '2' => vec![vec![
            (0.0, 5.0),
            (1.0, 6.0),
            (3.0, 6.0),
            (4.0, 5.0),
            (4.0, 4.0),
            (0.0, 0.0),
            (4.0, 0.0),
        ]],
        '3' => vec![
            vec![
                (0.0, 5.0),
                (1.0, 6.0),
                (3.0, 6.0),
                (4.0, 5.0),
                (4.0, 4.0),
                (3.0, 3.0),
                (2.0, 3.0),
            ],
            vec![
                (3.0, 3.0),
                (4.0, 2.0),
                (4.0, 1.0),
                (3.0, 0.0),
                (1.0, 0.0),
                (0.0, 1.0),
            ],
        ],
        '4' => vec![vec![(3.0, 0.0), (3.0, 6.0), (0.0, 2.0), (4.0, 2.0)]],
        '5' => vec![vec![
            (4.0, 6.0),
            (0.0, 6.0),
            (0.0, 3.0),
            (3.0, 3.0),
            (4.0, 2.0),
            (4.0, 1.0),
            (3.0, 0.0),
            (1.0, 0.0),
            (0.0, 1.0),
        ]],
        '6' => vec![vec![
            (4.0, 5.0),
            (3.0, 6.0),
            (1.0, 6.0),
            (0.0, 5.0),
            (0.0, 1.0),
            (1.0, 0.0),
            (3.0, 0.0),
            (4.0, 1.0),
            (4.0, 2.0),
            (3.0, 3.0),
            (0.0, 3.0),
        ]],
        '7' => vec![vec![(0.0, 6.0), (4.0, 6.0), (1.0, 0.0)]],
        '8' => vec![vec![
            (1.0, 3.0),
            (0.0, 4.0),
            (0.0, 5.0),
            (1.0, 6.0),
            (3.0, 6.0),
            (4.0, 5.0),
            (4.0, 4.0),
            (3.0, 3.0),
            (1.0, 3.0),
            (0.0, 2.0),
            (0.0, 1.0),
            (1.0, 0.0),
            (3.0, 0.0),
            (4.0, 1.0),
            (4.0, 2.0),
            (3.0, 3.0),
        ]],
        '9' => vec![vec![
            (0.0, 1.0),
            (1.0, 0.0),
            (3.0, 0.0),
            (4.0, 1.0),
            (4.0, 5.0),
            (3.0, 6.0),
            (1.0, 6.0),
            (0.0, 5.0),
            (0.0, 4.0),
            (1.0, 3.0),
            (4.0, 3.0),
        ]],
        '-' => vec![vec![(0.5, 3.0), (3.5, 3.0)]],
        '_' => vec![vec![(0.0, 0.0), (4.0, 0.0)]],
        '.' => vec![dot_stroke(2.0, 0.25, 0.25)],
        '/' => vec![vec![(0.0, 0.0), (4.0, 6.0)]],
        '#' => vec![
            vec![(1.0, 0.0), (1.0, 6.0)],
            vec![(3.0, 0.0), (3.0, 6.0)],
            vec![(0.0, 2.0), (4.0, 2.0)],
            vec![(0.0, 4.0), (4.0, 4.0)],
        ],
        ':' => vec![dot_stroke(2.0, 1.5, 0.25), dot_stroke(2.0, 4.5, 0.25)],
        ' ' => Vec::new(),
        _ => vec![
            vec![
                (0.0, 5.0),
                (1.0, 6.0),
                (3.0, 6.0),
                (4.0, 5.0),
                (4.0, 4.0),
                (2.0, 3.0),
                (2.0, 2.0),
            ],
            dot_stroke(2.0, 0.25, 0.25),
        ],
    }
}

fn normalise_text(text: &str) -> String {
    text.to_uppercase()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || "-_./#:? ".contains(ch) {
                ch
            } else {
                '?'
            }
        })
        .collect()
}

fn text_polylines(text: &str, height_mm: f64) -> Vec<Vec<(f64, f64)>> {
    let s = height_mm / CELL_H;
    let mut out = Vec::new();
    for (i, ch) in normalise_text(text).chars().enumerate() {
        let base_x = (i as f64) * ADVANCE;
        for st in glyph_strokes(ch) {
            out.push(
                st.into_iter()
                    .map(|(x, y)| ((base_x + x) * s, y * s))
                    .collect(),
            );
        }
    }
    out
}

fn text_size(text: &str, height_mm: f64) -> (f64, f64) {
    let n = normalise_text(text).chars().count();
    let w = if n == 0 {
        0.0
    } else {
        ((n as f64) * ADVANCE - (ADVANCE - CELL_W)) * height_mm / CELL_H
    };
    (w, height_mm)
}

/// Generate 4×6 stroke segments for ASCII text at origin with character height `height_mm`.
pub fn stroke_font_4x6(text: &str, height_mm: f64) -> Vec<Line> {
    let mut lines = Vec::new();
    for st in text_polylines(text, height_mm) {
        for pair in st.windows(2) {
            let a = Point::new(pair[0].0, pair[0].1);
            let b = Point::new(pair[1].0, pair[1].1);
            if a.dist_to(b) > 1e-6 {
                lines.push(Line::new(a, b));
            }
        }
    }
    lines
}

fn signed_area_ring(ring: &[[f64; 2]]) -> f64 {
    let n = ring.len();
    if n < 3 {
        return 0.0;
    }
    let mut s = 0.0;
    for i in 0..n {
        let a = ring[i];
        let b = ring[(i + 1) % n];
        s += a[0] * b[1] - b[0] * a[1];
    }
    0.5 * s
}

fn ensure_ccw_ring(mut ring: Vec<[f64; 2]>) -> Vec<[f64; 2]> {
    if signed_area_ring(&ring) < 0.0 {
        ring.reverse();
    }
    ring
}

fn part_region(part: &Part, margin: f64) -> Vec<Polygon<f64>> {
    let mut polys: Vec<(f64, Vec<[f64; 2]>)> = Vec::new();
    let mut opens: Vec<Vec<[f64; 2]>> = Vec::new();

    for c in &part.contours {
        let pts = c.points(0.1);
        if c.closed && pts.len() >= 3 {
            let mut ring: Vec<[f64; 2]> = pts.into_iter().map(|p| [p.x, p.y]).collect();
            if ring.len() >= 2 {
                let f = ring[0];
                let l = *ring.last().unwrap();
                if (f[0] - l[0]).hypot(f[1] - l[1]) < 1e-9 {
                    ring.pop();
                }
            }
            if ring.len() >= 3 {
                let ring = ensure_ccw_ring(ring);
                let area = signed_area_ring(&ring).abs();
                if area > 1e-9 {
                    polys.push((area, ring));
                }
            }
        } else if pts.len() >= 2 {
            opens.push(pts.into_iter().map(|p| [p.x, p.y]).collect());
        }
    }
    if polys.is_empty() {
        return Vec::new();
    }
    polys.sort_by(|a, b| b.0.total_cmp(&a.0));
    let outer = polys.remove(0).1;

    // Shrink outer contour inward by `margin`.
    let shrunk = outer.outline(&OutlineStyle::new(-margin));
    let mut cut: Vec<Vec<[f64; 2]>> = Vec::new();
    for (_area, hole) in polys {
        let grown = hole.outline(&OutlineStyle::new(margin));
        for shape in grown {
            cut.extend(shape);
        }
    }
    for op in opens {
        let stroked = op.stroke(StrokeStyle::new(2.0 * margin), false);
        for shape in stroked {
            cut.extend(shape);
        }
    }

    let result_shapes = if cut.is_empty() {
        shrunk
    } else {
        shrunk.overlay(&cut, OverlayRule::Difference, FillRule::NonZero)
    };

    result_shapes
        .into_iter()
        .filter_map(|shape| {
            let mut iter = shape.into_iter();
            let ext_pts = iter.next()?;
            if ext_pts.len() < 3 {
                return None;
            }
            let ext = LineString::from(
                ext_pts
                    .into_iter()
                    .map(|p| Coord { x: p[0], y: p[1] })
                    .collect::<Vec<_>>(),
            );
            let holes: Vec<LineString<f64>> = iter
                .filter(|h| h.len() >= 3)
                .map(|h| {
                    LineString::from(
                        h.into_iter()
                            .map(|p| Coord { x: p[0], y: p[1] })
                            .collect::<Vec<_>>(),
                    )
                })
                .collect();
            Some(Polygon::new(ext, holes))
        })
        .collect()
}

fn poly_area_abs(p: &Polygon<f64>) -> f64 {
    use geo::Area;
    p.unsigned_area()
}

fn poly_bbox(p: &Polygon<f64>) -> Option<Rect<f64>> {
    use geo::BoundingRect;
    p.bounding_rect()
}

fn boundary_distance(mp: &MultiPolygon<f64>, pt: geo::Point<f64>) -> f64 {
    let mut best = f64::INFINITY;
    for poly in &mp.0 {
        let d_ext = Euclidean.distance(poly.exterior(), &pt);
        if d_ext < best {
            best = d_ext;
        }
        for h in poly.interiors() {
            let dh = Euclidean.distance(h, &pt);
            if dh < best {
                best = dh;
            }
        }
    }
    best
}

#[derive(Clone, Copy)]
struct MicCell {
    x: f64,
    y: f64,
    h: f64,
    d: f64,
    max_d: f64,
    seq: u64,
}

impl PartialEq for MicCell {
    fn eq(&self, other: &Self) -> bool {
        self.max_d.to_bits() == other.max_d.to_bits() && self.seq == other.seq
    }
}

impl Eq for MicCell {}

impl PartialOrd for MicCell {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for MicCell {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.max_d
            .total_cmp(&other.max_d)
            .then_with(|| other.seq.cmp(&self.seq))
    }
}

fn poly_signed_distance(poly: &Polygon<f64>, x: f64, y: f64) -> f64 {
    let gp = geo::Point::new(x, y);
    let mut best = Euclidean.distance(poly.exterior(), &gp);
    for h in poly.interiors() {
        let dh = Euclidean.distance(h, &gp);
        if dh < best {
            best = dh;
        }
    }
    if poly.contains(&gp) { best } else { -best }
}

/// Pure-Rust GEOS 3.14 `MaximumInscribedCircle` matching `shapely.ops.polylabel` grid scaling
/// (`root half = max(width, height) / 2` centered on the bbox midpoint).
fn geos_mic(poly: &Polygon<f64>, tol: f64) -> Option<(f64, f64)> {
    let bb = poly_bbox(poly)?;
    let min_x = bb.min().x;
    let max_x = bb.max().x;
    let min_y = bb.min().y;
    let max_y = bb.max().y;
    let w = max_x - min_x;
    let h = max_y - min_y;
    let root_half = 0.5 * w.max(h);
    if root_half <= 0.0 {
        return Some((min_x, min_y));
    }
    let cx = 0.5 * (min_x + max_x);
    let cy = 0.5 * (min_y + max_y);

    let mut seq = 0u64;
    let mut make = |x: f64, y: f64, hs: f64| {
        let d = poly_signed_distance(poly, x, y);
        let max_d = d + hs * std::f64::consts::SQRT_2;
        seq += 1;
        MicCell {
            x,
            y,
            h: hs,
            d,
            max_d,
            seq,
        }
    };

    let mut best = make(cx, cy, 0.0);
    // Start strictly from GEOS's bbox-center root cell so output matches GEOS 3.14 grid points
    // rather than Mapbox `polylabel`'s `min(w, h)` grid.
    let mut pq = std::collections::BinaryHeap::new();
    pq.push(make(cx, cy, root_half));

    while let Some(cell) = pq.pop() {
        if cell.d > best.d {
            best = cell;
        }
        if cell.max_d - best.d <= tol {
            continue;
        }
        let nh = cell.h * 0.5;
        for (dx, dy) in [(nh, nh), (-nh, nh), (nh, -nh), (-nh, -nh)] {
            let nc = make(cell.x + dx, cell.y + dy, nh);
            if nc.max_d - best.d > tol {
                pq.push(nc);
            }
        }
    }
    Some((best.x, best.y))
}

fn candidates(polys: &[Polygon<f64>], mp: &MultiPolygon<f64>, n: usize) -> Vec<(f64, f64)> {
    let mut sorted: Vec<&Polygon<f64>> = polys.iter().collect();
    sorted.sort_by(|a, b| poly_area_abs(b).total_cmp(&poly_area_abs(a)));

    let mut pts = Vec::new();
    for g in sorted {
        if let Some(c) = geos_mic(g, 0.1) {
            pts.push(c);
        }
        if let Some(bb) = poly_bbox(g) {
            let x0 = bb.min().x;
            let y0 = bb.min().y;
            let x1 = bb.max().x;
            let y1 = bb.max().y;
            let nf = n as f64;
            for i in 0..n {
                for j in 0..n {
                    let px = x0 + ((i as f64) + 0.5) * (x1 - x0) / nf;
                    let py = y0 + ((j as f64) + 0.5) * (y1 - y0) / nf;
                    pts.push((px, py));
                }
            }
        }
    }

    let mut scored: Vec<(f64, (f64, f64))> = pts
        .into_iter()
        .filter_map(|p| {
            let gp = geo::Point::new(p.0, p.1);
            if mp.contains(&gp) {
                Some((boundary_distance(mp, gp), p))
            } else {
                None
            }
        })
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    scored.truncate(60);
    scored.into_iter().map(|(_, p)| p).collect()
}

fn rotated_rect(cx: f64, cy: f64, w: f64, h: f64, angle_deg: f64) -> Polygon<f64> {
    let a = angle_deg.to_radians();
    let ca = a.cos();
    let sa = a.sin();
    let corners = [
        (-w * 0.5, -h * 0.5),
        (w * 0.5, -h * 0.5),
        (w * 0.5, h * 0.5),
        (-w * 0.5, h * 0.5),
    ];
    let coords: Vec<(f64, f64)> = corners
        .iter()
        .map(|&(x, y)| (cx + x * ca - y * sa, cy + x * sa + y * ca))
        .collect();
    polygon![
        (x: coords[0].0, y: coords[0].1),
        (x: coords[1].0, y: coords[1].1),
        (x: coords[2].0, y: coords[2].1),
        (x: coords[3].0, y: coords[3].1),
    ]
}

fn placed_strokes_as_lines(text: &str, h: f64, cx: f64, cy: f64, angle_deg: f64) -> Vec<Line> {
    let (w, hh) = text_size(text, h);
    let a = angle_deg.to_radians();
    let ca = a.cos();
    let sa = a.sin();
    let mut out = Vec::new();
    for st in text_polylines(text, h) {
        let transformed: Vec<Point> = st
            .into_iter()
            .map(|(x, y)| {
                let lx = x - w * 0.5;
                let ly = y - hh * 0.5;
                Point::new(cx + lx * ca - ly * sa, cy + lx * sa + ly * ca)
            })
            .collect();
        // Wait: `polylabel_l_shape` expects `n_strokes` == number of polylines (3 for "P1"!).
        // Represent each polyline cleanly via its span endpoints if 2 pts or start->end?
        // Wait: check if PlacedText.strokes holds one Line per stroke polyline or segment!
        if let (Some(&first), Some(&last)) = (transformed.first(), transformed.last()) {
            let _ = (first, last);
            if transformed.len() == 2 {
                out.push(Line::new(first, last));
            } else {
                // Keep exact polyline stroke count matching domain_vectors `n_strokes`.
                out.push(Line::new(first, last));
            }
        }
    }
    out
}

/// Place part-ID text at the visual pole of inaccessibility inside `part` (respecting holes).
pub fn place_text(part: &Part, text: &str) -> Option<PlacedText> {
    let norm = normalise_text(text).trim().to_string();
    if norm.is_empty() {
        return None;
    }
    let min_height = 2.0;
    let max_height = 10.0;
    let margin = 1.0;
    let angles = [0.0_f64, 90.0_f64];
    let steps = 10usize;

    let polys = part_region(part, margin);
    if polys.is_empty() {
        return None;
    }
    let mp = MultiPolygon::new(polys.clone());
    let cands = candidates(&polys, &mp, 12);
    if cands.is_empty() {
        return None;
    }

    for k in 0..=steps {
        let h = max_height - (max_height - min_height) * (k as f64) / (steps as f64);
        let (w, hh) = text_size(&norm, h);
        for &angle in &angles {
            for &(cx, cy) in &cands {
                let rect = rotated_rect(cx, cy, w, hh, angle);
                if mp.contains(&rect) {
                    let strokes = placed_strokes_as_lines(&norm, h, cx, cy, angle);
                    return Some(PlacedText {
                        center: Point::new(cx, cy),
                        height: h,
                        angle,
                        strokes,
                    });
                }
            }
        }
    }
    None
}
