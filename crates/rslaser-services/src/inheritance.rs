//! 4-level parameter inheritance resolver & mutation helpers:
//! `recipe -> layer -> part -> contour`.

use crate::technology::{TechnologyError, TechnologyStore};
use indexmap::{IndexMap, IndexSet};
use rslaser_model::{Contour, Document, LayerParams, Part};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ValueOrigin {
    Recipe,
    Layer,
    Part,
    Contour,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedField {
    pub key: String,
    pub value: Value,
    pub origin: ValueOrigin,
    pub overridden_from: Option<ValueOrigin>,
}

/// Alias matching the requested `ResolvedParam { value, source }` naming.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResolvedParam {
    pub key: String,
    pub value: Value,
    pub source: ValueOrigin,
    pub overridden_from: Option<ValueOrigin>,
}

impl From<ResolvedField> for ResolvedParam {
    fn from(f: ResolvedField) -> Self {
        Self {
            key: f.key,
            value: f.value,
            source: f.origin,
            overridden_from: f.overridden_from,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ResolvedContourParams {
    pub fields: IndexMap<String, ResolvedField>,
}

/// Resolve one parameter across the 4-level override stack (`recipe -> layer -> part -> contour`).
pub fn resolve_field(
    key: &str,
    recipe: Option<&Value>,
    layer: Option<&Value>,
    part: Option<&Value>,
    contour: Option<&Value>,
) -> Option<ResolvedField> {
    let levels = [
        (ValueOrigin::Recipe, recipe),
        (ValueOrigin::Layer, layer),
        (ValueOrigin::Part, part),
        (ValueOrigin::Contour, contour),
    ];

    let mut current: Option<(ValueOrigin, &Value)> = None;
    let mut overridden_from: Option<ValueOrigin> = None;

    for (origin, opt_val) in levels {
        if let Some(v) = opt_val
            && !v.is_null()
        {
            if let Some((prev_origin, _)) = current {
                overridden_from = Some(prev_origin);
            }
            current = Some((origin, v));
        }
    }

    let (origin, value) = current?;
    Some(ResolvedField {
        key: key.to_string(),
        value: value.clone(),
        origin,
        overridden_from,
    })
}

pub fn resolve_contour_params(
    recipe: &IndexMap<String, Value>,
    layer: &IndexMap<String, Value>,
    part: &IndexMap<String, Value>,
    contour: &IndexMap<String, Value>,
) -> ResolvedContourParams {
    let mut keys = IndexSet::new();
    for map in [recipe, layer, part, contour] {
        for k in map.keys() {
            keys.insert(k.as_str());
        }
    }
    let mut fields = IndexMap::with_capacity(keys.len());
    for k in keys {
        if let Some(resolved) =
            resolve_field(k, recipe.get(k), layer.get(k), part.get(k), contour.get(k))
        {
            fields.insert(k.to_string(), resolved);
        }
    }
    ResolvedContourParams { fields }
}

/// Extract `(recipe_id, recipe_version)` from `layer.extra["technology"]` if present.
pub fn layer_recipe_ref(layer: &LayerParams) -> Option<(String, u32)> {
    let obj = layer.extra.get("technology")?.as_object()?;
    let id = obj
        .get("id")
        .or_else(|| obj.get("recipe_id"))
        .and_then(|v| match v {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => n.as_i64().map(|i| i.to_string()),
            _ => None,
        })?;
    let ver = obj
        .get("version")
        .or_else(|| obj.get("recipe_version"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    Some((id, ver))
}

/// Return `Some((layer_version, store_version))` when the layer references a recipe whose
/// latest version in `store` is newer than the layer's recorded version.
pub fn is_layer_outdated(layer: &LayerParams, store: &TechnologyStore) -> Option<(u32, u32)> {
    let (id, layer_ver) = layer_recipe_ref(layer)?;
    let stored = store.get(&id).ok().flatten()?;
    (stored.version > layer_ver).then_some((layer_ver, stored.version))
}

/// Upgrade `layer` from `store` when its referenced recipe has a newer version.
pub fn update_layer_from_store(
    layer: &mut LayerParams,
    store: &TechnologyStore,
) -> Result<Option<(u32, u32)>, TechnologyError> {
    let Some((id, old_ver)) = layer_recipe_ref(layer) else {
        return Ok(None);
    };
    let Some(stored) = store.get(&id)? else {
        return Ok(None);
    };
    if stored.version <= old_ver {
        return Ok(None);
    }
    let new_ver = stored.version;
    store.apply_to_layer_by_id(&id, layer)?;
    Ok(Some((old_ver, new_ver)))
}

fn core_layer_value(layer: &LayerParams, key: &str) -> Option<Value> {
    match key {
        "GP.CutSpeed" => Some(json!(layer.speed)),
        "GP.CutPower" => Some(json!(layer.duty_pct)),
        "GP.CutFreq" => Some(json!(layer.frequency_hz)),
        "GP.CutPeakCurrent" => Some(json!(layer.power_pct)),
        "GP.CutGasType" => Some(json!(layer.gas)),
        "GP.CutAirPressure" => Some(json!(layer.gas_pressure)),
        "GP.CutHeight" => Some(json!(layer.cut_height)),
        _ => layer
            .extra
            .get("process")
            .and_then(|v| v.get(key))
            .cloned()
            .or_else(|| layer.params.get(key).map(|f| json!(f))),
    }
}

fn values_close(a: &Value, b: &Value) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(fa), Some(fb)) => (fa - fb).abs() <= 1e-9,
        _ => a == b,
    }
}

fn lookup_override(extra: &IndexMap<String, Value>, key: &str) -> Option<Value> {
    extra
        .get("overrides")
        .and_then(Value::as_object)
        .and_then(|m| m.get(key))
        .cloned()
}

/// Resolve the effective parameter value and winning level across `recipe -> layer -> part -> contour`.
pub fn effective_param(
    doc: &Document,
    store: Option<&TechnologyStore>,
    layer_idx: i32,
    part: Option<&Part>,
    contour: Option<&Contour>,
    key: &str,
) -> Option<ResolvedParam> {
    let layer = doc.layers.get(&layer_idx);
    let recipe_val = layer.and_then(|lp| {
        let (id, _) = layer_recipe_ref(lp)?;
        if let Some(st) = store
            && let Ok(Some(tech)) = st.get(&id)
        {
            return tech.params.get(key).cloned();
        }
        lp.extra
            .get("technology")
            .and_then(|t| t.get("params"))
            .and_then(|p| p.get(key))
            .cloned()
    });

    let layer_val = layer.and_then(|lp| {
        if let Some(explicit) = lookup_override(&lp.extra, key) {
            return Some(explicit);
        }
        let cur = core_layer_value(lp, key)?;
        if let Some(ref rv) = recipe_val
            && values_close(rv, &cur)
        {
            return None;
        }
        Some(cur)
    });

    let part_val = part.and_then(|p| {
        lookup_override(&p.craft.extra, key).or_else(|| lookup_override(&p.extra, key))
    });

    let contour_val = contour.and_then(|c| {
        c.craft
            .as_ref()
            .and_then(|cr| lookup_override(&cr.extra, key))
            .or_else(|| lookup_override(&c.extra, key))
    });

    resolve_field(
        key,
        recipe_val.as_ref(),
        layer_val.as_ref(),
        part_val.as_ref(),
        contour_val.as_ref(),
    )
    .map(ResolvedParam::from)
}

fn insert_override(extra: &mut IndexMap<String, Value>, key: String, value: Value) {
    let entry = extra
        .entry("overrides".to_string())
        .or_insert_with(|| Value::Object(serde_json::Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(serde_json::Map::new());
    }
    if let Some(map) = entry.as_object_mut() {
        map.insert(key, value);
    }
}

pub fn set_layer_override(layer: &mut LayerParams, key: impl Into<String>, value: Value) {
    let k = key.into();
    if let Some(num) = value.as_f64() {
        match k.as_str() {
            "GP.CutSpeed" => layer.speed = num,
            "GP.CutPower" => layer.duty_pct = num,
            "GP.CutFreq" => layer.frequency_hz = num,
            "GP.CutPeakCurrent" => layer.power_pct = num,
            "GP.CutGasType" => layer.gas = num.round_ties_even() as i32,
            "GP.CutAirPressure" => layer.gas_pressure = num,
            "GP.CutHeight" => layer.cut_height = num,
            _ => {
                layer.params.insert(k.clone(), num);
            }
        }
    }
    insert_override(&mut layer.extra, k, value);
}

pub fn set_part_override(part: &mut Part, key: impl Into<String>, value: Value) {
    insert_override(&mut part.craft.extra, key.into(), value);
}

pub fn set_contour_override(contour: &mut Contour, key: impl Into<String>, value: Value) {
    let k = key.into();
    if let Some(craft) = &mut contour.craft {
        insert_override(&mut craft.extra, k, value);
    } else {
        insert_override(&mut contour.extra, k, value);
    }
}

/// Remove `key` from `extra["overrides"]`, deleting the `"overrides"` container when empty.
pub fn clear_override(extra: &mut IndexMap<String, Value>, key: &str) -> bool {
    let Some(overrides) = extra.get_mut("overrides").and_then(Value::as_object_mut) else {
        return false;
    };
    let removed = overrides.remove(key).is_some();
    if overrides.is_empty() {
        extra.shift_remove("overrides");
    }
    removed
}

pub fn clear_layer_override(layer: &mut LayerParams, key: &str) -> bool {
    clear_override(&mut layer.extra, key)
}

pub fn clear_part_override(part: &mut Part, key: &str) -> bool {
    let a = clear_override(&mut part.craft.extra, key);
    let b = clear_override(&mut part.extra, key);
    a || b
}

pub fn clear_contour_override(contour: &mut Contour, key: &str) -> bool {
    let a = contour
        .craft
        .as_mut()
        .is_some_and(|cr| clear_override(&mut cr.extra, key));
    let b = clear_override(&mut contour.extra, key);
    a || b
}

/// Clear all explicit layer overrides and re-apply the linked recipe from `store` if available.
pub fn reset_layer_overrides(layer: &mut LayerParams, store: Option<&TechnologyStore>) -> bool {
    let had_override = layer.extra.shift_remove("overrides").is_some();
    if let Some(st) = store
        && let Some((id, _)) = layer_recipe_ref(layer)
        && st.apply_to_layer_by_id(&id, layer).is_ok()
    {
        return true;
    }
    had_override
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::technology::{Technology, TechnologyKey, apply_to_layer};
    use rslaser_model::Craft;

    #[test]
    fn outdated_check_update_and_four_level_effective_param() {
        let mut store = TechnologyStore::open_in_memory().unwrap();
        let mut params = IndexMap::new();
        params.insert("GP.CutSpeed".to_string(), json!(40.0));
        let mut tech = Technology {
            id: "r1".into(),
            version: 1,
            key: TechnologyKey {
                material: "Mild steel S235".into(),
                thickness_mm: 3.0,
                gas: "O2".into(),
                nozzle: "1.2 double".into(),
                power_w: 1500,
            },
            params,
            craft_defaults: IndexMap::new(),
            note: String::new(),
            is_example: false,
            verified: false,
            author: "user".into(),
            timestamp_s: 0.0,
        };
        store.save(&tech, true).unwrap();
        let mut lp = LayerParams::new(0);
        apply_to_layer(&store.get("r1").unwrap().unwrap(), &mut lp);
        assert_eq!(is_layer_outdated(&lp, &store), None);

        // Save v2
        tech.params.insert("GP.CutSpeed".to_string(), json!(65.0));
        store.save(&tech, false).unwrap();
        assert_eq!(is_layer_outdated(&lp, &store), Some((1, 2)));
        assert_eq!(
            update_layer_from_store(&mut lp, &store).unwrap(),
            Some((1, 2))
        );
        assert!((lp.speed - 65.0).abs() < 1e-9);
        assert_eq!(is_layer_outdated(&lp, &store), None);

        // Part override beats recipe & layer
        let mut part = Part::new("p", vec![], Craft::default());
        set_part_override(&mut part, "GP.CutSpeed", json!(80.0));
        let mut layers = IndexMap::new();
        layers.insert(0, lp);
        let doc = Document::new(vec![part.clone()], layers);
        let resolved = effective_param(
            &doc,
            Some(&store),
            0,
            Some(&doc.parts[0]),
            None,
            "GP.CutSpeed",
        )
        .unwrap();
        assert_eq!(resolved.source, ValueOrigin::Part);
        assert_eq!(resolved.value, json!(80.0));
    }
}
