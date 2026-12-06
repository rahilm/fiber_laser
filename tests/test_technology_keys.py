"""What a technology record is for can be changed, and records can go and come back
(mlaser.services.technology): renaming keeps the record (its id, its history, the layers that
follow it), two records never share a key, a deleted record keeps its versions for the layers
that follow it and can be restored, and an imported craft file gets the key the operator gives."""
from __future__ import annotations

from dataclasses import replace

import pytest

from mlaser.model import Document, LayerParams
from mlaser.services import inheritance as I
from mlaser.services import technology as T

IN = 25.4


@pytest.fixture
def store(tmp_path):
    s = T.TechnologyStore(tmp_path / "tech.sqlite3", seed_examples=False)
    yield s
    s.close()


def rec(material="Mild steel", thickness=0.1875 * IN, gas="O2", nozzle="S1.5", power=0, **params):
    return T.Technology(T.TechKey(material, thickness, gas, nozzle, power),
                        params={"GP.CutSpeed": 20.0, **params}, origin="user")


# --------------------------------------------------------------------------- rename
def test_rename_keeps_the_record_and_adds_a_version(store):
    a = store.save(rec(), "first")
    b = store.save(replace(a, key=replace(a.key, thickness_mm=0.190 * IN, nozzle="D2.0")), "renamed")
    assert b.id == a.id and b.version == 2
    assert b.key == T.TechKey("Mild steel", 0.190 * IN, "O2", "D2.0")
    assert store.find(a.key) is None and store.find(b.key).id == a.id
    assert [t.key for t in store.all()] == [b.key]
    assert store.materials() == ["Mild steel"]
    assert store.get(a.id, 1).key == a.key                     # the old version says what it was for
    assert [v.version for v in store.history(a.id)] == [1, 2]
    # a layer that follows the record keeps following it, and is offered the new version
    doc = Document()
    doc.layers[1] = T.apply_to_layer(LayerParams(index=1), a)
    assert I.recipe_of(doc, 1, store).version == 1 and I.recipe_of(doc, 1, store).key == a.key
    assert store.get(a.id).key == b.key


def test_two_records_never_share_a_key(store):
    a = store.save(rec())
    b = store.save(rec(nozzle="D2.0"))
    with pytest.raises(T.KeyExists) as e:
        store.save(replace(b, key=a.key))
    assert e.value.tech_id == a.id and e.value.key == a.key and "already" in str(e.value)
    assert store.get(b.id).version == 1 and store.get(b.id).key == b.key      # nothing was written
    assert isinstance(e.value, ValueError)                     # what Save version already reports


def test_save_refuses_a_key_without_a_material_or_with_a_bad_thickness(store):
    for bad in (rec(material=""), rec(material="   "), rec(thickness=-1.0), rec(thickness=float("nan")),
                rec(thickness=float("inf"))):
        with pytest.raises(ValueError):
            store.save(bad)
    assert store.all() == []


# --------------------------------------------------------------------------- delete / restore
def test_delete_keeps_the_values_for_layers_and_restore_brings_the_record_back(store):
    a = store.save(rec(), "first")
    a2 = store.save(replace(a, params={"GP.CutSpeed": 25.0}), "faster")
    doc = Document()
    doc.layers[1] = T.apply_to_layer(LayerParams(index=1), a2)
    assert not store.is_deleted(a.id) and store.deleted() == []
    store.delete(a.id)
    assert store.is_deleted(a.id) and not store.is_deleted(None) and not store.is_deleted(999)
    assert store.all() == [] and store.find(a.key) is None and store.materials() == []
    assert I.recipe_of(doc, 1, store).params["GP.CutSpeed"] == 25.0           # the layer keeps its values
    (gone,) = store.deleted()
    assert gone.id == a.id and gone.version == 2 and gone.key == a.key
    back = store.restore(a.id)
    assert back.id == a.id and back.version == 2 and not store.is_deleted(a.id)
    assert store.find(a.key).id == a.id and store.deleted() == []
    assert [v.version for v in store.history(a.id)] == [1, 2]                 # with its history


def test_a_new_record_can_take_the_key_of_a_deleted_one(store):
    a = store.save(rec())
    store.delete(a.id)
    b = store.save(rec(**{"GP.CutSpeed": 30.0}))               # as before: the deleted record revives
    assert b.id == a.id and not store.is_deleted(a.id) and b.params["GP.CutSpeed"] == 30.0


