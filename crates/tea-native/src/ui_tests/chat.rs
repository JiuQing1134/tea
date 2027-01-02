use super::*;

#[test]
fn pending_approval_keeps_risk_and_diff_when_reattaching_chat() {
    use crate::rpc::RpcHandle;

    let mut h = Headless::new(1280.0, 800.0);
    h.app.background.clear();
    h.app.state.reset_timeline();
    h.app.state.workspace = temp_dir("approval_reattach").to_string_lossy().to_string();
    h.app.rpc = Some(RpcHandle { pid: 101, stdin: None });
    h.app.state.session_id = Some("ses_approval".into());
    h.app.state.busy = true;
    let diff = "@@ -1 +1 @@\n-old\n+new";
    h.app.state.apply_record(&serde_json::json!({
        "type": "approval_request", "id": "approval", "tool": "edit", "risk": "high", "diff": diff
    }));
    h.app.new_chat();
    assert!(h.app.state.pending_approvals.is_empty());
    h.app.start_session(Some("ses_approval".into()), &h.ctx);
    assert_eq!(h.app.state.pending_approvals.len(), 1);
    let restored = &h.app.state.pending_approvals[0];
    assert_eq!(restored.risk.as_deref(), Some("high"));
    assert_eq!(restored.diff.as_deref(), Some(diff));
}

