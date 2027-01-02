//! Where a new file belongs: no second folder for one purpose, no litter at the
//! top level of a package, tests with the tests.

use crate::check::{classify, FileKind, Found, Target, DOC_EXTS};
use crate::name::base;
use crate::naming::split_words;
use crate::project::{extension, join, language_of, listed, Language};

/// Folder names that mean the same; the first of each group stands for it.
const SYNONYMS: &[&[&str]] = &[
    &["doc", "documentation", "document"],
    &["src", "source"],
    &["util", "utility", "utilities", "utilitie", "helper"],
    &["config", "conf", "cfg", "configuration", "setting"],
    &["image", "img", "picture"],
];
const NOT_PLURALS: &[&str] = &["news", "https"];

const ENTRY_NAMES: &str = "\
    main index app server client cli setup conftest manage wsgi asgi build noxfile tasks fabfile gulpfile gruntfile middleware \
    instrumentation hubconf run start bot test tests config __init__ __main__ browser node";
const ENTRY_MARKS: &[&str] = &[".config.", ".conf.", ".setup.", ".min.", ".d.ts", ".d.cts", ".d.mts", ".gradle."];
const ENTRY_ENDINGS: &[&str] = &["_app", "-browser", "_browser"];
const SCRIPTING: &[&str] = &["python", "js", "ruby", "perl", "php", "lua", "r"];
const ERRAND_WORDS: &str = "check verify fix migrate seed generate gen convert import export download update deploy release cleanup";
const SHELL_WORDS: &str = "\
    install uninstall build run start stop restart setup bootstrap configure test dev deploy release ci entrypoint docker init clean \
    launch activate gradlew mvnw";
const SHELL_CHINESE: &[&str] = &["启动", "停止", "安装", "运行", "构建"];
const LOOSE_SHELL_SCRIPTS: usize = 2;

const DOC_NAMES: &str = "\
    readme license licence copying changelog changes contributing contributors security architecture roadmap agents claude gemini \
    copilot todo authors maintainers notice support install design faq history news release releases upgrading governance building \
    hacking development testing about features credits citation version privacy notices thirdpartynotices maintenance requirements \
    constraints cmakelists robots humans llms index";
const DOC_PHRASES: &[&str] = &["code_of_conduct", "third-party", "third_party", "pull_request_template", "issue_template"];
const DOC_CHINESE: &[&str] = &["说明", "使用说明", "更新日志", "更新记录", "读我", "许可证", "贡献指南"];
const LOOSE_DOCUMENTS: usize = 3;
const PLACED_DATA: &[&str] = &["csv", "tsv", "jsonl", "ndjson", "parquet"];
const BRAND_ASSETS: &[&str] = &["favicon", "logo", "icon", "banner", "screenshot", "cover"];

/// Folder names that stand for a part of a program, in canonical form.
const PROGRAM_PARTS: &str = "\
    util component hook service model controller store type interface view middleware context provider constant feature layout reducer \
    common shared core module handler manager entity repository schema";
const FOLDER_BOUND: &[&str] = &["python", "js", "c", "php", "ruby"];
const RUST_ROOTS: &[&str] = &["src", "tests", "examples", "benches", "fuzz_targets", "migrations", "bindings"];

/// The form under which two folder names are the same purpose.
pub(crate) fn canonical(folder: &str) -> String {
    let mut name: String = folder.to_lowercase().chars().filter(|c| !matches!(c, '-' | '_' | ' ')).collect();
    let plural = name.len() >= 4 && name.ends_with('s') && !["ss", "us", "is"].iter().any(|s| name.ends_with(s));
    if plural && !NOT_PLURALS.contains(&name.as_str()) {
        name.pop();
    }
    match SYNONYMS.iter().find(|group| group.contains(&name.as_str())) {
        Some(group) => group[0].to_string(),
        None => name,
    }
}

/// How much a folder holds, to tell which of two twins is the extra one.
fn weight(target: &Target<'_>, dir: &str) -> usize {
    let listing = target.project.listing(dir);
    listing.files.len() + listing.folders.len()
}

pub(crate) fn duplicate_folder(target: &Target<'_>) -> Option<Found> {
    // A `specs/` of documents is a specification, one of code holds tests.
    let purpose = |folder: &str| {
        let name = canonical(folder);
        if target.is_code() && name == "spec" {
            "test".to_string()
        } else {
            name
        }
    };
    let mut parent = String::new();
    let mut replaced = Vec::new();
    let mut fault = None;
    for (i, folder) in target.folders.iter().enumerate() {
        let siblings = target.project.listing(&parent);
        let exists = siblings.has_folder(folder);
        let mut name = folder.to_string();
        let exempt = i == 0 && target.project.rules.allows_root_dir(folder);
        // Below a folder that was just replaced, what exists there is meant.
        if (!exists || i >= target.new_from && fault.is_none()) && !exempt {
            let twin = siblings.folders.iter().find(|f| f != folder && purpose(f) == purpose(folder));
            // Of two folders that are both there, the smaller one is the extra one.
            let is_smaller = |twin: &String| (weight(target, &join(&parent, folder)), twin) < (weight(target, &join(&parent, twin)), &name);
            let extra = |twin: &String| !target.may_be_older(i) || is_smaller(twin);
            if let Some(twin) = twin.filter(|t| extra(t)) {
                fault.get_or_insert((target.parent(i + 1), join(&parent, twin)));
                name = twin.clone();
            }
        }
        parent = join(&parent, &name);
        replaced.push(name);
    }
    let (folder, twin) = fault?;
    replaced.push(target.name.to_string());
    let message = format!("`{folder}/` is a second folder for what `{twin}/` already holds; use `{twin}/`.");
    Some(Found::new("duplicate-dir", message).suggest(replaced.join("/")).on_folder(folder))
}

