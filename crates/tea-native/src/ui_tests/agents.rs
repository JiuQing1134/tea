use super::*;

#[test]
fn agents_view_lists_agents_detail_and_new_form_keep_chat_state_isolated() {
    use crate::agents::{AgentMsg, NEW_AGENT_KEY};
    use tea_agents::types::*;

    let mut h = Headless::new(1280.0, 800.0);
    let ws = temp_dir("agents-ws");
    h.app.root_path = Some(ws.clone());
    h.app.composer_text = "chat draft stays".into();
    let before_queued = h.app.queued_prompts.len();

    let claude = AgentSummary {
        key: "claude:cc1".into(),
        provider: Provider::Claude,
        native_id: "cc1".into(),
        title: "Claude worker".into(),
        preview: "fix the bug".into(),
        workspace: Some(ws.to_string_lossy().to_string()),
        status: AgentStatus::Working,
        live: true,
        managed: true,
        source: "background".into(),
        capabilities: Capabilities {
            follow_up: true,
            steer: true,
            steer_interrupts: true,
            interrupt: true,
            stop: true,
            fork: true,
            fork_required: false,
            same_session: true,
        },
        updated_at: Some(tea_agents::util::now_secs()),
        ..Default::default()
    };
    let codex = AgentSummary {
        key: "codex:cx1".into(),
        provider: Provider::Codex,
        native_id: "cx1".into(),
        title: "Codex reviewer".into(),
        preview: "review the diff".into(),
        workspace: Some(ws.to_string_lossy().to_string()),
        status: AgentStatus::Idle,
        live: true,
        managed: true,
        source: "app-server".into(),
        capabilities: Capabilities {
            follow_up: true,
            steer: true,
            steer_interrupts: false,
            interrupt: true,
            stop: true,
            fork: true,
            fork_required: false,
            same_session: true,
        },
        updated_at: Some(tea_agents::util::now_secs()),
        ..Default::default()
    };
    h.step(vec![]);
    h.app.handle_agents_msg(AgentMsg::Snapshot(HubSnapshot {
        agents: vec![claude, codex],
        approvals: vec![],
        directives: vec![],
        warnings: vec![],
        conflicts: vec![],
    }));
    crate::ui::sidebar::select_view(&mut h.app, LeftView::Agents, &h.ctx);
    h.step(vec![]);
    h.step(vec![]);

    assert_eq!(h.app.left_view, LeftView::Agents);
    assert_eq!(h.app.agents.agents.len(), 2);
    assert!(h.app.agents.new_rect.is_some(), "New agent button is laid out");
    assert_eq!(h.app.agents.row_rects.len(), 2, "both agents are listed: {:?}", h.app.agents.row_rects.iter().map(|(k, _)| k).collect::<Vec<_>>());
    assert!(h.app.agent_cmd_log.iter().any(|c| matches!(c, tea_agents::types::HubCommand::Refresh)), "opening the view asks the hub to refresh");

    // Click the Claude row -> detail loads through the bridge command log.
    let row = h.app.agents.row_rects.iter().find(|(k, _)| k == "claude:cc1").expect("Claude row rect").1;
    h.click(row.center().x, row.center().y);
    assert_eq!(h.app.agents.selected.as_deref(), Some("claude:cc1"));
    assert!(
        h.app.agent_cmd_log.iter().any(|c| matches!(c, tea_agents::types::HubCommand::LoadTimeline { key } if key == "claude:cc1")),
        "selecting an agent loads its timeline"
    );

    let tl = AgentTimeline {
        key: "claude:cc1".into(),
        events: vec![
            AgentEvent::new("e1", AgentEventKind::User, "Please fix the build"),
            AgentEvent::new("e2", AgentEventKind::Assistant, "Working on it."),
            AgentEvent::new("e3", AgentEventKind::ToolCall, "cargo test").with_title("Shell"),
        ],
        total_events: 3,
        truncated: false,
        updated_at: tea_agents::util::now_secs(),
        turn_open: true,
    };
    h.app.handle_agents_msg(AgentMsg::Timeline(tl));
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.agents.detail_rect.is_some(), "detail paints in the main column");
    assert!(h.app.agents.composer_rect.is_some(), "composer is laid out");

    // Send through the Agents composer; the chat draft and queue are untouched.
    *h.app.agents.draft_mut("claude:cc1") = "Check the parser tests too".into();
    h.step(vec![]);
    let send = h.app.agents.send_rect.expect("Send button rect");
    h.click(send.center().x, send.center().y);
    assert!(
        h.app.agent_cmd_log.iter().any(
            |c| matches!(c, tea_agents::types::HubCommand::Send { key, text, force: false } if key == "claude:cc1" && text == "Check the parser tests too")
        ),
        "Send dispatches a hub command: {:?}",
        h.app.agent_cmd_log
    );
    assert!(h.app.agents.draft("claude:cc1").is_empty(), "agent draft clears after sending");
    assert_eq!(h.app.composer_text, "chat draft stays", "the active chat draft is not touched");
    assert_eq!(h.app.queued_prompts.len(), before_queued);

    // Steer now button appears for a busy Claude background session and uses force=true.
    h.step(vec![]);
    *h.app.agents.draft_mut("claude:cc1") = "Interrupt and do this instead".into();
    h.step(vec![]);
    let steer = h.app.agents.steer_rect.expect("Steer now button rect for busy Claude");
    h.click(steer.center().x, steer.center().y);
    assert!(
        h.app.agent_cmd_log.iter().any(
            |c| matches!(c, tea_agents::types::HubCommand::Send { key, text, force: true } if key == "claude:cc1" && text == "Interrupt and do this instead")
        ),
        "Steer now forces the send: {:?}",
        h.app.agent_cmd_log
    );

    // Stop button dispatches Stop for the selected agent.
    let stop = h.app.agents.stop_rect.expect("Stop button rect");
    h.click(stop.center().x, stop.center().y);
    assert!(h.app.agent_cmd_log.iter().any(|c| matches!(c, tea_agents::types::HubCommand::Stop { key } if key == "claude:cc1")));

    // Back returns to the chat with the draft intact.
    let back = h.app.agents.back_rect.expect("Back button rect");
    h.click(back.center().x, back.center().y);
    assert!(h.app.agents.selected.is_none());
    assert_eq!(h.app.composer_text, "chat draft stays");
    h.step(vec![]);

    // New agent form: launch dispatches Spawn with the current workspace and prompt.
    let new_rect = h.app.agents.new_rect.expect("New agent rect");
    h.click(new_rect.center().x, new_rect.center().y);
    assert_eq!(h.app.agents.selected.as_deref(), Some(NEW_AGENT_KEY));
    h.step(vec![]);
    assert!(h.app.agents.launch_rect.is_some(), "New agent form paints a Launch button");
    h.app.agents.new_agent.prompt = "Audit the repo".into();
    h.step(vec![]);
    let launch = h.app.agents.launch_rect.expect("Launch rect");
    h.click(launch.center().x, launch.center().y);
    assert!(
        h.app
            .agent_cmd_log
            .iter()
            .any(|c| matches!(c, tea_agents::types::HubCommand::Spawn { provider: Provider::Claude, prompt, .. } if prompt == "Audit the repo")),
        "Launch dispatches Spawn: {:?}",
        h.app.agent_cmd_log
    );
    assert_eq!(h.app.composer_text, "chat draft stays");

    // ACP tab: choose an ACP catalog agent and launch through the same Spawn command.
    assert_eq!(h.app.agents.provider_tab_rects.len(), 3, "Claude, Codex and ACP tabs are laid out");
    let acp_tab = h.app.agents.provider_tab_rects.iter().find(|(p, _)| *p == Provider::Acp).expect("ACP tab rect").1;
    h.click(acp_tab.center().x, acp_tab.center().y);
    assert_eq!(h.app.agents.new_agent.provider, Provider::Acp);
    h.step(vec![]);
    assert!(!h.app.agents.new_agent.agent_id.is_empty(), "an ACP catalog agent is preselected");
    h.app.agents.new_agent.prompt = "Review with ACP".into();
    h.step(vec![]);
    let launch = h.app.agents.launch_rect.expect("ACP Launch rect");
    h.click(launch.center().x, launch.center().y);
    assert!(
        h.app.agent_cmd_log.iter().any(|c| matches!(c, tea_agents::types::HubCommand::Spawn { provider: Provider::Acp, agent_id: Some(id), prompt, .. } if prompt == "Review with ACP" && !id.is_empty())),
        "ACP Launch dispatches Spawn with a catalog agent id: {:?}",
        h.app.agent_cmd_log
    );

    let _ = std::fs::remove_dir_all(&ws);
}

