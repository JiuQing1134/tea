//! Property tests for configuration normalization, migration, atomic private
//! writes and corruption safety (BUG-048, BUG-055, BUG-056, BUG-075).
//!
//! All filesystem properties use a per-case RAII temp dir and never mutate the
//! process environment (explicit `*_in` / dir APIs only). Fixed regression
//! examples remain in `src/lib.rs`.

use proptest::prelude::*;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tea_config::{
    add_grant, allow_workspace, approvals_path, delete_mcp_server, get_mcp_server, legacy_approvals_path, legacy_config_dir_from, legacy_user_config_path,
    load_effective_in, load_grants, load_grants_checked, load_user_config, load_user_mcp_config, migrate_file_if_missing, migrate_legacy_config_dir,
    normalize_reasoning_effort, resolve_config_dir, revoke_workspace, set_mcp_server_enabled, upsert_mcp_server, user_config_path, user_mcp_config_path,
    write_private_atomic, FileConfig, GrantRecord, HookConfig, McpServerEntry, PermissionRuleConfig, VerifyConfig,
};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

fn io_cfg() -> ProptestConfig {
    ProptestConfig { cases: 24, max_shrink_iters: 2_048, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-config-props-{tag}-{}-{nanos}-{n}", std::process::id()));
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

// ---------------------------------------------------------------------------
// BUG-048: reasoning-effort normalization
// ---------------------------------------------------------------------------

/// Independent reference for the documented `normalize_reasoning_effort` rule.
fn normalize_reference(raw: &str) -> Result<Option<String>, ()> {
    let level = raw.trim().to_ascii_lowercase();
    if matches!(level.as_str(), "" | "default" | "auto") {
        return Ok(None);
    }
    if level == "none" {
        return Ok(Some("off".to_string()));
    }
    let bytes = level.as_bytes();
    let safe = (1..=32).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-' || *b == b'_');
    if safe {
        Ok(Some(level))
    } else {
        Err(())
    }
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-048: over arbitrary strings (whitespace, newlines, flags, unicode,
    /// over-length): Ok(None) for empty/default/auto; "none" -> "off"; safe
    /// lowercase tokens of 1..=32 chars accepted; everything else rejected with
    /// a message quoting the input. Accepted results are canonical fixed points.
    #[test]
    fn prop_bug_048_normalize_reasoning_effort_matches_rules(raw in any::<String>()) {
        let expected = normalize_reference(&raw);
        let got = normalize_reasoning_effort(&raw);
        match (&expected, &got) {
            (Ok(want), Ok(actual)) => {
                prop_assert_eq!(actual, want, "raw={:?}", raw);
                if let Some(level) = actual {
                    prop_assert!(level.len() <= 32);
                    prop_assert!(level.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_'));
                    prop_assert!(level.as_bytes()[0].is_ascii_lowercase());
                    // Normalization is idempotent on accepted values.
                    let again = normalize_reasoning_effort(level).unwrap();
                    prop_assert_eq!(again.as_deref(), Some(level.as_str()));
                }
            }
            (Err(()), Ok(actual)) => prop_assert!(false, "raw={:?} must be rejected, got Ok({:?})", raw, actual),
            (Ok(_), Err(err)) => prop_assert!(false, "raw={:?} must be accepted, got Err({:?})", raw, err),
            (Err(()), Err(err)) => {
                prop_assert!(err.contains(&raw), "error must quote the raw input: {:?} for raw {:?}", err, raw);
                prop_assert!(err.contains("invalid reasoning effort"));
            }
        }
    }

    /// BUG-048: the standard effort vocabulary round-trips case-insensitively
    /// with surrounding whitespace, and `none` is an alias for `off`.
    #[test]
    fn prop_bug_048_standard_levels_and_case_insensitive_normalization(
        level in prop::sample::select(vec!["off", "minimal", "low", "medium", "high", "xhigh", "max", "ultra", "ultrahigh", "very_high", "tier2"]),
        upper in any::<bool>(),
        pad in "[ \t\r\n]{0,4}",
    ) {
        let text = if upper { level.to_ascii_uppercase() } else { level.to_string() };
        let raw = format!("{pad}{text}{pad}");
        let got = normalize_reasoning_effort(&raw).unwrap();
        if matches!(level, "off" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra" | "ultrahigh") {
            prop_assert_eq!(got.as_deref(), Some(level));
        } else {
            let lower = level.to_ascii_lowercase();
            prop_assert_eq!(got.as_deref(), Some(lower.as_str()));
        }
        let none = normalize_reasoning_effort("none").unwrap();
        let none_padded = normalize_reasoning_effort(" NONE ").unwrap();
        let default_padded = normalize_reasoning_effort(" Default ").unwrap();
        let auto = normalize_reasoning_effort("AUTO").unwrap();
        prop_assert_eq!(none.as_deref(), Some("off"));
        prop_assert_eq!(none_padded.as_deref(), Some("off"));
        prop_assert_eq!(default_padded, None);
        prop_assert_eq!(auto, None);
    }
}

// ---------------------------------------------------------------------------
// BUG-075: config dir resolution, legacy layouts and lossless legacy migration
// ---------------------------------------------------------------------------

fn dir_pool() -> impl Strategy<Value = Option<String>> {
    prop::option::of(prop::sample::select(vec!["", "   ", "\t ", "/custom/cfg", "rel/cfg", "C:/x y/z", "/home/u/.tea"]).prop_map(String::from))
}

fn nonempty(v: Option<&str>) -> Option<&str> {
    v.map(str::trim).filter(|s| !s.is_empty())
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-075: config dir resolution precedence is TEA_CONFIG_DIR override
    /// (verbatim) > $TEA_HOME/.tea > $HOME/.tea > `.tea`; blank values are
    /// ignored at every level.
    #[test]
    fn prop_bug_075_resolve_config_dir_precedence(over in dir_pool(), tea_home in dir_pool(), home in dir_pool()) {
        let expected = if nonempty(over.as_deref()).is_some() {
            PathBuf::from(over.clone().unwrap())
        } else if let Some(h) = nonempty(tea_home.as_deref()) {
            PathBuf::from(h).join(".tea")
        } else if let Some(h) = nonempty(home.as_deref()) {
            PathBuf::from(h).join(".tea")
        } else {
            PathBuf::from(".tea")
        };
        let got = resolve_config_dir(over.as_deref(), tea_home.as_deref(), home.as_deref());
        prop_assert_eq!(&got, &expected);
        prop_assert!(!got.as_os_str().is_empty(), "resolved config dir must never be empty");
        if nonempty(over.as_deref()).is_some() {
            let got_text = got.as_os_str().to_string_lossy().into_owned();
            prop_assert_eq!(got_text.as_str(), over.as_deref().unwrap());
        } else {
            prop_assert!(got.ends_with(".tea"), "non-override dirs live under .tea: {:?}", got);
        }
    }

    /// BUG-075: legacy config dir matches the old platform layouts: Windows
    /// `%APPDATA%/tea` first; otherwise `$XDG_CONFIG_HOME/tea`, else
    /// `~/.config/tea`; APPDATA is ignored on non-Windows.
    #[test]
    fn prop_bug_075_legacy_config_dir_platform_layouts(appdata in dir_pool(), xdg in dir_pool(), home in dir_pool(), windows in any::<bool>()) {
        let expected = if windows && nonempty(appdata.as_deref()).is_some() {
            Some(PathBuf::from(nonempty(appdata.as_deref()).unwrap()).join("tea"))
        } else if nonempty(xdg.as_deref()).is_some() {
            Some(PathBuf::from(nonempty(xdg.as_deref()).unwrap()).join("tea"))
        } else {
            nonempty(home.as_deref()).map(|h| PathBuf::from(h).join(".config").join("tea"))
        };
        let got = legacy_config_dir_from(appdata.as_deref(), xdg.as_deref(), home.as_deref(), windows);
        prop_assert_eq!(&got, &expected);
        if !windows && nonempty(xdg.as_deref()).is_none() && nonempty(home.as_deref()).is_none() {
            prop_assert_eq!(got, None, "APPDATA must be ignored outside Windows");
        }
    }
}

const TREE_PATHS: &[&str] =
    &["config.toml", "mcp_config.toml", "providers.json", "plugins/p1/a.json", "plugins/p2.json", "sub/x/y.txt", "grants/approvals.toml"];

fn tree_entries() -> impl Strategy<Value = BTreeMap<usize, String>> {
    prop::collection::vec((0usize..TREE_PATHS.len(), "[a-z0-9_-]{0,10}"), 0..=5).prop_map(|entries| entries.into_iter().collect())
}

fn write_tree(root: &Path, entries: &BTreeMap<usize, String>) {
    std::fs::create_dir_all(root).unwrap();
    for (idx, content) in entries {
        let path = root.join(TREE_PATHS[*idx]);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, content).unwrap();
    }
}

proptest! {
    #![proptest_config(io_cfg())]

    /// BUG-075: migrating the legacy config tree copies every missing entry
    /// (recursively), never overwrites an existing entry in the new root, never
    /// deletes or modifies anything in the legacy tree, and is idempotent.
    #[test]
    fn prop_bug_075_legacy_tree_migration_copies_only_missing(
        legacy in tree_entries(),
        new in tree_entries(),
    ) {
        let tmp = TempDir::new("tree");
        let legacy_dir = tmp.path().join("legacy");
        let new_dir = tmp.path().join("new").join(".tea");
        write_tree(&legacy_dir, &legacy);
        write_tree(&new_dir, &new);

        migrate_legacy_config_dir(&new_dir, &legacy_dir);

        let mut union: BTreeMap<usize, String> = legacy.clone();
        for (idx, content) in &new {
            union.insert(*idx, content.clone());
        }
        for (idx, expected) in &union {
            let got = std::fs::read_to_string(new_dir.join(TREE_PATHS[*idx])).unwrap_or_else(|e| panic!("missing migrated {}: {e}", TREE_PATHS[*idx]));
            prop_assert_eq!(&got, expected, "entry {}", TREE_PATHS[*idx]);
        }
        // Legacy tree is untouched (kept for rollback / other tools).
        for (idx, content) in &legacy {
            prop_assert_eq!(std::fs::read_to_string(legacy_dir.join(TREE_PATHS[*idx])).unwrap(), content.clone());
        }
        // Second run is a no-op.
        migrate_legacy_config_dir(&new_dir, &legacy_dir);
        for (idx, expected) in &union {
            prop_assert_eq!(std::fs::read_to_string(new_dir.join(TREE_PATHS[*idx])).unwrap(), expected.clone());
        }
        // Same directory (or missing legacy dir) never changes anything.
        let before = std::fs::read_to_string(new_dir.join(TREE_PATHS[0])).ok();
        migrate_legacy_config_dir(&new_dir, &new_dir);
        prop_assert_eq!(std::fs::read_to_string(new_dir.join(TREE_PATHS[0])).ok(), before);
        let missing_new = tmp.path().join("fresh");
        migrate_legacy_config_dir(&missing_new, &tmp.path().join("does-not-exist"));
        prop_assert!(!missing_new.exists(), "missing legacy dir must not create the new dir");
    }

    /// BUG-075: `migrate_file_if_missing` copies the legacy bytes atomically
    /// only when the new path is absent; an existing new file always wins and
    /// the legacy file is never modified or removed.
    #[test]
    fn prop_bug_075_migrate_file_if_missing_new_wins(
        old in prop::collection::vec(any::<u8>(), 0..48),
        new_existing in prop::option::of(prop::collection::vec(any::<u8>(), 0..48)),
    ) {
        let tmp = TempDir::new("migfile");
        let old_path = tmp.path().join("old.bin");
        let new_path = tmp.path().join("new.bin");
        std::fs::write(&old_path, &old).unwrap();
        if let Some(bytes) = &new_existing {
            std::fs::write(&new_path, bytes).unwrap();
        }
        let migrated = migrate_file_if_missing(&new_path, &old_path);
        prop_assert_eq!(migrated, new_existing.is_none());
        prop_assert_eq!(std::fs::read(&new_path).unwrap(), new_existing.clone().unwrap_or_else(|| old.clone()));
        prop_assert_eq!(std::fs::read(&old_path).unwrap(), old);
        // Calling again is a no-op.
        prop_assert!(!migrate_file_if_missing(&new_path, &old_path));
        // Missing legacy file: nothing is created.
        let ghost = migrate_file_if_missing(&tmp.path().join("ghost.bin"), &tmp.path().join("no-legacy.bin"));
        prop_assert!(!ghost);
        prop_assert!(!tmp.path().join("ghost.bin").exists());
    }

    /// BUG-075: when both the legacy and the new config file exist the new
    /// file wins; when only the legacy file exists its values load and it is
    /// copied (not moved) to the new name.
    #[test]
    fn prop_bug_075_new_config_file_wins_duplicates(
        legacy_model in "[a-z0-9-]{1,10}",
        new_model in "[a-z0-9-]{1,10}",
        has_new in any::<bool>(),
        has_legacy in any::<bool>(),
    ) {
        let tmp = TempDir::new("dupe");
        let cfg_dir = tmp.path().join("cfg");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        let legacy_text = format!("model = \"legacy-{legacy_model}\"\n");
        let new_text = format!("model = \"new-{new_model}\"\n");
        if has_legacy {
            std::fs::write(legacy_user_config_path(&cfg_dir), &legacy_text).unwrap();
        }
        if has_new {
            std::fs::write(user_config_path(&cfg_dir), &new_text).unwrap();
        }
        let (cfg, warnings) = load_user_config(&cfg_dir);
        prop_assert!(warnings.is_empty(), "valid configs must not warn: {:?}", warnings);
        let expected = match (has_new, has_legacy) {
            (true, _) => Some(format!("new-{new_model}")),
            (false, true) => Some(format!("legacy-{legacy_model}")),
            (false, false) => None,
        };
        prop_assert_eq!(cfg.model, expected.clone());
        let eff = load_effective_in(&ws, &cfg_dir);
        prop_assert_eq!(eff.config.model, expected);
        prop_assert!(!eff.trusted);
        if has_legacy {
            prop_assert_eq!(std::fs::read_to_string(legacy_user_config_path(&cfg_dir)).unwrap(), legacy_text.clone(), "legacy file always kept");
        }
        if has_legacy || has_new {
            prop_assert!(user_config_path(&cfg_dir).is_file(), "new-named config exists after load");
        } else {
            prop_assert!(!user_config_path(&cfg_dir).exists());
        }
        if has_new {
            prop_assert_eq!(std::fs::read_to_string(user_config_path(&cfg_dir)).unwrap(), new_text);
        } else if has_legacy {
            prop_assert_eq!(std::fs::read_to_string(user_config_path(&cfg_dir)).unwrap(), legacy_text, "lossless copy");
        }
    }
}

// ---------------------------------------------------------------------------
// BUG-055: atomic, owner-private, complete writes; concurrent writers never
// leave a torn file
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(io_cfg())]

    /// BUG-055: `write_private_atomic` creates missing parents, replaces the
    /// file completely (no stale tail), leaves no temp file behind, overwrites
    /// atomically on repeat, and is owner-only (`0600`) on Unix.
    #[test]
    fn prop_bug_055_write_private_atomic_is_complete_and_private(
        payload in prop::collection::vec(any::<u8>(), 0..300),
        prior in prop::option::of(prop::collection::vec(any::<u8>(), 0..200)),
        nested in any::<bool>(),
    ) {
        let tmp = TempDir::new("atomic");
        let dir = if nested { tmp.path().join("a").join("b") } else { tmp.path().to_path_buf() };
        let path = dir.join("state.bin");
        if let Some(old) = &prior {
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(&path, old).unwrap();
        }
        write_private_atomic(&path, &payload).unwrap();
        prop_assert_eq!(std::fs::read(&path).unwrap(), payload.clone());
        let leftovers: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != "state.bin")
            .collect();
        prop_assert!(leftovers.is_empty(), "temp files must be removed: {:?}", leftovers);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            prop_assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600, "private file mode required");
        }
        // Second write with a different payload replaces the content completely.
        let mut payload2 = payload.clone();
        payload2.extend_from_slice(b"-tail-marker\x00\xff");
        write_private_atomic(&path, &payload2).unwrap();
        prop_assert_eq!(std::fs::read(&path).unwrap(), payload2);
    }

    /// BUG-055: with concurrent writers racing on one path, readers only ever
    /// observe one of the complete payloads (never a partial/empty file), and
    /// the final file is a complete payload.
    #[test]
    fn prop_bug_055_concurrent_writers_never_tear(seeds in prop::collection::vec(any::<u8>(), 3..=3)) {
        let tmp = TempDir::new("race");
        let path = tmp.path().join("grants.json");
        let payloads: Vec<Vec<u8>> = seeds
            .iter()
            .enumerate()
            .map(|(i, seed)| {
                let mut v = vec![b'A' + i as u8; 1024];
                v[0] = *seed;
                v[1023] = 0xFF;
                v
            })
            .collect();
        write_private_atomic(&path, &payloads[0]).unwrap();
        let remaining = std::sync::Arc::new(AtomicUsize::new(2));
        let mut handles = Vec::new();
        for payload in &payloads[1..3] {
            let payload = payload.clone();
            let p = path.clone();
            let rem = remaining.clone();
            handles.push(std::thread::spawn(move || {
                for _ in 0..6 {
                    for attempt in 0..50 {
                        if write_private_atomic(&p, &payload).is_ok() {
                            break;
                        }
                        if attempt == 49 {
                            panic!("write_private_atomic kept failing under contention");
                        }
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                }
                rem.fetch_sub(1, Ordering::SeqCst);
            }));
        }
        let mut reads = 0usize;
        let mut consecutive_errors = 0usize;
        while remaining.load(Ordering::SeqCst) > 0 || reads < 4 {
            match std::fs::read(&path) {
                Ok(bytes) => {
                    consecutive_errors = 0;
                    prop_assert!(payloads.iter().any(|p| p == &bytes), "torn read observed (len={})", bytes.len());
                    reads += 1;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    consecutive_errors += 1;
                    prop_assert!(consecutive_errors < 200, "persistent read error: {e}");
                }
            }
            if remaining.load(Ordering::SeqCst) == 0 && reads >= 4 {
                break;
            }
            std::thread::yield_now();
        }
        for h in handles {
            h.join().unwrap();
        }
        let last = std::fs::read(&path).unwrap();
        prop_assert!(payloads.iter().any(|p| p == &last), "final file must be a complete payload");
        let leftovers: Vec<String> = std::fs::read_dir(tmp.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != "grants.json")
            .collect();
        prop_assert!(leftovers.is_empty(), "no temp files may remain after racing writers: {:?}", leftovers);
    }
}

