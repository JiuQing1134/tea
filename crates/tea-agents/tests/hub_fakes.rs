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
    std::env::set_var("TEA_FAKE_CLAUDE_TURN_MS", "350");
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
    std::thread::sleep(Duration::from_millis(550));
    let idle = hub.refresh();
    let copy_idle = idle.agents.iter().find(|a| a.key == adopted.key).unwrap();
    assert_eq!(copy_idle.status, AgentStatus::Idle, "{copy_idle:?}");
    let follow = hub.send(&adopted.key, "follow up question", false).unwrap();
    assert!(!follow.forked);
    assert_eq!(follow.key, adopted.key);

    // Sending while busy queues instead of killing the turn.
    let queued = hub.send(&adopted.key, "queued follow up", false).unwrap();
    assert!(queued.queued, "busy Claude background session queues the message: {queued:?}");
    std::thread::sleep(Duration::from_millis(650));
    hub.refresh(); // flush_queues sends the queued message (stops + wakes)
    std::thread::sleep(Duration::from_millis(650));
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
    std::thread::sleep(Duration::from_millis(700));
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
