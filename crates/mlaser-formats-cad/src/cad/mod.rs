//! 2D CAD subsystem: 15 primitives, chamfer/fillet, Line/Arc intersections, trim/split/extend,
//! snap, arrange, text shaping (`skrifa`/`read-fonts`/`rustybuzz`/`unicode-bidi`), and QR codes.

pub mod arrange;
pub mod edit;
pub mod fonts;
pub mod intersect;
pub mod primitives;
pub mod qr;
pub mod snap;
