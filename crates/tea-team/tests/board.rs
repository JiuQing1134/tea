//! Integration tests for the Tea Team board: storage roundtrip, members,
//! tasks with optimistic revisions, inbox/read cursors, torn-tail recovery,
//! concurrent appends, project keys, discovery and git-worktree resolution.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tea_team::*;

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-team-test-{tag}-{}-{nanos}-{n}", std::process::id()));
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

fn temp_board(tag: &str) -> (TempDir, Board) {
    let dir = TempDir::new(tag);
    let board = Board::open(dir.path().join("team")).expect("open board");
    (dir, board)
}

fn join(id: &str, name: &str) -> MemberJoin {
    MemberJoin {
        member_id: id.to_string(),
        vendor: "claude".to_string(),
        name: name.to_string(),
        attached: true,
        session_key: None,
        session_id: None,
        cwd: None,
        branch: None,
        worktree: None,
    }
}

fn task(title: &str) -> NewTask {
    NewTask { title: title.to_string(), description: String::new(), deps: Vec::new(), priority: None, tags: Vec::new(), files: Vec::new() }
}

fn read_lines(path: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(path).expect("read board log");
    assert!(text.ends_with('\n'), "log must end with a newline: {:?}", &text[text.len().saturating_sub(40)..]);
    text.lines().map(|l| serde_json::from_str::<Value>(l).expect("each line is valid JSON")).collect()
}

fn board_lines(board: &Board) -> Vec<Value> {
    read_lines(&board.dir().join("board.jsonl"))
}

fn ids(messages: &[BoardMessage]) -> Vec<&str> {
    messages.iter().map(|m| m.id.as_str()).collect()
}

