//! What a file is called: names Windows cannot store, throw-away files, names
//! that say nothing, copies, and the style of the neighbours.

use crate::check::{FileKind, Found, Target, TEMP_EXTS};
use crate::naming::{normalize_case, split_words, Case};
use crate::project::{extension, language_of, listed};

const DEVICE_NAMES: &[&str] = &["con", "prn", "aux", "nul"];
const DEVICE_PORTS: &[&str] = &["com", "lpt"];
const FORBIDDEN_CHARS: &str = "<>:\"|?*";

const REPORT_STEMS: &str = "output out log logs results result test_output test_results test_result dump debug";
const REPORT_EXTS: &[&str] = &["txt", "log", "json", "csv", "xml", "html"];
const THROWAWAY_WORDS: &[&str] = &["tmp", "scratch", "debug", "try", "playground"];
const THROWAWAY_WORDS_ANYWHERE: &[&str] = &["tmp", "scratch"];
/// `quick_check.py` and `temp_script.py` are throw-away, `quick_sort.py` and `temp_converter.py` are not.
const HASTY_WORDS: &[&str] = &["quick", "temp"];
const HASTY_ERRANDS: &[&str] = &["test", "check", "verify", "script", "fix", "run", "debug", "file", "demo"];
const TEMP_FOLDERS: &[&str] = &["tmp", "temp"];

const EMPTY_NAMES: &str =
    "untitled unnamed asdf qwerty foo baz qux xxx aaa stuff newfile new_file new_folder 新建文本文档 新建文档 新建文件夹 未命名 无标题 临时";
const VAGUE_WORDS: &str = "\
    test tests file util utils helper helpers script main index temp tmp new code module doc document func function program app bar \
    测试 文件 文档 脚本 代码 程序";
/// Fine as a name deep inside a project (`commands/new.rs`), not at its top.
const EMPTY_AT_THE_TOP: &[&str] = &["new", "temp", "tmp"];

const COPY_LAST_WORDS: &str = "\
    new old copy backup bak orig original final fixed fix updated update improved enhanced optimized refactored modified revised latest \
    v1 v2 v3 v4 v5 v6 v7 v8 v9";
const COPY_FIRST_WORDS: &[&[&str]] = &[&["new"], &["old"], &["copy", "of"], &["backup"], &["updated"], &["fixed"], &["improved"]];
const COPY_CHINESE: &[&str] = &["副本", "备份", "最终版", "终稿", "新版", "旧版", "修改版", "修复版", "优化版"];
const COPY_BRACKETS: &[char] = &[' ', '-', '_', '(', ')', '[', ']', '（', '）', '【', '】', '—'];
const TWIN_NAMES: &[[&str; 2]] = &[["util", "utils"], ["helper", "helpers"]];

const FREE_FOLDERS: &str = "\
    fixtures fixture testdata test_data test-data snapshots __snapshots__ __fixtures__ golden goldens corpus examples example samples \
    demos data dataset datasets migrations versions";

const WEB_EXTS: &[&str] = &["js", "ts", "jsx", "tsx", "mjs", "cjs", "mts", "cts", "vue", "svelte", "astro", "css", "html", "mdx"];
const ROUTE_CHARS: &str = "[]()@+$~=,";
const PROGRAM_FOLDERS: &[&str] = &["bin", "examples", "benches", "scripts", "tools", "tests"];
const TEST_WORDS: &[&str] = &["test", "tests"];

/// The part of a name before its first dot.
pub(crate) fn base(name: &str) -> &str {
    name.split('.').next().unwrap_or(name)
}

/// True inside folders whose files are data, whatever they are called.
pub(crate) fn has_free_names(target: &Target<'_>) -> bool {
    let fixtures = format!("{}/", target.project.rules.dirs.fixtures);
    target.rel.starts_with(&fixtures) || target.folders.iter().any(|f| listed(FREE_FOLDERS, &f.to_ascii_lowercase()))
}

fn is_device_name(name: &str) -> bool {
    let stem = base(name).trim_end().to_ascii_lowercase();
    let port = |p: &&str| stem.strip_prefix(*p).is_some_and(|n| n.len() == 1 && ('1'..='9').any(|d| n.starts_with(d)));
    DEVICE_NAMES.contains(&stem.as_str()) || DEVICE_PORTS.iter().any(port)
}

