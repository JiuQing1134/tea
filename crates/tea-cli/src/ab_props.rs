//! Inline property tests for the A/B harness (BUG-061, BUG-062, BUG-063, BUG-118).
//!
//! - BUG-061: exact McNemar p-value algebra, paired/cluster statistics consistency over
//!   random task×run boolean matrices, and the cluster bootstrap CI being invariant to
//!   repeating identical runs of a task (repeats must not narrow it like independent pairs).
//! - BUG-062: `run_python` reflects the current source after a same-second, same-size
//!   rewrite and never writes `__pycache__`/`.pyc` into the task directory.
//! - BUG-063 / BUG-118: the full-guard script allow predicate accepts only a plain
//!   `python <safe relative>.py` invocation and denies absolute/UNC/drive/`..`/flag/
//!   metacharacter forms on every host.

use super::*;
use proptest::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

/// Properties that spawn the python interpreter.
fn prop_cfg_python() -> ProptestConfig {
    ProptestConfig { cases: 4, max_shrink_iters: 32, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-cli-ab-props-{tag}-{}-{nanos}-{n}", std::process::id()));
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

fn arm_row(arm: &str, task: &str, run: u32, success: bool) -> AbArmResult {
    AbArmResult {
        arm: arm.into(),
        task: task.into(),
        run,
        success,
        check_error: if success { None } else { Some("fail".into()) },
        steps: 1,
        aux_model_calls: 0,
        tool_calls: 0,
        input_tokens: 0,
        output_tokens: 0,
        cache_read_tokens: 0,
        cache_creation_tokens: 0,
        duration_ms: 0,
        final_text: String::new(),
    }
}

fn pair() -> impl Strategy<Value = (bool, bool)> {
    (any::<bool>(), any::<bool>())
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-061: the exact McNemar p-value is symmetric in its discordant counts `(b, c)`,
    /// lies in `(0, 1]`, equals 1 when `b == c`, and cannot decrease when the discordant
    /// pairs are made more balanced at the same total `n = b + c`.
    #[test]
    fn prop_bug_061_mcnemar_exact_p_algebra(b in 0usize..=30, c in 0usize..=30) {
        let p = mcnemar_exact_p(b, c);
        prop_assert_eq!(p, mcnemar_exact_p(c, b), "symmetric in (b={}, c={})", b, c);
        prop_assert!(p > 0.0 && p <= 1.0, "p({}, {}) = {} out of (0, 1]", b, c, p);
        if b == c {
            prop_assert_eq!(p, 1.0, "balanced discordant counts give p = 1");
        }
        if b + 2 <= c {
            // Move one discordant pair from `c` to `b` at the same total n: more balanced
            // discordance cannot lower the two-sided p-value.
            let balanced = mcnemar_exact_p(b + 1, c - 1);
            prop_assert!(balanced >= p - 1e-12, "p({}, {})={} < p({}, {})={}", b + 1, c - 1, balanced, b, c, p);
        }
    }

    /// BUG-061: `paired_stats_from_pairs` agrees with a recount over arbitrary pair lists:
    /// quadrant counts sum to n, `diff == (tea_only - baseline_only) / n`, p is the exact
    /// McNemar value for the discordant counts, the bootstrap CI lies within the possible
    /// delta range and brackets the point estimate, and the computation is deterministic.
    #[test]
    fn prop_bug_061_paired_stats_consistent_with_counts(pairs in prop::collection::vec(pair(), 0..=16)) {
        if pairs.is_empty() {
            prop_assert_eq!(paired_stats_from_pairs(&pairs), PairedStats::default());
            return Ok(());
        }
        let s = paired_stats_from_pairs(&pairs);
        let n = pairs.len();
        let (mut both, mut tea_only, mut base_only, mut both_fail) = (0usize, 0usize, 0usize, 0usize);
        for &(b, t) in &pairs {
            match (b, t) {
                (true, true) => both += 1,
                (false, true) => tea_only += 1,
                (true, false) => base_only += 1,
                (false, false) => both_fail += 1,
            }
        }
        prop_assert_eq!(s.pairs, n);
        prop_assert_eq!((s.both_pass, s.tea_only, s.baseline_only, s.both_fail), (both, tea_only, base_only, both_fail));
        prop_assert_eq!(both + tea_only + base_only + both_fail, n);
        let want_diff = (tea_only as f64 - base_only as f64) / n as f64;
        prop_assert!((s.diff - want_diff).abs() < 1e-12, "diff {} vs {}", s.diff, want_diff);
        prop_assert_eq!(s.mcnemar_p, mcnemar_exact_p(tea_only, base_only));
        prop_assert_eq!(s.bootstrap_resamples, BOOTSTRAP_RESAMPLES);
        // A bootstrap mean of deltas in {-1, 0, 1} lies in [-1, 1]; the interval must be
        // ordered and bracket the point estimate.
        prop_assert!(s.ci95_low <= s.ci95_high, "CI [{}, {}] inverted", s.ci95_low, s.ci95_high);
        prop_assert!(s.ci95_low >= -1.0 - 1e-12 && s.ci95_high <= 1.0 + 1e-12, "CI [{}, {}] outside deltas", s.ci95_low, s.ci95_high);
        prop_assert!(s.ci95_low <= s.diff + 1e-12 && s.diff <= s.ci95_high + 1e-12, "CI [{}, {}] must bracket diff {}", s.ci95_low, s.ci95_high, s.diff);
        // Deterministic: identical input gives identical stats.
        // No task labels here: cluster fields stay at their defaults.
        prop_assert_eq!(s.tasks, 0);
        prop_assert_eq!(s.cluster_bootstrap_resamples, 0);
        prop_assert_eq!(paired_stats_from_pairs(&pairs), s);
    }

    /// BUG-061: `paired_stats` over arms joined by `(task, run)` matches an independent
    /// recount of all matched pairs, sets `tasks`/`task_macro_diff` (mean over tasks of
    /// per-task tea-minus-baseline pass rate) and a cluster CI bracketing the macro diff.
    /// Row order and unmatched rows never change the result.
    #[test]
    fn prop_bug_061_paired_stats_joins_by_task_and_run(
        task_rows in prop::collection::vec(prop::collection::vec(pair(), 1..=4), 1..=4),
        reverse in any::<bool>(),
        extra_unmatched in any::<bool>(),
    ) {
        let mut arms: Vec<AbArmResult> = Vec::new();
        let mut all_pairs: Vec<(bool, bool)> = Vec::new();
        let mut task_deltas: Vec<f64> = Vec::new();
        for (ti, rows) in task_rows.iter().enumerate() {
            let task = format!("task{ti}");
            let mut base_pass = 0usize;
            let mut tea_pass = 0usize;
            for (ri, &(b, t)) in rows.iter().enumerate() {
                let run = ri as u32 + 1;
                arms.push(arm_row("baseline", &task, run, b));
                arms.push(arm_row("tea", &task, run, t));
                all_pairs.push((b, t));
                base_pass += usize::from(b);
                tea_pass += usize::from(t);
            }
            task_deltas.push(tea_pass as f64 / rows.len() as f64 - base_pass as f64 / rows.len() as f64);
        }
        if extra_unmatched {
            // A row without a partner in the other arm must be ignored.
            arms.push(arm_row("baseline", "task0", 99, true));
            arms.push(arm_row("tea", "ghost-task", 1, true));
        }
        if reverse {
            arms.reverse();
        }
        let s = paired_stats(&arms);
        let n = all_pairs.len();
        let tea_only = all_pairs.iter().filter(|(b, t)| !b && *t).count();
        let base_only = all_pairs.iter().filter(|(b, t)| *b && !t).count();
        let both = all_pairs.iter().filter(|(b, t)| *b && *t).count();
        let both_fail = all_pairs.iter().filter(|(b, t)| !*b && !*t).count();
        prop_assert_eq!(s.pairs, n);
        prop_assert_eq!((s.both_pass, s.tea_only, s.baseline_only, s.both_fail), (both, tea_only, base_only, both_fail));
        let want_macro = task_deltas.iter().sum::<f64>() / task_deltas.len() as f64;
        prop_assert_eq!(s.tasks, task_deltas.len(), "distinct task count");
        prop_assert!((s.task_macro_diff - want_macro).abs() < 1e-12, "task macro diff {} vs {}", s.task_macro_diff, want_macro);
        prop_assert_eq!(s.cluster_bootstrap_resamples, BOOTSTRAP_RESAMPLES);
        prop_assert!(s.cluster_ci95_low <= s.task_macro_diff + 1e-12 && s.task_macro_diff <= s.cluster_ci95_high + 1e-12, "cluster CI [{}, {}] must bracket {}", s.cluster_ci95_low, s.cluster_ci95_high, s.task_macro_diff);
        prop_assert!(s.cluster_ci95_low >= -1.0 - 1e-12 && s.cluster_ci95_high <= 1.0 + 1e-12);
        // Deterministic for the same arm rows.
        prop_assert_eq!(paired_stats(&arms), s);
    }

    /// BUG-061: repeating every run of each task `repeat` times leaves the task-cluster
    /// macro difference and cluster CI width UNCHANGED (tasks, not runs, are resampled),
    /// while the run-level pair counts scale by `repeat`. Repeated runs of the same task
    /// therefore cannot shrink the cluster interval the way independent samples would.
    #[test]
    fn prop_bug_061_cluster_ci_does_not_shrink_with_repeats(
        task_rows in prop::collection::vec(prop::collection::vec(pair(), 1..=4), 1..=4),
        repeat in 1usize..=4,
    ) {
        let build = |reps: usize| -> Vec<AbArmResult> {
            let mut arms = Vec::new();
            for (ti, rows) in task_rows.iter().enumerate() {
                let task = format!("task{ti}");
                for run in 1..=reps {
                    for &(b, t) in rows {
                        arms.push(arm_row("baseline", &task, run as u32, b));
                        arms.push(arm_row("tea", &task, run as u32, t));
                    }
                }
            }
            arms
        };
        let single = paired_stats(&build(1));
        let repeated = paired_stats(&build(repeat));
        prop_assert_eq!(repeated.pairs, single.pairs * repeat, "pairs scale with repeats");
        prop_assert_eq!((repeated.both_pass, repeated.tea_only, repeated.baseline_only, repeated.both_fail), (single.both_pass * repeat, single.tea_only * repeat, single.baseline_only * repeat, single.both_fail * repeat));
        prop_assert_eq!(repeated.tasks, single.tasks, "task clusters must not multiply with repeats");
        prop_assert!((repeated.task_macro_diff - single.task_macro_diff).abs() < 1e-12, "task macro diff {} vs {}", repeated.task_macro_diff, single.task_macro_diff);
        let width_single = single.cluster_ci95_high - single.cluster_ci95_low;
        let width_repeated = repeated.cluster_ci95_high - repeated.cluster_ci95_low;
        prop_assert!((width_repeated - width_single).abs() < 1e-9, "cluster CI width changed with repeats: {} -> {} (repeat {})", width_single, width_repeated, repeat);
        prop_assert!(repeated.cluster_ci95_low >= -1.0 - 1e-12 && repeated.cluster_ci95_high <= 1.0 + 1e-12);
    }

    /// BUG-118: `is_abs_path_any_platform` is true exactly for POSIX `/…`, leading `\`/UNC
    /// `\\…`, and Windows drive paths `X:\…` / `X:/…`; drive-relative `X:foo` and ordinary
    /// relative paths are not absolute — regardless of the host OS.
    #[test]
    fn prop_bug_118_is_abs_path_any_platform_matches_spec(raw in "[A-Za-z0-9:/\\\\._-]{0,24}") {
        let b = raw.as_bytes();
        let expected = raw.starts_with('/')
            || raw.starts_with('\\')
            || (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'/' || b[2] == b'\\'));
        prop_assert_eq!(is_abs_path_any_platform(&raw), expected, "path {:?}", raw);
    }

    /// BUG-118: Windows drive and UNC absolute paths are recognised on every host, while
    /// drive-relative (`C:foo`) and relative dotted forms are not.
    #[test]
    fn prop_bug_118_windows_paths_are_absolute_everywhere(
        drive in prop::sample::select(vec!['C', 'D', 'c', 'z']),
        sep in prop::sample::select(vec!['/', '\\']),
        segs in prop::collection::vec("[a-z][a-z0-9_]{1,8}", 1..=3),
    ) {
        let abs = format!("{drive}:{sep}{}.py", segs.join(&sep.to_string()));
        prop_assert!(is_abs_path_any_platform(&abs), "{}", abs);
        let unc = format!("\\\\server\\share\\{}.py", segs.join("\\"));
        prop_assert!(is_abs_path_any_platform(&unc), "{}", unc);
        let posix = format!("/{}.py", segs.join("/"));
        prop_assert!(is_abs_path_any_platform(&posix), "{}", posix);
        let drive_relative = format!("{drive}:{}.py", segs.join("/"));
        prop_assert!(!is_abs_path_any_platform(&drive_relative), "{}", drive_relative);
        let rel = format!("{}.py", segs.join("/"));
        prop_assert!(!is_abs_path_any_platform(&rel), "{}", rel);
        let dotted = format!("./{rel}");
        prop_assert!(!is_abs_path_any_platform(&dotted));
    }
}

// ---------------------------------------------------------------------------
// BUG-063 / BUG-118: guard_workspace_python_allowed
// ---------------------------------------------------------------------------

fn safe_rel_script() -> impl Strategy<Value = String> {
    prop::collection::vec("[a-z][a-z0-9_]{1,7}", 1..=3).prop_map(|segs| format!("{}.py", segs.join("/")))
}

fn guard_workspace() -> &'static Path {
    // A fixed existing temp dir is enough: the predicate only normalizes paths lexically.
    static WS: std::sync::OnceLock<TempDir> = std::sync::OnceLock::new();
    WS.get_or_init(|| TempDir::new("guard-ws")).path()
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-063: `python <safe relative>.py` with a supported interpreter spelling (and no
    /// arguments or metacharacters) is allowed by the full-guard approver, including nested
    /// relative directories inside the workspace.
    #[test]
    fn prop_bug_063_guard_allows_safe_relative_python_scripts(
        interp in prop::sample::select(vec!["python", "python3", "py", "python.exe", "python3.exe", "PYTHON", "C:\\Python\\python.exe"]),
        script in safe_rel_script(),
        quoted in any::<bool>(),
    ) {
        let ws = guard_workspace();
        let arg = if quoted { format!("\"{script}\"") } else { script.clone() };
        let cmd = format!("{interp} {arg}");
        prop_assert!(guard_workspace_python_allowed(ws, &cmd), "safe script command must be allowed: {:?}", cmd);
    }

    /// BUG-063 / BUG-118: absolute paths of any platform (`/abs`, `C:\…`, `C:/…`, `\\UNC`),
    /// `..` traversal, `-c`/`-m` flags, extra arguments, metacharacters, non-`.py` scripts
    /// and non-python interpreters are all denied by the full-guard approver.
    #[test]
    fn prop_bug_063_guard_denies_unsafe_python_commands(
        drive in prop::sample::select(vec!['C', 'D', 'c', 'Z']),
        sep in prop::sample::select(vec!['/', '\\']),
        segs in prop::collection::vec("[a-z][a-z0-9_]{1,7}", 1..=3),
        interp in prop::sample::select(vec!["python", "python3", "py", "python.exe"]),
        kind in 0u8..12,
    ) {
        let ws = guard_workspace();
        let script = format!("{}.py", segs.join("/"));
        let cmd = match kind {
            0 => format!("{interp} /{script}"),
            1 => format!("{interp} {drive}:{sep}{}.py", segs.join(&sep.to_string())),
            2 => format!("{interp} \\\\server\\share\\{}.py", segs.join("\\")),
            3 => format!("{interp} ../{script}"),
            4 => format!("{interp} src/../../{script}"),
            5 => format!("{interp} -c print(1)"),
            6 => format!("{interp} -m {script}"),
            7 => format!("{interp} {script} --flag"),
            8 => format!("{interp} {script}; echo done"),
            9 => format!("{interp} {script} && echo done"),
            10 => format!("{interp} {script}.txt"),
            _ => format!("node {script}"),
        };
        prop_assert!(!guard_workspace_python_allowed(ws, &cmd), "unsafe python command must be denied: {:?}", cmd);
    }

    /// BUG-063: soundness over arbitrary command text — whenever the predicate allows a
    /// command it must have exactly two tokens, a python interpreter, a relative `.py`
    /// script with no `..` and no shell metacharacters; anything containing a metacharacter
    /// is always denied.
    #[test]
    fn prop_bug_063_guard_soundness_over_arbitrary_commands(parts in prop::collection::vec(prop::sample::select(vec![
        "python", "python3", "py", "node", "src", "gen.py", "a/b.py", "x.txt", "..", "../x.py", "/abs/x.py", "C:/x.py", "C:\\x.py",
        "\\\\srv\\share\\x.py", "-c", "-m", ";", "&&", "|", ">", "<", "`", "$(", " ", "\t", "echo", "a", "?", "*", "'x.py'", "\"b.py\"",
    ]), 0..=6)) {
        let ws = guard_workspace();
        let cmd = parts.join(" ");
        let allowed = guard_workspace_python_allowed(ws, &cmd);
        let lower = cmd.to_ascii_lowercase();
        let has_meta = [";", "&&", "||", "|", ">", "<", "`", "$(", "\n", "\r"].iter().any(|m| cmd.contains(m));
        if has_meta {
            prop_assert!(!allowed, "metacharacters must always be denied: {:?}", cmd);
        }
        if allowed {
            let tokens: Vec<&str> = cmd.split_whitespace().collect();
            prop_assert_eq!(tokens.len(), 2, "allowed command must be exactly `<interp> <script>`: {:?}", cmd);
            let prog = tokens[0].rsplit(['/', '\\']).next().unwrap_or("").to_ascii_lowercase();
            prop_assert!(matches!(prog.as_str(), "python" | "python.exe" | "python3" | "python3.exe" | "py" | "py.exe"), "allowed interpreter {:?}", tokens[0]);
            let script = tokens[1].trim_matches(|ch| ch == '"' || ch == '\'');
            prop_assert!(lower.contains(".py"), "allowed script must be a .py file: {:?}", cmd);
            prop_assert!(!script.contains(".."), "allowed script must not traverse: {:?}", cmd);
            prop_assert!(!is_abs_path_any_platform(script), "allowed script must be relative: {:?}", cmd);
            prop_assert!(script.to_ascii_lowercase().ends_with(".py"), "allowed script must end in .py: {:?}", cmd);
        }
    }
}

// ---------------------------------------------------------------------------
// BUG-062: run_python never reuses stale bytecode and never leaves __pycache__
// ---------------------------------------------------------------------------

fn contains_pycache(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else { return false };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if entry.file_name().to_string_lossy() == "__pycache__" || contains_pycache(&path) {
                return true;
            }
        } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pyc")) {
            return true;
        }
    }
    false
}