fn is_hex8(s: &str) -> bool {
    s.len() == 8 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

// ---------------------------------------------------------------------------
// 1. Append + projection roundtrip
// ---------------------------------------------------------------------------

#[test]
fn append_and_project_roundtrip() {
    let (dir, board) = temp_board("roundtrip");

    // A freshly opened board is empty: nothing is written until the first mutation.
    let empty = board.snapshot().unwrap();
    assert_eq!(empty, BoardState::default());
    assert_eq!(empty.last_seq, 0);
    assert!(board.tail_events(0, 10).unwrap().is_empty());
    assert!(!board.dir().join("board.jsonl").exists(), "open does not write a log");

    // join -> team/created (seq 1) + member/joined (seq 2)
    let alice = board.join_member(&join("alice", "Alice")).unwrap();
    assert_eq!(alice.member_id, "alice");
    assert_eq!(alice.vendor, "claude");
    assert!(alice.attached);
    assert!(board.dir().join("board.lock").exists(), "lock file appears on first mutation");
    assert_eq!(alice.status, MemberStatus::Idle);
    assert_eq!(alice.joined_seq, 2);
    assert!(alice.last_activity_at.is_some());

    // task create by user -> seq 3
    let created = board.task_create(USER_MEMBER, &task("Ship board")).unwrap();
    assert_eq!(created.id, "T-1");
    assert_eq!(created.status, TaskStatus::Todo);
    assert_eq!(created.priority, "normal");
    assert_eq!(created.rev, 1);
    assert_eq!(created.created_by, USER_MEMBER);
    assert_eq!(created.created_seq, 3);
    assert_eq!(created.owner, None);
    assert!(created.comments.is_empty());

    // update -> seq 4
    let patch = TaskPatch {
        status: Some(TaskStatus::InProgress),
        owner: Some(Some("alice".to_string())),
        tags: Some(vec!["team".to_string()]),
        files: Some(vec!["crates/tea-team/src/lib.rs".to_string()]),
        ..Default::default()
    };
    let updated = board.task_update("alice", "T-1", 1, &patch).unwrap();
    assert_eq!(updated.rev, 2);
    assert_eq!(updated.status, TaskStatus::InProgress);
    assert_eq!(updated.owner.as_deref(), Some("alice"));

    // comment -> seq 5 (does not bump rev)
    let commented = board.task_comment("alice", "T-1", "on it").unwrap();
    assert_eq!(commented.rev, 2);
    assert_eq!(commented.comments.len(), 1);
    assert_eq!(commented.comments[0].actor, "alice");
    assert_eq!(commented.comments[0].text, "on it");
    assert_eq!(commented.comments[0].seq, 5);

    // message -> seq 6
    let msg = board.message_send("alice", None, "starting T-1", "status", &["T-1".to_string()]).unwrap();
    assert_eq!(msg.id, "M-1");
    assert_eq!(msg.from, "alice");
    assert_eq!(msg.to, None);
    assert_eq!(msg.kind, "status");
    assert_eq!(msg.refs, vec!["T-1".to_string()]);
    assert_eq!(msg.seq, 6);

    let snap = board.snapshot().unwrap();
    assert_eq!(snap.last_seq, 6);
    assert_eq!(snap.members.len(), 1);
    assert!(!snap.members.contains_key(USER_MEMBER), "USER_MEMBER is not auto-joined");
    assert_eq!(snap.members["alice"].name, "Alice");
    assert_eq!(snap.tasks.len(), 1);
    assert_eq!(snap.tasks["T-1"], commented, "task_comment returns the full updated task");
    assert_eq!(comments_of(&snap), 1);
    assert_eq!(snap.messages, vec![msg.clone()]);
    assert_eq!(snap.task_counter, 1);
    assert_eq!(snap.message_counter, 1);
    assert!(snap.read_cursors.is_empty());

    // Raw envelope shape.
    let lines = board_lines(&board);
    assert_eq!(lines.len(), 6);
    let expected_kinds = ["team/created", "member/joined", "task/created", "task/updated", "task/comment", "message/sent"];
    for (i, (line, kind)) in lines.iter().zip(expected_kinds).enumerate() {
        let obj = line.as_object().expect("envelope is an object");
        assert_eq!(obj.len(), 5, "envelope has exactly seq/ts/actor/kind/data: {line}");
        assert_eq!(line["seq"], json!(i as u64 + 1));
        assert!(line["ts"].as_str().is_some_and(|s| !s.is_empty()));
        assert_eq!(line["kind"], json!(kind));
        assert!(line["data"].is_object(), "data must be an object: {line}");
    }
    assert_eq!(lines[0]["actor"], json!(USER_MEMBER));
    assert_eq!(lines[1]["actor"], json!("alice"));
    assert_eq!(lines[1]["data"]["joined_seq"], json!(2));
    assert_eq!(lines[2]["data"]["id"], json!("T-1"));
    assert_eq!(lines[3]["data"]["rev"], json!(2));
    assert_eq!(lines[4]["data"]["comments"][0]["text"], json!("on it"));
    assert_eq!(lines[5]["data"]["id"], json!("M-1"));

    // Reopen replays deterministically.
    let reopened = Board::open(board.dir()).unwrap();
    assert_eq!(reopened.snapshot().unwrap(), snap);

    // BoardState itself round-trips through JSON.
    let json_state = serde_json::to_string(&snap).unwrap();
    assert_eq!(serde_json::from_str::<BoardState>(&json_state).unwrap(), snap);

    // tail_events filtering / limits.
    assert_eq!(board.tail_events(0, 100).unwrap().len(), 6);
    let after3: Vec<u64> = board.tail_events(3, 100).unwrap().iter().map(|v| v["seq"].as_u64().unwrap()).collect();
    assert_eq!(after3, vec![4, 5, 6]);
    let first2: Vec<u64> = board.tail_events(0, 2).unwrap().iter().map(|v| v["seq"].as_u64().unwrap()).collect();
    assert_eq!(first2, vec![1, 2]);
    assert!(board.tail_events(6, 10).unwrap().is_empty());
    assert!(board.tail_events(0, 0).unwrap().is_empty());
    assert_eq!(board.tail_events(0, 2).unwrap()[0], lines[0], "tail_events returns the raw envelope values");
    drop(dir);
}

fn comments_of(snap: &BoardState) -> usize {
    snap.tasks.values().map(|t| t.comments.len()).sum()
}

// ---------------------------------------------------------------------------
// 2. Members: join / update / leave
// ---------------------------------------------------------------------------

#[test]
fn join_update_leave_member() {
    let (dir, board) = temp_board("members");

    let mut j = join("bob", "Bob");
    j.vendor = "codex".to_string();
    j.session_key = Some("sk-1".to_string());
    j.session_id = Some("sid-1".to_string());
    j.cwd = Some("/tmp/project".to_string());
    j.branch = Some("main".to_string());
    j.worktree = Some("/w/main".to_string());
    let bob = board.join_member(&j).unwrap();
    assert_eq!(bob.joined_seq, 2);
    assert_eq!(bob.session_key.as_deref(), Some("sk-1"));
    assert_eq!(bob.session_id.as_deref(), Some("sid-1"));
    assert_eq!(bob.branch.as_deref(), Some("main"));
    assert_eq!(bob.worktree.as_deref(), Some("/w/main"));
    assert_eq!(bob.status, MemberStatus::Idle);
    assert_eq!(board.snapshot().unwrap().last_seq, 2);

    // Identical re-join: idempotent, no event, nothing changes.
    assert_eq!(board.join_member(&j).unwrap(), bob);
    assert_eq!(board.snapshot().unwrap().last_seq, 2);

    // Update: status + set fields + clear branch.
    let patch = MemberPatch {
        status: Some(MemberStatus::Working),
        current_task: Some(Some("T-3".to_string())),
        note: Some(Some("n1".to_string())),
        context_summary: Some(Some("cs".to_string())),
        branch: Some(None),
        worktree: Some(Some("/w/other".to_string())),
        name: None,
    };
    let updated = board.update_member("bob", &patch).unwrap();
    assert_eq!(updated.status, MemberStatus::Working);
    assert_eq!(updated.current_task.as_deref(), Some("T-3"));
    assert_eq!(updated.note.as_deref(), Some("n1"));
    assert_eq!(updated.context_summary.as_deref(), Some("cs"));
    assert_eq!(updated.branch, None);
    assert_eq!(updated.worktree.as_deref(), Some("/w/other"));
    assert_eq!(updated.name, "Bob");
    assert_eq!(updated.joined_seq, 2, "joined_seq is stable");
    assert_eq!(board.snapshot().unwrap().last_seq, 3);

    // Re-join with new name/session, attached=false (observed scan): updates
    // name/session fields, never resets status, never downgrades attached.
    j.name = "Robert".to_string();
    j.session_id = Some("sid-2".to_string());
    j.attached = false;
    let rejoined = board.join_member(&j).unwrap();
    assert_eq!(rejoined.name, "Robert");
    assert_eq!(rejoined.session_id.as_deref(), Some("sid-2"));
    assert!(rejoined.attached);
    assert_eq!(rejoined.status, MemberStatus::Working);
    assert_eq!(rejoined.current_task.as_deref(), Some("T-3"));
    assert_eq!(board.snapshot().unwrap().last_seq, 4);

    let lines = board_lines(&board);
    assert_eq!(lines[3]["kind"], json!("member/updated"));
    assert_eq!(lines[3]["actor"], json!("bob"));
    assert_eq!(lines[3]["data"]["name"], json!("Robert"));

    // Clearing optional fields with Some(None).
    let clear = MemberPatch { current_task: Some(None), note: Some(None), context_summary: Some(None), ..Default::default() };
    let cleared = board.update_member("bob", &clear).unwrap();
    assert_eq!(cleared.current_task, None);
    assert_eq!(cleared.note, None);
    assert_eq!(cleared.context_summary, None);
    assert_eq!(cleared.status, MemberStatus::Working);
    assert_eq!(board.snapshot().unwrap().last_seq, 5);

    // Errors do not append events.
    assert!(matches!(board.update_member("nobody", &clear), Err(TeamError::NotFound(_))));
    assert!(matches!(board.update_member("bob", &MemberPatch { name: Some("   ".to_string()), ..Default::default() }), Err(TeamError::Invalid(_))));
    assert_eq!(board.snapshot().unwrap().last_seq, 5);

    // Leave: status Offline + member/left event.
    board.leave_member("bob", "end of shift").unwrap();
    let snap = board.snapshot().unwrap();
    assert_eq!(snap.last_seq, 6);
    assert_eq!(snap.members["bob"].status, MemberStatus::Offline);
    assert_eq!(snap.members["bob"].current_task, None);
    let lines = board_lines(&board);
    assert_eq!(lines[5]["kind"], json!("member/left"));
    assert_eq!(lines[5]["actor"], json!("bob"));
    assert_eq!(lines[5]["data"]["member_id"], json!("bob"));
    assert_eq!(lines[5]["data"]["reason"], json!("end of shift"));

    assert!(matches!(board.leave_member("nobody", "x"), Err(TeamError::NotFound(_))));
    assert_eq!(board.snapshot().unwrap().last_seq, 6);

    // is_member
    assert!(board.is_member("bob").unwrap());
    assert!(!board.is_member("nobody").unwrap());
    assert!(!board.is_member(USER_MEMBER).unwrap());

    // Reopen keeps Offline status.
    let reopened = Board::open(board.dir()).unwrap();
    assert_eq!(reopened.snapshot().unwrap(), snap);
    drop(dir);
}

#[test]
fn join_upgrades_observed_member_without_resetting_status() {
    let (_dir, board) = temp_board("upgrade");

    let mut j = join("charlie", "");
    j.vendor = "  ".to_string();
    j.attached = false;
    let observed = board.join_member(&j).unwrap();
    assert!(!observed.attached);
    assert_eq!(observed.vendor, "unknown");
    assert_eq!(observed.name, "charlie", "blank name falls back to member id");
    assert_eq!(observed.joined_seq, 2);

    let before = board.snapshot().unwrap().last_seq;
    board.update_member("charlie", &MemberPatch { status: Some(MemberStatus::Blocked), ..Default::default() }).unwrap();

    j.vendor = "claude".to_string();
    j.name = "Charlie".to_string();
    j.attached = true;
    j.session_key = Some("ck".to_string());
    let upgraded = board.join_member(&j).unwrap();
    assert!(upgraded.attached);
    assert_eq!(upgraded.vendor, "claude");
    assert_eq!(upgraded.name, "Charlie");
    assert_eq!(upgraded.session_key.as_deref(), Some("ck"));
    assert_eq!(upgraded.status, MemberStatus::Blocked, "explicit join must not reset status");
    assert_eq!(board.snapshot().unwrap().last_seq, before + 2, "update + upgraded join");

    // An identical explicit re-join is a no-op again.
    let seq = board.snapshot().unwrap().last_seq;
    assert_eq!(board.join_member(&j).unwrap(), upgraded);
    assert_eq!(board.snapshot().unwrap().last_seq, seq);
}

// ---------------------------------------------------------------------------
// 3. Tasks: create / claim / update / rev conflict / comment / done
// ---------------------------------------------------------------------------

#[test]
fn task_lifecycle_revision_conflict_and_comments() {
    let (_dir, board) = temp_board("tasks");

    // Unknown actor is auto-joined as an observed member before the task event.
    // (Dependencies must reference existing tasks; see the dependency tests.)
    let new = NewTask {
        title: "  Initial title  ".to_string(),
        description: "desc".to_string(),
        deps: vec![],
        priority: Some("high".to_string()),
        tags: vec!["a".to_string()],
        files: vec!["src/lib.rs".to_string()],
    };
    let created = board.task_create("alice", &new).unwrap();
    assert_eq!(created.id, "T-1");
    assert_eq!(created.title, "Initial title", "title is trimmed");
    assert_eq!(created.description, "desc");
    assert_eq!(created.status, TaskStatus::Todo);
    assert_eq!(created.owner, None);
    assert!(created.deps.is_empty());
    assert_eq!(created.priority, "high");
    assert_eq!(created.tags, vec!["a".to_string()]);
    assert_eq!(created.files, vec!["src/lib.rs".to_string()]);
    assert_eq!(created.result, None);
    assert_eq!(created.created_by, "alice");
    assert_eq!(created.created_seq, 3);
    assert_eq!(created.rev, 1);
    assert!(created.comments.is_empty());

    let snap = board.snapshot().unwrap();
    assert_eq!(snap.last_seq, 3);
    let alice = &snap.members["alice"];
    assert!(!alice.attached);
    assert_eq!(alice.vendor, "observed");
    assert_eq!(alice.name, "alice");
    assert_eq!(alice.status, MemberStatus::Idle);
    assert_eq!(alice.joined_seq, 2);
    assert!(alice.last_activity_at.is_some());

    // Claim ownership via Some(Some(actor)).
    let claim = TaskPatch { owner: Some(Some("alice".to_string())), ..Default::default() };
    let claimed = board.task_update("alice", "T-1", 1, &claim).unwrap();
    assert_eq!(claimed.rev, 2);
    assert_eq!(claimed.owner.as_deref(), Some("alice"));

    // Stale revision -> RevConflict carrying the current task; unknown actor
    // "bob" is NOT auto-joined because nothing was mutated.
    let err = board.task_update("bob", "T-1", 1, &TaskPatch { status: Some(TaskStatus::InProgress), ..Default::default() }).unwrap_err();
    match err {
        TeamError::RevConflict { task_id, expected_rev, current_rev, current } => {
            assert_eq!(task_id, "T-1");
            assert_eq!(expected_rev, 1);
            assert_eq!(current_rev, 2);
            assert_eq!(*current, claimed);
        }
        other => panic!("expected RevConflict, got {other:?}"),
    }
    let snap = board.snapshot().unwrap();
    assert_eq!(snap.last_seq, 4, "conflict appends nothing");
    assert!(!snap.members.contains_key("bob"), "failed update does not auto-join the actor");

    // Full update on the current revision.
    let full = TaskPatch {
        title: Some("  Updated title  ".to_string()),
        description: Some("new desc".to_string()),
        status: Some(TaskStatus::InProgress),
        deps: Some(vec![]),
        priority: Some("low".to_string()),
        tags: Some(vec!["x".to_string(), "y".to_string()]),
        files: Some(vec!["a.rs".to_string()]),
        result: Some(Some("wip".to_string())),
        ..Default::default()
    };
    let updated = board.task_update("alice", "T-1", 2, &full).unwrap();
    assert_eq!(updated.rev, 3);
    assert_eq!(updated.title, "Updated title");
    assert_eq!(updated.description, "new desc");
    assert_eq!(updated.status, TaskStatus::InProgress);
    assert!(updated.deps.is_empty());
    assert_eq!(updated.priority, "low");
    assert_eq!(updated.tags, vec!["x".to_string(), "y".to_string()]);
    assert_eq!(updated.files, vec!["a.rs".to_string()]);
    assert_eq!(updated.result.as_deref(), Some("wip"));
    assert_eq!(updated.owner.as_deref(), Some("alice"), "omitted owner is kept");
    assert_eq!(board.snapshot().unwrap().last_seq, 5);

    // Comment by the human user: no member record created, no rev bump.
    let commented = board.task_comment(USER_MEMBER, "T-1", "looks good").unwrap();
    assert_eq!(commented.rev, 3, "comments do not bump rev");
    assert_eq!(commented.comments.len(), 1);
    assert_eq!(commented.comments[0].actor, USER_MEMBER);
    assert_eq!(commented.comments[0].text, "looks good");
    assert_eq!(commented.comments[0].seq, 6);
    assert!(!board.is_member(USER_MEMBER).unwrap());

    // Comment from an unknown agent: auto-join (seq 7) then comment (seq 8).
    let commented = board.task_comment("codex-1", "T-1", "checking").unwrap();
    assert_eq!(commented.rev, 3);
    assert_eq!(commented.comments.len(), 2);
    assert_eq!(commented.comments[1].actor, "codex-1");
    assert_eq!(commented.comments[1].seq, 8);
    let snap = board.snapshot().unwrap();
    assert_eq!(snap.last_seq, 8);
    let codex = &snap.members["codex-1"];
    assert!(!codex.attached);
    assert_eq!(codex.vendor, "observed");
    assert_eq!(codex.joined_seq, 7);

    // Done + result + note (note becomes a comment carrying the update seq).
    let done =
        TaskPatch { status: Some(TaskStatus::Done), result: Some(Some("all green".to_string())), note: Some("finished".to_string()), ..Default::default() };
    let finished = board.task_update("alice", "T-1", 3, &done).unwrap();
    assert_eq!(finished.rev, 4);
    assert_eq!(finished.status, TaskStatus::Done);
    assert_eq!(finished.result.as_deref(), Some("all green"));
    assert_eq!(finished.comments.len(), 3);
    let note = finished.comments.last().unwrap();
    assert_eq!(note.actor, "alice");
    assert_eq!(note.text, "finished");
    assert_eq!(note.seq, 9);
    let lines = board_lines(&board);
    assert_eq!(lines[8]["kind"], json!("task/updated"));
    assert_eq!(lines[8]["data"]["rev"], json!(4));
    assert_eq!(lines[8]["data"]["comments"][2]["seq"], lines[8]["seq"]);
    assert_eq!(lines[8]["data"]["comments"][2]["ts"], lines[8]["ts"]);

    // Clear owner / result with Some(None).
    let clear = TaskPatch { owner: Some(None), result: Some(None), ..Default::default() };
    let cleared = board.task_update(USER_MEMBER, "T-1", 4, &clear).unwrap();
    assert_eq!(cleared.rev, 5);
    assert_eq!(cleared.owner, None);
    assert_eq!(cleared.result, None);
    assert_eq!(cleared.comments.len(), 3, "blank/absent note adds no comment");
    assert_eq!(board.snapshot().unwrap().last_seq, 10);

    // Unknown tasks fail without side effects (even for unknown actors).
    assert!(matches!(board.task_update("alice", "T-99", 1, &patch_default()), Err(TeamError::NotFound(_))));
    assert!(matches!(board.task_update("ghost", "T-99", 1, &patch_default()), Err(TeamError::NotFound(_))));
    assert!(matches!(board.task_comment("ghost", "T-99", "hi"), Err(TeamError::NotFound(_))));
    let snap = board.snapshot().unwrap();
    assert_eq!(snap.last_seq, 10);
    assert!(!snap.members.contains_key("ghost"));

    // A done task is terminal: a normal actor cannot edit it; the human `user`
    // must reopen it explicitly (to todo or in_progress) first.
    let locked = board.task_update("alice", "T-1", 5, &TaskPatch { status: Some(TaskStatus::Review), ..Default::default() }).unwrap_err();
    assert!(matches!(locked, TeamError::Invalid(_)), "{locked:?}");
    let reopened = board.task_update(USER_MEMBER, "T-1", 5, &TaskPatch { status: Some(TaskStatus::InProgress), ..Default::default() }).unwrap();
    assert_eq!(reopened.rev, 6);
    assert_eq!(reopened.status, TaskStatus::InProgress);

    // A later comment does not invalidate an update made against the last rev.
    board.task_comment("codex-1", "T-1", "late note").unwrap();
    let patched = board.task_update("alice", "T-1", 6, &TaskPatch { status: Some(TaskStatus::Review), ..Default::default() }).unwrap();
    assert_eq!(patched.rev, 7);
    assert_eq!(patched.status, TaskStatus::Review);
    assert_eq!(patched.comments.len(), 4);
}

fn patch_default() -> TaskPatch {
    TaskPatch::default()
}

#[test]
fn task_validation_and_boundaries() {
    let (_dir, board) = temp_board("task-validation");
    board.message_send(USER_MEMBER, None, "seed", "note", &[]).unwrap();
    let baseline = board.snapshot().unwrap().last_seq;

    // Invalid creates never append.
    let bad_creates = [
        task("   "),
        task(&"x".repeat(MAX_TITLE_CHARS + 1)),
        NewTask { description: "d".repeat(MAX_DESCRIPTION_BYTES + 1), ..task("ok") },
        NewTask { deps: vec!["T-1".to_string(); MAX_LIST_ITEMS + 1], ..task("ok") },
        NewTask { tags: vec!["t".to_string(); MAX_LIST_ITEMS + 1], ..task("ok") },
        NewTask { files: vec!["f".repeat(MAX_LIST_ITEM_CHARS + 1)], ..task("ok") },
        NewTask { files: vec!["  ".to_string()], ..task("ok") },
        NewTask { priority: Some("urgent".to_string()), ..task("ok") },
        NewTask { deps: vec!["d".repeat(MAX_LIST_ITEM_CHARS + 1)], ..task("ok") },
    ];
    for (i, bad) in bad_creates.iter().enumerate() {
        let err = board.task_create(USER_MEMBER, bad).unwrap_err();
        assert!(matches!(err, TeamError::Invalid(_)), "case {i}: {err:?}");
    }
    assert_eq!(board.snapshot().unwrap().last_seq, baseline, "failed creates append nothing");

    // Exact boundaries are accepted. (Dependencies must reference real tasks;
    // the 32-item deps boundary is covered in the dependency tests below.)
    let big = NewTask {
        title: "t".repeat(MAX_TITLE_CHARS),
        description: "d".repeat(MAX_DESCRIPTION_BYTES),
        deps: vec![],
        priority: Some("low".to_string()),
        tags: vec!["g".repeat(MAX_LIST_ITEM_CHARS); MAX_LIST_ITEMS],
        files: vec!["f".to_string(); MAX_LIST_ITEMS],
    };
    let ok = board.task_create(USER_MEMBER, &big).unwrap();
    assert_eq!(ok.id, "T-1");
    assert_eq!(ok.title.chars().count(), MAX_TITLE_CHARS);
    assert_eq!(ok.description.len(), MAX_DESCRIPTION_BYTES);
    assert!(ok.deps.is_empty());
    assert_eq!(ok.tags[0].chars().count(), MAX_LIST_ITEM_CHARS);
    assert_eq!(ok.priority, "low");

    // Invalid updates/comments never append and never auto-join the actor.
    let rev = ok.rev;
    let bad_patches = [
        TaskPatch { title: Some("   ".to_string()), ..Default::default() },
        TaskPatch { title: Some("x".repeat(MAX_TITLE_CHARS + 1)), ..Default::default() },
        TaskPatch { description: Some("d".repeat(MAX_DESCRIPTION_BYTES + 1)), ..Default::default() },
        TaskPatch { priority: Some("urgent".to_string()), ..Default::default() },
        TaskPatch { deps: Some(vec!["d".to_string(); MAX_LIST_ITEMS + 1]), ..Default::default() },
        TaskPatch { tags: Some(vec!["t".to_string(); MAX_LIST_ITEMS + 1]), ..Default::default() },
        TaskPatch { files: Some(vec!["f".repeat(MAX_LIST_ITEM_CHARS + 1)]), ..Default::default() },
        TaskPatch { result: Some(Some("r".repeat(MAX_RESULT_BYTES + 1))), ..Default::default() },
        TaskPatch { note: Some("n".repeat(MAX_TEXT_BYTES + 1)), ..Default::default() },
        TaskPatch { owner: Some(Some("   ".to_string())), ..Default::default() },
    ];
    let before = board.snapshot().unwrap().last_seq;
    for (i, bad) in bad_patches.iter().enumerate() {
        let err = board.task_update("stranger", &ok.id, rev, bad).unwrap_err();
        assert!(matches!(err, TeamError::Invalid(_)), "case {i}: {err:?}");
    }
    assert!(matches!(board.task_comment("stranger", &ok.id, "  "), Err(TeamError::Invalid(_))));
    assert!(matches!(board.task_comment("stranger", &ok.id, &"c".repeat(MAX_TEXT_BYTES + 1)), Err(TeamError::Invalid(_))));
    let snap = board.snapshot().unwrap();
    assert_eq!(snap.last_seq, before);
    assert!(!snap.members.contains_key("stranger"), "validation failures do not auto-join actors");
    assert_eq!(snap.tasks[&ok.id].rev, rev);

    // Blank note is ignored, blank description is allowed.
    let p = TaskPatch { description: Some(String::new()), note: Some("   ".to_string()), ..Default::default() };
    let after = board.task_update(USER_MEMBER, &ok.id, rev, &p).unwrap();
    assert_eq!(after.rev, rev + 1);
    assert_eq!(after.description, "");
    assert!(after.comments.is_empty());

    // Completion requires an owner, so claim the task as `user` first.
    let owned = board.task_update(USER_MEMBER, &ok.id, after.rev, &TaskPatch { owner: Some(Some(USER_MEMBER.to_string())), ..Default::default() }).unwrap();
    assert_eq!(owned.owner.as_deref(), Some(USER_MEMBER));
    assert_eq!(owned.rev, after.rev + 1);

    // Status roundtrip through update for every variant. Terminal states
    // (cancelled/done) are reopened explicitly by `user` to todo/in_progress.
    let mut expected_rev = owned.rev;
    let walk = [
        TaskStatus::Blocked,
        TaskStatus::Review,
        TaskStatus::InProgress,
        TaskStatus::Cancelled,
        TaskStatus::Todo,
        TaskStatus::InProgress,
        TaskStatus::Done,
        TaskStatus::Todo,
    ];
    for (i, status) in walk.into_iter().enumerate() {
        let t = board.task_update(USER_MEMBER, &ok.id, expected_rev, &TaskPatch { status: Some(status), ..Default::default() }).unwrap();
        assert_eq!(t.status, status);
        assert_eq!(t.rev, expected_rev + 1, "rev bumps once per update ({i})");
        expected_rev = t.rev;
    }
    let snap = board.snapshot().unwrap();
    assert_eq!(snap.tasks[&ok.id].id, "T-1");
    assert_eq!(snap.task_counter, 1);
}

// ---------------------------------------------------------------------------
// 4. Inbox: broadcast + direct + read cursor
// ---------------------------------------------------------------------------

#[test]
fn inbox_broadcast_direct_and_read_cursor() {
    let (dir, board) = temp_board("inbox");
    board.join_member(&join("alice", "Alice")).unwrap();
    board.join_member(&join("bob", "Bob")).unwrap();
    board.join_member(&join("carol", "Carol")).unwrap();
    assert_eq!(board.snapshot().unwrap().last_seq, 4, "created + 3 joins");

    let m1 = board.message_send("alice", None, "all hands", "note", &[]).unwrap();
    let m2 = board.message_send("bob", Some("alice"), "for alice", "question", &["T-1".to_string()]).unwrap();
    let m3 = board.message_send("alice", Some("bob"), "for bob", "", &[]).unwrap();
    let m4 = board.message_send(USER_MEMBER, None, "broadcast from user", "status", &[]).unwrap();
    let m5 = board.message_send("bob", Some("carol"), "for carol", "answer", &[]).unwrap();
    assert_eq!((m1.id.as_str(), m1.seq), ("M-1", 5));
    assert_eq!((m2.id.as_str(), m2.seq), ("M-2", 6));
    assert_eq!((m3.id.as_str(), m3.seq), ("M-3", 7));
    assert_eq!(m3.kind, "note", "empty kind defaults to note");
    assert_eq!((m4.id.as_str(), m4.seq), ("M-4", 8));
    assert_eq!((m5.id.as_str(), m5.seq), ("M-5", 9));
    assert_eq!(m1.to, None);
    assert_eq!(m2.to.as_deref(), Some("alice"));
    assert_eq!(m2.refs, vec!["T-1".to_string()]);

    // Broadcasts + direct, excluding own messages, sorted by seq.
    assert_eq!(ids(&board.inbox("alice", None).unwrap()), vec!["M-2", "M-4"]);
    assert_eq!(ids(&board.inbox("bob", None).unwrap()), vec!["M-1", "M-3", "M-4"]);
    assert_eq!(ids(&board.inbox("carol", None).unwrap()), vec!["M-1", "M-4", "M-5"]);
    // Unknown member: cursor 0, broadcasts only.
    assert_eq!(ids(&board.inbox("dave", None).unwrap()), vec!["M-1", "M-4"]);
    // The user sees broadcasts from others, not their own.
    assert_eq!(ids(&board.inbox(USER_MEMBER, None).unwrap()), vec!["M-1"]);

    // mark_read advances the cursor and emits message/read.
    board.mark_read("alice", m2.seq).unwrap();
    let snap = board.snapshot().unwrap();
    assert_eq!(snap.last_seq, 10);
    assert_eq!(snap.read_cursors.get("alice"), Some(&6));
    let lines = board_lines(&board);
    assert_eq!(lines[9]["kind"], json!("message/read"));
    assert_eq!(lines[9]["actor"], json!("alice"));
    assert_eq!(lines[9]["data"], json!({"member_id": "alice", "last_seq": 6}));
    assert_eq!(ids(&board.inbox("alice", None).unwrap()), vec!["M-4"]);
    // Explicit `since` overrides the cursor.
    assert_eq!(ids(&board.inbox("alice", Some(0)).unwrap()), vec!["M-2", "M-4"]);
    assert_eq!(ids(&board.inbox("alice", Some(m2.seq - 1)).unwrap()), vec!["M-2", "M-4"]);
    assert_eq!(ids(&board.inbox("alice", Some(m2.seq)).unwrap()), vec!["M-4"]);
    assert!(board.inbox("alice", Some(m4.seq)).unwrap().is_empty());

    // Cursor never moves backwards (no event emitted).
    board.mark_read("alice", m1.seq).unwrap();
    assert_eq!(board.snapshot().unwrap().last_seq, 10);
    assert_eq!(board.snapshot().unwrap().read_cursors["alice"], 6);

    // Marking past the board tail clamps to last_seq.
    board.mark_read("alice", 999_999).unwrap();
    let snap = board.snapshot().unwrap();
    assert_eq!(snap.last_seq, 11);
    assert_eq!(snap.read_cursors["alice"], 10);
    assert!(board.inbox("alice", None).unwrap().is_empty());
    assert_eq!(board_lines(&board)[10]["data"], json!({"member_id": "alice", "last_seq": 10}));

    // New direct message after the clamped cursor is delivered.
    let m6 = board.message_send("bob", Some("alice"), "after", "note", &[]).unwrap();
    assert_eq!((m6.id.as_str(), m6.seq), ("M-6", 12));
    assert_eq!(ids(&board.inbox("alice", None).unwrap()), vec!["M-6"]);

    // mark_read(0) is a no-op (cursor cannot go below 0).
    board.mark_read("bob", 0).unwrap();
    assert_eq!(board.snapshot().unwrap().last_seq, 12);
    assert_eq!(board.snapshot().unwrap().read_cursors.get("bob"), None);

    // mark_read is permissive for an unknown member id (records the cursor).
    board.mark_read("zoe", 5).unwrap();
    let snap = board.snapshot().unwrap();
    assert_eq!(snap.last_seq, 13);
    assert_eq!(snap.read_cursors["zoe"], 5);
    assert!(!snap.members.contains_key("zoe"));
    assert_eq!(ids(&board.inbox("zoe", None).unwrap()), vec!["M-4"], "broadcast M-4 has seq 8 > 5");

    // Reopen: cursors and messages replay identically.
    assert_eq!(Board::open(board.dir()).unwrap().snapshot().unwrap(), snap);
    drop(dir);
}

// ---------------------------------------------------------------------------
// 5. Message validation + auto-join
// ---------------------------------------------------------------------------

#[test]
fn message_validation_and_auto_join() {
    let (_dir, board) = temp_board("messages");

    let m = board.message_send("ghost", None, "hi", "", &[]).unwrap();
    assert_eq!(m.id, "M-1");
    assert_eq!(m.seq, 3, "team/created (1), observed join (2), message (3)");
    assert_eq!(m.kind, "note");
    assert_eq!(m.to, None);
    let snap = board.snapshot().unwrap();
    let ghost = &snap.members["ghost"];
    assert!(!ghost.attached);
    assert_eq!(ghost.vendor, "observed");
    assert_eq!(ghost.name, "ghost");
    assert_eq!(ghost.status, MemberStatus::Idle);
    assert_eq!(ghost.joined_seq, 2);
    assert!(ghost.last_activity_at.is_some());

    // Sending from USER_MEMBER does not create a member record.
    let from_user = board.message_send(USER_MEMBER, None, "hello team", "note", &[]).unwrap();
    assert_eq!((from_user.id.as_str(), from_user.seq), ("M-2", 4));
    assert!(!board.is_member(USER_MEMBER).unwrap());

    // Validation failures append nothing.
    let before = board.snapshot().unwrap().last_seq;
    assert!(matches!(board.message_send("ghost", None, "", "note", &[]), Err(TeamError::Invalid(_))));
    assert!(matches!(board.message_send("ghost", None, "  \t\n ", "note", &[]), Err(TeamError::Invalid(_))));
    assert!(matches!(board.message_send("ghost", None, &"a".repeat(MAX_TEXT_BYTES + 1), "note", &[]), Err(TeamError::Invalid(_))));
    assert!(matches!(board.message_send("ghost", None, "hi", "chat", &[]), Err(TeamError::Invalid(_))));
    assert!(matches!(board.message_send("  ", None, "hi", "note", &[]), Err(TeamError::Invalid(_))));
    assert!(matches!(board.message_send(&"m".repeat(MAX_MEMBER_ID_CHARS + 1), None, "hi", "note", &[]), Err(TeamError::Invalid(_))));
    assert!(matches!(board.message_send("bad\nid", None, "hi", "note", &[]), Err(TeamError::Invalid(_))));
    assert!(matches!(board.message_send("ghost", Some("bad\nid"), "hi", "note", &[]), Err(TeamError::Invalid(_))));
    assert_eq!(board.snapshot().unwrap().last_seq, before);

    // Exactly 8 KiB is accepted and every documented kind is accepted.
    let big = board.message_send("ghost", Some("alice"), &"a".repeat(MAX_TEXT_BYTES), "question", &[]).unwrap();
    assert_eq!(big.id, "M-3");
    assert_eq!(big.to.as_deref(), Some("alice"));
    let mut seq = big.seq;
    for kind in MESSAGE_KINDS {
        let sent = board.message_send("ghost", None, "kind probe", kind, &["T-1".to_string(), "M-2".to_string()]).unwrap();
        assert_eq!(sent.kind, kind);
        assert_eq!(sent.seq, seq + 1);
        assert_eq!(sent.refs, vec!["T-1".to_string(), "M-2".to_string()]);
        seq = sent.seq;
    }

    // Blank recipient means broadcast; ids are trimmed.
    let m_bc = board.message_send(" ghost ", Some("   "), "broadcast please", "nudge", &[]).unwrap();
    assert_eq!(m_bc.from, "ghost");
    assert_eq!(m_bc.to, None);
    assert_eq!(m_bc.seq, seq + 1);
    let m_direct = board.message_send("ghost", Some(" alice "), "direct", "note", &[]).unwrap();
    assert_eq!(m_direct.to.as_deref(), Some("alice"));

    // Recipients are not auto-joined; ghost is the only member.
    let snap = board.snapshot().unwrap();
    assert_eq!(snap.members.keys().collect::<Vec<_>>(), vec!["ghost"]);
    assert_eq!(snap.message_counter as usize, snap.messages.len());
    assert_eq!(snap.messages.len(), 1 + 1 + 1 + MESSAGE_KINDS.len() + 2);
}

// ---------------------------------------------------------------------------
// 6. Torn last line / corrupt log handling
// ---------------------------------------------------------------------------

#[test]
fn replay_ignores_and_repairs_torn_last_line() {
    let (dir, board) = temp_board("torn");
    board.join_member(&join("alice", "Alice")).unwrap();
    let t = board.task_create("alice", &task("Torn tail")).unwrap();
    board.message_send("alice", None, "before", "note", &[]).unwrap();
    let before = board.snapshot().unwrap();
    assert_eq!(before.last_seq, 4);

    // Simulate a crashed writer: partial JSON line without trailing newline.
    let log = board.dir().join("board.jsonl");
    let torn = br#"{"seq":99,"ts":"2026-01-01T00:00:00Z","actor":"alice","kind":"message/sent","data":{"id":"M-99""#;
    OpenOptions::new().append(true).open(&log).unwrap().write_all(torn).unwrap();

    // Projection ignores the torn line and does not modify the file.
    let len_with_torn = std::fs::metadata(&log).unwrap().len();
    assert_eq!(board.snapshot().unwrap(), before);
    assert_eq!(board.tail_events(0, 100).unwrap().len(), 4);
    assert_eq!(board.tail_events(0, 100).unwrap().last().unwrap()["seq"], json!(4));
    assert_eq!(std::fs::metadata(&log).unwrap().len(), len_with_torn);
    assert_eq!(Board::open(board.dir()).unwrap().snapshot().unwrap(), before);

    // The next writer truncates the torn tail under the lock and appends cleanly.
    let commented = board.task_comment("alice", &t.id, "after torn").unwrap();
    assert_eq!(commented.comments.len(), 1);
    assert_eq!(commented.comments[0].seq, 5);
    let snap = board.snapshot().unwrap();
    assert_eq!(snap.last_seq, 5);
    let lines = board_lines(&board);
    assert_eq!(lines.len(), 5);
    assert_eq!(lines.iter().map(|l| l["seq"].as_u64().unwrap()).collect::<Vec<_>>(), vec![1, 2, 3, 4, 5]);
    assert!(lines.iter().all(|l| l["seq"] != json!(99)));
    assert_eq!(lines[4]["kind"], json!("task/comment"));
    assert_eq!(lines[4]["data"]["comments"][0]["text"], json!("after torn"));
    let raw = std::fs::read(&log).unwrap();
    assert_eq!(raw.last(), Some(&b'\n'));
    drop(dir);

    // File containing only torn bytes behaves like an empty board.
    let dir2 = TempDir::new("torn-only");
    let team2 = dir2.path().join("team");
    std::fs::create_dir_all(&team2).unwrap();
    std::fs::write(team2.join("board.jsonl"), br#"{"seq":1,"ts""#).unwrap();
    let board2 = Board::open(&team2).unwrap();
    assert_eq!(board2.snapshot().unwrap(), BoardState::default());
    let m = board2.message_send(USER_MEMBER, None, "fresh", "note", &[]).unwrap();
    assert_eq!(m.seq, 2);
    let lines2 = board_lines(&board2);
    assert_eq!(lines2.len(), 2);
    assert_eq!(lines2[0]["kind"], json!("team/created"));
    assert_eq!(lines2[1]["kind"], json!("message/sent"));
    assert_eq!(board2.snapshot().unwrap().last_seq, 2);
}

#[test]
fn corrupt_complete_line_and_non_monotonic_seq_report_json_errors() {
    // Corrupt complete line in the middle of the log.
    let (dir, board) = temp_board("corrupt");
    board.message_send(USER_MEMBER, None, "one", "note", &[]).unwrap();
    let log = board.dir().join("board.jsonl");
    OpenOptions::new().append(true).open(&log).unwrap().write_all(b"not json at all\n").unwrap();
    let len = std::fs::metadata(&log).unwrap().len();
    assert!(matches!(board.snapshot(), Err(TeamError::Json(_))));
    assert!(matches!(board.tail_events(0, 10), Err(TeamError::Json(_))));
    assert!(matches!(board.message_send(USER_MEMBER, None, "two", "note", &[]), Err(TeamError::Json(_))));
    assert_eq!(std::fs::metadata(&log).unwrap().len(), len, "corrupt logs are never rewritten");
    drop(dir);

    // Non-monotonic sequence numbers are rejected during replay.
    let dir2 = TempDir::new("seq-gap");
    let team = dir2.path().join("team");
    std::fs::create_dir_all(&team).unwrap();
    let created = json!({"seq":1,"ts":"2026-01-01T00:00:00Z","actor":"user","kind":"team/created","data":{"version":1}});
    let duplicate = json!({"seq":1,"ts":"2026-01-01T00:00:00Z","actor":"user","kind":"team/created","data":{"version":1}});
    std::fs::write(team.join("board.jsonl"), format!("{created}\n{duplicate}\n")).unwrap();
    let board2 = Board::open(&team).unwrap();
    match board2.snapshot() {
        Err(TeamError::Json(msg)) => assert!(msg.contains("expected seq 2"), "{msg}"),
        other => panic!("expected Json error, got {other:?}"),
    }
    // Unknown future event kinds are tolerated and still advance seq.
    std::fs::write(team.join("board.jsonl"), format!("{created}\n{}\n", json!({"seq":2,"ts":"t","actor":"user","kind":"future/thing","data":{}}))).unwrap();
    let snap = board2.snapshot().unwrap();
    assert_eq!(snap.last_seq, 2);
    assert_eq!(snap.members.len() + snap.tasks.len() + snap.messages.len(), 0);
}

// ---------------------------------------------------------------------------
// 7. Concurrency: many threads appending at once
// ---------------------------------------------------------------------------

#[test]
fn concurrent_message_appends_have_unique_seqs_and_no_lost_lines() {
    let (dir, board) = temp_board("concurrent-msg");
    let threads = 8usize;
    let per_thread = 20usize;
    for i in 0..threads {
        board.join_member(&join(&format!("m{i}"), &format!("Member {i}"))).unwrap();
    }
    let base = board.snapshot().unwrap().last_seq;
    assert_eq!(base, 1 + threads as u64);

    let mut handles = Vec::new();
    for i in 0..threads {
        let b = board.clone();
        handles.push(std::thread::spawn(move || {
            let sender = format!("m{i}");
            for j in 0..per_thread {
                let msg = b.message_send(&sender, None, &format!("msg-{i}-{j}"), "note", &[]).expect("concurrent send");
                assert_eq!(msg.from, sender);
            }
        }));
    }
    for h in handles {
        h.join().expect("sender thread");
    }

    let snap = board.snapshot().unwrap();
    let total = (threads * per_thread) as u64;
    assert_eq!(snap.last_seq, base + total);
    assert_eq!(snap.messages.len(), threads * per_thread);
    assert_eq!(snap.message_counter, (threads * per_thread) as u32);

    let seqs: BTreeSet<u64> = snap.messages.iter().map(|m| m.seq).collect();
    let expected_seqs: BTreeSet<u64> = (base + 1..=base + total).collect();
    assert_eq!(seqs, expected_seqs, "every append gets a unique consecutive seq");
    let message_ids: BTreeSet<&str> = snap.messages.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(message_ids.len(), threads * per_thread);
    for n in 1..=threads * per_thread {
        let id = format!("M-{n}");
        assert!(message_ids.contains(id.as_str()), "missing {id}");
    }
    let expected_texts: BTreeSet<String> = (0..threads).flat_map(|i| (0..per_thread).map(move |j| format!("msg-{i}-{j}"))).collect();
    let texts: BTreeSet<String> = snap.messages.iter().map(|m| m.text.clone()).collect();
    assert_eq!(texts, expected_texts, "no message lost or duplicated");
    assert_eq!(snap.messages.iter().map(|m| m.seq).collect::<Vec<_>>(), (base + 1..=base + total).collect::<Vec<_>>(), "messages replay in seq order");

    // Every line in the log is a complete, valid, unique envelope.
    let lines = board_lines(&board);
    assert_eq!(lines.len() as u64, base + total);
    let line_seqs: BTreeSet<u64> = lines.iter().map(|l| l["seq"].as_u64().unwrap()).collect();
    assert_eq!(line_seqs, (1..=base + total).collect::<BTreeSet<u64>>());
    assert_eq!(board.tail_events(base, 1000).unwrap().len(), threads * per_thread);
    assert_eq!(board.tail_events(0, 1000).unwrap().len() as u64, base + total);
    drop(dir);
}

#[test]
fn concurrent_task_creates_get_unique_ids() {
    let (dir, board) = temp_board("concurrent-tasks");
    let workers = 8usize;
    let per_worker = 10usize;

    let mut handles = Vec::new();
    for i in 0..workers {
        let b = board.clone();
        handles.push(std::thread::spawn(move || {
            let actor = format!("worker-{i}");
            let mut out = Vec::new();
            for j in 0..per_worker {
                let t = b.task_create(&actor, &task(&format!("task {i}-{j}"))).expect("concurrent create");
                out.push(t);
            }
            out
        }));
    }
    let mut created = Vec::new();
    for h in handles {
        created.extend(h.join().expect("worker thread"));
    }
    assert_eq!(created.len(), workers * per_worker);

    let snap = board.snapshot().unwrap();
    assert_eq!(snap.tasks.len(), workers * per_worker);
    assert_eq!(snap.task_counter, (workers * per_worker) as u32);
    // team/created + one observed join per worker + one event per task.
    let expected_last_seq = 1 + workers as u64 + (workers * per_worker) as u64;
    assert_eq!(snap.last_seq, expected_last_seq);
    assert_eq!(snap.members.len(), workers);

    let expected_ids: BTreeSet<String> = (1..=workers * per_worker).map(|n| format!("T-{n}")).collect();
    let got_ids: BTreeSet<String> = snap.tasks.keys().cloned().collect();
    assert_eq!(got_ids, expected_ids);
    for t in &created {
        assert_eq!(snap.tasks.get(&t.id), Some(t), "returned task matches projection");
        assert_eq!(t.rev, 1);
    }
    let lines = board_lines(&board);
    assert_eq!(lines.len() as u64, expected_last_seq);
    // Joins and task creates interleave across threads: together they cover
    // every sequence number after team/created exactly once.
    let created_seqs: BTreeSet<u64> = created.iter().map(|t| t.created_seq).collect();
    assert_eq!(created_seqs.len(), created.len(), "created_seq values are unique");
    let join_seqs: BTreeSet<u64> = lines.iter().filter(|l| l["kind"] == json!("member/joined")).map(|l| l["seq"].as_u64().unwrap()).collect();
    assert_eq!(join_seqs.len(), workers);
    assert_eq!(snap.members.values().map(|m| m.joined_seq).collect::<BTreeSet<u64>>(), join_seqs);
    for i in 0..workers {
        let worker = format!("worker-{i}");
        let m = &snap.members[&worker];
        assert!(!m.attached);
        assert_eq!(m.vendor, "observed");
        assert!(join_seqs.contains(&m.joined_seq));
        assert!(created.iter().filter(|t| t.created_by == worker).count() == per_worker);
    }
    assert!(created_seqs.is_disjoint(&join_seqs));
    let mut covered = created_seqs.clone();
    covered.extend(join_seqs);
    assert_eq!(covered, (2..=expected_last_seq).collect::<BTreeSet<u64>>());
    drop(dir);
}

// ---------------------------------------------------------------------------
// 8. Project keys, discovery, TEA_TEAM_DIR
// ---------------------------------------------------------------------------

#[test]
fn project_key_format_determinism_and_sanitization() {
    let root = TempDir::new("project-key");
    let tea = root.path().join("tea");
    let tea2 = root.path().join("tea2");
    let special = root.path().join("My Agent!");
    for p in [&tea, &tea2, &special] {
        std::fs::create_dir_all(p).unwrap();
    }

    let key = Board::project_key_for(&tea);
    assert!(key.starts_with("tea-"), "{key}");
    assert!(is_hex8(&key["tea-".len()..]), "{key}");
    assert_eq!(key.len(), 4 + 8, "{key}");
    assert_eq!(Board::project_key_for(&tea), key, "deterministic");
    assert_eq!(tea_team::project_key_for(&tea), key, "free function matches");
    assert_eq!(Board::project_key_for(&root.path().join(".").join("tea")), key, "normalized paths agree");

    let key2 = Board::project_key_for(&tea2);
    assert!(key2.starts_with("tea2-"), "{key2}");
    assert!(is_hex8(&key2["tea2-".len()..]), "{key2}");
    assert_ne!(key, key2);

    let special_key = Board::project_key_for(&special);
    assert!(special_key.starts_with("my-agent-"), "{special_key}");
    assert!(is_hex8(&special_key["my-agent-".len()..]), "{special_key}");

    // Nonexistent paths still produce a stable key via the fallback name.
    let missing = root.path().join("does-not-exist");
    let missing_key = Board::project_key_for(&missing);
    assert!(missing_key.starts_with("does-not-exist-"), "{missing_key}");
    assert!(is_hex8(&missing_key["does-not-exist-".len()..]), "{missing_key}");
    assert_eq!(Board::project_key_for(&missing), missing_key);
}

static ENV_LOCK: Mutex<()> = Mutex::new(());

struct TeamDirEnv {
    prev: Option<OsString>,
}

impl TeamDirEnv {
    fn set(value: &OsStr) -> Self {
        let prev = std::env::var_os("TEA_TEAM_DIR");
        std::env::set_var("TEA_TEAM_DIR", value);
        TeamDirEnv { prev }
    }

    fn remove() -> Self {
        let prev = std::env::var_os("TEA_TEAM_DIR");
        std::env::remove_var("TEA_TEAM_DIR");
        TeamDirEnv { prev }
    }
}

impl Drop for TeamDirEnv {
    fn drop(&mut self) {
        match &self.prev {
            Some(v) => std::env::set_var("TEA_TEAM_DIR", v),
            None => std::env::remove_var("TEA_TEAM_DIR"),
        }
    }
}

#[test]
fn discover_honors_tea_team_dir_and_project_layout() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let cwd = TempDir::new("discover-cwd");
    let home = TempDir::new("discover-home");
    let custom_root = TempDir::new("discover-custom");
    let custom_dir = custom_root.path().join("my-team");

    // TEA_TEAM_DIR wins when set and non-empty.
    let env = TeamDirEnv::set(custom_dir.as_os_str());
    let board = Board::discover(cwd.path(), home.path());
    assert_eq!(board.dir(), custom_dir.as_path());
    assert!(custom_dir.is_dir(), "discover creates the board directory");
    board.message_send(USER_MEMBER, None, "via env", "note", &[]).unwrap();
    assert!(custom_dir.join("board.jsonl").is_file());
    assert!(!home.path().join("projects").exists(), "env override bypasses tea_home layout");
    drop(env);

    // Without TEA_TEAM_DIR: <tea_home>/projects/<key>/team.
    let _env = TeamDirEnv::remove();
    let key = Board::project_key_for(cwd.path());
    let expected = home.path().join("projects").join(&key).join("team");
    let board2 = Board::discover(cwd.path(), home.path());
    assert_eq!(board2.dir(), expected.as_path());
    assert!(expected.is_dir());
    board2.message_send(USER_MEMBER, None, "via home", "note", &[]).unwrap();
    assert!(expected.join("board.jsonl").is_file());

    // An empty TEA_TEAM_DIR is ignored.
    drop(_env);
    let _empty = TeamDirEnv::set(OsStr::new(""));
    let board3 = Board::discover(cwd.path(), home.path());
    assert_eq!(board3.dir(), expected.as_path());
}

// ---------------------------------------------------------------------------
// 9. Git worktree awareness
// ---------------------------------------------------------------------------

fn git(dir: &Path, args: &[&OsStr]) -> bool {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir).args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    cmd.status().map(|s| s.success()).unwrap_or(false)
}

