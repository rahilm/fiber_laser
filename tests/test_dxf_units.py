"""The drawing unit of a DXF import (mlaser.io.dxf_units): the header as it stands in the file,
the rule that picks the unit, an inch / cm / m drawing imported as the same mm geometry as its
mm twin (faithful and modern import, join tolerance in mm), the forced units and the
process-wide policy, what the operator is told, the INSERT boxes, the setting, the Nest part
list's notes, the CLI's ``--dxf-unit``, and the shipped fixtures (mm whatever the policy)."""
from __future__ import annotations

import io
import json
from pathlib import Path

import pytest

ezdxf = pytest.importorskip("ezdxf")

from mlaser.formats.chf import dumps_chf  # noqa: E402
from mlaser.io import dxf_units as U  # noqa: E402
from mlaser.io.dxf_blocks import insert_boxes  # noqa: E402
from mlaser.io.dxf_import import import_dxf  # noqa: E402
from mlaser.model import Document  # noqa: E402

DATA = Path(__file__).parent / "data"
MODES = ("faithful", "modern")
#: unit -> ($INSUNITS, mm per drawing unit)
CODES = {"mm": (4, 1.0), "in": (1, 25.4), "cm": (5, 10.0), "m": (6, 1000.0), "ft": (2, 304.8)}


@pytest.fixture
def policy():
    """``set_policy`` for one test; the policy the test started with is put back."""
    old = U.policy()
    try:
        yield U.set_policy
    finally:
        U.set_policy(old)


def _text_dxf(path, header=None, eol="\n", length=50.0):
    """A minimal text DXF written by hand: the HEADER variables given (no HEADER section for
    None) and one line of ``length`` drawing units."""
    tags = []
    if header is not None:
        tags += ["0", "SECTION", "2", "HEADER"]
        for name, value in header.items():
            tags += ["9", name, "70", str(value)]
        tags += ["0", "ENDSEC"]
    tags += ["0", "SECTION", "2", "ENTITIES", "0", "LINE", "8", "0", "10", "0.0", "20", "0.0", "30", "0.0",
             "11", str(length), "21", "0.0", "31", "0.0", "0", "ENDSEC", "0", "EOF"]
    path.write_bytes((eol.join(tags) + eol).encode("ascii"))
    return str(path)


def _plate(path, unit="mm", w=100.0, h=50.0, insunits=None, measurement=None, version="R2010"):
    """A closed ``w`` x ``h`` mm rectangle drawn in ``unit``; ``insunits`` / ``measurement``
    overwrite what the header says."""
    code, f = CODES[unit]
    d = ezdxf.new(version, units=code)
    if insunits is not None:
        d.header["$INSUNITS"] = insunits
    if measurement is not None:
        d.header["$MEASUREMENT"] = measurement
    d.modelspace().add_lwpolyline([(0, 0), (w / f, 0), (w / f, h / f), (0, h / f)], close=True)
    d.saveas(path)
    return str(path)


def _drawing(path, unit):
    """The same drawing in any unit (the numbers are mm / factor): lines, a circle, an arc, an
    ellipse, a spline, a bulged polyline, a text and a nested, rotated, mirrored INSERT."""
    code, f = CODES[unit]
    d = ezdxf.new("R2010", units=code)
    u = lambda *v: tuple(x / f for x in v)
    m = d.modelspace()
    for a, b in (((0, 0), (100, 0)), ((100, 0), (100, 50)), ((100, 50), (0, 50)), ((0, 50), (0, 0))):
        m.add_line(u(*a), u(*b))
    m.add_circle(u(30, 25), 8 / f)
    m.add_arc(u(70, 25), 10 / f, 0, 180)
    m.add_line(u(60, 25), u(80, 25))
    m.add_ellipse(u(150, 25), major_axis=u(20, 0), ratio=0.5)
    m.add_open_spline([u(200, 0), u(210, 20), u(230, -10), u(240, 15), u(260, 0)], degree=3)
    m.add_lwpolyline([u(0, 100) + (0,), u(30, 100) + (0.5,), u(30, 120) + (0,), u(0, 120) + (0,)],
                     format="xyb", close=True)
    m.add_text("HO", dxfattribs={"height": 5.0 / f, "insert": u(0, 150)})
    inner = d.blocks.new("IN")
    inner.add_lwpolyline([u(0, 0), u(12, 0), u(12, 6), u(0, 6)], close=True)
    inner.add_arc(u(6, 6), 6 / f, 0, 180)
    inner.add_circle(u(3, 3), 1 / f)
    outer = d.blocks.new("OUT")
    outer.add_blockref("IN", u(10, 0), dxfattribs={"rotation": 30})
    outer.add_line(u(0, -5), u(20, -5))
    m.add_blockref("OUT", u(300, 100), dxfattribs={"rotation": 20, "xscale": -1.5, "yscale": 1.5})
    d.saveas(path)
    return str(path)


