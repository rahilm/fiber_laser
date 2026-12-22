//! 4-level parameter inheritance resolver: `recipe -> layer -> part -> contour`.

use indexmap::{IndexMap, IndexSet};
use serde::{Deserialize, Serialize};
use serde_json::Value;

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
