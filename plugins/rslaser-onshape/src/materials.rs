//! Onshape-to-rslaser material name normalization, alias lookup, thickness parsing,
//! word-boundary non-metal classification, and material suggestions.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

const INCH_MM: f64 = 25.4;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MaterialSpec {
    pub onshape_name: String,
    pub rslaser_material: String,
    pub density_kg_m3: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MaterialMap {
    entries: BTreeMap<String, MaterialSpec>,
}

impl MaterialMap {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, spec: MaterialSpec) {
        self.entries
            .insert(normalize_material_name(&spec.onshape_name), spec);
    }

    pub fn set_mapping(&mut self, onshape_name: &str, rslaser_material: &str) {
        let key = normalize_material_name(onshape_name);
        if rslaser_material.trim().is_empty() {
            self.entries.remove(&key);
        } else {
            self.entries.insert(
                key,
                MaterialSpec {
                    onshape_name: onshape_name.to_string(),
                    rslaser_material: rslaser_material.trim().to_string(),
                    density_kg_m3: None,
                },
            );
        }
    }

    pub fn remove(&mut self, onshape_name: &str) {
        self.entries.remove(&normalize_material_name(onshape_name));
    }

    pub fn resolve(&self, onshape_name: &str) -> Option<&MaterialSpec> {
        self.entries.get(&normalize_material_name(onshape_name))
    }

    /// Resolve against explicit mappings first, then exact match (full or thickness-stripped)
    /// against `tech_names`. Returns `(material, how)`.
    pub fn resolve_with_tech_names(
        &self,
        label: &str,
        tech_names: &[String],
    ) -> (String, &'static str) {
        if let Some(hit) = self.resolve(label) {
            return (hit.rslaser_material.clone(), "mapped");
        }
        let norm_full = normalize_material_name(label);
        let norm_base = normalize_material_name(&strip_thickness(label));
        for nm in tech_names {
            let n = normalize_material_name(nm);
            if !n.is_empty() && (n == norm_base || n == norm_full) {
                return (nm.clone(), "same name");
            }
        }
        (String::new(), "unmapped")
    }

    pub fn to_json_map(&self) -> serde_json::Map<String, serde_json::Value> {
        let mut m = serde_json::Map::new();
        for (k, v) in &self.entries {
            m.insert(
                k.clone(),
                serde_json::Value::String(v.rslaser_material.clone()),
            );
        }
        m
    }

    pub fn from_json_map(map: &serde_json::Map<String, serde_json::Value>) -> Self {
        let mut out = Self::new();
        for (k, v) in map {
            if let Some(mat) = v.as_str()
                && !mat.trim().is_empty()
            {
                out.set_mapping(k, mat);
            }
        }
        out
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Normalize an Onshape material label by collapsing whitespace and lowercasing.
pub fn normalize_material_name(name: &str) -> String {
    name.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn parse_mm_number(s: &str) -> Option<f64> {
    s.replace(',', ".")
        .parse::<f64>()
        .ok()
        .filter(|v| *v > 0.0 && v.is_finite())
}

fn is_inch_suffix(rest: &str) -> bool {
    let trimmed = rest.trim_start();
    if trimmed.starts_with('"')
        || trimmed.starts_with("''")
        || trimmed.starts_with('″')
        || trimmed.starts_with('”')
    {
        return true;
    }
    let low = trimmed.to_ascii_lowercase();
    for kw in ["inches", "inch", "in.", "in"] {
        if let Some(after) = low.strip_prefix(kw)
            && !after
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
        {
            return true;
        }
    }
    false
}

fn inch_suffix_byte_len(rest: &str) -> Option<usize> {
    let leading = rest.len() - rest.trim_start().len();
    let trimmed = &rest[leading..];
    for sym in ["''", "\"", "″", "”"] {
        if let Some(after) = trimmed.strip_prefix(sym) {
            let _ = after;
            return Some(leading + sym.len());
        }
    }
    let low = trimmed.to_ascii_lowercase();
    for kw in ["inches", "inch", "in.", "in"] {
        if let Some(after) = low.strip_prefix(kw)
            && !after
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
        {
            return Some(leading + kw.len());
        }
    }
    None
}

fn find_thickness_span(text: &str) -> Option<(usize, usize, f64)> {
    let bytes = text.as_bytes();
    // 1. Fractional inches: e.g. `1/8"`, `1-1/2 in`, `3 / 16 inch`
    for i in 0..bytes.len() {
        if bytes[i] == b'/' {
            let mut l = i;
            while l > 0 && bytes[l - 1].is_ascii_whitespace() {
                l -= 1;
            }
            let num_end = l;
            while l > 0 && bytes[l - 1].is_ascii_digit() {
                l -= 1;
            }
            let num_start = l;
            if num_start == num_end {
                continue;
            }
            let mut r = i + 1;
            while r < bytes.len() && bytes[r].is_ascii_whitespace() {
                r += 1;
            }
            let den_start = r;
            while r < bytes.len() && bytes[r].is_ascii_digit() {
                r += 1;
            }
            let den_end = r;
            if den_start == den_end {
                continue;
            }
            let Some(suf_len) = inch_suffix_byte_len(&text[den_end..]) else {
                continue;
            };
            let num: f64 = text[num_start..num_end].parse().ok()?;
            let den: f64 = text[den_start..den_end].parse().ok()?;
            if den == 0.0 {
                continue;
            }
            let mut span_start = num_start;
            let mut whole = 0.0_f64;
            if num_start > 0
                && (bytes[num_start - 1] == b'-' || bytes[num_start - 1].is_ascii_whitespace())
            {
                let mut w_end = num_start - 1;
                while w_end > 0 && bytes[w_end - 1].is_ascii_whitespace() {
                    w_end -= 1;
                }
                let mut w_start = w_end;
                while w_start > 0 && bytes[w_start - 1].is_ascii_digit() {
                    w_start -= 1;
                }
                if w_end > w_start
                    && w_end - w_start <= 2
                    && (w_start == 0
                        || (!bytes[w_start - 1].is_ascii_digit()
                            && bytes[w_start - 1] != b'/'
                            && bytes[w_start - 1] != b'.'
                            && bytes[w_start - 1] != b','))
                {
                    whole = text[w_start..w_end].parse().unwrap_or(0.0);
                    span_start = w_start;
                }
            }
            let mm = (whole + num / den) * INCH_MM;
            return Some((
                span_start,
                den_end + suf_len,
                (mm * 10_000.0).round_ties_even() / 10_000.0,
            ));
        }
    }

    // 2. Decimal inches or mm
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit()
            || ((bytes[i] == b'.' || bytes[i] == b',')
                && bytes.get(i + 1).is_some_and(u8::is_ascii_digit))
        {
            if i > 0
                && (bytes[i - 1].is_ascii_digit()
                    || bytes[i - 1] == b'.'
                    || bytes[i - 1] == b','
                    || bytes[i - 1] == b'/')
            {
                i += 1;
                continue;
            }
            let start = i;
            let mut seen_sep = false;
            while i < bytes.len() {
                if bytes[i].is_ascii_digit() {
                    i += 1;
                } else if !seen_sep
                    && (bytes[i] == b'.' || bytes[i] == b',')
                    && bytes.get(i + 1).is_some_and(u8::is_ascii_digit)
                {
                    seen_sep = true;
                    i += 1;
                } else {
                    break;
                }
            }
            let num_str = &text[start..i];
            let rest = &text[i..];
            if is_inch_suffix(rest)
                && let Some(suf_len) = inch_suffix_byte_len(rest)
                && let Some(val) = parse_mm_number(num_str)
            {
                let mm = val * INCH_MM;
                return Some((
                    start,
                    i + suf_len,
                    (mm * 10_000.0).round_ties_even() / 10_000.0,
                ));
            }
            let leading = rest.len() - rest.trim_start().len();
            let rest_trim = &rest[leading..];
            let rest_low = rest_trim.to_ascii_lowercase();
            if let Some(after_mm) = rest_low.strip_prefix("mm")
                && !after_mm
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic())
                && let Some(val) = parse_mm_number(num_str)
            {
                return Some((start, i + leading + 2, val));
            }
        } else {
            i += 1;
        }
    }
    None
}

/// Extract a sheet thickness (mm) embedded in a material name (`3mm`, `0,8 mm`, `1/8"`, `0.125 in`, `1-1/2"`).
pub fn label_thickness_mm(text: &str) -> Option<f64> {
    find_thickness_span(text).map(|(_, _, mm)| mm)
}

/// Remove an embedded thickness token from a material label (`"Aluminum 1/8\""` -> `"Aluminum"`).
pub fn strip_thickness(text: &str) -> String {
    let mut cur = text.to_string();
    while let Some((s, e, _)) = find_thickness_span(&cur) {
        cur.replace_range(s..e, " ");
    }
    cur.replace("()", " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| matches!(c, ' ' | '-' | ',' | '/'))
        .to_string()
}

fn tokenize(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '.')
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect()
}

/// Classify a material name into a canonical metal family (empty string if unknown).
pub fn material_family(text: &str) -> &'static str {
    let low = text.to_lowercase();
    let toks = tokenize(text);
    const FAMILIES: &[(&str, &[&str])] = &[
        (
            "stainless",
            &[
                "stainless",
                "inox",
                "ss",
                "304",
                "316",
                "1.4301",
                "1.4404",
                "v2a",
                "v4a",
                "430",
            ],
        ),
        (
            "aluminium",
            &[
                "aluminium",
                "aluminum",
                "alu",
                "al",
                "almg",
                "almg3",
                "5052",
                "5083",
                "5754",
                "6061",
                "6063",
                "6082",
                "7075",
                "2024",
                "3003",
                "1100",
            ],
        ),
        ("brass", &["brass", "cuzn"]),
        ("copper", &["copper", "cu"]),
        ("titanium", &["titanium", "ti"]),
        (
            "steel",
            &[
                "steel",
                "mild",
                "s235",
                "s355",
                "dc01",
                "a36",
                "1018",
                "1020",
                "4130",
                "4140",
                "cold",
                "rolled",
                "crs",
                "hrs",
                "galvanized",
                "galvanised",
            ],
        ),
    ];
    for &(fam, words) in FAMILIES {
        if words.iter().any(|w| toks.iter().any(|t| t == w))
            || words.iter().any(|w| w.len() > 3 && low.contains(w))
        {
            return fam;
        }
    }
    ""
}

