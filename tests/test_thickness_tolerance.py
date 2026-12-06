"""Thickness tolerance of the material matching (mlaser.services.thickness): sheet sold as
0.190 in is the 3/16 in (0.1875 in) stock, 1/8 in is not 3 mm; the sheet check, the remnant
list and the command line's ``--tech`` all use the one tolerance, a setting."""
from __future__ import annotations

import io
import json
import os

import pytest

from mlaser import cli
from mlaser.cli import common as C
from mlaser.model import Contour, Craft, Document, LayerParams, Line, Part
from mlaser.services import material_check as M
from mlaser.services import technology as T
from mlaser.services import thickness as TH
from mlaser.services.config import PREF_SETTINGS, ConfigService

IN = 25.4
GEAR = os.path.join(os.path.dirname(__file__), "data", "dxf", "gear.dxf")


@pytest.fixture(autouse=True)
def dirs(tmp_path, monkeypatch):
    monkeypatch.setenv("MLASER_DATA_DIR", str(tmp_path / "data"))
    monkeypatch.setenv("MLASER_CONFIG_DIR", str(tmp_path / "config"))
    return tmp_path


# --------------------------------------------------------------------------- the rule
@pytest.mark.parametrize("a, b", [(0.1875 * IN, 0.190 * IN), (3.038, 3.0), (1.519, 1.5), (0.080 * IN, 2.0),
                                  (0.100 * IN, 2.5), (3.416, 3.5)])
def test_one_stock_under_two_numbers_matches(a, b):
    assert TH.same(a, b) and TH.same(b, a)


@pytest.mark.parametrize("a, b", [(0.125 * IN, 3.038), (0.1875 * IN, 5.0), (1.897, 2.0), (0.125 * IN, 3.0),
                                  (0.25 * IN, 6.0), (2.657, 2.5), (3.0, 2.0), (1.0, 1.5)])
def test_neighbouring_stock_does_not_match(a, b):
    assert not TH.same(a, b) and not TH.same(b, a)


def test_default_bounds_and_floor():
    assert TH.tolerance_pct() == TH.DEFAULT_PCT == 3.0
    assert TH.same(3.0, 3.004, pct=0.0)                       # rounding of a stored value: always
    assert not TH.same(3.0, 3.02, pct=0.0)
    assert TH.tolerance_mm(10.0) == pytest.approx(0.3) and TH.tolerance_mm(0.1) == TH.MIN_MM
    for bad in (-1.0, 10.5, float("nan")):
        with pytest.raises(ValueError):
            TH.set_tolerance_pct(bad)
        assert TH.tolerance_pct() == 3.0                      # a refused value changes nothing
    assert TH.set_tolerance_pct(0.0) == 3.0
    assert not TH.same(0.1875 * IN, 0.190 * IN)
    TH.set_tolerance_pct(None)
    assert TH.tolerance_pct() == 3.0


def test_nearest_prefers_the_exact_thickness():
    recs = [("a", 4.7625), ("b", 4.826), ("c", 4.826), ("d", 6.0)]
    th = lambda r: r[1]                                        # noqa: E731
    assert [r[0] for r in TH.nearest(recs, 4.826, th)] == ["b", "c"]
    assert [r[0] for r in TH.nearest(recs, 4.7625, th)] == ["a"]
    assert [r[0] for r in TH.nearest(recs, 4.78, th)] == ["a"]
    assert [r[0] for r in TH.nearest(recs[:1], 4.826, th)] == ["a"]         # by tolerance
    assert TH.nearest(recs, 5.3, th) == []


def test_setting_is_a_bounded_preference_and_applies():
    spec = next(s for s in PREF_SETTINGS if s.key == TH.SETTING)
    assert (spec.default, spec.min, spec.max) == (3.0, 0.0, TH.MAX_PCT)
    cfg = ConfigService(load=False)
    assert TH.apply_config(cfg) == 3.0
    cfg.set(TH.SETTING, 1.0)
    assert TH.apply_config(cfg) == 1.0 and not TH.same(0.1875 * IN, 0.190 * IN)
    with pytest.raises(ValueError):
        cfg.set(TH.SETTING, 50)                                # the setting's own bound
    assert cfg.get(TH.SETTING) == 1.0
    assert TH.apply_config({TH.SETTING: "not a number"}) == 3.0
    assert TH.apply_config({TH.SETTING: 50}) == 3.0            # out of range: the default, not 50 %


