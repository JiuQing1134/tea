//! Property tests for Team board embedded-seq consistency (INV-R-27) and
//! board log invariants (INV-R-25/26). No proptest-regressions files.

use proptest::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tea_team::{Board, BoardState, MemberJoin, NewTask, TaskPatch};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 16, max_shrink_iters: 512, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-team-inv-{tag}-{}-{nanos}-{n}", std::process::id()));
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

const MEMBERS: [&str; 3] = ["alice", "bob", "codex:ext"];

#[derive(Debug, Clone)]
enum Op {
    Join(u8),
    TaskCreate(u8, u8),
    Comment(u8),
    UpdateNote(u8),
    Message(u8, u8, u8),
    MarkRead(u8),
}

fn op_strategy() -> impl Strategy<Value = Op> {
    prop_oneof![
        (0u8..3).prop_map(Op::Join),
        (0u8..3, 0u8..4).prop_map(|(a, n)| Op::TaskCreate(a, n)),
        (0u8..3).prop_map(Op::Comment),
        (0u8..3).prop_map(Op::UpdateNote),
        (0u8..3, 0u8..3, 0u8..3).prop_map(|(f, t, n)| Op::Message(f, t, n)),
        (0u8..3).prop_map(Op::MarkRead),
    ]
}

fn join(id: &str) -> MemberJoin {
    MemberJoin {
        member_id: id.to_string(),
        vendor: "claude".to_string(),
        name: format!("Member {id}"),
        attached: true,
        session_key: None,
        session_id: None,
        cwd: None,
        branch: None,
        worktree: None,
    }
}

fn new_task(title: &str) -> NewTask {
    NewTask { title: title.to_string(), description: String::new(), deps: Vec::new(), priority: None, tags: Vec::new(), files: Vec::new() }
}

fn read_lines(path: &Path) -> Vec<serde_json::Value> {
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    text.lines().filter(|l| !l.trim().is_empty()).map(|l| serde_json::from_str::<serde_json::Value>(l).expect("board line is JSON")).collect()
}

fn log_bytes(board: &Board) -> Vec<u8> {
    std::fs::read(board.dir().join("board.jsonl")).unwrap_or_default()
}

/// Apply one op; returns the most recent task id if one was created.
fn apply_op(board: &Board, op: &Op, last_task: Option<String>) -> Option<String> {
    match *op {
        Op::Join(i) => {
            board.join_member(&join(MEMBERS[i as usize])).unwrap();
            last_task
        }
        Op::TaskCreate(a, n) => {
            let t = board.task_create(MEMBERS[a as usize], &new_task(&format!("task {n}"))).unwrap();
            // Embedded seq equals the envelope seq of the task/created event.
            let lines = read_lines(&board.dir().join("board.jsonl"));
            let line = lines.iter().rev().find(|l| l["kind"] == "task/created" && l["data"]["id"] == t.id.as_str()).expect("task/created line");
            assert_eq!(t.created_seq, line["seq"].as_u64().unwrap());
            Some(t.id)
        }
        Op::Comment(a) => {
            let tid = match last_task {
                Some(t) => t,
                None => board.task_create(MEMBERS[a as usize], &new_task("implicit task")).unwrap().id,
            };
            let t = board.task_comment(MEMBERS[a as usize], &tid, "comment body").unwrap();
            let last = t.comments.last().expect("comment appended");
            let lines = read_lines(&board.dir().join("board.jsonl"));
            let line = lines.last().expect("board has lines");
            assert_eq!(line["kind"], "task/comment");
            assert_eq!(last.seq, line["seq"].as_u64().unwrap(), "Comment.seq equals its task/comment envelope seq");
            Some(tid)
        }
        Op::UpdateNote(a) => {
            let actor = MEMBERS[a as usize];
            let t = board.task_create(actor, &new_task("note task")).unwrap();
            let patch = TaskPatch { note: Some("a note".into()), ..Default::default() };
            let updated = board.task_update(actor, &t.id, 1, &patch).unwrap();
            let line = read_lines(&board.dir().join("board.jsonl")).into_iter().rev().find(|l| l["kind"] == "task/updated").expect("task/updated line");
            let last = updated.comments.last().expect("note comment");
            assert_eq!(last.seq, line["seq"].as_u64().unwrap(), "note Comment.seq equals the task/updated envelope seq");
            Some(updated.id)
        }
        Op::Message(f, t, n) => {
            let from = MEMBERS[f as usize];
            let to = if f == t { None } else { Some(MEMBERS[t as usize]) };
            let msg = board.message_send(from, to, &format!("msg {n}"), "note", &[]).unwrap();
            let lines = read_lines(&board.dir().join("board.jsonl"));
            let line = lines.iter().rev().find(|l| l["kind"] == "message/sent").expect("message/sent line");
            assert_eq!(msg.seq, line["seq"].as_u64().unwrap(), "BoardMessage.seq equals its message/sent envelope seq");
            last_task
        }
        Op::MarkRead(i) => {
            let cur = board.snapshot().unwrap().last_seq;
            board.mark_read(MEMBERS[i as usize], cur).unwrap();
            last_task
        }
    }
}