/// Multi-tasking: switching chats / starting a new chat detaches the running sidecar
/// into the background registry instead of shutting it down. Records from background
/// pids never touch the active chat, background turn ends update the background state
/// and chat list, re-selecting a background chat re-attaches its existing sidecar, and
/// background exits only drop that registry entry.
#[test]
fn switching_chats_keeps_running_sidecars_alive_in_background() {
    use crate::app::{Pending, QueuedPrompt};
    use crate::rpc::{RpcHandle, UiMsg};
    use crate::state::{Connection, Item};
    use serde_json::json;

    // Deterministic: never let `start_session` resolve/spawn a real `te` binary here.
    std::env::set_var("TEA_BIN", "C:/definitely/missing/te.exe");
    let ws = temp_dir("multitask_ws");
    let ws_str = ws.to_string_lossy().to_string();

    let mut h = Headless::new(1280.0, 800.0);
    // Isolate from whatever config the shared process environment loaded (other tests
    // run in parallel): reset to a clean single-session state in our own workspace.
    h.app.background.clear();
    h.app.rpc = None;
    h.app.pending.clear();
    h.app.queued_prompts.clear();
    h.app.pending_prompt = None;
    h.app.pending_dispatch = None;
    h.app.connecting = false;
    h.app.awaiting_turn_start = false;
    h.app.state.reset_timeline();
    h.app.state.workspace = ws_str.clone();
    h.app.state.toasts.clear();
    h.app.settings.provider = "deepseek".into();
    h.app.settings.model.clear();
    h.step(vec![]);
    h.step(vec![]);

    // ---- chat A is active, connected and in the middle of a turn (pid 101) ----
    h.app.rpc = Some(RpcHandle { pid: 101, stdin: None });
    h.app.state.connection = Connection::Connected;
    h.app.state.session_id = Some("ses_A".into());
    h.app.state.busy = true;
    h.app.awaiting_turn_start = true;
    h.app.state.items.push(Item::User { seq: 1, text: "long task".into(), ts: None, images: vec![] });
    h.app.queued_prompts.push(QueuedPrompt { text: "follow-up".into(), images: vec![] });
    h.app.pending_prompt = Some(QueuedPrompt { text: "startup prompt".into(), images: vec![] });
    h.app.pending_dispatch = Some(("bg task".into(), None));
    h.app.pending.insert("c-old".into(), Pending::GetState);

    // ---- switch to chat B: A's sidecar is detached (kept alive), never shut down ----
    h.app.start_session(Some("ses_B".into()), &h.ctx);
    assert!(h.app.rpc.is_none(), "the old sidecar no longer owns the active slot");
    let bg_a = h.app.background.get("ses_A").expect("chat A's sidecar is retained in the background registry");
    assert_eq!(bg_a.handle.pid, 101, "the same child process is kept alive (no shutdown / respawn)");
    assert!(bg_a.handle.stdin.is_none(), "detach never closes anything on the retained handle");
    assert!(bg_a.busy, "a running turn stays marked busy in the background");
    assert_eq!(bg_a.session_id.as_deref(), Some("ses_A"));
    assert_eq!(
        bg_a.queued_prompts.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(),
        vec!["startup prompt", "follow-up"],
        "queued / pending prompts stay with the chat they were written for"
    );
    assert!(h.app.pending_prompt.is_none() && h.app.pending_dispatch.is_none(), "the next chat never inherits the old pending prompt / task dispatch");
    assert!(h.app.pending.is_empty(), "in-flight requests of the detached sidecar are dropped");
    assert!(!h.app.connecting, "starting B failed (missing te binary) without disturbing the background chat");
    assert!(h.app.state.session_id.is_none(), "the active view no longer shows chat A");
    assert!(h.app.state.items.is_empty(), "the active timeline was reset for chat B");
    assert!(h.app.background_busy("ses_A"), "the chat list can show A as still running");
    assert!(!h.app.background_busy("ses_B"));

    // ---- chat B is active (pid 202); records from A's pid must not reach it ----
    h.app.rpc = Some(RpcHandle { pid: 202, stdin: None });
    h.app.state.connection = Connection::Connected;
    h.app.state.session_id = Some("ses_B".into());
    h.app.state.busy = true;
    h.app.handle_msg(UiMsg::RpcRecord { pid: 101, record: json!({"type": "stream_delta", "item_id": "a-stream", "kind": "text", "delta": "from A"}) }, &h.ctx);
    h.app.handle_msg(
        UiMsg::RpcRecord {
            pid: 101,
            record: json!({"type": "approval_request", "id": "apr-1", "call_id": "c1", "tool": "shell", "action": "run", "resource": "rm -rf x", "rememberable": false}),
        },
        &h.ctx,
    );
    h.app.handle_msg(
        UiMsg::RpcRecord {
            pid: 101,
            record: json!({"type": "event", "event": {"seq": 2, "ts": "2026-12-28T00:00:00Z", "session_id": "ses_A", "type": "message/assistant", "data": {"blocks": [{"type": "text", "text": "A done"}]}}}),
        },
        &h.ctx,
    );
    assert!(h.app.state.stream.is_empty(), "background stream deltas never leak into the active chat");
    assert!(h.app.state.items.is_empty(), "background events never leak into the active timeline");
    assert!(h.app.state.pending_approvals.is_empty(), "background approval requests never pop up in the active chat");
    assert_eq!(h.app.background["ses_A"].pending_approvals.len(), 1, "the background approval request is stashed for when the user returns");
    // Active records still apply normally.
    h.app.handle_msg(UiMsg::RpcRecord { pid: 202, record: json!({"type": "stream_delta", "item_id": "b-stream", "kind": "text", "delta": "from B"}) }, &h.ctx);
    assert_eq!(h.app.state.stream.get("b-stream").map(|s| s.text.as_str()), Some("from B"), "records of the active pid still apply");

    // ---- background turn/ended: marks A idle, clears its approvals, refreshes the list ----
    // Let any CLI work started by the initial setup drain first so `sessions_error` is a
    // clean signal for the refresh triggered by the background turn end.
    std::thread::sleep(Duration::from_millis(60));
    h.step(vec![]);
    h.step(vec![]);
    h.app.sessions_error = None;
    h.app.handle_msg(
        UiMsg::RpcRecord {
            pid: 101,
            record: json!({"type": "event", "event": {"seq": 3, "ts": "2026-12-28T00:00:01Z", "session_id": "ses_A", "type": "turn/ended", "data": {"outcome": "finished"}}}),
        },
        &h.ctx,
    );
    let bg_a = &h.app.background["ses_A"];
    assert!(!bg_a.busy, "turn/ended marks the background chat idle");
    assert!(bg_a.pending_approvals.is_empty(), "approvals of the ended background turn are cleared");
    assert!(!h.app.background_busy("ses_A"));
    assert!(h.app.state.busy, "a background turn ending must not clear the active chat's busy state");
    assert_eq!(h.app.state.session_id.as_deref(), Some("ses_B"));
    assert_eq!(h.app.state.stream.get("b-stream").map(|s| s.text.as_str()), Some("from B"));
    assert_eq!(h.app.state.toasts.iter().filter(|t| t.text.contains("Sidecar exited")).count(), 0);
    assert_eq!(h.app.rpc.as_ref().map(|r| r.pid), Some(202));
    assert!(h.wait_for(300, |a| a.sessions_error.is_some()), "a background turn/ended refreshes the chat list (CLI fails here because TEA_BIN is missing)");

    // ---- early-exit outcome (cancelled) also marks idle; a new turn can start again ----
    h.app.handle_msg(
        UiMsg::RpcRecord {
            pid: 101,
            record: json!({"type": "event", "event": {"seq": 4, "ts": "2026-12-28T00:00:02Z", "session_id": "ses_A", "type": "turn/started", "data": {"input": "second"}}}),
        },
        &h.ctx,
    );
    assert!(h.app.background_busy("ses_A"), "turn/started marks the background chat busy again");
    h.app.handle_msg(
        UiMsg::RpcRecord {
            pid: 101,
            record: json!({"type": "event", "event": {"seq": 5, "ts": "2026-12-28T00:00:03Z", "session_id": "ses_A", "type": "turn/ended", "data": {"outcome": "cancelled"}}}),
        },
        &h.ctx,
    );
    assert!(!h.app.background_busy("ses_A"), "an early-exit turn/ended also marks the background chat idle");
    assert!(h.app.state.busy, "still no effect on the active chat");
    // Third turn running in the background with a pending approval, for the re-attach.
    h.app.handle_msg(
        UiMsg::RpcRecord {
            pid: 101,
            record: json!({"type": "event", "event": {"seq": 6, "ts": "2026-12-28T00:00:04Z", "session_id": "ses_A", "type": "turn/started", "data": {"input": "long task"}}}),
        },
        &h.ctx,
    );
    h.app.handle_msg(
        UiMsg::RpcRecord {
            pid: 101,
            record: json!({"type": "approval_request", "id": "apr-2", "call_id": "c2", "tool": "shell", "action": "run", "resource": "cargo test", "rememberable": true}),
        },
        &h.ctx,
    );
    assert_eq!(h.app.background["ses_A"].pending_approvals.len(), 1);

    // ---- switch back to A: B is detached, A's existing sidecar (pid 101) is promoted ----
    h.app.start_session(Some("ses_A".into()), &h.ctx);
    assert_eq!(h.app.rpc.as_ref().map(|r| r.pid), Some(101), "selecting A re-attaches its existing sidecar (no duplicate spawn)");
    assert!(!h.app.background.contains_key("ses_A"), "A was promoted out of the background registry");
    let bg_b = h.app.background.get("ses_B").expect("the chat we just left stays alive in the background");
    assert_eq!(bg_b.handle.pid, 202, "chat B's sidecar is retained when switching away from it");
    assert_eq!(h.app.state.session_id.as_deref(), Some("ses_A"), "the active view is A again");
    assert_eq!(h.app.state.connection, Connection::Connected);
    assert!(h.app.connecting, "startup hydration requests are in flight for the promoted chat");
    assert_eq!(h.app.start_in_flight, 2);
    assert_eq!(
        h.app.queued_prompts.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(),
        vec!["startup prompt", "follow-up"],
        "A's queued prompts are restored with it"
    );
    assert_eq!(h.app.state.pending_approvals.len(), 1, "the stashed approval card is shown again right away");
    assert_eq!(h.app.state.pending_approvals[0].id, "apr-2");
    assert!(h.app.background_busy("ses_B"), "B's running state is tracked while detached");

    // Simulate the sidecar answering the hydration requests (the fake handle has no stdin,
    // so the sends themselves failed; register the pending requests and feed the answers).
    h.app.pending.insert("gs".into(), Pending::GetState);
    h.app.pending.insert("ge".into(), Pending::GetEvents);
    h.app.handle_msg(
        UiMsg::RpcRecord {
            pid: 101,
            record: json!({
                "type": "response", "id": "gs", "command": "get_state", "success": true,
                "data": {"session_id": "ses_A", "workspace": ws_str, "provider": "deepseek", "model": "m", "policy_mode": "workspace-write", "active_turn": true}
            }),
        },
        &h.ctx,
    );
    assert!(h.app.state.is_busy(), "get_state restores the running-turn busy state");
    assert_eq!(h.app.state.policy_mode, "workspace-write");
    h.app.handle_msg(
        UiMsg::RpcRecord {
            pid: 101,
            record: json!({
                "type": "response", "id": "ge", "command": "get_events", "success": true,
                "data": {"events": [
                    {"seq": 10, "ts": "2026-12-28T00:00:00Z", "session_id": "ses_A", "type": "turn/started", "data": {"input": "long task"}},
                    {"seq": 11, "ts": "2026-12-28T00:00:01Z", "session_id": "ses_A", "type": "message/assistant", "data": {"blocks": [{"type": "text", "text": "working"}]}}
                ], "has_more": false}
            }),
        },
        &h.ctx,
    );
    assert!(!h.app.connecting, "both hydration responses complete the re-attach");
    assert_eq!(h.app.start_in_flight, 0);
    assert!(h.app.state.is_busy(), "the re-attached chat still shows its in-flight turn as busy");
    assert_eq!(h.app.history_events.len(), 2);
    assert!(matches!(h.app.state.items.first(), Some(Item::User { text, .. }) if text == "long task"), "history is rehydrated from the sidecar log");
    assert!(matches!(h.app.state.items.get(1), Some(Item::Assistant { text, .. }) if text == "working"));
    assert_eq!(h.app.state.pending_approvals.len(), 1, "the pending approval survives the get_events hydration");
    assert_eq!(h.app.state.pending_approvals[0].id, "apr-2");
    assert!(
        !h.app.state.toasts.iter().any(|t| t.text.contains("Session started")),
        "re-attaching a background chat does not show a 'Session started' toast: {:?}",
        h.app.state.toasts.iter().map(|t| &t.text).collect::<Vec<_>>()
    );

    // Live records from the re-attached sidecar flow into the active chat again.
    h.app.handle_msg(
        UiMsg::RpcRecord { pid: 101, record: json!({"type": "stream_delta", "item_id": "a-live", "kind": "text", "delta": "still working"}) },
        &h.ctx,
    );
    assert_eq!(h.app.state.stream.get("a-live").map(|s| s.text.as_str()), Some("still working"));

    // Clicking the already-active chat while it runs is a no-op (never cancel / restart).
    let items_before = h.app.state.items.len();
    let queued_before = h.app.queued_prompts.len();
    h.app.start_session(Some("ses_A".into()), &h.ctx);
    assert_eq!(h.app.rpc.as_ref().map(|r| r.pid), Some(101), "the active sidecar stays attached");
    assert!(!h.app.expecting_exit, "clicking the active chat never requests a shutdown");
    assert_eq!(h.app.state.session_id.as_deref(), Some("ses_A"));
    assert_eq!(h.app.state.items.len(), items_before);
    assert_eq!(h.app.queued_prompts.len(), queued_before);
    assert!(!h.app.background.contains_key("ses_A"));
    assert!(h.app.background.contains_key("ses_B"));

    // The still-running turn finishes live on the active sidecar.
    h.app.handle_msg(
        UiMsg::RpcRecord {
            pid: 101,
            record: json!({"type": "event", "event": {"seq": 12, "ts": "2026-12-28T00:00:05Z", "session_id": "ses_A", "type": "turn/ended", "data": {"outcome": "finished"}}}),
        },
        &h.ctx,
    );
    assert!(!h.app.state.busy, "the live turn/ended finishes the active turn");
    assert_eq!(h.app.state.outcome.as_ref().and_then(|o| o.get("outcome")).and_then(|v| v.as_str()), Some("finished"));

    // ---- new_chat while a chat is running detaches it instead of cancelling it ----
    h.app.handle_msg(
        UiMsg::RpcRecord {
            pid: 101,
            record: json!({"type": "event", "event": {"seq": 13, "ts": "2026-12-28T00:00:06Z", "session_id": "ses_A", "type": "turn/started", "data": {"input": "another"}}}),
        },
        &h.ctx,
    );
    assert!(h.app.state.busy);
    h.app.new_chat();
    assert!(h.app.rpc.is_none(), "the new chat starts without an active sidecar");
    assert!(h.app.state.session_id.is_none());
    assert!(h.app.state.session.is_none());
    assert_eq!(h.app.state.connection, Connection::Disconnected);
    assert!(h.app.state.items.is_empty());
    assert!(h.app.queued_prompts.is_empty(), "queued prompts moved to the detached chat");
    assert_eq!(h.app.active_tab, "agent");
    let bg_a = h.app.background.get("ses_A").expect("new_chat keeps the previous chat alive in the background");
    assert_eq!(bg_a.handle.pid, 101, "the same sidecar handles chat A after new_chat");
    assert!(bg_a.busy, "the running turn of the detached chat is still marked busy");
    assert_eq!(bg_a.queued_prompts.len(), queued_before, "A's queued prompts travel with it into the background");
    assert_eq!(h.app.background.get("ses_B").map(|b| b.handle.pid), Some(202), "older background chats are untouched by new_chat");
    assert!(h.app.background_busy("ses_A"));

    // ---- Exit for a background pid only drops that entry; active Exit behavior is unchanged ----
    h.app.rpc = Some(RpcHandle { pid: 303, stdin: None });
    h.app.state.connection = Connection::Connected;
    h.app.state.session_id = Some("ses_C".into());
    h.app.state.busy = true;
    h.app.awaiting_turn_start = true;
    h.app.pending.insert("c-9".into(), Pending::Other);
    h.app.state.toasts.clear();
    h.app.handle_msg(UiMsg::Exit { pid: 101, code: Some(1), success: false }, &h.ctx);
    assert!(!h.app.background.contains_key("ses_A"), "the exited background pid is removed from the registry");
    assert!(h.app.background.values().all(|b| b.handle.pid != 101));
    assert!(h.app.background.contains_key("ses_B"), "other background chats stay registered");
    assert_eq!(h.app.rpc.as_ref().map(|r| r.pid), Some(303), "the active sidecar is unaffected");
    assert_eq!(h.app.state.connection, Connection::Connected);
    assert!(h.app.state.busy && h.app.awaiting_turn_start);
    assert!(h.app.pending.contains_key("c-9"));
    assert!(!h.app.state.toasts.iter().any(|t| t.text.contains("Sidecar exited")), "a background exit does not toast on the active chat");

    h.app.handle_msg(UiMsg::Exit { pid: 303, code: Some(0), success: true }, &h.ctx);
    assert!(h.app.rpc.is_none(), "the active sidecar is dropped on its own Exit");
    assert!(h.app.pending.is_empty());
    assert_eq!(h.app.state.connection, Connection::Exited);
    assert!(!h.app.state.busy);
    assert!(!h.app.awaiting_turn_start);
    assert!(!h.app.connecting);
    assert!(!h.app.expecting_exit);
    assert!(h.app.background.contains_key("ses_B"), "an active exit leaves background conversations untouched");

    // ---- shutdown_rpc / stop_session close the active sidecar and every background handle ----
    h.app.rpc = Some(RpcHandle { pid: 404, stdin: None });
    h.app.shutdown_rpc();
    assert!(h.app.background.is_empty(), "shutdown_rpc (app exit path) closes every background handle");
    assert!(h.app.expecting_exit, "shutdown_rpc marks the active sidecar as exiting");
    h.app.stop_session();
    assert!(h.app.rpc.is_none());
    assert!(h.app.background.is_empty());

    // ---- a brand-new sidecar (no session id yet) is re-keyed once get_state answers ----
    h.app.state.session_id = None;
    h.app.rpc = Some(RpcHandle { pid: 505, stdin: None });
    h.app.new_chat();
    assert!(h.app.background.contains_key("pid:505"), "a brand-new chat without an id is kept under a provisional key");
    h.app.handle_msg(
        UiMsg::RpcRecord {
            pid: 505,
            record: json!({"type": "response", "id": "bg-probe", "command": "get_state", "success": true, "data": {"session_id": "ses_D", "workspace": ws_str}}),
        },
        &h.ctx,
    );
    assert!(!h.app.background.contains_key("pid:505"), "the provisional key is replaced once the session id is known");
    let bg_d = h.app.background.get("ses_D").expect("the sidecar is indexed by its real session id");
    assert_eq!(bg_d.handle.pid, 505);
    assert_eq!(bg_d.session_id.as_deref(), Some("ses_D"));
    // Its live events are now routed by pid to the background (not to the active state).
    h.app.handle_msg(
        UiMsg::RpcRecord {
            pid: 505,
            record: json!({"type": "event", "event": {"seq": 1, "ts": "2026-12-28T00:00:07Z", "session_id": "ses_D", "type": "turn/started", "data": {"input": "brand new"}}}),
        },
        &h.ctx,
    );
    assert!(h.app.background_busy("ses_D"));
    assert!(h.app.state.items.is_empty(), "events of the detached brand-new chat do not touch the blank active chat");
    h.app.handle_msg(UiMsg::Exit { pid: 505, code: Some(0), success: true }, &h.ctx);
    assert!(h.app.background.is_empty());

    let _ = std::fs::remove_dir_all(&ws);
}