#[test]
fn team_view_activity_bar_placement_loads_board_and_runs_actions() {
    let _guard = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let cfg = temp_dir("team-cfg");
    std::env::set_var("TEA_CONFIG_DIR", &cfg);
    let mut h = Headless::new(1280.0, 800.0);
    let dir = temp_dir("team-board");
    let board = tea_team::Board::open(&dir).unwrap();
    // Seed a member, a task claimed by it, a comment and a direct message to the user
    // through the same tool surface the desktop UI calls.
    let created = tea_team::tools::call_tool(
        &board,
        "user",
        "team_task_create",
        &serde_json::json!({"title": "Ship the Team board", "description": "Native desktop view", "priority": "high", "tags": ["ui"]}),
    )
    .unwrap();
    assert_eq!(created["task"]["id"], "T-1");
    tea_team::tools::call_tool(&board, "claude:abc", "team_join", &serde_json::json!({"name": "Claude worker", "vendor": "claude"})).unwrap();
    tea_team::tools::call_tool(&board, "claude:abc", "team_task_update", &serde_json::json!({"id": "T-1", "rev": 1, "claim": true, "status": "in_progress"}))
        .unwrap();
    tea_team::tools::call_tool(&board, "claude:abc", "team_task_comment", &serde_json::json!({"id": "T-1", "text": "Working on it"})).unwrap();
    tea_team::tools::call_tool(&board, "claude:abc", "team_message_send", &serde_json::json!({"to": "user", "text": "Started on T-1"})).unwrap();

    h.app.team_dir_override = Some(dir.clone());
    h.app.settings.team_view_placement = "activity_bar".into();
    assert!(h.app.team_in_activity_bar());

    // Activity rail: Team is the 9th icon (index 8) and opens the Team view.
    let rail_x = 4.0 + (crate::ui::sidebar::RAIL_W - 8.0) / 2.0;
    let rail_cy = |i: usize| crate::ui::TITLEBAR_H + 6.0 + 6.0 + 17.0 + i as f32 * 40.0;
    h.step(vec![]);
    h.click(rail_x, rail_cy(8));
    assert_eq!(h.app.left_view, LeftView::Team, "the Team rail icon opens the Team view");
    assert!(h.wait_for(200, |a| a.team.loaded.is_some() && !a.team.loading), "team snapshot loads: {:?}", h.app.team.error);
    let state = h.app.team.loaded.clone().expect("snapshot");
    assert_eq!(state.tasks.len(), 1);
    assert_eq!(state.members.len(), 1);
    assert!(h.app.team.error.is_none(), "{:?}", h.app.team.error);
    assert_eq!(h.app.team.open_task_count(), 1);
    assert_eq!(h.app.team.user_unread(), 1, "the direct message to the user is unread");
    assert_eq!(h.app.team.unread_from("claude:abc"), 1);
    h.step(vec![]);
    h.step(vec![]);

    // Member detail card (member selected, no task selected).
    h.app.team.selected_member = Some("claude:abc".into());
    h.step(vec![]);
    h.step(vec![]);
    // Task detail panel side-by-side with the board on a 1280px window.
    h.app.team.selected_member = None;
    h.app.team.selected_task = Some("T-1".into());
    h.step(vec![]);
    h.step(vec![]);
    // Narrow window: the detail panel takes the full main column (stacked layout).
    h.screen = Rect::from_min_size(Pos2::ZERO, vec2(900.0, 700.0));
    h.step(vec![]);
    h.step(vec![]);
    h.screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
    h.step(vec![]);
    h.step(vec![]);

    // Comment via the worker: the comment count grows and no error is reported.
    h.app.team_act(&h.ctx, "team_task_comment", serde_json::json!({"id": "T-1", "text": "Looks good"}));
    assert!(
        h.wait_for(200, |a| { a.team.loaded.as_ref().and_then(|s| s.tasks.get("T-1")).map(|t| t.comments.len() == 2).unwrap_or(false) && !a.team.loading }),
        "comment mutation re-snapshots: {:?}",
        h.app.team.error
    );
    assert!(h.app.team.error.is_none(), "{:?}", h.app.team.error);
    h.step(vec![]);

    // Complete with a result (rev 2 → 3).
    h.app.team_act(&h.ctx, "team_task_update", serde_json::json!({"id": "T-1", "rev": 2, "status": "done", "result": "shipped"}));
    assert!(
        h.wait_for(200, |a| {
            a.team.loaded.as_ref().and_then(|s| s.tasks.get("T-1")).map(|t| t.status == tea_team::TaskStatus::Done && t.rev == 3).unwrap_or(false)
                && !a.team.loading
        }),
        "complete mutation applied: {:?}",
        h.app.team.error
    );
    assert_eq!(h.app.team.loaded.as_ref().unwrap().tasks["T-1"].result.as_deref(), Some("shipped"));
    assert!(h.app.team.error.is_none());
    h.step(vec![]);

    // Stale revision: the tool error surfaces and the board is re-snapshotted at the current rev.
    h.app.team_act(&h.ctx, "team_task_update", serde_json::json!({"id": "T-1", "rev": 1, "status": "review"}));
    assert!(h.wait_for(200, |a| a.team.error.is_some() && !a.team.loading), "rev conflict surfaces");
    let err = h.app.team.error.clone().unwrap_or_default();
    assert!(err.contains("revision conflict"), "{err}");
    let task = h.app.team.loaded.as_ref().unwrap().tasks["T-1"].clone();
    assert_eq!(task.status, tea_team::TaskStatus::Done, "snapshot refreshed despite the tool error");
    assert_eq!(task.rev, 3);
    h.step(vec![]);
    h.step(vec![]);

    // Mark read advances the user's cursor past all messages.
    let last_seq = h.app.team.loaded.as_ref().unwrap().last_seq;
    h.app.team_act(&h.ctx, "team_read", serde_json::json!({"last_seq": last_seq}));
    assert!(h.wait_for(200, |a| a.team.error.is_none() && !a.team.loading && a.team.user_unread() == 0), "mark read clears unread: {:?}", h.app.team.error);
    assert!(h.app.team.loaded.as_ref().unwrap().read_cursors.get("user").copied().unwrap_or(0) >= last_seq);

    // Inline new-task form → create a second task through the worker.
    h.app.team.selected_task = None;
    h.app.team.new_task_open = true;
    h.step(vec![]);
    h.step(vec![]);
    h.app.team_act(&h.ctx, "team_task_create", serde_json::json!({"title": "Second task", "description": "from the form", "priority": "low"}));
    assert!(
        h.wait_for(200, |a| a.team.loaded.as_ref().map(|s| s.tasks.len() == 2).unwrap_or(false) && !a.team.loading),
        "new task appears: {:?}",
        h.app.team.error
    );
    assert!(h.app.team.loaded.as_ref().unwrap().tasks.values().any(|t| t.title == "Second task" && t.priority == "low"));
    assert!(h.app.team.error.is_none(), "{:?}", h.app.team.error);
    h.app.team.new_task_open = false;
    h.step(vec![]);

    // Broadcast message through the worker.
    let before = h.app.team.loaded.as_ref().unwrap().messages.len();
    h.app.team_act(&h.ctx, "team_message_send", serde_json::json!({"text": "Team broadcast"}));
    assert!(
        h.wait_for(200, |a| a.team.loaded.as_ref().map(|s| s.messages.len() == before + 1).unwrap_or(false) && !a.team.loading),
        "message send re-snapshots"
    );
    let last = h.app.team.loaded.as_ref().unwrap().messages.last().cloned().unwrap();
    assert_eq!(last.from, "user");
    assert!(last.to.is_none(), "broadcast has no recipient");
    h.step(vec![]);
    h.step(vec![]);

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&cfg);
    std::env::remove_var("TEA_CONFIG_DIR");
}

