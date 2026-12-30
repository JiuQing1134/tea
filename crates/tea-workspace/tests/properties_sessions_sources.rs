//! Property tests for tea-workspace session ids / deletion safety, plugin install
//! defaults and scoped source repositories.
//!
//! - BUG-076: session ids are single safe path components; deleting an invalid id,
//!   a traversal, a symlink or anything outside the sessions roots is refused and
//!   touches no file outside the roots.
//! - BUG-035: every install/import path (bundled, local, Claude-format conversion,
//!   external Claude Code plugin) leaves the plugin DISABLED until explicitly enabled,
//!   and reinstalling an enabled plugin resets it to disabled.
//! - BUG-114: the same repository connected for both scopes yields two records whose
//!   catalogs / refreshes / removals never leak into the other scope.

use proptest::prelude::*;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tea_workspace::sessions::{delete_session_in, legacy_sessions_root, sessions_root_in, validate_session_id};
use tea_workspace::{plugins, sources};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

/// Filesystem-heavy properties (a temp tree per case): keep the case count lower.
fn prop_cfg_fs() -> ProptestConfig {
    ProptestConfig { cases: 16, max_shrink_iters: 512, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

fn prop_cfg_fs_slow() -> ProptestConfig {
    ProptestConfig { cases: 10, max_shrink_iters: 512, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

/// RAII temp dir (pid + nanos + atomic counter) so parallel property cases never collide.
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-ws-props-{tag}-{}-{nanos}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn write(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, content).unwrap();
}

// ---------------------------------------------------------------------------
// BUG-076 — session id validation and traversal/symlink-safe deletion
// ---------------------------------------------------------------------------

/// Arbitrary session-id-ish strings: ASCII alnum, path separators, dots, spaces,
/// NUL, newline, Windows drive colon and a non-ASCII char, plus long valid ids.
fn session_id_strategy() -> impl Strategy<Value = String> {
    prop_oneof![
        prop::collection::vec(prop::sample::select(vec!['a', 'Z', '0', '.', '/', '\\', ':', ' ', '_', '-', 'é', '\0', '\n']), 0..=24)
            .prop_map(|v| v.into_iter().collect::<String>()),
        "[A-Za-z0-9._-]{0,300}",
        "[A-Za-z0-9][A-Za-z0-9._-]{0,20}",
    ]
}

/// Mirror of the documented rule: one safe path component ≤ 255 bytes.
fn model_session_id_valid(id: &str) -> bool {
    !id.is_empty() && id.len() <= 255 && !id.starts_with('.') && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-076: `validate_session_id` accepts exactly non-empty ASCII `[A-Za-z0-9._-]`
    /// ids that do not start with `.` and are at most 255 bytes.
    #[test]
    fn prop_bug_076_validate_session_id_matches_the_safe_component_rule(id in session_id_strategy()) {
        let got = validate_session_id(&id);
        let want_valid = model_session_id_valid(&id);
        prop_assert_eq!(got.is_ok(), want_valid, "id {:?} -> {:?}", id, got);
        if !want_valid {
            let err = got.err().unwrap_or_default();
            prop_assert!(err.contains("invalid session id"), "id {:?} error {:?}", id, err);
        }
    }
}

proptest! {
    #![proptest_config(prop_cfg_fs())]

    /// BUG-076: for arbitrary strings as session ids, `delete_session_in` succeeds only
    /// for valid ids pointing at an existing session directory under one of the roots;
    /// invalid/traversal ids return an error and never touch a file outside the roots,
    /// and an existing session outside the roots with an escape-shaped path survives.
    #[test]
    fn prop_bug_076_delete_session_in_never_escapes_the_roots(id in session_id_strategy()) {
        let d = TempDir::new("delete_guard");
        let parent = d.path();
        let ws = parent.join("ws");
        let cfg = parent.join("cfg");
        std::fs::create_dir_all(&ws).unwrap();
        let new_root = sessions_root_in(&cfg, &ws);
        let legacy_root = legacy_sessions_root(&ws);

        // Sentinels: one directory beside the sessions roots reachable via `../` from them,
        // one file above the roots, and a plain sibling session that must never be removed
        // unless it is the requested id.
        write(&parent.join("outside/precious.txt"), "outside-keep");
        write(&parent.join("sentinel.txt"), "parent-keep");
        write(&new_root.join("zz_keep_new/events.jsonl"), "{\"seq\":1}");
        write(&legacy_root.join("zz_keep_legacy/events.jsonl"), "{\"seq\":1}");

        let valid = model_session_id_valid(&id);
        if valid {
            // A valid id addresses a session directory we create under the new root. Windows
            // refuses device names (NUL/COM1/CON) and trailing-dot names as directories; those
            // valid-looking ids simply cannot exist on this filesystem, so skip the case.
            let dir = new_root.join(&id);
            if std::fs::create_dir_all(&dir).is_err()
                || std::fs::write(dir.join("events.jsonl"), "{\"seq\":1,\"type\":\"message/user\",\"data\":{\"content\":\"x\"}}").is_err()
            {
                return Ok(());
            }
        }

        let result = delete_session_in(&new_root, &legacy_root, &id);

        // Nothing outside the sessions roots was touched by any input.
        prop_assert_eq!(std::fs::read_to_string(parent.join("outside/precious.txt")).unwrap(), "outside-keep");
        prop_assert_eq!(std::fs::read_to_string(parent.join("sentinel.txt")).unwrap(), "parent-keep");
        prop_assert!(parent.join("outside").is_dir());
        // The sibling sessions survive unless the generated id named one of them.
        if id != "zz_keep_new" {
            prop_assert!(new_root.join("zz_keep_new/events.jsonl").is_file(), "unrelated new-root session removed for id {:?}", id);
        }
        if id != "zz_keep_legacy" {
            prop_assert!(legacy_root.join("zz_keep_legacy/events.jsonl").is_file(), "unrelated legacy session removed for id {:?}", id);
        }

        if !valid {
            let err = result.expect_err("invalid session id must be rejected");
            prop_assert!(err.contains("invalid session id"), "id {:?}: {}", id, err);
        } else if id == "zz_keep_new" || id == "zz_keep_legacy" {
            prop_assert!(result.is_ok(), "existing sibling session id {:?} must delete: {:?}", id, result);
        } else {
            let deleted = result.expect("valid id of an existing new-root session must delete");
            prop_assert_eq!(deleted, new_root.join(&id));
            prop_assert!(!new_root.join(&id).exists(), "session dir must be removed for {:?}", id);
        }
    }

    /// BUG-076: a valid id present in BOTH roots (new + legacy duplicate) removes both
    /// copies and returns the new-root path; only the target id is removed.
    #[test]
    fn prop_bug_076_delete_session_in_removes_new_and_legacy_duplicate(suffix in "[a-z0-9]{1,10}") {
        let d = TempDir::new("delete_dup");
        let parent = d.path();
        let ws = parent.join("ws");
        let cfg = parent.join("cfg");
        std::fs::create_dir_all(&ws).unwrap();
        let new_root = sessions_root_in(&cfg, &ws);
        let legacy_root = legacy_sessions_root(&ws);
        let id = format!("ses_{suffix}");
        let other = format!("ses_{suffix}_keep");

        write(&new_root.join(&id).join("events.jsonl"), "{\"seq\":1}");
        write(&legacy_root.join(&id).join("events.jsonl"), "{\"seq\":1}");
        write(&new_root.join(&other).join("events.jsonl"), "{\"seq\":1}");
        write(&legacy_root.join("zz_untouched/events.jsonl"), "{\"seq\":1}");

        let deleted = delete_session_in(&new_root, &legacy_root, &id).expect("duplicate id must delete");
        prop_assert_eq!(&deleted, &new_root.join(&id));
        prop_assert!(!new_root.join(&id).exists(), "new-root copy removed");
        prop_assert!(!legacy_root.join(&id).exists(), "stale legacy copy removed too");
        prop_assert!(new_root.join(&other).join("events.jsonl").is_file(), "unrelated session kept");
        prop_assert!(legacy_root.join("zz_untouched/events.jsonl").is_file(), "unrelated legacy session kept");
        // Deleting again reports the session as missing.
        let again = delete_session_in(&new_root, &legacy_root, &id).expect_err("second delete must fail");
        prop_assert!(again.contains("not found"), "{}", again);
    }
}

/// Best-effort directory symlink creation (Windows needs Developer Mode / admin; skip if refused).
fn try_symlink_dir(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(windows)]
    {
        std::os::windows::fs::symlink_dir(target, link).is_ok()
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (target, link);
        false
    }
}

#[test]
fn prop_bug_076_delete_refuses_symlinked_session_dir() {
    // Fixed-shape safety regression generalized across generated link names.
    let mut checked = 0usize;
    for i in 0..3usize {
        let d = TempDir::new("delete_symlink");
        let parent = d.path();
        let ws = parent.join("ws");
        let cfg = parent.join("cfg");
        std::fs::create_dir_all(&ws).unwrap();
        let new_root = sessions_root_in(&cfg, &ws);
        let legacy_root = legacy_sessions_root(&ws);
        let outside = parent.join("outside");
        write(&outside.join("precious.txt"), "precious");
        std::fs::create_dir_all(&new_root).unwrap();
        let id = format!("ses_link_{i}");
        if !try_symlink_dir(&outside, &new_root.join(&id)) {
            // Platform refused to create a symlink (no privilege): nothing to assert.
            continue;
        }
        checked += 1;
        let err = delete_session_in(&new_root, &legacy_root, &id).expect_err("symlinked session dir must be refused");
        assert!(err.contains("symlink"), "{err}");
        assert_eq!(std::fs::read_to_string(outside.join("precious.txt")).unwrap(), "precious", "symlink target content must survive");
        assert!(std::fs::symlink_metadata(new_root.join(&id)).is_ok(), "the link itself is left for manual cleanup");
    }
    eprintln!("symlinked-session check ran for {checked}/3 ids (skipped where symlinks are not permitted)");
}

// ---------------------------------------------------------------------------
// BUG-035 — installed plugins start disabled until explicitly enabled
// ---------------------------------------------------------------------------

fn plugin_name_strategy() -> impl Strategy<Value = String> {
    "[a-z][a-z0-9]{1,8}".prop_map(|s| format!("plug-{s}"))
}

fn local_plugin_manifest(name: &str, hooks: usize, mcp: usize) -> String {
    let events = ["pre_tool", "post_tool", "turn_end"];
    let hook_entries: Vec<Value> = (0..hooks).map(|i| json!({"event": events[i % events.len()], "command": format!("echo hook-{i}")})).collect();
    let mcp_entries: Vec<Value> = (0..mcp).map(|i| json!({"name": format!("srv-{i}"), "command": "echo", "args": ["--stdio"]})).collect();
    serde_json::to_string_pretty(&json!({
        "name": name,
        "version": "0.1.0",
        "description": "property test plugin",
        "author": "props",
        "hooks": hook_entries,
        "mcp": mcp_entries,
    }))
    .unwrap()
}

fn write_skills(plugin_root: &Path, count: usize) {
    for i in 0..count {
        let dir = plugin_root.join("skills").join(format!("s{i}"));
        write(&dir.join("SKILL.md"), &format!("---\nname: s{i}\ndescription: skill {i}\n---\nbody\n"));
    }
}

fn enabled_hooks_from(cfg: &Path, name: &str) -> usize {
    plugins::enabled_plugin_hooks_with_source(cfg).into_iter().filter(|(source, _)| source == name).count()
}

fn enabled_mcp_from(cfg: &Path, name: &str) -> usize {
    plugins::enabled_plugin_mcp_with_source(cfg).into_iter().filter(|(source, _)| source == name).count()
}

/// Assert a freshly installed plugin is visible but inactive, then toggles it and
/// verifies hooks/MCP become active only while enabled.
fn assert_starts_disabled_then_toggles(cfg: &Path, name: &str, hooks: usize, mcp: usize) {
    let listed = plugins::list(Path::new("/nonexistent-ws"), cfg);
    let info = listed.iter().find(|p| p.name == name).unwrap_or_else(|| panic!("installed plugin {name} missing from list: {listed:?}"));
    assert!(!info.enabled, "installed plugin {name} must start disabled");
    assert_eq!(enabled_hooks_from(cfg, name), 0, "hooks of {name} must not be active before enabling");
    assert_eq!(enabled_mcp_from(cfg, name), 0, "MCP entries of {name} must not be active before enabling");

    let enabled = plugins::set_enabled(cfg, name, true).expect("enable installed plugin");
    assert!(enabled.enabled);
    assert_eq!(enabled_hooks_from(cfg, name), hooks, "enabled hooks for {name}");
    assert_eq!(enabled_mcp_from(cfg, name), mcp, "enabled MCP entries for {name}");

    let disabled = plugins::set_enabled(cfg, name, false).expect("disable installed plugin");
    assert!(!disabled.enabled);
    assert_eq!(enabled_hooks_from(cfg, name), 0);
    assert_eq!(enabled_mcp_from(cfg, name), 0);
}

proptest! {
    #![proptest_config(prop_cfg_fs_slow())]

    /// BUG-035: every offline install/import path starts disabled — bundled catalog plugins,
    /// local directories with a native `plugin.json` (hooks + MCP), Claude-format directories
    /// converted on import, and Claude Code external plugins imported via an explicit home —
    /// and hooks/MCP/skills stay inactive until `set_enabled(true)`.
    #[test]
    fn prop_bug_035_every_install_path_starts_disabled(
        variant in 0u8..4,
        name in plugin_name_strategy(),
        hooks in 0usize..=3,
        mcp in 0usize..=3,
        skills in 0usize..=2,
    ) {
        let d = TempDir::new("plugin_disabled");
        let cwd = d.path().join("ws");
        let cfg = d.path().join("cfg");
        std::fs::create_dir_all(&cwd).unwrap();

        match variant {
            0 => {
                // Bundled catalog plugin.
                let bundled = ["debug-kit", "office-kit", "review-kit"][hooks % 3];
                let info = plugins::install(&cwd, &cfg, Some(bundled), None, None).unwrap();
                prop_assert_eq!(info.name.as_str(), bundled);
                prop_assert!(!info.enabled, "bundled install must start disabled");
                prop_assert!(info.skills > 0, "bundled plugin has skills: {:?}", info);
                assert_starts_disabled_then_toggles(&cfg, bundled, 0, 0);
            }
            1 => {
                // Local directory with a native plugin.json.
                let src = d.path().join("local-src");
                write(&src.join("plugin.json"), &local_plugin_manifest(&name, hooks, mcp));
                write_skills(&src, skills);
                let info = plugins::install(&cwd, &cfg, None, Some(src.to_str().unwrap()), None).unwrap();
                prop_assert_eq!(info.name.as_str(), name.as_str());
                prop_assert!(!info.enabled, "local install must start disabled");
                prop_assert_eq!(info.hooks, hooks);
                prop_assert_eq!(info.mcp, mcp);
                prop_assert_eq!(info.skills, skills);
                assert_starts_disabled_then_toggles(&cfg, &name, hooks, mcp);
            }
            2 => {
                // Claude-format directory converted on import.
                let src = d.path().join("claude-src");
                write(
                    &src.join(".claude-plugin/plugin.json"),
                    &serde_json::to_string(&json!({"name": name, "version": "0.2.0", "description": "converted plugin"})).unwrap(),
                );
                write_skills(&src, skills);
                if hooks > 0 {
                    let cmds: Vec<Value> = (0..hooks).map(|i| json!({"type": "command", "command": format!("echo conv-{i}")})).collect();
                    write(&src.join("hooks/hooks.json"), &serde_json::to_string(&json!({"hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": cmds}]}})).unwrap());
                }
                if mcp > 0 {
                    let mut servers = serde_json::Map::new();
                    for i in 0..mcp {
                        servers.insert(format!("srv-{i}"), json!({"command": "echo", "args": ["--stdio"]}));
                    }
                    write(&src.join(".mcp.json"), &serde_json::to_string(&json!({"mcpServers": servers})).unwrap());
                }
                let info = plugins::install(&cwd, &cfg, None, Some(src.to_str().unwrap()), None).unwrap();
                prop_assert_eq!(info.name.as_str(), name.as_str());
                prop_assert!(!info.enabled, "converted import must start disabled");
                if hooks > 0 {
                    prop_assert!(info.hooks > 0, "converted hooks must be recorded: {:?}", info);
                }
                prop_assert_eq!(info.mcp, mcp);
                assert_starts_disabled_then_toggles(&cfg, &name, info.hooks, info.mcp);
            }
            _ => {
                // External Claude Code plugin imported by explicit home dir.
                let home = d.path().join("home");
                let plug = home.join(".claude/plugins/cache/demo-market").join(&name).join("1.0.0");
                write(&plug.join(".claude-plugin/plugin.json"), &serde_json::to_string(&json!({"name": name, "version": "1.0.0", "description": "external"})).unwrap());
                write_skills(&plug, skills);
                if hooks > 0 {
                    let cmds: Vec<Value> = (0..hooks).map(|i| json!({"type": "command", "command": format!("echo ext-{i}")})).collect();
                    write(&plug.join("hooks/hooks.json"), &serde_json::to_string(&json!({"hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": cmds}]}})).unwrap());
                }
                let installed = json!({"version": 2, "plugins": {format!("{name}@demo-market"): [{"installPath": plug.to_string_lossy()}]}});
                write(&home.join(".claude/plugins/installed_plugins.json"), &installed.to_string());
                let info = sources::install_external_plugin(&cfg, &name, &home).expect("import external plugin");
                prop_assert_eq!(info.name.as_str(), name.as_str());
                prop_assert!(!info.enabled, "external import must start disabled");
                assert_starts_disabled_then_toggles(&cfg, &name, info.hooks, info.mcp);
            }
        }
    }

    /// BUG-035: installing over an already enabled plugin replaces it and resets it to
    /// disabled, so executable hooks/MCP are never silently active after a reinstall.
    #[test]
    fn prop_bug_035_reinstall_resets_enabled_to_disabled(name in plugin_name_strategy(), hooks in 1usize..=2, mcp in 1usize..=2) {
        let d = TempDir::new("plugin_reinstall");
        let cwd = d.path().join("ws");
        let cfg = d.path().join("cfg");
        std::fs::create_dir_all(&cwd).unwrap();
        let src = d.path().join("src");
        write(&src.join("plugin.json"), &local_plugin_manifest(&name, hooks, mcp));

        let first = plugins::install(&cwd, &cfg, None, Some(src.to_str().unwrap()), None).unwrap();
        prop_assert!(!first.enabled);
        plugins::set_enabled(&cfg, &name, true).unwrap();
        prop_assert_eq!(enabled_hooks_from(&cfg, &name), hooks);
        prop_assert_eq!(enabled_mcp_from(&cfg, &name), mcp);

        // Reinstall over the enabled plugin: it must come back disabled and inactive.
        let second = plugins::install(&cwd, &cfg, None, Some(src.to_str().unwrap()), None).unwrap();
        prop_assert_eq!(second.name.as_str(), name.as_str());
        prop_assert!(!second.enabled, "reinstall must reset enabled to false");
        prop_assert_eq!(enabled_hooks_from(&cfg, &name), 0, "hooks must be inactive after reinstall");
        prop_assert_eq!(enabled_mcp_from(&cfg, &name), 0, "MCP must be inactive after reinstall");
        let listed = plugins::list(&cwd, &cfg);
        prop_assert_eq!(listed.len(), 1);
        prop_assert!(!listed[0].enabled);
        // And it can be enabled again explicitly.
        let on = plugins::set_enabled(&cfg, &name, true).unwrap();
        prop_assert!(on.enabled);
        prop_assert_eq!(enabled_hooks_from(&cfg, &name), hooks);
    }
}