/// The dedicated full-sidebar Chats view lists sessions with active/outcome styling and
/// opens the same session context menu (more button + right-click); its New chat action
/// starts a fresh chat without leaving the view.
#[test]
fn chats_view_lists_sessions_and_opens_session_menu() {
    let cfg = temp_dir("chats_cfg");
    let ws = temp_dir("chats_ws");

    let mut h = Headless::new(1280.0, 800.0);
    // Do not touch process-global env (other tests run in parallel and own TEA_CONFIG_DIR):
    // point this app instance at its own temp config dir instead.
    h.app.cfg_dir = cfg.clone();
    h.app.sidebar_open = true;
    h.app.side_w = 240.0;
    h.app.root_path = Some(ws.clone());
    h.app.state.workspace = ws.to_string_lossy().to_string();
    h.app.sessions = vec![
        serde_json::json!({
            "session": "ses_alpha",
            "first_prompt": "First chat title",
            "created_at": "2026-12-29T09:15:00Z",
            "last_outcome": "finished",
            "last_seq": 42,
        }),
        serde_json::json!({
            "session": "ses_beta",
            "first_prompt": "Second chat",
            "created_at": "2026-12-29T08:05:00Z",
            "last_outcome": "cancelled",
            "last_seq": 7,
        }),
    ];
    h.app.sessions_error = None;
    h.app.left_view = LeftView::Chats;
    h.step(vec![]);
    h.step(vec![]);

    let new_rect = h.app.chats_new_rect.expect("Chats view shows the New chat action");
    let list_rect = h.app.chats_list_rect.expect("Chats view shows the session list");
    assert!(new_rect.height() >= 30.0, "New chat action is a full-height button: {new_rect:?}");
    assert!(new_rect.bottom() <= list_rect.top(), "New chat sits above the session list: {new_rect:?} {list_rect:?}");
    assert!(list_rect.height() > 500.0, "the session list occupies the full sidebar height: {list_rect:?}");

    // The per-row "..." button opens the session context menu for that row.
    let more_rect = h.app.chats_more_rects.iter().find(|(id, _)| id == "ses_alpha").map(|(_, r)| *r).expect("ses_alpha row actions button");
    h.click(more_rect.center().x, more_rect.center().y);
    let menu = h.app.session_menu.as_ref().expect("the row actions button opens the session menu");
    assert_eq!(menu.id, "ses_alpha");
    assert_eq!(menu.last_seq, 42);
    h.app.session_menu = None;
    h.step(vec![]);

    // Right-clicking a row opens the same context menu at the pointer.
    let row_beta = h.app.chats_row_rects.iter().find(|(id, _)| id == "ses_beta").map(|(_, r)| *r).expect("ses_beta row rect");
    let p = pos2(row_beta.left() + 30.0, row_beta.center().y);
    h.step(vec![Event::PointerMoved(p)]);
    h.step(vec![Event::PointerButton { pos: p, button: PointerButton::Secondary, pressed: true, modifiers: Modifiers::NONE }]);
    h.step(vec![Event::PointerButton { pos: p, button: PointerButton::Secondary, pressed: false, modifiers: Modifiers::NONE }]);
    h.step(vec![]);
    let menu = h.app.session_menu.as_ref().expect("right-clicking a chat row opens the session menu");
    assert_eq!(menu.id, "ses_beta");
    assert_eq!(menu.last_seq, 7);
    h.app.session_menu = None;
    h.step(vec![]);

    // New chat resets to the agent tab and keeps the Chats manager visible.
    h.app.active_tab = "file:README.md".into();
    h.step(vec![]);
    let new_rect = h.app.chats_new_rect.expect("New chat rect");
    h.click(new_rect.center().x, new_rect.center().y);
    assert_eq!(h.app.active_tab, "agent", "New chat returns focus to the chat tab");
    assert_eq!(h.app.left_view, LeftView::Chats, "New chat keeps the Chats view open");
    h.step(vec![]);
    assert!(h.app.chats_list_rect.is_some(), "the session list stays visible after New chat");

    h.app.stop_session();
    let _ = std::fs::remove_dir_all(&cfg);
    let _ = std::fs::remove_dir_all(&ws);
}

