//! Property tests for `tea-policy` bug regressions (BUG-017, BUG-018, BUG-019,
//! BUG-021, BUG-026, BUG-032, BUG-033).
//!
//! Deterministic synthetic roots (no filesystem except the symlink tests) keep
//! these fast and parallel-safe; the tests never touch process globals.

use proptest::prelude::*;
use std::path::{Component, Path, PathBuf};
use tea_policy::shell::{FindingKind, ShellAnalysis};
use tea_policy::{normalize_path, Effect, PolicyEngine, PolicyMode, Rule, Scope};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

fn ws_root() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(r"C:\tea_prop_policy_ws")
    } else {
        PathBuf::from("/tea_prop_policy_ws")
    }
}

fn outside_abs() -> String {
    if cfg!(windows) {
        "C:/tea_prop_policy_outside".to_string()
    } else {
        "/tea_prop_policy_outside".to_string()
    }
}

fn norm_root() -> PathBuf {
    normalize_path(&ws_root())
}

fn rule(action: &str, resource: &str, effect: Effect, scope: Scope, exact: bool) -> Rule {
    Rule { action: action.into(), resource: resource.into(), effect, scope, reason: None, exact }
}

// ---------------------------------------------------------------------------
// BUG-017: shell cwd outside the workspace must never be silently allowed in
// WorkspaceWrite/ReadOnly (Ask not-rememberable / Deny), and is allowed in
// FullAccess. In-workspace cwd keeps the normal per-mode behaviour.
// ---------------------------------------------------------------------------

fn cwd_rel_parts() -> impl Strategy<Value = String> {
    prop::collection::vec(prop::sample::select(vec!["sub", "deep", "a", "b", "..", "."]), 0..=4).prop_map(|parts| parts.join("/"))
}

fn mode_strategy() -> impl Strategy<Value = PolicyMode> {
    prop::sample::select(vec![PolicyMode::ReadOnly, PolicyMode::WorkspaceWrite, PolicyMode::FullAccess])
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_017_outside_cwd_never_allows_in_non_full_modes(
        rel_cwd in cwd_rel_parts(),
        use_abs_outside in any::<bool>(),
        mode in mode_strategy(),
        allow_all_rule in any::<bool>(),
    ) {
        let cwd = if use_abs_outside { outside_abs() } else if rel_cwd.is_empty() { ".".to_string() } else { rel_cwd };
        let rules: Vec<Rule> = if allow_all_rule { vec![rule("shell.exec", "*", Effect::Allow, Scope::User, false)] } else { Vec::new() };
        let engine = PolicyEngine::new(ws_root(), mode, rules);
        let dir = engine.shell_cwd(Some(&cwd));
        let outside = dir.as_ref().is_some_and(|d| !d.starts_with(norm_root()));

        // Effective cwd matches the documented resolution rule.
        if cwd.trim().is_empty() {
            prop_assert!(dir.is_none());
        }

        for cmd in ["ls", "echo hi", "cat README.md"] {
            let d = engine.check_shell_in_dir(cmd, Some(&cwd));
            let again = engine.check_shell_in_dir(cmd, Some(&cwd));
            prop_assert_eq!(&d, &again, "decisions must be deterministic");

            if outside {
                match mode {
                    PolicyMode::WorkspaceWrite => {
                        prop_assert_eq!(d.effect, Effect::Ask, "cmd={:?} cwd={:?} {:?}", cmd, cwd, d);
                        prop_assert!(!d.rememberable, "outside cwd must not be rememberable: {:?}", d);
                        prop_assert!(d.reason.contains("cwd escapes workspace"), "cmd={:?} {:?}", cmd, d);
                    }
                    PolicyMode::ReadOnly => {
                        prop_assert_eq!(d.effect, Effect::Deny, "cmd={:?} cwd={:?} {:?}", cmd, cwd, d);
                        prop_assert!(d.reason.contains("cwd escapes workspace"), "cmd={:?} {:?}", cmd, d);
                    }
                    PolicyMode::FullAccess => {
                        prop_assert_eq!(d.effect, Effect::Allow, "cmd={:?} {:?}", cmd, d);
                    }
                }
            } else if cmd == "ls" && mode == PolicyMode::WorkspaceWrite {
                prop_assert_eq!(d.effect, Effect::Allow, "in-workspace cwd keeps allowlist: {:?}", d);
            }
        }

        // An empty / absent cwd never triggers the outside-cwd guard.
        let none = engine.check_shell("ls");
        prop_assert!(!none.reason.contains("cwd escapes workspace"), "{:?}", none);
    }
}

// ---------------------------------------------------------------------------
// BUG-018: relative redirect targets are resolved against the command's cwd,
// not the workspace root. The policy flags a redirect whenever the root-based
// analysis or the (relative-target) cwd-based analysis reports a RedirectEscape
// finding; an escaping relative redirect is never allowed or rememberable.
// ---------------------------------------------------------------------------

fn redirect_target() -> impl Strategy<Value = String> {
    let ups = prop::collection::vec(Just(".."), 0..=3).prop_map(|v| v.join("/"));
    let tail = prop::sample::select(vec!["out.txt", "x.txt", "sub/out.txt", "a/b.txt", ".env", ".git/config", "config", "nested/../y.txt", "src/lib.rs"]);
    (ups, tail, any::<bool>()).prop_map(move |(ups, tail, absolute)| {
        if absolute {
            if ups.is_empty() {
                // Absolute target inside the workspace root.
                format!("{}/{}", norm_root().to_string_lossy().replace('\\', "/"), tail)
            } else {
                outside_abs()
            }
        } else if ups.is_empty() {
            tail.to_string()
        } else {
            format!("{ups}/{tail}")
        }
    })
}

fn cwd_including_outside() -> impl Strategy<Value = &'static str> {
    prop::sample::select(vec![".", "sub", "sub/deep", ".git", ".git/objects", "a/b", "..", "../outside", "../deep/out"])
}