/// The first word of a name, split at `_ - .` and space.
fn first_word(name: &str) -> String {
    name.split(['_', '-', '.', ' ']).find(|w| !w.is_empty()).unwrap_or_default().to_lowercase()
}

fn misplaced(target: &Target<'_>, what: &str, folder: Option<String>) -> Found {
    let package = &target.package;
    let top = if package.is_root() { "the top level".to_string() } else { format!("the top level of `{}/`", package.dir) };
    let place = folder.as_ref().map_or_else(|| "the source folder of the part it belongs to".to_string(), |f| format!("`{f}/`"));
    let message = format!("`{}` does not belong at {top}: {what} goes in {place}.", target.name);
    Found::new("root-file", message).suggest(folder.map(|f| join(&f, target.name)))
}

/// The other files at the top level of the package that pass `wanted`; with
/// `own`, only those of the user.
fn others(target: &Target<'_>, own: bool, wanted: impl Fn(&str) -> bool) -> usize {
    let package = &target.package;
    let files = package.top.files.iter().filter(|f| !(target.at_top() && *f == target.name) && wanted(f));
    files.filter(|f| !own || target.project.is_own(&join(&package.dir, f))).count()
}

fn is_written_in(name: &str, language: &Language) -> bool {
    language_of(&extension(name)).is_some_and(|l| l.name == language.name)
}

/// A file that a tool or a person expects at the top level of a package.
fn is_entry(target: &Target<'_>, language: &Language, name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if language.name == "rust" {
        return lower == "build.rs";
    }
    let stem = base(&lower);
    // A package often names its main file after itself.
    let package = target.project.rules.root.join(&target.package.dir);
    package.file_name().is_some_and(|dir| dir.to_string_lossy().eq_ignore_ascii_case(stem))
        || listed(ENTRY_NAMES, stem)
        || ENTRY_ENDINGS.iter().any(|e| stem.ends_with(e))
        || ENTRY_MARKS.iter().any(|m| lower.contains(m))
}

/// Whether the package keeps its code at the top level. One module of the user
/// shows that; of the agent's own it takes two.
fn is_flat(target: &Target<'_>, language: &Language) -> bool {
    let is_module = |f: &str| is_written_in(f, language) && classify(f) == FileKind::Code && !is_entry(target, language, f);
    target.package.source_with_code(language.name).is_none() && (others(target, true, is_module) > 0 || others(target, false, is_module) > 1)
}

fn source_file(target: &Target<'_>, language: &Language) -> Option<Found> {
    let package = &target.package;
    let free = !package.is_project || matches!(language.name, "go" | "csharp");
    if free || is_entry(target, language, target.name) || is_flat(target, language) {
        return None;
    }
    if target.kind == FileKind::Test {
        let is_test = |f: &str| is_written_in(f, language) && classify(f) == FileKind::Test;
        return (others(target, true, is_test) == 0).then(|| misplaced(target, "a test", Some(package.tests())));
    }
    let foreign = !package.uses(language);
    let is_errand = |f: &str| SCRIPTING.contains(&language.name) && split_words(f).first().is_some_and(|w| listed(ERRAND_WORDS, w.as_str()));
    if foreign || is_errand(target.name) {
        let what = if foreign { "a script in another language than the project's" } else { "a one-off script" };
        let is_alike = |f: &str| is_written_in(f, language) && (foreign || is_errand(f));
        return (others(target, true, is_alike) == 0).then(|| misplaced(target, what, Some(package.scripts())));
    }
    Some(misplaced(target, "source code", package.source(language.name)))
}

fn shell_script(target: &Target<'_>) -> Option<Found> {
    let expected = listed(SHELL_WORDS, &first_word(target.name)) || SHELL_CHINESE.iter().any(|w| target.name.starts_with(w));
    let folder = target.package.scripts();
    let is_shell = |f: &str| classify(f) == FileKind::Script;
    let room = || !target.project.has_folder(&folder) && others(target, false, is_shell) < LOOSE_SHELL_SCRIPTS;
    (target.package.is_project && !expected && !room()).then(|| misplaced(target, "a script", Some(folder.clone())))
}

