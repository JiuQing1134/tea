//! Property tests for tea-context invariants (INV-R-17 compaction pairing,
//! INV-R-18 budget arithmetic, INV-R-19 TokenMeter bounds). No persistence files.

use proptest::prelude::*;
use tea_context::compact::{compact, compact_with, CompactionPlan};
use tea_context::tokens::{estimate_messages_tokens, estimate_text_tokens, input_budget, TokenMeter};
use tea_protocol::{Block, Message, Role, ToolResult};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

#[derive(Debug, Clone)]
enum Step {
    UserText,
    AssistantText,
    /// Assistant message with 1-3 tool calls followed by the single user
    /// message carrying all matching results (kernel history shape).
    ToolCalls {
        ids: Vec<u8>,
        error_idx: Option<u8>,
    },
}

fn step_strategy() -> impl Strategy<Value = Step> {
    prop_oneof![
        Just(Step::UserText),
        Just(Step::AssistantText),
        (prop::collection::vec(0u8..6, 1..4), prop::option::of(0u8..6)).prop_map(|(ids, error_idx)| Step::ToolCalls { ids, error_idx }),
    ]
}

fn build_history(system: bool, steps: &[Step]) -> Vec<Message> {
    let mut msgs: Vec<Message> = Vec::new();
    if system {
        msgs.push(Message::system("You are helpful. Never break invariants."));
    }
    let task_idx = msgs.len();
    msgs.push(Message::user("fix the build"));
    let _ = task_idx;
    for (si, step) in steps.iter().enumerate() {
        match step {
            Step::UserText => msgs.push(Message::user(format!("follow-up {si}"))),
            Step::AssistantText => msgs.push(Message::assistant(vec![Block::text(format!("working on step {si}"))])),
            Step::ToolCalls { ids, error_idx } => {
                let mut blocks: Vec<Block> = vec![Block::text(format!("running tools {si}"))];
                for id in ids {
                    blocks.push(Block::ToolCall {
                        id: format!("c{si}_{id}"),
                        name: "shell".into(),
                        arguments: serde_json::json!({"command": format!("echo {id}")}),
                    });
                }
                msgs.push(Message { role: Role::Assistant, content: blocks, usage: None });
                let mut results: Vec<Block> = Vec::new();
                for id in ids {
                    let is_error = *error_idx == Some(*id);
                    let tr = ToolResult {
                        call_id: format!("c{si}_{id}"),
                        status: if is_error { tea_protocol::ToolStatus::Error } else { tea_protocol::ToolStatus::Ok },
                        exit_code: if is_error { Some(1) } else { None },
                        preview: format!("output for {id}"),
                        ..ToolResult::ok(format!("c{si}_{id}"), "")
                    };
                    results.push(Block::ToolResult { call_id: tr.call_id.clone(), content: vec![Block::text(tr.content_text("shell"))], is_error });
                }
                msgs.push(Message::user_blocks(results));
            }
        }
    }
    msgs
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_inv_r_17_compact_never_splits_tool_pairs_and_is_deterministic(
        system in any::<bool>(),
        steps in prop::collection::vec(step_strategy(), 0..10),
        keep_recent in 0usize..10,
    ) {
        let original = build_history(system, &steps);
        let task_idx = original.iter().position(|m| m.role == Role::User && !m.content.iter().any(|b| matches!(b, Block::ToolResult { .. }))).unwrap();
        let r = compact(&original, keep_recent);
        let again = compact(&original, keep_recent);
        prop_assert_eq!(&r.messages, &again.messages, "deterministic output");
        prop_assert_eq!(&r.summary, &again.summary);
        prop_assert_eq!(&r.checkpoint, &again.checkpoint);
        prop_assert_eq!(&r.evidence, &again.evidence);
        prop_assert_eq!(r.dropped_messages, again.dropped_messages);

        if !r.changed {
            prop_assert_eq!(&r.messages, &original, "unchanged compaction returns input untouched");
            prop_assert_eq!(r.dropped_messages, 0);
            prop_assert!(r.summary.is_empty());
            return Ok(());
        }
        prop_assert!(r.dropped_messages > 0, "changed implies dropped messages");
        prop_assert_eq!(r.messages.len() + r.dropped_messages, original.len());
        // Head up to and including the task message keeps its shape; the task
        // message carries the [compacted] summary as an appended block.
        prop_assert_eq!(r.messages[task_idx].role, Role::User);
        prop_assert!(r.messages[task_idx].content.len() > original[task_idx].content.len());
        let task_text = r.messages[task_idx].text();
        prop_assert!(task_text.contains("fix the build"));
        prop_assert!(task_text.contains("[compacted]"), "summary marker missing: {task_text}");
        for (a, b) in r.messages[..task_idx].iter().zip(original[..task_idx].iter()) {
            prop_assert_eq!(a, b, "prefix before the task message is preserved");
        }
        // Kept tail is verbatim: the last k messages equal the input's last k.
        let kept_len = r.messages.len() - (task_idx + 1);
        prop_assert!(kept_len <= original.len());
        prop_assert_eq!(&r.messages[task_idx + 1..], &original[original.len() - kept_len..]);
        // The kept tail starts at an assistant boundary.
        if kept_len > 0 {
            prop_assert_eq!(r.messages[task_idx + 1].role, Role::Assistant);
        }

        // Every tool result still has an earlier matching tool call, and every
        // assistant tool call is answered in the immediately following message.
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        for (i, m) in r.messages.iter().enumerate() {
            for b in &m.content {
                match b {
                    Block::ToolCall { id, .. } => {
                        seen.insert(id.clone());
                    }
                    Block::ToolResult { call_id, .. } => {
                        prop_assert!(seen.contains(call_id), "orphan tool result {call_id} after compaction");
                    }
                    _ => {}
                }
            }
            let calls: Vec<&str> = m
                .content
                .iter()
                .filter_map(|b| match b {
                    Block::ToolCall { id, .. } => Some(id.as_str()),
                    _ => None,
                })
                .collect();
            if !calls.is_empty() {
                let next = r.messages.get(i + 1).ok_or_else(|| TestCaseError::fail(format!("tool call at #{i} lost its result message")))?;
                prop_assert_eq!(next.role, Role::User);
                let result_ids: Vec<&str> = next
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        Block::ToolResult { call_id, .. } => Some(call_id.as_str()),
                        _ => None,
                    })
                    .collect();
                for id in calls {
                    prop_assert!(result_ids.contains(&id), "tool call {id} split from its result");
                }
            }
        }
    }

    /// However a session goes on and however often it is compacted, it carries
    /// one bounded checkpoint, the latest request in the user's words, and
    /// every remaining tool result right behind its call.
    #[test]
    fn prop_repeated_compaction_keeps_one_checkpoint_and_the_latest_request(
        parts in prop::collection::vec((prop::collection::vec(step_strategy(), 1..8), 0usize..6, prop::option::of(20u64..400)), 1..8),
        summary_tokens in 60u64..1_000,
    ) {
        let mut history = vec![Message::system("You are helpful.")];
        let mut latest = String::new();
        let mut folded = 0;
        for (n, (steps, keep_recent, fit_tokens)) in parts.into_iter().enumerate() {
            let mut request = Message::user(format!("request {n}: never skip a step"));
            latest = request.text();
            if n % 2 == 1 {
                request.content.push(Block::text("with a second part"));
            }
            history.push(request);
            for m in build_history(false, &steps).into_iter().skip(1) {
                let is_follow_up = m.role == Role::User && !m.content.iter().any(|b| matches!(b, Block::ToolResult { .. }));
                if is_follow_up {
                    latest = m.text();
                }
                history.push(m);
            }

            let r = compact_with(&history, &CompactionPlan { keep_recent, request: Some(&latest), summary_tokens, fit_tokens });
            folded += r.dropped_messages;
            prop_assert_eq!(history.len() - r.dropped_messages, r.messages.len());
            history = r.messages;

            let texts: Vec<&str> = history.iter().filter(|m| m.role == Role::User).flat_map(|m| &m.content).filter_map(|b| b.as_text()).collect();
            prop_assert!(texts.contains(&latest.as_str()), "the latest request {:?} is gone: {:?}", latest, texts);
            let summaries: Vec<&&str> = texts.iter().filter(|t| t.starts_with("[compacted] ")).collect();
            prop_assert_eq!(summaries.len(), usize::from(folded > 0));
            if r.dropped_messages > 0 {
                let marker = format!("[compacted] {folded} earlier messages");
                prop_assert!(summaries[0].starts_with(&marker), "{} in {}", marker, summaries[0]);
                // Nothing but the goal is left when even that is over the limit.
                prop_assert!(estimate_text_tokens(&r.checkpoint.render()) <= summary_tokens.max(120), "{}", r.checkpoint.render());
                prop_assert_eq!(&r.checkpoint.goal, &latest);
            }
            for (i, m) in history.iter().enumerate() {
                for b in &m.content {
                    if let Block::ToolResult { call_id, .. } = b {
                        prop_assert!(history[i - 1].content.iter().any(|c| matches!(c, Block::ToolCall { id, .. } if id == call_id)), "orphan {}", call_id);
                    }
                }
            }
        }
        prop_assert_eq!(tea_context::compact::current_request(&history), latest);
    }

    #[test]
    fn prop_inv_r_19_token_meter_stays_in_bounds_and_ignores_zero_samples(
        samples in prop::collection::vec((0u64..2_000_000, 0u64..2_000_000), 0..12),
    ) {
        let msgs = vec![Message::system("sys"), Message::user("hello 世界")];
        let raw = estimate_messages_tokens(&msgs);
        let mut meter = TokenMeter::new();
        prop_assert!((meter.correction() - 1.0).abs() < f64::EPSILON);
        for (estimated, reported) in samples {
            let before = meter.correction();
            meter.observe(estimated, reported);
            if estimated == 0 || reported == 0 {
                prop_assert!((meter.correction() - before).abs() < f64::EPSILON, "zero sample must not change the correction");
            }
            prop_assert!(meter.correction() >= 0.25 && meter.correction() <= 4.0, "correction {} out of bounds", meter.correction());
            let expected = ((raw as f64) * meter.correction()).ceil() as u64;
            prop_assert_eq!(meter.estimate(&msgs), expected);
        }
    }

    #[test]
    fn prop_inv_r_18_input_budget_is_exact_saturating_sub(window in 0u64..200_000, reserve in 0u64..100_000, safety in 0u64..10_000) {
        let b = input_budget(window, reserve, safety);
        let expected = window.saturating_sub(reserve).saturating_sub(safety);
        prop_assert_eq!(b, expected);
        prop_assert!(b <= window);
        if reserve.saturating_add(safety) <= window {
            prop_assert_eq!(b + reserve + safety, window);
        } else {
            prop_assert_eq!(b, 0);
        }
    }

    #[test]
    fn prop_estimate_text_monotone_and_bounded(s in ".*", t in ".*") {
        let joint = format!("{s}{t}");
        let a = tea_context::estimate_text_tokens(&s);
        let b = tea_context::estimate_text_tokens(&t);
        let j = tea_context::estimate_text_tokens(&joint);
        // Adding text never reduces the estimate and the result is never more
        // than one token per character.
        prop_assert!(j >= a && j >= b && j <= a + b + 1);
        prop_assert!(a <= s.chars().count() as u64);
    }
}