#[test]
fn project_key_resolves_linked_worktree_and_subdir_to_main_root() {
    let root = TempDir::new("worktree");
    let main = root.path().join("tea");
    std::fs::create_dir_all(&main).unwrap();
    if !git(&main, &[OsStr::new("init"), OsStr::new("-q")]) {
        eprintln!("skipping worktree test: git init unavailable");
        return;
    }
    assert!(git(&main, &[OsStr::new("config"), OsStr::new("user.name"), OsStr::new("Tea Test")]));
    assert!(git(&main, &[OsStr::new("config"), OsStr::new("user.email"), OsStr::new("tea@example.invalid")]));
    assert!(git(&main, &[OsStr::new("commit"), OsStr::new("-q"), OsStr::new("--allow-empty"), OsStr::new("-m"), OsStr::new("init")]));

    let sub = main.join("crates").join("deep");
    std::fs::create_dir_all(&sub).unwrap();
    let wt = root.path().join("tea-wt");
    assert!(git(&main, &[OsStr::new("worktree"), OsStr::new("add"), OsStr::new("-q"), OsStr::new("-b"), OsStr::new("wt-branch"), wt.as_os_str()]));
    let wt_sub = wt.join("nested");
    std::fs::create_dir_all(&wt_sub).unwrap();

    let main_key = Board::project_key_for(&main);
    assert!(main_key.starts_with("tea-"), "main root name drives the key: {main_key}");
    assert!(is_hex8(&main_key["tea-".len()..]), "{main_key}");
    assert_eq!(Board::project_key_for(&sub), main_key, "subdirectory resolves to the main root");
    assert_eq!(Board::project_key_for(&wt), main_key, "linked worktree resolves to the main root");
    assert_eq!(Board::project_key_for(&wt_sub), main_key, "subdirectory of a worktree resolves to the main root");

    let home = TempDir::new("worktree-home");
    let main_board = Board::discover(&main, home.path());
    let wt_board = Board::discover(&wt, home.path());
    assert_eq!(wt_board.dir(), main_board.dir(), "worktree shares the main checkout's board");
    assert_eq!(main_board.dir(), home.path().join("projects").join(&main_key).join("team"));
}

