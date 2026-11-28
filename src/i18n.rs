//! UI translations.
//!
//! Adding a language takes exactly two steps:
//! 1. create `locales/<code>.json` (a flat JSON object, key -> text; copy `locales/en.json`);
//! 2. add one `Locale { .. }` line to [`LOCALES`] below.
//!
//! Placeholders are written `{name}` and filled by [`tf`]. A missing key falls back to English,
//! then to the key itself. The unit tests check that every locale has the same keys and
//! placeholders as English and that every key used in `src/` exists.

use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

pub struct Locale {
    /// Language code, also the file name (`locales/<code>.json`).
    pub code: &'static str,
    /// Name shown in the language selector, written in that language.
    pub name: &'static str,
    pub source: &'static str,
}

pub const FALLBACK: &str = "en";

pub const LOCALES: &[Locale] = &[
    Locale { code: "en", name: "English", source: include_str!("../locales/en.json") },
    Locale { code: "es", name: "Español", source: include_str!("../locales/es.json") },
];

#[cfg(not(test))]
const INITIAL: &str = FALLBACK;
// Unit tests that assert text expect the original Spanish wording unless they pick a language.
#[cfg(test)]
const INITIAL: &str = "es";

static CURRENT: RwLock<&'static str> = RwLock::new(INITIAL);

#[cfg(test)]
thread_local! {
    static OVERRIDE: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

type Catalog = HashMap<String, String>;

fn catalogs() -> &'static HashMap<&'static str, Catalog> {
    static CATALOGS: OnceLock<HashMap<&'static str, Catalog>> = OnceLock::new();
    CATALOGS.get_or_init(|| {
        LOCALES
            .iter()
            .map(|l| (l.code, serde_json::from_str(l.source).unwrap_or_default()))
            .collect()
    })
}

fn registered(code: &str) -> Option<&'static str> {
    LOCALES.iter().find(|l| l.code.eq_ignore_ascii_case(code)).map(|l| l.code)
}

/// Maps a BCP-47 tag such as "es-MX" to a registered locale code, English when unknown.
pub fn match_locale(tag: &str) -> &'static str {
    let tag = tag.trim().replace('_', "-");
    registered(&tag)
        .or_else(|| registered(tag.split('-').next().unwrap_or("")))
        .unwrap_or(FALLBACK)
}

/// The Windows UI language tag, for example "es-MX".
#[cfg(windows)]
fn system_tag() -> Option<String> {
    use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
    let mut buf = [0u16; 85];
    let len = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    (len > 1).then(|| String::from_utf16_lossy(&buf[..len as usize - 1]))
}

#[cfg(not(windows))]
fn system_tag() -> Option<String> {
    None
}

/// Resolves the saved preference (`None` follows the system language) to a locale code.
pub fn resolve(preference: Option<&str>) -> &'static str {
    match preference {
        Some(code) => registered(code).unwrap_or(FALLBACK),
        None => system_tag().map_or(FALLBACK, |tag| match_locale(&tag)),
    }
}

/// Applies the saved preference as the current language.
pub fn apply(preference: Option<&str>) {
    set_language(resolve(preference));
}

pub fn set_language(code: &str) {
    if let Ok(mut current) = CURRENT.write() {
        *current = registered(code).unwrap_or(FALLBACK);
    }
}

pub fn current() -> &'static str {
    #[cfg(test)]
    if let Some(code) = OVERRIDE.with(|o| o.get()) {
        return code;
    }
    CURRENT.read().map_or(FALLBACK, |c| *c)
}

/// Runs `f` with a language fixed for the calling thread only, so parallel tests do not race.
#[cfg(test)]
pub fn with_language<R>(code: &'static str, f: impl FnOnce() -> R) -> R {
    let previous = OVERRIDE.with(|o| o.replace(Some(code)));
    let result = f();
    OVERRIDE.with(|o| o.set(previous));
    result
}

fn lookup(code: &str, key: &str) -> Option<&'static str> {
    catalogs().get(code)?.get(key).map(String::as_str)
}