// ---------------------------------------------------------------------------
// BUG-056: corrupt config files are never migrated or silently overwritten;
// valid legacy config migrates losslessly
// ---------------------------------------------------------------------------

fn corrupt_bytes() -> impl Strategy<Value = Vec<u8>> {
    prop_oneof![
        Just(b"not = [valid toml".to_vec()),
        "[a-z][a-z ]{0,19}".prop_map(|s| s.into_bytes()),
        "[ -~]{0,16}".prop_map(|s| format!("{s}\n[[[ broken").into_bytes()),
        prop::collection::vec(any::<u8>(), 0..12).prop_map(|mut r| {
            r.insert(0, 0xFF);
            r
        }),
        Just(b"grants = 1\n[broken".to_vec()),
    ]
}

fn grant_for(ws: &Path) -> GrantRecord {
    GrantRecord {
        workspace: ws.display().to_string(),
        action: "fs.write".into(),
        resource: ws.join("a.txt").display().to_string(),
        tool: "write".into(),
        created_at: "unix:1".into(),
        expires_at: None,
    }
}

proptest! {
    #![proptest_config(io_cfg())]

    /// BUG-056: arbitrary corrupt bytes in any legacy or current config file
    /// are reported/refused, never migrated, never overwritten by a mutation,
    /// and never silently replaced by a fresh defaults file.
    #[test]
    fn prop_bug_056_corrupt_config_is_never_migrated_or_overwritten(
        target in 0u8..5,
        bytes in corrupt_bytes(),
    ) {
        let tmp = TempDir::new("corrupt");
        let cfg_dir = tmp.path().join("cfg");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        let path = match target {
            0 => legacy_user_config_path(&cfg_dir),
            1 => user_config_path(&cfg_dir),
            2 => legacy_approvals_path(&cfg_dir),
            3 => approvals_path(&cfg_dir),
            _ => user_mcp_config_path(&cfg_dir),
        };
        std::fs::write(&path, &bytes).unwrap();
        let snapshot = std::fs::read(&path).unwrap();

        match target {
            0 | 1 => {
                // Read path: warning only, defaults returned, corrupt file kept.
                let (cfg, warnings) = load_user_config(&cfg_dir);
                prop_assert!(warnings.iter().any(|w| w.contains("invalid config")), "expected invalid-config warning: {:?}", warnings);
                prop_assert_eq!(cfg.model, None);
                prop_assert!(cfg.trusted_workspaces.is_empty());
                // Mutations refuse to proceed and do not replace the bytes.
                prop_assert!(allow_workspace(&ws, &cfg_dir).is_err(), "allow_workspace must refuse a corrupt config");
                prop_assert!(revoke_workspace(&ws, &cfg_dir).is_err(), "revoke_workspace must refuse a corrupt config");
                if target == 0 {
                    prop_assert!(!user_config_path(&cfg_dir).exists(), "corrupt legacy config must not be copied to the new name");
                }
            }
            2 | 3 => {
                prop_assert!(load_grants_checked(&cfg_dir).is_err(), "corrupt approvals must error for checked readers");
                prop_assert!(load_grants(&cfg_dir).is_empty(), "lenient reader degrades to no grants");
                prop_assert!(add_grant(&cfg_dir, &grant_for(&ws)).is_err(), "grant mutation must refuse a corrupt file");
                prop_assert!(load_user_mcp_config(&cfg_dir).is_ok(), "mcp config unaffected");
                if target == 2 {
                    prop_assert!(!approvals_path(&cfg_dir).exists(), "corrupt legacy approvals must not be copied to the new name");
                }
            }
            _ => {
                prop_assert!(load_user_mcp_config(&cfg_dir).is_err());
                let entry = McpServerEntry { name: "srv".into(), command: "mcp-srv".into(), ..McpServerEntry::default() };
                prop_assert!(upsert_mcp_server(&cfg_dir, &entry).is_err(), "mcp mutation must refuse a corrupt file");
                prop_assert!(delete_mcp_server(&cfg_dir, "srv").is_err());
                prop_assert!(set_mcp_server_enabled(&cfg_dir, "srv", false).is_err());
                // Effective load ignores the corrupt MCP file with a warning.
                let eff = load_effective_in(&ws, &cfg_dir);
                prop_assert!(eff.mcp_servers().is_empty());
                prop_assert!(eff.warnings.iter().any(|w| w.contains("invalid config")), "{:?}", eff.warnings);
            }
        }
        prop_assert_eq!(std::fs::read(&path).unwrap(), snapshot, "corrupt bytes must be preserved verbatim");
    }
}

