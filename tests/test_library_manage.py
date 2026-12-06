"""Managing the technology library (Process › Library): what a record is for (material,
thickness, gas, nozzle, laser power) is edited in its *Material* section and saved with *Save
version*; *Save as new…* and the import of a craft file ask for the whole key; *Delete…* takes
a record, a thickness or a whole material out of the library and *Restore deleted…* brings a
record back; Nest / Orders find the record of the same stock by the thickness tolerance."""
from __future__ import annotations

import os
import time

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")

import pytest

from mlaser import ops
from mlaser.services import technology as T

pytestmark = pytest.mark.ui

IN = 25.4


@pytest.fixture(scope="module")
def app():
    from PySide6.QtWidgets import QApplication

    return QApplication.instance() or QApplication([])


def pump(app, s: float = 0.05) -> None:
    end = time.monotonic() + s
    while time.monotonic() < end:
        app.processEvents()
        time.sleep(0.005)


@pytest.fixture
def win(app, tmp_path, monkeypatch):
    monkeypatch.setenv("MLASER_DATA_DIR", str(tmp_path / "data"))   # own technology store
    from wiring import real_window

    w = real_window()
    w._test_no_dialogs = True
    w.resize(1400, 900)
    w.show()
    pump(app, 0.1)
    yield w
    w.close()


def _library(w, app):
    w.set_document(ops.demo_document())
    w.show_workspace("process")
    pump(app, 0.1)
    ws = w.extension("ext_process").workspace
    ws.show_page(1)
    pump(app, 0.05)
    return ws, ws.library


def _log(w) -> str:
    return w.log_panel.text.toPlainText()


def _craft_file(path, layers=((0, 2, 42.5), (2, 1, 10.0))):
    from mlaser.formats.params import ParamStore, layer_category

    st = ParamStore()
    for index, gas, speed in layers:
        st.set_raw(layer_category(index), "GP.CutSpeed", str(speed))
        st.set_raw(layer_category(index), "GP.CutGasType", str(gas))
    st.save(path)
    return str(path)


# --------------------------------------------------------------------------- the key is editable
def test_material_section_shows_and_saves_what_the_record_is_for(win, app):
    ws, lib = _library(win, app)
    rec = ws.store.all()[0]
    lib.select(rec.key)
    ed, kf = lib.editor, lib.editor.key_fields
    assert [s.sid for s in ed.form.panel.sections][0] == "identity"          # the first section
    assert ed.form.sections["identity"]._title == "Material"
    assert kf.key() == rec.key                                 # loaded exactly, nothing "edited"
    assert rec.key.material in [kf.material.itemText(i) for i in range(kf.material.count())]
    assert [kf.gas.itemText(i) for i in range(len(T.GAS_NAMES))] == list(T.GAS_NAMES)
    ws.apply(rec, [1], leads=False, kerf=False, joints=False, rules=False)
    # 3/16 in typed as it is sold, another nozzle name, a new material name
    kf.material.setEditText("Mild steel A36")
    kf.thickness.setValue(0.190 * IN)
    kf.nozzle.setText("S1.5")
    kf.power.setValue(3000)
    saved = lib.save_version()
    assert saved is not None and saved.id == rec.id and saved.version == rec.version + 1
    assert saved.key == T.TechKey("Mild steel A36", 4.826, rec.key.gas, "S1.5", 3000)
    assert ws.store.find(rec.key) is None and ws.store.find(saved.key).id == rec.id
    assert lib.editor.tech.id == rec.id and "Mild steel A36 4.826 mm" in ed.header.text()
    assert lib.tree.currentItem().data(0, 0x0100) == rec.id                   # selected under its new name
    assert lib.tree.currentItem().parent().parent().text(0) == "Mild steel A36"
    # the layer that follows the record still does: a newer version is offered, nothing is lost
    assert (T.layer_technology_ref(win.document.layers[1]) or {}).get("id") == rec.id
    assert str(saved.version) in ws.layer_state(1)[1] and "no longer" not in ws.layer_state(1)[1].lower()


def test_save_refuses_a_key_another_record_has_and_an_empty_name(win, app):
    ws, lib = _library(win, app)
    a, b = ws.store.all()[:2]
    lib.select(a.key)
    kf = lib.editor.key_fields
    kf.set_key(b.key)
    kf.changed.emit()
    assert lib.save_version() is None
    assert "already has" in lib.last_problem and b.key.label() in lib.last_problem
    assert lib.last_problem in _log(win)
    assert ws.store.get(a.id).version == a.version and ws.store.get(a.id).key == a.key
    kf.set_key(a.key)
    kf.material.setEditText("   ")
    assert lib.save_version() is None and lib.last_problem == "Enter a material name."
    kf.material.setEditText(a.key.material)
    kf.gas.setEditText("")
    assert lib.save_version() is None and lib.last_problem == "Choose a gas."
    assert ws.store.get(a.id).version == a.version