fn inside_cwd() -> impl Strategy<Value = &'static str> {
    prop::sample::select(vec![".", "sub", "sub/deep", ".git", ".git/objects", "a/b"])
}

fn target_is_absolute(target: &str) -> bool {
    let p = Path::new(target);
    p.is_absolute() || matches!(p.components().next(), Some(Component::Prefix(_)) | Some(Component::RootDir))
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_018_relative_redirects_resolve_against_cwd(
        cwd in cwd_including_outside(),
        target in redirect_target(),
    ) {
        let engine = PolicyEngine::new(ws_root(), PolicyMode::WorkspaceWrite, vec![]);
        let dir = engine.shell_cwd(Some(cwd)).unwrap_or_else(norm_root);
        let cwd_inside = dir.starts_with(norm_root());
        let cmd = format!("echo hi > {target}");

        // Independent reference built from the public ShellAnalysis API.
        let root_analysis = ShellAnalysis::analyze(&cmd, &ws_root());
        let cwd_analysis = ShellAnalysis::analyze(&cmd, &dir);
        let abs_target = target_is_absolute(&target);
        let expected_flag = root_analysis.has(FindingKind::RedirectEscape) || (!abs_target && cwd_analysis.has(FindingKind::RedirectEscape));

        let d = engine.check_shell_in_dir(&cmd, Some(cwd));
        prop_assert_eq!(d.effect, Effect::Ask, "redirect commands need approval: {:?}", d);

        if expected_flag {
            // Safety law: a redirect escaping either view is never rememberable.
            prop_assert!(!d.rememberable, "cwd={} target={} {:?}", cwd, target, d);
            prop_assert!(
                d.reason.contains("escapes the workspace")
                    || d.reason.contains("targets a protected path")
                    || d.reason.contains("cwd escapes workspace"),
                "cwd={} target={} expected a redirect/cwd finding: {:?}",
                cwd,
                target,
                d
            );
        }

        // Everything named in a protected directory is protected as well.
        let protected_cwd = dir.strip_prefix(norm_root()).is_ok_and(|rel| rel.starts_with(".git"));
        if cwd_inside {
            prop_assert_eq!(d.rememberable, !expected_flag && !protected_cwd, "cwd={} target={} {:?}", cwd, target, d);
            if !expected_flag && !protected_cwd {
                prop_assert!(!d.reason.contains("escapes the workspace"), "cwd={} target={} {:?}", cwd, target, d);
                prop_assert!(!d.reason.contains("targets a protected path"), "cwd={} target={} {:?}", cwd, target, d);
            }
        } else {
            // Outside cwd is itself a non-rememberable ask in WorkspaceWrite.
            prop_assert!(!d.rememberable, "outside cwd must not be rememberable: {:?}", d);
            prop_assert!(d.reason.contains("cwd escapes workspace"), "cwd={} {:?}", cwd, d);
        }

        // A relative target that escapes the effective cwd (e.g. `../x` from a
        // subdirectory) must never be rememberable, even when it lands inside
        // the workspace (conservative rule).
        if !abs_target {
            let resolved = normalize_path(&dir.join(&target));
            if !resolved.starts_with(&dir) {
                prop_assert!(!d.rememberable, "cwd={} target={} escapes cwd: {:?}", cwd, target, d);
            }
        }
    }
}

#[test]
fn prop_bug_018_regression_relative_redirect_from_subdir_cwd_is_conservative() {
    let engine = PolicyEngine::new(ws_root(), PolicyMode::WorkspaceWrite, vec![]);

    // Relative target inside the cwd: no redirect finding (plain mode-default ask).
    let d = engine.check_shell_in_dir("echo hi > out.txt", Some("sub"));
    assert_eq!(d.effect, Effect::Ask, "{d:?}");
    assert!(d.rememberable, "in-cwd redirect is a normal rememberable ask: {d:?}");

    // `../outside.txt` from cwd=sub escapes: flagged, not rememberable.
    let d = engine.check_shell_in_dir("echo hi > ../outside.txt", Some("sub"));
    assert_eq!(d.effect, Effect::Ask, "{d:?}");
    assert!(!d.rememberable, "{d:?}");
    assert!(d.reason.contains("escapes the workspace"), "{d:?}");

    // Conservative: `../sub/inside.txt` is inside the workspace but escapes the
    // effective cwd, so the root-view finding still flags it.
    let d = engine.check_shell_in_dir("echo hi > ../sub/inside.txt", Some("sub"));
    assert_eq!(d.effect, Effect::Ask, "{d:?}");
    assert!(!d.rememberable, "escape relative to cwd must not be rememberable: {d:?}");

    // An absolute target inside the workspace is not flagged by either view.
    let abs = norm_root().to_string_lossy().replace('\\', "/");
    let d = engine.check_shell_in_dir(&format!("echo hi > {abs}/sub/inside.txt"), Some("sub"));
    assert_eq!(d.effect, Effect::Ask, "{d:?}");
    assert!(d.rememberable, "absolute in-workspace target must not be flagged: {d:?}");
}

// ---------------------------------------------------------------------------
// BUG-019: exact shell grants are bound to the cwd they were approved for.
// ---------------------------------------------------------------------------

fn shell_cmd_tokens() -> impl Strategy<Value = String> {
    let prog = prop::sample::select(vec!["echo", "python", "tool", "node", "prog"]);
    let args = prop::collection::vec(prop::sample::select(vec!["ok", "x", "--fast", "file.txt", "run", "42"]), 0..=3);
    (prog, args).prop_map(|(p, a)| {
        let mut parts = vec![p.to_string()];
        parts.extend(a.into_iter().map(str::to_string));
        parts.join(" ")
    })
}

