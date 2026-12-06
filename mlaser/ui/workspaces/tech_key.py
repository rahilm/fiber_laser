"""What a technology record is for: material, thickness, gas, nozzle and laser power (its key,
:class:`mlaser.services.technology.TechKey`).

* :class:`KeyFields`: the five inputs.  The Library's editor shows them as its first section
  (the key of a record is edited like its values and saved with *Save version*); the dialogs
  below show them in a form.
* :class:`KeyDialog`: the key of a new record (*Save as new…*) or of the records of an imported
  craft / LayerPara file (the file's layers to take, the gas of each from the file).

The thickness field has the fine resolution of the units (0.001 mm / 0.0001 in), so 0.1875 in
can be typed; the material and the gas offer what the library already has, so one material is
not stored under two spellings.
"""

from __future__ import annotations

from typing import Any, Callable, Iterable, Optional

from PySide6.QtCore import QObject, Signal
from PySide6.QtWidgets import QCheckBox, QComboBox, QLabel, QLineEdit, QSpinBox, QWidget

from mlaser.services import technology as T
from mlaser.ui import style
from mlaser.ui.responsive import FlowLayout, ResponsiveForm
from mlaser.ui.techform import quantity

#: the widest sheet a record can be for (mm)
THICKNESS_MAX = 200.0


def _combo(items: Iterable[str]) -> QComboBox:
    c = QComboBox()
    c.setEditable(True)
    c.setInsertPolicy(QComboBox.NoInsert)
    c.setSizeAdjustPolicy(QComboBox.AdjustToMinimumContentsLengthWithIcon)
    c.setMinimumContentsLength(8)
    c.addItems(list(items))
    return c


class KeyFields(QObject):
    """The inputs of a technology key.  ``changed`` when the user edits one."""

    changed = Signal()

    def __init__(self, tr: Any, parent: Optional[QObject] = None) -> None:
        super().__init__(parent)
        self.tr_ = tr
        t = tr.tr
        self._loading = False
        self._orig: Optional[T.TechKey] = None
        self.material = _combo([])
        self.thickness = quantity("small_length", 0.0, THICKNESS_MAX, 3)
        self.gas = _combo(T.GAS_NAMES)
        self.nozzle = QLineEdit()
        self.power = QSpinBox()
        self.power.setRange(0, 200000)
        self.power.setSingleStep(500)
        self.power.setSuffix(" W")
        self.power.setSpecialValueText(t("tech.key.power_any"))
        self.power.setKeyboardTracking(False)
        for c in (self.material, self.gas):
            c.currentTextChanged.connect(lambda _s: self._edited())
        self.thickness.valueChanged.connect(lambda _v: self._edited())
        self.nozzle.textChanged.connect(lambda _s: self._edited())
        self.power.valueChanged.connect(lambda _v: self._edited())

    def rows(self) -> list[tuple[str, QWidget, str, bool]]:
        """(label, widget, help, secondary) per input, for a form."""
        t = self.tr_.tr
        return [(t("process.material"), self.material, t("tech.key.h.material"), False),
                (t("process.thickness"), self.thickness, t("tech.key.h.thickness"), False),
                (t("process.gas"), self.gas, t("tech.key.h.gas"), False),
                (t("process.nozzle"), self.nozzle, t("tech.key.h.nozzle"), False),
                (t("tech.key.power"), self.power, t("tech.key.h.power"), False)]

    def widgets(self) -> list[QWidget]:
        return [self.material, self.thickness, self.gas, self.nozzle, self.power]

    def _edited(self) -> None:
        if not self._loading:
            self.changed.emit()

    def set_choices(self, materials: Iterable[str], gases: Iterable[str] = ()) -> None:
        """The materials and gases to offer (those of the library); what is typed stays."""
        self._loading = True
        try:
            for combo, items in ((self.material, sorted(set(materials), key=str.lower)),
                                 (self.gas, list(T.GAS_NAMES) + sorted(set(gases) - set(T.GAS_NAMES)))):
                text = combo.currentText()
                combo.clear()
                combo.addItems([str(x) for x in items if str(x)])
                combo.setCurrentIndex(-1)
                combo.setEditText(text)
        finally:
            self._loading = False

    def set_key(self, key: Optional[T.TechKey]) -> None:
        self._loading = True
        try:
            self._orig = key
            k = key or T.TechKey("", 0.0, "", "")
            self.material.setEditText(k.material)
            self.thickness.setValue(float(k.thickness_mm))
            self.gas.setEditText(k.gas)
            self.nozzle.setText(k.nozzle)
            self.power.setValue(int(k.power_w))
        finally:
            self._loading = False

    def key(self) -> T.TechKey:
        """The key as it stands in the inputs.  A thickness that was not edited is the loaded
        one, exactly; an edited one has 0.0001 mm resolution."""
        th = float(self.thickness.value())
        o = self._orig
        th = float(o.thickness_mm) if o is not None and abs(th - float(o.thickness_mm)) < 5e-5 else round(th, 4)
        return T.TechKey(self.material.currentText().strip(), th, self.gas.currentText().strip(),
                         self.nozzle.text().strip(), int(self.power.value()))


