"""The drawing unit of a DXF file, and its factor to mm.

A DXF holds plain numbers; the header says what one of them is (``$INSUNITS``: 1 = inches,
4 = millimetres ...).  The application works in mm, so an inch drawing read as it stands comes
out 25.4 times too small.  :func:`import_dxf <mlaser.io.dxf_import.import_dxf>` scales the
drawing to mm with the factor found here, before chaining and flattening (their tolerances are
in mm).

**The rule** (:func:`resolve`, policy ``"auto"``):

1. ``$INSUNITS`` names a usable unit (:data:`UNITS`): that unit.
2. ``$INSUNITS`` is absent or 0 (unitless) and ``$MEASUREMENT`` is 0 (imperial): inches.  This is
   an assumption (the variable only says which hatch and linetype files the drawing uses) and
   is reported as one.
3. Otherwise: mm.  A ``$INSUNITS`` that no sheet is drawn in (kilometres, light years ...) is
   read as mm too and reported.

Any other policy (``"mm"``, ``"in"``, ``"cm"``, ``"m"``, ``"ft"``) is the unit of every drawing,
whatever the file says: for files whose header is wrong (``ezdxf.new()`` writes metres unless
the script sets the unit), and ``"mm"`` is what the original program does (it ignores
``$INSUNITS``; docs/re/cam.md "Units"), so the parity captures and the goldens are made with it.

The policy in force (:func:`policy`) is process-wide, like the import profile
(:func:`mlaser.parity_ports.active_profile`): the application sets it from the setting
``import.dxf_unit`` (default ``"auto"``), so every import path follows it without each caller
passing it on.

The header is read from the file itself (:func:`read_header`), not from ezdxf's header object:
ezdxf gives a file without a HEADER section its own defaults (``$INSUNITS`` 6 = metres).
"""
from __future__ import annotations

from dataclasses import asdict, dataclass
from typing import Any, Optional

__all__ = ["UNITS", "POLICIES", "DrawingUnits", "read_header", "resolve", "drawing_units", "policy",
           "set_policy", "unit_name", "note"]

#: $INSUNITS code -> (unit, mm per drawing unit).  The units a sheet-metal drawing is made in;
#: the others (miles, kilometres, ångström, astronomical units ...) are read as mm and reported.
UNITS: dict[int, tuple[str, float]] = {
    1: ("in", 25.4),
    2: ("ft", 304.8),
    4: ("mm", 1.0),
    5: ("cm", 10.0),
    6: ("m", 1000.0),
    8: ("µin", 25.4e-6),
    9: ("mil", 0.0254),
    10: ("yd", 914.4),
    13: ("µm", 1e-3),
    14: ("dm", 100.0),
    21: ("US survey ft", 1200.0 / 3937.0 * 1000.0),
    22: ("US survey in", 100.0 / 3937.0 * 1000.0),
    23: ("US survey yd", 3600.0 / 3937.0 * 1000.0),
}
#: the units a policy can force (the setting's choices after "auto")
_FORCED = {"mm": 1.0, "in": 25.4, "cm": 10.0, "m": 1000.0, "ft": 304.8}
POLICIES = ("auto",) + tuple(_FORCED)

_HEADER_VARS = (b"$INSUNITS", b"$MEASUREMENT")
_HEADER_MAX_TAGS = 200_000          # untrusted input: a header is a few hundred tags


@dataclass(frozen=True)
class DrawingUnits:
    """What one drawing unit of a DXF file is."""

    unit: str = "mm"                    # "mm", "in" ... (:data:`UNITS`)
    scale: float = 1.0                  # mm per drawing unit
    #: where the unit comes from: "insunits" | "measurement" (assumed) | "default" (the file
    #: does not say) | "unsupported" ($INSUNITS is no sheet unit: mm) | "setting" (forced)
    source: str = "default"
    insunits: Optional[int] = None      # $INSUNITS as in the file (None: absent)
    measurement: Optional[int] = None   # $MEASUREMENT as in the file (None: absent)

    def as_dict(self) -> dict:
        return asdict(self)


def read_header(path: str) -> Optional[dict[str, int]]:
    """``$INSUNITS`` / ``$MEASUREMENT`` as they stand in the HEADER section of the text DXF
    ``path`` (only the ones present).  None for a binary DXF or an unreadable file: the caller
    then takes ezdxf's header."""
    out: dict[str, int] = {}
    try:
        with open(path, "rb") as f:
            if f.read(18) == b"AutoCAD Binary DXF":
                return None
            f.seek(0)
            section, in_header, want = False, False, None
            for _ in range(_HEADER_MAX_TAGS):
                code, value = f.readline().strip(), f.readline()
                if not value:
                    break
                value = value.strip()
                if code == b"0":
                    if value == b"SECTION":
                        section = True
                        continue
                    if in_header or value == b"EOF":      # ENDSEC of the header (or anything else)
                        break
                elif section and code == b"2":
                    if value.upper() != b"HEADER":         # the header is the first section or absent
                        break
                    in_header = True
                elif in_header and code == b"9":
                    want = value.upper() if value.upper() in _HEADER_VARS else None
                elif in_header and want is not None and code == b"70":
                    try:
                        out[want.decode("ascii")] = int(float(value))
                    except ValueError:
                        pass
                    want = None
                section = False
    except OSError:
        return None
    return out