fn is_unstorable_char(c: char) -> bool {
    c.is_control() || FORBIDDEN_CHARS.contains(c) || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}' | '\u{feff}')
}

pub(crate) fn unstorable(target: &Target<'_>) -> Option<Found> {
    let parts: Vec<&str> = target.folders.iter().copied().chain([target.name]).collect();
    let bad = |i: usize| {
        let part = parts[i];
        (i >= target.new_from || i + 1 == parts.len()) && (is_device_name(part) || part.ends_with(['.', ' ']) || part.contains(is_unstorable_char))
    };
    let index = (0..parts.len()).find(|&i| bad(i))?;
    let fixed: Vec<String> = parts.iter().map(|p| p.replace(is_unstorable_char, "_").trim_end_matches(['.', ' ']).to_string()).collect();
    let helps = fixed.iter().all(|p| !p.is_empty() && !is_device_name(p));
    let message = format!("Windows cannot store the name `{}`; choose another one.", parts[index].escape_debug());
    Some(Found::new("naming", message).suggest(helps.then(|| fixed.join("/"))))
}

/// A script that someone writes to try something and then forgets.
fn is_trial(target: &Target<'_>) -> bool {
    let always = if target.package.is_project { THROWAWAY_WORDS } else { THROWAWAY_WORDS_ANYWHERE };
    let words = split_words(target.stem);
    let has = |index: usize, list: &[&str]| words.get(index).is_some_and(|w| list.contains(&w.as_str()));
    (target.is_code() || target.kind == FileKind::Script) && (has(0, always) || has(0, HASTY_WORDS) && has(1, HASTY_ERRANDS))
}

pub(crate) fn throwaway(target: &Target<'_>) -> Option<Found> {
    let (scratch, name) = (&target.project.rules.scratch_dir, target.name);
    let found = |what: &str| Found::new("scratch", format!("`{what}` is temporary; such files go in `{scratch}/`.")).suggest(format!("{scratch}/{name}"));
    let (ext, is_project, depth) = (target.ext.as_str(), target.package.is_project, target.package.depth());
    let temp_ext = TEMP_EXTS.contains(&ext) && !target.neighbours().iter().any(|n| extension(n) == ext);
    let report = || is_project && listed(REPORT_STEMS, &base(name).to_ascii_lowercase()) && REPORT_EXTS.contains(&ext);
    if temp_ext || target.at_top() && (report() || is_trial(target)) {
        return Some(found(name));
    }
    let folder = target.folders.get(depth).filter(|f| is_project && target.new_from <= depth && TEMP_FOLDERS.contains(f))?;
    Some(found(&format!("{folder}/")).on_folder(target.parent(depth + 1)))
}

#[derive(PartialEq)]
enum Empty {
    Word,
    Letter,
    Digits,
    Numbered,
}

/// Why a name says nothing about what it holds.
fn emptiness(name: &str, near_top: bool) -> Option<Empty> {
    // `1.0` and `0.21-migration.md` are version numbers.
    let mut dotted = name.split('.');
    let digit = |part: Option<&str>| part.is_some_and(|p| p.starts_with(|c: char| c.is_ascii_digit()));
    if digit(dotted.next()) && digit(dotted.next()) {
        return None;
    }
    let stem = base(name).to_lowercase();
    let word = stem.trim_end_matches(|c: char| c.is_ascii_digit() || "()（）_- ".contains(c));
    let number = &stem[word.len()..];
    let has_number = number.contains(|c: char| c.is_ascii_digit());
    if listed(EMPTY_NAMES, &stem) || near_top && EMPTY_AT_THE_TOP.contains(&stem.as_str()) {
        Some(Empty::Word)
    } else if stem.len() == 1 && stem.bytes().all(|c| c.is_ascii_alphabetic()) {
        // These two are languages.
        (stem != "c" && stem != "r").then_some(Empty::Letter)
    } else if word.is_empty() {
        // Longer ones are years and dates.
        (has_number && number.len() <= 3).then_some(Empty::Digits)
    } else {
        (has_number && (listed(VAGUE_WORDS, word) || listed(EMPTY_NAMES, word))).then_some(Empty::Numbered)
    }
}

/// An empty name, unless two neighbours are named the same way.
fn is_junk<'a>(name: &str, near_top: bool, neighbours: impl Iterator<Item = &'a String>) -> bool {
    emptiness(name, near_top).is_some_and(|kind| neighbours.filter(|n| emptiness(n, near_top).as_ref() == Some(&kind)).count() < 2)
}

