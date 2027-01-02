//! End-to-end hub tests against the fake Claude CLI and fake Codex app-server.
//! Environment variables are process-global, so tests serialize on `ENV_LOCK`.

use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tea_agents::types::*;
use tea_agents::{AgentPaths, Hub};

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn lock() -> MutexGuard<'static, ()> {
    ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn tmp(name: &str) -> (PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!("tea-agents-it-{name}-{}-{}", std::process::id(), now_ms()));
    let _ = std::fs::remove_dir_all(&root);
    let ws = root.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    (root, ws)
}

fn fake_claude() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tea-fake-claude"))
}
fn fake_codex() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tea-fake-app-server"))
}

fn write_lines(path: &Path, lines: &[serde_json::Value]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let body = lines.iter().map(|v| v.to_string()).collect::<Vec<_>>().join("\n");
    std::fs::write(path, body + "\n").unwrap();
}

#[test]
fn claude_fake_discovery_adoption_queue_and_guidance() {
    let _guard = lock();
    let (root, ws) = tmp("claude");
    let paths = AgentPaths::for_root(&root).with_bins(Some(fake_claude()), None);
    let claude_dir = paths.claude_home.clone();
    std::fs::create_dir_all(&claude_dir).unwrap();
    std::env::set_var("TEA_FAKE_CLAUDE_DIR", &claude_dir);
    std::env::set_var("TEA_FAKE_CLAUDE_TURN_MS", "1500");
    std::env::remove_var("TEA_FAKE_CLAUDE_REPLY_SUFFIX");

    let ext_sid = "seed0001-1111-4222-8333-000000000001";
    let ws_str = ws.to_string_lossy().to_string();
    let seeded = json!({"agents":[{"pid":111,"id":"seed0001","cwd":ws_str,"kind":"interactive","sessionId":ext_sid,"name":"live worker","startedAt":now_ms() as i64,"state":"working","busy_until_ms":now_ms()+60_000,"saved_opts":[]}],"counter":0});
    std::fs::write(claude_dir.join("state.json"), serde_json::to_vec_pretty(&seeded).unwrap()).unwrap();

    let mut hub = Hub::new(paths.clone());
    let snap = hub.refresh();
    let ext_key = format!("claude:{ext_sid}");
    let ext = snap.agents.iter().find(|a| a.key == ext_key).expect("seeded interactive Claude session is listed");
    assert_eq!(ext.status, AgentStatus::Working);
    assert!(ext.live && !ext.managed);
    assert_eq!(ext.source, "interactive");
    assert!(ext.capabilities.fork_required && ext.capabilities.follow_up && !ext.capabilities.steer);
    assert_eq!(ext.workspace.as_deref(), Some(ws_str.as_str()));

    let tl = hub.timeline(&ext_key).unwrap();
    assert!(tl.events.iter().any(|e| e.kind == AgentEventKind::User && e.text.contains("live worker")));
    assert!(tl.events.iter().any(|e| e.kind == AgentEventKind::Assistant && e.text.contains("seeded ack")));

    // Taking over a running interactive session makes Claude start a copy (never a second writer).
    let adopted = hub.send(&ext_key, "take over this work", false).unwrap();
    assert!(adopted.forked, "{adopted:?}");
    assert_ne!(adopted.key, ext_key);
    assert!(adopted.key.starts_with("claude:"));
    let snap2 = hub.refresh();
    let copy = snap2.agents.iter().find(|a| a.key == adopted.key).expect("copied session is listed");
    assert!(copy.managed && copy.live);
    assert_eq!(copy.source, "background");
    assert!(copy.capabilities.same_session && copy.capabilities.steer && !copy.capabilities.fork_required);
    let copy_tl = hub.timeline(&adopted.key).unwrap();
    assert!(copy_tl.events.iter().any(|e| e.kind == AgentEventKind::Assistant && e.text.contains("take over this work")), "{copy_tl:?}");
    assert!(copy_tl.events.iter().any(|e| e.text.contains("live worker")), "copied session keeps the prior context");

    // Original interactive session must remain untouched.
    let original = hub.refresh();
    let orig = original.agents.iter().find(|a| a.key == ext_key).unwrap();
    assert!(!orig.managed && orig.status == AgentStatus::Working);

    // After the turn finishes, follow-ups wake the same background session.
    std::thread::sleep(Duration::from_millis(2200));
    let idle = hub.refresh();
    let copy_idle = idle.agents.iter().find(|a| a.key == adopted.key).unwrap();
    assert_eq!(copy_idle.status, AgentStatus::Idle, "{copy_idle:?}");
    let follow = hub.send(&adopted.key, "follow up question", false).unwrap();
    assert!(!follow.forked);
    assert_eq!(follow.key, adopted.key);

    // Sending while busy queues instead of killing the turn.
    let queued = hub.send(&adopted.key, "queued follow up", false).unwrap();
    assert!(queued.queued, "busy Claude background session queues the message: {queued:?}");
    std::thread::sleep(Duration::from_millis(2000));
    hub.refresh(); // flush_queues sends the queued message (stops + wakes)
    std::thread::sleep(Duration::from_millis(2000));
    let after_queue = hub.refresh();
    let tl3 = hub.timeline(&adopted.key).unwrap();
    assert!(
        tl3.events.iter().any(|e| e.kind == AgentEventKind::Assistant && e.text.contains("queued follow up")),
        "queued message was sent after the turn: {tl3:?}"
    );
    let _ = after_queue;

    // Auto-guidance: fake replies with the completion marker, so the next refresh completes.
    std::env::set_var("TEA_FAKE_CLAUDE_REPLY_SUFFIX", " [TEA_DONE]");
    let d = hub.set_directive(&adopted.key, "finish the migration", true, 2).unwrap();
    assert!(d.active && d.nudges == 0);
    hub.refresh();
    std::thread::sleep(Duration::from_millis(2000));
    let guided = hub.refresh();
    let (_, d) = guided.directives.iter().find(|(k, _)| k == &adopted.key).expect("directive persisted");
    assert!(d.completed && !d.active, "marker completes the directive: {d:?}");
    assert_eq!(d.nudges, 1);
    let tl4 = hub.timeline(&adopted.key).unwrap();
    assert!(tl4.events.iter().any(|e| e.kind == AgentEventKind::User && e.text.contains("[Tea supervisor]") && e.text.contains("finish the migration")));
    std::env::remove_var("TEA_FAKE_CLAUDE_REPLY_SUFFIX");

    // Stop keeps the conversation and marks the session stopped.
    let stopped = hub.stop(&adopted.key).unwrap();
    assert!(stopped.to_lowercase().contains("stopped"), "{stopped}");
    let after_stop = hub.refresh();
    let copy_stopped = after_stop.agents.iter().find(|a| a.key == adopted.key).unwrap();
    assert_eq!(copy_stopped.status, AgentStatus::Stopped, "{copy_stopped:?}");

    std::env::remove_var("TEA_FAKE_CLAUDE_DIR");
    std::env::remove_var("TEA_FAKE_CLAUDE_TURN_MS");
}

