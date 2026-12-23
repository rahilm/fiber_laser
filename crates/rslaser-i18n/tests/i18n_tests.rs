use encoding_rs::GBK;
use indexmap::IndexMap;
use rslaser_i18n::bidi::{
    LRI, PDI, format_quantity, is_rtl_language, isolate_ltr, strip_bidi_controls,
    wrap_numeric_units,
};
use rslaser_i18n::catalog::{Catalog, format_text, is_plural_id, plural_category};
use rslaser_i18n::importer::{
    LegacyLangTable, decode_lang_bytes, find_lang_files, parse_lang_file,
};
use rslaser_i18n::translator::Translator;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tempfile::tempdir;

#[test]
fn shipped_en_catalog_loads_readable_and_legacy_keys() {
    let en = Catalog::load_en();
    assert_eq!(en.code, "en");
    assert_eq!(en.name, "English");
    assert!(en.strings.len() > 4000);
    assert_eq!(en.resolve("mf15"), Some("cmd.machine.home"));
    assert_eq!(en.text("mf15"), Some("Home X/Y"));
    assert_eq!(en.text("cmd.machine.home"), Some("Home X/Y"));
    assert_eq!(en.legacy_key("cmd.machine.home"), Some("mf15"));
    assert_eq!(en.legacy_key("mf15"), Some("mf15"));
    assert!(is_plural_id("a11y.canvas.summary.one"));
    assert!(!is_plural_id("cmd.machine.home"));
}

#[test]
fn cldr_plural_rules_match_all_test_vectors() {
    let cases = [
        ("en", 0.0, "other"),
        ("en", 1.0, "one"),
        ("en", 2.0, "other"),
        ("en", 1.5, "other"),
        ("de", 1.0, "one"),
        ("tr", 1.0, "one"),
        ("it", 5.0, "other"),
        ("fr", 0.0, "one"),
        ("fr", 1.0, "one"),
        ("fr", 2.0, "other"),
        ("fr", 1_000_000.0, "many"),
        ("pt", 0.0, "one"),
        ("es", 1_000_000.0, "many"),
        ("ru", 1.0, "one"),
        ("ru", 21.0, "one"),
        ("ru", 11.0, "many"),
        ("ru", 2.0, "few"),
        ("ru", 24.0, "few"),
        ("ru", 12.0, "many"),
        ("ru", 5.0, "many"),
        ("ru", 1.5, "other"),
        ("pl", 1.0, "one"),
        ("pl", 2.0, "few"),
        ("pl", 22.0, "few"),
        ("pl", 12.0, "many"),
        ("pl", 21.0, "many"),
        ("pl", 5.0, "many"),
        ("cs", 1.0, "one"),
        ("cs", 3.0, "few"),
        ("cs", 5.0, "other"),
        ("cs", 1.5, "many"),
        ("zh", 1.0, "other"),
        ("vi", 3.0, "other"),
        ("xx", 1.0, "one"),
        // Arabic: all 6 CLDR categories!
        ("ar", 0.0, "zero"),
        ("ar", 1.0, "one"),
        ("ar", 2.0, "two"),
        ("ar", 3.0, "few"),
        ("ar", 10.0, "few"),
        ("ar", 11.0, "many"),
        ("ar", 99.0, "many"),
        ("ar", 100.0, "other"),
        ("ar", 103.0, "few"),
        ("ar", 1.5, "other"),
        // Hebrew
        ("he", 1.0, "one"),
        ("he", 2.0, "two"),
        ("he", 5.0, "other"),
    ];
    for (lang, n, want) in cases {
        assert_eq!(plural_category(lang, n), want, "lang={lang} n={n}");
    }
}