# --------------------------------------------------------------------------- the sheet check
def _doc(thickness, sheet):
    t = T.Technology(T.TechKey("Mild steel A36", thickness, "O2", "1.5 double"), origin="user")
    t.id, t.version = 7, 1
    d = Document()
    d.parts.append(Part([Contour([Line((0, 0), (10, 0)), Line((10, 0), (0, 0))], True)], Craft(layer=1)))
    d.layers[1] = T.apply_to_layer(LayerParams(index=1), t)
    M.set_sheet(d, sheet)
    return d


def test_sheet_check_accepts_the_same_stock_and_still_blocks_another():
    sheet = M.SheetSpec("Mild steel A36", 0.190 * IN, "queue", "e1", 1)
    assert M.check(_doc(0.1875 * IN, sheet)) == []
    # 1/8 in values on a 3 mm sheet, 3/16 in values on 5 mm: still the blocking mismatch
    for th, sh in ((0.125 * IN, 3.0), (0.1875 * IN, 5.0), (3.0, 2.0)):
        (i,) = M.check(_doc(th, M.SheetSpec("Mild steel A36", sh, "queue", "e1", 1)))
        assert i.code == M.MISMATCH and i.blocking
    # another material is a mismatch at any thickness
    (i,) = M.check(_doc(0.1875 * IN, M.SheetSpec("Aluminium", 0.1875 * IN, "queue", "e1", 1)))
    assert i.code == M.MISMATCH and i.blocking
    # the tolerance set to 0: thicknesses must be equal again
    TH.set_tolerance_pct(0.0)
    (i,) = M.check(_doc(0.1875 * IN, sheet))
    assert i.code == M.MISMATCH and i.blocking


def test_remnants_of_the_same_stock_are_offered():
    from shapely.geometry import box

    from mlaser.services.remnants import RemnantStore
    st = RemnantStore(None)
    r = st.add_polygon(box(0, 0, 500, 300), "A36", 0.190 * IN)
    assert [x.id for x in st.available("a36", 0.1875 * IN)] == [r.id]
    assert st.available("a36", 5.0) == [] and st.available("a36", 0.25 * IN) == []


# --------------------------------------------------------------------------- the command line
def _run(*argv):
    out = io.StringIO()
    code = cli.main(list(argv) + ["--json"], out=out, err=io.StringIO())
    return code, json.loads(out.getvalue().strip().splitlines()[-1])


def test_cli_tech_matches_by_tolerance_and_prefers_the_exact_record(dirs):
    store = C.open_store()
    base = next(t for t in store.all() if t.key.material.startswith("Mild steel") and t.key.thickness_mm == 3.0)
    from dataclasses import replace
    a = store.save(replace(base, key=T.TechKey("Plate A36", 0.1875 * IN, "O2", "S1.5"), id=None, version=0,
                           origin="user"))
    C.set_thickness_tolerance(None)
    assert C.find_technology(store, "A36/4.826").id == a.id            # 0.190 in sheet, 3/16 in values
    assert C.find_technology(store, "A36/4.7625/O2").id == a.id
    b = store.save(replace(base, key=T.TechKey("Plate A36", 0.190 * IN, "O2", "S1.5"), id=None, version=0,
                           origin="user"))
    assert C.find_technology(store, "A36/4.826").id == b.id            # the exact record wins
    assert C.find_technology(store, "A36/4.7625").id == a.id
    with pytest.raises(C.CliError) as e:
        C.find_technology(store, "A36/5")
    assert e.value.code == "unknown_tech"
    store.close()
    # the tolerance is the config file's (the output depends on the arguments and that file only)
    code, res = _run("compile", GEAR, "--tech", "A36/4.79")
    assert code == 0 and res["technology"]["key"].startswith("Plate A36 4.7625 mm")
    cfg = ConfigService(dirs / "c.json", load=False)
    cfg.set(TH.SETTING, 0.0)
    cfg.save()
    code, res = _run("compile", GEAR, "--tech", "A36/4.79", "--config", str(dirs / "c.json"))
    assert code == C.EXIT_FAILED and res["error"]["code"] == "unknown_tech"
    code, res = _run("compile", GEAR, "--tech", "A36/4.826", "--config", str(dirs / "c.json"))
    assert code == 0 and res["technology"]["key"].startswith("Plate A36 4.826 mm")