// ---------------------------------------------------------------------------
// BUG-114 — scoped skills/plugins repository registry
// ---------------------------------------------------------------------------

fn model_normalize_scope(scope: &str) -> Option<&'static str> {
    match scope.trim().to_ascii_lowercase().as_str() {
        "skills" | "skill" => Some("skills"),
        "plugins" | "plugin" => Some("plugins"),
        _ => None,
    }
}

/// Build a local repository with `skills/<name>/SKILL.md` and, when `plugins` is non-empty,
/// a Claude-format marketplace whose plugin dirs carry only a manifest (no nested skills).
fn build_repo(root: &Path, skills: &[String], plugins: &[String]) {
    for s in skills {
        write(&root.join("skills").join(s).join("SKILL.md"), &format!("---\nname: {s}\ndescription: skill {s}\n---\nbody\n"));
    }
    if !plugins.is_empty() {
        let entries: Vec<Value> =
            plugins.iter().map(|p| json!({"name": p, "description": format!("plugin {p}"), "source": format!("./plugins/{p}")})).collect();
        write(
            &root.join(".claude-plugin/marketplace.json"),
            &serde_json::to_string_pretty(&json!({"name": "props-market", "owner": {"name": "Props"}, "plugins": entries})).unwrap(),
        );
        for p in plugins {
            write(
                &root.join("plugins").join(p).join(".claude-plugin/plugin.json"),
                &json!({"name": p, "version": "0.1.0", "description": format!("plugin {p}")}).to_string(),
            );
        }
    }
}

