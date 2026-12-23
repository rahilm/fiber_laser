//! Thread-safe live-switching [`Translator`] backed by [`Catalog`]s and imported legacy tables.

use crate::catalog::{Catalog, format_count, format_text, plural_category};
use crate::importer::{find_lang_files, parse_lang_file};
use indexmap::IndexMap;
use parking_lot::RwLock;
use std::path::Path;
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LanguageInfo {
    pub index: u8,
    pub code: &'static str,
    pub name: &'static str,
}

/// Supported languages matching `rebuild/rslaser/ui/i18n.py::LANGUAGES`.
pub const LANGUAGES: &[LanguageInfo] = &[
    LanguageInfo {
        index: 1,
        code: "en",
        name: "English",
    },
    LanguageInfo {
        index: 0,
        code: "zh",
        name: "简体中文",
    },
    LanguageInfo {
        index: 2,
        code: "ru",
        name: "Русский",
    },
    LanguageInfo {
        index: 3,
        code: "de",
        name: "Deutsch",
    },
    LanguageInfo {
        index: 4,
        code: "es",
        name: "Español",
    },
    LanguageInfo {
        index: 5,
        code: "pt",
        name: "Português",
    },
    LanguageInfo {
        index: 6,
        code: "fr",
        name: "Français",
    },
    LanguageInfo {
        index: 7,
        code: "it",
        name: "Italiano",
    },
    LanguageInfo {
        index: 8,
        code: "pl",
        name: "Polski",
    },
    LanguageInfo {
        index: 9,
        code: "vi",
        name: "Tiếng Việt",
    },
    LanguageInfo {
        index: 10,
        code: "tr",
        name: "Türkçe",
    },
];

type ChangeListener = Arc<dyn Fn(&str) + Send + Sync + 'static>;

struct TranslatorState {
    en: Catalog,
    catalogs: IndexMap<String, Catalog>,
    imported: IndexMap<String, IndexMap<String, String>>,
    language: String,
    listeners: Vec<ChangeListener>,
}

/// Live-switching string translator (safe to clone/share across UI and worker threads).
#[derive(Clone)]
pub struct Translator {
    inner: Arc<RwLock<TranslatorState>>,
}

impl Default for Translator {
    fn default() -> Self {
        Self::new()
    }
}

impl Translator {
    /// Construct a translator backed by the embedded shipped `en.json` catalog.
    pub fn new() -> Self {
        Self::with_english(Catalog::load_en().clone())
    }

    pub fn with_english(en: Catalog) -> Self {
        Self {
            inner: Arc::new(RwLock::new(TranslatorState {
                en,
                catalogs: IndexMap::new(),
                imported: IndexMap::new(),
                language: "en".to_string(),
                listeners: Vec::new(),
            })),
        }
    }

    pub fn register_catalog(&self, catalog: Catalog) {
        self.inner
            .write()
            .catalogs
            .insert(catalog.code.clone(), catalog);
    }

    pub fn register_imported(
        &self,
        code: impl Into<String>,
        legacy_strings: IndexMap<String, String>,
    ) {
        self.inner
            .write()
            .imported
            .insert(code.into(), legacy_strings);
    }

    /// Load legacy vendor `Lang/*.txt` files directly from `path` (install folder, `Lang/`, or file).
    pub fn load_lang_dir(&self, path: &Path) -> std::io::Result<Vec<String>> {
        let mut codes = Vec::new();
        for f in find_lang_files(path) {
            if let Some((code, _name, texts)) = parse_lang_file(&f)? {
                self.inner
                    .write()
                    .imported
                    .entry(code.clone())
                    .or_default()
                    .extend(texts);
                codes.push(code);
            }
        }
        Ok(codes)
    }

    pub fn language(&self) -> String {
        self.inner.read().language.clone()
    }

    /// Switch active language and notify all registered listeners.
    pub fn set_language(&self, code: &str) -> Result<(), String> {
        let listeners = {
            let mut st = self.inner.write();
            let known = code == "en"
                || st.catalogs.contains_key(code)
                || st.imported.contains_key(code)
                || LANGUAGES.iter().any(|li| li.code == code);
            if !known {
                return Err(format!("unknown language code '{code}'"));
            }
            st.language = code.to_string();
            st.listeners.clone()
        };
        for cb in listeners {
            cb(code);
        }
        Ok(())
    }

    pub fn on_change(&self, cb: impl Fn(&str) + Send + Sync + 'static) {
        self.inner.write().listeners.push(Arc::new(cb));
    }

    pub fn available(&self) -> Vec<LanguageInfo> {
        let st = self.inner.read();
        LANGUAGES
            .iter()
            .copied()
            .filter(|li| {
                li.code == "en"
                    || st.catalogs.contains_key(li.code)
                    || st.imported.get(li.code).is_some_and(|m| !m.is_empty())
            })
            .collect()
    }