def _shape(doc):
    """The contours of a document as plain data: (entity type, closed, [(segment type, ccw, points)])."""
    return [(p.extra.get("dxf_type"), c.closed,
             [(type(s).__name__, getattr(s, "ccw", None), [s.start, s.end] + [getattr(s, "center", s.start)])
              for s in c.segments])
            for p in doc.parts for c in p.contours]


def _assert_same_geometry(a, b, tol=1e-6):
    sa, sb = _shape(a), _shape(b)
    assert len(sa) == len(sb)
    for (ta, ca, ga), (tb, cb, gb) in zip(sa, sb):
        assert (ta, ca, len(ga)) == (tb, cb, len(gb))
        for (na, wa, pa), (nb, wb, pb) in zip(ga, gb):
            assert (na, wa) == (nb, wb)
            for p, q in zip(pa, pb):
                assert p == pytest.approx(q, abs=tol)
    assert a.bbox() == pytest.approx(b.bbox(), abs=tol)


def _segments(doc):
    return [len(c.segments) for p in doc.parts for c in p.contours]


# --------------------------------------------------------------------------- the header in the file
@pytest.mark.parametrize("eol", ["\n", "\r\n"])
def test_read_header_gives_the_variables_present(tmp_path, eol):
    assert U.read_header(_text_dxf(tmp_path / "a.dxf", {"$INSUNITS": 1, "$MEASUREMENT": 0}, eol)) == {
        "$INSUNITS": 1, "$MEASUREMENT": 0}
    assert U.read_header(_text_dxf(tmp_path / "b.dxf", {"$MEASUREMENT": 1}, eol)) == {"$MEASUREMENT": 1}
    assert U.read_header(_text_dxf(tmp_path / "c.dxf", {"$LUNITS": 2, "$INSUNITS": 5}, eol)) == {"$INSUNITS": 5}
    assert U.read_header(_text_dxf(tmp_path / "d.dxf", {}, eol)) == {}
    # what ezdxf writes: its own default is metres, and units= sets both variables
    assert U.read_header(_plate(tmp_path / "e.dxf", "m")) == {"$INSUNITS": 6, "$MEASUREMENT": 1}
    assert U.read_header(_plate(tmp_path / "f.dxf", "in")) == {"$INSUNITS": 1, "$MEASUREMENT": 0}
    d = ezdxf.new()
    d.saveas(tmp_path / "g.dxf")
    assert U.read_header(str(tmp_path / "g.dxf"))["$INSUNITS"] == 6


def test_file_without_header_is_not_ezdxf_metres(tmp_path):
    p = _text_dxf(tmp_path / "bare.dxf")
    assert U.read_header(p) == {}
    assert ezdxf.readfile(p).header.get("$INSUNITS", 0) == 6        # ezdxf's own default, not the file's
    assert U.drawing_units(p, ezdxf.readfile(p)) == U.DrawingUnits("mm", 1.0, "default", None, None)
    doc = import_dxf(p, placement=None)
    assert doc.bbox() == pytest.approx((0.0, 0.0, 50.0, 0.0))        # 50 mm, not 50 m
    assert doc.extra["dxf_units"] == {"unit": "mm", "scale": 1.0, "source": "default", "insunits": None,
                                      "measurement": None}


def test_r12_file_names_no_unit_and_is_read_as_mm(tmp_path):
    d = ezdxf.new("R12")
    d.modelspace().add_line((0, 0), (50, 0))
    p = str(tmp_path / "r12.dxf")
    d.saveas(p)
    assert U.read_header(p) == {}                                    # R12 has neither variable
    doc = import_dxf(p, placement=None)
    assert doc.extra["dxf_units"]["source"] == "default" and doc.bbox()[2] == pytest.approx(50.0)
    assert U.read_header(str(DATA / "dxf" / "r12_polyline.dxf")) == {}


def test_binary_dxf_takes_the_ezdxf_header(tmp_path):
    d = ezdxf.new("R2010", units=1)
    d.modelspace().add_line((0, 0), (2, 0))
    p = str(tmp_path / "bin.dxf")
    d.saveas(p, fmt="bin")
    assert U.read_header(p) is None
    assert U.drawing_units(p) == U.DrawingUnits()                    # nothing to read it with: mm
    assert U.drawing_units(p, ezdxf.readfile(p)) == U.DrawingUnits("in", 25.4, "insunits", 1, 0)
    doc = import_dxf(p, placement=None)
    assert doc.extra["dxf_units"]["unit"] == "in" and doc.bbox()[2] == pytest.approx(50.8)


