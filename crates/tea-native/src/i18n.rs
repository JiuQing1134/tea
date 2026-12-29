//! UI translation table for the native desktop app.
//!
//! The dictionaries live in `crates/tea-native/i18n/*.json` (carried over from the
//! earlier web UI dictionaries, plus native-only strings in zh.json) and are embedded at
//! compile time. English source strings are the keys; unknown keys
//! fall back to the key itself.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    Zh,
    En,
    Ja,
    Ko,
    Ru,
    Fr,
    De,
}

impl Lang {
    pub const ALL: [Lang; 7] = [Lang::Zh, Lang::En, Lang::Ja, Lang::Ko, Lang::Ru, Lang::Fr, Lang::De];

    pub fn code(self) -> &'static str {
        match self {
            Lang::Zh => "zh",
            Lang::En => "en",
            Lang::Ja => "ja",
            Lang::Ko => "ko",
            Lang::Ru => "ru",
            Lang::Fr => "fr",
            Lang::De => "de",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Lang::Zh => "简体中文",
            Lang::En => "English",
            Lang::Ja => "日本語",
            Lang::Ko => "한국어",
            Lang::Ru => "Русский",
            Lang::Fr => "Français",
            Lang::De => "Deutsch",
        }
    }

    pub fn from_code(s: &str) -> Option<Lang> {
        match s.trim().to_ascii_lowercase().split(['-', '_']).next().unwrap_or("") {
            "zh" => Some(Lang::Zh),
            "en" => Some(Lang::En),
            "ja" => Some(Lang::Ja),
            "ko" => Some(Lang::Ko),
            "ru" => Some(Lang::Ru),
            "fr" => Some(Lang::Fr),
            "de" => Some(Lang::De),
            _ => None,
        }
    }

    fn index(self) -> u8 {
        match self {
            Lang::Zh => 0,
            Lang::En => 1,
            Lang::Ja => 2,
            Lang::Ko => 3,
            Lang::Ru => 4,
            Lang::Fr => 5,
            Lang::De => 6,
        }
    }

    fn dict(self) -> Option<&'static HashMap<String, String>> {
        static ZH: OnceLock<HashMap<String, String>> = OnceLock::new();
        static JA: OnceLock<HashMap<String, String>> = OnceLock::new();
        static KO: OnceLock<HashMap<String, String>> = OnceLock::new();
        static RU: OnceLock<HashMap<String, String>> = OnceLock::new();
        static FR: OnceLock<HashMap<String, String>> = OnceLock::new();
        static DE: OnceLock<HashMap<String, String>> = OnceLock::new();
        match self {
            Lang::En => None,
            Lang::Zh => Some(load_dict(&ZH, include_str!("../i18n/zh.json"), "zh")),
            Lang::Ja => Some(load_dict(&JA, include_str!("../i18n/ja.json"), "ja")),
            Lang::Ko => Some(load_dict(&KO, include_str!("../i18n/ko.json"), "ko")),
            Lang::Ru => Some(load_dict(&RU, include_str!("../i18n/ru.json"), "ru")),
            Lang::Fr => Some(load_dict(&FR, include_str!("../i18n/fr.json"), "fr")),
            Lang::De => Some(load_dict(&DE, include_str!("../i18n/de.json"), "de")),
        }
    }
}

/// New remediation strings live in one reviewed overlay so adding a focused
/// feature does not rewrite six large, single-line legacy dictionaries.
fn remediation(code: &str) -> Option<&'static HashMap<String, String>> {
    static OVERLAYS: OnceLock<HashMap<String, HashMap<String, String>>> = OnceLock::new();
    OVERLAYS.get_or_init(|| serde_json::from_str(include_str!("../i18n/remediation.json")).unwrap_or_default()).get(code)
}

fn load_dict(cell: &'static OnceLock<HashMap<String, String>>, raw: &'static str, code: &str) -> &'static HashMap<String, String> {
    cell.get_or_init(|| {
        let mut m: HashMap<String, String> = serde_json::from_str(raw).unwrap_or_default();
        if let Some(extra) = remediation(code) {
            m.extend(extra.iter().map(|(key, value)| (key.clone(), value.clone())));
        }
        m.shrink_to_fit();
        m
    })
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