#[test]
fn team_view_agents_tab_placement_falls_back_and_renders_settings() {
    let _guard = ENV_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let cfg = temp_dir("team-tab-cfg");
    std::env::set_var("TEA_CONFIG_DIR", &cfg);
    let mut h = Headless::new(1280.0, 800.0);
    let dir = temp_dir("team-tab-board");
    h.app.team_dir_override = Some(dir.clone());

    // Default placement is the activity bar.
    assert_eq!(h.app.settings.team_view_placement, "activity_bar");
    assert!(h.app.team_in_activity_bar());

    // Switch to the Agents tab placement: persisted, and selecting the Team view falls back
    // to the Agents view with its Team tab selected.
    h.app.set_team_placement("agents_tab");
    assert_eq!(h.app.settings.team_view_placement, "agents_tab");
    assert!(h.app.team_in_agents_tab());
    let saved = std::fs::read_to_string(cfg.join(crate::settings::UI_CONFIG_FILE)).unwrap();
    assert!(saved.contains("\"team_view_placement\": \"agents_tab\""), "{saved}");
    crate::ui::sidebar::select_view(&mut h.app, LeftView::Team, &h.ctx);
    assert_eq!(h.app.left_view, LeftView::Agents, "Team view falls back to the Agents view in agents_tab placement");
    assert!(h.app.team_tab, "the Team tab is selected");
    assert!(h.wait_for(200, |a| a.team.loaded.is_some() && !a.team.loading), "team tab loads the board: {:?}", h.app.team.error);
    let empty = h.app.team.loaded.clone().unwrap();
    assert!(empty.tasks.is_empty());
    h.step(vec![]);
    h.step(vec![]);
    // Empty state + inline new-task form render without panicking.
    h.app.team.new_task_open = true;
    h.step(vec![]);
    h.step(vec![]);
    h.app.team.new_task_title = "First task".into();
    h.step(vec![]);
    h.app.team.new_task_open = false;

    // The Team tab creates a task through the same shared component.
    h.app.team_act(&h.ctx, "team_task_create", serde_json::json!({"title": "First task", "description": "", "priority": "normal"}));
    assert!(
        h.wait_for(200, |a| a.team.loaded.as_ref().map(|s| s.tasks.len() == 1).unwrap_or(false) && !a.team.loading),
        "create from the Team tab: {:?}",
        h.app.team.error
    );
    assert!(h.app.team.error.is_none(), "{:?}", h.app.team.error);
    h.app.team.selected_task = Some("T-1".into());
    h.step(vec![]);
    h.step(vec![]);
    h.app.team.selected_task = None;
    h.app.team.selected_member = Some("nobody".into()); // missing member shows the fallback card
    h.step(vec![]);
    h.app.team.selected_member = None;
    h.step(vec![]);

    // Switching back to the Agents tab keeps the Agents view; the Team tab is hidden.
    h.app.set_team_tab(false, &h.ctx);
    assert!(!h.app.team_tab);
    h.step(vec![]);
    h.step(vec![]);

    // Settings → Agent & session renders the placement control (both options).
    h.app.settings_open = true;
    h.app.settings_page = SettingsPage::AgentSession;
    h.step(vec![]);
    h.step(vec![]);
    h.app.settings_open = false;

    // activity_bar → agents_tab while the Team rail view is active moves to the Team tab.
    h.app.set_team_placement("activity_bar");
    assert!(h.app.team_in_activity_bar());
    assert!(!h.app.team_tab);
    crate::ui::sidebar::select_view(&mut h.app, LeftView::Team, &h.ctx);
    assert_eq!(h.app.left_view, LeftView::Team);
    assert!(h.wait_for(200, |a| a.team.loaded.is_some() && !a.team.loading));
    h.step(vec![]);
    h.step(vec![]);
    h.app.set_team_placement("agents_tab");
    assert_eq!(h.app.left_view, LeftView::Agents);
    assert!(h.app.team_tab);
    h.step(vec![]);
    h.step(vec![]);

    // Unknown placement values normalize to the activity bar.
    h.app.set_team_placement("sideways");
    assert_eq!(h.app.settings.team_view_placement, "activity_bar");
    assert!(!h.app.team_tab);

    // Removing the selected task from the board drops the stale selection on snapshot.
    let mut snap = h.app.team.loaded.clone().unwrap();
    snap.tasks.clear();
    h.app.team.selected_task = Some("T-1".into());
    h.app.set_team_snapshot(snap);
    assert!(h.app.team.selected_task.is_none(), "a vanished task clears the selection");

    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&cfg);
    std::env::remove_var("TEA_CONFIG_DIR");
}