fn dir_pair() -> impl Strategy<Value = (&'static str, &'static str)> {
    prop::sample::select(vec![("a", "b"), ("a", "c/d"), ("src", "tests"), ("x/y", "x/y/z"), ("alpha", "beta/gamma")])
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_019_exact_grants_are_bound_to_cwd(
        cmd in shell_cmd_tokens(),
        (dir_a, dir_b) in dir_pair(),
        alias_kind in 0usize..3,
    ) {
        let alias_a = match alias_kind {
            0 => format!("./{dir_a}"),
            1 => format!("{dir_a}/."),
            _ => format!("./{dir_a}/."),
        };
        let base = PolicyEngine::new(ws_root(), PolicyMode::WorkspaceWrite, vec![]);
        let resource_a = base.shell_resource(&cmd, Some(dir_a));
        let resource_alias = base.shell_resource(&cmd, Some(&alias_a));
        let resource_b = base.shell_resource(&cmd, Some(dir_b));
        prop_assert_eq!(&resource_a, &resource_alias, "path aliases normalize to one resource");
        prop_assert_ne!(resource_a.as_str(), resource_b.as_str(), "distinct cwds must not share a grant resource");
        prop_assert_ne!(resource_a.as_str(), cmd.as_str(), "a cwd-qualified resource differs from the bare command");

        // Exact grant minted for (cmd, dir_a) allows exactly that pair.
        let granted = PolicyEngine::new(ws_root(), PolicyMode::WorkspaceWrite, vec![rule("shell.exec", &resource_a, Effect::Allow, Scope::User, true)]);
        prop_assert_eq!(granted.check_shell_in_dir(&cmd, Some(dir_a)).effect, Effect::Allow);
        prop_assert_eq!(granted.check_shell_in_dir(&cmd, Some(&alias_a)).effect, Effect::Allow, "same normalized cwd matches the grant");

        // It must NOT allow the same command from another directory or the root.
        prop_assert_eq!(granted.check_shell_in_dir(&cmd, Some(dir_b)).effect, Effect::Ask, "grant for {} leaked into {}", dir_a, dir_b);
        prop_assert_eq!(granted.check_shell_in_dir(&cmd, None).effect, Effect::Ask, "grant for {} leaked into workspace root", dir_a);
        prop_assert_eq!(granted.check_shell(&cmd).effect, Effect::Ask, "bare check is the workspace root");

        // A root grant (bare command) does not apply in a subdirectory.
        let root_granted = PolicyEngine::new(ws_root(), PolicyMode::WorkspaceWrite, vec![rule("shell.exec", &cmd, Effect::Allow, Scope::User, true)]);
        prop_assert_eq!(root_granted.check_shell_in_dir(&cmd, None).effect, Effect::Allow);
        prop_assert_eq!(root_granted.check_shell_in_dir(&cmd, Some(dir_a)).effect, Effect::Ask, "root grant must not apply in a subdirectory");
    }
}

// ---------------------------------------------------------------------------
// BUG-021: the WorkspaceWrite built-in safe allowlist only applies to simple,
// finding-free, whitelisted commands whose path arguments stay in the
// workspace; compound/escaped commands are never downgraded to Allow.
// ---------------------------------------------------------------------------

const PROGRAMS: &[&str] = &[
    "ls",
    "dir",
    "pwd",
    "cat",
    "type",
    "head",
    "tail",
    "wc",
    "grep",
    "rg",
    "find",
    "git",
    "cargo",
    "echo",
    "python",
    "rm",
    "curl",
    "node",
    "sed",
    "./cargo",
    "C:/cargo.exe",
    "cargo.exe",
    "GIT.EXE",
    "env",
];

const ARG_TOKENS: &[&str] = &[
    "status",
    "diff",
    "log",
    "show",
    "rev-parse",
    "branch",
    "metadata",
    "tree",
    "test",
    "build",
    "check",
    "-a",
    "-r",
    "-v",
    "--short",
    "--oneline",
    "-n",
    "5",
    "--pre",
    "--pre=sh",
    "-delete",
    "-exec",
    "-ok",
    "-fprint",
    "-c",
    "core.pager=x",
    "--config=a",
    "--output=b",
    "--ext-diff",
    "--exec=sh",
    "-D",
    "--delete",
    "--list",
    "--show-current",
    "feature",
    "newbranch",
    "src",
    "src/lib.rs",
    "README.md",
    "..",
    "../x",
    "/etc/passwd",
    "~",
    "C:/Windows",
    "--target-dir=/tmp/x",
    "--target-dir=../x",
    "myfile.rs",
    "-la",
    "-w",
    "-q",
    "x.txt",
    ".",
    "-name",
    "*.rs",
    "/s",
    "/b",
];

/// Options of `rg` and `grep` among `ARG_TOKENS` that only search or print.
/// A cluster ends at a letter that takes a value: `-name` is `-n -a -m e`.
fn ref_search_options(program: &str, args: &[String]) -> bool {
    let known = |a: &str| matches!(a, "-a" | "-v" | "-n" | "-c" | "-w" | "-q" | "-la" | "-name" | "-delete" | "-exec") || (program == "grep" && a == "-r");
    let takes_next_word = if program == "rg" { "-r" } else { "-D" };
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if arg == takes_next_word {
            if rest.next().is_some_and(|value| value.starts_with('-')) {
                return false;
            }
        } else if arg.starts_with('-') && !known(arg) {
            return false;
        }
    }
    true
}