def test_thickness_shows_at_the_fine_resolution_in_inches(win, app):
    from mlaser.services import units
    from mlaser.ui.workspaces.recipe_picker import thickness_label
    ws, lib = _library(win, app)
    units.set_system("imperial")
    try:
        assert thickness_label(0.1875 * IN) == "0.1875 in" and thickness_label(0.190 * IN) == "0.19 in"
        assert thickness_label(3.0) == "0.1181 in"
        rec = ws.store.all()[0]
        lib.select(rec.key)
        kf = lib.editor.key_fields
        kf.thickness.setValue(0.1875 * IN)
        assert kf.thickness.decimals() >= 4 and "in" in kf.thickness.suffix()
        saved = lib.save_version()
        assert saved.key.thickness_mm == pytest.approx(4.7625, abs=1e-9)
        assert lib.tree.currentItem().parent().text(0) == "0.1875 in"
        # messages and the editor's header name the record in the display units too
        assert T.display_label(saved.key).startswith(f"{saved.key.material} 0.1875 in · ")
        assert T.display_label(saved.key) in lib.editor.header.text()
        lib.select(saved.key)
        assert lib.delete_selected() == 1 and f"{saved.key.material} 0.1875 in" in _log(win)
    finally:
        units.set_system("metric")
    assert thickness_label(3.0) == "3 mm" and T.display_label(saved.key) == saved.key.label()


# --------------------------------------------------------------------------- save as new
def test_save_as_new_takes_a_whole_key(win, app):
    ws, lib = _library(win, app)
    rec = ws.store.all()[0]
    lib.select(rec.key)
    n = len(ws.store.all())
    new = lib.save_as_new(T.TechKey("Brass CZ108", 1.5875, "N2", "S1.0"))
    assert new is not None and new.id != rec.id and new.origin == "user" and not new.verified
    assert new.key == T.TechKey("Brass CZ108", 1.5875, "N2", "S1.0") and new.params == rec.params
    assert len(ws.store.all()) == n + 1 and lib.editor.tech.id == new.id
    # the same key again: refused, nothing stored
    assert lib.save_as_new(new.key) is None and "already has" in lib.last_problem
    assert len(ws.store.all()) == n + 1
    # the dialog: starts from the record, refuses its key until something differs
    d = lib.ask_key("Save as new…", new.key, check=lambda k: __import__(
        "mlaser.ui.workspaces.tech_key", fromlist=["key_problem"]).key_problem(win.tr_, k, ws.store))
    assert d is None                                           # as it stands it is a duplicate
    dlg = lib.key_dialog
    assert not dlg.ok_button().isEnabled() and "already has" in dlg.problem.text()
    dlg.fields.nozzle.setText("S1.2")
    assert dlg.ok_button().isEnabled() and dlg.problem.text() == ""
    assert dlg.key() == T.TechKey("Brass CZ108", 1.5875, "N2", "S1.2")
    dlg.fields.material.setEditText("")
    assert not dlg.ok_button().isEnabled() and dlg.problem.text() == "Enter a material name."