def test_unreadable_path_has_no_header(tmp_path):
    assert U.read_header(str(tmp_path / "missing.dxf")) is None
    assert U.read_header(str(tmp_path)) is None                      # a folder
    assert U.drawing_units(str(tmp_path / "missing.dxf")) == U.DrawingUnits()


# --------------------------------------------------------------------------- the rule
@pytest.mark.parametrize("code", sorted(U.UNITS))
def test_resolve_takes_every_sheet_unit_from_insunits(code):
    unit, scale = U.UNITS[code]
    for measurement in (None, 0, 1):
        assert U.resolve("auto", code, measurement) == U.DrawingUnits(unit, scale, "insunits", code, measurement)


def test_unit_factors_are_mm_per_unit():
    by_unit = {unit: scale for unit, scale in U.UNITS.values()}
    assert [by_unit[u] for u in ("in", "ft", "mm", "cm", "m")] == [25.4, 304.8, 1.0, 10.0, 1000.0]
    assert by_unit["yd"] == pytest.approx(3 * 304.8) and by_unit["mil"] == pytest.approx(0.0254)
    assert by_unit["µm"] == pytest.approx(0.001) and by_unit["dm"] == pytest.approx(100.0)
    assert by_unit["US survey ft"] == pytest.approx(304.8006096, abs=1e-6)
    for unit in by_unit:                                             # every one has a name for the messages
        assert U.unit_name(unit) and not U.unit_name(unit).startswith("dxf.units")


@pytest.mark.parametrize("code", [3, 7, 11, 12, 15, 16, 17, 18, 19, 20, 24, 99, -1])
def test_resolve_reads_a_unit_no_sheet_is_drawn_in_as_mm(code):
    for measurement in (None, 0, 1):                                 # $MEASUREMENT does not count then
        assert U.resolve("auto", code, measurement) == U.DrawingUnits("mm", 1.0, "unsupported", code, measurement)


@pytest.mark.parametrize("insunits", [None, 0])
def test_resolve_without_a_unit_follows_measurement(insunits):
    assert U.resolve("auto", insunits, 0) == U.DrawingUnits("in", 25.4, "measurement", insunits, 0)
    assert U.resolve("auto", insunits, 1) == U.DrawingUnits("mm", 1.0, "default", insunits, 1)
    assert U.resolve("auto", insunits, None) == U.DrawingUnits("mm", 1.0, "default", insunits, None)
    assert U.resolve(insunits=insunits, measurement=None).unit == "mm"       # "auto" is the default policy


@pytest.mark.parametrize("unit", ["mm", "in", "cm", "m", "ft"])
def test_resolve_forced_unit_wins_over_the_header(unit):
    for insunits, measurement in ((None, None), (1, 0), (4, 1), (6, 1), (7, 1), (0, 0)):
        assert U.resolve(unit, insunits, measurement) == U.DrawingUnits(unit, CODES[unit][1], "setting",
                                                                         insunits, measurement)


@pytest.mark.parametrize("bad", ["inch", "MM", "", "furlong", None])
def test_resolve_refuses_an_unknown_policy(bad):
    with pytest.raises(ValueError):
        U.resolve(bad, 1, 0)


# --------------------------------------------------------------------------- the same geometry in mm
def test_one_inch_square_is_25_4_mm(tmp_path):
    doc = import_dxf(_plate(tmp_path / "sq.dxf", "in", 25.4, 25.4), placement=None)   # drawn 1 x 1
    assert doc.bbox() == pytest.approx((0.0, 0.0, 25.4, 25.4))
    assert doc.extra["dxf_units"] == {"unit": "in", "scale": 25.4, "source": "insunits", "insunits": 1,
                                      "measurement": 0}


@pytest.mark.parametrize("mode", MODES)
@pytest.mark.parametrize("unit", ["in", "cm", "m", "ft"])
def test_drawing_in_another_unit_imports_like_its_mm_twin(tmp_path, unit, mode):
    mm = import_dxf(_drawing(tmp_path / "mm.dxf", "mm"), mode=mode)
    other = import_dxf(_drawing(tmp_path / f"{unit}.dxf", unit), mode=mode)
    assert mm.extra["dxf_units"]["scale"] == 1.0 and other.extra["dxf_units"]["scale"] == CODES[unit][1]
    assert other.extra["dxf_units"]["unit"] == unit and other.extra["dxf_units"]["source"] == "insunits"
    assert len(mm.parts) == len(other.parts) >= 10
    types = {p.extra.get("dxf_type") for p in mm.parts}
    assert {"LINE", "ARC", "CIRCLE", "ELLIPSE", "SPLINE", "LWPOLYLINE", "TEXT"} <= types
    _assert_same_geometry(mm, other)
    x0, y0, x1, y1 = mm.bbox()
    assert x1 - x0 > 300 and y1 - y0 > 150                           # mm, as drawn (not x 1000, not / 25.4)
    # the text keeps its place and its height, the moved drawing its offset
    (ta,), (tb,) = mm.extra["texts"], other.extra["texts"]
    assert tb["insert"] == pytest.approx(ta["insert"], abs=1e-6) and tb["height"] == pytest.approx(ta["height"])
    assert ta["height"] == pytest.approx(5.0)
    assert other.extra["placement_offset"] == pytest.approx(mm.extra["placement_offset"], abs=1e-6)