fn unique_names(prefix: &str, words: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for (i, w) in words.iter().enumerate() {
        let name = format!("{prefix}{i}-{w}");
        if !out.contains(&name) {
            out.push(name);
        }
    }
    out
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-114: `normalize_scope` canonicalizes exactly the skills/plugins spellings (any
    /// case, trimmed, singular accepted) and rejects everything else.
    #[test]
    fn prop_bug_114_normalize_scope_matches_canonical_values(raw in "[A-Za-z _-]{0,14}") {
        prop_assert_eq!(sources::normalize_scope(&raw), model_normalize_scope(&raw), "scope {:?}", raw);
    }
}

proptest! {
    #![proptest_config(prop_cfg_fs_slow())]

    /// BUG-114: connecting the same repository once per scope yields two independent records;
    /// each scope's catalog, refresh and removal only ever sees its own records, and the
    /// other scope's record is left intact (legacy ids unique, records carry their scope).
    #[test]
    fn prop_bug_114_scoped_repositories_are_isolated(
        skill_words in prop::collection::vec("[a-z0-9]{1,6}", 0..=2),
        plugin_words in prop::collection::vec("[a-z0-9]{1,6}", 0..=2),
    ) {
        let d = TempDir::new("scopes");
        let repo = d.path().join("repo");
        let cfg = d.path().join("cfg");
        let skills = unique_names("sk", &skill_words);
        let plugins = unique_names("pl", &plugin_words);
        std::fs::create_dir_all(&repo).unwrap();
        build_repo(&repo, &skills, &plugins);
        let path = repo.to_str().unwrap().to_string();

        // Same repository connected once in each scope → two independent records.
        let rec_s = sources::add_source_scoped(&cfg, &path, None, "skills").expect("connect skills scope");
        let rec_p = sources::add_source_scoped(&cfg, &path, None, "plugins").expect("connect plugins scope");
        prop_assert_eq!(rec_s.scope.as_str(), "skills");
        prop_assert_eq!(rec_p.scope.as_str(), "plugins");
        prop_assert_ne!(rec_s.id.as_str(), rec_p.id.as_str(), "ids are unique across scopes");
        // Counts describe only what the record's scope contributes.
        prop_assert_eq!(rec_s.plugins, 0);
        prop_assert_eq!(rec_p.skills, 0);
        prop_assert_eq!(rec_s.skills, skills.len());
        prop_assert_eq!(rec_p.plugins, plugins.len());

        // Reconnecting the same repo in the same scope is rejected; in the other scope allowed.
        prop_assert!(sources::add_source_scoped(&cfg, &path, None, "skills").is_err());
        prop_assert!(sources::add_source_scoped(&cfg, &path, None, "plugins").is_err());
        prop_assert!(sources::add_source_scoped(&cfg, &path, None, "bogus").is_err());

        // Listing per scope returns exactly that scope's record; global ids are unique.
        let listed_s = sources::list_sources_scoped(&cfg, "skills");
        let listed_p = sources::list_sources_scoped(&cfg, "plugins");
        prop_assert_eq!(listed_s.len(), 1);
        prop_assert_eq!(listed_p.len(), 1);
        prop_assert_eq!(listed_s[0].id.as_str(), rec_s.id.as_str());
        prop_assert_eq!(listed_p[0].id.as_str(), rec_p.id.as_str());
        let all = sources::list_sources(&cfg);
        prop_assert_eq!(all.len(), 2);
        let mut ids: Vec<&str> = all.iter().map(|r| r.id.as_str()).collect();
        ids.sort();
        ids.dedup();
        prop_assert_eq!(ids.len(), 2, "record ids must be unique");

        // Catalog isolation: each catalog only uses records from its own scope.
        let cat_s = sources::catalog_skills(&cfg);
        let cat_p = sources::catalog_plugins(&cfg);
        prop_assert!(cat_s.plugins.is_empty(), "skills catalog exposes no plugins");
        prop_assert!(cat_p.skills.is_empty(), "plugins catalog exposes no skills");
        prop_assert_eq!(cat_s.skills.len(), skills.len());
        prop_assert_eq!(cat_p.plugins.len(), plugins.len());
        for s in &cat_s.skills {
            prop_assert_eq!(s.source_id.as_str(), rec_s.id.as_str(), "skills catalog entry from wrong scope");
        }
        for p in &cat_p.plugins {
            prop_assert_eq!(p.source_id.as_str(), rec_p.id.as_str(), "plugins catalog entry from wrong scope");
        }
        // Presets are scope-scoped too.
        prop_assert!(sources::presets_scoped(&cfg, "skills").iter().all(|p| p.scope == "skills"));
        prop_assert!(sources::presets_scoped(&cfg, "plugins").iter().all(|p| p.scope == "plugins"));
        prop_assert!(sources::presets_scoped(&cfg, "bogus").is_empty());

        // Extend the repo and refresh only the plugins record: the skills record is untouched
        // (timestamps/counts) until it is refreshed itself.
        let extra_skill = "sk-extra";
        write(&repo.join("skills").join(extra_skill).join("SKILL.md"), &format!("---\nname: {extra_skill}\ndescription: extra\n---\n"));
        let extra_plugin = "pl-extra";
        let mut all_plugins = plugins.clone();
        all_plugins.push(extra_plugin.to_string());
        build_repo(&repo, &skills, &all_plugins);

        let refreshed_p = sources::refresh_source_scoped(&cfg, "plugins", &rec_p.id).expect("refresh plugins record");
        prop_assert_eq!(refreshed_p.scope.as_str(), "plugins");
        prop_assert_eq!(refreshed_p.skills, 0);
        prop_assert_eq!(refreshed_p.plugins, plugins.len() + 1, "new plugin found on refresh");
        let s_after_p = sources::list_sources_scoped(&cfg, "skills");
        prop_assert_eq!(s_after_p.len(), 1);
        prop_assert_eq!(s_after_p[0].id.as_str(), rec_s.id.as_str());
        prop_assert_eq!(s_after_p[0].updated_at, rec_s.updated_at, "plugins refresh must not touch the skills record");
        prop_assert_eq!(s_after_p[0].skills, skills.len(), "skills counts stay as stored until refreshed");
        prop_assert_eq!(s_after_p[0].plugins, 0);

        // Refresh the skills record: now it sees the added skill, and the plugins record is unchanged.
        let p_before_s = sources::list_sources_scoped(&cfg, "plugins");
        let refreshed_s = sources::refresh_source_scoped(&cfg, "skills", &rec_s.id).expect("refresh skills record");
        prop_assert_eq!(refreshed_s.scope.as_str(), "skills");
        prop_assert_eq!(refreshed_s.plugins, 0);
        prop_assert_eq!(refreshed_s.skills, skills.len() + 1, "new skill found on refresh");
        let p_after_s = sources::list_sources_scoped(&cfg, "plugins");
        prop_assert_eq!(p_after_s[0].updated_at, p_before_s[0].updated_at, "skills refresh must not touch the plugins record");
        prop_assert_eq!(p_after_s[0].plugins, plugins.len() + 1);
        prop_assert_eq!(sources::catalog_skills(&cfg).skills.len(), skills.len() + 1);
        prop_assert_eq!(sources::catalog_plugins(&cfg).plugins.len(), plugins.len() + 1);

        // Removing in the wrong scope is rejected and changes nothing.
        prop_assert!(sources::remove_source_scoped(&cfg, "skills", &rec_p.id).is_err());
        prop_assert_eq!(sources::list_sources_scoped(&cfg, "plugins").len(), 1);
        prop_assert_eq!(sources::list_sources_scoped(&cfg, "skills").len(), 1);

        // Removing the plugins record leaves the skills record, its catalog and the repo intact.
        sources::remove_source_scoped(&cfg, "plugins", &rec_p.id).expect("remove plugins record");
        prop_assert!(sources::list_sources_scoped(&cfg, "plugins").is_empty());
        prop_assert!(sources::catalog_plugins(&cfg).plugins.is_empty());
        prop_assert_eq!(sources::list_sources_scoped(&cfg, "skills").len(), 1);
        prop_assert_eq!(sources::catalog_skills(&cfg).skills.len(), skills.len() + 1);
        prop_assert!(repo.join("skills").join(extra_skill).join("SKILL.md").is_file(), "local folder is never deleted");
        prop_assert!(repo.join(".claude-plugin/marketplace.json").is_file());

        // Removing the skills record empties everything; the local folder still exists.
        sources::remove_source_scoped(&cfg, "skills", &rec_s.id).expect("remove skills record");
        prop_assert!(sources::list_sources(&cfg).is_empty());
        prop_assert!(sources::catalog_skills(&cfg).skills.is_empty());
        prop_assert!(sources::catalog(&cfg).plugins.is_empty());
        prop_assert!(repo.join("skills").join(extra_skill).join("SKILL.md").is_file());

        // The registry itself records each written scope explicitly.
        let raw: Value = serde_json::from_str(&std::fs::read_to_string(cfg.join("sources_config.json")).unwrap()).unwrap();
        prop_assert!(raw["sources"].as_array().map(|a| a.is_empty()).unwrap_or(false), "registry empty after both removals: {}", raw);
    }
}