#[test]
fn agents_view_bus_peers_add_operation_line_and_attention_status() {
    use crate::agents::{AgentMsg, BusPeerView};
    use tea_agents::types::{AgentStatus, AgentSummary, Capabilities, HubSnapshot, Provider};
    let mut h = Headless::new(1280.0, 800.0);
    let ws = temp_dir("agents_bus_ws");
    let agent = AgentSummary {
        key: "claude:cc1".into(),
        provider: Provider::Claude,
        native_id: "cc1".into(),
        title: "Claude worker".into(),
        workspace: Some(ws.to_string_lossy().to_string()),
        status: AgentStatus::Working,
        live: true,
        managed: true,
        source: "background".into(),
        capabilities: Capabilities { follow_up: true, steer: true, interrupt: true, stop: true, ..Default::default() },
        ..Default::default()
    };
    h.app.handle_agents_msg(AgentMsg::Snapshot(HubSnapshot {
        agents: vec![agent],
        approvals: vec![],
        directives: vec![],
        warnings: vec![],
        conflicts: vec![],
    }));
    crate::ui::sidebar::select_view(&mut h.app, LeftView::Agents, &h.ctx);
    h.step(vec![]);
    let plain_row = h.app.agents.row_rects.iter().find(|(k, _)| k == "claude:cc1").expect("agent row").1;
    assert!((plain_row.height() - 66.0).abs() < 0.5, "without bus state rows keep their 66px height");

    h.app.handle_agents_msg(AgentMsg::BusPeers(vec![BusPeerView {
        peer: "claude:cc1".into(),
        status: "waiting_approval".into(),
        operation: Some(("bash".into(), "cargo test".into())),
        progress: Some((2, 5, None)),
        current_task: Some("Fix the parser".into()),
    }]));
    h.step(vec![]);
    h.step(vec![]);
    let bus_row = h.app.agents.row_rects.iter().find(|(k, _)| k == "claude:cc1").expect("agent row with bus").1;
    assert!(bus_row.height() > plain_row.height(), "bus operation line makes room under the name: {bus_row:?}");
    assert!(h.app.agents.bus_peers.contains_key("claude:cc1"));

    // Selecting the row draws the detail header bus line (operation + progress + task).
    h.click(bus_row.center().x, bus_row.center().y);
    assert_eq!(h.app.agents.selected.as_deref(), Some("claude:cc1"));
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.agents.detail_rect.is_some());
    let _ = std::fs::remove_dir_all(&ws);
}

