//! Legacy vendor `Lang/*.txt` (UTF-16LE/BE, UTF-8, or GBK) and `Lang/lang.ini` importer
//! (mirrors `rebuild/rslaser/i18n/importer.py` and `rebuild/rslaser/i18n/langfile.py`).

use encoding_rs::{GBK, UTF_16BE, UTF_16LE};
use indexmap::IndexMap;
use std::path::{Path, PathBuf};

pub const ZH_NAME: &str = "简体中文";
pub const EN_NAME: &str = "English";
const MAX_LINE_CHARS: usize = 1000;

/// Original language file stem -> `(BCP-47 code, native display name)`.
pub const LANGUAGE_FILES: &[(&str, &str, &str)] = &[
    ("lang", "zh", ZH_NAME),
    ("russian", "ru", "Русский"),
    ("german", "de", "Deutsch"),
    ("spanish", "es", "Español"),
    ("portuguese", "pt", "Português"),
    ("french", "fr", "Français"),
    ("italian", "it", "Italiano"),
    ("polish", "pl", "Polski"),
    ("vietnamese", "vi", "Tiếng Việt"),
    ("turkdili", "tr", "Türkçe"),
    ("turkish", "tr", "Türkçe"),
];

/// Decode raw vendor language file bytes (UTF-16LE/BE BOM, UTF-8/BOM, or GBK fallback).
pub fn decode_lang_bytes(raw: &[u8]) -> String {
    if raw.starts_with(&[0xFF, 0xFE]) {
        let (cow, _, _) = UTF_16LE.decode(&raw[2..]);
        return cow.into_owned();
    }
    if raw.starts_with(&[0xFE, 0xFF]) {
        let (cow, _, _) = UTF_16BE.decode(&raw[2..]);
        return cow.into_owned();
    }
    let slice = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw);
    if let Ok(s) = std::str::from_utf8(slice) {
        return s.to_string();
    }
    let (cow, _, _) = GBK.decode(raw);
    cow.into_owned()
}

fn truncate_line(line: &str) -> &str {
    match line.char_indices().nth(MAX_LINE_CHARS) {
        Some((idx, _)) => &line[..idx],
        None => line,
    }
}

fn unescape_crlf(s: &str) -> String {
    s.replace("\\r\\n", "\n").replace("\\n", "\n")
}

/// Find `.txt` language files under an install root (`Lang/`), a `Lang` folder, or a single file.
pub fn find_lang_files(path: &Path) -> Vec<PathBuf> {
    if path.is_file() {
        return vec![path.to_path_buf()];
    }
    for cand in [path.join("Lang"), path.join("lang"), path.to_path_buf()] {
        if cand.is_dir()
            && let Ok(rd) = std::fs::read_dir(&cand)
        {
            let mut files: Vec<PathBuf> = rd
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("txt"))
                })
                .collect();
            files.sort_by(|a, b| {
                a.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_lowercase()
                    .cmp(
                        &b.file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .to_lowercase(),
                    )
            });
            if !files.is_empty() {
                return files;
            }
        }
    }
    Vec::new()
}

/// Parse one vendor `Lang/*.txt` file into `(code, native_name, key -> text)`.
/// Returns `Ok(None)` when the filename stem is not in [`LANGUAGE_FILES`].
/// `lang.txt` yields its Chinese column (`field[1]`).
pub fn parse_lang_file(
    path: &Path,
) -> std::io::Result<Option<(String, String, IndexMap<String, String>)>> {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let Some(&(_, code, name)) = LANGUAGE_FILES.iter().find(|(st, _, _)| *st == stem) else {
        return Ok(None);
    };
    let raw = std::fs::read(path)?;
    let text = decode_lang_bytes(&raw);
    let min_fields = if stem == "lang" { 3 } else { 2 };
    let mut out = IndexMap::new();
    for line in text.lines() {
        let fields: Vec<&str> = truncate_line(line).split('#').collect();
        if fields.len() < min_fields || fields[0].is_empty() {
            continue;
        }
        out.entry(fields[0].to_string())
            .or_insert_with(|| unescape_crlf(fields[1]));
    }
    Ok(Some((code.to_string(), name.to_string(), out)))
}