// ---------------------------------------------------------------------------
// 10. Counters are recovered from replay (no manifest)
// ---------------------------------------------------------------------------

#[test]
fn replay_recovers_counters_and_task_revisions_from_events() {
    let dir = TempDir::new("counters");
    let team = dir.path().join("team");
    std::fs::create_dir_all(&team).unwrap();

    let crafted_task = |id: &str, rev: u64, created_seq: u64| -> Value {
        json!({
            "id": id,
            "title": "crafted",
            "description": "",
            "status": "todo",
            "owner": null,
            "deps": [],
            "priority": "normal",
            "tags": [],
            "files": [],
            "result": null,
            "created_by": "user",
            "created_seq": created_seq,
            "rev": rev,
            "comments": []
        })
    };
    let lines = [
        json!({"seq":1,"ts":"2026-01-01T00:00:00Z","actor":"user","kind":"team/created","data":{"version":1}}),
        json!({"seq":2,"ts":"2026-01-01T00:00:01Z","actor":"user","kind":"task/created","data":crafted_task("T-5", 1, 2)}),
        json!({"seq":3,"ts":"2026-01-01T00:00:02Z","actor":"user","kind":"task/updated","data":crafted_task("T-2", 3, 3)}),
        json!({"seq":4,"ts":"2026-01-01T00:00:03Z","actor":"user","kind":"message/sent","data":{
            "id":"M-7","from":"user","to":null,"text":"crafted","kind":"note","refs":[],
            "ts":"2026-01-01T00:00:03Z","seq":4
        }}),
    ];
    let body: String = lines.iter().map(|l| format!("{l}\n")).collect();
    std::fs::write(team.join("board.jsonl"), body).unwrap();

    let board = Board::open(&team).unwrap();
    let snap = board.snapshot().unwrap();
    assert_eq!(snap.last_seq, 4);
    assert_eq!(snap.task_counter, 5, "max T-<n> seen, even though T-2 appeared later");
    assert_eq!(snap.message_counter, 7);
    assert_eq!(snap.tasks["T-2"].rev, 3);
    assert_eq!(snap.tasks["T-5"].rev, 1);
    assert_eq!(snap.messages[0].id, "M-7");

    let next_task = board.task_create(USER_MEMBER, &task("next")).unwrap();
    assert_eq!(next_task.id, "T-6", "task counter continues from the events");
    assert_eq!(next_task.created_seq, 5);
    let next_msg = board.message_send(USER_MEMBER, None, "next", "note", &[]).unwrap();
    assert_eq!(next_msg.id, "M-8");
    assert_eq!(next_msg.seq, 6);

    let snap = board.snapshot().unwrap();
    assert_eq!(snap.task_counter, 6);
    assert_eq!(snap.message_counter, 8);
    assert_eq!(snap.tasks.len(), 3);
    assert_eq!(snap.messages.len(), 2);
}

