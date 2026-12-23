//! String catalog (`rslaser-i18n/1`), CLDR plural rules, and placeholder formatting
//! (mirrors `rebuild/rslaser/i18n/__init__.py`).

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

pub const FORMAT: &str = "rslaser-i18n/1";
pub const PLURAL_CATEGORIES: &[&str] = &["zero", "one", "two", "few", "many", "other"];

static EN_CATALOG: OnceLock<Catalog> = OnceLock::new();

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Catalog {
    #[serde(rename = "language", default)]
    pub code: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub strings: IndexMap<String, String>,
    #[serde(default)]
    pub args: IndexMap<String, Vec<String>>,
    #[serde(default)]
    pub legacy: IndexMap<String, String>,
    #[serde(skip)]
    reverse_legacy: IndexMap<String, String>,
}

impl Catalog {
    pub fn new(
        code: impl Into<String>,
        name: impl Into<String>,
        strings: IndexMap<String, String>,
        args: IndexMap<String, Vec<String>>,
        legacy: IndexMap<String, String>,
    ) -> Self {
        let mut cat = Self {
            code: code.into(),
            name: name.into(),
            strings,
            args,
            legacy,
            reverse_legacy: IndexMap::new(),
        };
        cat.rebuild_reverse_legacy();
        cat
    }

    pub fn from_json_str(json: &str) -> Result<Self, serde_json::Error> {
        let mut cat: Catalog = serde_json::from_str(json)?;
        cat.rebuild_reverse_legacy();
        Ok(cat)
    }

    fn rebuild_reverse_legacy(&mut self) {
        self.reverse_legacy.clear();
        for (legacy, sid) in &self.legacy {
            self.reverse_legacy
                .entry(sid.clone())
                .or_insert_with(|| legacy.clone());
        }
    }

    /// Return the embedded English catalogue (`data/en.json`).
    pub fn load_en() -> &'static Catalog {
        EN_CATALOG.get_or_init(|| {
            Self::from_json_str(include_str!("../data/en.json"))
                .expect("embedded en.json must be valid rslaser-i18n/1 JSON")
        })
    }

    /// Resolve a readable id or a legacy `mf*`/`pd*` key to a readable id.
    pub fn resolve<'a>(&'a self, key: &'a str) -> Option<&'a str> {
        if self.strings.contains_key(key) {
            Some(key)
        } else {
            self.legacy.get(key).map(String::as_str)
        }
    }

    pub fn text(&self, key: &str) -> Option<&str> {
        let sid = self.resolve(key)?;
        self.strings.get(sid).map(String::as_str)
    }

    /// Original program's key for a readable id (or `key` itself if already a legacy key).
    pub fn legacy_key<'a>(&'a self, key: &'a str) -> Option<&'a str> {
        if self.legacy.contains_key(key) {
            Some(key)
        } else {
            self.reverse_legacy.get(key).map(String::as_str)
        }
    }

    /// Select the plural id `<base>.<category>` for count `n` in this catalog's language.
    pub fn plural_id(&self, base: &str, n: f64) -> Option<String> {
        let lang = if self.code.is_empty() {
            "en"
        } else {
            self.code.as_str()
        };
        for cat in [plural_category(lang, n), "other"] {
            let sid = format!("{base}.{cat}");
            if self.strings.get(&sid).is_some_and(|s| !s.trim().is_empty()) {
                return Some(sid);
            }
        }
        None
    }
}

pub fn is_plural_id(sid: &str) -> bool {
    let Some((_, last)) = sid.rsplit_once('.') else {
        return false;
    };
    PLURAL_CATEGORIES.contains(&last)
}

/// CLDR operands `(i, v)`: integer digits and count of visible nonzero fraction digits.
fn cldr_operands(n: f64) -> (u64, usize) {
    let abs = n.abs();
    if abs.is_finite() && abs.fract() == 0.0 && abs <= u64::MAX as f64 {
        return (abs as u64, 0);
    }
    let s = format!("{abs}");
    let (head, frac) = match s.split_once('.') {
        Some((h, f)) => (h, f.trim_end_matches('0')),
        None => (s.as_str(), ""),
    };
    let i = head.parse::<u64>().unwrap_or(0);
    (i, frac.len())
}

