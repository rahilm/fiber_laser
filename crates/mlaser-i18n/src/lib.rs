//! Internationalisation: `en.json` catalog, CLDR plural rules, live-switching `Translator`,
//! legacy vendor `Lang/*.txt` GBK/UTF-16 importer, and BiDi/RTL LTR-isolate helpers.

pub mod bidi;
pub mod catalog;
pub mod importer;
pub mod translator;

pub use bidi::{
    FSI, LRI, LRM, PDI, RLI, RLM, format_quantity, is_rtl_language, isolate_ltr, isolate_rtl,
    strip_bidi_controls, wrap_numeric_units,
};
pub use catalog::{
    Catalog, FORMAT, PLURAL_CATEGORIES, format_count, format_text, is_plural_id, plural_category,
};
pub use importer::{
    LANGUAGE_FILES, LegacyLangTable, decode_lang_bytes, find_lang_files, parse_lang_file,
};
pub use translator::{LANGUAGES, LanguageInfo, Translator};