#[test]
fn codex_fake_spawn_steer_and_approval() {
    let _guard = lock();
    let (root, ws) = tmp("codex-approval");
    let paths = AgentPaths::for_root(&root).with_bins(None, Some(fake_codex()));
    let codex_dir = paths.codex_home.clone();
    std::fs::create_dir_all(&codex_dir).unwrap();
    std::env::set_var("TEA_FAKE_CODEX_DIR", &codex_dir);
    std::env::set_var("TEA_FAKE_CODEX_APPROVAL", "1");

    let mut hub = Hub::new(paths.clone());
    let ws_str = ws.to_string_lossy().to_string();
    let spawned = hub
        .spawn(SpawnRequest {
            provider: Provider::Codex,
            agent_id: None,
            cwd: ws_str.clone(),
            prompt: "build the feature".into(),
            model: Some("fake-model".into()),
            permission: None,
            isolate: None,
        })
        .unwrap();
    assert!(!spawned.forked);
    assert!(spawned.key.starts_with("codex:"));
    let key = spawned.key.clone();

    std::thread::sleep(Duration::from_millis(150));
    let snap = hub.refresh();
    let agent = snap.agents.iter().find(|a| a.key == key).expect("spawned codex thread listed");
    assert!(agent.live && agent.managed);
    assert_eq!(agent.status, AgentStatus::WaitingApproval, "{agent:?}");
    assert_eq!(agent.pending_approvals, 1);
    assert_eq!(snap.approvals.len(), 1, "{:?}", snap.approvals);
    let approval = snap.approvals[0].clone();
    assert_eq!(approval.key, key);
    assert!(approval.detail.contains("echo hi"));

    // Steering a running turn uses turn/steer with the active turn id.
    let steer = hub.send(&key, "also add tests", false).unwrap();
    assert_eq!(steer.key, key);
    assert!(!steer.forked);

    // Approve -> fake turn completes with "ack after accept: ...".
    hub.answer_approval(&approval.key, &approval.request_id, "accept").unwrap();
    std::thread::sleep(Duration::from_millis(150));
    let snap2 = hub.refresh();
    assert!(snap2.approvals.is_empty(), "{:?}", snap2.approvals);
    let done = snap2.agents.iter().find(|a| a.key == key).unwrap();
    assert_eq!(done.status, AgentStatus::Idle, "{done:?}");
    assert_eq!(done.pending_approvals, 0);
    let tl = hub.timeline(&key).unwrap();
    assert!(tl.events.iter().any(|e| e.kind == AgentEventKind::Assistant && e.text.contains("ack after accept: build the feature")), "{tl:?}");
    assert!(tl.events.iter().any(|e| e.kind == AgentEventKind::User && e.text.contains("steer: also add tests")), "{tl:?}");
    assert!(!tl.turn_open);

    std::env::remove_var("TEA_FAKE_CODEX_APPROVAL");
    std::env::remove_var("TEA_FAKE_CODEX_DIR");
}

#[test]
fn codex_fake_external_thread_is_forked_before_control() {
    let _guard = lock();
    let (root, ws) = tmp("codex-fork");
    let paths = AgentPaths::for_root(&root).with_bins(None, Some(fake_codex()));
    let codex_dir = paths.codex_home.clone();
    std::fs::create_dir_all(&codex_dir).unwrap();
    std::env::set_var("TEA_FAKE_CODEX_DIR", &codex_dir);
    std::env::remove_var("TEA_FAKE_CODEX_APPROVAL");

    let ext_id = "aaaaaaaa-1111-7000-8000-000000000001";
    let rollout = codex_dir.join("sessions").join("2026").join("12").join("29").join(format!("rollout-2026-12-29T00-00-00-{ext_id}.jsonl"));
    let ws_str = ws.to_string_lossy().to_string();
    let now = (now_ms() / 1000) as i64;
    write_lines(
        &rollout,
        &[
            json!({"timestamp":now,"type":"session_meta","payload":{"id":ext_id,"cwd":ws_str,"timestamp":now,"source":"vscode","originator":"codex-tui","model":"fake-model"}}),
            json!({"timestamp":now,"type":"event_msg","payload":{"type":"task_started","turn_id":"t-ext"}}),
            json!({"timestamp":now,"type":"event_msg","payload":{"type":"item_completed","thread_id":ext_id,"turn_id":"t-ext","item":{"type":"UserMessage","id":"u-ext","content":[{"type":"text","text":"external question"}]}}}),
            json!({"timestamp":now,"type":"event_msg","payload":{"type":"item_completed","thread_id":ext_id,"turn_id":"t-ext","item":{"type":"AgentMessage","id":"a-ext","content":[{"type":"text","text":"external answer"}],"phase":"final"}}}),
            json!({"timestamp":now,"type":"event_msg","payload":{"type":"task_complete","turn_id":"t-ext"}}),
        ],
    );
    let threads = json!([{"id":ext_id,"cwd":ws_str,"name":"External task","preview":"external question","model":"fake-model","created_at":now,"updated_at":now,"path":rollout.to_string_lossy()}]);
    std::fs::write(codex_dir.join("threads.json"), serde_json::to_vec_pretty(&threads).unwrap()).unwrap();

    let mut hub = Hub::new(paths.clone());
    let snap = hub.refresh();
    let key = format!("codex:{ext_id}");
    let ext = snap.agents.iter().find(|a| a.key == key).expect("external codex rollout listed");
    assert!(!ext.live && !ext.managed);
    assert!(ext.capabilities.fork_required && ext.capabilities.follow_up && !ext.capabilities.steer);
    assert_eq!(ext.title, "external question");
    let tl = hub.timeline(&key).unwrap();
    assert!(tl.events.iter().any(|e| e.kind == AgentEventKind::User && e.text == "external question"));
    assert!(tl.events.iter().any(|e| e.kind == AgentEventKind::Assistant && e.text == "external answer"));

    let out = hub.send(&key, "take over please", false).unwrap();
    assert!(out.forked, "{out:?}");
    assert_ne!(out.key, key);
    assert!(out.key.starts_with("codex:"));
    std::thread::sleep(Duration::from_millis(150));
    let snap2 = hub.refresh();
    let copy = snap2.agents.iter().find(|a| a.key == out.key).expect("forked codex thread listed");
    assert!(copy.managed && copy.live);
    assert_eq!(copy.status, AgentStatus::Idle, "{copy:?}");
    assert!(copy.capabilities.same_session && !copy.capabilities.fork_required);
    let new_tl = hub.timeline(&out.key).unwrap();
    assert!(new_tl.events.iter().any(|e| e.kind == AgentEventKind::Assistant && e.text.contains("ack: take over please")), "{new_tl:?}");
    assert!(new_tl.events.iter().any(|e| e.kind == AgentEventKind::Assistant && e.text == "external answer"), "fork copies prior history: {new_tl:?}");

    // The external original is still listed unmanaged and its rollout is untouched.
    let orig = snap2.agents.iter().find(|a| a.key == key).unwrap();
    assert!(!orig.managed && !orig.live);
    let lines = std::fs::read_to_string(&rollout).unwrap().lines().count();
    assert_eq!(lines, 5);

    std::env::remove_var("TEA_FAKE_CODEX_DIR");
}