/// Reference model for the documented built-in allowlist, operating on the
/// already-tokenized (metacharacter-free) command parts.
fn ref_builtin_allow(tokens: &[String]) -> bool {
    let Some(first) = tokens.first() else { return false };
    if first.contains('/') || first.contains('\\') || first.contains('=') {
        return false;
    }
    let lower_first = first.to_lowercase();
    let program = lower_first.strip_suffix(".exe").unwrap_or(&lower_first);
    let args = &tokens[1..];
    // cmd.exe splits arguments to its built-ins at these separators. A token
    // like "--pre=sh" therefore isn't a single argument to dir or type.
    if cfg!(windows) && matches!(lower_first.as_str(), "dir" | "type") && args.iter().any(|arg| arg.contains([',', ';', '='])) {
        return false;
    }
    let lower: Vec<String> = args.iter().map(|a| a.to_lowercase()).collect();
    let sub = lower.first().map(String::as_str).unwrap_or("");
    let program_ok = match program {
        // Read-only by an allowlist: an option these tables do not know must ask.
        "cargo" => matches!(sub, "metadata" | "tree") && args.iter().filter(|a| a.starts_with('-')).all(|a| matches!(a.as_str(), "-v" | "-q")),
        "ls" | "dir" | "pwd" | "cat" | "type" | "head" | "tail" | "wc" => true,
        "grep" | "rg" => ref_search_options(program, args),
        "find" => args.iter().filter(|a| a.starts_with('-')).all(|a| matches!(a.as_str(), "-a" | "-name")),
        // The workspace is no repository: `git diff a b` would compare folders.
        "git" if sub == "diff" && lower[1..].iter().filter(|a| !a.starts_with('-')).count() > 1 => false,
        "git" => match sub {
            "branch" => lower[1..].iter().all(|a| {
                matches!(
                    a.as_str(),
                    "-a" | "-r"
                        | "-v"
                        | "-vv"
                        | "--all"
                        | "--remotes"
                        | "--list"
                        | "--show-current"
                        | "--verbose"
                        | "--no-color"
                        | "--color"
                        | "--no-column"
                        | "--column"
                )
            }),
            "status" | "diff" | "log" | "show" | "rev-parse" => {
                !lower.iter().any(|a| a == "-c" || a.starts_with("--config") || a.starts_with("--output") || a == "--ext-diff" || a.starts_with("--exec"))
            }
            _ => false,
        },
        _ => false,
    };
    if !program_ok {
        return false;
    }
    let root_norm = norm_root();
    for arg in args {
        if program == "dir" && arg.len() <= 3 && arg.starts_with('/') && arg.len() > 1 && arg[1..].chars().all(|c| c.is_ascii_alphabetic()) {
            continue;
        }
        let mut candidates: Vec<&str> = Vec::new();
        if arg.starts_with('-') {
            if let Some(eq) = arg.find('=') {
                candidates.push(&arg[eq + 1..]);
            }
        } else {
            candidates.push(arg.as_str());
        }
        for raw in candidates {
            if raw.is_empty() || raw == "-" {
                continue;
            }
            let has_parent = Path::new(raw).components().any(|c| matches!(c, Component::ParentDir));
            let rooted = raw.starts_with('/') || raw.starts_with('\\') || raw.starts_with('~') || raw.chars().nth(1) == Some(':');
            if !has_parent && !rooted {
                continue;
            }
            if raw.starts_with('~') {
                return false;
            }
            let resolved = if rooted { normalize_path(Path::new(raw)) } else { normalize_path(&root_norm.join(raw)) };
            if !resolved.starts_with(&root_norm) {
                return false;
            }
        }
    }
    true
}

#[test]
fn builtin_arguments_follow_platform_separators() {
    let policy = PolicyEngine::new(ws_root(), PolicyMode::WorkspaceWrite, vec![]);
    for program in ["dir", "type", "cat"] {
        for arg in ["README.md", "--pre=sh", "src,README.md"] {
            let tokens = [program.to_owned(), arg.to_owned()];
            let cmd = tokens.join(" ");
            let allow = !cfg!(windows) || program == "cat" || arg == "README.md";
            assert_eq!(ref_builtin_allow(&tokens), allow, "model: {cmd}");
            assert_eq!(policy.check_shell(&cmd).effect, if allow { Effect::Allow } else { Effect::Ask }, "{cmd}");
        }
    }
}