# --------------------------------------------------------------------------- import
def test_import_of_a_craft_file_asks_what_it_is_for(win, app, tmp_path):
    ws, lib = _library(win, app)
    src = _craft_file(tmp_path / "Mild steel 0.190in.xml")
    n = len(ws.store.all())
    got = lib.import_file(src)                                 # no dialogs: answered as it stands
    dlg = lib.key_dialog
    # started from the file's name; two layers, each with the gas the file gives it
    assert dlg.fields.key().material == "Mild steel" and dlg.fields.key().thickness_mm == pytest.approx(4.826)
    assert [cb.text() for cb in dlg.layer_boxes.values()] == ["Layer 1 (N2)", "Layer 3 (O2)"]
    assert dlg.fields.gas.currentText() == "" and dlg.fields.gas.lineEdit().placeholderText() == "From the file"
    assert [(r.key.material, round(r.key.thickness_mm, 4), r.key.gas, r.key.nozzle) for r in got] == \
        [("Mild steel", 4.826, "N2", "layer 1"), ("Mild steel", 4.826, "O2", "layer 3")]
    assert len(ws.store.all()) == n + 2 and lib.editor.tech.id == got[0].id
    assert "2 technologies imported" in _log(win)
    # the imported record is editable like any other
    kf = lib.editor.key_fields
    kf.nozzle.setText("D1.5")
    kf.thickness.setValue(0.1875 * IN)
    saved = lib.save_version()
    assert saved.id == got[0].id and saved.key.nozzle == "D1.5" and saved.key.thickness_mm == pytest.approx(4.7625)
    # the same file again: the second layer's record is already there, so the dialog refuses
    assert lib.import_file(src) == []
    assert "already has" in lib.key_dialog.problem.text() and not lib.key_dialog.ok_button().isEnabled()
    lib.key_dialog.layer_boxes[2].setChecked(False)            # only the first layer: fine now
    assert lib.key_dialog.ok_button().isEnabled() and lib.key_dialog.layers() == [0]
    lib.key_dialog.layer_boxes[0].setChecked(False)
    assert lib.key_dialog.problem.text() == "Choose at least one layer of the file."
    # a key given by the caller: no question
    (one,) = lib.import_file(src, T.TechKey("Stainless 304", 2.0, "N2", "S2.0"), [0])
    assert one.key == T.TechKey("Stainless 304", 2.0, "N2", "S2.0") and one.params["GP.CutSpeed"] == 42.5


def test_import_of_a_single_layer_file_prefills_its_gas(win, app, tmp_path):
    ws, lib = _library(win, app)
    src = _craft_file(tmp_path / "SS 2mm.xml", layers=((0, 2, 42.5),))
    (r,) = lib.import_file(src)
    assert lib.key_dialog.layer_boxes == {} and lib.key_dialog.fields.gas.currentText() == "N2"
    assert (r.key.material, r.key.thickness_mm, r.key.gas, r.key.nozzle) == ("SS", 2.0, "N2", "layer 1")
    # a file without layers: said, nothing imported
    empty = tmp_path / "empty.xml"
    from mlaser.formats.params import ParamStore
    ParamStore().save(empty)
    assert lib.import_file(str(empty)) == [] and "no cutting layers" in lib.last_problem


# --------------------------------------------------------------------------- delete / restore
def test_delete_a_record_and_restore_it(win, app):
    ws, lib = _library(win, app)
    rec = ws.store.all()[0]
    ws.apply(rec, [1], leads=False, kerf=False, joints=False, rules=False)
    lib.select(rec.key)
    n = len(ws.store.all())
    assert lib.delete_btn.isEnabled() and lib.delete_btn.text() == "Delete…"
    assert not lib.restore_btn.isVisibleTo(lib)
    assert lib.selected_ids() == [rec.id] and lib.layers_following([rec.id]) == [1]
    assert lib.delete_selected() == 1
    assert len(ws.store.all()) == n - 1 and ws.store.find(rec.key) is None
    assert lib.editor.tech is not None and lib.editor.tech.id != rec.id       # the next record shows
    assert f"{rec.key.label()} deleted from the library" in _log(win)
    assert lib.restore_btn.isVisibleTo(lib) and lib.restore_btn.text() == "Restore deleted…"
    # the layer keeps the record's values and says where they came from
    name, state = ws.layer_state(1)
    assert rec.key.material in name and "recipe deleted from the library" in state
    from mlaser.services import inheritance as I
    assert I.recipe_of(win.document, 1, ws.store).params == rec.params
    back = lib.restore_deleted(rec.id)
    assert back.id == rec.id and len(ws.store.all()) == n and lib.editor.tech.id == rec.id
    assert not lib.restore_btn.isVisibleTo(lib)
    assert "deleted" not in ws.layer_state(1)[1]
    assert f"{rec.key.label()} restored to the library" in _log(win)