pub fn set_lang(l: Lang) {
    CURRENT.store(l.index(), Ordering::Relaxed);
}

pub fn lang() -> Lang {
    match CURRENT.load(Ordering::Relaxed) {
        0 => Lang::Zh,
        2 => Lang::Ja,
        3 => Lang::Ko,
        4 => Lang::Ru,
        5 => Lang::Fr,
        6 => Lang::De,
        _ => Lang::En,
    }
}

/// Detect the initial language: explicit setting > TEA_LANG > LANG/LC_ALL
/// > the OS UI language (Windows `GetUserDefaultUILanguage`) > zh.
pub fn detect_lang(setting: &str) -> Lang {
    if let Some(l) = Lang::from_code(setting) {
        return l;
    }
    for var in ["TEA_LANG", "LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(v) = std::env::var(var) {
            if let Some(l) = Lang::from_code(&v) {
                return l;
            }
        }
    }
    if let Some(code) = crate::platform::system_ui_lang() {
        if let Some(l) = Lang::from_code(code) {
            return l;
        }
    }
    Lang::Zh
}

/// Translate `key` (English source string) into the current UI language.
pub fn t(key: impl AsRef<str>) -> String {
    let key = key.as_ref();
    let l = lang();
    if let Some(d) = l.dict() {
        if let Some(v) = d.get(key) {
            if !v.is_empty() {
                return v.clone();
            }
        }
    }
    key.to_string()
}

/// Translate with `{name}` placeholder substitution.
pub fn tv(key: &str, vars: &[(&str, &str)]) -> String {
    let mut s = t(key);
    for (k, v) in vars {
        if s.contains('{') {
            s = s.replace(&format!("{{{k}}}"), v);
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_language_has_the_same_keys_and_zh_translates() {
        let zh = Lang::Zh.dict().unwrap();
        assert!(zh.len() > 900, "zh dictionary size {}", zh.len());
        let zh_keys: std::collections::BTreeSet<&String> = zh.keys().collect();
        for l in Lang::ALL {
            if let Some(d) = l.dict() {
                assert!(d.len() >= 900, "{:?} dictionary size {}", l, d.len());
                // Every dictionary must carry exactly the same key set as zh (no
                // silent English fallbacks for a language that missed a new string).
                let keys: std::collections::BTreeSet<&String> = d.keys().collect();
                let missing: Vec<&&String> = zh_keys.difference(&keys).take(5).collect();
                let extra: Vec<&&String> = keys.difference(&zh_keys).take(5).collect();
                assert!(missing.is_empty() && extra.is_empty(), "{:?} dictionary key set differs from zh: missing={:?} extra={:?}", l, missing, extra);
                assert!(d.values().all(|v| !v.is_empty()), "{:?} has an empty translation", l);
            }
        }
        set_lang(Lang::Zh);
        assert_eq!(t("Settings"), zh.get("Settings").unwrap().as_str());
        set_lang(Lang::En);
        assert_eq!(t("Settings"), "Settings");
        assert_eq!(tv("Saved {path}", &[("path", "a.rs")]), "Saved a.rs");
        set_lang(Lang::Zh);
        assert!(t("Saved {path}").contains("{path}"));
    }

    /// The playful "working" phrases are hard-coded English keys in `ui::working`; every
    /// non-English dictionary must carry a real translation for each (English falls back to
    /// the key itself).
    #[test]
    fn every_working_phrase_is_translated() {
        for l in Lang::ALL {
            let Some(d) = l.dict() else { continue };
            for key in crate::ui::working::PHRASES {
                let value = d.get(key).unwrap_or_else(|| panic!("{l:?} is missing the working phrase {key:?}"));
                assert!(!value.trim().is_empty(), "{l:?} has an empty translation for {key:?}");
                assert_ne!(value.trim(), key, "{l:?} left the working phrase {key:?} untranslated");
            }
        }
    }

    #[test]
    fn detects_language_codes() {
        assert_eq!(Lang::from_code("zh-CN"), Some(Lang::Zh));
        assert_eq!(Lang::from_code("ja_JP.UTF-8"), Some(Lang::Ja));
        assert_eq!(Lang::from_code("de"), Some(Lang::De));
        assert_eq!(Lang::from_code("xx"), None);
        assert_eq!(detect_lang("ja"), Lang::Ja);
    }
}
