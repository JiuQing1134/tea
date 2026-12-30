//! Property & regression tests for verified boundary-layer policy invariants:
//! - INV-B-25: path containment via component-wise `starts_with` on normalized paths
//! - INV-B-26: policy decision precedence and exact-grant semantics
//! - INV-B-27 (policy half): resolve_path / shell_cwd normalization
//!
//! Failure persistence is disabled so no `proptest-regressions/` files are written.

use proptest::prelude::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tea_policy::{glob_match, normalize_path, Effect, PolicyEngine, PolicyMode, Rule, Scope};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-policy-inv-{tag}-{}-{nanos}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

fn rule(action: &str, resource: &str, effect: Effect, scope: Scope, exact: bool) -> Rule {
    Rule { action: action.into(), resource: resource.into(), effect, scope, reason: None, exact }
}

/// Independent reference model of the lexical containment predicate:
/// walking the components, `..` at depth 0 climbs above the root (outside).
fn expected_inside(comps: &[&str]) -> bool {
    let mut depth: i32 = 0;
    for c in comps {
        match *c {
            "" | "." => {}
            ".." => {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
            }
            _ => depth += 1,
        }
    }
    true
}

#[test]
fn inv_b25_component_wise_containment_no_prefix_confusion() {
    let base = TempDir::new("b25-prefix");
    let ws = base.path().join("ws");
    let sibling = base.path().join("ws2");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&sibling).unwrap();
    fs::write(sibling.join("f.txt"), "x").unwrap();
    let engine = PolicyEngine::new(&ws, PolicyMode::WorkspaceWrite, vec![]);
    for p in [sibling.join("f.txt"), sibling.clone()] {
        assert!(!engine.is_inside_workspace(p.to_str().unwrap()), "ws2 must not be inside ws");
        let d = engine.check_path("fs.write", &p);
        assert!(d.is_denied(), "sibling ws2 must not count as inside ws: {d:?}");
        let d = engine.check_path("fs.read", &p);
        assert_eq!(d.effect, Effect::Ask);
    }
    let inside = ws.join("f.txt");
    assert!(engine.is_inside_workspace(inside.to_str().unwrap()));
    assert_eq!(engine.check_path("fs.write", &inside).effect, Effect::Allow);
}

#[test]
fn inv_b25_trailing_separator_and_dot_segments_are_inside() {
    let base = TempDir::new("b25-dots");
    let ws = base.path().join("ws");
    fs::create_dir_all(ws.join("sub")).unwrap();
    let engine = PolicyEngine::new(&ws, PolicyMode::WorkspaceWrite, vec![]);
    for rel in ["a.txt", "./a.txt", "sub/../a.txt", "sub/./b.txt", "sub/../sub/../a.txt"] {
        let target = ws.join(rel);
        assert_eq!(engine.check_path("fs.write", &target).effect, Effect::Allow, "{rel}");
        assert!(normalize_path(&target).starts_with(normalize_path(&ws)), "{rel}");
    }
    // Climbing above the root is outside.
    for rel in ["../a.txt", "sub/../../a.txt", "missing/../../a.txt"] {
        let target = ws.join(rel);
        assert!(engine.check_path("fs.write", &target).is_denied(), "{rel}");
        assert!(!normalize_path(&target).starts_with(normalize_path(&ws)), "{rel}");
    }
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// INV-B-25: `normalize_path` + component-wise `starts_with` classifies a
    /// lexical relative path as inside the workspace iff its clean form never
    /// climbs above the root (checked against an independent reference model).
    #[test]
    fn prop_inv_b25_containment_matches_lexical_model(
        comps in prop::collection::vec(
            prop_oneof![Just("a"), Just("b"), Just("c"), Just("."), Just("..")],
            0..8,
        ),
    ) {
        let base = TempDir::new("b25-prop");
        let ws = base.path().join("ws");
        fs::create_dir_all(&ws).unwrap();
        let engine = PolicyEngine::new(&ws, PolicyMode::WorkspaceWrite, vec![]);
        let rel = if comps.is_empty() { ".".to_string() } else { comps.join("/") };
        let target = ws.join(&rel);
        let expected = expected_inside(&comps);
        prop_assert_eq!(engine.is_inside_workspace(&rel), expected, "rel={}", rel);
        let norm = normalize_path(&target);
        let root_norm = normalize_path(&ws);
        prop_assert_eq!(norm.starts_with(&root_norm), expected, "norm={:?} root={:?}", norm, root_norm);
        let write = engine.check_path("fs.write", &target);
        prop_assert_eq!(write.effect == Effect::Deny, !expected, "{:?}", write);
    }
}