fn token_command() -> impl Strategy<Value = Vec<String>> {
    let first = prop::sample::select(PROGRAMS.to_vec());
    let rest = prop::collection::vec(prop::sample::select(ARG_TOKENS.to_vec()), 0..=4);
    (first, rest).prop_map(|(p, r)| {
        let mut v = vec![p.to_string()];
        v.extend(r.into_iter().map(str::to_string));
        v
    })
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_021_builtin_allowlist_only_for_simple_safe_in_workspace_commands(tokens in token_command()) {
        let cmd = tokens.join(" ");
        let ww = PolicyEngine::new(ws_root(), PolicyMode::WorkspaceWrite, vec![]);
        let d = ww.check_shell(&cmd);
        let expect_allow = ref_builtin_allow(&tokens);
        let analysis = ShellAnalysis::analyze(&cmd, &ws_root());
        let expect_effect = if expect_allow {
            Effect::Allow
        } else if analysis.has(FindingKind::Critical) || analysis.has(FindingKind::Privileged) {
            Effect::Deny
        } else {
            Effect::Ask
        };
        prop_assert_eq!(d.effect, expect_effect, "cmd={:?} tokens={:?} decision={:?}", cmd, tokens, d);
        if expect_allow {
            prop_assert!(d.rememberable, "built-in allowlist answers are rememberable: {:?}", d);
        }

        // ReadOnly never auto-allows shell commands (no allowlist there).
        let ro = PolicyEngine::new(ws_root(), PolicyMode::ReadOnly, vec![]);
        prop_assert_ne!(ro.check_shell(&cmd).effect, Effect::Allow, "read-only must not allow {:?}", cmd);

        // An explicit Ask rule outranks the built-in allow; built-in Deny
        // findings (critical/privileged) still outrank the Ask rule.
        let ask_all = PolicyEngine::new(ws_root(), PolicyMode::WorkspaceWrite, vec![rule("shell.exec", "*", Effect::Ask, Scope::User, false)]);
        let ask_expected = if analysis.has(FindingKind::Critical) || analysis.has(FindingKind::Privileged) { Effect::Deny } else { Effect::Ask };
        prop_assert_eq!(ask_all.check_shell(&cmd).effect, ask_expected, "explicit ask rule must win over the built-in allow for {:?}", cmd);
    }

    #[test]
    fn prop_bug_021_compound_or_escaped_command_never_downgrades_to_allow(
        tokens in token_command(),
        extra_kind in 0usize..5,
        extra in prop::sample::select(vec!["ls", "pwd", "cat README.md", "rm -rf /", "sudo ls", "echo $(whoami)"]),
    ) {
        let base = tokens.join(" ");
        let compound = match extra_kind {
            0 => format!("{base} ; {extra}"),
            1 => format!("{base} && {extra}"),
            2 => format!("{base} | {extra}"),
            3 => format!("{base} > out.txt"),
            _ => format!("{base} & {extra}"),
        };
        let ww = PolicyEngine::new(ws_root(), PolicyMode::WorkspaceWrite, vec![]);
        let d = ww.check_shell(&compound);
        prop_assert_ne!(d.effect, Effect::Allow, "compound command auto-allowed: {:?} -> {:?}", compound, d);
        if extra_kind != 3 && (extra == "rm -rf /" || extra == "sudo ls") {
            prop_assert_eq!(d.effect, Effect::Deny, "catastrophic/privileged part must deny: {:?} -> {:?}", compound, d);
        }
    }

    #[test]
    fn prop_bug_021_safe_commands_with_cwd_keep_allowlist_but_escape_asks(
        program in prop::sample::select(vec!["ls", "cat", "grep", "rg", "find", "git", "cargo"]),
        sub in prop::sample::select(vec!["status", "diff", "metadata", "tree", "branch", "-a"]),
        arg in prop::sample::select(vec!["src/lib.rs", "src", "..", "../x", "/etc/passwd", "~", "--target-dir=../x"]),
    ) {
        let cmd = format!("{program} {sub} {arg}");
        let ww = PolicyEngine::new(ws_root(), PolicyMode::WorkspaceWrite, vec![]);
        let base = ww.check_shell(&cmd);
        let in_sub = ww.check_shell_in_dir(&cmd, Some("sub"));
        // Whether allow or not, moving into an in-workspace subdirectory does not
        // change the built-in decision (relative args stay in the workspace).
        prop_assert_eq!(in_sub.effect, base.effect, "cmd={:?}", cmd);
        let outside = ww.check_shell_in_dir(&cmd, Some("../o"));
        prop_assert_ne!(outside.effect, Effect::Allow, "outside cwd must never allow {:?}: {:?}", cmd, outside);
    }
}

// ---------------------------------------------------------------------------
// BUG-026: FullAccess never raises a built-in Ask (paths or shell); only
// Deny (critical/privileged) or Allow, while explicit configured rules and
// the other modes keep their built-in guards.
// ---------------------------------------------------------------------------

fn path_under_test() -> impl Strategy<Value = String> {
    let combos: Vec<String> = vec![
        "src/a.rs".into(),
        "src/lib/main.rs".into(),
        "README.md".into(),
        "src/latest.rs".into(),
        "sub/./a.rs".into(),
        "sub/../src/a.rs".into(),
        "tests/demo.rs".into(),
        "tests/sub/deep.rs".into(),
        "test_helpers.py".into(),
        "src/app.test.ts".into(),
        "spec/api_spec.rb".into(),
        "__tests__/x.js".into(),
        "e2e/flow.rs".into(),
        "testdata/in.txt".into(),
        "conftest.py".into(),
        "snap/out.snap".into(),
        ".git/config".into(),
        ".git/HEAD".into(),
        ".tea/sessions/events.jsonl".into(),
        ".env".into(),
        ".env.local".into(),
        ".ssh/id_rsa".into(),
        "keys/id_ed25519".into(),
        "certs/server.pem".into(),
        ".aws/credentials".into(),
        "..".into(),
        "../out.txt".into(),
        "sub/../../escape.txt".into(),
        outside_abs(),
    ];
    prop::sample::select(combos)
}

fn is_protected_rel(root: &Path, target: &Path) -> bool {
    let rel = target.strip_prefix(root).unwrap_or(target);
    for comp in rel.components() {
        let n = comp.as_os_str().to_string_lossy().to_lowercase();
        if matches!(n.as_str(), ".git" | ".tea" | ".ssh" | ".aws" | ".gnupg") {
            return true;
        }
        if n == ".env" || n.starts_with(".env.") || n == "id_rsa" || n == "id_ed25519" || n.ends_with(".pem") {
            return true;
        }
    }
    false
}

fn is_test_rel(root: &Path, target: &Path) -> bool {
    let rel = target.strip_prefix(root).unwrap_or(target);
    let parts: Vec<String> = rel.components().filter_map(|c| c.as_os_str().to_str().map(str::to_lowercase)).collect();
    if parts.is_empty() {
        return false;
    }
    for dir in &parts[..parts.len().saturating_sub(1)] {
        if matches!(dir.as_str(), "tests" | "test" | "__tests__" | "spec" | "specs" | "e2e" | "testdata") {
            return true;
        }
    }
    let name = parts.last().cloned().unwrap_or_default();
    name.starts_with("test_")
        || name.starts_with("tests_")
        || name.contains("_test.")
        || name.contains(".test.")
        || name.contains(".spec.")
        || name.contains("_spec.")
        || name.ends_with(".snap")
        || name == "conftest.py"
}

fn abs_path_for(rel: &str) -> PathBuf {
    let p = PathBuf::from(rel);
    if p.is_absolute() || (cfg!(windows) && rel.starts_with('/')) {
        p
    } else {
        ws_root().join(rel)
    }
}