// ---------------------------------------------------------------------------
// 11. Task transition rules: ownership, dependencies, completion, terminal lock
// ---------------------------------------------------------------------------

#[test]
fn claim_cannot_steal_and_release_requires_owner_or_user() {
    let (_dir, board) = temp_board("ownership");
    board.join_member(&join("alice", "Alice")).unwrap();
    board.join_member(&join("bob", "Bob")).unwrap();
    let created = board.task_create(USER_MEMBER, &task("Shared task")).unwrap();
    let id = created.id.clone();
    let claim = |actor: &str| TaskPatch { owner: Some(Some(actor.to_string())), ..Default::default() };

    // Any valid actor may claim an unowned task.
    let bob_owned = board.task_update("bob", &id, 1, &claim("bob")).unwrap();
    assert_eq!(bob_owned.owner.as_deref(), Some("bob"));
    assert_eq!(bob_owned.rev, 2);

    // Another member cannot steal it: Err, and nothing is appended.
    let before = board.snapshot().unwrap();
    let err = board.task_update("alice", &id, 2, &claim("alice")).unwrap_err();
    assert!(matches!(err, TeamError::Invalid(_)), "{err:?}");
    assert!(err.to_string().contains("bob"), "{err}");
    assert_eq!(board.snapshot().unwrap(), before, "rejected claim appends nothing");

    // A non-user actor cannot assign ownership to someone else either.
    let err = board.task_update("alice", &id, 2, &claim("carol")).unwrap_err();
    assert!(matches!(err, TeamError::Invalid(_)), "{err:?}");
    let err = board.task_update("alice", &id, 2, &claim(USER_MEMBER)).unwrap_err();
    assert!(matches!(err, TeamError::Invalid(_)), "{err:?}");

    // The owner can re-claim (idempotent; still bumps rev).
    let re_claimed = board.task_update("bob", &id, 2, &claim("bob")).unwrap();
    assert_eq!(re_claimed.rev, 3);
    assert_eq!(re_claimed.owner.as_deref(), Some("bob"));

    // Release is only allowed for the current owner or `user`.
    let err = board.task_update("alice", &id, 3, &TaskPatch { owner: Some(None), ..Default::default() }).unwrap_err();
    assert!(matches!(err, TeamError::Invalid(_)), "{err:?}");
    assert_eq!(board.snapshot().unwrap().tasks[&id].owner.as_deref(), Some("bob"));

    // `user` may reassign and release any task.
    let reassigned = board.task_update(USER_MEMBER, &id, 3, &claim("alice")).unwrap();
    assert_eq!(reassigned.owner.as_deref(), Some("alice"));
    assert_eq!(reassigned.rev, 4);
    let released = board.task_update(USER_MEMBER, &id, 4, &TaskPatch { owner: Some(None), ..Default::default() }).unwrap();
    assert_eq!(released.owner, None);
    assert_eq!(released.rev, 5);

    // Clearing an already-unowned task is not allowed for normal actors.
    let err = board.task_update("alice", &id, 5, &TaskPatch { owner: Some(None), ..Default::default() }).unwrap_err();
    assert!(matches!(err, TeamError::Invalid(_)), "{err:?}");
    let cleared_by_user = board.task_update(USER_MEMBER, &id, 5, &TaskPatch { owner: Some(None), ..Default::default() }).unwrap();
    assert_eq!(cleared_by_user.rev, 6);

    // The owner may release their own task.
    board.task_update("alice", &id, 6, &claim("alice")).unwrap();
    let self_released = board.task_update("alice", &id, 7, &TaskPatch { owner: Some(None), ..Default::default() }).unwrap();
    assert_eq!(self_released.owner, None);
    assert_eq!(self_released.rev, 8);

    // A brand-new actor may claim an unowned task (auto-joined as observed).
    let fresh = board.task_update("dave", &id, 8, &claim("dave")).unwrap();
    assert_eq!(fresh.owner.as_deref(), Some("dave"));
    assert_eq!(board.snapshot().unwrap().members["dave"].vendor, OBSERVED_VENDOR);
}