// ---- INV-B-26: precedence / exact grants ---------------------------------

fn action_matches(pattern: &str, action: &str) -> bool {
    if pattern == "*" || pattern == action {
        return true;
    }
    if let Some(prefix) = pattern.strip_suffix(".*") {
        return action == prefix || action.starts_with(&format!("{prefix}."));
    }
    if let Some(prefix) = pattern.strip_suffix('*') {
        return action.starts_with(prefix);
    }
    false
}

/// Reference implementation of `PolicyEngine::check` (non-path generic check)
/// written directly from the documented precedence table (highest priority wins):
/// managed deny 100, managed ask 90, any deny 80, exact allow 72, any ask 70,
/// allow 60, mode default 10. Ties keep the earliest rule (stable sort in
/// `best`); with no matching rule the mode default applies.
fn reference_check(engine: &PolicyEngine, action: &str, resource: &str) -> (Effect, Option<usize>) {
    let mut best: Option<(u8, Effect, Option<usize>)> = None;
    for (i, r) in engine.rules().iter().enumerate() {
        let res_match = if r.exact { r.resource == resource } else { glob_match(&r.resource, resource) };
        if !action_matches(&r.action, action) || !res_match {
            continue;
        }
        let mut prio = match (r.scope, r.effect) {
            (Scope::Managed, Effect::Deny) => 100u8,
            (Scope::Managed, Effect::Ask) => 90,
            (_, Effect::Deny) => 80,
            (_, Effect::Ask) => 70,
            (_, Effect::Allow) => 60,
        };
        if r.exact && r.effect == Effect::Allow {
            prio = prio.max(72);
        }
        if best.as_ref().map(|(p, _, _)| prio > *p).unwrap_or(true) {
            best = Some((prio, r.effect, Some(i)));
        }
    }
    if let Some((_, effect, rule)) = best {
        return (effect, rule);
    }
    let default = match engine.active_mode() {
        PolicyMode::FullAccess => Effect::Allow,
        PolicyMode::ReadOnly => {
            if action.starts_with("fs.read") || action == "tool.read" {
                Effect::Allow
            } else {
                Effect::Deny
            }
        }
        PolicyMode::WorkspaceWrite => {
            if action.starts_with("fs.read") || action.starts_with("fs.write") {
                Effect::Allow
            } else {
                Effect::Ask
            }
        }
    };
    (default, None)
}

fn rule_strategy() -> impl Strategy<Value = Rule> {
    (
        prop_oneof![
            Just("fs.write"),
            Just("fs.read"),
            Just("shell.exec"),
            Just("*"),
            Just("fs.*"),
            Just("tool.*"),
            Just("shell*"),
            Just("other"),
        ],
        prop_oneof![Just("a"), Just("b"), Just("a*"), Just("*"), Just("*b"), Just("a/b"), Just("?b"), Just("x*")],
        prop_oneof![Just(Effect::Allow), Just(Effect::Ask), Just(Effect::Deny)],
        prop_oneof![Just(Scope::Managed), Just(Scope::Project), Just(Scope::User), Just(Scope::Session), Just(Scope::Agent)],
        any::<bool>(),
    )
        .prop_map(|(action, resource, effect, scope, exact)| rule(action, resource, effect, scope, exact))
}