@pytest.mark.parametrize("mode", MODES)
def test_unit_drawing_without_placement_keeps_its_mm_coordinates(tmp_path, mode):
    mm = import_dxf(_drawing(tmp_path / "mm.dxf", "mm"), placement=None, mode=mode)
    inch = import_dxf(_drawing(tmp_path / "in.dxf", "in"), placement=None, mode=mode)
    _assert_same_geometry(mm, inch)
    circles = [c for p in inch.parts if p.extra.get("dxf_type") == "CIRCLE" for c in p.contours]
    centers = sorted(c.segments[0].center for c in circles)
    assert centers[0] == pytest.approx((30.0, 25.0), abs=1e-6)       # the model-space circle, where drawn


def test_points_are_scaled_with_the_drawing(tmp_path):
    d = ezdxf.new("R2010", units=1)
    d.modelspace().add_point((1, 2))
    d.modelspace().add_line((0, 0), (4, 0))
    p = str(tmp_path / "pt.dxf")
    d.saveas(p)
    assert import_dxf(p, placement=None).extra["points"] == [pytest.approx((25.4, 50.8))]
    assert import_dxf(p, placement=None, units="mm").extra["points"] == [pytest.approx((1.0, 2.0))]


def _gap(path, unit, gap_mm):
    """Two collinear lines whose ends are ``gap_mm`` apart, drawn in ``unit``."""
    code, f = CODES[unit]
    d = ezdxf.new("R2010", units=code)
    d.modelspace().add_line((0, 0), (50 / f, 0))
    d.modelspace().add_line(((50 + gap_mm) / f, 0), (100 / f, 0))
    d.saveas(path)
    return str(path)


@pytest.mark.parametrize("mode", MODES)
@pytest.mark.parametrize("unit", ["in", "m"])
@pytest.mark.parametrize("gap_mm", [0.0, 0.05, 0.254, 1.0])
def test_join_tolerance_is_in_mm_after_scaling(tmp_path, gap_mm, unit, mode):
    """The ends are joined (or not) like in the mm drawing: 0.254 mm is 0.01 in, far inside the
    tolerance if it were taken in drawing units, and 0.05 mm is 0.00005 m."""
    mm = import_dxf(_gap(tmp_path / "mm.dxf", "mm", gap_mm), placement=None, mode=mode)
    other = import_dxf(_gap(tmp_path / "u.dxf", unit, gap_mm), placement=None, mode=mode)
    assert _segments(other) == _segments(mm)
    assert len(other.parts) == len(mm.parts)


@pytest.mark.parametrize("mode", MODES)
def test_join_gap_of_a_hundredth_inch_is_what_the_mm_drawing_makes_of_it(tmp_path, mode):
    mm = import_dxf(_gap(tmp_path / "mm.dxf", "mm", 0.254), placement=None, mode=mode)
    closed = import_dxf(_gap(tmp_path / "mm0.dxf", "mm", 0.0), placement=None, mode=mode)
    assert _segments(mm) != _segments(closed)                        # 0.254 mm is a gap in mm ...
    inch = _gap(tmp_path / "in.dxf", "in", 0.254)
    assert _segments(import_dxf(inch, placement=None, mode=mode)) == _segments(mm)   # ... and in inches
    # read as plain numbers the same file has a 0.01 gap, which is joined: the scaling comes first
    assert _segments(import_dxf(inch, placement=None, mode=mode, units="mm")) == _segments(closed)