#[test]
fn acp_fake_spawn_permission_and_follow_up() {
    let _guard = lock();
    let (root, ws) = tmp("acp");
    let paths = AgentPaths::for_root(&root);
    let fake = PathBuf::from(env!("CARGO_BIN_EXE_tea-fake-acp"));
    std::env::set_var("TEA_ACP_BIN_GEMINI", &fake);
    std::env::set_var("TEA_FAKE_ACP_PERMISSION", "1");

    let mut hub = Hub::new(paths);
    let out = hub
        .spawn(SpawnRequest {
            provider: Provider::Acp,
            agent_id: Some("gemini".into()),
            cwd: ws.to_string_lossy().to_string(),
            prompt: "hello acp".into(),
            model: None,
            permission: None,
            isolate: None,
        })
        .expect("fake ACP session starts via the gemini catalog entry");
    assert!(out.key.starts_with("acp:gemini:"), "{}", out.key);
    let key = out.key.clone();

    // Wait for the permission request; the agent must surface it instead of auto-approving.
    let mut snap = hub.refresh();
    let mut approval = None;
    for _ in 0..60 {
        std::thread::sleep(Duration::from_millis(60));
        snap = hub.refresh();
        if let Some(a) = snap.approvals.iter().find(|a| a.key == key) {
            approval = Some(a.clone());
            break;
        }
    }
    let approval = approval.expect("fake ACP agent asked for permission");
    let agent = snap.agents.iter().find(|a| a.key == key).expect("ACP agent is listed in the fleet");
    assert_eq!(agent.provider, Provider::Acp);
    assert_eq!(agent.agent_id.as_deref(), Some("gemini"));
    assert_eq!(agent.status, AgentStatus::WaitingApproval, "{agent:?}");
    assert!(agent.managed && agent.live);
    assert_eq!(agent.pending_approvals, 1);
    let tl = hub.timeline(&key).unwrap();
    assert!(tl.events.iter().any(|e| e.kind == AgentEventKind::User && e.text == "hello acp"), "{tl:?}");

    hub.answer_approval(&approval.key, &approval.request_id, "accept").expect("approval reaches the ACP worker");
    let mut idle = false;
    for _ in 0..80 {
        std::thread::sleep(Duration::from_millis(60));
        snap = hub.refresh();
        if let Some(a) = snap.agents.iter().find(|a| a.key == key) {
            if a.status == AgentStatus::Idle {
                idle = true;
                break;
            }
        }
    }
    assert!(idle, "ACP agent returns to idle after the turn (snapshot: {:?})", snap.agents.iter().find(|a| a.key == key));
    let tl = hub.timeline(&key).unwrap();
    let texts: String = tl.events.iter().map(|e| format!("{:?}|{}|{}\n", e.kind, e.title.clone().unwrap_or_default(), e.text)).collect();
    assert!(texts.contains("permission selected"), "approval decision reached the agent:\n{texts}");
    assert!(texts.contains("echo: hello acp"), "assistant stream is in the timeline:\n{texts}");
    assert!(tl.events.iter().any(|e| e.kind == AgentEventKind::ToolCall), "tool calls are in the timeline:\n{texts}");
    assert!(tl.events.iter().any(|e| e.kind == AgentEventKind::Reasoning), "thoughts are in the timeline:\n{texts}");

    // Follow-up turn (the fake asks for permission again; auto-answer it while waiting).
    let out2 = hub.send(&key, "second turn", false).expect("follow-up prompt queues on the ACP session");
    assert_eq!(out2.key, key);
    assert!(!out2.queued);
    let mut second_done = false;
    for _ in 0..100 {
        std::thread::sleep(Duration::from_millis(60));
        snap = hub.refresh();
        for ap in snap.approvals.clone() {
            let _ = hub.answer_approval(&ap.key, &ap.request_id, "accept");
        }
        let tl = hub.timeline(&key).unwrap();
        let has_second = tl.events.iter().any(|e| e.kind == AgentEventKind::Assistant && e.text.contains("echo: second turn"));
        let idle_now = snap.agents.iter().find(|a| a.key == key).map(|a| a.status == AgentStatus::Idle).unwrap_or(false);
        if has_second && idle_now && snap.approvals.is_empty() {
            second_done = true;
            break;
        }
    }
    assert!(second_done, "second ACP turn completes");

    drop(hub);
    std::env::remove_var("TEA_FAKE_ACP_PERMISSION");
    std::env::remove_var("TEA_ACP_BIN_GEMINI");
}