fn request_strategy() -> impl Strategy<Value = (String, String)> {
    (
        prop_oneof![
            Just("fs.write"),
            Just("fs.read"),
            Just("shell.exec"),
            Just("fs.delete"),
            Just("tool.read"),
            Just("other"),
            Just("shell"),
        ],
        prop_oneof![Just("a"), Just("b"), Just("ab"), Just("a/b"), Just("xb"), Just("abc"), Just("a/bc"), Just(""), Just("aa")],
    )
        .prop_map(|(a, r)| (a.to_string(), r.to_string()))
}

fn mode_strategy() -> impl Strategy<Value = PolicyMode> {
    prop_oneof![Just(PolicyMode::ReadOnly), Just(PolicyMode::WorkspaceWrite), Just(PolicyMode::FullAccess)]
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// INV-B-26: `check()` equals the reference precedence model over random
    /// rule sets, effects, scopes, exact flags and requests.
    #[test]
    fn prop_inv_b26_check_matches_precedence_reference(
        mode in mode_strategy(),
        rules in prop::collection::vec(rule_strategy(), 0..6),
        (action, resource) in request_strategy(),
    ) {
        let engine = PolicyEngine::new("/nonexistent/workspace", mode, rules);
        let d = engine.check(&action, &resource);
        let (eff, matched) = reference_check(&engine, &action, &resource);
        prop_assert_eq!(d.effect, eff, "action={} resource={} rules={:?}", action, resource, engine.rules());
        prop_assert_eq!(d.matched_rule, matched, "action={} resource={}", action, resource);
    }

    /// INV-B-26: exact rules never glob — a rule with `exact=true` matches only
    /// its literal resource string, even when the pattern would glob-match.
    #[test]
    fn prop_inv_b26_exact_rules_never_glob(
        pattern in prop_oneof![Just("a*"), Just("*"), Just("*b"), Just("a?c"), Just("a/b")],
        resource in prop::collection::vec(prop_oneof![Just('a'), Just('b'), Just('c'), Just('/'), Just('x')], 1..5)
            .prop_map(|v| v.into_iter().collect::<String>()),
    ) {
        let engine = PolicyEngine::new(
            "/w",
            PolicyMode::WorkspaceWrite,
            vec![rule("fs.write", pattern, Effect::Allow, Scope::User, true)],
        );
        let d = engine.check("fs.write", &resource);
        if pattern == resource {
            prop_assert_eq!(d.effect, Effect::Allow);
            prop_assert_eq!(d.matched_rule, Some(0));
        } else {
            // Falls through to the WorkspaceWrite default Allow for fs.write
            // but must NOT be matched by the exact rule.
            prop_assert_eq!(d.matched_rule, None, "exact rule matched glob resource {}", resource);
        }
        // Sanity: the same pattern as a non-exact rule does glob-match when
        // regex-free glob_match says so.
        let glob = PolicyEngine::new(
            "/w",
            PolicyMode::WorkspaceWrite,
            vec![rule("fs.write", pattern, Effect::Deny, Scope::User, false)],
        );
        let gd = glob.check("fs.write", &resource);
        if glob_match(pattern, &resource) {
            prop_assert_eq!(gd.effect, Effect::Deny);
        } else {
            prop_assert_eq!(gd.matched_rule, None);
        }
    }

    /// INV-B-26: a managed deny rule always wins over every other rule effect.
    #[test]
    fn prop_inv_b26_managed_deny_always_wins(
        other_rules in prop::collection::vec(rule_strategy(), 0..4),
        (action, resource) in request_strategy(),
    ) {
        let mut rules = other_rules;
        rules.push(rule(&action, &resource, Effect::Deny, Scope::Managed, true));
        let engine = PolicyEngine::new("/w", PolicyMode::FullAccess, rules);
        let d = engine.check(&action, &resource);
        prop_assert_eq!(d.effect, Effect::Deny, "managed deny lost: {:?}", d);
    }

    /// INV-B-26: protected-path read/write asks are never rememberable, and
    /// ReadOnly denies every write.
    #[test]
    fn prop_inv_b26_protected_ask_not_rememberable_and_readonly_denies_writes(
        name in prop_oneof![Just(".env"), Just(".env.local"), Just("id_rsa"), Just("key.pem"), Just("x/.git/config"), Just(".ssh/id_ed25519")],
        action in prop_oneof![Just("fs.read"), Just("fs.write")],
    ) {
        let engine = PolicyEngine::new("/w/ws", PolicyMode::WorkspaceWrite, vec![]);
        let d = engine.check_path(action, &Path::new("/w/ws").join(name));
        prop_assert_eq!(d.effect, Effect::Ask, "protected {} {}", action, name);
        prop_assert!(!d.rememberable, "protected ask must not be rememberable ({action} {name})");
        let ro = PolicyEngine::new("/w/ws", PolicyMode::ReadOnly, vec![]);
        let r = ro.check_path("fs.write", &Path::new("/w/ws").join("src/lib.rs"));
        prop_assert_eq!(r.effect, Effect::Deny);
    }
}