/// The "working / thinking" indicator (Agents timeline busy row, chat busy row and the
/// streaming bubble before answer text arrives) is a compact three-dot pulse — smaller
/// than the old 28 px `egui::Spinner` arc — whose brightness wave travels left → right and
/// schedules its own follow-up frames (~30 fps) so the animation runs without external
/// repaint plumbing. This test drives the widget helper directly; the real Agents/chat
/// paths are covered by `working_indicator_paints_in_agents_timeline_and_chat_busy_row`.
#[test]
fn working_indicator_paints_three_pulsing_dots_left_to_right() {
    use eframe::egui::{Color32, Shape, ViewportId};
    let ctx = egui::Context::default();
    let paint = |time: f64| {
        let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(240.0, 80.0))), time: Some(time), ..Default::default() };
        let out = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                crate::ui::working::dots(ui, Color32::WHITE);
            });
        });
        // Filter to small filled circles so unrelated shapes from the panel can never be
        // mistaken for pulse dots (and future egui panel chrome is ignored).
        let dots: Vec<(Pos2, f32, Color32)> = out
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                Shape::Circle(c) if c.fill.a() > 0 && c.radius < 2.8 => Some((c.center, c.radius, c.fill)),
                _ => None,
            })
            .collect();
        let delay = out.viewport_output.get(&ViewportId::ROOT).map(|v| v.repaint_delay).unwrap_or(Duration::MAX);
        (dots, delay)
    };

    // Warm-up frame: the very first frame on a fresh context always requests an immediate
    // repaint (font atlas / texture upload), which would mask the widget's own request.
    let _ = paint(0.0);
    let (dots, delay) = paint(0.0);
    assert_eq!(dots.len(), 3, "the busy indicator is exactly three dots: {dots:?}");
    assert!(dots.windows(2).all(|w| w[0].0.x < w[1].0.x), "dots sit left to right: {dots:?}");
    assert!(dots.iter().all(|(_, r, _)| *r <= 3.0), "dots stay far smaller than the old 28 px spinner arc: {dots:?}");
    assert!(dots[0].2.a() > dots[1].2.a() && dots[1].2.a() > dots[2].2.a(), "at t=0 the bright end of the wave is the left dot: {dots:?}");
    // ~30 fps: egui subtracts the predicted frame time (~16.7 ms) from the requested delay,
    // so the backend must still see ~33 ms — non-zero (not the old every-frame request) and
    // bounded (not a sluggish once-a-second tick).
    assert!((Duration::from_millis(25)..=Duration::from_millis(40)).contains(&delay), "the pulse asks for a ~30 fps follow-up frame: {delay:?}");

    let (middle, _) = paint(crate::ui::working::dot_peak_time(1));
    assert!(middle[1].2.a() > middle[0].2.a() && middle[1].2.a() > middle[2].2.a(), "the wave reaches the middle dot next: {middle:?}");
    let (right, _) = paint(crate::ui::working::dot_peak_time(2));
    assert!(right[2].2.a() > right[0].2.a() && right[2].2.a() > right[1].2.a(), "the wave finishes on the right dot: {right:?}");
}