fn check_lines(lines: &[serde_json::Value], from_seq: u64) {
    for (i, line) in lines.iter().enumerate() {
        assert_eq!(line["seq"].as_u64(), Some(i as u64 + 1), "seqs consecutive from 1: {line}");
    }
    for line in lines.iter().skip(from_seq as usize) {
        let seq = line["seq"].as_u64().unwrap();
        let data = &line["data"];
        match line["kind"].as_str().unwrap() {
            "member/joined" => assert_eq!(data["joined_seq"].as_u64(), Some(seq), "Member.joined_seq must equal envelope seq {seq}: {line}"),
            "task/created" => assert_eq!(data["created_seq"].as_u64(), Some(seq), "Task.created_seq must equal envelope seq {seq}: {line}"),
            "task/comment" => {
                let last = data["comments"].as_array().and_then(|c| c.last()).expect("comment payload");
                assert_eq!(last["seq"].as_u64(), Some(seq), "Comment.seq must equal envelope seq {seq}: {line}");
            }
            "task/updated" => {
                if let Some(last) = data["comments"].as_array().and_then(|c| c.last()) {
                    // A note added by this update carries the update's seq; older comments keep smaller seqs.
                    assert!(last["seq"].as_u64().unwrap() <= seq, "comment seq must not exceed carrying event seq: {line}");
                }
            }
            "message/sent" => assert_eq!(data["seq"].as_u64(), Some(seq), "BoardMessage.seq must equal envelope seq {seq}: {line}"),
            _ => {}
        }
    }
}

fn check_state_against_lines(state: &BoardState, lines: &[serde_json::Value]) {
    assert_eq!(state.last_seq, lines.len() as u64, "last_seq equals committed line count");
    for (id, member) in &state.members {
        let join_line = lines
            .iter()
            .rev()
            .find(|l| l["kind"] == "member/joined" && l["data"]["member_id"] == id.as_str())
            .unwrap_or_else(|| panic!("member {id} has no member/joined event"));
        assert_eq!(member.joined_seq, join_line["seq"].as_u64().unwrap(), "snapshot Member.joined_seq matches its join event");
    }
    for (id, task) in &state.tasks {
        let created = lines
            .iter()
            .rev()
            .find(|l| l["kind"] == "task/created" && l["data"]["id"] == id.as_str())
            .unwrap_or_else(|| panic!("task {id} has no task/created event"));
        assert_eq!(task.created_seq, created["seq"].as_u64().unwrap(), "snapshot Task.created_seq matches its created event");
        for c in &task.comments {
            let line = lines.get(c.seq.saturating_sub(1) as usize).unwrap_or_else(|| panic!("comment seq {} beyond log", c.seq));
            let kind = line["kind"].as_str().unwrap();
            assert!(matches!(kind, "task/comment" | "task/updated"), "comment seq {} points at {kind}", c.seq);
            assert_eq!(line["data"]["id"], id.as_str());
            let carries = line["data"]["comments"]
                .as_array()
                .unwrap()
                .iter()
                .any(|x| x["seq"].as_u64() == Some(c.seq) && x["text"] == c.text.as_str() && x["actor"] == c.actor.as_str());
            assert!(carries, "comment {c:?} is carried by line seq {}: {line}", c.seq);
        }
    }
    for m in &state.messages {
        let line = lines.get(m.seq.saturating_sub(1) as usize).unwrap_or_else(|| panic!("message seq {} beyond log", m.seq));
        assert_eq!(line["kind"], "message/sent");
        assert_eq!(line["data"]["seq"].as_u64(), Some(m.seq));
        assert_eq!(line["data"]["id"], m.id.as_str());
        assert_eq!(line["data"]["text"], m.text.as_str());
    }
    for (member, cursor) in &state.read_cursors {
        if *cursor == 0 {
            continue;
        }
        let line = lines.iter().rev().find(|l| l["kind"] == "message/read" && l["data"]["member_id"] == member.as_str()).expect("message/read line");
        assert_eq!(line["data"]["last_seq"].as_u64(), Some(*cursor), "read cursor matches last message/read event");
    }
}

#[test]
fn inv_r_27_embedded_seqs_match_envelopes_including_ensure_actor_batches() {
    let dir = TempDir::new("seqs");
    let board = Board::open(dir.path().join("board")).unwrap();
    // Task creation by an unknown actor auto-joins it in the same batch
    // (ensure_actor prepends `member/joined`), shifting the task's seq.
    let t = board.task_create("codex:ext", &new_task("auto-joined task")).unwrap();
    let lines = read_lines(&board.dir().join("board.jsonl"));
    assert_eq!(lines[0]["kind"], "team/created");
    assert_eq!(lines[1]["kind"], "member/joined");
    assert_eq!(lines[2]["kind"], "task/created");
    assert_eq!(lines[1]["seq"], 2);
    assert_eq!(lines[1]["data"]["joined_seq"], 2, "Member.joined_seq must account for the prepended join");
    assert_eq!(lines[2]["seq"], 3);
    assert_eq!(t.created_seq, 3, "Task.created_seq must account for the prepended join");
    check_lines(&lines, 0);
    let state = board.snapshot().unwrap();
    check_state_against_lines(&state, &lines);
    let _ = std::fs::remove_dir_all(dir.path());
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_inv_r_27_board_ops_keep_embedded_seqs_and_log_model_consistent(ops in prop::collection::vec(op_strategy(), 0..10)) {
        let dir = TempDir::new("model");
        let board = Board::open(dir.path().join("board")).unwrap();
        let mut last_task: Option<String> = None;
        let mut prev_bytes: Vec<u8> = Vec::new();
        for op in &ops {
            let before = board.snapshot().unwrap();
            last_task = apply_op(&board, op, last_task);
            let bytes = log_bytes(&board);
            prop_assert!(bytes.starts_with(&prev_bytes), "board log is append-only");
            prev_bytes = bytes;
            let lines = read_lines(&board.dir().join("board.jsonl"));
            check_lines(&lines, before.last_seq);
            let after = board.snapshot().unwrap();
            check_state_against_lines(&after, &lines);
            prop_assert_eq!(after.last_seq, lines.len() as u64);
            prop_assert!(after.last_seq >= before.last_seq);
        }
    }
}