#[test]
fn dependencies_must_exist_and_complete_before_done() {
    let (_dir, board) = temp_board("deps");
    board.join_member(&join("alice", "Alice")).unwrap();
    board.join_member(&join("bob", "Bob")).unwrap();

    let t1 = board.task_create("alice", &task("Base")).unwrap();
    assert_eq!(t1.id, "T-1");

    // Creating with a missing dependency fails without appending or auto-joining.
    let missing = NewTask { deps: vec!["T-99".to_string()], ..task("Blocked on ghost") };
    let err = board.task_create("ghost", &missing).unwrap_err();
    assert!(matches!(err, TeamError::NotFound(_)), "{err:?}");
    let snap = board.snapshot().unwrap();
    assert!(!snap.members.contains_key("ghost"), "failed create does not auto-join");
    assert_eq!(snap.tasks.len(), 1);

    // Duplicate dep ids are accepted.
    let t2 = board.task_create("alice", &NewTask { deps: vec!["T-1".to_string(), "T-1".to_string()], ..task("Child") }).unwrap();
    assert_eq!(t2.id, "T-2");
    assert_eq!(t2.deps, vec!["T-1".to_string(), "T-1".to_string()]);

    // A task cannot depend on the id it would receive (it does not exist yet).
    let err = board.task_create("alice", &NewTask { deps: vec!["T-3".to_string()], ..task("Future self") }).unwrap_err();
    assert!(matches!(err, TeamError::NotFound(_)), "{err:?}");
    assert_eq!(board.snapshot().unwrap().tasks.len(), 2);

    // Updates with missing deps fail and leave the task untouched.
    let bad_dep = TaskPatch { deps: Some(vec!["T-99".to_string()]), ..Default::default() };
    let err = board.task_update("alice", "T-2", 1, &bad_dep).unwrap_err();
    assert!(matches!(err, TeamError::NotFound(_)), "{err:?}");
    assert_eq!(board.snapshot().unwrap().tasks["T-2"].rev, 1);

    // Self-dependency is rejected.
    let self_dep = TaskPatch { deps: Some(vec!["T-2".to_string()]), ..Default::default() };
    let err = board.task_update("alice", "T-2", 1, &self_dep).unwrap_err();
    assert!(matches!(err, TeamError::Invalid(_)), "{err:?}");

    // Claim T-2 as bob; completing fails while the dependency is not done.
    let t2_claimed = board
        .task_update("bob", "T-2", 1, &TaskPatch { owner: Some(Some("bob".to_string())), status: Some(TaskStatus::InProgress), ..Default::default() })
        .unwrap();
    assert_eq!(t2_claimed.rev, 2);
    let err = board.task_update("bob", "T-2", 2, &TaskPatch { status: Some(TaskStatus::Done), ..Default::default() }).unwrap_err();
    assert!(matches!(err, TeamError::Invalid(_)), "{err:?}");
    assert!(err.to_string().contains("T-1"), "{err}");
    let unchanged = board.snapshot().unwrap();
    assert_eq!(unchanged.tasks["T-2"].status, TaskStatus::InProgress);
    assert_eq!(unchanged.tasks["T-2"].rev, 2);

    // A cancelled dependency also does not satisfy completion.
    let t3 = board.task_create("alice", &task("Cancelled dep")).unwrap();
    assert_eq!(t3.id, "T-3");
    board.task_update("alice", "T-3", 1, &TaskPatch { status: Some(TaskStatus::Cancelled), ..Default::default() }).unwrap();
    let t4 = board.task_create("alice", &NewTask { deps: vec!["T-3".to_string()], ..task("Depends on cancelled") }).unwrap();
    assert_eq!(t4.id, "T-4");
    board.task_update("alice", "T-4", 1, &TaskPatch { owner: Some(Some("alice".to_string())), ..Default::default() }).unwrap();
    let err = board.task_update("alice", "T-4", 2, &TaskPatch { status: Some(TaskStatus::Done), ..Default::default() }).unwrap_err();
    assert!(matches!(err, TeamError::Invalid(_)), "{err:?}");
    assert!(err.to_string().contains("T-3"), "{err}");

    // Complete the base task: alice claims T-1 and finishes it.
    let t1_claimed = board
        .task_update("alice", "T-1", 1, &TaskPatch { owner: Some(Some("alice".to_string())), status: Some(TaskStatus::InProgress), ..Default::default() })
        .unwrap();
    assert_eq!(t1_claimed.rev, 2);
    let t1_done = board
        .task_update("alice", "T-1", 2, &TaskPatch { status: Some(TaskStatus::Done), result: Some(Some("base".to_string())), ..Default::default() })
        .unwrap();
    assert_eq!(t1_done.status, TaskStatus::Done);
    assert_eq!(t1_done.rev, 3);

    // Now T-2 may be completed by its owner.
    let t2_done = board.task_update("bob", "T-2", 2, &TaskPatch { status: Some(TaskStatus::Done), ..Default::default() }).unwrap();
    assert_eq!(t2_done.status, TaskStatus::Done);
    assert_eq!(t2_done.rev, 3);

    // Replacing deps uses the new list at completion time: point T-4 at the
    // completed T-1, then complete it.
    let t4_fixed = board.task_update("alice", "T-4", 2, &TaskPatch { deps: Some(vec!["T-1".to_string()]), ..Default::default() }).unwrap();
    assert_eq!(t4_fixed.rev, 3);
    let t4_done = board.task_update("alice", "T-4", 3, &TaskPatch { status: Some(TaskStatus::Done), ..Default::default() }).unwrap();
    assert_eq!(t4_done.status, TaskStatus::Done);

    // Non-owner actors cannot complete an owned task; `user` can.
    let t5 = board.task_create("alice", &task("Owned by alice")).unwrap();
    assert_eq!(t5.id, "T-5");
    board
        .task_update("alice", "T-5", 1, &TaskPatch { owner: Some(Some("alice".to_string())), status: Some(TaskStatus::InProgress), ..Default::default() })
        .unwrap();
    let err = board.task_update("bob", "T-5", 2, &TaskPatch { status: Some(TaskStatus::Done), ..Default::default() }).unwrap_err();
    assert!(matches!(err, TeamError::Invalid(_)), "{err:?}");
    let done_by_user = board.task_update(USER_MEMBER, "T-5", 2, &TaskPatch { status: Some(TaskStatus::Done), ..Default::default() }).unwrap();
    assert_eq!(done_by_user.status, TaskStatus::Done);
    assert_eq!(done_by_user.owner.as_deref(), Some("alice"));

    // Completion requires an owner even for `user`.
    let t6 = board.task_create("alice", &task("Unowned")).unwrap();
    assert_eq!(t6.id, "T-6");
    let err = board.task_update(USER_MEMBER, "T-6", 1, &TaskPatch { status: Some(TaskStatus::Done), ..Default::default() }).unwrap_err();
    assert!(matches!(err, TeamError::Invalid(_)), "{err:?}");
    assert!(err.to_string().contains("owner"), "{err}");
    // Claiming an unowned task and completing it in the same update works.
    let t6_done =
        board.task_update("bob", "T-6", 1, &TaskPatch { owner: Some(Some("bob".to_string())), status: Some(TaskStatus::Done), ..Default::default() }).unwrap();
    assert_eq!(t6_done.owner.as_deref(), Some("bob"));
    assert_eq!(t6_done.status, TaskStatus::Done);

    // Releasing the owner and completing in one update leaves no owner -> rejected.
    let t7 = board.task_create("alice", &task("Release and complete")).unwrap();
    assert_eq!(t7.id, "T-7");
    board.task_update("alice", "T-7", 1, &TaskPatch { owner: Some(Some("alice".to_string())), ..Default::default() }).unwrap();
    let err = board.task_update("alice", "T-7", 2, &TaskPatch { owner: Some(None), status: Some(TaskStatus::Done), ..Default::default() }).unwrap_err();
    assert!(matches!(err, TeamError::Invalid(_)), "{err:?}");
    assert_eq!(board.snapshot().unwrap().tasks["T-7"].rev, 2);
}