# --------------------------------------------------------------------------- forced units, the policy
@pytest.mark.parametrize("mode", MODES)
def test_units_argument_forces_the_unit(tmp_path, mode):
    p = _plate(tmp_path / "mm.dxf", "mm")                            # the header says mm
    assert import_dxf(p, placement=None, mode=mode).bbox() == pytest.approx((0, 0, 100, 50))
    for unit, (_code, f) in CODES.items():
        doc = import_dxf(p, placement=None, mode=mode, units=unit)
        assert doc.bbox() == pytest.approx((0, 0, 100 * f, 50 * f))
        assert doc.extra["dxf_units"] == {"unit": unit, "scale": f, "source": "setting", "insunits": 4,
                                          "measurement": 1}
    q = _plate(tmp_path / "in.dxf", "in")                            # drawn 3.937 x 1.969
    plain = import_dxf(q, placement=None, mode=mode, units="mm")
    assert plain.bbox() == pytest.approx((0, 0, 100 / 25.4, 50 / 25.4))
    assert import_dxf(q, placement=None, mode=mode, units="auto").bbox() == pytest.approx((0, 0, 100, 50))
    with pytest.raises(ValueError):
        import_dxf(q, mode=mode, units="furlong")


def test_set_policy_returns_the_previous_and_refuses_unknown_values(policy):
    assert U.policy() == "auto"                                      # every test starts with the default
    assert policy("in") == "auto" and U.policy() == "in"
    assert policy("mm") == "in" and U.policy() == "mm"
    for bad in ("inch", "MM", "furlong", 4):
        with pytest.raises(ValueError):
            policy(bad)
        assert U.policy() == "mm"                                    # nothing changed
    assert policy(None) == "mm" and U.policy() == "auto"             # None and "" are "auto"
    policy("ft")
    assert policy("") == "ft" and U.policy() == "auto"
    assert U.POLICIES == ("auto", "mm", "in", "cm", "m", "ft")


def test_policy_in_force_is_the_unit_of_imports_that_name_none(tmp_path, policy):
    p = _plate(tmp_path / "mm.dxf", "mm")
    policy("in")
    assert import_dxf(p, placement=None).bbox() == pytest.approx((0, 0, 2540, 1270))
    assert U.drawing_units(p).source == "setting"
    auto = import_dxf(p, placement=None, units="auto")               # the argument wins
    assert auto.bbox() == pytest.approx((0, 0, 100, 50))
    assert U.drawing_units(p, units="auto").source == "insunits"
    policy("auto")
    assert import_dxf(p, placement=None).bbox() == pytest.approx((0, 0, 100, 50))


def test_policy_fixture_put_the_default_back():
    assert U.policy() == "auto"


# --------------------------------------------------------------------------- what the operator is told
def _note(path, **kw):
    doc = import_dxf(path, **kw)
    return doc.extra["dxf_units"], U.note(doc.extra["dxf_units"])


def test_note_for_mm_drawings_is_empty(tmp_path):
    assert _note(_plate(tmp_path / "mm.dxf", "mm")) == (
        {"unit": "mm", "scale": 1.0, "source": "insunits", "insunits": 4, "measurement": 1}, "")
    info, text = _note(_text_dxf(tmp_path / "bare.dxf"))
    assert (info["source"], text) == ("default", "")
    info, text = _note(_plate(tmp_path / "unitless.dxf", "mm", insunits=0))      # $MEASUREMENT 1: metric
    assert (info["unit"], info["source"], info["insunits"], text) == ("mm", "default", 0, "")


def test_note_for_a_scaled_drawing_names_unit_and_factor(tmp_path):
    info, text = _note(_plate(tmp_path / "in.dxf", "in"))
    assert info == {"unit": "in", "scale": 25.4, "source": "insunits", "insunits": 1, "measurement": 0}
    assert text == "drawn in inches, scaled ×25.4 to mm"
    assert _note(_plate(tmp_path / "cm.dxf", "cm"))[1] == "drawn in centimetres, scaled ×10 to mm"
    assert _note(_plate(tmp_path / "m.dxf", "m"))[1] == "drawn in metres, scaled ×1000 to mm"
    assert _note(_plate(tmp_path / "ft.dxf", "ft"))[1] == "drawn in feet, scaled ×304.8 to mm"
    assert U.note(U.resolve("auto", 9, 1)) == "drawn in mils, scaled ×0.0254 to mm"
    assert U.note(U.resolve("auto", 1, 0)) == text                   # the dataclass or its dict


def test_note_for_assumed_inches_says_it_is_an_assumption(tmp_path):
    for name, p in (("zero.dxf", _plate(tmp_path / "zero.dxf", "in", insunits=0)),            # unitless
                    ("none.dxf", _text_dxf(tmp_path / "none.dxf", {"$MEASUREMENT": 0}))):     # not named
        info, text = _note(p)
        assert (info["unit"], info["scale"], info["source"]) == ("in", 25.4, "measurement"), name
        assert info["measurement"] == 0
        assert "names no drawing unit" in text and "imperial drawing" in text
        assert "read as inches, scaled ×25.4 to mm" in text and "DXF drawing unit" in text
    assert import_dxf(str(tmp_path / "none.dxf"), placement=None).bbox()[2] == pytest.approx(50 * 25.4)


