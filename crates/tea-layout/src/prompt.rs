//! Deterministic system-prompt section for the layout convention.

use crate::rules::{profile_info, LayoutMode, LayoutRules, ProfileKind, TestStyle};

fn test_rule_line(p: ProfileKind) -> String {
    match p {
        ProfileKind::Rust => "Rust tests: `tests/<name>_test.rs` (any snake_case `.rs` inside `tests/` is accepted); fixtures under `tests/fixtures/`.".into(),
        ProfileKind::Python => "Python tests: `tests/test_<module>.py` (pytest style); `tests/conftest.py` allowed; fixtures under `tests/fixtures/`.".into(),
        ProfileKind::Js => "JS/TS tests: `tests/<module>.test.ts` or `tests/<module>.spec.ts` (also allowed next to the module under `src/`).".into(),
        ProfileKind::Go => "Go tests: `<name>_test.go` next to the package (colocated).".into(),
        ProfileKind::C | ProfileKind::Cpp => "C/C++ tests: `tests/<name>_test.cpp` (or `.c`).".into(),
    }
}

fn code_rule_line(p: ProfileKind, rules: &LayoutRules) -> String {
    match p {
        ProfileKind::Rust => "Rust source: `<src>/<module>.rs` or `<src>/<module>/mod.rs` + `<src>/<module>/<sub>.rs` (snake_case; module name = file name); entries `<src>/main.rs`, `<src>/lib.rs`; extras: `examples/`, `benches/`, `crates/`.".to_string(),
        ProfileKind::Python => format!(
            "Python source: `{}`/<package>/`<module>.py` (snake_case; package dirs hold `__init__.py`); entry `<src>/main.py` or `<package>/__main__.py`.",
            rules.dirs.src
        ),
        ProfileKind::Js => "JS/TS source: `<src>/<module>.ts`/`.js` (kebab-case or camelCase; `.tsx`/`.jsx` components PascalCase); entries `<src>/main.ts`, `<src>/index.ts`.".to_string(),
        ProfileKind::Go => "Go source: root package `*.go` or `<dir>/<name>.go` (snake_case); entries `cmd/<app>/main.go`, packages in `internal/<pkg>/` or `pkg/<pkg>/`.".to_string(),
        ProfileKind::C => "C source: `<src>/<name>.c`, headers `<include>/<name>.h` (snake_case); entry `<src>/main.c`.".to_string(),
        ProfileKind::Cpp => "C/C++ source: `<src>/<name>.cpp`, headers `<include>/<name>.h` (snake_case); entry `<src>/main.cpp`.".to_string(),
    }
    .replace("<src>", &rules.dirs.src)
    .replace("<include>", "include")
}

/// Render the stable "Layout convention" section. Returns an empty string
/// when the mode is `off`. The text depends only on the resolved rules (no
/// timestamps or absolute paths), so it is safe for prompt-prefix caching.
pub fn render_prompt(rules: &LayoutRules, mode: LayoutMode) -> String {
    if !mode.is_active() {
        return String::new();
    }
    let mut out = String::new();
    if rules.lenient() {
        out.push_str("## Workspace layout convention (naming hygiene)\n\n");
        out.push_str("- Scratch / temporary files go under `.tea/scratch/` — never at the workspace root.\n");
        out.push_str("- Use descriptive lower-case ASCII file names (words separated by `-` or `_`; no spaces, no non-ASCII, no placeholder names like `untitled`, `tmp`, `new`, `copy`, `file1`).\n");
        out.push_str("- When starting a project put code in `src/`, tests in `tests/`, docs in `docs/`, scripts in `scripts/`.\n");
        return out;
    }

    out.push_str("## Workspace layout convention (enforced)\n\n");
    out.push_str("New files are checked before they are written. ");
    match mode {
        LayoutMode::Enforce => out.push_str("A misplaced or misnamed new file is rejected with the exact `Suggested path:` to retry with.\n"),
        LayoutMode::Fix => out.push_str("A misplaced or misnamed new file is written to the convention path automatically and the result says so.\n"),
        LayoutMode::Warn => out.push_str("A misplaced or misnamed new file is written but reported with a `[layout]` note.\n"),
        LayoutMode::Off => {}
    }
    out.push_str("Existing files are never renamed or flagged.\n");

    let profiles = if rules.profiles.is_empty() { vec![String::from("generic")] } else { rules.profiles.iter().map(|p| p.label().to_string()).collect() };
    out.push_str(&format!("- Detected language profile: {}.\n", profiles.join(" + ")));

    for p in &rules.profiles {
        out.push_str(&format!("- {}\n", code_rule_line(*p, rules)));
        out.push_str(&format!("- {}\n", test_rule_line(*p)));
    }
    if rules.profiles.is_empty() {
        out.push_str(&format!("- Source files: `{}`; tests: `{}`; entry: `{}/main.<ext>`.\n", rules.dirs.src, rules.dirs.tests, rules.dirs.src));
    }
    out.push_str(&format!(
        "- Docs: `docs/<kebab-topic>.md`; scripts: `scripts/<name>.<ext>`; config: `config/`; data: `data/`; assets: `assets/`; fixtures: `{}` (file names lower-case ASCII words; `-` or `_` separators).\n",
        rules.dirs.fixtures
    ));
    out.push_str(&format!(
        "- Scratch / temporary files (and anything unimportant or throw-away): `{}/` only — never at the workspace root.\n",
        rules.scratch_dir
    ));
    out.push_str(&format!("- Allowed top-level directories: {}.\n", rules.declared_root_dirs.iter().cloned().collect::<Vec<_>>().join(", ")));
    let root_files: Vec<&str> = rules.allow_root_files.iter().map(|s| s.as_str()).collect();
    out.push_str(&format!("- Allowed root files: {}.\n", root_files.join(", ")));
    out.push_str("- Naming: module name = file name (`parser` → `parser.rs` / `parser.py` / `parser.ts`); entry = `main`; tests carry the module name; no spaces, no non-ASCII, no double extension, no placeholder names (`untitled`, `tmp`, `temp`, `new`, `copy`, `file1`, `foo`, `test1`, `parser_final`, `parser(1)`).\n");
    out.push_str("- New top-level directories outside the allowed list are rejected; put new modules under the existing source directory instead.\n");
    if !rules.ignore.is_empty() {
        out.push_str(&format!("- Ignored paths (no checks): {}.\n", rules.ignore.join(", ")));
    }
    out
}