#[test]
fn format_text_supports_named_and_printf_placeholders() {
    let mut kw = IndexMap::new();
    kw.insert("minutes".to_string(), "3".to_string());
    kw.insert("seconds".to_string(), "15".to_string());
    assert_eq!(
        format_text(
            "ETA {minutes} min {seconds} s",
            &["minutes", "seconds"],
            &[],
            &kw
        ),
        "ETA 3 min 15 s"
    );
    assert_eq!(
        format_text("%d min %s s", &["minutes", "seconds"], &[], &kw),
        "3 min 15 s"
    );
    let mut kw2 = IndexMap::new();
    kw2.insert("x".to_string(), "1.25".to_string());
    assert_eq!(format_text("pos=%.1f mm", &["x"], &[], &kw2), "pos=1.2 mm");
    // Unmatched placeholder leaves text intact
    assert_eq!(
        format_text("hello {missing}", &[], &[], &IndexMap::new()),
        "hello {missing}"
    );
}

#[test]
fn translator_live_switching_plurals_and_fallback() {
    let mut en_strings = IndexMap::new();
    en_strings.insert("t.parts.one".into(), "{n} part".into());
    en_strings.insert("t.parts.other".into(), "{n} parts".into());
    en_strings.insert("cmd.machine.home".into(), "Home X/Y".into());
    let mut en_args = IndexMap::new();
    en_args.insert("t.parts.one".into(), vec!["n".into()]);
    en_args.insert("t.parts.other".into(), vec!["n".into()]);
    let mut en_legacy = IndexMap::new();
    en_legacy.insert("mf15".into(), "cmd.machine.home".into());
    let en = Catalog::new("en", "English", en_strings, en_args, en_legacy);

    let mut ru_strings = IndexMap::new();
    ru_strings.insert("t.parts.one".into(), "{n} деталь".into());
    ru_strings.insert("t.parts.few".into(), "{n} детали".into());
    ru_strings.insert("t.parts.many".into(), "{n} деталей".into());
    ru_strings.insert("t.parts.other".into(), "{n} детали".into());
    ru_strings.insert("cmd.machine.home".into(), "Домой X/Y".into());
    let ru = Catalog::new(
        "ru",
        "Русский",
        ru_strings,
        IndexMap::new(),
        IndexMap::new(),
    );

    let t = Translator::with_english(en);
    t.register_catalog(ru);
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_cb = Arc::clone(&hits);
    t.on_change(move |_lang| {
        hits_cb.fetch_add(1, Ordering::Relaxed);
    });

    assert_eq!(t.tr("mf15"), "Home X/Y");
    assert_eq!(t.plural("t.parts", 1.0, &IndexMap::new()), "1 part");
    assert_eq!(t.plural("t.parts", 2.0, &IndexMap::new()), "2 parts");

    t.set_language("ru").unwrap();
    assert_eq!(hits.load(Ordering::Relaxed), 1);
    assert_eq!(t.tr("mf15"), "Домой X/Y");
    assert_eq!(t.plural("t.parts", 1.0, &IndexMap::new()), "1 деталь");
    assert_eq!(t.plural("t.parts", 3.0, &IndexMap::new()), "3 детали");
    assert_eq!(t.plural("t.parts", 5.0, &IndexMap::new()), "5 деталей");
    assert_eq!(t.plural("t.parts", 21.0, &IndexMap::new()), "21 деталь");

    // Partial catalog falls back to .other then English
    let mut partial = IndexMap::new();
    partial.insert("t.parts.other".into(), "{n} шт.".into());
    t.register_catalog(Catalog::new(
        "pl",
        "Polski",
        partial,
        IndexMap::new(),
        IndexMap::new(),
    ));
    t.set_language("pl").unwrap();
    assert_eq!(t.plural("t.parts", 5.0, &IndexMap::new()), "5 шт.");
    assert_eq!(t.tr("cmd.machine.home"), "Home X/Y");
}

