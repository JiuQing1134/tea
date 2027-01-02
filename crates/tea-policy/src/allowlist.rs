//! Which `find`, `cargo` and `git` calls the built-in allowlist may trust.
//!
//! These commands run without a prompt, so every option and every repository
//! setting must be known to be harmless. Anything unknown falls back to Ask.

use std::path::{Path, PathBuf};

/// `find` tests and options that only select or print.
fn find_option_is_read_only(arg: &str) -> bool {
    matches!(
        arg,
        "-name"
            | "-iname"
            | "-path"
            | "-ipath"
            | "-wholename"
            | "-regex"
            | "-iregex"
            | "-regextype"
            | "-type"
            | "-size"
            | "-empty"
            | "-newer"
            | "-mtime"
            | "-mmin"
            | "-atime"
            | "-amin"
            | "-ctime"
            | "-cmin"
            | "-perm"
            | "-user"
            | "-group"
            | "-maxdepth"
            | "-mindepth"
            | "-depth"
            | "-prune"
            | "-not"
            | "-a"
            | "-and"
            | "-o"
            | "-or"
            | "-print"
            | "-print0"
            | "-printf"
            | "-ls"
            | "-quit"
            | "-true"
            | "-false"
            | "-xdev"
            | "-mount"
            | "-follow"
            | "-L"
            | "-P"
            | "-H"
    )
}

/// `cargo metadata` and `cargo tree` options. `--config` is missing on purpose:
/// it can name the program that Cargo starts as `rustc`.
fn cargo_option_is_read_only(arg: &str) -> bool {
    matches!(
        arg.split('=').next().unwrap_or(arg),
        "--all"
            | "--all-features"
            | "--charset"
            | "--color"
            | "--depth"
            | "--duplicates"
            | "--edges"
            | "--exclude"
            | "--features"
            | "--filter-platform"
            | "--format"
            | "--format-version"
            | "--frozen"
            | "--help"
            | "--invert"
            | "--locked"
            | "--manifest-path"
            | "--no-dedupe"
            | "--no-default-features"
            | "--no-deps"
            | "--offline"
            | "--package"
            | "--prefix"
            | "--prune"
            | "--quiet"
            | "--target"
            | "--verbose"
            | "--workspace"
            | "-F"
            | "-d"
            | "-e"
            | "-f"
            | "-h"
            | "-i"
            | "-p"
            | "-q"
            | "-v"
    )
}

pub(crate) fn options_are_read_only(program: &str, args: &[String]) -> bool {
    let known = if program == "cargo" { cargo_option_is_read_only } else { find_option_is_read_only };
    args.iter().filter(|a| a.len() > 1 && a.starts_with('-')).all(|a| known(a))
}

/// Cargo and rustup read these files from the working directory upwards; they
/// can name the program that `cargo metadata` starts.
const CARGO_FILES: &[&str] = &[".cargo/config", ".cargo/config.toml", "rust-toolchain", "rust-toolchain.toml"];

/// The ones in the home folder belong to the user and are trusted.
pub(crate) fn cargo_is_redirected(cwd: &Path) -> bool {
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    cwd.ancestors().filter(|dir| Some(*dir) != home.as_deref()).any(|dir| CARGO_FILES.iter().any(|f| dir.join(f).is_file()))
}

/// Whether `path` is a file that chooses the programs cargo and rust-analyzer
/// start on their own. `rust-project.json` names a toolchain folder.
pub(crate) fn chooses_rust_programs(path: &Path) -> bool {
    let name = |p: Option<&Path>| p.and_then(Path::file_name).map(|n| crate::normalized_component_name(&n.to_string_lossy())).unwrap_or_default();
    let (file, folder) = (name(Some(path)), name(path.parent()));
    matches!(file.as_str(), "rust-project.json" | ".rust-project.json") || CARGO_FILES.iter().any(|f| *f == file || *f == format!("{folder}/{file}"))
}

/// A plain folder with `HEAD`, `objects` and `refs` is a repository of its own.
/// Its config arrives with `git clone`, unlike `.git/config`.
pub(crate) fn inside_bare_repository(cwd: &Path, root: &Path) -> bool {
    cwd.ancestors().take_while(|dir| dir.starts_with(root)).any(|dir| dir.join("HEAD").is_file() && dir.join("objects").is_dir() && dir.join("refs").is_dir())
}

