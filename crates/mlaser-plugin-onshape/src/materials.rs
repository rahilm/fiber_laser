//! Onshape-to-mlaser material name normalization, alias lookup, and thickness parsing.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const INCH_MM: f64 = 25.4;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MaterialSpec {
    pub onshape_name: String,
    pub mlaser_material: String,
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

    pub fn resolve(&self, onshape_name: &str) -> Option<&MaterialSpec> {
        self.entries.get(&normalize_material_name(onshape_name))
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Normalize an Onshape material label by collapsing whitespace and lowercasing (matching Python `MaterialMap.norm`).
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
    for kw in ["inches", "inch", "in."] {
        if let Some(after) = low.strip_prefix(kw)
            && !after
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic())
        {
            return true;
        }
    }
    if let Some(after) = low.strip_prefix("in")
        && !after
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
    {
        return true;
    }
    false
}

/// Extract a sheet thickness (mm) embedded in a material name (e.g., `3mm`, `0,8 mm`, `1/8"`, `0.125 in`, `1-1/2"`).
pub fn label_thickness_mm(text: &str) -> Option<f64> {
    let bytes = text.as_bytes();
    // 1. Look for fractional inches: e.g. `1/8"`, `1-1/2 in`, `3 / 16 inch`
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
            if !is_inch_suffix(&text[den_end..]) {
                continue;
            }
            let num: f64 = text[num_start..num_end].parse().ok()?;
            let den: f64 = text[den_start..den_end].parse().ok()?;
            if den == 0.0 {
                continue;
            }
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
                }
            }
            let mm = (whole + num / den) * INCH_MM;
            return Some((mm * 10_000.0).round_ties_even() / 10_000.0);
        }
    }

    // 2. Scan numeric tokens for decimal inches or mm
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
                && let Some(val) = parse_mm_number(num_str)
            {
                let mm = val * INCH_MM;
                return Some((mm * 10_000.0).round_ties_even() / 10_000.0);
            }
            let rest_trim = rest.trim_start();
            let rest_low = rest_trim.to_ascii_lowercase();
            if let Some(after_mm) = rest_low.strip_prefix("mm")
                && !after_mm
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic())
                && let Some(val) = parse_mm_number(num_str)
            {
                return Some(val);
            }
        } else {
            i += 1;
        }
    }
    None
}

/// Classify a material name into a canonical metal family (empty string if unknown).
pub fn material_family(text: &str) -> &'static str {
    let low = text.to_lowercase();
    let toks: Vec<&str> = low
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '.')
        .filter(|t| !t.is_empty())
        .collect();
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
        if words.iter().any(|w| toks.contains(w))
            || words.iter().any(|w| w.len() > 3 && low.contains(w))
        {
            return fam;
        }
    }
    ""
}

/// Return true if the material name indicates a non-metal (plastic, wood, composite).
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
    NON_METALS.iter().any(|w| low.contains(w))
}