fn contains_word_phrase(haystack_low: &str, phrase: &str) -> bool {
    let bytes = haystack_low.as_bytes();
    let p_bytes = phrase.as_bytes();
    let mut start = 0;
    while let Some(rel) = haystack_low[start..].find(phrase) {
        let pos = start + rel;
        let end = pos + p_bytes.len();
        let before_ok = pos == 0 || !bytes[pos - 1].is_ascii_alphabetic();
        let after_ok = end >= bytes.len() || !bytes[end].is_ascii_alphabetic();
        if before_ok && after_ok {
            return true;
        }
        start = pos + 1;
    }
    false
}

/// Return true if the material name indicates a non-metal (plastic, wood, composite),
/// using strict ASCII word-boundary matching so `"Plate 3mm"` is never mistaken for `"pla"`.
pub fn is_non_metal(text: &str) -> bool {
    if !material_family(text).is_empty() {
        return false;
    }
    let low = text.to_lowercase();
    const NON_METALS: &[&str] = &[
        "polycarbonate",
        "lexan",
        "acrylic",
        "pmma",
        "plexi",
        "hdpe",
        "uhmw",
        "delrin",
        "acetal",
        "pom",
        "nylon",
        "abs",
        "petg",
        "pla",
        "plywood",
        "wood",
        "mdf",
        "carbon fiber",
        "carbon fibre",
        "g10",
        "fr4",
        "garolite",
        "polycarb",
        "pvc",
        "foam",
        "rubber",
    ];
    NON_METALS.iter().any(|w| contains_word_phrase(&low, w))
}