def test_delete_a_thickness_or_a_whole_material(win, app):
    ws, lib = _library(win, app)
    base = ws.store.all()[0]
    from dataclasses import replace
    made = [ws.store.save(replace(base, key=T.TechKey("Brass", th, gas, "S1.0"), id=None, version=0, origin="user"))
            for th, gas in ((1.0, "N2"), (1.0, "Air"), (2.0, "N2"))]
    lib.reload(select=made[0])
    n = len(ws.store.all())
    rec_item = lib.tree.currentItem()
    th_item, mat_item = rec_item.parent(), rec_item.parent().parent()
    assert mat_item.text(0) == "Brass" and th_item.text(0) == "1 mm"
    lib.tree.setCurrentItem(th_item)
    assert sorted(lib.selected_ids()) == sorted(m.id for m in made[:2]) and lib.delete_btn.isEnabled()
    assert lib.delete_selected() == 2
    assert len(ws.store.all()) == n - 2 and "2 technologies deleted from the library" in _log(win)
    lib.select(made[2].key)
    lib.tree.setCurrentItem(lib.tree.currentItem().parent().parent())         # the material
    assert lib.selected_ids() == [made[2].id]
    assert lib.delete_selected() == 1
    assert "Brass" not in ws.store.materials() and len(ws.store.deleted()) == 3
    # restoring is refused while another record has the key, and says so
    again = ws.store.save(replace(base, key=T.TechKey("Brass", 3.0, "N2", "S1.0"), id=None, version=0,
                                  origin="user"))
    ws.store.save(replace(again, key=made[2].key))
    lib.reload()
    assert lib.restore_deleted(made[2].id) is None and "already has" in lib.last_problem
    assert lib.restore_deleted(made[0].id).id == made[0].id


def test_delete_asks_first_and_cancel_keeps_everything(win, app, monkeypatch):
    ws, lib = _library(win, app)
    rec = ws.store.all()[0]
    ws.apply(rec, [1], leads=False, kerf=False, joints=False, rules=False)
    lib.select(rec.key)
    asked = []

    def fake_ask(parent, key, text, **kw):
        asked.append((key, text, kw))
        return False

    monkeypatch.setattr("mlaser.ui.safety_ui.ask", fake_ask)
    n = len(ws.store.all())
    assert lib.delete_selected(confirm=True) == 0 and len(ws.store.all()) == n
    (key, text, kw), = asked
    assert text == f"Delete {rec.key.label()} from the library?"
    assert kw["yes_text"] == "Delete" and kw["warning"] is True
    assert "Used by layers 1 of the open drawing." in kw["informative"]
    assert "keep their values" in kw["informative"]
    assert not kw.get("dont_ask")                              # never "don't ask again" for a delete


def test_deleting_everything_leaves_an_empty_library_that_still_works(win, app, tmp_path):
    ws, lib = _library(win, app)
    while lib.tree.topLevelItemCount():
        lib.tree.setCurrentItem(lib.tree.topLevelItem(0))
        assert lib.delete_selected() >= 1
    assert ws.store.all() == [] and lib.editor.tech is None
    assert not lib.delete_btn.isEnabled() and not lib.save_btn.isEnabled()
    assert lib.save_version() is None and lib.save_as_new() is None and lib.delete_selected() == 0
    (r,) = lib.import_file(_craft_file(tmp_path / "A36 0.25in.xml", layers=((0, 1, 12.0),)))
    assert r.key.material == "A36" and r.key.thickness_mm == pytest.approx(6.35) and lib.editor.tech.id == r.id
    assert lib.delete_btn.isEnabled() and lib.save_btn.isEnabled()


# --------------------------------------------------------------------------- matching
def test_nest_takes_the_record_of_the_same_stock(win, app):
    from dataclasses import replace

    from mlaser.services import thickness as TH
    ws, lib = _library(win, app)
    base = ws.store.all()[0]
    a = ws.store.save(replace(base, key=T.TechKey("Plate A36", 0.1875 * IN, "O2", "S1.5"), id=None, version=0,
                              origin="user"))
    lib.reload()
    orders = win.extension("orders")
    got = orders.use_technology("plate a36", 0.190 * IN, interactive=False)
    assert got is not None and got.id == a.id
    assert "used for the 4.826 mm sheet (thickness tolerance 3 %)" in _log(win)
    # a record for exactly the sheet's thickness wins, without the note
    b = ws.store.save(replace(base, key=T.TechKey("Plate A36", 0.190 * IN, "O2", "S1.5"), id=None, version=0,
                              origin="user"))
    log0 = len(_log(win))
    assert orders.use_technology("Plate A36", 0.190 * IN, interactive=False).id == b.id
    assert "thickness tolerance" not in _log(win)[log0:]
    # another stock is not matched: 1/4 in has no record here
    log0 = len(_log(win))
    assert orders.use_technology("Plate A36", 0.25 * IN, interactive=False) is None
    assert "No technology for Plate A36" in _log(win)[log0:]
    # the setting (Settings › Run) is the tolerance in force
    win.config.set(TH.SETTING, 0.0)
    try:
        assert TH.tolerance_pct() == 0.0
        ws.store.delete(b.id)
        assert orders.use_technology("Plate A36", 0.190 * IN, interactive=False) is None
    finally:
        win.config.reset(TH.SETTING)
    assert TH.tolerance_pct() == 3.0