    fn lookup_in_state(&self, st: &TranslatorState, key: &str, code: &str) -> Option<String> {
        let sid = st.en.resolve(key);
        if code != "en" {
            if let Some(id) = sid
                && let Some(cat) = st.catalogs.get(code)
                && let Some(t) = cat.strings.get(id)
                && !t.trim().is_empty()
            {
                return Some(t.clone());
            }
            if let Some(tbl) = st.imported.get(code) {
                let legacy = st.en.legacy_key(key).unwrap_or(key);
                if let Some(t) = tbl.get(legacy)
                    && !t.trim().is_empty()
                {
                    return Some(t.clone());
                }
            }
        }
        sid.and_then(|id| st.en.strings.get(id).cloned())
    }

    pub fn has(&self, key: &str) -> bool {
        let st = self.inner.read();
        st.en.resolve(key).is_some()
            || st
                .imported
                .get(&st.language)
                .is_some_and(|m| m.contains_key(key))
    }

    pub fn tr(&self, key: &str) -> String {
        self.tr_default(key, key)
    }

    pub fn tr_default(&self, key: &str, default: &str) -> String {
        let st = self.inner.read();
        self.lookup_in_state(&st, key, &st.language)
            .unwrap_or_else(|| default.to_string())
    }

    pub fn format(&self, key: &str, kwargs: &IndexMap<String, String>) -> String {
        let st = self.inner.read();
        let text = self
            .lookup_in_state(&st, key, &st.language)
            .unwrap_or_else(|| key.to_string());
        let names: Vec<&str> = st
            .en
            .resolve(key)
            .and_then(|sid| st.en.args.get(sid))
            .map(|v| v.iter().map(String::as_str).collect())
            .unwrap_or_default();
        format_text(&text, &names, &[], kwargs)
    }

    /// Look up `<base>.<CLDR category>`, falling back to `.other`, then English.
    pub fn plural(&self, base: &str, n: f64, kwargs: &IndexMap<String, String>) -> String {
        let mut kw = kwargs.clone();
        kw.entry("n".to_string()).or_insert_with(|| format_count(n));
        let st = self.inner.read();
        let names: Vec<&str> = st
            .en
            .args
            .get(&format!("{base}.other"))
            .map(|v| v.iter().map(String::as_str).collect())
            .unwrap_or_default();
        if st.language != "en"
            && let Some(cat) = st.catalogs.get(&st.language)
        {
            for c in [plural_category(&st.language, n), "other"] {
                let sid = format!("{base}.{c}");
                if let Some(t) = cat.strings.get(&sid)
                    && !t.trim().is_empty()
                {
                    return format_text(t, &names, &[], &kw);
                }
            }
        }
        if let Some(sid) = st.en.plural_id(base, n)
            && let Some(t) = st.en.strings.get(&sid)
        {
            let en_names: Vec<&str> = st
                .en
                .args
                .get(&sid)
                .map(|v| v.iter().map(String::as_str).collect())
                .unwrap_or_default();
            return format_text(t, &en_names, &[], &kw);
        }
        format_text(base, &names, &[], &kw)
    }

    pub fn tr_param(&self, key: &str) -> (String, String) {
        let t = self.tr(key);
        if let Some((g, n)) = t.split_once('.') {
            (g.trim().to_string(), n.trim().to_string())
        } else {
            (String::new(), t.trim().to_string())
        }
    }

    /// Translate operator log lines, expanding leading opaque keys (`mf15: ...`) and stripping
    /// bracketed card command dumps like `([9999, 5, 0, 0])`.
    pub fn log_text(&self, msg: &str) -> String {
        let mut s = msg.to_string();
        if let Some((head, tail)) = msg.split_once(':') {
            let key = head.trim();
            if is_opaque_key(key) && self.has(key) {
                let text = self.tr(key);
                if !text.contains('{') && !text.contains('%') {
                    let clean_head = text.trim_end_matches(['.', ':']);
                    let detail = tail.trim();
                    s = if detail.is_empty() {
                        clean_head.to_string()
                    } else {
                        format!("{clean_head}: {detail}")
                    };
                }
            }
        }
        // Remove parenthesized command arrays like "([9999, 5, 0, 0])"
        let mut cleaned = String::with_capacity(s.len());
        let mut i = 0;
        while i < s.len() {
            if s.as_bytes()[i] == b'('
                && let Some(rel_end) = s[i..].find(')')
            {
                let inner = &s[i + 1..i + rel_end];
                if inner.contains('[') && inner.contains(']') {
                    i += rel_end + 1;
                    continue;
                }
            }
            let ch = s[i..].chars().next().unwrap();
            cleaned.push(ch);
            i += ch.len_utf8();
        }
        let collapsed: String = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut chars = collapsed.chars();
        match chars.next() {
            Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
            None => String::new(),
        }
    }
}

fn is_opaque_key(s: &str) -> bool {
    let mut chars = s.chars();
    let mut alpha = 0usize;
    let mut digit = 0usize;
    while let Some(c) = chars.next() {
        if c.is_ascii_lowercase() && digit == 0 {
            alpha += 1;
            if alpha > 3 {
                return false;
            }
        } else if c.is_ascii_digit() || c == '_' {
            if alpha == 0 {
                return false;
            }
            if c.is_ascii_digit() {
                digit += 1;
            }
        } else {
            return false;
        }
    }
    alpha >= 1 && digit >= 1
}