def test_note_for_a_unit_no_sheet_is_drawn_in(tmp_path):
    p = _plate(tmp_path / "km.dxf", "mm", insunits=7)                # kilometres
    info, text = _note(p)
    assert info == {"unit": "mm", "scale": 1.0, "source": "unsupported", "insunits": 7, "measurement": 1}
    assert "unit code 7" in text and text.endswith("read as mm")
    assert import_dxf(p, placement=None).bbox() == pytest.approx((0, 0, 100, 50))


def test_note_for_forced_units(tmp_path):
    mm, inch = _plate(tmp_path / "mm.dxf", "mm"), _plate(tmp_path / "in.dxf", "in")
    bare = _text_dxf(tmp_path / "bare.dxf")
    # the same unit as the file's: nothing to say
    assert _note(mm, units="mm")[1] == "" and _note(inch, units="in")[1] == ""
    assert _note(bare, units="mm")[1] == ""                          # no unit named, read as mm
    # another one: what was done and what the file says
    info, text = _note(inch, units="mm")
    assert (info["unit"], info["scale"], info["source"], info["insunits"]) == ("mm", 1.0, "setting", 1)
    assert text == "read as mm (Settings > Import and export > DXF drawing unit); the file says inches"
    assert _note(mm, units="in")[1] == ("read as inches, scaled ×25.4 to mm (Settings > Import and export > "
                                        "DXF drawing unit); the file says mm")
    assert _note(inch, units="cm")[1].endswith("the file says inches")
    # the file names none
    assert _note(bare, units="in")[1] == ("read as inches, scaled ×25.4 to mm (Settings > Import and export > "
                                          "DXF drawing unit); the file names no unit")


def test_note_of_other_values_is_empty():
    assert U.note(None) == "" and U.note("in") == "" and U.note({}) == ""
    assert U.note(U.DrawingUnits()) == ""


# --------------------------------------------------------------------------- INSERT boxes, parts
def test_insert_boxes_times_the_drawing_factor(tmp_path):
    (mm,) = insert_boxes(_drawing(tmp_path / "mm.dxf", "mm"))
    inch = _drawing(tmp_path / "in.dxf", "in")
    (raw,) = insert_boxes(inch)
    (scaled,) = insert_boxes(inch, scale=25.4)
    assert raw.bbox == pytest.approx(tuple(v / 25.4 for v in mm.bbox))          # drawing units
    assert scaled.bbox == pytest.approx(mm.bbox, abs=1e-6)
    (moved,) = insert_boxes(inch, (5.0, 7.0), scale=25.4)                        # the offset is in mm
    assert moved.bbox == pytest.approx((mm.bbox[0] + 5, mm.bbox[1] + 7, mm.bbox[2] + 5, mm.bbox[3] + 7), abs=1e-6)
    assert (scaled.block, raw.block) == ("OUT", "OUT")


def test_block_parts_of_an_inch_drawing_are_the_mm_ones(tmp_path):
    from mlaser.services.parts import RecognitionRules, recognize

    def blocks(path, unit):
        code, f = CODES[unit]
        d = ezdxf.new("R2010", units=code)
        blk = d.blocks.new("TAB")
        blk.add_lwpolyline([(0, 0), (40 / f, 0), (40 / f, 20 / f), (0, 20 / f)], close=True)
        blk.add_circle((10 / f, 10 / f), 3 / f)
        msp = d.modelspace()
        for k in range(3):
            msp.add_blockref("TAB", (100 * k / f, 0), dxfattribs={"rotation": 30 * k})
        msp.add_lwpolyline([(500 / f, 500 / f), (520 / f, 500 / f), (520 / f, 520 / f)], close=True)   # in no block
        path.parent.mkdir()
        d.saveas(path)
        return recognize(import_dxf(str(path)), RecognitionRules(mode="block"))
    mm, inch = blocks(tmp_path / "mm" / "tabs.dxf", "mm"), blocks(tmp_path / "in" / "tabs.dxf", "in")
    assert {g.name: (g.quantity, g.block) for g in mm.groups}["TAB"] == (3, "TAB") and mm.count == 4
    assert [(g.name, g.quantity, g.block, g.holes) for g in inch.groups] == [
        (g.name, g.quantity, g.block, g.holes) for g in mm.groups]
    for a, b in zip(inch.groups, mm.groups):
        assert a.size == pytest.approx(b.size, abs=1e-6) and a.area == pytest.approx(b.area)