#[test]
fn inv_r_43_compact_with_zero_keep_recent_does_not_panic() {
    let msgs = vec![Message::system("sys"), Message::user("fix the build"), Message::user("follow-up"), Message::assistant(vec![Block::text("ok")])];
    let r = compact(&msgs, 0);
    assert!(r.changed);
    assert_eq!(r.dropped_messages, 2, "all messages after the task message are folded");
    assert_eq!(r.messages.len(), 2, "system + task-with-summary");
    assert!(r.messages[1].text().contains("[compacted]"));
}

struct InvTempDir {
    path: std::path::PathBuf,
}

impl InvTempDir {
    fn new(tag: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-context-inv-{tag}-{}-{nanos}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        InvTempDir { path }
    }
}

impl Drop for InvTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn write_skill(root: &std::path::Path, dir: &str, name: &str, desc: &str) {
    let d = root.join(dir);
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("SKILL.md"), format!("---\nname: {name}\ndescription: {desc}\n---\nbody\n")).unwrap();
}

#[test]
fn inv_r_33_skill_discovery_is_deterministic_deduped_project_first_and_capped() {
    use tea_context::prompt::{build_segments, discover_skills_in, PromptInputs, MAX_SKILL_INDEX_ENTRIES};
    let tmp = InvTempDir::new("skills");
    let ws = tmp.path.join("ws");
    let cfg = tmp.path.join("cfg");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&cfg).unwrap();

    // Same logical name in several roots: the first root in the fixed order
    // wins (project `.tea` > `.claude` > `.agents` > `.dsh` > global).
    write_skill(&ws, ".tea/skills/same", "dup", "from tea");
    write_skill(&ws, ".claude/skills/other", "dup", "from claude");
    write_skill(&ws, ".agents/skills/third", "dup", "from agents");
    write_skill(&cfg, "skills/global-dup", "dup", "from global");
    write_skill(&cfg, "skills/zzz-global", "zzz_global", "G");
    write_skill(&ws, ".claude/skills/alpha", "alpha", "A");
    write_skill(&ws, ".tea/skills/zeta", "zeta", "Z");
    // A directory without SKILL.md is ignored.
    std::fs::create_dir_all(ws.join(".tea/skills/not_a_skill")).unwrap();

    let got = discover_skills_in(&ws, &cfg);
    assert_eq!(got, discover_skills_in(&ws, &cfg), "discovery is deterministic");
    assert_eq!(
        got,
        vec![
            ("alpha".to_string(), "A".to_string()),
            ("dup".to_string(), "from tea".to_string()),
            ("zeta".to_string(), "Z".to_string()),
            ("zzz_global".to_string(), "G".to_string()),
        ],
        "deduped by name, project-first, sorted by name"
    );
    let mut names: Vec<&str> = got.iter().map(|(n, _)| n.as_str()).collect();
    let sorted = {
        let mut s = names.clone();
        s.sort_unstable();
        s
    };
    assert_eq!(names, sorted, "output sorted by name");
    names.dedup();
    assert_eq!(names.len(), got.len(), "no duplicate names");

    // The system-prompt index caps at MAX_SKILL_INDEX_ENTRIES after sorting.
    let mut skills: Vec<(String, String)> = (0..MAX_SKILL_INDEX_ENTRIES + 6).map(|i| (format!("skill_{i:02}"), "d".to_string())).collect();
    skills.reverse(); // unsorted input must still keep the first names lexicographically
    let inputs = PromptInputs { base: "base".into(), skills, ..Default::default() };
    let seg = build_segments(&inputs);
    assert!(seg.l2_skills.contains("skill_00"), "{}", seg.l2_skills);
    assert!(seg.l2_skills.contains(&format!("skill_{:02}", MAX_SKILL_INDEX_ENTRIES - 1)));
    assert!(!seg.l2_skills.contains(&format!("skill_{:02}", MAX_SKILL_INDEX_ENTRIES)), "cap enforced after sort");
    assert!(!seg.l2_skills.contains(&format!("skill_{:02}", MAX_SKILL_INDEX_ENTRIES + 5)));
}