pub(crate) fn junk(target: &Target<'_>) -> Option<Found> {
    let source = target.package.source(language_of(&target.ext).map_or("", |l| l.name));
    let near_top = |parent: &str| parent == target.package.dir || source.as_deref() == Some(parent);
    for (i, folder) in target.folders.iter().enumerate().skip(target.new_from) {
        let parent = target.parent(i);
        let siblings = target.project.listing(&parent);
        // Folders with a number are years, chapters or levels.
        let numbered = folder.bytes().all(|c| c.is_ascii_digit());
        if !numbered && is_junk(folder, near_top(&parent), siblings.folders.iter().filter(|f| f != folder)) {
            let message = format!("The folder name `{folder}/` says nothing; name it after what it holds.");
            return Some(Found::new("junk", message).on_folder(target.parent(i + 1)));
        }
    }
    if !(target.is_code() || matches!(target.kind, FileKind::Script | FileKind::Doc)) {
        return None;
    }
    let neighbours = target.own_neighbours();
    let alike = neighbours.iter().filter(|n| extension(n) == target.ext);
    is_junk(target.name, near_top(&target.dir()), alike)
        .then(|| Found::new("junk", format!("The name `{}` says nothing; name the file after what it holds.", target.name)))
}

/// What two stems share when they name the same thing.
fn stem_key(stem: &str) -> String {
    if stem.is_ascii() {
        split_words(stem).join(" ")
    } else {
        stem.to_lowercase()
    }
}

/// The stems that `stem` may be a copy of.
fn originals(stem: &str) -> Vec<String> {
    let mut out = Vec::new();
    for marker in COPY_CHINESE.iter().chain(&[" (1)"]) {
        if let Some((before, after)) = stem.split_once(marker) {
            let joined = format!("{}{}", before.trim_end_matches(COPY_BRACKETS), after.trim_start_matches(COPY_BRACKETS));
            out.push(stem_key(&joined));
        }
    }
    if let Some(rest) = stem.strip_suffix(|c| ('2'..='9').contains(&c)) {
        let words = split_words(rest);
        let long = words.last().is_some_and(|w| w.len() >= 5 && w.chars().all(|c| c.is_ascii_alphabetic()));
        if long && !rest.ends_with(|c: char| c.is_ascii_digit()) {
            out.push(stem_key(rest.trim_end_matches([' ', '-', '_'])));
        }
    }
    if stem.is_ascii() {
        let words = split_words(stem);
        if let Some((_, rest)) = words.split_last().filter(|(last, _)| listed(COPY_LAST_WORDS, last.as_str())) {
            out.push(rest.join(" "));
        }
        for marker in COPY_FIRST_WORDS {
            if words.len() > marker.len() && words.iter().zip(*marker).all(|(w, m)| w == m) {
                out.push(words[marker.len()..].join(" "));
            }
        }
    }
    out.retain(|key| !key.is_empty());
    out
}

pub(crate) fn copy(target: &Target<'_>) -> Option<Found> {
    let mut originals = originals(target.stem);
    originals.extend(TWIN_NAMES.iter().filter(|[_, many]| target.stem.eq_ignore_ascii_case(many)).map(|[one, _]| one.to_string()));
    if originals.is_empty() {
        return None;
    }
    let is_original = |other: &str| originals.contains(&stem_key(other.rsplit_once('.').map_or(other, |(stem, _)| stem)));
    let neighbour = target.neighbours().into_iter().find(|n| extension(n) == target.ext && is_original(n))?;
    let original = target.renamed(&neighbour);
    let message =
        format!("`{}` looks like a copy of `{original}`. Change `{original}` instead; if the new file holds something else, name it after that.", target.rel);
    Some(Found::new("copy", message))
}

/// Replace each run of characters that `bad` rejects by one `_`.
fn clean(name: &str, bad: impl Fn(char) -> bool) -> String {
    let ext_at = name.rfind('.').filter(|&i| i > 0).unwrap_or(name.len());
    let (stem, ext) = name.split_at(ext_at);
    let replace = |text: &str| {
        let mut out = String::new();
        for c in text.chars() {
            if !bad(c) {
                out.push(c);
            } else if !out.ends_with('_') {
                out.push('_');
            }
        }
        out
    };
    let mut fixed = replace(stem);
    if !stem.ends_with('_') {
        fixed.truncate(fixed.trim_end_matches('_').len());
    }
    fixed + &replace(ext)
}