# --------------------------------------------------------------------------- the setting
def test_setting_becomes_the_policy(tmp_path, policy):
    from mlaser.services.config import ConfigService
    from mlaser.ui import settings_apply
    cfg = ConfigService(tmp_path / "config.json")
    assert cfg.get("import.dxf_unit") == "auto" and settings_apply.apply_dxf_unit(cfg) == "auto"
    for value in U.POLICIES:
        cfg.set("import.dxf_unit", value)
        assert settings_apply.apply_dxf_unit(cfg) == value and U.policy() == value
    policy("in")
    cfg.values["import.dxf_unit"] = "furlong"                         # a config.json edited by hand
    assert settings_apply.apply_dxf_unit(cfg) == "auto" and U.policy() == "auto"
    policy("in")
    cfg.values["import.dxf_unit"] = ""
    assert settings_apply.apply_dxf_unit(cfg) == "auto"


def test_setting_choices_are_the_policies_everywhere():
    from mlaser import i18n
    from mlaser.cli import common as C
    from mlaser.services import settings_catalog as SC
    from mlaser.services.config import ConfigService
    entry = SC.BY_KEY["import.dxf_unit"]
    assert tuple(v for v, _label in entry.choices) == U.POLICIES == C.DXF_UNITS
    s = ConfigService(load=False).setting("import.dxf_unit")
    assert s.options == U.POLICIES and s.default == "auto" and s.kind == "str"
    labels = [i18n.tr(label) for _v, label in entry.choices]
    assert labels[0].startswith("Automatic") and len(set(labels)) == len(labels)
    assert not [t for t in labels if t.startswith("settings.opt.")]  # every choice has its text
    assert i18n.tr("settings.key.import.dxf_unit") == "DXF drawing unit"


# --------------------------------------------------------------------------- the Nest part list
def test_nest_parts_note_the_drawing_that_was_scaled(tmp_path):
    from mlaser.services import orders as O
    inch, mm = _plate(tmp_path / "plate_in.dxf", "in"), _plate(tmp_path / "plate_mm.dxf", "mm")
    notes: list[str] = []
    lines = [O.OrderLine(inch, 2), O.OrderLine(mm, 1), O.OrderLine(inch, 3)]
    parts, problems = O.nest_parts_for(lines, notes=notes)
    assert notes == ["plate_in.dxf: drawn in inches, scaled ×25.4 to mm"]        # once per file, none for mm
    assert problems == [] and [(p.name, p.quantity) for p in parts] == [("plate_in", 2), ("plate_mm", 1),
                                                                        ("plate_in", 3)]
    for p in parts:                                                  # both are the 100 x 50 mm plate
        x0, y0, x1, y1 = Document(parts=p.parts).bbox()
        assert (x1 - x0, y1 - y0) == pytest.approx((100.0, 50.0))
    assert O.nest_parts_for(lines)[1] == []                          # the notes are no problems
    assert O.units_note(mm, O.load_drawing(mm)) == "" and O.units_note(inch, None) == ""
    assert O.units_note(inch, O.load_drawing(inch)) == notes[0]


def test_nest_parts_follow_the_policy(tmp_path, policy):
    from mlaser.services import orders as O
    mm = _plate(tmp_path / "plate_mm.dxf", "mm")
    policy("in")
    notes: list[str] = []
    (part,), _problems = O.nest_parts_for([O.OrderLine(mm, 1)], notes=notes)
    x0, y0, x1, y1 = Document(parts=part.parts).bbox()
    assert (x1 - x0, y1 - y0) == pytest.approx((2540.0, 1270.0))
    assert len(notes) == 1 and notes[0].startswith("plate_mm.dxf: read as inches, scaled ×25.4 to mm")


# --------------------------------------------------------------------------- the CLI
@pytest.fixture
def cli_run(tmp_path, monkeypatch):
    """``mlaser`` with ``--json`` in its own data and config folders; the run's unit is forgotten after."""
    from mlaser import cli
    from mlaser.cli import common as C
    monkeypatch.setenv("MLASER_DATA_DIR", str(tmp_path / "data"))
    monkeypatch.setenv("MLASER_CONFIG_DIR", str(tmp_path / "config"))

    def run(*argv):
        out = io.StringIO()
        code = cli.main(list(argv) + ["--json"], out=out, err=io.StringIO())
        return code, json.loads(out.getvalue().strip().splitlines()[-1])
    try:
        yield run
    finally:
        C.set_dxf_unit(None)


def test_cli_dxf_unit_scales_the_drawing(tmp_path, cli_run):
    gear = str(DATA / "dxf" / "gear.dxf")                            # the header says mm
    _code, res = cli_run("validate", gear)
    size = res["document"]["size_mm"]
    assert size == pytest.approx([92.0, 92.0])
    assert cli_run("validate", gear, "--dxf-unit", "auto")[1]["document"]["size_mm"] == size
    assert cli_run("validate", gear, "--dxf-unit", "mm")[1]["document"]["size_mm"] == size
    _code, res = cli_run("validate", gear, "--dxf-unit", "in")
    assert res["document"]["size_mm"] == pytest.approx([v * 25.4 for v in size], abs=1e-3)
    assert res["units"] == "mm"
    assert cli_run("validate", gear)[1]["document"]["size_mm"] == size            # the option is per run