/// Real UI paths: the Agents detail timeline paints the three-dot pulse in its working row
/// (only while the agent is Working), the chat timeline busy row adds the same three dots,
/// and a reasoning-only streaming bubble shows the pulse below its Reasoning header.
#[test]
fn working_indicator_paints_in_agents_timeline_and_chat_busy_row() {
    use crate::agents::AgentMsg;
    use crate::state::{Item, StreamBuf};
    use tea_agents::types::*;

    // --- Agents detail: idle shows no pulse, Working shows three dots inside the detail ---
    let mut h = Headless::new(1280.0, 800.0);
    let ws = temp_dir("working-agents");
    h.app.root_path = Some(ws.clone());
    let agent = AgentSummary {
        key: "claude:work1".into(),
        provider: Provider::Claude,
        native_id: "work1".into(),
        title: "Busy worker".into(),
        workspace: Some(ws.to_string_lossy().to_string()),
        status: AgentStatus::Idle,
        live: true,
        managed: true,
        source: "background".into(),
        capabilities: Capabilities { follow_up: true, interrupt: true, stop: true, ..Default::default() },
        updated_at: Some(tea_agents::util::now_secs()),
        ..Default::default()
    };
    let snapshot = |status: AgentStatus| HubSnapshot {
        agents: vec![AgentSummary { status, ..agent.clone() }],
        approvals: vec![],
        directives: vec![],
        warnings: vec![],
        conflicts: vec![],
    };
    h.app.handle_agents_msg(AgentMsg::Snapshot(snapshot(AgentStatus::Idle)));
    crate::ui::sidebar::select_view(&mut h.app, LeftView::Agents, &h.ctx);
    h.step(vec![]);
    h.step(vec![]);
    let row = h.app.agents.row_rects.iter().find(|(k, _)| k == &agent.key).expect("agent row rect").1;
    h.click(row.center().x, row.center().y);
    h.app.handle_agents_msg(AgentMsg::Timeline(AgentTimeline {
        key: agent.key.clone(),
        events: vec![AgentEvent::new("e1", AgentEventKind::User, "Do the thing")],
        total_events: 1,
        truncated: false,
        updated_at: tea_agents::util::now_secs(),
        turn_open: false,
    }));
    h.step(vec![]);
    h.step(vec![]);
    let detail = h.app.agents.detail_rect.expect("agent detail rect");
    let inside = |dots: Vec<(Pos2, f32, eframe::egui::Color32)>| -> Vec<(Pos2, f32, eframe::egui::Color32)> {
        dots.into_iter().filter(|(p, _, _)| detail.contains(*p)).collect()
    };
    assert!(inside(h.pulse_dots()).is_empty(), "an idle agent's timeline shows no working pulse");

    h.app.handle_agents_msg(AgentMsg::Snapshot(snapshot(AgentStatus::Working)));
    h.step(vec![]);
    h.step(vec![]);
    let detail = h.app.agents.detail_rect.expect("agent detail rect");
    let busy_dots: Vec<(Pos2, f32, eframe::egui::Color32)> = h.pulse_dots().into_iter().filter(|(p, _, _)| detail.contains(*p)).collect();
    assert_eq!(busy_dots.len(), 3, "the Agents timeline working row paints three pulse dots inside the detail: {busy_dots:?}");
    let mut xs: Vec<(f32, f32)> = busy_dots.iter().map(|(p, _, _)| (p.x, p.y)).collect();
    xs.sort_by(|a, b| a.0.total_cmp(&b.0));
    assert!(xs.windows(2).all(|w| (w[1].0 - w[0].0 - 6.8).abs() < 0.01 && (w[1].1 - w[0].1).abs() < 0.01), "dots sit in one row, left to right: {xs:?}");
    let _ = ws;

    // --- Chat busy row: a non-empty timeline paints three additional pulse dots ---
    let mut c = Headless::new(1280.0, 800.0);
    c.app.set_active_tab("agent");
    c.app.state.items.push(Item::User { seq: 1, text: "hello".into(), ts: None, images: vec![] });
    c.step(vec![]);
    let before = c.pulse_dots();
    c.app.state.busy = true;
    c.app.state.step = 2;
    c.step(vec![]);
    c.step(vec![]);
    let after = c.pulse_dots();
    let added: Vec<_> = after.iter().filter(|d| !before.iter().any(|b| (b.0 - d.0).length() < 0.5)).copied().collect();
    assert_eq!(added.len(), 3, "the chat busy row adds exactly three pulse dots: after={after:?} before={before:?}");
    let mut xs: Vec<(f32, f32)> = added.iter().map(|(p, _, _)| (p.x, p.y)).collect();
    xs.sort_by(|a, b| a.0.total_cmp(&b.0));
    assert!(xs.windows(2).all(|w| (w[1].0 - w[0].0 - 6.8).abs() < 0.01 && (w[1].1 - w[0].1).abs() < 0.01), "busy-row dots sit in one row: {xs:?}");

    // --- Reasoning-only stream: the bubble shows the pulse below its Reasoning header ---
    c.app.state.busy = false;
    c.app.state.step = 0;
    c.step(vec![]);
    let idle = c.pulse_dots();
    c.app.state.stream.insert("s1".into(), StreamBuf { text: String::new(), reasoning: "still thinking".into() });
    c.step(vec![]);
    c.step(vec![]);
    let streamed = c.pulse_dots();
    let bubble: Vec<_> = streamed.iter().filter(|d| !idle.iter().any(|b| (b.0 - d.0).length() < 0.5)).copied().collect();
    assert_eq!(bubble.len(), 3, "a reasoning-only streaming bubble shows three pulse dots: streamed={streamed:?} idle={idle:?}");

    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn selected_text_actions_live_in_the_right_click_menu() {
    use crate::state::{Connection, Item};
    let mut h = Headless::new(1280.0, 800.0);
    h.app.set_active_tab("agent");
    h.app.state.items.clear();
    h.app.state.items.push(Item::Assistant {
        seq: 1,
        text: "zebra phrase for selection".into(),
        reasoning: String::new(),
        usage: None,
        stop_reason: None,
        elapsed_ms: 0,
    });
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.selection_menu.is_none(), "no menu without a text selection");

    // ---- "引用": selecting no longer pops a floating Quote / Side question pill over the
    // selected text; the actions live in the right-click menu instead. ----
    let text_rect = select_chat_text(&mut h, "zebra phrase");
    assert!(h.app.selection_menu.is_none(), "dragging alone opens no menu and shows no floating button");
    assert!(find_text_rect(&h.shapes, &crate::i18n::t("Quote")).is_none(), "no floating Quote button covers the selected text");
    h.right_click(text_rect.left() + 12.0, text_rect.center().y);
    h.step(vec![]);
    let quote_btn = h.app.selection_menu_hits.iter().find(|(k, _)| k == "selection_menu_add").map(|(_, r)| *r).expect("Add to conversation item rect");
    h.click(quote_btn.center().x, quote_btn.center().y);
    let quoted = h.app.state.composer_quote.clone().expect("Add to conversation puts the selection into the composer quote");
    assert!(quoted.contains("zebra phrase"), "quote holds the selected text: {quoted:?}");
    assert!(h.app.selection_menu.is_none(), "menu closes after the action");
    assert!(crate::selection::selection_info(&h.ctx).is_none(), "the selection is cleared after the action");

    // The composer quote card renders above the input and can be removed with its ×
    // without touching the typed draft.
    h.app.composer_text = "my take".into();
    h.step(vec![]);
    h.step(vec![]);
    let qr = h.app.composer_quote_rect.expect("composer quote card drawn");
    assert!(qr.width() > 120.0 && qr.height() >= 24.0, "quote card laid out: {qr:?}");
    let xr = h.app.composer_quote_remove_rect.expect("remove × rect");
    assert!(qr.contains(xr.center()));

    // Sending with a pending quote prefixes the markdown blockquote and clears the quote.
    h.app.settings.provider = "deepseek".into();
    h.app.state.connection = Connection::Connected;
    h.app.state.busy = true; // idle+connected would need a real sidecar; queueing is enough
    assert!(h.app.send_prompt(h.app.composer_text.clone(), &h.ctx), "send with a quote is accepted");
    assert_eq!(h.app.queued_prompts.len(), 1);
    let sent = h.app.queued_prompts[0].text.clone();
    assert_eq!(sent, format!("> {quoted}\n\nmy take"), "quote lines are prefixed with `> ` before the draft");
    assert_eq!(h.app.queued_prompts[0].command()["text"], serde_json::json!(sent), "the prompt command carries the quoted text");
    assert!(h.app.state.composer_quote.is_none(), "the quote is consumed by the send");
    h.app.queued_prompts.clear();
    // A quote alone (empty draft) is sent as the blockquote only.
    h.app.state.composer_quote = Some("quoted alone".into());
    assert!(h.app.send_prompt(String::new(), &h.ctx), "a quote without draft text is sendable");
    assert_eq!(h.app.queued_prompts[0].text, "> quoted alone");
    assert!(h.app.state.composer_quote.is_none());
    h.app.queued_prompts.clear();
    // A rejected send keeps the pending quote for the next attempt.
    h.app.settings.provider.clear();
    h.app.state.composer_quote = Some("keep me".into());
    assert!(!h.app.send_prompt("draft".into(), &h.ctx), "no provider rejects the send");
    assert_eq!(h.app.state.composer_quote.as_deref(), Some("keep me"), "rejected sends keep the quote");
    h.app.state.composer_quote = None;
    h.app.state.busy = false;
    h.app.state.connection = Connection::Disconnected;
    h.app.state.toasts.clear();
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.composer_quote_rect.is_none(), "no quote card after the quote was sent/cleared");

    // ---- "旁问": opens the side panel with the selected text pre-quoted in its input. ----
    let text_rect = select_chat_text(&mut h, "zebra phrase");
    h.right_click(text_rect.left() + 12.0, text_rect.center().y);
    h.step(vec![]);
    let side_btn = h.app.selection_menu_hits.iter().find(|(k, _)| k == "selection_menu_side").map(|(_, r)| *r).expect("Side question item rect");
    h.click(side_btn.center().x, side_btn.center().y);
    assert!(h.app.side_chat.open, "Side question opens the side panel");
    assert!(h.app.side_chat.draft.starts_with("> "), "selected text is pre-quoted in the side input: {:?}", h.app.side_chat.draft);
    assert!(h.app.side_chat.draft.contains("zebra phrase"), "the selection text is preserved: {:?}", h.app.side_chat.draft);
    assert!(h.app.selection_menu.is_none(), "menu closes after opening the side panel");
    h.step(vec![]);
    h.step(vec![]);
    let side_rect = h.app.side_chat_rect.expect("side panel laid out after opening");
    assert!(side_rect.right() <= 1280.5 && side_rect.width() >= 200.0, "panel docks on the right: {side_rect:?}");
    assert!(h.app.side_chat_input_rect.is_some(), "side input laid out");
    assert!(h.app.side_chat_send_rect.is_some(), "side send button laid out");
}