fn file_config_strategy() -> impl Strategy<Value = FileConfig> {
    (
        prop::option::of("[a-z0-9-]{1,10}"),
        prop::option::of(prop::sample::select(vec!["read-only", "workspace-write", "full-access"]).prop_map(String::from)),
        prop::option::of(1u64..100_000),
        prop::collection::vec("[a-z]{2,6} [a-z]{2,6}", 0..3),
        prop::collection::vec("[a-z]{2,6} [a-z]{2,6}", 0..2),
        prop::collection::vec(("[a-z_.]{1,10}", "[a-z*]{1,8}", prop::sample::select(vec!["allow", "ask", "deny"]).prop_map(String::from)), 0..3),
    )
        .prop_map(|(model, mode, cw, verify_cmds, hook_cmds, rules)| {
            let verify = if verify_cmds.is_empty() { None } else { Some(VerifyConfig { commands: verify_cmds }) };
            let hooks = hook_cmds
                .into_iter()
                .enumerate()
                .map(|(i, command)| HookConfig {
                    event: if i.is_multiple_of(2) { "pre_tool".into() } else { "turn_end".into() },
                    command,
                    timeout_ms: if i == 0 { Some(3000) } else { None },
                    matcher: None,
                })
                .collect();
            let permissions =
                rules.into_iter().map(|(action, resource, effect)| PermissionRuleConfig { action, resource, effect, reason: None, exact: false }).collect();
            FileConfig { model, policy_mode: mode, context_window: cw, verify, hooks, permissions, ..FileConfig::default() }
        })
}

