//! Inline property tests for the hub conflict coordinator and policy (BUG-069, BUG-070).
//!
//! - BUG-069: over any sequence of writer arrivals / acknowledgements / cleared overlaps,
//!   `sync_paused_from_conflicts` keeps `paused` exactly equal to the later writers of
//!   active `paused` shared-write conflicts, so at most one writer is paused per overlap
//!   and it is always the most recent (un-acknowledged) one; `resume_agent` acknowledges
//!   the pause and a newly arriving later writer takes over the pause again.
//! - BUG-070: `ConflictPolicy::from_env` is warn-only (never pause) unless
//!   `TEA_AGENT_CONFLICT_POLICY` explicitly asks for strict pause (`pause`/`1`/`strict`).

use super::*;
use proptest::prelude::*;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, OnceLock};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

/// Shared hermetic root for `Hub::new` (writes an empty agents-state.json there);
/// nonexistent binaries keep the hub from spawning Claude/Codex processes.
fn hermetic_hub() -> Hub {
    static ROOT: OnceLock<PathBuf> = OnceLock::new();
    let root = ROOT.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("tea-agents-hub-props-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create hermetic hub root");
        dir
    });
    let paths = AgentPaths::for_root(root).with_bins(Some(root.join("no-such-claude-bin")), Some(root.join("no-such-codex-bin")));
    Hub::new(paths)
}

thread_local! {
    /// One hermetic `Hub` per test thread, reset before every property case so the
    /// expensive `Hub::new` (fsynced state file) is paid once instead of 64 times.
    #[allow(clippy::missing_const_for_thread_local)]
    static REUSABLE_HUB: std::cell::RefCell<Option<Hub>> = const { std::cell::RefCell::new(None) };
}

fn with_fresh_hub<R>(f: impl FnOnce(&mut Hub) -> R) -> R {
    REUSABLE_HUB.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            *slot = Some(hermetic_hub());
        }
        let hub = slot.as_mut().expect("hub initialized");
        hub.conflicts.clear();
        hub.paused.clear();
        hub.events.clear();
        f(hub)
    })
}

#[derive(Debug, Clone)]
enum Step {
    /// A writer touches a path in the shared workspace (a later-writer claim).
    Arrive { path: u8, writer: u8 },
    /// The user acknowledges a writer's pause (`te agents resume`).
    Ack { writer: u8 },
    /// The overlapping edits are cleaned up / no longer present.
    Clear { path: u8 },
}

fn step_strategy() -> impl Strategy<Value = Step> {
    prop_oneof![
        (0u8..2, 0u8..4).prop_map(|(path, writer)| Step::Arrive { path, writer }),
        (0u8..4).prop_map(|writer| Step::Ack { writer }),
        (0u8..2).prop_map(|path| Step::Clear { path }),
    ]
}

fn path_of(idx: u8) -> &'static str {
    match idx % 2 {
        0 => "src/a.rs",
        _ => "src/b.rs",
    }
}

fn writer_key(idx: u8) -> String {
    format!("claude:writer-{}", idx % 4)
}

/// Apply the `update_conflicts` bookkeeping for one shared-write claim to `conflicts`
/// (mirrors the coordinator's entry update): an existing entry for the same later writer
/// is kept (including an acknowledged `paused = false`); a new later writer replaces it
/// and is paused.
fn claim(conflicts: &mut BTreeMap<String, ConflictInfo>, path_idx: u8, writer_idx: u8) {
    let path = path_of(path_idx);
    let writer = writer_key(writer_idx);
    let key = format!("shared_write|scope|{path}");
    if let Some(old) = conflicts.get(&key) {
        if old.kind == "shared_write" && old.later.as_deref() == Some(writer.as_str()) {
            // Same later writer: keep the existing entry (and its paused/acknowledged state).
            return;
        }
    }
    let mut agents: Vec<String> = conflicts.get(&key).map(|c| c.agents.clone()).unwrap_or_default();
    if !agents.contains(&writer) {
        agents.push(writer.clone());
    }
    agents.sort();
    agents.dedup();
    conflicts.insert(
        key,
        ConflictInfo {
            path: path.to_string(),
            agents,
            kind: "shared_write".into(),
            later: Some(writer),
            paused: true,
            message: format!("File conflict on `{path}`: paused later writer"),
        },
    );
}