/// Characters that do not fit the kind of file, in new folders or the name.
fn characters(target: &Target<'_>) -> Option<Found> {
    let strict = target.is_code() || target.kind == FileKind::Script;
    let web = WEB_EXTS.contains(&target.ext.as_str());
    let spaced = |names: &[String]| names.iter().filter(|n| n.contains(' ')).count() >= 2;
    let bad = |c: char, spaces_ok: bool| {
        if strict {
            let plain = !c.is_ascii() && !c.is_whitespace() || c.is_ascii_alphanumeric() || "._-".contains(c);
            !(plain || web && ROUTE_CHARS.contains(c))
        } else {
            c.is_whitespace() && !spaces_ok
        }
    };
    let count = target.folders.len();
    for i in target.new_from..=count {
        let part = target.folders.get(i).copied().unwrap_or(target.name);
        let listing = target.project.listing(&target.parent(i));
        let spaces_ok = !target.package.is_project || spaced(if i < count { &listing.folders } else { &listing.files });
        if part.contains(|c| bad(c, spaces_ok)) {
            let mut parts: Vec<String> = target.folders.iter().map(|f| f.to_string()).chain([target.name.to_string()]).collect();
            parts[i] = clean(part, |c| bad(c, spaces_ok));
            let message = format!("`{part}` has characters that do not belong in this kind of name.");
            let found = Found::new("naming", message).suggest(parts.join("/"));
            return Some(if i < count { found.on_folder(target.parent(i + 1)) } else { found });
        }
    }
    None
}

/// New folders below the source folder are module names in Rust and Python.
fn module_folders(target: &Target<'_>) -> Option<Found> {
    let language = match target.ext.as_str() {
        "rs" => "rust",
        "py" => "python",
        _ => return None,
    };
    let source = target.package.source(language)?;
    let depth = source.split('/').count();
    if !target.dir().starts_with(&format!("{source}/")) {
        return None;
    }
    let index = (target.new_from.max(depth)..target.folders.len()).find(|&i| {
        let folder = target.folders[i];
        // `src/bin/my-tool/` is a program.
        folder.is_ascii() && folder.contains(|c: char| c.is_ascii_uppercase() || c == '-' || c == ' ') && target.folders[i - 1] != "bin"
    })?;
    let folder = target.folders[index];
    let mut parts = target.folders.clone();
    let fixed = normalize_case(folder, Case::Snake);
    parts[index] = &fixed;
    parts.push(target.name);
    let message = format!("The folder `{folder}/` is a module and should be snake_case.");
    Some(Found::new("naming", message).suggest(parts.join("/")).on_folder(target.parent(index + 1)))
}

/// A test that its runner would not pick up.
fn hidden_test(target: &Target<'_>) -> Option<Found> {
    let stem = target.stem;
    let fixed = match target.ext.as_str() {
        "go" => format!("{}_test.go", stem.strip_prefix("test_")?),
        "py" => {
            let words = split_words(stem);
            let is_mark = |w: &String| TEST_WORDS.contains(&w.as_str());
            let marked = words.first().is_some_and(is_mark) || words.last().is_some_and(is_mark);
            let rest: Vec<String> = words.into_iter().filter(|w| !is_mark(w)).collect();
            let found = stem.starts_with("test_") || stem.ends_with("_test") || stem == "tests";
            if found || !marked || rest.is_empty() {
                return None;
            }
            format!("test_{}.py", rest.join("_"))
        }
        _ => return None,
    };
    let message = format!("The test runner would not find `{}`; name it `{fixed}`.", target.name);
    Some(Found::new("naming", message).suggest(target.renamed(&fixed)))
}

/// How a name is written.
#[derive(Clone, Copy, PartialEq)]
enum Style {
    Case(Case),
    /// Words and capitals mixed in a way of the project's own, like `gen_AudioData`.
    Own,
}