/// CLDR cardinal plural category (`"zero"`, `"one"`, `"two"`, `"few"`, `"many"`, `"other"`).
pub fn plural_category(lang: &str, n: f64) -> &'static str {
    let code = lang
        .split(['-', '_'])
        .next()
        .unwrap_or("en")
        .to_ascii_lowercase();
    let (i, v) = cldr_operands(n);
    match code.as_str() {
        "zh" | "ja" | "ko" | "vi" | "th" | "id" | "ms" | "lo" | "my" => "other",
        "ru" | "uk" | "be" => {
            if v != 0 {
                "other"
            } else if i % 10 == 1 && i % 100 != 11 {
                "one"
            } else if (2..=4).contains(&(i % 10)) && !(12..=14).contains(&(i % 100)) {
                "few"
            } else {
                "many"
            }
        }
        "pl" => {
            if v != 0 {
                "other"
            } else if i == 1 {
                "one"
            } else if (2..=4).contains(&(i % 10)) && !(12..=14).contains(&(i % 100)) {
                "few"
            } else {
                "many"
            }
        }
        "cs" | "sk" => {
            if v != 0 {
                "many"
            } else if i == 1 {
                "one"
            } else if (2..=4).contains(&i) {
                "few"
            } else {
                "other"
            }
        }
        "fr" | "pt" => {
            if i == 0 || i == 1 {
                "one"
            } else if v == 0 && i != 0 && i % 1_000_000 == 0 {
                "many"
            } else {
                "other"
            }
        }
        "es" | "it" => {
            if i == 1 && v == 0 {
                "one"
            } else if v == 0 && i != 0 && i % 1_000_000 == 0 {
                "many"
            } else {
                "other"
            }
        }
        "ar" => {
            if v != 0 {
                "other"
            } else if i == 0 {
                "zero"
            } else if i == 1 {
                "one"
            } else if i == 2 {
                "two"
            } else if (3..=10).contains(&(i % 100)) {
                "few"
            } else if (11..=99).contains(&(i % 100)) {
                "many"
            } else {
                "other"
            }
        }
        "he" | "iw" => {
            if i == 1 && v == 0 {
                "one"
            } else if i == 2 && v == 0 {
                "two"
            } else {
                "other"
            }
        }
        _ => {
            if i == 1 && v == 0 {
                "one"
            } else {
                "other"
            }
        }
    }
}

fn format_brace_placeholders(text: &str, kw: &IndexMap<String, String>) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut saw_brace = false;
    let mut i = 0;
    let bytes = text.as_bytes();
    while i < text.len() {
        if bytes[i] == b'{' {
            let close = text[i + 1..].find('}')? + i + 1;
            let inner = &text[i + 1..close];
            let name = inner.split_once(':').map_or(inner, |(n, _)| n);
            if !name.is_empty()
                && name
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                saw_brace = true;
                let val = kw.get(name)?;
                out.push_str(val);
                i = close + 1;
                continue;
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    saw_brace.then_some(out)
}

fn parse_printf_spec(s: &str) -> Option<(usize, Option<usize>, char)> {
    let bytes = s.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() && matches!(bytes[idx], b'-' | b'+' | b' ' | b'#' | b'0') {
        idx += 1;
    }
    while idx < bytes.len() && bytes[idx].is_ascii_digit() {
        idx += 1;
    }
    let mut prec = None;
    if idx < bytes.len() && bytes[idx] == b'.' {
        idx += 1;
        let p_start = idx;
        while idx < bytes.len() && bytes[idx].is_ascii_digit() {
            idx += 1;
        }
        if idx > p_start {
            prec = s[p_start..idx].parse::<usize>().ok();
        }
    }
    while idx < bytes.len() && bytes[idx] == b'l' {
        idx += 1;
    }
    let spec = s[idx..].chars().next()?;
    if matches!(spec, 'd' | 'f' | 's' | 'u' | 'x' | 'g' | 'c' | 'S') {
        Some((idx + spec.len_utf8(), prec, spec))
    } else {
        None
    }
}

fn format_printf_placeholders(text: &str, vals: &[String]) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut saw_printf = false;
    let mut arg_idx = 0usize;
    let mut i = 0usize;
    let bytes = text.as_bytes();
    while i < text.len() {
        if bytes[i] == b'%' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'%' {
                out.push('%');
                i += 2;
                continue;
            }
            if let Some((consumed, prec, spec)) = parse_printf_spec(&text[i + 1..]) {
                saw_printf = true;
                let raw = vals.get(arg_idx)?;
                arg_idx += 1;
                if spec == 'f'
                    && let Some(p) = prec
                    && let Ok(num) = raw.parse::<f64>()
                {
                    out.push_str(&format!("{num:.p$}"));
                } else {
                    out.push_str(raw);
                }
                i += 1 + consumed;
                continue;
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    saw_printf.then_some(out)
}

/// Fill named `{x}` or printf `%d`/`%.1f`/`%s` placeholders in `text`.
/// Leaves `text` unchanged when placeholders cannot be satisfied.
pub fn format_text(
    text: &str,
    names: &[&str],
    args: &[String],
    kwargs: &IndexMap<String, String>,
) -> String {
    let mut kw = kwargs.clone();
    for (n, v) in names.iter().zip(args.iter()) {
        kw.entry((*n).to_string()).or_insert_with(|| v.clone());
    }
    if text.contains('{')
        && let Some(formatted) = format_brace_placeholders(text, &kw)
    {
        return formatted;
    }
    if text.contains('%') {
        let vals: Vec<String> = if !names.is_empty() && names.iter().all(|n| kw.contains_key(*n)) {
            names.iter().map(|n| kw[*n].clone()).collect()
        } else {
            args.to_vec()
        };
        if let Some(formatted) = format_printf_placeholders(text, &vals) {
            return formatted;
        }
    }
    text.to_string()
}

/// Format a numeric count for `{n}` without trailing `.0` when integer-valued.
pub fn format_count(n: f64) -> String {
    if n.is_finite() && n.fract() == 0.0 && n.abs() <= i64::MAX as f64 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}