/// Round 53 (T8): `resolve_surface` derives the main-column surface from left_view +
/// active_tab + split_file + agents.selected, and rail navigation clears a selected agent
/// so another view is never hijacked by a stale agent detail.
#[test]
fn resolve_surface_covers_agent_selection_and_rail_views() {
    use crate::agents::NEW_AGENT_KEY;
    use crate::app::{MainSurface, Tab, TabKind};
    let cfg = temp_dir("surface_cfg");
    let mut h = Headless::with_cfg(1280.0, 800.0, cfg.clone());
    // Baseline: chat tab active, no selection.
    h.app.settings.file_open_mode = "split".into();
    h.app.settings.team_view_placement = "activity_bar".into();
    h.app.tabs = vec![Tab { id: "agent".into(), kind: TabKind::Agent, title: "Chat".into(), path: None }];
    h.app.active_tab = "agent".into();
    h.app.split_file = None;
    h.app.files.clear();
    h.app.agents.selected = None;
    h.app.team_tab = false;
    h.app.left_view = LeftView::Skills;
    assert_eq!(h.app.resolve_surface(), MainSurface::Chat, "default main column is the chat");

    // A stale selection only matters while the Agents view is current: under another rail
    // view it must not hijack the main column.
    h.app.agents.selected = Some("claude:cc1".into());
    assert_eq!(h.app.resolve_surface(), MainSurface::Chat, "a selection under Skills does not hijack the main column");

    // Rail navigation (select_view) clears the selected agent.
    crate::ui::sidebar::select_view(&mut h.app, LeftView::Agents, &h.ctx);
    assert!(h.app.agents.selected.is_none(), "rail navigation clears the selected agent");
    assert_eq!(h.app.resolve_surface(), MainSurface::Chat, "Agents view with no selection falls back to the chat");

    // Selecting an agent inside the Agents view resolves to its detail surface.
    h.app.select_agent("claude:cc1", &h.ctx);
    assert_eq!(h.app.resolve_surface(), MainSurface::AgentDetail { key: "claude:cc1".into() });

    // Clicking another rail icon (Files) leaves the agent detail behind.
    let files_icon = h.app.rail_icon_rects.iter().find(|(v, _)| *v == LeftView::Files).map(|(_, r)| r.center()).expect("Files rail icon");
    h.click(files_icon.x, files_icon.y);
    assert_eq!(h.app.left_view, LeftView::Files, "clicking the rail switches the left view");
    assert!(h.app.agents.selected.is_none(), "rail click clears the selected agent");
    assert_eq!(h.app.resolve_surface(), MainSurface::Chat, "the Files view shows the chat, not the stale agent detail");

    // New-agent form resolves only under the Agents view, and rail navigation clears it.
    crate::ui::sidebar::select_view(&mut h.app, LeftView::Agents, &h.ctx);
    h.app.open_new_agent_form();
    assert_eq!(h.app.agents.selected.as_deref(), Some(NEW_AGENT_KEY));
    assert_eq!(h.app.resolve_surface(), MainSurface::NewAgentForm);
    crate::ui::sidebar::select_view(&mut h.app, LeftView::Memory, &h.ctx);
    assert!(h.app.agents.selected.is_none());
    assert_eq!(h.app.resolve_surface(), MainSurface::Chat);

    // Team board: the activity-bar view and the Agents view's Team tab.
    h.app.left_view = LeftView::Team;
    assert_eq!(h.app.resolve_surface(), MainSurface::Team);
    h.app.settings.team_view_placement = "agents_tab".into();
    h.app.left_view = LeftView::Agents;
    h.app.agents.selected = Some("claude:cc1".into());
    h.app.team_tab = false;
    assert_eq!(h.app.resolve_surface(), MainSurface::AgentDetail { key: "claude:cc1".into() });
    h.app.team_tab = true;
    assert_eq!(h.app.resolve_surface(), MainSurface::Team, "the Agents view's Team tab resolves to Team");
    h.app.team_tab = false;
    h.app.agents.selected = None;
    h.app.settings.team_view_placement = "activity_bar".into();

    // Diff tab takes the main column; switching back to the agent tab returns to Chat.
    h.app.left_view = LeftView::Files;
    h.app.open_diff_change("src/lib.rs");
    assert_eq!(h.app.resolve_surface(), MainSurface::Diff { path: "src/lib.rs".into() });
    h.app.set_active_tab("agent");
    assert_eq!(h.app.resolve_surface(), MainSurface::Chat);

    // Split mode: the split-pane file resolves to File; closing it returns to Chat.
    h.app.open_file("src/main.rs");
    assert_eq!(h.app.resolve_surface(), MainSurface::File { path: "src/main.rs".into() });
    h.app.close_tab("file:src/main.rs");
    assert_eq!(h.app.split_file, None);
    assert_eq!(h.app.resolve_surface(), MainSurface::Chat);

    // Tabs mode: the active file tab resolves to File, the agent tab back to Chat.
    h.app.settings.file_open_mode = "tabs".into();
    h.app.open_file("src/tabs.rs");
    assert_eq!(h.app.resolve_surface(), MainSurface::File { path: "src/tabs.rs".into() });
    h.app.set_active_tab("agent");
    assert_eq!(h.app.resolve_surface(), MainSurface::Chat);
    let _ = std::fs::remove_dir_all(&cfg);
}

