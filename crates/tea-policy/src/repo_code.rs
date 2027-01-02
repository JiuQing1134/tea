//! Commands whose effect is decided by files in the repository.
//!
//! Approving `npm test` says yes to whatever `package.json` contains right now.
//! Such an approval may last for the session, but it must not be stored: next
//! month the same words can run something else.

use crate::shell::Segment;
use crate::{dialect, normalize_path};
use std::path::Path;

/// Build tools, test runners and interpreters. They run repository files as
/// soon as they get anything but options such as `--version`.
const RUNNERS: &[&str] = &[
    ".",
    "bash",
    "bundle",
    "bunx",
    "cmd",
    "composer",
    "cross-env",
    "dart",
    "dash",
    "deno",
    "dotenv",
    "dotnet",
    "elixir",
    "fish",
    "flutter",
    "hatch",
    "julia",
    "ksh",
    "lerna",
    "lua",
    "luajit",
    "mix",
    "node",
    "nodemon",
    "nx",
    "pdm",
    "perl",
    "php",
    "pipenv",
    "pnpx",
    "poetry",
    "powershell",
    "pwsh",
    "py",
    "pypy",
    "pypy3",
    "python",
    "python3",
    "rscript",
    "ruby",
    "rush",
    "rye",
    "sh",
    "source",
    "swift",
    "ts-node",
    "tsx",
    "turbo",
    "uv",
    "uvx",
    "zig",
    "zsh",
];

/// Runners that do their work without any argument.
const BARE_RUNNERS: &[&str] = &[
    "ant",
    "ava",
    "bazel",
    "bazelisk",
    "buck2",
    "ctest",
    "cypress",
    "gmake",
    "gradle",
    "gradlew",
    "grunt",
    "gulp",
    "jest",
    "just",
    "lein",
    "make",
    "meson",
    "mingw32-make",
    "mocha",
    "msbuild",
    "mvn",
    "mvnw",
    "ninja",
    "nmake",
    "nox",
    "npx",
    "phpunit",
    "playwright",
    "py.test",
    "pytest",
    "rake",
    "rspec",
    "sbt",
    "scons",
    "task",
    "tox",
    "vitest",
    "xmake",
];

/// Subcommands that only look at or edit package metadata. Every other word
/// may be a script or an alias that the repository defines.
fn is_package_query(program: &str, subcommand: &str) -> bool {
    match program {
        "cargo" => matches!(
            subcommand,
            "add"
                | "clean"
                | "fetch"
                | "fmt"
                | "generate-lockfile"
                | "help"
                | "init"
                | "locate-project"
                | "metadata"
                | "new"
                | "pkgid"
                | "remove"
                | "search"
                | "tree"
                | "update"
                | "vendor"
                | "version"
        ),
        "go" => matches!(subcommand, "bug" | "build" | "clean" | "doc" | "env" | "fmt" | "help" | "install" | "list" | "mod" | "version" | "vet" | "work"),
        _ => matches!(
            subcommand,
            "audit"
                | "bin"
                | "cache"
                | "config"
                | "help"
                | "info"
                | "list"
                | "ls"
                | "outdated"
                | "ping"
                | "root"
                | "search"
                | "version"
                | "view"
                | "whoami"
                | "why"
        ),
    }
}

/// True when `segment`, started in `cwd`, runs code that `root` controls.
pub(crate) fn runs_repository_code(segment: &Segment, root: &Path, cwd: &Path) -> bool {
    if segment.typed.contains(['/', '\\']) && normalize_path(&cwd.join(&segment.typed)).starts_with(root) {
        return true;
    }
    let program = segment.program.as_str();
    if cfg!(windows) && dialect::cwd_shadows_program(cwd, program) {
        return true;
    }
    // `cargo +nightly -q test`: options and toolchains come before the subcommand.
    let subcommand = segment.args.iter().find(|arg| !arg.starts_with(['-', '+']));
    match program {
        "bun" | "cargo" | "go" | "npm" | "pnpm" => subcommand.is_some_and(|sub| !is_package_query(program, &sub.to_lowercase())),
        // Without a subcommand, yarn installs, which runs scripts.
        "yarn" => subcommand.map_or(!segment.args.iter().any(|arg| arg.starts_with('-')), |sub| !is_package_query(program, &sub.to_lowercase())),
        _ => (subcommand.is_some() && RUNNERS.contains(&program)) || BARE_RUNNERS.contains(&program),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::command_segments;

    fn runs(command: &str) -> bool {
        let root = normalize_path(&std::env::temp_dir().join("tea_policy_repo_code_missing"));
        command_segments(command).iter().any(|segment| runs_repository_code(segment, &root, &root))
    }

    #[test]
    fn build_test_and_script_commands_run_repository_code() {
        for command in [
            "cargo test",
            "cargo -q test",
            "cargo +nightly test --all",
            "cargo xtask release-check",
            "npm test",
            "npm run build",
            "npm ci",
            "pnpm install",
            "yarn",
            "yarn lint",
            "npx eslint .",
            "pytest",
            "python3 -m pytest -q",
            "make",
            "go test ./...",
            "go generate",
            "node build.js",
            "bash build.sh",
            "source env.sh",
            "./gradlew test",
            "scripts/build.sh",
            "cd web && npm test",
            "npm test 2>&1 | tail -20",
        ] {
            assert!(runs(command), "{command}");
        }
    }

    #[test]
    fn queries_and_fixed_programs_do_not() {
        for command in [
            "cargo metadata",
            "cargo fmt --all",
            "npm ls",
            "npm view react version",
            "go version",
            "node --version",
            "python3 -V",
            "git commit -m test",
            "mkdir out",
        ] {
            assert!(!runs(command), "{command}");
        }
    }
}