proptest! {
    #![proptest_config(io_cfg())]

    /// BUG-056: a valid legacy `config.toml` loads losslessly, is copied
    /// (not moved) to the new `tea_config.toml`, and both files parse to the
    /// identical configuration.
    #[test]
    fn prop_bug_056_valid_legacy_config_migrates_losslessly(cfg in file_config_strategy()) {
        let tmp = TempDir::new("legacy_ok");
        let cfg_dir = tmp.path().join("cfg");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        let legacy_text = toml::to_string(&cfg).expect("serialize FileConfig");
        let legacy_path = legacy_user_config_path(&cfg_dir);
        std::fs::write(&legacy_path, &legacy_text).unwrap();

        let (loaded, warnings) = load_user_config(&cfg_dir);
        prop_assert!(warnings.is_empty(), "valid legacy config must load without warnings: {:?}", warnings);
        prop_assert_eq!(&loaded, &cfg);
        let new_path = user_config_path(&cfg_dir);
        prop_assert!(new_path.is_file(), "legacy config must be copied to the new name");
        prop_assert_eq!(std::fs::read_to_string(&new_path).unwrap(), legacy_text.clone(), "migration must be a lossless byte copy");
        prop_assert_eq!(std::fs::read_to_string(&legacy_path).unwrap(), legacy_text.clone(), "legacy file must be kept untouched");
        // Re-loading now reads the new file to the same configuration.
        let (loaded_new, warnings_new) = load_user_config(&cfg_dir);
        prop_assert!(warnings_new.is_empty());
        prop_assert_eq!(&loaded_new, &cfg);
        let eff = load_effective_in(&ws, &cfg_dir);
        prop_assert_eq!(&eff.config, &cfg);
        prop_assert_eq!(eff.user_config_path, new_path);
    }

    /// BUG-056: MCP CRUD round-trips arbitrary valid server sets, preserving
    /// every unrelated server and its order across upsert / disable / delete.
    #[test]
    fn prop_bug_056_mcp_crud_preserves_unrelated_servers(
        servers in prop::collection::vec(
            (
                prop::sample::select(vec!["alpha", "beta", "gamma", "delta", "omega"]).prop_map(String::from),
                "[a-z0-9_-]{1,12}",
                prop::sample::select(vec!["--stdio", "--port=1"]).prop_map(String::from),
            ),
            1..=4,
        ),
    ) {
        let tmp = TempDir::new("mcp_crud");
        let cfg_dir = tmp.path().join("cfg");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        // Dedupe by name (last wins) so every upsert is valid.
        let mut unique: Vec<(String, String, String)> = Vec::new();
        for (name, cmd, arg) in servers {
            unique.retain(|(n, _, _)| n != &name);
            unique.push((name, cmd, arg));
        }
        for (name, cmd, arg) in &unique {
            let entry = McpServerEntry { name: name.clone(), command: cmd.clone(), args: vec![arg.clone()], ..McpServerEntry::default() };
            let saved = upsert_mcp_server(&cfg_dir, &entry).expect("valid server must upsert");
            let got = saved.servers.iter().find(|s| s.name == *name).cloned().expect("upserted server present");
            prop_assert_eq!(got.command, cmd.clone());
            prop_assert!(got.enabled);
        }
        let loaded = load_user_mcp_config(&cfg_dir).unwrap();
        let names: Vec<String> = loaded.servers.iter().map(|s| s.name.clone()).collect();
        let want: Vec<String> = unique.iter().map(|(n, _, _)| n.clone()).collect();
        prop_assert_eq!(&names, &want, "upsert preserves insertion order");
        prop_assert_eq!(get_mcp_server(&cfg_dir, &unique[0].0).unwrap().map(|s| s.name), Some(unique[0].0.clone()));

        let target = unique[0].0.clone();
        let toggled = set_mcp_server_enabled(&cfg_dir, &target, false).unwrap();
        let after_toggle = load_user_mcp_config(&cfg_dir).unwrap();
        prop_assert_eq!(toggled, after_toggle.clone());
        let t = after_toggle.servers.iter().find(|s| s.name == target).unwrap();
        prop_assert!(!t.enabled);
        for (name, cmd, _) in &unique[1..] {
            let s = after_toggle.servers.iter().find(|s| s.name == *name).unwrap();
            prop_assert_eq!(&s.command, cmd);
            prop_assert!(s.enabled);
        }

        let after_delete = delete_mcp_server(&cfg_dir, &target).unwrap();
        prop_assert_eq!(after_delete.servers.len(), unique.len() - 1);
        prop_assert!(after_delete.servers.iter().all(|s| s.name != target));
        prop_assert!(delete_mcp_server(&cfg_dir, &target).is_err(), "deleting a missing server errors");
        // No temp files left behind in the config dir.
        let leftovers: Vec<String> = std::fs::read_dir(&cfg_dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n != "mcp_config.toml" && n != ".config.lock")
            .collect();
        prop_assert!(leftovers.is_empty(), "no temp files after MCP mutations: {:?}", leftovers);
    }
}

// Deterministic seeds for failures discovered during development / regression
// anchors referenced by docs (kept readable without proptest's RNG).

#[test]
fn regression_bug_048_none_alias_and_rejections() {
    assert_eq!(normalize_reasoning_effort("  NONE ").unwrap().as_deref(), Some("off"));
    assert_eq!(normalize_reasoning_effort("very_high").unwrap().as_deref(), Some("very_high"));
    assert!(normalize_reasoning_effort("high\n--flag").is_err());
    assert!(normalize_reasoning_effort("4x").is_err());
    assert!(normalize_reasoning_effort(&"a".repeat(33)).is_err());
}

#[test]
fn regression_bug_075_resolve_config_dir_order() {
    assert_eq!(resolve_config_dir(Some("/custom/cfg"), Some("/h"), Some("/home/u")), PathBuf::from("/custom/cfg"));
    assert_eq!(resolve_config_dir(None, Some("/isolated"), Some("/home/u")), PathBuf::from("/isolated").join(".tea"));
    assert_eq!(resolve_config_dir(None, None, Some("/home/u")), PathBuf::from("/home/u").join(".tea"));
    assert_eq!(resolve_config_dir(Some("  "), Some(""), Some("/home/u")), PathBuf::from("/home/u").join(".tea"));
}
