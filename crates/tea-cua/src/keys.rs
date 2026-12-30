//! Key-name tables and canonicalisation for [`KeyPress`](crate::KeyPress).
//!
//! Platform-independent so that [`FakeBackend`](crate::FakeBackend) and the Windows backend
//! validate key names identically.

use crate::{CuaError, KeyModifier};

/// Named keys accepted in [`KeyPress::key`](crate::KeyPress::key), all lowercase.
///
/// Single ASCII letters (`"a"`–`"z"`) and digits (`"0"`–`"9"`) are accepted in addition to this
/// list.
pub const NAMED_KEYS: &[&str] = &[
    "enter",
    "tab",
    "esc",
    "backspace",
    "delete",
    "space",
    "up",
    "down",
    "left",
    "right",
    "home",
    "end",
    "pageup",
    "pagedown",
    "f1",
    "f2",
    "f3",
    "f4",
    "f5",
    "f6",
    "f7",
    "f8",
    "f9",
    "f10",
    "f11",
    "f12",
    "comma",
    "period",
    "minus",
    "equal",
    "slash",
    "backslash",
    "semicolon",
    "quote",
    "backtick",
    "bracketleft",
    "bracketright",
];

/// Canonicalise and validate a key name: trims whitespace and lowercases ASCII.
///
/// Accepted values are the entries of [`NAMED_KEYS`] (`"enter"`, `"esc"`, `"pageup"`, `"f1"`…
/// `"f12"`, …) and single ASCII letters or digits (`"a"`–`"z"`, `"0"`–`"9"`). Anything else is
/// rejected with [`CuaError::InvalidArgs`].
pub fn canonical_key(key: &str) -> Result<String, CuaError> {
    let normalized = key.trim().to_ascii_lowercase();
    let is_single_alnum = normalized.len() == 1 && normalized.as_bytes()[0].is_ascii_alphanumeric();
    if is_single_alnum || NAMED_KEYS.contains(&normalized.as_str()) {
        Ok(normalized)
    } else {
        Err(CuaError::InvalidArgs(format!("unknown key name `{key}` (supported: single characters a-z, 0-9, or {})", NAMED_KEYS.join("|"))))
    }
}

/// Drop duplicate modifiers while preserving first-occurrence order.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn normalize_modifiers(modifiers: &[KeyModifier]) -> Vec<KeyModifier> {
    let mut out = Vec::with_capacity(modifiers.len());
    for &modifier in modifiers {
        if !out.contains(&modifier) {
            out.push(modifier);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::KeyPress;

    #[test]
    fn every_named_key_is_accepted() {
        assert_eq!(NAMED_KEYS.len(), 37);
        for key in NAMED_KEYS {
            assert_eq!(canonical_key(key).as_deref(), Ok(*key), "named key {key}");
            // Case and surrounding whitespace are ignored.
            assert_eq!(canonical_key(&format!("  {}  ", key.to_ascii_uppercase())).as_deref(), Ok(*key));
        }
    }

    #[test]
    fn single_letters_and_digits_are_accepted() {
        for ch in ('a'..='z').chain('0'..='9') {
            let s = ch.to_string();
            assert_eq!(canonical_key(&s).as_deref(), Ok(s.as_str()));
        }
        assert_eq!(canonical_key("A").as_deref(), Ok("a"));
        assert_eq!(canonical_key(" Z ").as_deref(), Ok("z"));
        assert_eq!(canonical_key("7").as_deref(), Ok("7"));
    }

    #[test]
    fn invalid_key_names_are_rejected() {
        for bad in ["", "  ", "aa", "a1", "f13", "f0", "escape", "ctrl", "a+b", "+", "é", "return", "pgup", "nul"] {
            let err = canonical_key(bad).expect_err(bad);
            assert_eq!(err.code(), "INVALID_ARGS", "key {bad:?}");
            assert!(err.to_string().contains("unknown key name"), "{err}");
        }
    }

    #[test]
    fn parse_combinations() {
        let k = KeyPress::parse("ctrl+shift+t").unwrap();
        assert_eq!(k.key, "t");
        assert_eq!(k.modifiers, vec![KeyModifier::Ctrl, KeyModifier::Shift]);

        let k = KeyPress::parse("Ctrl+Alt+Delete").unwrap();
        assert_eq!(k.key, "delete");
        assert_eq!(k.modifiers, vec![KeyModifier::Ctrl, KeyModifier::Alt]);

        let k = KeyPress::parse("win+super+meta+shift+F5").unwrap();
        assert_eq!(k.key, "f5");
        assert_eq!(k.modifiers, vec![KeyModifier::Win, KeyModifier::Shift]);

        let k = KeyPress::parse("enter").unwrap();
        assert_eq!(k.key, "enter");
        assert!(k.modifiers.is_empty());

        let k = KeyPress::parse("  control + A ").unwrap();
        assert_eq!(k.key, "a");
        assert_eq!(k.modifiers, vec![KeyModifier::Ctrl]);

        let k = KeyPress::parse("meta+0").unwrap();
        assert_eq!(k.key, "0");
        assert_eq!(k.modifiers, vec![KeyModifier::Win]);
    }

    #[test]
    fn parse_rejects_bad_combinations() {
        assert_eq!(KeyPress::parse("").unwrap_err().code(), "INVALID_ARGS");
        assert_eq!(KeyPress::parse("hyper+a").unwrap_err().code(), "INVALID_ARGS");
        assert_eq!(KeyPress::parse("ctrl+").unwrap_err().code(), "INVALID_ARGS");
        assert_eq!(KeyPress::parse("ctrl+shift").unwrap_err().code(), "INVALID_ARGS");
        assert_eq!(KeyPress::parse("ctrl+a+b").unwrap_err().code(), "INVALID_ARGS");
    }

    #[test]
    fn modifiers_are_deduplicated_preserving_order() {
        let mods = [KeyModifier::Shift, KeyModifier::Ctrl, KeyModifier::Shift, KeyModifier::Win, KeyModifier::Ctrl];
        assert_eq!(normalize_modifiers(&mods), vec![KeyModifier::Shift, KeyModifier::Ctrl, KeyModifier::Win]);
        assert!(normalize_modifiers(&[]).is_empty());
    }
}