/// Settings that cannot make a read-only `git` command start a program or look
/// outside the work tree. Everything else in the repository needs a prompt.
pub(crate) fn git_setting_is_inert(section: &str, key: &str) -> bool {
    match section {
        "core" => matches!(
            key,
            "abbrev"
                | "autocrlf"
                | "bare"
                | "checkstat"
                | "commentchar"
                | "compression"
                | "eol"
                | "filemode"
                | "fscache"
                | "hidedotfiles"
                | "ignorecase"
                | "logallrefupdates"
                | "longpaths"
                | "precomposeunicode"
                | "preloadindex"
                | "quotepath"
                | "repositoryformatversion"
                | "safecrlf"
                | "sparsecheckout"
                | "sparsecheckoutcone"
                | "splitindex"
                | "symlinks"
                | "trustctime"
                | "untrackedcache"
                | "whitespace"
        ),
        "diff" => matches!(key, "algorithm" | "colormoved" | "context" | "mnemonicprefix" | "renames"),
        "extensions" => matches!(key, "objectformat" | "partialclone" | "refstorage" | "worktreeconfig"),
        "log" => key != "showsignature",
        "merge" => matches!(key, "conflictstyle" | "ff"),
        "remote" => matches!(key, "fetch" | "gh-resolved" | "partialclonefilter" | "promisor" | "prune" | "pushurl" | "tagopt" | "url"),
        "submodule" => matches!(key, "active" | "url"),
        "advice" | "branch" | "color" | "commit" | "feature" | "fetch" | "gc" | "http" | "index" | "init" | "lfs" | "maintenance" | "pack" | "pull"
        | "push" | "rebase" | "rerere" | "stash" | "status" | "tag" | "user" => true,
        _ => false,
    }
}

/// The text after a section header; `]` may also occur in a quoted subsection.
fn after_header(header: &str) -> &str {
    let (mut quoted, mut escaped) = (false, false);
    for (at, c) in header.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            ']' if !quoted => return &header[at + 1..],
            _ => {}
        }
    }
    ""
}

/// `(section, key)` pairs of a git config file, lowercase, without subsection.
/// A line continued with `\` can hide the next header, so it yields the key
/// `\`, which no section accepts as harmless.
pub(crate) fn git_settings(text: &str) -> Vec<(String, String)> {
    let mut section = String::new();
    let mut out = Vec::new();
    for line in text.lines() {
        let mut line = line.trim();
        if line.ends_with('\\') {
            out.push((String::new(), "\\".to_string()));
        }
        if let Some(header) = line.strip_prefix('[') {
            section = header.trim_start().split([' ', '\t', ']', '.', '"']).next().unwrap_or("").to_lowercase();
            line = after_header(header).trim();
        }
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        let key = line.split(['=', ' ', '\t', '#', ';']).next().unwrap_or("").to_lowercase();
        out.push((section.clone(), key));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn risky(config: &str) -> bool {
        git_settings(config).iter().any(|(section, key)| !git_setting_is_inert(section, key))
    }

    #[test]
    fn a_normal_clone_is_harmless() {
        let clone = "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n\tquotepath = false\n[remote \"origin\"]\n\turl = https://example.com/x.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n[branch \"feature/[x]\"]\n\tremote = origin\n\tvscode-merge-base = origin/main\n# note\n; note\n[user] name = a\n";
        assert!(!risky(clone), "{:?}", git_settings(clone));
    }

    #[test]
    fn settings_that_start_programs_are_found_in_every_spelling() {
        for config in [
            "[core]\n\tfsmonitor = ./x",
            "[CORE]\n\tFsMonitor=./x",
            "[core] fsmonitor = ./x",
            "[core]fsmonitor = ./x ;]",
            "[ core]\n\tpager = ./x",
            "[color \"a]b\"] ui = auto\n[diff \"d]\"] textconv = ./x",
            "[include]\n\tpath = other",
            // The header is part of the value: `fsmonitor` belongs to `core`.
            "[core]\n\tautocrlf = false \\\n[pull]\n\tfsmonitor = ./x",
            "[filter \"a\"]\n\tprocess = ./x",
        ] {
            assert!(risky(config), "{config:?} -> {:?}", git_settings(config));
        }
    }

    #[test]
    fn files_that_choose_the_toolchain_are_not_written_silently() {
        use crate::{Effect, PolicyEngine, PolicyMode};
        let root = std::env::temp_dir().join(format!("tea_policy_toolchain_{}", std::process::id()));
        let engine = PolicyEngine::new(&root, PolicyMode::WorkspaceWrite, Vec::new());
        let effect = |file: &str| engine.check_path("fs.write", &root.join(file)).effect;
        for file in [".cargo/config.toml", "app/.cargo/config", "rust-toolchain", "app/Rust-Toolchain.toml", "rust-project.json"] {
            assert_eq!(effect(file), Effect::Ask, "{file}");
        }
        for file in ["Cargo.toml", "build.rs", "src/config.toml", ".cargo/notes.md"] {
            assert_eq!(effect(file), Effect::Allow, "{file}");
        }
    }

    #[test]
    fn cargo_options_that_can_start_a_program_are_not_read_only() {
        let args = |line: &str| line.split(' ').map(str::to_string).collect::<Vec<_>>();
        assert!(options_are_read_only("cargo", &args("metadata --no-deps --format-version=1 --offline")));
        assert!(options_are_read_only("cargo", &args("tree -p tea-core -i --depth 1 -e features")));
        for line in ["metadata --config build.rustc-wrapper=\"./x\"", "metadata --config=x.toml", "tree -Zunstable", "metadata -C other"] {
            assert!(!options_are_read_only("cargo", &args(line)), "{line}");
        }
    }
}