#[test]
fn context_popup_draws_session_usage_ring_and_legend() {
    use crate::state::Usage;
    let cfg = temp_dir("ctx_usage_cfg");
    let mut h = Headless::new(1280.0, 800.0);
    h.app.cfg_dir = cfg.clone();
    h.app.ctx_anchor = Some(Rect::from_min_size(pos2(600.0, 720.0), vec2(120.0, 28.0)));
    h.app.ctx_popup = true;
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.ctx_popup, "ctx popup stays open without clicks");
    let base = h.app.ctx_popup_rect.expect("ctx popup laid out");
    assert!(base.width() > 300.0, "popup keeps its width: {base:?}");

    // Session totals > 0 add the ring + legend even before a context snapshot exists.
    h.app.state.context = None;
    h.app.state.usage = Usage { input: 12_000, output: 3_000, cache_read: 36_000, cache_write: 4_000, requests: 5 };
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.ctx_popup, "ctx popup still open with usage");
    let with_usage = h.app.ctx_popup_rect.expect("ctx popup laid out with session usage");
    assert!(with_usage.height() > base.height() + 40.0, "session ring block grows the popup: base={base:?} usage={with_usage:?}");
    assert!(with_usage.bottom() <= base.bottom() + 1.0, "the popup stays anchored by its bottom edge");

    // Ring + legend and the context category table render together.
    h.app.state.context = Some(serde_json::json!({
        "reported_input_tokens": 50_000,
        "estimated": {"system": 2_000.0, "rules": 1_000.0, "memory": 0.0, "skills": 500.0, "tools_builtin": 1_500.0, "tools_mcp": 0.0, "messages": 8_000.0, "total": 13_000.0}
    }));
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.ctx_popup, "ctx popup renders with usage + context categories");
    let with_ctx = h.app.ctx_popup_rect.expect("ctx popup rect with context");
    assert!(with_ctx.height() > with_usage.height(), "context categories add below the usage block");

    // Zero usage renders no session block (the popup shrinks back).
    h.app.state.usage = Usage::default();
    h.step(vec![]);
    h.step(vec![]);
    let no_usage = h.app.ctx_popup_rect.expect("ctx popup rect without usage");
    assert!(no_usage.height() < with_ctx.height());

    let _ = std::fs::remove_dir_all(&cfg);
}

#[test]
fn session_phase_and_ui_snapshot_cover_lifecycle_states() {
    use crate::app::{ChatDock, CmdPaletteState, QueuedPrompt};
    use crate::rpc::RpcHandle;
    use crate::state::{Connection, PendingQuestion};
    use serde_json::json;

    let cfg = temp_dir("phase_cfg");
    let mut h = Headless::with_cfg(1280.0, 800.0, cfg.clone());

    // Fresh app: no RPC handle, no start in flight → idle, with the default chrome.
    assert_eq!(h.app.session_phase(), "idle");
    let s = h.app.ui_snapshot();
    assert_eq!(s["session_phase"], "idle");
    assert_eq!(s["connection"], "disconnected");
    assert_eq!(s["awaiting_turn_start"], false);
    assert_eq!(s["busy"], false);
    assert_eq!(s["queued_prompts"], 0);
    assert_eq!(s["pending_approvals"], 0);
    assert_eq!(s["pending_questions"], 0);
    assert_eq!(s["start_error"], false);
    assert_eq!(s["sidebar_open"], true);
    assert_eq!(s["chat_dock"], "main");
    assert_eq!(s["left_view"], "skills");
    assert_eq!(s["active_tab"], "agent");
    assert_eq!(s["dialog"], serde_json::Value::Null);
    assert_eq!(s["settings_open"], false);
    assert_eq!(s["cmd_palette"], false);
    assert_eq!(s["search_open"], false);
    assert_eq!(s["agents_selected"], serde_json::Value::Null);

    // starting: the connecting flag or in-flight start steps take priority.
    h.app.connecting = true;
    assert_eq!(h.app.session_phase(), "starting");
    assert_eq!(h.app.ui_snapshot()["session_phase"], "starting");
    h.app.connecting = false;
    h.app.start_in_flight = 2;
    assert_eq!(h.app.session_phase(), "starting");
    h.app.start_in_flight = 0;

    // failed: no RPC handle + a recorded start error (outranks exited / idle).
    h.app.start_error = "boom".into();
    assert_eq!(h.app.session_phase(), "failed");
    let s = h.app.ui_snapshot();
    assert_eq!(s["session_phase"], "failed");
    assert_eq!(s["start_error"], true);

    // exited: no RPC handle, no start error, Connection::Exited.
    h.app.start_error.clear();
    h.app.state.connection = Connection::Exited;
    assert_eq!(h.app.session_phase(), "exited");
    let s = h.app.ui_snapshot();
    assert_eq!(s["connection"], "exited");
    assert_eq!(s["session_phase"], "exited");

    // idle again once the connection is merely disconnected.
    h.app.state.connection = Connection::Disconnected;
    assert_eq!(h.app.session_phase(), "idle");

    // A live (fake) RPC handle makes the session ready.
    h.app.rpc = Some(RpcHandle { pid: 4242, stdin: None });
    h.app.state.connection = Connection::Connected;
    assert_eq!(h.app.session_phase(), "ready");
    let s = h.app.ui_snapshot();
    assert_eq!(s["connection"], "connected");
    assert_eq!(s["session_phase"], "ready");

    h.app.state.busy = true;
    assert_eq!(h.app.session_phase(), "running");
    assert_eq!(h.app.ui_snapshot()["busy"], true);
    h.app.state.busy = false;

    h.app.awaiting_turn_start = true;
    h.app.awaiting_since = Some(std::time::Instant::now());
    assert_eq!(h.app.session_phase(), "turn_pending");
    assert_eq!(h.app.ui_snapshot()["awaiting_turn_start"], true);
    h.app.clear_awaiting_turn_start();
    assert_eq!(h.app.session_phase(), "ready");

    h.app.state.pending_questions.push(PendingQuestion {
        id: "q1".into(),
        question: "Pick one?".into(),
        options: vec![],
        multi_select: false,
        mode: "blocking".into(),
        timeout_secs: None,
    });
    assert_eq!(h.app.session_phase(), "waiting_input");
    assert_eq!(h.app.ui_snapshot()["pending_questions"], 1);

    h.app.state.apply_record(&json!({
        "type": "approval_request", "id": "apr-1", "call_id": "c1", "tool": "shell",
        "action": "run", "resource": "cargo test", "rememberable": false
    }));
    // Approval beats input in the documented priority order.
    assert_eq!(h.app.session_phase(), "waiting_approval");
    let s = h.app.ui_snapshot();
    assert_eq!(s["pending_approvals"], 1);
    assert_eq!(s["pending_questions"], 1);
    h.app.state.pending_approvals.clear();
    h.app.state.pending_questions.clear();
    assert_eq!(h.app.session_phase(), "ready");

    h.app.queued_prompts.push(QueuedPrompt { text: "later".into(), images: vec![] });
    assert_eq!(h.app.ui_snapshot()["queued_prompts"], 1);
    h.app.queued_prompts.clear();

    // UI chrome fields surface through the snapshot.
    crate::ui::sidebar::select_view(&mut h.app, LeftView::Files, &h.ctx);
    h.app.set_chat_dock(ChatDock::Float, &h.ctx);
    h.app.set_sidebar_open(false, &h.ctx);
    h.app.active_tab = "file:src/lib.rs".into();
    h.app.dialog = Some(Dialog::Trust);
    h.app.settings_open = true;
    h.app.cmd_palette = Some(CmdPaletteState::default());
    h.app.search.query = "hello".into();
    h.app.search.hide_dropdown = false;
    h.app.search.focused = true;
    h.app.agents.selected = Some("claude:cc1".into());
    let s = h.app.ui_snapshot();
    assert_eq!(s["sidebar_open"], false);
    assert_eq!(s["chat_dock"], "float");
    assert_eq!(s["left_view"], "files");
    assert_eq!(s["active_tab"], "file:src/lib.rs");
    assert_eq!(s["dialog"], json!(Dialog::Trust.title_key()));
    assert_eq!(s["settings_open"], true);
    assert_eq!(s["cmd_palette"], true);
    assert_eq!(s["search_open"], true);
    assert_eq!(s["agents_selected"], "claude:cc1");
    // A dismissed dropdown is not "open" even while the query text remains in the box.
    h.app.search.hide_dropdown = true;
    h.app.search.focused = false;
    assert_eq!(h.app.ui_snapshot()["search_open"], false);

    let _ = std::fs::remove_dir_all(&cfg);
}