fn expected_path_effect(mode: PolicyMode, action: &str, rel: &str) -> Option<(Effect, bool)> {
    // Mirrors the documented path policy (no configured rules). `None` marks
    // combinations where two equal-priority guards (protected + test) compete.
    let root = norm_root();
    let abs = abs_path_for(rel);
    let target = normalize_path(&abs);
    let inside = target.starts_with(&root);
    let write_like = action.starts_with("fs.write") || action.starts_with("fs.delete");
    let read_like = action.starts_with("fs.read");
    let protected = is_protected_rel(&root, &target);
    let test = is_test_rel(&root, &target);
    match mode {
        PolicyMode::FullAccess => Some((Effect::Allow, true)),
        PolicyMode::WorkspaceWrite => {
            if !inside && write_like {
                return Some((Effect::Deny, true));
            }
            if !inside && !write_like {
                return Some((Effect::Ask, true));
            }
            if protected && test && (write_like || read_like) {
                return None; // both ask; order decides `rememberable`
            }
            if protected && (write_like || read_like) {
                return Some((Effect::Ask, false));
            }
            if write_like && test {
                return Some((Effect::Ask, true));
            }
            let eff = if action.starts_with("fs.read") || action.starts_with("fs.write") { Effect::Allow } else { Effect::Ask };
            Some((eff, true))
        }
        PolicyMode::ReadOnly => {
            if write_like {
                return Some((Effect::Deny, true));
            }
            if !inside {
                return Some((Effect::Ask, true));
            }
            if protected && read_like {
                return Some((Effect::Ask, false));
            }
            let eff = if action.starts_with("fs.read") || action == "tool.read" { Effect::Allow } else { Effect::Deny };
            Some((eff, true))
        }
    }
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_026_full_access_never_asks_builtin_path_guards(
        rel in path_under_test(),
        action_kind in 0usize..4,
    ) {
        let action = ["fs.read", "fs.write", "fs.delete", "fs.list"][action_kind];
        let abs = abs_path_for(&rel);
        let fa = PolicyEngine::new(ws_root(), PolicyMode::FullAccess, vec![]);
        let d = fa.check_path(action, &abs);
        prop_assert_ne!(d.effect, Effect::Ask, "FullAccess must not raise built-in asks: {} {}: {:?}", action, rel, d);
        prop_assert_eq!(d.effect, Effect::Allow, "FullAccess has no built-in path denies: {} {}: {:?}", action, rel, d);

        for mode in [PolicyMode::WorkspaceWrite, PolicyMode::ReadOnly] {
            let engine = PolicyEngine::new(ws_root(), mode, vec![]);
            let got = engine.check_path(action, &abs);
            if let Some((effect, rememberable)) = expected_path_effect(mode, action, &rel) {
                prop_assert_eq!(got.effect, effect, "{:?} {} {}: {:?}", mode, action, rel, got);
                prop_assert_eq!(got.rememberable, rememberable, "{:?} {} {}: {:?}", mode, action, rel, got);
            } else {
                prop_assert_eq!(got.effect, Effect::Ask, "{:?} {} {}: {:?}", mode, action, rel, got);
            }
        }
        let ww = PolicyEngine::new(ws_root(), PolicyMode::WorkspaceWrite, vec![]);
        // WorkspaceWrite keeps its guards (regression check in the same property).
        if !normalize_path(&abs).starts_with(norm_root()) && action.starts_with("fs.write") {
            prop_assert_eq!(ww.check_path(action, &abs).effect, Effect::Deny);
        }
    }

    #[test]
    fn prop_bug_026_full_access_never_asks_builtin_shell_guards(
        tokens in token_command(),
        cwd in inside_cwd(),
        outside_cwd in any::<bool>(),
    ) {
        let cmd = tokens.join(" ");
        let fa = PolicyEngine::new(ws_root(), PolicyMode::FullAccess, vec![]);
        let analysis = ShellAnalysis::analyze(&cmd, &ws_root());
        let benign = analysis.has(FindingKind::Critical) || analysis.has(FindingKind::Privileged);
        let d = fa.check_shell(&cmd);
        prop_assert_ne!(d.effect, Effect::Ask, "FullAccess must not ask: {:?}: {:?}", cmd, d);
        let expected = if benign { Effect::Deny } else { Effect::Allow };
        prop_assert_eq!(d.effect, expected, "cmd={:?}: {:?}", cmd, d);

        let cwd_s = if outside_cwd { "../outside".to_string() } else { cwd.to_string() };
        let d2 = fa.check_shell_in_dir(&cmd, Some(&cwd_s));
        prop_assert_ne!(d2.effect, Effect::Ask, "FullAccess must not ask for cwd {:?}: {:?}: {:?}", cwd_s, cmd, d2);

        // Configured rules still apply in FullAccess (critical/privileged still deny).
        let ask_rule = PolicyEngine::new(ws_root(), PolicyMode::FullAccess, vec![rule("shell.exec", "*", Effect::Ask, Scope::Project, false)]);
        let ask_expected = if benign { Effect::Deny } else { Effect::Ask };
        prop_assert_eq!(ask_rule.check_shell(&cmd).effect, ask_expected, "explicit ask rule must win in FullAccess: {:?}", cmd);
        let deny_rule = PolicyEngine::new(ws_root(), PolicyMode::FullAccess, vec![rule("shell.exec", "*", Effect::Deny, Scope::Project, false)]);
        prop_assert_eq!(deny_rule.check_shell(&cmd).effect, Effect::Deny, "explicit deny rule must win in FullAccess: {:?}", cmd);

        // WorkspaceWrite keeps the built-in prompts for non-allowlisted commands.
        let ww = PolicyEngine::new(ws_root(), PolicyMode::WorkspaceWrite, vec![]);
        let wwd = ww.check_shell(&cmd);
        if benign {
            prop_assert_eq!(wwd.effect, Effect::Deny, "catastrophic/privileged denied in every mode: {:?}", cmd);
        } else if wwd.effect == Effect::Allow {
            prop_assert!(ref_builtin_allow(&tokens), "non-allowlisted command allowed in WorkspaceWrite: {:?}", cmd);
        }
    }
}