/// The New agent form offers a "Choose workspace" picker next to "Use current": the
/// picked folder fills the form's workspace field only (the app's own workspace is not
/// switched), the default workspace path has no Windows `\\?\` verbatim prefix.
#[test]
fn new_agent_form_offers_workspace_picker_and_fills_its_own_path() {
    use crate::app::FolderPickTarget;
    use crate::i18n::t;
    use crate::rpc::UiMsg;
    let mut h = Headless::new(1280.0, 800.0);
    let ws = temp_dir("agent-ws-default");
    h.app.root_path = Some(ws.clone());
    h.app.settings.last_workspace = crate::app::display_path(&ws);
    h.app.open_new_agent_form();
    h.step(vec![]);
    h.step(vec![]);
    assert_eq!(h.app.agents.new_agent.cwd, crate::app::display_path(&ws), "default workspace has no verbatim prefix");
    assert!(!h.app.agents.new_agent.cwd.starts_with(r"\\?\"), "clean workspace path: {}", h.app.agents.new_agent.cwd);
    assert!(find_text_rect(&h.shapes, &t("Choose workspace")).is_some(), "the New agent form paints the Choose workspace button");
    assert!(find_text_rect(&h.shapes, &t("Use current")).is_some(), "Use current stays available");

    // A picked folder fills the form field and leaves the app workspace untouched.
    let picked = temp_dir("agent-ws-picked");
    let app_workspace = h.app.state.workspace.clone();
    h.app.folder_picker_open = true;
    h.app.folder_picker_target = FolderPickTarget::NewAgentWorkspace;
    h.app.handle_msg(UiMsg::FolderPicked(Some(picked.display().to_string())), &h.ctx);
    assert!(!h.app.folder_picker_open, "returning from the picker releases the single-instance guard");
    assert_eq!(h.app.agents.new_agent.cwd, crate::app::display_path(&picked), "the chosen folder fills the form");
    assert_eq!(h.app.state.workspace, app_workspace, "picking an agent workspace does not switch the app workspace");
    assert_eq!(h.app.folder_picker_target, FolderPickTarget::MainWorkspace, "target resets after the picker returns");

    // Cancelling the agent picker keeps the typed path.
    let before = h.app.agents.new_agent.cwd.clone();
    h.app.folder_picker_open = true;
    h.app.folder_picker_target = FolderPickTarget::NewAgentWorkspace;
    h.app.handle_msg(UiMsg::FolderPicked(None), &h.ctx);
    assert_eq!(h.app.agents.new_agent.cwd, before, "cancelling the picker keeps the field unchanged");
    assert!(!h.app.folder_picker_open);
    let _ = std::fs::remove_dir_all(&ws);
    let _ = std::fs::remove_dir_all(&picked);
}