def resolve(policy: str = "auto", insunits: Optional[int] = None,
            measurement: Optional[int] = None) -> DrawingUnits:
    """The drawing unit under ``policy`` for a file with these header values (module docstring)."""
    if policy not in POLICIES:
        raise ValueError(f"unknown DXF unit {policy!r} (use {', '.join(POLICIES)})")
    if policy != "auto":
        return DrawingUnits(policy, _FORCED[policy], "setting", insunits, measurement)
    if insunits:
        if insunits in UNITS:
            unit, scale = UNITS[insunits]
            return DrawingUnits(unit, scale, "insunits", insunits, measurement)
        return DrawingUnits("mm", 1.0, "unsupported", insunits, measurement)
    if measurement == 0:
        return DrawingUnits("in", 25.4, "measurement", insunits, measurement)
    return DrawingUnits("mm", 1.0, "default", insunits, measurement)


def _int(v: Any) -> Optional[int]:
    try:
        return None if v is None else int(v)
    except (TypeError, ValueError):
        return None


def drawing_units(path: str, dxf: Any = None, units: Optional[str] = None) -> DrawingUnits:
    """The drawing unit of the file ``path`` (``dxf``: its loaded ezdxf document, used for a
    binary DXF); ``units``: a policy, None for the one in force (:func:`policy`)."""
    hdr = read_header(path)
    if hdr is None:
        hdr = {}
        header = getattr(dxf, "header", None)
        if header is not None:
            for name in ("$INSUNITS", "$MEASUREMENT"):
                try:
                    if name in header:
                        hdr[name] = header.get(name)
                except Exception:  # noqa: BLE001 - a broken header variable: as if absent
                    pass
    return resolve(units if units is not None else policy(), _int(hdr.get("$INSUNITS")),
                   _int(hdr.get("$MEASUREMENT")))


# --------------------------------------------------------------------------- the policy in force
_state = {"policy": "auto"}


def policy() -> str:
    """The unit policy of imports that do not name one (``"auto"`` unless the application set
    another from ``import.dxf_unit``)."""
    return _state["policy"]


def set_policy(value: Optional[str]) -> str:
    """Set the policy in force (None or "" = ``"auto"``); returns the previous one.  An unknown
    value is a ValueError and changes nothing."""
    value = value or "auto"
    if value not in POLICIES:
        raise ValueError(f"unknown DXF unit {value!r} (use {', '.join(POLICIES)})")
    old, _state["policy"] = _state["policy"], value
    return old


# --------------------------------------------------------------------------- messages
#: unit -> its name in the string catalogue (``dxf.units.name.<slug>``)
_NAME_KEYS = {"in": "in", "ft": "ft", "mm": "mm", "cm": "cm", "m": "m", "µin": "uin", "mil": "mil", "yd": "yd",
              "µm": "um", "dm": "dm", "US survey ft": "survey_ft", "US survey in": "survey_in",
              "US survey yd": "survey_yd"}


def _factor(scale: float) -> str:
    return f"{scale:.6g}"


def unit_name(unit: str) -> str:
    """The name of a unit for messages ("inches"), in the current language."""
    from mlaser import i18n
    slug = _NAME_KEYS.get(unit)
    return i18n.tr(f"dxf.units.name.{slug}") if slug else str(unit)


def note(units: Any) -> str:
    """What the operator should know about the units of an import, "" when there is nothing to
    say (a mm drawing read as mm).  ``units``: a :class:`DrawingUnits` or its dict
    (``Document.extra["dxf_units"]``)."""
    from mlaser import i18n
    if isinstance(units, DrawingUnits):
        units = units.as_dict()
    if not isinstance(units, dict):
        return ""
    unit, scale, source = str(units.get("unit", "mm")), float(units.get("scale", 1.0) or 1.0), units.get("source")
    name, factor, ins = unit_name(unit), _factor(scale), units.get("insunits")
    if source == "setting":
        said = UNITS.get(ins or 0, ("", 0.0))[0]
        if said == unit or (scale == 1.0 and not said):
            return ""                                        # the file says the same (or nothing, and mm)
        if not said:
            return i18n.tr("dxf.units.forced_unnamed", unit=name, factor=factor)
        return i18n.tr("dxf.units.forced" if scale == 1.0 else "dxf.units.forced_scaled", unit=name,
                       factor=factor, said=unit_name(said))
    if source == "unsupported":
        return i18n.tr("dxf.units.unsupported", code=ins)
    if source == "measurement":
        return i18n.tr("dxf.units.assumed", unit=name, factor=factor)
    if scale == 1.0:
        return ""
    return i18n.tr("dxf.units.scaled", unit=name, factor=factor)