/// The style of a name, if it shows one.
fn style_of(word: &str) -> Option<Style> {
    let word = word.replace("x86_64", "x64");
    let upper = word.contains(|c: char| c.is_ascii_uppercase());
    let lower = word.contains(|c: char| c.is_ascii_lowercase());
    let first_upper = word.starts_with(|c: char| c.is_ascii_uppercase());
    match (word.contains('_'), word.contains('-')) {
        (true, false) if !upper => Some(Style::Case(Case::Snake)),
        (false, true) if !upper => Some(Style::Case(Case::Kebab)),
        (false, false) if upper && lower && first_upper => Some(Style::Case(Case::Pascal)),
        (false, false) if upper && !first_upper => Some(Style::Case(Case::Camel)),
        (false, false) => None,
        _ => Some(Style::Own),
    }
}

/// The style that at least three quarters of the styled neighbours share.
fn habit(target: &Target<'_>) -> Option<Style> {
    let styles: Vec<Style> =
        target.own_neighbours().iter().filter(|n| extension(n) == target.ext).filter_map(|n| style_of(base(n).trim_matches('_'))).collect();
    let share = |style: &Style| styles.iter().filter(|s| *s == style).count() * 4 >= styles.len() * 3;
    styles.iter().copied().find(share).filter(|_| styles.len() >= 3)
}

/// `zh-CN`, `pt_BR` and the like.
fn is_locale(word: &str) -> bool {
    let Some((lang, region)) = word.split_once(['-', '_']) else { return false };
    (2..=3).contains(&lang.len())
        && lang.bytes().all(|c| c.is_ascii_lowercase())
        && (2..=4).contains(&region.len())
        && region.starts_with(|c: char| c.is_ascii_uppercase())
}

fn is_hook(word: &str) -> bool {
    word.strip_prefix("use").is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_uppercase()))
}

/// The case the name should have, if it has another one.
fn wanted_case(target: &Target<'_>, word: &str) -> Option<Case> {
    if let Some(habit) = habit(target) {
        let Style::Case(case) = habit else { return None };
        // An acronym such as `UUID` is how Pascal case writes it.
        let acronym = case == Case::Pascal && !word.contains(|c: char| c.is_ascii_lowercase() || c == '_' || c == '-');
        return (style_of(word) != Some(habit) && !acronym && !is_hook(word)).then_some(case);
    }
    match target.ext.as_str() {
        "rs" | "py" | "go" => {
            let program = target.folders.iter().any(|f| PROGRAM_FOLDERS.contains(f));
            let wrong = word.contains(|c: char| c.is_ascii_uppercase()) || word.contains('-') && !program;
            wrong.then_some(Case::Snake)
        }
        "java" | "cs" => {
            let pascal = word.starts_with(|c: char| c.is_ascii_uppercase()) && !word.contains(['_', '-']);
            (!pascal && !matches!(word, "package-info" | "module-info")).then_some(Case::Pascal)
        }
        _ => None,
    }
}

fn letter_case(target: &Target<'_>) -> Option<Found> {
    if !target.is_code() {
        return None;
    }
    let stem = base(target.name);
    let word = stem.trim_matches('_');
    let plain = word.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    // Route names are given by the framework.
    let route = stem.starts_with(['[', '(', '+', '$', '@', '-']) || stem == "_app";
    if word.is_empty() || !word.is_ascii() || plain || route || is_locale(word) {
        return None;
    }
    let case = wanted_case(target, word)?;
    let fixed = normalize_case(word, case);
    if fixed.is_empty() || fixed == word {
        return None;
    }
    let name = target.name.replacen(word, &fixed, 1);
    let style = match case {
        Case::Snake => "snake_case",
        Case::Kebab => "kebab-case",
        Case::Camel => "camelCase",
        Case::Pascal => "PascalCase",
    };
    let message = format!("`{}` should be {style} like the code around it: `{name}`.", target.name);
    Some(Found::new("naming", message).suggest(target.renamed(&name)))
}

pub(crate) fn style(target: &Target<'_>) -> Option<Found> {
    module_folders(target).or_else(|| characters(target)).or_else(|| hidden_test(target)).or_else(|| letter_case(target))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_markers_lead_back_to_the_original() {
        for stem in ["parser_new", "ParserOld", "new_parser", "copy of parser", "parser (1)", "parser2", "parser-2", "parser v2", "parser - 副本"] {
            assert!(originals(stem).contains(&"parser".to_string()), "{stem}: {:?}", originals(stem));
        }
        assert!(originals("报告（最终版）").contains(&"报告".to_string()));
        for stem in ["sha2", "parser22", "renew", "newton"] {
            assert!(originals(stem).is_empty(), "{stem}: {:?}", originals(stem));
        }
    }
}