/// Parsed multi-language table matching `LangModule.dll` / `rebuild/rslaser/i18n/langfile.py`.
#[derive(Debug, Clone, Default)]
pub struct LegacyLangTable {
    pub languages: Vec<String>,
    pub maps: Vec<IndexMap<String, String>>,
    pub current: usize,
}

impl LegacyLangTable {
    pub fn load(lang_dir: &Path) -> std::io::Result<Self> {
        let mut languages = vec![ZH_NAME.to_string(), EN_NAME.to_string()];
        let mut maps = vec![IndexMap::new(), IndexMap::new()];

        let main = lang_dir.join("lang.txt");
        if main.is_file() {
            let text = decode_lang_bytes(&std::fs::read(&main)?);
            for line in text.lines() {
                let fields: Vec<&str> = truncate_line(line).split('#').collect();
                if fields.len() < 3 {
                    continue;
                }
                maps[0]
                    .entry(fields[0].to_string())
                    .or_insert_with(|| fields[1].to_string());
                maps[1]
                    .entry(fields[0].to_string())
                    .or_insert_with(|| fields[2].to_string());
            }
        }

        let mut files: Vec<PathBuf> = std::fs::read_dir(lang_dir)?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("txt")))
            .collect();
        files.sort_by(|a, b| {
            a.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_lowercase()
                .cmp(
                    &b.file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .to_lowercase(),
                )
        });

        for p in files {
            let stem = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            if stem.eq_ignore_ascii_case("lang") {
                continue;
            }
            let text = decode_lang_bytes(&std::fs::read(&p)?);
            let mut m = IndexMap::new();
            for line in text.lines() {
                let fields: Vec<&str> = truncate_line(line).split('#').collect();
                if fields.len() >= 2 {
                    m.entry(fields[0].to_string())
                        .or_insert_with(|| fields[1].to_string());
                }
            }
            languages.push(stem);
            maps.push(m);
        }

        let mut table = Self {
            languages,
            maps,
            current: 0,
        };
        table.current = table.read_ini(&lang_dir.join("lang.ini"));
        Ok(table)
    }

    fn read_ini(&self, ini: &Path) -> usize {
        let Ok(raw) = std::fs::read(ini) else {
            return 0;
        };
        let text = decode_lang_bytes(&raw);
        let mut section = "";
        let mut val: Option<String> = None;
        for line in text.lines() {
            let s = line.trim();
            if s.starts_with('[') && s.ends_with(']') {
                section = &s[1..s.len() - 1];
            } else if section == "Global"
                && let Some((k, v)) = s.split_once('=')
                && k.trim() == "Lang"
            {
                val = Some(v.trim().to_string());
            }
        }
        let Some(val) = val else {
            return 0;
        };
        if let Some(idx) = self.languages.iter().position(|n| n == &val) {
            return idx;
        }
        if let Ok(i) = val.parse::<usize>()
            && i < self.languages.len()
        {
            return i;
        }
        0
    }

    pub fn index_of(&self, lang: Option<&str>) -> usize {
        let Some(name) = lang else {
            return self.current;
        };
        if let Some(idx) = self.languages.iter().position(|n| n == name) {
            return idx;
        }
        let low = name.to_ascii_lowercase();
        if let Some(idx) = self
            .languages
            .iter()
            .position(|n| n.to_ascii_lowercase() == low)
        {
            return idx;
        }
        match low.as_str() {
            "zh" | "cn" | "chinese" => 0,
            "en" | "english" => 1,
            _ => 1,
        }
    }

    pub fn tr<'a>(&'a self, key: &'a str, lang: Option<&str>) -> &'a str {
        let idx = self.index_of(lang);
        if let Some(v) = self.maps.get(idx).and_then(|m| m.get(key)) {
            return v.as_str();
        }
        if let Some(v) = self.maps.get(1).and_then(|m| m.get(key)) {
            return v.as_str();
        }
        key
    }
}