def test_cli_reads_an_inch_drawing_in_mm_by_default(tmp_path, cli_run):
    inch = _plate(tmp_path / "plate_in.dxf", "in")
    assert cli_run("validate", inch)[1]["document"]["size_mm"] == pytest.approx([100.0, 50.0], abs=1e-3)
    _code, res = cli_run("validate", inch, "--dxf-unit", "mm")       # as the plain numbers
    assert res["document"]["size_mm"] == pytest.approx([100 / 25.4, 50 / 25.4], abs=1e-3)
    out = tmp_path / "plate.chf"
    code, res = cli_run("convert", inch, str(out))
    assert code == 0 and res["document"]["size_mm"] == pytest.approx([100.0, 50.0], abs=1e-3)


def test_cli_takes_the_unit_from_the_config_and_refuses_unknown_ones(tmp_path, cli_run):
    from mlaser.cli import EXIT_USAGE
    mm = _plate(tmp_path / "plate_mm.dxf", "mm")
    cfg = tmp_path / "shop.json"
    cfg.write_text(json.dumps({"version": 1, "values": {"import.dxf_unit": "cm"}}), "utf-8")
    assert cli_run("validate", mm, "--config", str(cfg))[1]["document"]["size_mm"] == pytest.approx([1000.0, 500.0])
    _code, res = cli_run("validate", mm, "--config", str(cfg), "--dxf-unit", "auto")   # the option wins
    assert res["document"]["size_mm"] == pytest.approx([100.0, 50.0])
    cfg.write_text(json.dumps({"version": 1, "values": {"import.dxf_unit": "furlong"}}), "utf-8")
    assert cli_run("validate", mm, "--config", str(cfg))[1]["document"]["size_mm"] == pytest.approx([100.0, 50.0])
    code, res = cli_run("validate", mm, "--dxf-unit", "furlong")
    assert code == EXIT_USAGE and not res["ok"]


def test_cli_unit_does_not_depend_on_the_process_policy(tmp_path, cli_run, policy):
    policy("in")                                                     # a window of the same process
    gear = str(DATA / "dxf" / "gear.dxf")
    assert cli_run("validate", gear)[1]["document"]["size_mm"] == pytest.approx([92.0, 92.0])
    assert U.policy() == "in"                                        # ... and the CLI leaves it alone


# --------------------------------------------------------------------------- the shipped fixtures
FIXTURES = sorted(DATA.rglob("*.dxf"))


def test_there_are_fixtures():
    assert len(FIXTURES) >= 11


@pytest.mark.parametrize("mode", MODES)
@pytest.mark.parametrize("path", FIXTURES, ids=lambda p: p.name)
def test_fixture_is_in_mm_whatever_the_policy(path, mode, tmp_path):
    """The fixtures are mm drawings and say so (or name no unit): "auto" and "mm" give the same
    document, byte for byte as .chf."""
    auto, mm = import_dxf(str(path), mode=mode, units="auto"), import_dxf(str(path), mode=mode, units="mm")
    assert auto.extra["dxf_units"]["unit"] == "mm" and auto.extra["dxf_units"]["scale"] == 1.0
    assert auto.extra["dxf_units"]["source"] in ("insunits", "default")
    assert auto.bbox() == mm.bbox() and len(auto.parts) == len(mm.parts)
    assert dumps_chf(auto) == dumps_chf(mm)
    assert U.note(auto.extra["dxf_units"]) == ""
    # ... and a copy that says inches is 25.4 times the size (the importer follows the header)
    if U.read_header(str(path)).get("$INSUNITS") == 4:
        raw = path.read_bytes()
        eol = b"\r\n" if b"\r\n" in raw[:200] else b"\n"
        head, sep, tail = raw.partition(b"$INSUNITS" + eol)
        code, _, rest = tail.partition(eol)                          # the group code line (70)
        value, _, rest = rest.partition(eol)
        assert sep and value.strip() == b"4"
        inch = tmp_path / path.name
        inch.write_bytes(head + sep + code + eol + value.replace(b"4", b"1") + eol + rest)
        b0, b1 = mm.bbox(), import_dxf(str(inch), mode=mode).bbox()
        assert (b1[2] - b1[0], b1[3] - b1[1]) == pytest.approx(((b0[2] - b0[0]) * 25.4, (b0[3] - b0[1]) * 25.4),
                                                               rel=1e-3)   # (curves get more chords)
