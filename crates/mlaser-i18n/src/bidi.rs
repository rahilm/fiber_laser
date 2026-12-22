//! BiDi/RTL helpers wrapping numeric quantities + units in Unicode LTR isolates
//! (`U+2066`..`U+2069`) so `"0.1 mm"` never flips to `"mm 0.1"` in Arabic/RTL layouts.

/// Left-to-Right Isolate (`U+2066`).
pub const LRI: char = '\u{2066}';
/// Right-to-Left Isolate (`U+2067`).
pub const RLI: char = '\u{2067}';
/// First Strong Isolate (`U+2068`).
pub const FSI: char = '\u{2068}';
/// Pop Directional Isolate (`U+2069`).
pub const PDI: char = '\u{2069}';
/// Left-to-Right Mark (`U+200E`).
pub const LRM: char = '\u{200E}';
/// Right-to-Left Mark (`U+200F`).
pub const RLM: char = '\u{200F}';

/// True when `lang` is a right-to-left language code (handles BCP-47 tags such as `"ar-SA"`).
pub fn is_rtl_language(lang: &str) -> bool {
    let base = lang
        .split(['-', '_'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        base.as_str(),
        "ar" | "he" | "iw" | "fa" | "ur" | "yi" | "ps" | "sd" | "ug" | "dv"
    )
}

/// Wrap `text` in Unicode Left-to-Right Isolate (`U+2066`..`U+2069`).
pub fn isolate_ltr(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 6);
    out.push(LRI);
    out.push_str(text);
    out.push(PDI);
    out
}

/// Wrap `text` in Unicode Right-to-Left Isolate (`U+2067`..`U+2069`).
pub fn isolate_rtl(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 6);
    out.push(RLI);
    out.push_str(text);
    out.push(PDI);
    out
}

/// Format a numeric quantity + unit string for display, wrapping in LTR isolates when `rtl`.
pub fn format_quantity(value_and_unit: &str, rtl: bool) -> String {
    if rtl {
        isolate_ltr(value_and_unit)
    } else {
        value_and_unit.to_string()
    }
}

/// Strip Unicode BiDi directional marks, embeddings, overrides, and isolates.
pub fn strip_bidi_controls(text: &str) -> String {
    text.chars()
        .filter(|&ch| {
            !matches!(
                ch,
                '\u{200E}'
                    | '\u{200F}'
                    | '\u{202A}'..='\u{202E}'
                    | '\u{2066}'..='\u{2069}'
            )
        })
        .collect()
}

const KNOWN_UNITS: &[&str] = &[
    "mm/min", "mm/s", "in/min", "m/min", "cm/s", "mm", "cm", "µm", "μm", "um", "nm", "ms", "min",
    "sec", "kHz", "MHz", "Hz", "kW", "mW", "W", "bar", "MPa", "kPa", "psi", "deg", "°", "ipm",
    "in", "ft", "s", "h", "%", "V", "A", "mA",
];

fn match_unit(s: &str) -> Option<usize> {
    for &unit in KNOWN_UNITS {
        if let Some(rest) = s.strip_prefix(unit) {
            let next_ok = rest
                .chars()
                .next()
                .is_none_or(|c| !c.is_alphanumeric() && c != '_');
            if next_ok {
                return Some(unit.len());
            }
        }
    }
    None
}

/// Wrap numeric quantities (optionally signed/decimal) together with following unit tokens
/// in Unicode LTR isolates (`U+2066..U+2069`) when `rtl == true`.
pub fn wrap_numeric_units(text: &str, rtl: bool) -> String {
    if !rtl {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len() + 16);
    let mut i = 0;
    let bytes = text.as_bytes();
    while i < text.len() {
        let ch = text[i..].chars().next().unwrap();
        let starts_num = ch.is_ascii_digit()
            || ((ch == '-' || ch == '+')
                && text[i + ch.len_utf8()..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_digit()));
        if starts_num {
            let start = i;
            i += ch.len_utf8();
            while i < bytes.len()
                && (bytes[i].is_ascii_digit() || bytes[i] == b'.' || bytes[i] == b',')
            {
                i += 1;
            }
            // Optional single ASCII space followed by a known unit
            let after_num = i;
            let mut end = after_num;
            let rest = &text[after_num..];
            if let Some(after_sp) = rest.strip_prefix(' ') {
                if let Some(ulen) = match_unit(after_sp) {
                    end = after_num + 1 + ulen;
                }
            } else if let Some(ulen) = match_unit(rest) {
                end = after_num + ulen;
            }
            if end > after_num {
                out.push(LRI);
                out.push_str(&text[start..end]);
                out.push(PDI);
                i = end;
            } else {
                out.push_str(&text[start..after_num]);
            }
        } else {
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}