fn document(target: &Target<'_>) -> Option<Found> {
    let lower = target.name.to_lowercase();
    let known = listed(DOC_NAMES, &first_word(&lower)) || DOC_PHRASES.iter().any(|p| lower.starts_with(p)) || DOC_CHINESE.iter().any(|w| lower.starts_with(w));
    let folder = target.package.docs();
    let wanted = target.package.is_project || target.project.has_folder(&folder);
    let usual = || others(target, true, |f| DOC_EXTS.contains(&extension(f).as_str())) >= LOOSE_DOCUMENTS;
    (wanted && !known && !usual()).then(|| misplaced(target, "a document", Some(folder)))
}

fn material(target: &Target<'_>, what: &str, folder: String) -> Option<Found> {
    let lower = target.name.to_ascii_lowercase();
    let brand = BRAND_ASSETS.contains(&first_word(&lower).as_str()) || lower.starts_with("apple-touch-icon");
    let usual = || others(target, true, |f| extension(f) == target.ext) > 0;
    (target.package.is_project && !brand && !usual()).then(|| misplaced(target, what, Some(folder)))
}

/// A file at the top level that has a folder of its own.
pub(crate) fn top_level_file(target: &Target<'_>) -> Option<Found> {
    if !target.at_top() || target.name.starts_with('.') {
        return None;
    }
    let ext = target.ext.as_str();
    match language_of(ext) {
        Some(language) if ext != "sql" && target.name != "Package.swift" => source_file(target, language),
        Some(_) => None,
        None if target.kind == FileKind::Script => shell_script(target),
        None if DOC_EXTS.contains(&ext) => document(target),
        None if PLACED_DATA.contains(&ext) => material(target, "data", target.package.data()),
        None if target.kind == FileKind::Asset => material(target, "an asset", target.package.assets()),
        None => None,
    }
}

/// A new folder for code next to the source folder.
pub(crate) fn top_level_folder(target: &Target<'_>) -> Option<Found> {
    let package = &target.package;
    let depth = package.depth();
    let top = *target.folders.get(depth)?;
    let folder = target.parent(depth + 1);
    let leads_to = |dir: &str| dir == folder || dir.starts_with(&format!("{folder}/"));
    let allowed = package.is_root() && target.project.rules.allows_root_dir(top);
    // Type declarations describe code; they are not a part of the program.
    let declarations = target.name.ends_with(".d.ts");
    if target.new_from > depth || !target.is_code() || declarations || allowed || leads_to(&package.tests()) || leads_to(&package.scripts()) {
        return None;
    }
    let language = language_of(&target.ext)?;
    let source = if language.name == "rust" {
        let free = target.folders[depth..].iter().any(|f| RUST_ROOTS.contains(f)) || is_flat(target, language);
        package.source("rust").filter(|_| package.is_project && !free)?
    } else {
        let django = language.name == "python" && package.top.has_file("manage.py");
        if !FOLDER_BOUND.contains(&language.name) || django || !listed(PROGRAM_PARTS, &canonical(top)) {
            return None;
        }
        package.source_with_code(language.name)?
    };
    if leads_to(&source) {
        return None;
    }
    let inner = target.rel[package.dir.len()..].trim_start_matches('/');
    let message = format!("Do not start the folder `{folder}/` for code; it goes in `{source}/`.");
    Some(Found::new("root-dir", message).suggest(join(&source, inner)).on_folder(folder))
}

fn is_python_test(name: &str) -> bool {
    name.strip_suffix(".py").is_some_and(|stem| stem.starts_with("test_") || stem.ends_with("_test"))
}

/// A Python test among the source files although the project has a tests folder.
pub(crate) fn stray_test(target: &Target<'_>) -> Option<Found> {
    if !is_python_test(target.name) {
        return None;
    }
    let source = target.package.source("python")?;
    let tests = target.package.tests();
    let in_source = target.dir() == source || target.dir().starts_with(&format!("{source}/"));
    let in_tests = || tests.rsplit('/').next().is_some_and(|name| target.folders.contains(&name));
    let has_tests = || target.project.listing(&tests).files.iter().any(|f| f.ends_with(".py"));
    let usual = || target.own_neighbours().iter().any(|n| is_python_test(n));
    if !in_source || in_tests() || !has_tests() || usual() {
        return None;
    }
    let message = format!("`{}` is a test; tests go in `{tests}/`.", target.name);
    Some(Found::new("location", message).suggest(join(&tests, target.name)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_names_for_one_purpose_are_the_same() {
        for (a, b) in [("docs", "Documentation"), ("utils", "helpers"), ("utilities", "util"), ("my-types", "my_type")] {
            assert_eq!(canonical(a), canonical(b), "{a} {b}");
        }
        for (a, b) in [("news", "new"), ("https", "http"), ("status", "statu"), ("css", "cs")] {
            assert_ne!(canonical(a), canonical(b), "{a} {b}");
        }
    }
}