fn git_ok(dir: &Path, args: &[&str]) -> bool {
    std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn init_git_repo(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    assert!(git_ok(dir, &["init"]));
    assert!(git_ok(dir, &["config", "user.name", "Tea Test"]));
    assert!(git_ok(dir, &["config", "user.email", "tea-test@example.invalid"]));
    std::fs::write(dir.join("README.md"), "base\n").unwrap();
    assert!(git_ok(dir, &["add", "-A"]));
    assert!(git_ok(dir, &["commit", "-m", "init"]));
}

/// The user has opened `packages/app`, not the whole repository.
#[test]
fn an_isolated_agent_works_in_the_folder_that_was_opened() {
    let _guard = lock();
    let (root, repo) = tmp("wt-subfolder");
    init_git_repo(&repo);
    let ws = repo.join("packages").join("app");
    std::fs::create_dir_all(&ws).unwrap();
    let paths = AgentPaths::for_root(&root).with_bins(Some(fake_claude()), None);
    std::fs::create_dir_all(&paths.claude_home).unwrap();
    std::env::set_var("TEA_FAKE_CLAUDE_DIR", &paths.claude_home);
    std::env::set_var("TEA_FAKE_CLAUDE_TURN_MS", "150");
    std::env::remove_var("TEA_FAKE_CLAUDE_TOOL_PATH");
    std::env::remove_var("TEA_AGENT_ISOLATE");

    let mut hub = Hub::new(paths);
    let spawned = hub
        .spawn(SpawnRequest {
            provider: Provider::Claude,
            agent_id: None,
            cwd: ws.to_string_lossy().to_string(),
            prompt: "edit the app".into(),
            model: None,
            permission: Some("plan".into()),
            isolate: None,
        })
        .unwrap();
    let wt = spawned.worktree.clone().expect("a git repo spawn gets an isolated worktree");
    std::thread::sleep(Duration::from_millis(260));
    let snap = hub.refresh();
    let agent = snap.agents.iter().find(|x| x.key == spawned.key).expect("the agent is listed");
    let works_in = Path::new(agent.workspace.as_deref().unwrap()).canonicalize().unwrap();
    assert_eq!(works_in, Path::new(&wt.path).join("packages").join("app").canonicalize().unwrap());

    // The worktree is still the whole repository, for the diff as well as for cleaning up.
    std::fs::write(works_in.join("main.txt"), "app\n").unwrap();
    let diff = hub.agent_diff(&spawned.key).unwrap();
    assert!(diff.contains("packages/app/main.txt"), "{diff}");
    hub.agent_cleanup(&spawned.key, true).unwrap();
    assert!(!Path::new(&wt.path).exists());
    std::env::remove_var("TEA_FAKE_CLAUDE_DIR");
}

#[test]
fn hub_isolates_agents_in_worktrees_and_merges_with_ci() {
    let _guard = lock();
    let (root, ws) = tmp("wt-isolation");
    init_git_repo(&ws);
    let paths = AgentPaths::for_root(&root).with_bins(Some(fake_claude()), None);
    let claude_dir = paths.claude_home.clone();
    std::fs::create_dir_all(&claude_dir).unwrap();
    std::env::set_var("TEA_FAKE_CLAUDE_DIR", &claude_dir);
    std::env::set_var("TEA_FAKE_CLAUDE_TURN_MS", "150");
    std::env::remove_var("TEA_FAKE_CLAUDE_TOOL_PATH");
    std::env::remove_var("TEA_AGENT_ISOLATE");

    let mut hub = Hub::new(paths.clone());
    let ws_str = ws.to_string_lossy().to_string();
    let a = hub
        .spawn(SpawnRequest {
            provider: Provider::Claude,
            agent_id: None,
            cwd: ws_str.clone(),
            prompt: "edit the readme".into(),
            model: None,
            permission: Some("plan".into()),
            isolate: None,
        })
        .expect("agent A spawns in an auto-created worktree");
    let wt_a = a.worktree.clone().expect("a git repo spawn gets an isolated worktree");
    assert!(wt_a.branch.starts_with("tea/agent-"), "{}", wt_a.branch);
    assert!(Path::new(&wt_a.path).is_dir());
    assert!(Path::new(&wt_a.path).join("README.md").is_file());
    assert_ne!(Path::new(&wt_a.path), ws.as_path());
    std::thread::sleep(Duration::from_millis(260));
    let snap = hub.refresh();
    let agent_a = snap.agents.iter().find(|x| x.key == a.key).expect("agent A listed");
    assert_eq!(agent_a.worktree.as_ref().map(|w| w.id.as_str()), Some(wt_a.id.as_str()));
    assert_eq!(
        Path::new(agent_a.workspace.as_deref().unwrap()).canonicalize().unwrap(),
        Path::new(&wt_a.path).canonicalize().unwrap(),
        "agent runs in the worktree directory"
    );

    // Agent A edits README + adds a file inside its own worktree (main stays clean).
    std::fs::write(Path::new(&wt_a.path).join("README.md"), "base\nagent A\n").unwrap();
    std::fs::write(Path::new(&wt_a.path).join("agent_a.txt"), "a\n").unwrap();
    let diff_a = hub.agent_diff(&a.key).unwrap();
    assert!(diff_a.contains("agent A") && diff_a.contains("agent_a.txt"), "{diff_a}");
    assert_eq!(std::fs::read_to_string(ws.join("README.md")).unwrap().replace("\r\n", "\n"), "base\n");

    // Agent B (same repo) edits the same repo-relative path → merge-risk conflict (not paused).
    let b = hub
        .spawn(SpawnRequest {
            provider: Provider::Claude,
            agent_id: None,
            cwd: ws_str.clone(),
            prompt: "edit the readme differently".into(),
            model: None,
            permission: Some("plan".into()),
            isolate: None,
        })
        .expect("agent B spawns in its own worktree");
    let wt_b = b.worktree.clone().expect("agent B has a worktree");
    assert_ne!(wt_a.id, wt_b.id);
    std::thread::sleep(Duration::from_millis(260));
    hub.refresh();
    std::fs::write(Path::new(&wt_b.path).join("README.md"), "base\nagent B\n").unwrap();
    let snap = hub.refresh();
    let risk = snap.conflicts.iter().find(|c| c.kind == "merge_risk" && c.path == "README.md").expect("merge conflict risk reported");
    assert!(risk.agents.contains(&a.key) && risk.agents.contains(&b.key), "{risk:?}");
    assert!(!risk.paused && risk.later.is_none());

    // A dirty main workspace refuses `apply`.
    std::fs::write(ws.join("README.md"), "dirty main\n").unwrap();
    let err = hub.agent_apply(&a.key).unwrap_err();
    assert!(err.contains("main workspace has tracked"), "{err}");
    std::fs::write(ws.join("README.md"), "base\n").unwrap();

    // CI-verified merge of A: an integration worktree runs the check, then commits to main.
    let merged = hub.agent_merge(&a.key, &["git rev-parse --verify HEAD".to_string()], true, 30).unwrap();
    assert!(merged.committed && merged.checks.len() == 1 && merged.checks[0].success);
    assert_eq!(std::fs::read_to_string(ws.join("README.md")).unwrap().replace("\r\n", "\n"), "base\nagent A\n");
    assert_eq!(std::fs::read_to_string(ws.join("agent_a.txt")).unwrap().replace("\r\n", "\n"), "a\n");
    assert!(git_ok(&ws, &["status", "--porcelain"]));

    // Merging B now fails cleanly on the integration worktree; main keeps A's result.
    let err = hub.agent_merge(&b.key, &["git rev-parse --verify HEAD".to_string()], true, 30).unwrap_err();
    assert!(err.contains("merge conflict") || err.contains("does not apply cleanly") || err.contains("CI check failed"), "{err}");
    assert_eq!(std::fs::read_to_string(ws.join("README.md")).unwrap().replace("\r\n", "\n"), "base\nagent A\n");

    // Cleanup removes the worktrees; the main workspace wasn't touched by cleanup.
    hub.agent_cleanup(&a.key, true).unwrap();
    hub.agent_cleanup(&b.key, true).unwrap();
    assert!(!Path::new(&wt_a.path).exists());
    assert!(!Path::new(&wt_b.path).exists());
    assert_eq!(std::fs::read_to_string(ws.join("README.md")).unwrap().replace("\r\n", "\n"), "base\nagent A\n");

    std::env::remove_var("TEA_FAKE_CLAUDE_DIR");
    std::env::remove_var("TEA_FAKE_CLAUDE_TURN_MS");
}

#[test]
fn hub_warns_by_default_on_shared_workspace_conflict_and_pauses_when_opted_in() {
    let _guard = lock();
    std::env::set_var("TEA_FAKE_CLAUDE_TURN_MS", "100");
    std::env::set_var("TEA_FAKE_CLAUDE_TOOL_PATH", "src/shared.rs");
    std::env::remove_var("TEA_AGENT_ISOLATE");

    // ---- default policy: warn only; BOTH agents keep working (both features may be needed) ----
    std::env::remove_var("TEA_AGENT_CONFLICT_POLICY");
    {
        let (root, ws) = tmp("shared-warn");
        let paths = AgentPaths::for_root(&root).with_bins(Some(fake_claude()), None);
        let claude_dir = paths.claude_home.clone();
        std::fs::create_dir_all(&claude_dir).unwrap();
        std::env::set_var("TEA_FAKE_CLAUDE_DIR", &claude_dir);
        let mut hub = Hub::new(paths.clone());
        let ws_str = ws.to_string_lossy().to_string();
        let a = hub
            .spawn(SpawnRequest {
                provider: Provider::Claude,
                agent_id: None,
                cwd: ws_str.clone(),
                prompt: "agent A work".into(),
                model: None,
                permission: Some("plan".into()),
                isolate: Some(false),
            })
            .unwrap();
        std::thread::sleep(Duration::from_millis(220));
        hub.refresh();
        std::thread::sleep(Duration::from_millis(1100));
        let b = hub
            .spawn(SpawnRequest {
                provider: Provider::Claude,
                agent_id: None,
                cwd: ws_str.clone(),
                prompt: "agent B work".into(),
                model: None,
                permission: Some("plan".into()),
                isolate: Some(false),
            })
            .unwrap();
        std::thread::sleep(Duration::from_millis(240));
        let snap = hub.refresh();
        let conflict = snap.conflicts.iter().find(|c| c.kind == "shared_write" && c.path == "src/shared.rs").expect("shared-write overlap reported");
        assert_eq!(conflict.agents.len(), 2, "{conflict:?}");
        assert_eq!(conflict.later.as_deref(), Some(b.key.as_str()), "{conflict:?}");
        assert!(!conflict.paused, "default policy must not pause anyone: {conflict:?}");
        assert!(conflict.message.contains("Both continue"), "{}", conflict.message);
        let a_agent = snap.agents.iter().find(|x| x.key == a.key).unwrap();
        let b_agent = snap.agents.iter().find(|x| x.key == b.key).unwrap();
        assert!(!a_agent.paused && !b_agent.paused, "neither agent is paused by default");
        // Neither agent is blocked: both can receive follow-ups so parallel features progress.
        let sent_b = hub.send(&b.key, "continue feature B", false).expect("later writer is not blocked in warn mode");
        assert_eq!(sent_b.key, b.key);
        let sent_a = hub.send(&a.key, "continue feature A", false).expect("earlier writer is not blocked");
        assert_eq!(sent_a.key, a.key);
    }

    // ---- opt-in strict policy: pause the later writer and interrupt it if busy ----
    std::env::set_var("TEA_AGENT_CONFLICT_POLICY", "pause");
    {
        let (root, ws) = tmp("shared-pause");
        let paths = AgentPaths::for_root(&root).with_bins(Some(fake_claude()), None);
        let claude_dir = paths.claude_home.clone();
        std::fs::create_dir_all(&claude_dir).unwrap();
        std::env::set_var("TEA_FAKE_CLAUDE_DIR", &claude_dir);
        let mut hub = Hub::new(paths.clone());
        let ws_str = ws.to_string_lossy().to_string();
        let a = hub
            .spawn(SpawnRequest {
                provider: Provider::Claude,
                agent_id: None,
                cwd: ws_str.clone(),
                prompt: "agent A work".into(),
                model: None,
                permission: Some("plan".into()),
                isolate: Some(false),
            })
            .unwrap();
        std::thread::sleep(Duration::from_millis(220));
        hub.refresh();
        std::thread::sleep(Duration::from_millis(1100));
        let b = hub
            .spawn(SpawnRequest {
                provider: Provider::Claude,
                agent_id: None,
                cwd: ws_str.clone(),
                prompt: "agent B work".into(),
                model: None,
                permission: Some("plan".into()),
                isolate: Some(false),
            })
            .unwrap();
        std::thread::sleep(Duration::from_millis(240));
        let snap = hub.refresh();
        let conflict =
            snap.conflicts.iter().find(|c| c.kind == "shared_write" && c.path == "src/shared.rs").expect("shared-write conflict detected in pause mode");
        assert!(conflict.paused);
        assert_eq!(conflict.later.as_deref(), Some(b.key.as_str()), "{conflict:?}");
        let b_agent = snap.agents.iter().find(|x| x.key == b.key).unwrap();
        assert!(b_agent.paused, "{b_agent:?}");
        assert!(b_agent.conflict_note.as_deref().unwrap_or("").contains("src/shared.rs"));
        assert_eq!(b_agent.pause_reason, Some(PauseReason::Conflict { path: "src/shared.rs".into(), other: a.key.clone() }));
        let bus = tea_bus::Bus::discover(&ws, &paths.tea_home);
        let b_peer = bus.peer(&b.key).expect("paused agent published to bus");
        assert_eq!(b_peer.status, tea_bus::PeerStatus::Paused);
        assert!(b_peer.online, "paused is a reporting peer, not offline");
        let err = hub.send(&b.key, "continue", false).unwrap_err();
        assert!(err.contains("paused") && err.contains("src/shared.rs"), "{err}");
        let ok = hub.send(&a.key, "second step", false).unwrap();
        assert_eq!(ok.key, a.key);
        let msg = hub.resume_agent(&b.key).unwrap();
        assert!(msg.contains("Resumed"), "{msg}");
        let snap2 = hub.refresh();
        let b_agent2 = snap2.agents.iter().find(|x| x.key == b.key).unwrap();
        assert!(!b_agent2.paused);
        assert_eq!(b_agent2.pause_reason, None);
        let b_peer_resumed = bus.peer(&b.key).unwrap();
        assert_eq!(b_peer_resumed.status, tea_bus::PeerStatus::from(b_agent2.canonical_state()));
        assert_ne!(b_peer_resumed.status, tea_bus::PeerStatus::Paused);
        assert_eq!(hub.send(&b.key, "guided step", false).unwrap().key, b.key);

        // A new later writer C takes over the pause; B is resumed automatically.
        std::thread::sleep(Duration::from_millis(1100));
        let c = hub
            .spawn(SpawnRequest {
                provider: Provider::Claude,
                agent_id: None,
                cwd: ws_str.clone(),
                prompt: "agent C work".into(),
                model: None,
                permission: Some("plan".into()),
                isolate: Some(false),
            })
            .unwrap();
        std::thread::sleep(Duration::from_millis(240));
        let snap3 = hub.refresh();
        let conflict3 = snap3.conflicts.iter().find(|c| c.kind == "shared_write" && c.path == "src/shared.rs").expect("conflict still reported");
        assert_eq!(conflict3.later.as_deref(), Some(c.key.as_str()), "latest writer becomes the paused one: {conflict3:?}");
        assert!(conflict3.paused);
        assert!(conflict3.agents.contains(&b.key) && conflict3.agents.contains(&c.key), "{conflict3:?}");
        assert!(snap3.agents.iter().find(|x| x.key == c.key).unwrap().paused, "C paused");
        assert!(!snap3.agents.iter().find(|x| x.key == b.key).unwrap().paused, "B resumed when no longer the later writer");
        assert_eq!(bus.peer(&c.key).map(|p| p.status), Some(tea_bus::PeerStatus::Paused), "C publishes Paused on the bus");
        assert_ne!(bus.peer(&b.key).map(|p| p.status), Some(tea_bus::PeerStatus::Paused), "B no longer publishes Paused");
    }

    std::env::remove_var("TEA_AGENT_CONFLICT_POLICY");
    std::env::remove_var("TEA_FAKE_CLAUDE_TOOL_PATH");
    std::env::remove_var("TEA_FAKE_CLAUDE_DIR");
    std::env::remove_var("TEA_FAKE_CLAUDE_TURN_MS");
}

// ---------------------------------------------------------------------------
// Session-scoped harness capability injection (MCP + bridge + hooks + skills)
// ---------------------------------------------------------------------------

fn fake_bridge() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_tea-mcp-bridge"))
}

