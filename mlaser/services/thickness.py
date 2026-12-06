"""Whether two sheet thicknesses are the same stock (Qt-free).

A sheet is sold under more than one number: 3/16 in plate is 0.1875 in on the drawing and
0.190 in on the supplier's list, 11 gauge is 3.04 mm and is bought as 3 mm, 0.080 in aluminium
is 2 mm.  The cutting values are the same, so a technology record, a sheet and a remnant whose
thicknesses differ by a few percent are one material:

==========================  ==========  ==========================  ==========
same stock                  difference  different stock             difference
==========================  ==========  ==========================  ==========
3/16 in / 0.190 in          1.3 %       1/8 in / 11 gauge           4.3 %
11 gauge / 3 mm             1.3 %       3/16 in / 5 mm              4.8 %
16 gauge / 1.5 mm           1.3 %       14 gauge / 2 mm             5.2 %
0.080 in / 2 mm             1.6 %       1/8 in / 3 mm               5.5 %
0.100 in / 2.5 mm           1.6 %       1/4 in / 6 mm               5.5 %
10 gauge / 3.5 mm           2.4 %       12 gauge / 2.5 mm           5.9 %
==========================  ==========  ==========================  ==========

**The rule** (:func:`same`): two thicknesses match when they differ by no more than the
tolerance, a percentage of the thicker one (default :data:`DEFAULT_PCT` = 3 %, between the two
columns above), and never less than :data:`MIN_MM` (0.01 mm: what the comparison was before
there was a tolerance).  :func:`nearest` keeps the candidates closest to a thickness, so a
record for exactly this thickness wins over one that only matches by tolerance.

The tolerance in force is process-wide, like the DXF unit policy
(:func:`mlaser.io.dxf_units.policy`): the application sets it from the setting
``material.thickness_tolerance_pct`` (:data:`SETTING`), so the sheet check, the technology
lookup of Nest and Orders, the remnant list and the command line all use one value.
"""
from __future__ import annotations

from typing import Any, Callable, Iterable, Optional, TypeVar

__all__ = ["SETTING", "DEFAULT_PCT", "MAX_PCT", "MIN_MM", "tolerance_pct", "set_tolerance_pct", "tolerance_mm",
           "same", "nearest", "apply_config"]

#: the setting that holds the tolerance (percent of the thickness)
SETTING = "material.thickness_tolerance_pct"
DEFAULT_PCT = 3.0
#: the largest tolerance that can be set: above it neighbouring gauges would count as one
MAX_PCT = 10.0
#: thicknesses this close always match (rounding of a typed or stored value)
MIN_MM = 0.01

T = TypeVar("T")
_state = {"pct": DEFAULT_PCT}


def tolerance_pct() -> float:
    """The tolerance in force, in percent of the thickness."""
    return _state["pct"]


def set_tolerance_pct(value: Optional[float]) -> float:
    """Set the tolerance in force (None = the default); returns the previous one.  A value
    outside 0 .. :data:`MAX_PCT` is a ValueError and changes nothing."""
    pct = DEFAULT_PCT if value is None else float(value)
    if not 0.0 <= pct <= MAX_PCT:              # (a NaN fails both comparisons)
        raise ValueError(f"thickness tolerance {value!r} % is outside 0 .. {MAX_PCT:g} %")
    old, _state["pct"] = _state["pct"], pct
    return old


def apply_config(cfg: Any) -> float:
    """The tolerance of the configuration ``cfg`` (:data:`SETTING`) as the one in force; a
    value that does not fit counts as the default.  Returns the tolerance now in force."""
    try:
        set_tolerance_pct(cfg.get(SETTING, DEFAULT_PCT))
    except (TypeError, ValueError):
        set_tolerance_pct(None)
    return tolerance_pct()


def tolerance_mm(a: float, b: Optional[float] = None, pct: Optional[float] = None) -> float:
    """How far apart (mm) the thicknesses ``a`` and ``b`` may be and still match."""
    p = tolerance_pct() if pct is None else float(pct)
    top = max(abs(float(a or 0.0)), abs(float(b if b is not None else a) or 0.0))
    return max(MIN_MM, top * p / 100.0)


def same(a: float, b: float, pct: Optional[float] = None) -> bool:
    """Whether the thicknesses ``a`` and ``b`` (mm) are the same stock (module docstring)."""
    a, b = float(a or 0.0), float(b or 0.0)
    return abs(a - b) <= tolerance_mm(a, b, pct) + 1e-12


def nearest(items: Iterable[T], thickness_mm: float, key: Callable[[T], float],
            pct: Optional[float] = None) -> list[T]:
    """The ``items`` whose thickness (``key(item)``, mm) matches ``thickness_mm``, the closest
    ones only: with records for 4.76 mm and 4.83 mm a 4.83 mm sheet gets the second, a 4.8 mm
    sheet the nearer one, and several records of one thickness (gas, nozzle) all stay."""
    want = float(thickness_mm or 0.0)
    close = [(abs(float(key(it)) - want), it) for it in items if same(key(it), want, pct)]
    if not close:
        return []
    best = min(d for d, _it in close)
    return [it for d, it in close if d <= best + 1e-9]