proptest! {
    #![proptest_config(prop_cfg_python())]

    /// BUG-062: after `run_python` imports a module, rewriting it within the same second to
    /// a different implementation of the SAME byte size must be observed by the very next
    /// check (the stale `.pyc` from the first import is never reused), and no `__pycache__`
    /// or `.pyc` file is ever created inside the task directory.
    #[test]
    fn prop_bug_062_run_python_observes_rewritten_same_size_module(
        v1 in 100u32..1000,
        v2 in 100u32..1000,
        module in "[a-z]{3,7}",
    ) {
        prop_assume!(v1 != v2);
        let d = TempDir::new("pycache");
        let dir = d.path();
        // Skip cleanly when no python interpreter is available on this machine.
        if run_python(dir, "print(42)").is_err() {
            return Ok(());
        }
        let src = |v: u32| format!("def value():\n    return {v}\n");
        std::fs::write(dir.join(format!("{module}.py")), src(v1)).unwrap();
        let check = |v: u32| run_python(dir, &format!("import {module}; assert {module}.value() == {v}, {module}.value()"));
        check(v1).expect("first import must see v1");

        // Same second, same file size, different behavior: a stale bytecode cache would
        // keep returning v1 here.
        std::fs::write(dir.join(format!("{module}.py")), src(v2)).unwrap();
        check(v2).expect("rewritten module must be re-read, not served from stale __pycache__");

        // Negative control: the current source really is v2 (asserting v1 fails).
        prop_assert!(check(v1).is_err(), "check must follow the current source (v2={}) rather than the old value (v1={})", v2, v1);
        prop_assert!(!contains_pycache(dir), "run_python must not write __pycache__ / .pyc into the task dir: {:?}", std::fs::read_dir(dir).map(|rd| rd.filter_map(|e| e.ok().map(|e| e.file_name())).collect::<Vec<_>>()));
    }
}