fn same_path(raw: &str, expected: &Path) -> bool {
    let p = Path::new(raw);
    match (p.canonicalize(), expected.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => p == expected,
    }
}

/// Install one enabled Tea plugin (skill + command + hook + stdio MCP server) under
/// `tea_home`, plus a Tea project skill in the workspace.
fn write_caps_plugin(tea_home: &Path, ws: &Path) {
    let dir = tea_home.join("plugins").join("caps-plugin");
    std::fs::create_dir_all(dir.join("skills").join("plugin-skill")).unwrap();
    std::fs::create_dir_all(dir.join("commands")).unwrap();
    let manifest = json!({
        "name": "caps-plugin",
        "version": "1.0.0",
        "description": "Harness capability injection test plugin",
        "author": "Tea Test",
        "hooks": [{"event": "pre_tool", "command": "echo tea-hook", "matcher": "mcp__*"}],
        "mcp": [{
            "name": "plugin_mcp",
            "command": "plugin-mcp-bin",
            "args": ["--stdio"],
            "env": {"PLUGIN_MCP_ENV": "1"}
        }]
    });
    std::fs::write(dir.join("plugin.json"), serde_json::to_vec_pretty(&manifest).unwrap()).unwrap();
    std::fs::write(dir.join("skills/plugin-skill/SKILL.md"), "---\nname: plugin-skill\ndescription: Skill from the test plugin\n---\n\nPLUGIN SKILL BODY\n")
        .unwrap();
    std::fs::write(dir.join("commands/hello.md"), "# Hello\nSay hello to the plugin command.\n").unwrap();
    std::fs::create_dir_all(tea_home.join("plugins")).unwrap();
    std::fs::write(tea_home.join("plugins/state.json"), serde_json::to_vec(&json!({"caps-plugin": true})).unwrap()).unwrap();
    let proj_skill = ws.join(".tea/skills/tea-proj-skill/SKILL.md");
    std::fs::create_dir_all(proj_skill.parent().unwrap()).unwrap();
    std::fs::write(&proj_skill, "---\nname: tea-proj-skill\ndescription: Tea project skill\n---\n\nTEA PROJ BODY\n").unwrap();
}

fn opt_value<'a>(opts: &'a [String], prefix: &str) -> Option<&'a str> {
    opts.iter().find_map(|o| o.strip_prefix(prefix))
}