#[test]
fn start_failures_clear_armed_prompts_and_approval_latch() {
    use crate::app::{BackgroundSession, Pending, QueuedPrompt};
    use crate::rpc::{RpcHandle, UiMsg};
    use crate::state::Connection;
    use std::time::Instant;

    let cfg = temp_dir("start_fail_cfg");
    let ws = temp_dir("start_fail_ws");
    let mut h = Headless::with_cfg(1280.0, 800.0, cfg.clone());
    let ws_str = ws.to_string_lossy().to_string();
    h.app.state.workspace = ws_str.clone();
    h.app.state.connection = Connection::Disconnected;
    h.app.rpc = None;
    h.app.connecting = false;

    // ---- resolve_start failure (unknown profile): armed prompt/dispatch are dropped ----
    h.app.settings.provider = "profile:missing-profile".into();
    h.app.pending_prompt = Some(QueuedPrompt { text: "armed".into(), images: vec![] });
    h.app.pending_dispatch = Some(("task".into(), None));
    h.app.approval_busy = true;
    h.app.approval_feedback = "draft feedback".into();
    h.app.clear_awaiting_turn_start();
    h.app.start_error.clear();
    h.app.start_session(None, &h.ctx);
    assert!(h.app.pending_prompt.is_none(), "resolve_start failure drops the armed prompt");
    assert!(h.app.pending_dispatch.is_none(), "resolve_start failure drops the armed task dispatch");
    assert!(!h.app.approval_busy && h.app.approval_feedback.is_empty(), "spawn_session_now resets the approval latch and feedback");
    assert!(!h.app.connecting);
    assert!(!h.app.start_error.is_empty());
    assert_eq!(h.app.session_phase(), "failed");
    assert_eq!(h.app.ui_snapshot()["start_error"], true);

    // ---- provider empty branch keeps clearing them too (and resets approval state) ----
    h.app.settings.provider = String::new();
    h.app.pending_prompt = Some(QueuedPrompt { text: "armed2".into(), images: vec![] });
    h.app.pending_dispatch = Some(("task2".into(), None));
    h.app.approval_busy = true;
    h.app.approval_feedback = "fb2".into();
    h.app.start_session(None, &h.ctx);
    assert!(h.app.pending_prompt.is_none() && h.app.pending_dispatch.is_none());
    assert!(!h.app.approval_busy && h.app.approval_feedback.is_empty());
    assert!(!h.app.start_error.is_empty());
    assert_eq!(h.app.session_phase(), "failed");

    // ---- spawn failure (workspace is a file, not a directory) drops them as well ----
    let not_a_dir = ws.join("not_a_dir.txt");
    std::fs::write(&not_a_dir, "x").unwrap();
    h.app.state.workspace = not_a_dir.to_string_lossy().to_string();
    h.app.settings.provider = "deepseek".into();
    h.app.pending_prompt = Some(QueuedPrompt { text: "armed3".into(), images: vec![] });
    h.app.pending_dispatch = Some(("task3".into(), None));
    h.app.approval_busy = true;
    h.app.approval_feedback = "fb3".into();
    h.app.start_session(None, &h.ctx);
    assert!(h.app.pending_prompt.is_none(), "spawn failure drops the armed prompt");
    assert!(h.app.pending_dispatch.is_none(), "spawn failure drops the armed task dispatch");
    assert!(!h.app.approval_busy && h.app.approval_feedback.is_empty());
    assert!(!h.app.connecting);
    assert!(!h.app.start_error.is_empty());
    assert_eq!(h.app.session_phase(), "failed");

    // ---- UiMsg::Exit for the active sidecar clears every latch ----
    h.app.state.workspace = ws_str.clone();
    h.app.start_error.clear();
    h.app.rpc = Some(RpcHandle { pid: 909, stdin: None });
    h.app.state.connection = Connection::Connected;
    h.app.connecting = true;
    h.app.start_in_flight = 2;
    h.app.awaiting_turn_start = true;
    h.app.awaiting_since = Some(Instant::now());
    h.app.approval_busy = true;
    h.app.approval_feedback = "fb4".into();
    h.app.pending_prompt = Some(QueuedPrompt { text: "armed4".into(), images: vec![] });
    h.app.pending_dispatch = Some(("task4".into(), None));
    h.app.pending.insert("c1".into(), Pending::Other);
    h.app.handle_msg(UiMsg::Exit { pid: 909, code: Some(1), success: false }, &h.ctx);
    assert!(h.app.rpc.is_none());
    assert!(!h.app.awaiting_turn_start && h.app.awaiting_since.is_none(), "Exit clears the awaiting-turn-start latch and clock");
    assert!(h.app.pending_prompt.is_none() && h.app.pending_dispatch.is_none(), "Exit drops armed prompts so they cannot fire into the next session");
    assert!(!h.app.approval_busy && h.app.approval_feedback.is_empty(), "Exit resets the approval latch and feedback");
    assert_eq!(h.app.session_phase(), "exited");
    assert_eq!(h.app.ui_snapshot()["connection"], "exited");

    // ---- promote_background resets the approval latch / feedback too ----
    h.app.approval_busy = true;
    h.app.approval_feedback = "fb5".into();
    h.app.background.insert(
        "ses_p".into(),
        BackgroundSession {
            handle: RpcHandle { pid: 911, stdin: None },
            session_id: Some("ses_p".into()),
            busy: false,
            queued_prompts: vec![],
            pending_compact: false,
            pending_approvals: vec![],
            pending_consents: vec![],
        },
    );
    h.app.start_session(Some("ses_p".into()), &h.ctx);
    assert_eq!(h.app.rpc.as_ref().map(|r| r.pid), Some(911), "the detached sidecar was promoted");
    assert!(!h.app.approval_busy && h.app.approval_feedback.is_empty(), "promote_background resets the approval latch and feedback");

    // ---- a failed approval write releases the busy latch so the card stays answerable ----
    h.app.rpc = Some(RpcHandle { pid: 910, stdin: None });
    h.app.state.connection = Connection::Disconnected;
    h.app.approval_busy = false;
    h.app.state.toasts.clear();
    h.app.respond_approval("apr-x", "allow", "");
    assert!(!h.app.approval_busy, "a failed approval write does not leave the approval card stuck busy");
    assert!(h.app.state.toasts.iter().any(|t| t.level == "error"));

    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&cfg);
}