/// Text for `key` in `code`, falling back to English, then to the key itself.
pub fn t_in(code: &str, key: &str) -> String {
    lookup(code, key).or_else(|| lookup(FALLBACK, key)).unwrap_or(key).to_string()
}

pub fn t(key: &str) -> String {
    t_in(current(), key)
}

/// Like [`t`], replacing each `{name}` with its value.
pub fn tf(key: &str, args: &[(&str, &str)]) -> String {
    tf_in(current(), key, args)
}

pub fn tf_in(code: &str, key: &str, args: &[(&str, &str)]) -> String {
    let mut text = t_in(code, key);
    for (name, value) in args {
        text = text.replace(&format!("{{{name}}}"), value);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    fn placeholders(text: &str) -> BTreeSet<String> {
        let mut found = BTreeSet::new();
        let mut rest = text;
        while let Some(start) = rest.find('{') {
            let Some(len) = rest[start..].find('}') else { break };
            found.insert(rest[start + 1..start + len].to_string());
            rest = &rest[start + len + 1..];
        }
        found
    }

    fn parse(code: &str) -> BTreeMap<String, String> {
        let locale = LOCALES.iter().find(|l| l.code == code).unwrap();
        serde_json::from_str(locale.source).unwrap_or_else(|e| panic!("{code}.json: {e}"))
    }

    #[test]
    fn every_locale_has_the_same_keys_and_placeholders_as_english() {
        let en = parse("en");
        assert!(!en.is_empty());
        for locale in LOCALES {
            let other = parse(locale.code);
            let missing: Vec<_> = en.keys().filter(|k| !other.contains_key(*k)).collect();
            let extra: Vec<_> = other.keys().filter(|k| !en.contains_key(*k)).collect();
            assert!(missing.is_empty(), "{} lacks {missing:?}", locale.code);
            assert!(extra.is_empty(), "{} has unknown {extra:?}", locale.code);
            for (key, text) in &en {
                assert_eq!(placeholders(text), placeholders(&other[key]), "{} / {key}", locale.code);
            }
        }
    }

    #[test]
    fn every_key_used_in_the_sources_exists_in_english() {
        let en = parse("en");
        let mut used = BTreeSet::new();
        for entry in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/src")).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|e| e != "rs") || path.ends_with("i18n.rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            for marker in ["t(\"", "tf(\""] {
                let mut rest = text.as_str();
                while let Some(at) = rest.find(marker) {
                    let before = if at == 0 { b' ' } else { rest.as_bytes()[at - 1] };
                    let after = &rest[at + marker.len()..];
                    if !(before.is_ascii_alphanumeric() || before == b'_') {
                        if let Some(end) = after.find('"') {
                            used.insert(after[..end].to_string());
                        }
                    }
                    rest = after;
                }
            }
        }
        assert!(!used.is_empty(), "scan found no keys");
        let unknown: Vec<_> = used.iter().filter(|k| !en.contains_key(*k)).collect();
        assert!(unknown.is_empty(), "keys missing from en.json: {unknown:?}");
    }

    #[test]
    fn missing_keys_fall_back_to_english_then_to_the_key() {
        assert_eq!(t_in("xx", "nope.nothing"), "nope.nothing");
        let en = parse("en");
        let (key, text) = en.iter().next().expect("en.json is not empty");
        assert_eq!(&t_in("xx", key), text);
    }

    #[test]
    fn placeholders_are_filled() {
        assert_eq!(tf_in("en", "nope.{a}-{b}", &[("a", "1")]), "nope.1-{b}");
    }

    #[test]
    fn system_language_maps_to_a_registered_locale() {
        assert_eq!(match_locale("es-MX"), "es");
        assert_eq!(match_locale("en-US"), "en");
        assert_eq!(match_locale("fr-FR"), "en");
        assert_eq!(match_locale("ES"), "es");
        assert_eq!(match_locale(""), "en");
        assert_eq!(resolve(Some("es")), "es");
        assert_eq!(resolve(Some("zz")), "en");
    }

    #[test]
    fn language_override_is_thread_local() {
        with_language("en", || assert_eq!(current(), "en"));
        with_language("es", || assert_eq!(current(), "es"));
    }
}