fn str_vec(value: &serde_json::Value) -> Vec<String> {
    value.as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

#[test]
fn claude_fake_injects_session_scoped_harness_capabilities_and_cleans_up() {
    let _guard = lock();
    let (root, ws) = tmp("claude-inject");
    let paths = AgentPaths::for_root(&root).with_bins(Some(fake_claude()), None);
    let claude_dir = paths.claude_home.clone();
    std::fs::create_dir_all(&claude_dir).unwrap();
    let tea_home = paths.tea_home.clone();
    write_caps_plugin(&tea_home, &ws);
    let bridge = fake_bridge();
    std::env::set_var("TEA_FAKE_CLAUDE_DIR", &claude_dir);
    std::env::set_var("TEA_FAKE_CLAUDE_TURN_MS", "100");
    std::env::set_var("TEA_BRIDGE_BIN", &bridge);
    std::env::remove_var("TEA_FAKE_CLAUDE_TOOL_PATH");
    std::env::remove_var("TEA_FAKE_CLAUDE_REPLY_SUFFIX");
    std::env::remove_var("TEA_AGENT_ISOLATE");
    std::env::remove_var("TEA_AGENT_CONFLICT_POLICY");

    let mut hub = Hub::new(paths.clone());
    let ws_str = ws.to_string_lossy().to_string();
    let spawned = hub
        .spawn(SpawnRequest {
            provider: Provider::Claude,
            agent_id: None,
            cwd: ws_str.clone(),
            prompt: "inject check".into(),
            model: None,
            permission: Some("plan".into()),
            isolate: Some(false),
        })
        .expect("claude spawn with injection");
    let key = spawned.key.clone();
    assert!(key.starts_with("claude:"), "{key}");

    // 1. The fake Claude CLI captured the session-scoped flags and injected files at launch.
    let state: serde_json::Value = serde_json::from_slice(&std::fs::read(claude_dir.join("state.json")).unwrap()).unwrap();
    let sid = key.strip_prefix("claude:").unwrap();
    let rec = state["agents"].as_array().unwrap().iter().find(|a| a["sessionId"] == sid).expect("background session recorded by fake claude");
    let opts = str_vec(&rec["saved_opts"]);
    assert!(opts.iter().any(|o| o.starts_with("--mcp-config=")), "missing --mcp-config: {opts:?}");
    assert!(opts.iter().any(|o| o.starts_with("--settings=")), "missing --settings: {opts:?}");
    assert!(opts.iter().any(|o| o.starts_with("--plugin-dir=")), "missing --plugin-dir: {opts:?}");
    assert!(!opts.iter().any(|o| o == "--strict-mcp-config"), "native MCP configs must stay enabled: {opts:?}");

    let mcp: serde_json::Value = serde_json::from_str(rec["mcp_config_json"].as_str().expect("mcp config file was captured")).unwrap();
    let servers = mcp["mcpServers"].as_object().expect("mcpServers map");
    assert_eq!(servers["plugin_mcp"]["type"], "stdio");
    assert_eq!(servers["plugin_mcp"]["command"], "plugin-mcp-bin");
    assert_eq!(servers["plugin_mcp"]["args"], json!(["--stdio"]));
    assert_eq!(servers["plugin_mcp"]["env"], json!({"PLUGIN_MCP_ENV": "1"}));
    let bridge_entry = &servers["tea_harness"];
    assert_eq!(bridge_entry["type"], "stdio");
    assert_eq!(bridge_entry["command"], bridge.to_string_lossy().as_ref());
    let bridge_args = str_vec(&bridge_entry["args"]);
    let arg_of = |flag: &str| bridge_args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone());
    assert!(arg_of("--cwd").map(|v| same_path(&v, &ws)).unwrap_or(false), "{bridge_args:?}");
    assert!(arg_of("--config-dir").map(|v| same_path(&v, &tea_home)).unwrap_or(false), "{bridge_args:?}");
    assert!(arg_of("--home").map(|v| same_path(&v, &root)).unwrap_or(false), "{bridge_args:?}");
    assert!(arg_of("--session").is_some(), "bridge must receive --session: {bridge_args:?}");

    let settings: serde_json::Value = serde_json::from_str(rec["settings_json"].as_str().expect("settings file was captured")).unwrap();
    assert_eq!(settings["hooks"]["PreToolUse"][0]["matcher"], "^mcp__.*$", "{settings}");
    assert_eq!(settings["hooks"]["PreToolUse"][0]["hooks"][0]["type"], "command");
    assert_eq!(settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"], "echo tea-hook");

    // 2. Ephemeral Claude plugin overlay lives under the session temp dir (skills + commands).
    let plugin_dir = PathBuf::from(opt_value(&opts, "--plugin-dir=").expect("plugin dir flag"));
    assert!(plugin_dir.starts_with(tea_home.join("agent-sessions")), "{}", plugin_dir.display());
    assert!(plugin_dir.join("plugin.json").is_file());
    assert!(plugin_dir.join("skills/plugin-skill/SKILL.md").is_file());
    assert!(plugin_dir.join("skills/tea-proj-skill/SKILL.md").is_file());
    assert!(plugin_dir.join("commands/caps-plugin-hello.md").is_file());
    let mcp_path = Path::new(opt_value(&opts, "--mcp-config=").expect("mcp config flag"));
    assert!(mcp_path.starts_with(tea_home.join("agent-sessions")));
    // After the native session id is resolved the hub rewrites the file with the final
    // session key (`claude:<sid>`) while keeping the same path Claude saved.
    let refreshed: serde_json::Value = serde_json::from_slice(&std::fs::read(mcp_path).unwrap()).unwrap();
    let refreshed_args = str_vec(&refreshed["mcpServers"]["tea_harness"]["args"]);
    assert!(
        refreshed_args.windows(2).any(|w| w[0] == "--session" && w[1] == key),
        "rewritten bridge args must carry the resolved session key: {refreshed_args:?}"
    );

    // 3. Zero pollution: nothing Tea-owned is written into ~/.claude, ~/.codex or workspace agent dirs.
    assert!(!claude_dir.join("settings.json").exists() && !claude_dir.join("claude-mcp.json").exists() && !claude_dir.join("skills").exists());
    assert!(!root.join(".codex").exists());
    assert!(!ws.join(".claude").exists() && !ws.join(".agents").exists() && !ws.join(".dsh").exists());

    // 4. Hub reports the injected capabilities for the managed session.
    let caps = hub.capability_info(&key).expect("capability info for claude session");
    assert!(caps.bridge && caps.bridge_server.as_deref() == Some("tea_harness"), "{caps:?}");
    assert!(caps.servers.iter().any(|s| s == "plugin_mcp"));
    assert!(caps.hooks >= 1);
    assert!(caps.plugins.iter().any(|p| p == "caps-plugin"));
    assert!(Path::new(&caps.dir).is_dir());
    assert!(mcp_path.is_file() && plugin_dir.is_dir());

    // 5. The injected bridge entry is a working stdio MCP server using the captured args.
    {
        use std::io::{BufRead, BufReader, Write};
        use std::process::{Command, Stdio};
        let mut child = Command::new(bridge_entry["command"].as_str().unwrap())
            .args(bridge_args.iter().map(|s| s.as_str()))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn injected bridge command");
        let mut stdin = child.stdin.take().unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap());
        let send = |stdin: &mut std::process::ChildStdin, v: serde_json::Value| {
            writeln!(stdin, "{v}").unwrap();
            stdin.flush().unwrap();
        };
        send(&mut stdin, json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}}));
        send(&mut stdin, json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"tea_skill_load","arguments":{"name":"plugin-skill"}}}));
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let init: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "tea-mcp-bridge", "{init}");
        line.clear();
        reader.read_line(&mut line).unwrap();
        let call: serde_json::Value = serde_json::from_str(line.trim()).unwrap();
        assert!(call["result"]["content"][0]["text"].as_str().unwrap_or("").contains("PLUGIN SKILL BODY"), "{call}");
        drop(stdin);
        let status = child.wait().unwrap();
        assert!(status.success(), "bridge must exit cleanly on stdin EOF: {status:?}");
    }

    // 6. Explicit stop releases the session temp dir and leaves native roots untouched.
    let sessions_root = tea_home.join("agent-sessions");
    let stopped = hub.stop(&key).expect("stop claude session");
    assert!(stopped.to_lowercase().contains("stopped"), "{stopped}");
    assert!(!plugin_dir.exists(), "plugin overlay removed on stop");
    assert!(!mcp_path.exists(), "mcp config removed on stop");
    assert!(hub.capability_info(&key).is_none(), "capability entry released on stop");
    assert!(!sessions_root.exists() || sessions_root.read_dir().unwrap().next().is_none(), "no capability temp dirs left after stop");

    // 7. Dropping the hub cleans any remaining bundles as well.
    drop(hub);
    std::env::remove_var("TEA_FAKE_CLAUDE_DIR");
    std::env::remove_var("TEA_FAKE_CLAUDE_TURN_MS");
    std::env::remove_var("TEA_BRIDGE_BIN");
}

