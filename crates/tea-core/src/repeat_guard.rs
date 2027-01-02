//! Notices when the model makes the same call again although nothing changed.

use crate::workspace_watch::edits_files;
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use tea_protocol::{ToolCall, ToolResult};

/// The same call is answered with a reminder from here on ...
pub(crate) const REMIND_AT: u32 = 3;
/// ... and blocked from here on.
pub(crate) const BLOCK_AT: u32 = 5;

#[derive(Default)]
pub(crate) struct RepeatGuard {
    calls: HashMap<String, Repeats>,
    history: Vec<String>,
    edits: u32,
}

#[derive(Default)]
struct Repeats {
    count: u32,
    /// `RepeatGuard::edits` when the call ran last.
    edits: u32,
    outcome: Option<u64>,
}

impl RepeatGuard {
    /// How often the model made this call since something changed.
    pub fn count(&mut self, call: &ToolCall) -> u32 {
        // Pressing a key once more does something new, and so does waiting on.
        if call.name == "computer_act" {
            self.edits += 1;
            return 1;
        }
        if call.name == "job" && call.arguments["action"] == "wait" {
            return 1;
        }
        let signature = signature(call);
        self.history.push(signature.clone());
        let edits = self.edits;
        let repeats = self.calls.entry(signature).or_default();
        let is_edit = edits_files(&call.name);
        // Two edits that undo each other are still a loop.
        if repeats.edits != edits && !is_edit {
            repeats.count = 0;
            repeats.edits = edits;
        }
        repeats.count += 1;
        let count = repeats.count;
        // Calls later in the same batch run after this edit.
        if is_edit && count == 1 {
            self.edits += 1;
        }
        count
    }

    /// A program changed files.
    pub fn edited(&mut self) {
        self.edits += 1;
    }

    /// A repeated call was worth making if it returned something new.
    pub fn ran(&mut self, call: &ToolCall, result: &ToolResult) {
        let edits = self.edits;
        let Some(repeats) = self.calls.get_mut(&signature(call)) else { return };
        repeats.edits = edits;
        // `read` answers `[unchanged]` instead of sending the same file again.
        if result.preview.starts_with("[unchanged]") {
            return;
        }
        let mut hasher = DefaultHasher::new();
        result.status.is_error().hash(&mut hasher);
        words_that_matter(&result.preview).for_each(|word| word.hash(&mut hasher));
        let outcome = Some(hasher.finish());
        if repeats.outcome.is_some() && repeats.outcome != outcome {
            repeats.count = 1;
        }
        repeats.outcome = outcome;
    }

    /// Length of an A-B-A-B or A-B-C-A-B-C cycle (2 to 4) in the latest calls.
    pub fn cycle(&self) -> Option<usize> {
        cycle_period(&self.history)
    }
}

fn signature(call: &ToolCall) -> String {
    format!("{}\u{1f}{}", call.name, call.arguments)
}

/// Durations, clock times and artifact handles differ on every run.
fn words_that_matter(text: &str) -> impl Iterator<Item = &str> {
    const UNITS: &[&str] = &["ms", "s", "sec", "secs", "second", "seconds", "min", "mins", "minutes"];
    let mut words = text.split(|c: char| !c.is_alphanumeric() && !matches!(c, '.' | ':')).filter(|word| !word.is_empty()).peekable();
    std::iter::from_fn(move || loop {
        let word = words.next()?;
        let letters = || word.chars().filter(|c| !c.is_ascii_digit() && *c != '.');
        let is_time = word.starts_with(|c: char| c.is_ascii_digit())
            && match letters().next() {
                None => words.next_if(|next| UNITS.contains(next)).is_some(),
                Some(_) => letters().all(|c| matches!(c, ':' | 'h' | 'm' | 's' | 'n' | 'u' | 'µ')),
            };
        let is_handle = word.len() >= 16 && word.chars().all(|c| c.is_ascii_hexdigit());
        if !is_time && !is_handle {
            return Some(word);
        }
    })
}