/// Test-style hint used by `te layout show` (kept public for CLI reporting).
pub fn test_hint(style: TestStyle) -> &'static str {
    match style {
        TestStyle::Rust => "tests/<name>_test.rs",
        TestStyle::Python => "tests/test_<name>.py",
        TestStyle::Js => "tests/<name>.test.ts",
        TestStyle::Go => "<name>_test.go",
        TestStyle::C => "tests/<name>_test.cpp",
        TestStyle::Any => "tests/<name>_test.<ext>",
    }
}

/// Convenience: deterministic rule summary used in tests / CLI.
pub fn profile_summary(rules: &LayoutRules) -> String {
    if rules.profiles.is_empty() {
        return "generic".into();
    }
    rules.profiles.iter().map(|p| profile_info(*p).label).collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rules::LayoutFile;
    use std::path::PathBuf;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tea_layout_prompt_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn off_mode_renders_nothing() {
        let d = tmp("off");
        std::fs::write(d.join("Cargo.toml"), "").unwrap();
        let r = LayoutRules::build(&d, None, None, None, false);
        assert_eq!(render_prompt(&r, LayoutMode::Off), "");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn prompt_lists_rules_and_is_deterministic() {
        let d = tmp("rust");
        std::fs::write(d.join("Cargo.toml"), "").unwrap();
        let r = LayoutRules::build(&d, None, None, None, false);
        let p1 = render_prompt(&r, LayoutMode::Enforce);
        let p2 = render_prompt(&r, LayoutMode::Enforce);
        assert_eq!(p1, p2);
        assert!(p1.contains("Workspace layout convention (enforced)"), "{p1}");
        assert!(p1.contains("Detected language profile: rust"), "{p1}");
        assert!(p1.contains("`src/<module>.rs`"), "{p1}");
        assert!(p1.contains("tests/<name>_test.rs"), "{p1}");
        assert!(p1.contains(".tea/scratch/"), "{p1}");
        assert!(p1.contains("Cargo.toml"), "{p1}");
        assert!(!p1.contains(&d.display().to_string()), "no absolute workspace paths in the prompt: {p1}");
        let fix = render_prompt(&r, LayoutMode::Fix);
        assert!(fix.contains("automatically"), "{fix}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn lenient_generic_prompt_only_mentions_hygiene() {
        let d = tmp("generic");
        let r = LayoutRules::build(&d, None, None, None, false);
        let p = render_prompt(&r, LayoutMode::Enforce);
        assert!(p.contains("naming hygiene"), "{p}");
        assert!(p.contains(".tea/scratch/"), "{p}");
        assert!(!p.contains("Allowed top-level directories"), "{p}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn generic_with_layout_file_is_strict() {
        let d = tmp("generic_cfg");
        let r = LayoutRules::build(&d, Some(LayoutFile::default()), None, None, false);
        let p = render_prompt(&r, LayoutMode::Enforce);
        assert!(p.contains("enforced"), "{p}");
        assert!(p.contains("Allowed top-level directories"), "{p}");
        let _ = std::fs::remove_dir_all(&d);
    }
}
