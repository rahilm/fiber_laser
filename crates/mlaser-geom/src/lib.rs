//! Shared 2D geometry library: curves, Bézier/elliptical-arc flatteners, B-spline sample table
//! (`FUN_100953d0`), glyph expansion, segment chaining, exact bboxes, and contour operations.

pub mod contour;
pub mod curves;

pub use contour::{
    contour_bbox, contour_contains_contour, ensure_ccw, ensure_cw, is_ccw, locate, point_at,
    point_in_contour, point_in_polygon, polygon_contains_polygon, polyline, rot, rotate_start,
    seg_point, seg_tangent, split_seg, stored_length, sub_path, sub_seg, tangent_at, turn,
};
pub use curves::{
    SPLINE_MAX_ANGLE, SPLINE_MAX_CHORD, SPLINE_SPLIT_ANGLE, SPLINE_TOL, arc_to_bulge,
    bspline_derivative, bspline_length, bspline_point, bulge_to_arc, ellipse_points,
    flatten_bspline, flatten_bspline_params, flatten_cubic_bezier, flatten_elliptical_arc,
    flatten_points, flatten_quad_bezier, glyph_endpoints, glyph_length, glyph_segments,
    join_segments, lwpoly_segments, polyline_segments, reverse_contour, seg_reversed,
    segments_bbox, signed_area, translate_glyph,
};
