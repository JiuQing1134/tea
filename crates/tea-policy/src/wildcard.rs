//! Wildcards in path arguments: `cat .en*` must be judged by the files it opens.

use crate::is_protected_name;
use std::path::{Component, Path, PathBuf};

const MAX_ENTRIES: usize = 20_000;

enum Token {
    /// `*`: any run of characters.
    Run,
    /// `?` or a `[...]` set: one character. A set accepts any character, so the
    /// check may ask once too often, never once too rarely.
    One,
    Literal(char),
}

/// A wildcard pattern for one file or folder name, matched without regard to case.
pub(crate) struct NamePattern {
    tokens: Vec<Token>,
}

impl NamePattern {
    pub(crate) fn new(pattern: &str) -> Self {
        let chars: Vec<char> = pattern.to_lowercase().chars().collect();
        let mut tokens = Vec::with_capacity(chars.len());
        let mut i = 0;
        while i < chars.len() {
            tokens.push(match chars[i] {
                '*' => Token::Run,
                '?' => Token::One,
                // `]` may be the first member of a set; without a closing one, `[` is plain text.
                '[' => match chars[i + 1..].iter().skip(1).position(|c| *c == ']') {
                    Some(end) => {
                        i += end + 2;
                        Token::One
                    }
                    None => Token::Literal('['),
                },
                c => Token::Literal(c),
            });
            i += 1;
        }
        Self { tokens }
    }

    pub(crate) fn matches(&self, name: &str) -> bool {
        let name: Vec<char> = name.to_lowercase().chars().collect();
        let (mut p, mut n) = (0, 0);
        // The last `*` and the first character it does not cover yet.
        let mut retry: Option<(usize, usize)> = None;
        while n < name.len() {
            match self.tokens.get(p) {
                Some(Token::Run) => {
                    p += 1;
                    retry = Some((p, n));
                }
                Some(Token::One) => (p, n) = (p + 1, n + 1),
                Some(Token::Literal(c)) if *c == name[n] => (p, n) = (p + 1, n + 1),
                _ => {
                    let Some((after, start)) = retry else { return false };
                    (p, n) = (after, start + 1);
                    retry = Some((after, start + 1));
                }
            }
        }
        self.tokens[p..].iter().all(|t| matches!(t, Token::Run))
    }
}

/// The names Windows compares a wildcard with: the real one and its 8.3 alias
/// (`.env` is also `ENV~1`), each also with the empty extension that `*.*` and
/// `*.` look for.
fn windows_spellings(name: &str) -> [String; 4] {
    let visible = name.trim_start_matches('.');
    let (base, extension) = visible.rsplit_once('.').unwrap_or((visible, ""));
    let base: String = base.chars().filter(|c| *c != '.' && *c != ' ').take(6).collect();
    let extension: String = extension.chars().take(3).collect();
    let alias = format!("{base}~1.{extension}");
    [name.to_string(), format!("{name}."), alias.trim_end_matches('.').to_string(), alias]
}

/// True when the shell expands `pattern` to the existing file `name`.
fn expands_to(pattern: &str, compiled: &NamePattern, name: &str, windows: bool) -> bool {
    if windows {
        return windows_spellings(name).iter().any(|spelling| compiled.matches(spelling));
    }
    // A POSIX shell leaves dotfiles out unless the pattern starts with a dot.
    (!name.starts_with('.') || pattern.starts_with('.')) && compiled.matches(name)
}

pub(crate) fn has_wildcard(name: &str) -> bool {
    name.contains(['*', '?', '['])
}

/// True when a wildcard in `path` matches an existing protected file or folder
/// (`.env`, `.git`, `id_rsa`, ...). Folders that cannot be listed, and very
/// large ones, count as a match.
pub(crate) fn wildcard_matches_protected(path: &Path) -> bool {
    let mut open: Vec<PathBuf> = vec![PathBuf::new()];
    let mut seen = 0usize;
    for component in path.components() {
        let Component::Normal(part) = component else {
            open.iter_mut().for_each(|dir| dir.push(component));
            continue;
        };
        let text = part.to_string_lossy();
        if !has_wildcard(&text) {
            open.iter_mut().for_each(|dir| dir.push(part));
            continue;
        }
        let compiled = NamePattern::new(&text);
        let mut next = Vec::new();
        for dir in &open {
            let Ok(entries) = std::fs::read_dir(dir) else {
                if dir.exists() {
                    return true;
                }
                continue;
            };
            for entry in entries.flatten() {
                seen += 1;
                let name = entry.file_name().to_string_lossy().into_owned();
                if expands_to(&text, &compiled, &name, cfg!(windows)) {
                    let is_link = entry.file_type().map_or(true, |t| t.is_symlink());
                    if seen > MAX_ENTRIES || is_link || is_protected_name(&name) {
                        return true;
                    }
                    next.push(entry.path());
                }
            }
        }
        open = next;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matches(pattern: &str, name: &str) -> bool {
        NamePattern::new(pattern).matches(name)
    }

    #[test]
    fn patterns_match_like_a_shell() {
        for (pattern, name) in [
            ("*", ""),
            ("*", "notes.md"),
            ("*.md", "notes.md"),
            (".e?v", ".env"),
            (".[e]nv", ".env"),
            (".[]e]nv", ".env"),
            ("[.]env", ".env"),
            ("*e*n*", ".env"),
            ("ID_*", "id_rsa"),
            ("a[b", "a[b"),
        ] {
            assert!(matches(pattern, name), "{pattern} should match {name}");
        }
        for (pattern, name) in [("", "a"), ("*.md", "notes.txt"), ("?", ""), (".e?v", ".ev"), ("a[b", "ab"), ("*a", "ab")] {
            assert!(!matches(pattern, name), "{pattern} should not match {name}");
        }
    }

    /// Backtracking over every `*` would take longer than the age of the universe.
    #[test]
    fn many_stars_stay_fast() {
        let pattern = format!("{}b", "*a".repeat(40));
        assert!(!matches(&pattern, &"a".repeat(200)));
    }

    #[test]
    fn posix_wildcards_skip_dotfiles_and_windows_ones_do_not() {
        let expands = |pattern: &str, name: &str, windows| expands_to(pattern, &NamePattern::new(pattern), name, windows);
        assert!(!expands("*", ".env", false));
        assert!(expands(".*", ".env", false));
        assert!(expands("*", ".env", true));
    }

    #[test]
    fn windows_wildcards_also_match_short_names_and_empty_extensions() {
        let expands = |pattern: &str, name: &str| expands_to(pattern, &NamePattern::new(pattern), name, true);
        for (pattern, name) in [("EN*", ".env"), ("ENV~?.LOC", ".env.local"), ("ID_ED2~?", "id_ed25519"), ("*.*", "id_rsa"), ("*.", "id_rsa")] {
            assert!(expands(pattern, name), "{pattern} should match {name}");
        }
        assert!(!expands("*.md", ".env"));
        assert!(!expands("*.md", "id_rsa"));
    }
}