// ---------------------------------------------------------------------------
// BUG-033: replacing the rule set revokes live exact grants. After any
// sequence of rule/mode mutations the engine must decide exactly like a fresh
// engine constructed from the current rules and active mode.
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum RuleSpec {
    Glob { action: &'static str, resource: &'static str, effect: u8, scope: u8 },
    Exact { action: &'static str, resource: String },
}

fn rule_spec() -> impl Strategy<Value = RuleSpec> {
    prop_oneof![
        3 => (prop::sample::select(vec!["fs.write", "fs.read", "shell.exec", "*"]), prop::sample::select(vec!["tests/**", "docs/**", "src/**", "*", "echo *", "cargo *"]), 0u8..3, 0u8..5)
            .prop_map(|(action, resource, effect, scope)| RuleSpec::Glob { action, resource, effect, scope }),
        2 => (prop::sample::select(vec!["fs.write", "shell.exec"]), prop::sample::select(vec![0usize, 1, 2])).prop_map(|(action, which)| RuleSpec::Exact { action, resource: exact_resource(which) }),
    ]
}

fn exact_resource(which: usize) -> String {
    let root_s = norm_root().to_string_lossy().replace('\\', "/");
    match which {
        0 => format!("{root_s}/tests/demo.rs"),
        1 => "echo granted".to_string(),
        _ => format!("echo granted (cwd {root_s}/a)"),
    }
}

fn build_rule(spec: &RuleSpec) -> Rule {
    let eff = |e: u8| [Effect::Allow, Effect::Ask, Effect::Deny][e as usize];
    let sc = |s: u8| [Scope::Managed, Scope::Project, Scope::User, Scope::Session, Scope::Agent][s as usize];
    match spec {
        RuleSpec::Glob { action, resource, effect, scope } => rule(action, resource, eff(*effect), sc(*scope), false),
        RuleSpec::Exact { action, resource } => rule(action, resource, Effect::Allow, Scope::User, true),
    }
}

#[derive(Clone, Debug)]
enum Op {
    Replace(Vec<RuleSpec>),
    AddExact(RuleSpec),
    SetMode(u8),
}

fn op_strategy() -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => prop::collection::vec(rule_spec(), 0..=4).prop_map(Op::Replace),
        2 => rule_spec().prop_map(Op::AddExact),
        1 => (0usize..3).prop_map(|m| Op::SetMode(m as u8)),
    ]
}

fn probe_all(engine: &PolicyEngine, fresh: &PolicyEngine) {
    let root = ws_root();
    let paths =
        [root.join("tests/demo.rs"), root.join("docs/a.md"), root.join("src/lib.rs"), root.join(".git/config"), root.parent().unwrap().join("outside.txt")];
    for action in ["fs.read", "fs.write"] {
        for p in &paths {
            assert_eq!(engine.check_path(action, p), fresh.check_path(action, p), "check_path({action}, {p:?}) diverged");
        }
    }
    for cmd in ["echo granted", "echo other", "cargo test", "ls"] {
        for cwd in [None, Some("a"), Some("b")] {
            assert_eq!(engine.check_shell_in_dir(cmd, cwd), fresh.check_shell_in_dir(cmd, cwd), "check_shell_in_dir({cmd:?}, {cwd:?}) diverged");
        }
    }
    for (action, resource) in [("mcp.call", "web/get"), ("shell.exec", "echo granted")] {
        assert_eq!(engine.check(action, resource), fresh.check(action, resource), "check({action}, {resource}) diverged");
    }
}