#[test]
fn terminal_tasks_are_locked_and_only_user_can_reopen() {
    let (_dir, board) = temp_board("terminal");
    board.join_member(&join("alice", "Alice")).unwrap();
    board.join_member(&join("bob", "Bob")).unwrap();

    let t1 = board.task_create("alice", &task("Finish me")).unwrap();
    board
        .task_update("alice", &t1.id, 1, &TaskPatch { owner: Some(Some("alice".to_string())), status: Some(TaskStatus::InProgress), ..Default::default() })
        .unwrap();
    let done = board
        .task_update("alice", &t1.id, 2, &TaskPatch { status: Some(TaskStatus::Done), result: Some(Some("ok".to_string())), ..Default::default() })
        .unwrap();
    assert_eq!(done.rev, 3);
    assert_eq!(done.status, TaskStatus::Done);

    // Normal actors cannot edit, reopen, re-own, or add notes to a done task.
    let before = board.snapshot().unwrap();
    let locked_patches = [
        TaskPatch { title: Some("edited".to_string()), ..Default::default() },
        TaskPatch { description: Some("edited".to_string()), ..Default::default() },
        TaskPatch { status: Some(TaskStatus::InProgress), ..Default::default() },
        TaskPatch { status: Some(TaskStatus::Cancelled), ..Default::default() },
        TaskPatch { status: Some(TaskStatus::Todo), ..Default::default() },
        TaskPatch { owner: Some(None), ..Default::default() },
        TaskPatch { note: Some("late note".to_string()), ..Default::default() },
        TaskPatch { result: Some(None), ..Default::default() },
    ];
    for (i, patch) in locked_patches.iter().enumerate() {
        for actor in ["alice", "bob"] {
            let err = board.task_update(actor, &t1.id, 3, patch).unwrap_err();
            assert!(matches!(err, TeamError::Invalid(_)), "case {i} by {actor}: {err:?}");
        }
    }
    assert_eq!(board.snapshot().unwrap(), before, "rejected terminal updates append nothing");

    // Adding a comment to a terminal task is still allowed.
    let commented = board.task_comment("bob", &t1.id, "fyi").unwrap();
    assert_eq!(commented.comments.len(), 1);
    assert_eq!(commented.rev, 3);

    // Revision conflicts still take priority over the terminal lock.
    match board.task_update("alice", &t1.id, 2, &TaskPatch { status: Some(TaskStatus::Todo), ..Default::default() }).unwrap_err() {
        TeamError::RevConflict { current_rev, .. } => assert_eq!(current_rev, 3),
        other => panic!("expected RevConflict, got {other:?}"),
    }

    // `user` may edit fields on a terminal task without changing its status.
    let edited = board.task_update(USER_MEMBER, &t1.id, 3, &TaskPatch { result: Some(Some("verified".to_string())), ..Default::default() }).unwrap();
    assert_eq!(edited.rev, 4);
    assert_eq!(edited.status, TaskStatus::Done);
    assert_eq!(edited.result.as_deref(), Some("verified"));
    assert_eq!(edited.owner.as_deref(), Some("alice"));

    // `user` cannot move one terminal state directly to another non-reopen state.
    for status in [TaskStatus::Cancelled, TaskStatus::Review, TaskStatus::Blocked] {
        let err = board.task_update(USER_MEMBER, &t1.id, 4, &TaskPatch { status: Some(status), ..Default::default() }).unwrap_err();
        assert!(matches!(err, TeamError::Invalid(_)), "{status}: {err:?}");
    }

    // `user` reopens explicitly to todo/in_progress; normal actors can work again.
    let reopened = board.task_update(USER_MEMBER, &t1.id, 4, &TaskPatch { status: Some(TaskStatus::Todo), ..Default::default() }).unwrap();
    assert_eq!(reopened.rev, 5);
    assert_eq!(reopened.status, TaskStatus::Todo);
    let in_progress = board
        .task_update("alice", &t1.id, 5, &TaskPatch { status: Some(TaskStatus::InProgress), note: Some("reopened".to_string()), ..Default::default() })
        .unwrap();
    assert_eq!(in_progress.rev, 6);
    assert_eq!(in_progress.status, TaskStatus::InProgress);
    assert_eq!(in_progress.comments.len(), 2);

    // Cancelled is terminal too: normal actors are locked out, `user` can reopen.
    let t2 = board.task_create("alice", &task("Cancel me")).unwrap();
    let cancelled = board.task_update("alice", &t2.id, 1, &TaskPatch { status: Some(TaskStatus::Cancelled), ..Default::default() }).unwrap();
    assert_eq!(cancelled.status, TaskStatus::Cancelled);
    assert_eq!(cancelled.rev, 2);
    let before_cancel = board.snapshot().unwrap();
    for patch in [
        TaskPatch { status: Some(TaskStatus::Todo), ..Default::default() },
        TaskPatch { status: Some(TaskStatus::InProgress), ..Default::default() },
        TaskPatch { title: Some("back".to_string()), ..Default::default() },
        TaskPatch { owner: Some(Some("alice".to_string())), ..Default::default() },
    ] {
        let err = board.task_update("alice", &t2.id, 2, &patch).unwrap_err();
        assert!(matches!(err, TeamError::Invalid(_)), "{err:?}");
    }
    assert_eq!(board.snapshot().unwrap(), before_cancel);

    // Even `user` cannot jump cancelled -> done directly (only reopen targets).
    let err = board.task_update(USER_MEMBER, &t2.id, 2, &TaskPatch { status: Some(TaskStatus::Done), ..Default::default() }).unwrap_err();
    assert!(matches!(err, TeamError::Invalid(_)), "{err:?}");
    let reopened_cancelled = board.task_update(USER_MEMBER, &t2.id, 2, &TaskPatch { status: Some(TaskStatus::InProgress), ..Default::default() }).unwrap();
    assert_eq!(reopened_cancelled.status, TaskStatus::InProgress);
    assert_eq!(reopened_cancelled.rev, 3);

    // Re-completing after reopen runs the completion checks again (owner required).
    let err = board.task_update(USER_MEMBER, &t2.id, 3, &TaskPatch { status: Some(TaskStatus::Done), ..Default::default() }).unwrap_err();
    assert!(matches!(err, TeamError::Invalid(_)), "{err:?}");
    board.task_update("alice", &t2.id, 3, &TaskPatch { owner: Some(Some("alice".to_string())), ..Default::default() }).unwrap();
    let redone = board.task_update("alice", &t2.id, 4, &TaskPatch { status: Some(TaskStatus::Done), ..Default::default() }).unwrap();
    assert_eq!(redone.status, TaskStatus::Done);
    assert_eq!(redone.rev, 5);
}