#[test]
fn codex_fake_injects_thread_scoped_mcp_config_on_start_and_fork() {
    let _guard = lock();
    let (root, ws) = tmp("codex-inject");
    let paths = AgentPaths::for_root(&root).with_bins(None, Some(fake_codex()));
    let codex_dir = paths.codex_home.clone();
    std::fs::create_dir_all(&codex_dir).unwrap();
    let tea_home = paths.tea_home.clone();
    write_caps_plugin(&tea_home, &ws);
    let bridge = fake_bridge();
    std::env::set_var("TEA_FAKE_CODEX_DIR", &codex_dir);
    std::env::set_var("TEA_BRIDGE_BIN", &bridge);
    std::env::remove_var("TEA_FAKE_CODEX_APPROVAL");
    std::env::remove_var("TEA_AGENT_ISOLATE");
    std::env::remove_var("TEA_AGENT_CONFLICT_POLICY");

    // Seed an external thread BEFORE the app-server starts (the fake loads threads.json at startup).
    let ws_str = ws.to_string_lossy().to_string();
    let ext_id = "bbbbbbbb-1111-7000-8000-000000000002";
    let rollout = codex_dir.join("sessions").join("2026").join("12").join("29").join(format!("rollout-2026-12-29T00-00-00-{ext_id}.jsonl"));
    let now = (now_ms() / 1000) as i64;
    write_lines(
        &rollout,
        &[
            json!({"timestamp":now,"type":"session_meta","payload":{"id":ext_id,"cwd":ws_str,"timestamp":now,"source":"vscode","originator":"codex-tui","model":"fake-model"}}),
            json!({"timestamp":now,"type":"event_msg","payload":{"type":"task_started","turn_id":"t-ext"}}),
            json!({"timestamp":now,"type":"event_msg","payload":{"type":"item_completed","thread_id":ext_id,"turn_id":"t-ext","item":{"type":"UserMessage","id":"u-ext","content":[{"type":"text","text":"external question"}]}}}),
            json!({"timestamp":now,"type":"event_msg","payload":{"type":"item_completed","thread_id":ext_id,"turn_id":"t-ext","item":{"type":"AgentMessage","id":"a-ext","content":[{"type":"text","text":"external answer"}],"phase":"final"}}}),
            json!({"timestamp":now,"type":"event_msg","payload":{"type":"task_complete","turn_id":"t-ext"}}),
        ],
    );
    let threads = json!([{"id":ext_id,"cwd":ws_str,"name":"External task","preview":"external question","model":"fake-model","created_at":now,"updated_at":now,"path":rollout.to_string_lossy()}]);
    std::fs::write(codex_dir.join("threads.json"), serde_json::to_vec_pretty(&threads).unwrap()).unwrap();

    let mut hub = Hub::new(paths.clone());
    let spawned = hub
        .spawn(SpawnRequest {
            provider: Provider::Codex,
            agent_id: None,
            cwd: ws_str.clone(),
            prompt: "build the feature".into(),
            model: None,
            permission: None,
            isolate: Some(false),
        })
        .expect("codex spawn with injection");
    let tid = spawned.key.strip_prefix("codex:").unwrap().to_string();
    std::thread::sleep(Duration::from_millis(120));

    // 1. thread/start received per-thread config overrides with plugin MCP + bridge (dotted keys).
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(codex_dir.join("fake-threads.json")).unwrap()).unwrap();
    let thread = saved.as_array().unwrap().iter().find(|t| t["id"] == tid.as_str()).expect("spawned thread saved by fake app-server");
    let cfg = thread["injected_config"].as_object().expect("thread/start config overrides captured");
    assert_eq!(cfg.get("mcp_servers.plugin_mcp.command").and_then(|v| v.as_str()), Some("plugin-mcp-bin"), "{cfg:?}");
    assert_eq!(cfg.get("mcp_servers.plugin_mcp.args"), Some(&json!(["--stdio"])));
    assert_eq!(cfg.get("mcp_servers.plugin_mcp.env"), Some(&json!({"PLUGIN_MCP_ENV": "1"})));
    assert_eq!(cfg.get("mcp_servers.tea_harness.command").and_then(|v| v.as_str()), Some(bridge.to_string_lossy().as_ref()), "{cfg:?}");
    let bargs = str_vec(cfg.get("mcp_servers.tea_harness.args").expect("bridge args override"));
    assert!(bargs.windows(2).any(|w| w[0] == "--cwd" && same_path(&w[1], &ws)), "{bargs:?}");
    assert!(bargs.windows(2).any(|w| w[0] == "--config-dir" && same_path(&w[1], &tea_home)), "{bargs:?}");
    assert!(bargs.windows(2).any(|w| w[0] == "--session" && !w[1].is_empty()), "bridge must receive --session: {bargs:?}");
    assert!(!cfg.keys().any(|k| k.starts_with("hooks")), "Codex hooks are trust-gated and not injected: {cfg:?}");
    // Native Codex home is never written by Tea.
    assert!(!codex_dir.join("config.toml").exists());

    // 2. Follow-up on the loaded managed thread reuses the same thread (no re-fork/resume).
    let follow = hub.send(&spawned.key, "next step", false).expect("follow-up on managed codex thread");
    assert_eq!(follow.key, spawned.key);
    assert!(!follow.forked);

    // 3. External thread takeover: thread/fork carries the config overrides into the copy;
    //    the external original rollout is untouched (non-interrupting takeover).
    let snap = hub.refresh();
    let ext_key = format!("codex:{ext_id}");
    assert!(snap.agents.iter().any(|a| a.key == ext_key), "external thread listed");
    let taken = hub.send(&ext_key, "take over please", false).expect("external codex fork takeover");
    assert!(taken.forked && taken.key != ext_key, "{taken:?}");
    assert!(taken.key.starts_with("codex:"));
    let forked_id = taken.key.strip_prefix("codex:").unwrap().to_string();
    std::thread::sleep(Duration::from_millis(120));
    let saved2: serde_json::Value = serde_json::from_slice(&std::fs::read(codex_dir.join("fake-threads.json")).unwrap()).unwrap();
    let forked = saved2.as_array().unwrap().iter().find(|t| t["id"] == forked_id.as_str()).expect("forked thread saved");
    let fcfg = forked["injected_config"].as_object().expect("thread/fork config overrides captured");
    assert_eq!(fcfg.get("mcp_servers.plugin_mcp.command").and_then(|v| v.as_str()), Some("plugin-mcp-bin"), "{fcfg:?}");
    assert_eq!(fcfg.get("mcp_servers.tea_harness.command").and_then(|v| v.as_str()), Some(bridge.to_string_lossy().as_ref()), "{fcfg:?}");
    let original_lines = std::fs::read_to_string(&rollout).unwrap().lines().count();
    assert_eq!(original_lines, 5, "external original rollout must stay untouched");
    // The external thread itself still exists unmanaged.
    let snap2 = hub.refresh();
    let orig = snap2.agents.iter().find(|a| a.key == ext_key).unwrap();
    assert!(!orig.managed);
    // Capability info exists for forked thread only.
    let caps = hub.capability_info(&taken.key).expect("capability info for forked codex thread");
    assert!(caps.bridge && caps.servers.iter().any(|s| s == "plugin_mcp"));
    let dir = PathBuf::from(&caps.dir);
    assert!(dir.is_dir());
    assert!(hub.capability_info(&ext_key).is_none(), "external original gets no injection bundle");

    // 4. Hub shutdown/drop terminates the app-server and removes every capability temp dir.
    drop(hub);
    assert!(!dir.exists(), "codex capability dir removed on hub drop");
    let sessions_root = tea_home.join("agent-sessions");
    assert!(!sessions_root.exists() || sessions_root.read_dir().unwrap().next().is_none(), "no capability temp dirs remain");

    std::env::remove_var("TEA_FAKE_CODEX_DIR");
    std::env::remove_var("TEA_BRIDGE_BIN");
}