#[test]
fn legacy_importer_handles_utf16le_and_gbk_and_first_wins() {
    let dir = tempdir().unwrap();
    let lang_dir = dir.path().join("Lang");
    std::fs::create_dir_all(&lang_dir).unwrap();

    // UTF-16LE BOM lang.txt: key#zh#en (duplicate key keeps first)
    let zh_text =
        "mf15#回原点#Home X/Y\nmf15#忽略#Ignore\nbadline\nmf16#换行\\n第二行#Line1\\nLine2\n";
    let mut utf16 = vec![0xFFu8, 0xFEu8];
    for unit in zh_text.encode_utf16() {
        utf16.extend_from_slice(&unit.to_le_bytes());
    }
    let lang_txt = lang_dir.join("lang.txt");
    std::fs::write(&lang_txt, &utf16).unwrap();

    // GBK German.txt: key#text (lowercase 'ü' and CJK chars are valid multi-byte GBK, invalid UTF-8)
    let de_src = "mf15#Ursprung anfahren\nmf20#überprüfung 校验\n";
    let (gbk_bytes, _, had_err) = GBK.encode(de_src);
    assert!(!had_err);
    assert!(std::str::from_utf8(gbk_bytes.as_ref()).is_err());
    let de_txt = lang_dir.join("German.txt");
    std::fs::write(&de_txt, gbk_bytes.as_ref()).unwrap();

    assert_eq!(decode_lang_bytes(gbk_bytes.as_ref()), de_src);

    let files = find_lang_files(dir.path());
    assert_eq!(files.len(), 2);

    let (zh_code, zh_name, zh_map) = parse_lang_file(&lang_txt).unwrap().unwrap();
    assert_eq!(zh_code, "zh");
    assert_eq!(zh_name, "简体中文");
    assert_eq!(zh_map.get("mf15").map(String::as_str), Some("回原点"));
    assert_eq!(zh_map.get("mf16").map(String::as_str), Some("换行\n第二行"));

    let (de_code, de_name, de_map) = parse_lang_file(&de_txt).unwrap().unwrap();
    assert_eq!(de_code, "de");
    assert_eq!(de_name, "Deutsch");
    assert_eq!(
        de_map.get("mf15").map(String::as_str),
        Some("Ursprung anfahren")
    );
    assert_eq!(
        de_map.get("mf20").map(String::as_str),
        Some("überprüfung 校验")
    );

    // Full LegacyLangTable with lang.ini
    std::fs::write(lang_dir.join("lang.ini"), b"[Global]\nLang=German\n").unwrap();
    let tbl = LegacyLangTable::load(&lang_dir).unwrap();
    assert_eq!(tbl.tr("mf15", None), "Ursprung anfahren");
    assert_eq!(tbl.tr("mf15", Some("zh")), "回原点");
    assert_eq!(tbl.tr("mf15", Some("en")), "Home X/Y");
}

#[test]
fn bidi_rtl_wraps_numeric_quantities_in_unicode_ltr_isolates() {
    assert!(is_rtl_language("ar"));
    assert!(is_rtl_language("ar-SA"));
    assert!(is_rtl_language("he_IL"));
    assert!(is_rtl_language("fa"));
    assert!(!is_rtl_language("en"));
    assert!(!is_rtl_language("zh"));

    let isolated = isolate_ltr("0.1 mm");
    assert_eq!(isolated, format!("{LRI}0.1 mm{PDI}"));
    assert!(isolated.starts_with('\u{2066}'));
    assert!(isolated.ends_with('\u{2069}'));
    assert_eq!(strip_bidi_controls(&isolated), "0.1 mm");

    assert_eq!(format_quantity("0.1 mm", false), "0.1 mm");
    assert_eq!(format_quantity("0.1 mm", true), "\u{2066}0.1 mm\u{2069}");

    let sentence = "عرض الشق 0.1 mm والسرعة 120.5 mm/s والارتفاع -5 µm";
    let wrapped = wrap_numeric_units(sentence, true);
    assert!(wrapped.contains("\u{2066}0.1 mm\u{2069}"));
    assert!(wrapped.contains("\u{2066}120.5 mm/s\u{2069}"));
    assert!(wrapped.contains("\u{2066}-5 µm\u{2069}"));
    assert_eq!(strip_bidi_controls(&wrapped), sentence);
    assert_eq!(wrap_numeric_units(sentence, false), sentence);
}

#[test]
fn log_text_strips_opaque_keys_and_command_words() {
    let t = Translator::new();
    let line = t.log_text("mf15: move to (0.000, 0.000) ([9999, 5, 0, 0])");
    assert!(!line.contains("mf15"));
    assert!(!line.contains("9999"));
    assert!(line.contains("Home X/Y"));
}