/// Writers that must be paused according to the conflict map: the `later` writer of every
/// active (paused) shared-write conflict.
fn expected_paused(conflicts: &BTreeMap<String, ConflictInfo>) -> BTreeSet<String> {
    conflicts.values().filter(|c| c.kind == "shared_write" && c.paused).filter_map(|c| c.later.clone()).collect()
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-069: for any sequence of shared-workspace writer arrivals, acknowledgement
    /// (`resume_agent`) and cleared overlaps, the paused set after a coordinator sync is
    /// exactly the later writers of active paused shared-write conflicts: at most one
    /// paused writer per overlap, always the most recent un-acknowledged writer; a newer
    /// writer takes over the pause from an older one, and acknowledging a writer clears
    /// its pause until a different writer arrives.
    #[test]
    fn prop_bug_069_paused_writer_is_always_the_most_recent(steps in prop::collection::vec(step_strategy(), 1..=14)) {
        let outcome: Result<(), TestCaseError> = with_fresh_hub(|hub| {
            // Most recent writer seen on each of the two overlap paths.
            let mut last_writer: [Option<u8>; 2] = [None, None];

            for (i, step) in steps.iter().enumerate() {
                match step {
                    Step::Arrive { path, writer } => {
                        let pi = usize::from(*path % 2);
                        let prev_later = last_writer[pi];
                        let wk = writer_key(*writer);
                        claim(&mut hub.conflicts, *path, *writer);
                        hub.sync_paused_from_conflicts();
                        last_writer[pi] = Some(*writer);
                        let conflict = hub.conflicts.values().find(|c| c.path == path_of(*path)).expect("claim must create an entry");
                        if prev_later != Some(*writer) {
                            // A different (newer) writer arrived -> fresh pause on the new writer.
                            prop_assert!(conflict.paused, "step {}: new later writer must be paused", i);
                            prop_assert_eq!(conflict.later.as_deref(), Some(wk.as_str()), "step {}: later must be the newest writer", i);
                            prop_assert!(hub.paused.contains_key(&wk), "step {}: newer writer must take over the pause", i);
                            if let Some(old) = prev_later {
                                let other = (pi + 1) % 2;
                                // The superseded writer is only still paused if it is also the later
                                // writer of the other path.
                                let old_still_later_elsewhere = last_writer[other].map(|w| w == old && other != pi).unwrap_or(false);
                                if !old_still_later_elsewhere {
                                    prop_assert!(!hub.paused.contains_key(&writer_key(old)), "step {}: superseded writer {} must be resumed", i, writer_key(old));
                                }
                            }
                        }
                    }
                    Step::Ack { writer } => {
                        let key = writer_key(*writer);
                        let _ = hub.resume_agent(&key);
                        // The next refresh re-derives paused from conflicts; assert the acknowledged
                        // writer is not paused afterwards.
                        hub.sync_paused_from_conflicts();
                        prop_assert!(!hub.paused.contains_key(&key), "step {}: acknowledged writer {} must not stay paused", i, key);
                    }
                    Step::Clear { path } => {
                        let pi = usize::from(*path % 2);
                        hub.conflicts.retain(|_, c| c.path != path_of(*path));
                        hub.sync_paused_from_conflicts();
                        last_writer[pi] = None;
                    }
                }

                // Invariant 1: paused == later writers of active paused shared-write conflicts.
                let want = expected_paused(&hub.conflicts);
                let got: BTreeSet<String> = hub.paused.keys().cloned().collect();
                prop_assert_eq!(&got, &want, "step {}: paused set drifted from conflicts: {:?}", i, hub.conflicts.values().collect::<Vec<_>>());
                prop_assert!(hub.paused.len() <= 2, "at most one paused writer per overlap path (two paths): {:?}", hub.paused.keys().collect::<Vec<_>>());

                // Invariant 2: every pause entry points at a real active conflict path.
                for (key, info) in &hub.paused {
                    let matching = hub.conflicts.values().any(|c| c.kind == "shared_write" && c.paused && c.later.as_deref() == Some(key.as_str()) && c.path == info.path);
                    prop_assert!(matching, "step {}: pause for {} on {} has no backing conflict", i, key, info.path);
                }

                // Invariant 3: a paused conflict's later writer is always the most recent writer
                // seen on that path (never a stale earlier writer).
                for (pi, latest) in last_writer.iter().enumerate() {
                    if let Some(c) = hub.conflicts.values().find(|c| c.kind == "shared_write" && c.path == path_of(pi as u8)) {
                        if c.paused {
                            let want_later = latest.map(writer_key);
                            prop_assert_eq!(c.later.as_deref(), want_later.as_deref(), "step {}: paused writer is not the most recent on {}", i, path_of(pi as u8));
                        }
                    }
                }
            }
            Ok(())
        });
        outcome?;
    }

    /// BUG-070: the default conflict policy is warn-only — `ConflictPolicy::from_env` returns
    /// `Pause` only for the explicit opt-in spellings (`pause`, `1`, `strict`, any case /
    /// surrounding whitespace); every other value, absent or garbage, yields `Warn`.
    #[test]
    fn prop_bug_070_conflict_policy_defaults_to_warn(
        raw in prop_oneof![
            "[A-Za-z0-9 _-]{0,12}",
            prop::sample::select(vec!["pause", "PAUSE", " Pause ", "strict", "1", "warn", "off", "", "pausee", "puase"]).prop_map(str::to_string),
        ],
        via_hub in any::<bool>(),
    ) {
        static ENV_LOCK: Mutex<()> = Mutex::new(());
        struct Restore(Option<std::ffi::OsString>);
        impl Drop for Restore {
            fn drop(&mut self) {
                match &self.0 {
                    Some(v) => std::env::set_var("TEA_AGENT_CONFLICT_POLICY", v),
                    None => std::env::remove_var("TEA_AGENT_CONFLICT_POLICY"),
                }
            }
        }

        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // Default (unset) must be warn-only, never pause.
        {
            let _r = Restore(std::env::var_os("TEA_AGENT_CONFLICT_POLICY"));
            std::env::remove_var("TEA_AGENT_CONFLICT_POLICY");
            prop_assert_eq!(ConflictPolicy::from_env(), ConflictPolicy::Warn, "unset policy must be warn-only");
            prop_assert_ne!(ConflictPolicy::from_env(), ConflictPolicy::Pause);
        }
        let normalized = raw.trim().to_ascii_lowercase();
        let want_pause = matches!(normalized.as_str(), "pause" | "1" | "strict");
        let _r = Restore(std::env::var_os("TEA_AGENT_CONFLICT_POLICY"));
        std::env::set_var("TEA_AGENT_CONFLICT_POLICY", &raw);
        let expected = if want_pause { ConflictPolicy::Pause } else { ConflictPolicy::Warn };
        prop_assert_eq!(ConflictPolicy::from_env(), expected, "value {:?}", raw);
        // Building a full Hub fsyncs its state file, so only pay for it for the canonical
        // "pause" / "warn" spellings; the mapping itself is asserted for every value above.
        if via_hub && matches!(raw.as_str(), "pause" | "warn") {
            let hub = hermetic_hub();
            prop_assert_eq!(hub.conflict_policy, expected, "Hub::new must capture from_env for {:?}", raw);
        }
    }
}