def test_rename_onto_a_deleted_records_key_retires_it_without_losing_it(store):
    a = store.save(rec(nozzle="S1.5", **{"GP.CutSpeed": 11.0}))
    b = store.save(rec(nozzle="D2.0"))
    doc = Document()
    doc.layers[1] = T.apply_to_layer(LayerParams(index=1), a)
    store.delete(a.id)
    b2 = store.save(replace(b, key=a.key))                     # the key is free in the library
    assert b2.id == b.id and store.find(a.key).id == b.id
    # the deleted record still serves the layer that follows it, with its own key and values
    old = I.recipe_of(doc, 1, store)
    assert old.id == a.id and old.key == a.key and old.params["GP.CutSpeed"] == 11.0
    assert [t.id for t in store.deleted()] == [a.id] and store.deleted()[0].key == a.key
    # it cannot come back while the other record has its key ...
    with pytest.raises(T.KeyExists) as e:
        store.restore(a.id)
    assert e.value.tech_id == b.id and store.is_deleted(a.id)
    # ... and does once that one is renamed again
    store.save(replace(b2, key=replace(a.key, nozzle="D2.0")))
    back = store.restore(a.id)
    assert back.key == a.key and store.find(a.key).id == a.id
    assert sorted(t.id for t in store.all()) == sorted([a.id, b.id])


def test_restore_of_one_of_two_deleted_records_with_the_same_key(store):
    a = store.save(rec(nozzle="S1.5"))
    b = store.save(rec(nozzle="D2.0"))
    store.delete(a.id)
    b2 = store.save(replace(b, key=a.key))
    store.delete(b.id)                                         # both deleted, both for a.key
    assert {t.id for t in store.deleted()} == {a.id, b.id}
    assert store.restore(a.id).key == a.key
    with pytest.raises(T.KeyExists):
        store.restore(b.id)
    assert store.get(b.id).key == b2.key
    with pytest.raises(KeyError):
        store.restore(999)


def test_deleted_records_survive_a_restart(tmp_path):
    p = tmp_path / "t.sqlite3"
    s = T.TechnologyStore(p, seed_examples=False)
    a = s.save(rec())
    s.delete(a.id)
    s.close()
    s = T.TechnologyStore(p, seed_examples=False)
    assert s.all() == [] and [t.id for t in s.deleted()] == [a.id]
    s.close()


def test_deleted_examples_are_not_seeded_again(tmp_path):
    p = tmp_path / "t.sqlite3"
    s = T.TechnologyStore(p)
    n = len(s.all())
    assert n > 0
    for t in s.all():
        s.delete(t.id)
    s.close()
    s = T.TechnologyStore(p)
    assert s.all() == [] and len(s.deleted()) == n
    s.close()


# --------------------------------------------------------------------------- import
@pytest.mark.parametrize("name, want", [
    ("SS 2mm.xml", ("SS", 2.0)),
    ("Mild steel 0.190in.xml", ("Mild steel", 4.826)),
    ("A36 .1875 in.xml", ("A36", 4.7625)),
    ('Steel 0.25" plate.xml', ("Steel plate", 6.35)),
    ("Alu 1,5 mm N2.xml", ("Alu N2", 1.5)),
    ("brass.xml", ("brass", 0.0)),
    ("1mm.xml", ("1mm", 1.0)),
    ("LayerPara.xml", ("LayerPara", 0.0)),
])
def test_guess_key_reads_material_and_thickness_from_the_file_name(name, want, tmp_path):
    material, thickness = T.guess_key(tmp_path / name)
    assert material == want[0] and thickness == pytest.approx(want[1])


def _craft_file(path, layers=((0, 2, 42.5), (2, 1, 10.0))):
    from mlaser.formats.params import ParamStore, layer_category

    st = ParamStore()
    for index, gas, speed in layers:
        st.set_raw(layer_category(index), "GP.CutSpeed", str(speed))
        st.set_raw(layer_category(index), "GP.CutGasType", str(gas))
    st.save(path)
    return path


def test_import_with_the_operators_key(store, tmp_path):
    src = _craft_file(tmp_path / "import.xml")
    assert T.xml_layers(src) == [(0, "N2"), (2, "O2")]
    # one layer chosen: the key as given
    (r,) = store.import_xml(src, T.TechKey("Stainless 304", 0.190 * IN, "N2", "S2.0", 3000), layers=[0])
    assert r.key == T.TechKey("Stainless 304", 0.190 * IN, "N2", "S2.0", 3000)
    assert r.params["GP.CutSpeed"] == 42.5 and store.find(r.key).id == r.id
    # several layers, the gas left to the file: one record per layer, told apart by the nozzle
    a, b = store.import_xml(src, T.TechKey("Mild steel", 3.0, "", "D1.5"))
    assert (a.key.gas, a.key.nozzle) == ("N2", "D1.5 L1") and (b.key.gas, b.key.nozzle) == ("O2", "D1.5 L3")
    assert a.key.material == b.key.material == "Mild steel" and a.key.thickness_mm == b.key.thickness_mm == 3.0
    # no nozzle named: the layer says which is which
    c, d = T.read_layer_xml(src, T.TechKey("Brass", 1.0, "", ""))
    assert (c.key.gas, c.key.nozzle, d.key.gas, d.key.nozzle) == ("N2", "layer 1", "O2", "layer 3")
    # the imported record is an ordinary one: its key can be changed afterwards
    r2 = store.save(replace(r, key=replace(r.key, material="SS 304")))
    assert r2.id == r.id and store.find(r.key) is None