#[test]
fn right_click_on_selected_text_opens_menu_with_add_copy_and_side_question() {
    use crate::state::Item;
    let mut h = Headless::new(1280.0, 800.0);
    h.app.set_active_tab("agent");
    h.app.state.items.clear();
    h.app.state.items.push(Item::Assistant {
        seq: 1,
        text: "zebra phrase for right click menu".into(),
        reasoning: String::new(),
        usage: None,
        stop_reason: None,
        elapsed_ms: 0,
    });
    h.step(vec![]);
    h.step(vec![]);

    // ---- Select text, right-click inside the highlight: the selection menu opens. ----
    let text_rect = select_chat_text(&mut h, "zebra phrase");
    let hit = pos2(text_rect.left() + 12.0, text_rect.center().y);
    h.right_click(hit.x, hit.y);
    h.step(vec![]);
    assert!(h.app.selection_menu_rect.is_some(), "right-click on selected text opens the context menu");
    let keys: Vec<&str> = h.app.selection_menu_hits.iter().map(|(k, _)| k.as_str()).collect();
    assert!(keys.contains(&"selection_menu_add"), "menu offers Add to conversation: {keys:?}");
    assert!(keys.contains(&"selection_menu_copy"), "menu offers Copy: {keys:?}");
    assert!(keys.contains(&"selection_menu_side"), "menu offers Side question: {keys:?}");
    assert!(find_text_rect(&h.shapes, &crate::i18n::t("Add to conversation")).is_some(), "Add to conversation label is painted");
    // Right-click far outside the selection does not open a second menu.
    h.click(900.0, 500.0); // dismiss
    h.step(vec![]);
    assert!(h.app.selection_menu.is_none(), "click outside closes the menu");

    // ---- "Add to conversation" quotes the selection into the composer. ----
    let _ = select_chat_text(&mut h, "zebra phrase");
    let text_rect = find_text_rect(&h.shapes, "zebra phrase").expect("selected chat text is painted");
    h.right_click(text_rect.left() + 12.0, text_rect.center().y);
    h.step(vec![]);
    let add_rect = h.app.selection_menu_hits.iter().find(|(k, _)| k == "selection_menu_add").map(|(_, r)| *r).expect("add item rect");
    h.click(add_rect.center().x, add_rect.center().y);
    h.step(vec![]);
    let quoted = h.app.state.composer_quote.clone().expect("Add to conversation fills the composer quote");
    assert!(quoted.contains("zebra phrase"), "quote holds the selected text: {quoted:?}");
    assert!(h.app.selection_menu.is_none(), "menu closes after Add to conversation");
    assert!(crate::selection::selection_info(&h.ctx).is_none(), "selection clears after Add to conversation");

    // ---- "Side question" opens the side panel pre-quoted. ----
    h.app.state.composer_quote = None;
    let _ = select_chat_text(&mut h, "zebra phrase");
    let text_rect = find_text_rect(&h.shapes, "zebra phrase").expect("selected chat text is painted");
    h.right_click(text_rect.left() + 12.0, text_rect.center().y);
    h.step(vec![]);
    let side_rect = h.app.selection_menu_hits.iter().find(|(k, _)| k == "selection_menu_side").map(|(_, r)| *r).expect("side item rect");
    h.click(side_rect.center().x, side_rect.center().y);
    h.step(vec![]);
    assert!(h.app.side_chat.open, "Side question opens the side panel");
    assert!(h.app.side_chat.draft.contains("zebra phrase"), "side question input is pre-quoted: {:?}", h.app.side_chat.draft);
    assert!(h.app.selection_menu.is_none(), "menu closes after Side question");
    h.app.close_side_question();

    // ---- "Copy" writes the selected text to the clipboard and closes the menu. ----
    let _ = select_chat_text(&mut h, "zebra phrase");
    let text_rect = find_text_rect(&h.shapes, "zebra phrase").expect("selected chat text is painted");
    h.right_click(text_rect.left() + 12.0, text_rect.center().y);
    h.step(vec![]);
    let copy_rect = h.app.selection_menu_hits.iter().find(|(k, _)| k == "selection_menu_copy").map(|(_, r)| *r).expect("copy item rect");
    h.click(copy_rect.center().x, copy_rect.center().y);
    assert!(h.app.selection_menu.is_none(), "Copy closes the menu");
}

/// Session display names: `session-N` numbered by creation order (oldest first), the
/// agent-summarised title when present, and a user rename overriding both. The chat top
/// bar chip and the Chats list show the display name instead of the raw `ses_…` id; the
/// session menu offers Rename…, which writes `title.json` in the session directory.
#[test]
fn session_display_names_use_creation_order_titles_and_user_rename() {
    let cfg = temp_dir("sess_names_cfg");
    let ws = temp_dir("sess_names_ws");
    let dir_new = temp_dir("sess_names_new");
    let mut h = Headless::with_cfg(1280.0, 800.0, cfg.clone());
    h.app.root_path = Some(ws.clone());
    h.app.state.workspace = ws.to_string_lossy().to_string();
    h.app.sidebar_open = true;
    h.app.side_w = 260.0;
    h.app.sessions = vec![
        serde_json::json!({"session": "ses_new", "first_prompt": "newest prompt", "created_at": "2026-12-29T10:00:00Z", "last_outcome": "finished", "last_seq": 3, "title": "Newest task", "renamed": false, "dir": dir_new.display().to_string()}),
        serde_json::json!({"session": "ses_mid", "first_prompt": "middle prompt", "created_at": "2026-12-29T09:00:00Z", "last_outcome": "finished", "last_seq": 2, "title": "Agent title", "renamed": false, "dir": ""}),
        serde_json::json!({"session": "ses_old", "first_prompt": "old prompt", "created_at": "2026-12-29T08:00:00Z", "last_outcome": "finished", "last_seq": 1, "title": null, "renamed": false, "dir": ""}),
    ];
    h.app.sessions_error = None;
    let names = h.app.session_display_names();
    assert_eq!(names.get("ses_old").map(String::as_str), Some("session-1"), "oldest untitled session is session-1");
    assert_eq!(names.get("ses_mid").map(String::as_str), Some("Agent title"), "agent-summarised title wins over numbering");
    assert_eq!(names.get("ses_new").map(String::as_str), Some("Newest task"));

    // Chats view paints the display names, not the raw session ids.
    h.app.left_view = LeftView::Chats;
    h.step(vec![]);
    h.step(vec![]);
    assert!(find_text_rect(&h.shapes, "session-1").is_some(), "untitled session shows session-1");
    assert!(find_text_rect(&h.shapes, "Agent title").is_some());
    assert!(find_text_rect(&h.shapes, "Newest task").is_some());
    assert!(find_text_rect(&h.shapes, "ses_old").is_none(), "raw session id is not shown as the row title");

    // Top bar chip: same display name, clicking still copies the raw id.
    h.app.state.session_id = Some("ses_old".into());
    h.app.state.connection = crate::state::Connection::Connected;
    h.app.left_view = LeftView::Files;
    h.step(vec![]);
    assert!(find_text_rect(&h.shapes, "session-1").is_some(), "top bar shows the display name");

    // Rename dialog: opens from the menu, saves to title.json, and updates the name.
    h.app.open_session_rename("ses_new");
    let dialog = h.app.session_rename.as_ref().expect("rename dialog opens");
    assert_eq!(dialog.id, "ses_new");
    h.step(vec![]);
    h.step(vec![]);
    assert!(find_text_rect(&h.shapes, &crate::i18n::t("Rename chat")).is_some(), "rename dialog renders");
    // Esc closes the dialog without writing.
    h.key(Key::Escape, Modifiers::NONE);
    assert!(h.app.session_rename.is_none(), "Esc closes the rename dialog");
    // Saving writes title.json in the session directory.
    let ok = h.app.rename_session("ses_new", "My own name", &h.ctx);
    assert!(ok, "rename saves");
    assert_eq!(tea_workspace::sessions::read_session_title(&dir_new).as_deref(), Some("My own name"));
    h.app.sessions[0]["title"] = serde_json::json!("My own name");
    h.app.sessions[0]["renamed"] = serde_json::json!(true);
    assert_eq!(h.app.session_display_names().get("ses_new").map(String::as_str), Some("My own name"));
    // A blank name clears the override.
    let ok = h.app.rename_session("ses_new", "   ", &h.ctx);
    assert!(ok);
    assert!(tea_workspace::sessions::read_session_title(&dir_new).is_none(), "blank rename clears the user title");
    h.app.stop_session();
    let _ = std::fs::remove_dir_all(&cfg);
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&dir_new);
}