#[test]
fn acp_fake_receives_injected_mcp_servers_in_session_new() {
    let _guard = lock();
    let (root, ws) = tmp("acp-inject");
    let paths = AgentPaths::for_root(&root);
    let tea_home = paths.tea_home.clone();
    write_caps_plugin(&tea_home, &ws);
    let fake = PathBuf::from(env!("CARGO_BIN_EXE_tea-fake-acp"));
    let capture = root.join("acp-mcp-capture.jsonl");
    let bridge = fake_bridge();
    std::env::set_var("TEA_ACP_BIN_GEMINI", &fake);
    std::env::set_var("TEA_FAKE_ACP_MCP_CAPTURE", &capture);
    std::env::set_var("TEA_BRIDGE_BIN", &bridge);
    std::env::remove_var("TEA_FAKE_ACP_PERMISSION");
    std::env::remove_var("TEA_AGENT_CONFLICT_POLICY");

    let mut hub = Hub::new(paths.clone());
    let out = hub
        .spawn(SpawnRequest {
            provider: Provider::Acp,
            agent_id: Some("gemini".into()),
            cwd: ws.to_string_lossy().to_string(),
            prompt: "hello acp".into(),
            model: None,
            permission: None,
            isolate: Some(false),
        })
        .expect("fake ACP session starts with injected mcpServers");
    let key = out.key.clone();

    let records: Vec<serde_json::Value> = std::fs::read_to_string(&capture).unwrap().lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let rec = records.iter().find(|r| r["method"] == "session/new").expect("session/new captured from fake ACP");
    let servers = rec["mcpServers"].as_array().expect("mcpServers array in session/new");
    let plugin_srv = servers.iter().find(|s| s["name"] == "plugin_mcp").expect("plugin MCP server injected into ACP session/new");
    assert!(plugin_srv.get("type").is_none(), "ACP stdio entries are untyped: {plugin_srv}");
    assert_eq!(plugin_srv["command"], "plugin-mcp-bin");
    assert_eq!(plugin_srv["args"], json!(["--stdio"]));
    assert!(
        plugin_srv["env"].as_array().unwrap().iter().any(|e| e["name"] == "PLUGIN_MCP_ENV" && e["value"] == "1"),
        "env must use the ACP [{{name,value}}] shape: {plugin_srv}"
    );
    let bridge_srv = servers.iter().find(|s| s["name"] == "tea_harness").expect("bridge injected into ACP session/new");
    assert_eq!(bridge_srv["command"], bridge.to_string_lossy().as_ref());
    let bargs = str_vec(&bridge_srv["args"]);
    assert!(bargs.windows(2).any(|w| w[0] == "--cwd" && same_path(&w[1], &ws)), "{bargs:?}");
    assert!(bargs.windows(2).any(|w| w[0] == "--config-dir" && same_path(&w[1], &tea_home)), "{bargs:?}");
    assert!(bargs.windows(2).any(|w| w[0] == "--home" && same_path(&w[1], &root)), "{bargs:?}");
    assert!(bridge_srv["env"].as_array().map(|a| a.is_empty()).unwrap_or(false), "bridge env must be an array: {bridge_srv}");

    // Session-scoped capability dir exists while the ACP session lives; hub reports it.
    let caps = hub.capability_info(&key).expect("capability info for acp session");
    assert!(caps.bridge && caps.servers.iter().any(|s| s == "plugin_mcp"), "{caps:?}");
    let dir = PathBuf::from(&caps.dir);
    assert!(dir.is_dir());
    // Native roots untouched.
    assert!(!root.join(".claude").exists() && !root.join(".codex").exists());
    assert!(!ws.join(".claude").exists() && !ws.join(".agents").exists() && !ws.join(".dsh").exists());

    // Exiting/dropping the hub ends the ACP session and removes its capability temp dir.
    std::thread::sleep(Duration::from_millis(200));
    drop(hub);
    assert!(!dir.exists(), "ACP capability dir removed when the hub exits");
    let sessions_root = tea_home.join("agent-sessions");
    assert!(!sessions_root.exists() || sessions_root.read_dir().unwrap().next().is_none(), "no capability temp dirs remain");

    std::env::remove_var("TEA_ACP_BIN_GEMINI");
    std::env::remove_var("TEA_FAKE_ACP_MCP_CAPTURE");
    std::env::remove_var("TEA_BRIDGE_BIN");
}

#[test]
fn capture_proxy_env_routes_claude_and_codex_children() {
    let _guard = lock();
    struct Restore(Vec<(&'static str, Option<std::ffi::OsString>)>);
    impl Drop for Restore {
        fn drop(&mut self) {
            for (k, v) in &self.0 {
                match v {
                    Some(v) => std::env::set_var(k, v),
                    None => std::env::remove_var(k),
                }
            }
        }
    }
    let _restore = Restore(
        [
            "TEA_CAPTURE_CLAUDE_BASE_URL",
            "TEA_CAPTURE_CODEX_BASE_URL",
            "ANTHROPIC_BASE_URL",
            "TEA_FAKE_CLAUDE_DIR",
            "TEA_FAKE_CLAUDE_ENV_FILE",
            "TEA_FAKE_CODEX_DIR",
            "TEA_FAKE_CODEX_ARGV_FILE",
        ]
        .iter()
        .map(|k| (*k, std::env::var_os(k)))
        .collect(),
    );

    let (root, ws) = tmp("capture");
    let paths = AgentPaths::for_root(&root).with_bins(Some(fake_claude()), Some(fake_codex()));
    let claude_dir = paths.claude_home.clone();
    std::fs::create_dir_all(&claude_dir).unwrap();
    std::env::set_var("TEA_FAKE_CLAUDE_DIR", &claude_dir);
    let claude_env_file = root.join("claude-env.json");
    std::env::set_var("TEA_FAKE_CLAUDE_ENV_FILE", &claude_env_file);
    let adapter = tea_agents::claude::ClaudeAdapter::new(paths.clone());

    // Claude: capture off -> inherited ANTHROPIC_BASE_URL passes through, autoupdater stays off.
    std::env::remove_var("TEA_CAPTURE_CLAUDE_BASE_URL");
    std::env::set_var("ANTHROPIC_BASE_URL", "http://127.0.0.1:1/inherited");
    adapter.list_live().expect("fake claude list");
    let rec: serde_json::Value = serde_json::from_slice(&std::fs::read(&claude_env_file).unwrap()).unwrap();
    assert_eq!(rec["anthropic_base_url"], "http://127.0.0.1:1/inherited", "{rec}");
    assert_eq!(rec["disable_autoupdater"], "1", "{rec}");

    // Claude: capture on -> ANTHROPIC_BASE_URL overridden with the proxy URL.
    std::env::set_var("TEA_CAPTURE_CLAUDE_BASE_URL", "http://127.0.0.1:9999/a/claude");
    adapter.list_live().expect("fake claude list with capture");
    let rec: serde_json::Value = serde_json::from_slice(&std::fs::read(&claude_env_file).unwrap()).unwrap();
    assert_eq!(rec["anthropic_base_url"], "http://127.0.0.1:9999/a/claude", "{rec}");
    assert_eq!(rec["disable_autoupdater"], "1", "{rec}");

    // Codex: config.toml selects the active provider; the isolated spawn gets the -c
    // override and still receives its CODEX_HOME env.
    let codex_dir = paths.codex_home.clone();
    std::fs::create_dir_all(&codex_dir).unwrap();
    std::fs::write(codex_dir.join("config.toml"), "model_provider = \"custom\"\n\n[model_providers.custom]\nbase_url = \"https://example.invalid/v1\"\n")
        .unwrap();
    let argv_file = root.join("codex-argv.json");
    std::env::set_var("TEA_FAKE_CODEX_DIR", &codex_dir);
    std::env::set_var("TEA_FAKE_CODEX_ARGV_FILE", &argv_file);
    let isolated = paths.tea_home.join("codex-home");

    std::env::set_var("TEA_CAPTURE_CODEX_BASE_URL", "http://127.0.0.1:9999/a/codex");
    let rt = tea_agents::codex::CodexRuntime::spawn_isolated(&paths, Some(&ws)).expect("isolated fake app-server with capture");
    let rec: serde_json::Value = serde_json::from_slice(&std::fs::read(&argv_file).unwrap()).unwrap();
    assert_eq!(rec["args"], json!(["-c", "model_providers.custom.base_url=\"http://127.0.0.1:9999/a/codex\"", "app-server"]), "{rec}");
    assert_eq!(rec["codex_home"].as_str(), Some(isolated.to_string_lossy().as_ref()), "CODEX_HOME env preserved for isolated home: {rec}");
    drop(rt);

    std::env::remove_var("TEA_CAPTURE_CODEX_BASE_URL");
    let rt = tea_agents::codex::CodexRuntime::spawn_isolated(&paths, Some(&ws)).expect("isolated fake app-server without capture");
    let rec: serde_json::Value = serde_json::from_slice(&std::fs::read(&argv_file).unwrap()).unwrap();
    assert_eq!(rec["args"], json!(["app-server"]), "{rec}");
    assert_eq!(rec["codex_home"].as_str(), Some(isolated.to_string_lossy().as_ref()), "{rec}");
    drop(rt);
}