fn prop_cfg_heavy() -> ProptestConfig {
    ProptestConfig { cases: 20, max_shrink_iters: 1_024, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

proptest! {
    #![proptest_config(prop_cfg_heavy())]

    #[test]
    fn prop_bug_033_replace_rules_matches_fresh_engine(
        initial_rules in prop::collection::vec(rule_spec(), 0..=3),
        mode0 in 0usize..3,
        ops in prop::collection::vec(op_strategy(), 0..=8),
    ) {
        let modes = [PolicyMode::WorkspaceWrite, PolicyMode::ReadOnly, PolicyMode::FullAccess];
        let engine = PolicyEngine::new(ws_root(), modes[mode0], initial_rules.iter().map(build_rule).collect());
        let mut expected_mode = modes[mode0];
        let fresh0 = PolicyEngine::new(ws_root(), engine.active_mode(), engine.rules());
        probe_all(&engine, &fresh0);

        for op in &ops {
            match op {
                Op::Replace(specs) => engine.replace_rules(specs.iter().map(build_rule).collect()),
                Op::AddExact(spec) => {
                    let mut rules = engine.rules();
                    rules.push(build_rule(spec));
                    engine.replace_rules(rules);
                }
                Op::SetMode(m) => {
                    expected_mode = modes[(*m % 3) as usize];
                    engine.set_mode(expected_mode);
                }
            }
            prop_assert_eq!(engine.active_mode(), expected_mode);
            let fresh = PolicyEngine::new(ws_root(), engine.active_mode(), engine.rules());
            prop_assert_eq!(&engine.rules(), &fresh.rules());
            probe_all(&engine, &fresh);
        }
    }
}

// Deterministic companion: a live exact grant is revoked once rules are replaced.
#[test]
fn prop_bug_033_replace_rules_revokes_exact_grant_regression() {
    let root = ws_root();
    let target = root.join("tests/demo.rs");
    let granted = normalize_path(&target).to_string_lossy().replace('\\', "/");
    let engine = PolicyEngine::new(root.clone(), PolicyMode::WorkspaceWrite, vec![rule("fs.write", &granted, Effect::Allow, Scope::User, true)]);
    assert_eq!(engine.check_path("fs.write", &target).effect, Effect::Allow);
    engine.replace_rules(Vec::new());
    let fresh = PolicyEngine::new(root, PolicyMode::WorkspaceWrite, vec![]);
    assert_eq!(engine.check_path("fs.write", &target), fresh.check_path("fs.write", &target));
    assert_eq!(engine.check_path("fs.write", &target).effect, Effect::Ask);
}

// ---------------------------------------------------------------------------
// BUG-032: dangling symlinks and symlinked parents escape the workspace unless
// resolved through read_link. Needs a real filesystem with symlink privileges.
// ---------------------------------------------------------------------------

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-prop-policy-{tag}-{}-{nanos}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[cfg(unix)]
mod symlink_props {
    use super::*;

    fn symlink_dir(target: &Path, link: &Path) -> std::io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }

    // Layout kinds:
    // 0: dangling final symlink `link` -> outside/new.txt (target does not exist)
    // 1: symlinked file `link` -> existing outside file
    // 2: symlinked directory `dlink` -> outside dir; write `dlink/new.txt`
    // 3: chain `chain_a` -> `chain_b` -> outside/new.txt
    // 4: symlink loop `loop_a` <-> `loop_b`
    // 5: in-workspace symlink `inlink` -> `real.txt` (must stay inside)
    fn layout_number() -> impl Strategy<Value = usize> {
        0usize..6
    }

    proptest! {
        #![proptest_config(prop_cfg())]

        #[test]
        fn prop_bug_032_symlink_escape_is_resolved_and_denied(kind in layout_number(), tail in "[a-z0-9_]{1,8}") {
            let base = TempDir::new("symlink");
            let ws = base.path.join("ws");
            let outside = base.path.join("outside");
            std::fs::create_dir_all(&ws).unwrap();
            std::fs::create_dir_all(&outside).unwrap();

            let outside_existing = outside.join("existing.txt");
            std::fs::write(&outside_existing, "outside-seed\n").unwrap();
            let outside_new = outside.join(format!("new-{tail}.txt"));
            let _ = std::fs::remove_file(&outside_new);
            let ws_real = ws.join("real.txt");
            std::fs::write(&ws_real, "inside-seed\n").unwrap();

            let (rel_target, expect_inside) = match kind {
                0 => {
                    symlink_dir(&outside_new, &ws.join("link")).unwrap();
                    ("link".to_string(), false)
                }
                1 => {
                    symlink_dir(&outside_existing, &ws.join("link")).unwrap();
                    ("link".to_string(), false)
                }
                2 => {
                    symlink_dir(&outside, &ws.join("dlink")).unwrap();
                    (format!("dlink/new-{tail}.txt"), false)
                }
                3 => {
                    symlink_dir(&outside_new, &ws.join("chain_b")).unwrap();
                    symlink_dir(Path::new("chain_b"), &ws.join("chain_a")).unwrap();
                    ("chain_a".to_string(), false)
                }
                4 => {
                    symlink_dir(&ws.join("loop_b"), &ws.join("loop_a")).unwrap();
                    symlink_dir(&ws.join("loop_a"), &ws.join("loop_b")).unwrap();
                    ("loop_a".to_string(), false)
                }
                _ => {
                    symlink_dir(&ws_real, &ws.join("inlink")).unwrap();
                    ("inlink".to_string(), true)
                }
            };

            let target_abs = ws.join(&rel_target);
            let normalized = normalize_path(&target_abs);
            let root_norm = normalize_path(&ws);
            let inside = normalized.starts_with(&root_norm);
            prop_assert_eq!(inside, expect_inside, "kind={} normalized={:?} root={:?}", kind, normalized, root_norm);
            if !expect_inside {
                prop_assert_ne!(normalized, root_norm, "a loop/escape must never normalize to the root");
            }

            // Policy: an escape can never be written; inside symlinks stay allowed by policy.
            let ww = PolicyEngine::new(ws.clone(), PolicyMode::WorkspaceWrite, vec![]);
            let write = ww.check_path("fs.write", &target_abs);
            let read = ww.check_path("fs.read", &target_abs);
            if expect_inside {
                prop_assert_eq!(write.effect, Effect::Allow, "{:?}", write);
                prop_assert_eq!(read.effect, Effect::Allow, "{:?}", read);
            } else {
                prop_assert_eq!(write.effect, Effect::Deny, "kind={} {:?}", kind, write);
                prop_assert_eq!(read.effect, Effect::Ask, "kind={} {:?}", kind, read);
            }
            // FullAccess ignores containment, so policy allows the path there;
            // the tool layer enforces symlink refusal separately (tea-tools).
            let fa = PolicyEngine::new(ws.clone(), PolicyMode::FullAccess, vec![]);
            prop_assert_eq!(fa.check_path("fs.write", &target_abs).effect, Effect::Allow);
        }
    }
}

#[cfg(windows)]
mod symlink_windows_props {
    use super::*;

    /// Windows needs SeCreateSymbolicLinkPrivilege (Developer Mode or elevated).
    /// Where symlinks cannot be created the property is skipped with a note.
    #[test]
    fn prop_bug_032_symlink_escape_is_resolved_and_denied_windows() {
        let base = TempDir::new("symlink-win");
        let ws = base.path.join("ws");
        let outside = base.path.join("outside");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let outside_existing = outside.join("existing.txt");
        std::fs::write(&outside_existing, "outside-seed\n").unwrap();
        let outside_new = outside.join("new.txt");
        if std::os::windows::fs::symlink_file(&outside_new, ws.join("link")).is_err() {
            eprintln!("skipping windows symlink property: symlink creation not permitted on this host");
            return;
        }
        let target_abs = ws.join("link");
        let normalized = normalize_path(&target_abs);
        let root_norm = normalize_path(&ws);
        assert!(!normalized.starts_with(&root_norm), "dangling symlink must resolve outside: {normalized:?}");
        let ww = PolicyEngine::new(ws.clone(), PolicyMode::WorkspaceWrite, vec![]);
        assert_eq!(ww.check_path("fs.write", &target_abs).effect, Effect::Deny);
        assert_eq!(ww.check_path("fs.read", &target_abs).effect, Effect::Ask);
    }
}