def key_problem(tr: Any, key: T.TechKey, store: Optional[T.TechnologyStore], own_id: Optional[int] = None,
                need_gas: bool = True) -> str:
    """Why ``key`` cannot be the key of a record ("" = it can): a missing name, or another
    record of ``store`` (not ``own_id``) that has it already."""
    if not key.material:
        return tr.tr("tech.key.need_material")
    if need_gas and not key.gas:
        return tr.tr("tech.key.need_gas")
    if store is not None:
        other = store.find(key)
        if other is not None and other.id != own_id:
            return tr.format("tech.key.exists", name=T.display_label(key))
    return ""


class KeyDialog(style.Dialog):
    """Asks for a technology key.  ``check(key)`` returns why a key cannot be used ("" = fine):
    the reason shows under the form and OK is disabled.  ``layers``: the layers of an imported
    file as (index, gas) to choose from (all checked); with several of them the gas field may
    stay empty (each record gets the gas of its layer)."""

    def __init__(self, tr: Any, title: str, key: T.TechKey, parent: Optional[QWidget] = None, *,
                 explanation: str = "", materials: Iterable[str] = (), gases: Iterable[str] = (),
                 check: Optional[Callable[[T.TechKey], str]] = None,
                 layers: Optional[list[tuple[int, str]]] = None) -> None:
        super().__init__(parent, title, explanation=explanation, tr=tr)
        from mlaser.ui.homes import bind_transient

        self.tr_ = tr
        self._check = check
        self.fields = KeyFields(tr, self)
        self.fields.set_choices(materials, gases)
        self.fields.set_key(key)
        form = ResponsiveForm()
        for label, w, help_, _secondary in self.fields.rows():
            lab = QLabel(label)
            lab.setBuddy(w)
            lab.setToolTip(help_)
            w.setToolTip(help_)
            w.setAccessibleName(label)
            bind_transient(w, "tech.key")
            form.addRow(lab, w)
        self.body.addWidget(form)
        self.layer_boxes: dict[int, QCheckBox] = {}
        self._file_gas = bool(layers) and len(layers or []) > 1
        if layers and len(layers) > 1:
            lab = QLabel(tr.tr("tech.key.layers"))
            lab.setWordWrap(True)
            self.body.addWidget(lab)
            row = QWidget()
            fl = FlowLayout(row, justify=False, hspacing=style.SP2, vspacing=style.SP1)
            for index, gas in layers:
                cb = QCheckBox(tr.format("tech.key.layer", n=index + 1, gas=gas))
                cb.setChecked(True)
                cb.toggled.connect(lambda _on: self._validate())
                bind_transient(cb, "tech.key")
                fl.addWidget(cb)
                self.layer_boxes[index] = cb
            self.body.addWidget(row)
            self.fields.gas.lineEdit().setPlaceholderText(tr.tr("tech.key.gas_from_file"))
        self.problem = QLabel()
        self.problem.setObjectName("tech_key_problem")
        self.problem.setWordWrap(True)
        self.body.addWidget(self.problem)
        self.fields.changed.connect(self._validate)
        self._validate()

    def key(self) -> T.TechKey:
        return self.fields.key()

    def layers(self) -> Optional[list[int]]:
        """The layers checked (None: the file has one layer, or this is no import)."""
        if not self.layer_boxes:
            return None
        return [i for i, cb in self.layer_boxes.items() if cb.isChecked()]

    def problem_text(self) -> str:
        key = self.key()
        if not key.material:
            return self.tr_.tr("tech.key.need_material")
        if not key.gas and not self._file_gas:
            return self.tr_.tr("tech.key.need_gas")
        if self.layer_boxes and not self.layers():
            return self.tr_.tr("tech.key.need_layer")
        return self._check(key) if self._check is not None else ""

    def _validate(self) -> None:
        why = self.problem_text()
        self.problem.setText(why)
        self.problem.setVisible(bool(why))
        ok = self.ok_button()
        if ok is not None:
            ok.setEnabled(not why)


__all__ = ["KeyFields", "KeyDialog", "key_problem", "THICKNESS_MAX"]