// ---- glob_match properties (used by rule matching and tool globs) --------

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_glob_match_identities(
        s in "[a-zA-Z0-9_./-]{0,24}",
    ) {
        prop_assert!(glob_match("*", &s), "* must match everything");
        prop_assert!(glob_match(&s, &s), "a pattern must match itself: {s}");
        prop_assert_eq!(glob_match("x*", &s), s.starts_with('x'));
        prop_assert_eq!(glob_match("*z", &s), s.ends_with('z'));
        prop_assert_eq!(glob_match("?", &s), s.chars().count() == 1);
        prop_assert_eq!(glob_match("a?c", &s), s.chars().count() == 3 && s.starts_with('a') && s.ends_with('c'));
    }

    #[test]
    fn prop_glob_match_never_panics(p in ".*", s in ".*") {
        let _ = glob_match(&p, &s);
    }
}

// ---- INV-B-27 (policy half) ----------------------------------------------

#[test]
fn inv_b27_resolve_path_and_shell_cwd_use_workspace_root() {
    let base = TempDir::new("b27");
    let ws = base.path().join("ws");
    fs::create_dir_all(ws.join("sub")).unwrap();
    let engine = PolicyEngine::new(&ws, PolicyMode::WorkspaceWrite, vec![]);
    // resolve_path joins relative paths onto the root and leaves absolute paths alone.
    assert_eq!(engine.resolve_path("sub/a.txt"), ws.join("sub/a.txt"));
    let abs = base.path().join("outside.txt");
    assert_eq!(engine.resolve_path(abs.to_str().unwrap()), abs);
    // shell_cwd normalizes `.`/`..` and symlinks: `sub/..` is the root -> None.
    assert_eq!(engine.shell_cwd(Some("sub/..")), None);
    assert_eq!(engine.shell_cwd(Some(".")), None);
    assert_eq!(engine.shell_cwd(Some("")), None);
    assert_eq!(engine.shell_cwd(None), None);
    assert_eq!(engine.shell_cwd(Some("sub")), Some(normalize_path(&ws.join("sub"))));
    assert_eq!(engine.shell_cwd(Some("../outside")), Some(normalize_path(&base.path().join("outside"))));
    // shell_resource embeds the normalized cwd only when it differs from root.
    assert_eq!(engine.shell_resource("ls", None), "ls");
    assert_eq!(engine.shell_resource("ls", Some(".")), "ls");
    let res = engine.shell_resource("ls", Some("sub"));
    assert!(res.starts_with("ls (cwd "), "{res}");
    assert!(res.contains("sub"), "{res}");
}