fn dice_similarity(a: &str, b: &str) -> f64 {
    let ab: Vec<char> = a.chars().collect();
    let bb: Vec<char> = b.chars().collect();
    if ab.is_empty() || bb.is_empty() {
        return 0.0;
    }
    if ab == bb {
        return 1.0;
    }
    if ab.len() < 2 || bb.len() < 2 {
        return if ab[0] == bb[0] { 0.5 } else { 0.0 };
    }
    let mut bigrams_a = BTreeMap::<(char, char), usize>::new();
    for w in ab.windows(2) {
        *bigrams_a.entry((w[0], w[1])).or_insert(0) += 1;
    }
    let mut overlap = 0usize;
    for w in bb.windows(2) {
        if let Some(c) = bigrams_a.get_mut(&(w[0], w[1]))
            && *c > 0
        {
            *c -= 1;
            overlap += 1;
        }
    }
    (2.0 * overlap as f64) / ((ab.len() - 1 + bb.len() - 1) as f64)
}

/// Suggest matching technology database material names for an Onshape material label.
pub fn suggest_materials(label: &str, tech_names: &[String], max_results: usize) -> Vec<String> {
    if tech_names.is_empty() || label.trim().is_empty() || max_results == 0 {
        return Vec::new();
    }
    let base = strip_thickness(label);
    let base_low = base.to_lowercase();
    let fam = material_family(&base);
    let base_toks: BTreeSet<String> = tokenize(&base).into_iter().collect();

    let mut seen = BTreeSet::new();
    let mut scored: Vec<(f64, String)> = Vec::new();
    for nm in tech_names {
        if !seen.insert(nm.clone()) {
            continue;
        }
        let mut score = dice_similarity(&base_low, &nm.to_lowercase());
        let nm_fam = material_family(nm);
        if !fam.is_empty() && nm_fam == fam {
            score += 1.0;
        } else if !fam.is_empty() && !nm_fam.is_empty() {
            score -= 1.0;
        }
        let nm_toks: BTreeSet<String> = tokenize(nm).into_iter().collect();
        let common = base_toks.intersection(&nm_toks).count();
        score += 0.2 * common as f64;
        if score > 0.45 {
            scored.push((score, nm.clone()));
        }
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored
        .into_iter()
        .take(max_results)
        .map(|(_, nm)| nm)
        .collect()
}