fn cycle_period(signatures: &[String]) -> Option<usize> {
    (2..=4usize).find(|period| {
        let mut latest = signatures.rchunks_exact(*period);
        let (Some(b), Some(a)) = (latest.next(), latest.next()) else { return false };
        a == b && a.iter().any(|signature| signature != &a[0])
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn call(name: &str, arg: &str) -> ToolCall {
        ToolCall { id: "c".into(), name: name.into(), arguments: json!({ "arg": arg }) }
    }

    /// Make the calls in turn and return the count of the last one.
    fn run(guard: &mut RepeatGuard, calls: &[(ToolCall, &str)]) -> u32 {
        let mut count = 0;
        for (call, output) in calls {
            count = guard.count(call);
            guard.ran(call, &ToolResult::ok("c", *output));
        }
        count
    }

    #[test]
    fn identical_calls_with_the_same_outcome_add_up() {
        let outputs = ["ok. 3 passed in 0.52s", "ok. 3 passed in 1.07s", "ok. 3 passed in 12 ms", "ok. 3 passed in 1m30s", "ok. 3 passed in 2.31 seconds"];
        let calls = outputs.map(|output| (call("shell", "cargo test"), output));
        assert_eq!(run(&mut RepeatGuard::default(), &calls), BLOCK_AT);

        let calls = ["text", "[unchanged] a.rs", "[unchanged] a.rs", "[unchanged] a.rs", "[unchanged] a.rs"].map(|output| (call("read", "a.rs"), output));
        assert_eq!(run(&mut RepeatGuard::default(), &calls), BLOCK_AT);
    }

    #[test]
    fn a_different_outcome_starts_over() {
        let calls =
            ["1 passed; 4 failed", "2 passed; 3 failed", "3 passed; 2 failed", "4 passed; 1 failed"].map(|output| (call("shell", "cargo test"), output));
        assert_eq!(run(&mut RepeatGuard::default(), &calls), 2);
        let mut guard = RepeatGuard::default();
        for build in 1..=6 {
            assert!(run(&mut guard, &[(call("read", "status.txt"), &format!("build-{build}"))]) < REMIND_AT);
        }
    }

    #[test]
    fn an_edit_starts_over() {
        let mut guard = RepeatGuard::default();
        for version in 0..6 {
            assert_eq!(run(&mut guard, &[(call("edit", &version.to_string()), "ok"), (call("shell", "cargo test"), "failed")]), 1);
        }
        for _ in 0..6 {
            assert!(run(&mut guard, &[(call("shell", "cargo check"), "failed")]) < 2);
            guard.edited();
        }
    }

    #[test]
    fn pressing_keys_and_waiting_may_be_repeated() {
        let wait = ToolCall { id: "c".into(), name: "job".into(), arguments: json!({"action": "wait", "id": "job_1"}) };
        let steps = [(call("computer_act", "down"), "ok"), (call("computer", "read_tree"), "same"), (wait, "still running")];
        let mut guard = RepeatGuard::default();
        for _ in 0..6 {
            for step in &steps {
                assert_eq!(run(&mut guard, std::slice::from_ref(step)), 1);
            }
        }
        assert_eq!(guard.cycle(), None);
    }

    #[test]
    fn edits_that_undo_each_other_are_a_loop() {
        let toggle = [(call("write", "a"), "ok"), (call("write", "b"), "ok")];
        let mut guard = RepeatGuard::default();
        let counts: Vec<u32> = (0..5).map(|_| run(&mut guard, &toggle)).collect();
        assert_eq!(counts, [1, 2, 3, 4, 5]);
        assert_eq!(guard.cycle(), Some(2));
    }

    #[test]
    fn cycles_need_two_full_rounds_of_different_calls() {
        let period = |signatures: &[&str]| cycle_period(&signatures.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(period(&["x", "a", "b", "a", "b"]), Some(2));
        assert_eq!(period(&["a", "b", "c", "a", "b", "c"]), Some(3));
        assert_eq!(period(&["a", "a", "a", "a"]), None);
        assert_eq!(period(&["a", "b", "a"]), None);
    }
}
