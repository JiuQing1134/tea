use super::*;

#[test]
fn reasoning_effort_choices_use_catalog_and_fallback() {
    use crate::reasoning::{effort_choices_with_catalog, effort_label, parse_catalog_json, FALLBACK_LEVELS};
    let catalog = parse_catalog_json(
        r#"{"models":[
            {"slug":"deepseek/deepseek-v4.1-flash","supported_reasoning_levels":[{"effort":"low"},{"effort":"high"},{"effort":"max"}]},
            {"slug":"gpt-6.3-astra","supported_reasoning_levels":[{"effort":"low"},{"effort":"medium"},{"effort":"high"},{"effort":"xhigh"},{"effort":"max"}]}
        ]}"#,
    );
    // A catalog model offers exactly Default, Off + its own levels (no medium for deepseek).
    let live = effort_choices_with_catalog("", "deepseek/deepseek-v4.1-flash[1m]", &catalog);
    assert_eq!(live, vec!["", "off", "low", "high", "max"]);
    let astra = effort_choices_with_catalog("", "gpt-6.3-astra", &catalog);
    assert_eq!(astra, vec!["", "off", "low", "medium", "high", "xhigh", "max"]);
    // A model absent from the catalog (deterministic, independent of the machine's
    // ~/.codex) falls back to the comprehensive list: Default, Off + FALLBACK_LEVELS.
    let fallback = effort_choices_with_catalog("", "unit-test-model-x", &catalog);
    let mut expected: Vec<String> = vec![String::new(), "off".into()];
    expected.extend(FALLBACK_LEVELS.iter().map(|s| s.to_string()));
    assert_eq!(fallback, expected);
    assert!(fallback.iter().any(|c| c == "xhigh") && fallback.iter().any(|c| c == "max") && fallback.iter().any(|c| c == "ultrahigh"));
    // A persisted level outside the catalog stays selectable at the end of the list.
    let custom = effort_choices_with_catalog("ultrahigh", "deepseek/deepseek-v4.1-flash", &catalog);
    assert_eq!(custom, vec!["", "off", "low", "high", "max", "ultrahigh"]);
    // Labels are the English lowercase effort tokens regardless of UI language.
    for level in ["minimal", "xhigh", "max", "ultra", "ultrahigh"] {
        let label = effort_label(level);
        assert_eq!(label, level, "label for {level} is the raw English token");
    }
    assert_eq!(effort_label("tier2"), "tier2");
}

#[test]
fn composer_quote_card_grows_with_quote_and_enter_sends_quote_alone() {
    use crate::state::Connection;
    let mut h = Headless::new(1280.0, 800.0);
    h.app.set_active_tab("agent");
    h.app.sidebar_open = true;
    h.app.side_w = 240.0;
    h.app.settings.composer_h = None;
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.composer_quote_rect.is_none(), "no quote card without a pending quote");
    h.app.quote_to_composer("first quoted line\nsecond quoted line", &h.ctx);
    assert_eq!(h.app.state.composer_quote.as_deref(), Some("first quoted line\nsecond quoted line"));
    assert!(h.app.composer_focus && h.app.composer_cursor_end, "the composer is focused and the caret moved to the end");
    h.step(vec![]);
    h.step(vec![]);
    let qr = h.app.composer_quote_rect.expect("quote card drawn above the composer input");
    assert!(qr.width() > 200.0 && qr.height() >= 24.0, "quote card laid out: {qr:?}");
    assert!(qr.bottom() <= 800.0 - 34.0, "quote card sits inside the composer card above the toolbar: {qr:?}");
    let xr = h.app.composer_quote_remove_rect.expect("remove button rect");
    assert!(qr.contains(xr.center()));
    // Clicking × clears the quote (and keeps the draft untouched).
    h.app.composer_text = "draft reply".into();
    h.click(xr.center().x, xr.center().y);
    assert!(h.app.state.composer_quote.is_none(), "remove × clears the pending quote");
    assert_eq!(h.app.composer_text, "draft reply", "the typed draft is untouched");
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.composer_quote_rect.is_none(), "quote card disappears after removal");

    // A new quote replaces an existing one; long selections are capped at a char boundary.
    h.app.quote_to_composer("old", &h.ctx);
    h.app.quote_to_composer("new quote", &h.ctx);
    assert_eq!(h.app.state.composer_quote.as_deref(), Some("new quote"));
    let huge = "ab".repeat(5000);
    h.app.quote_to_composer(&huge, &h.ctx);
    assert_eq!(h.app.state.composer_quote.as_ref().map(|q| q.chars().count()), Some(crate::state::MAX_QUOTE_CHARS));
    h.app.state.composer_quote = None;
    h.step(vec![]);

    // Pending quote + empty draft: Enter in the focused composer sends the quote alone.
    h.app.settings.provider = "deepseek".into();
    h.app.state.connection = Connection::Connected;
    h.app.state.busy = true;
    h.app.state.composer_quote = Some("quoted line".into());
    h.app.composer_text.clear();
    h.app.composer_focus = true;
    h.step(vec![]);
    h.step(vec![]);
    h.key(Key::Enter, Modifiers::NONE);
    assert_eq!(h.app.queued_prompts.len(), 1, "Enter sends the pending quote with an empty draft");
    assert_eq!(h.app.queued_prompts[0].text, "> quoted line");
    assert!(h.app.state.composer_quote.is_none(), "the quote clears after sending");
    h.app.queued_prompts.clear();
    h.app.state.busy = false;
    h.app.state.connection = Connection::Disconnected;
    h.app.settings.provider.clear();
}

#[test]
fn side_question_panel_streams_cancels_quotes_and_resets() {
    use crate::app::side_question_command;
    use crate::rpc::UiMsg;
    use serde_json::json;

    let mut h = Headless::new(1280.0, 800.0);
    // ---- command shape ----
    let cmd = side_question_command("side_q_1", "why?");
    assert_eq!(cmd["type"], "side_question");
    assert_eq!(cmd["id"], "side_q_1");
    assert_eq!(cmd["text"], "why?");

    // ---- open with a quote: blockquote block at the top of the side input ----
    h.app.open_side_question(Some("selected line 1\nselected line 2"), &h.ctx);
    assert!(h.app.side_chat.open);
    assert_eq!(h.app.side_chat.draft, "> selected line 1\n> selected line 2\n\n");
    // A second quote replaces the leading quote block but keeps the typed question.
    h.app.side_chat.draft.push_str("explain this");
    h.app.open_side_question(Some("new quote"), &h.ctx);
    assert_eq!(h.app.side_chat.draft, "> new quote\n\nexplain this");
    h.step(vec![]);
    h.step(vec![]);
    let panel = h.app.side_chat_rect.expect("panel drawn while open");
    assert!(panel.width() >= 200.0, "panel laid out: {panel:?}");
    let send_btn = h.app.side_chat_send_rect.expect("send button rect");
    assert!(panel.contains(send_btn.center()), "send button sits inside the panel");

    // ---- sending without a connected sidecar marks the message with an error ----
    h.app.rpc = None;
    h.click(send_btn.center().x, send_btn.center().y);
    assert_eq!(h.app.side_chat.messages.len(), 1, "the question is recorded as a message");
    assert_eq!(h.app.side_chat.messages[0].question, "> new quote\n\nexplain this");
    assert!(h.app.side_chat.messages[0].error.is_some(), "no rpc is reported on the message");
    assert!(!h.app.side_chat.messages[0].streaming);
    assert!(!h.app.side_chat.streaming);
    assert!(h.app.side_chat.pending_id.is_none());
    assert!(h.app.side_chat.draft.is_empty(), "the draft is cleared on send");
    h.step(vec![]);
    // Send with an empty draft does nothing.
    let send_btn = h.app.side_chat_send_rect.expect("send button rect");
    h.click(send_btn.center().x, send_btn.center().y);
    assert_eq!(h.app.side_chat.messages.len(), 1, "an empty draft is not sent");

    // ---- reset (清空) clears the conversation and keeps the panel open ----
    let reset_btn = h.app.side_chat_reset_rect.expect("reset button rect");
    h.click(reset_btn.center().x, reset_btn.center().y);
    assert!(h.app.side_chat.messages.is_empty(), "reset clears the side conversation");
    assert!(h.app.side_chat.open, "reset keeps the panel open");
    h.step(vec![]);
    h.step(vec![]);

    // ---- streaming: deltas through the real record path, then cancel + final response ----
    h.app.side_chat.draft = "what changed?".into();
    let id = h.app.queue_side_question().expect("question registered");
    assert_eq!(id, "side_q_2", "ids increment per app as side_q_<n>");
    assert!(h.app.side_chat.streaming);
    assert_eq!(h.app.side_chat.pending_id.as_deref(), Some("side_q_2"));
    assert!(h.app.side_chat.messages[0].streaming);
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.side_chat_stop_rect.is_some(), "Stop is shown while streaming");
    assert!(h.app.side_chat_quote_rects.is_empty(), "no quote button while streaming");
    h.app.handle_msg(
        UiMsg::Record(json!({"type": "response", "command": "side_question_delta", "success": true, "data": {"kind": "text", "delta": "It "}})),
        &h.ctx,
    );
    h.app.handle_msg(
        UiMsg::Record(json!({"type": "response", "command": "side_question_delta", "success": true, "data": {"kind": "text", "delta": "changed."}})),
        &h.ctx,
    );
    assert_eq!(h.app.side_chat.messages[0].answer, "It changed.");
    h.app.handle_msg(
        UiMsg::Record(json!({"type": "response", "command": "side_question_delta", "success": true, "data": {"kind": "reasoning", "delta": "hmm"}})),
        &h.ctx,
    );
    assert_eq!(h.app.side_chat.messages[0].reasoning, "hmm");
    h.step(vec![]);
    h.step(vec![]);
    // Clicking Stop sends the cancel command; the final response resolves it as cancelled.
    let stop_btn = h.app.side_chat_stop_rect.expect("stop button rect");
    h.app.rpc = Some(crate::rpc::RpcHandle { pid: 0, stdin: None });
    h.click(stop_btn.center().x, stop_btn.center().y);
    assert!(h.app.side_chat.streaming, "the panel stays streaming until the server answers");
    h.app.rpc = None;
    h.app.handle_msg(
        UiMsg::Record(json!({"type": "response", "command": "side_question", "success": true, "id": "side_q_2", "data": {"answer": "It changed (final).", "cancelled": true}})),
        &h.ctx,
    );
    assert_eq!(h.app.side_chat.messages[0].answer, "It changed (final).", "the final answer is authoritative");
    assert!(h.app.side_chat.messages[0].cancelled, "cancelled flag from the response is stored");
    assert!(!h.app.side_chat.messages[0].streaming);
    assert!(!h.app.side_chat.streaming);
    assert!(h.app.side_chat.pending_id.is_none());
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.side_chat_stop_rect.is_none(), "Stop disappears once resolved");

    // The completed answer shows a "Quote to composer" button that fills the main composer.
    let (qi, quote_rect) = h.app.side_chat_quote_rects.first().copied().expect("quote button for the completed answer");
    assert_eq!(qi, 0);
    h.click(quote_rect.center().x, quote_rect.center().y);
    assert_eq!(h.app.state.composer_quote.as_deref(), Some("It changed (final)."), "quote button puts the answer in the main composer");

    // ---- error response: stored on the message, never toasted in the main chat ----
    let toasts_before = h.app.state.toasts.len();
    h.app.state.composer_quote = None;
    h.app.side_chat.draft = "fail please".into();
    let id = h.app.queue_side_question().expect("second question");
    assert_eq!(id, "side_q_3");
    h.app.handle_msg(
        UiMsg::Record(json!({"type": "response", "command": "side_question", "success": false, "id": "side_q_3", "error": "upstream exploded"})),
        &h.ctx,
    );
    assert_eq!(h.app.side_chat.messages.len(), 2);
    assert_eq!(h.app.side_chat.messages[1].error.as_deref(), Some("upstream exploded"));
    assert!(!h.app.side_chat.streaming);
    assert!(h.app.side_chat.pending_id.is_none());
    assert_eq!(h.app.state.toasts.len(), toasts_before, "side-question failures never toast in the main chat");
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.side_chat_stop_rect.is_none());
    assert_eq!(h.app.side_chat_quote_rects.len(), 1, "failed answers get no quote button");

    // ---- close × hides the panel but keeps the conversation; reopening keeps the draft ----
    let close_btn = h.app.side_chat_close_rect.expect("close button rect");
    h.click(close_btn.center().x, close_btn.center().y);
    assert!(!h.app.side_chat.open, "close × hides the panel");
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.side_chat_rect.is_none(), "closed panel stops drawing");
    assert!(h.app.side_chat_send_rect.is_none());
    assert_eq!(h.app.side_chat.messages.len(), 2, "closing keeps the conversation for reopening");
    h.app.side_chat.draft = "kept draft".into();
    h.app.open_side_question(None, &h.ctx);
    assert!(h.app.side_chat.open);
    assert_eq!(h.app.side_chat.draft, "kept draft", "opening without a quote keeps the draft");
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.side_chat_rect.is_some());

    // ---- session switch / new chat hides the panel and drops its conversation ----
    h.app.new_chat();
    assert!(!h.app.side_chat.open, "new chat hides the side panel");
    assert!(h.app.side_chat.messages.is_empty());
    assert!(h.app.side_chat.draft.is_empty());
    assert!(h.app.side_chat.pending_id.is_none());
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.side_chat_rect.is_none(), "panel is gone after a new chat");
}

#[test]
fn send_prompt_without_rpc_keeps_draft_attachments_and_quote() {
    use crate::images::PendingImage;
    use crate::rpc::RpcHandle;
    use crate::state::Connection;

    let cfg = temp_dir("send_fail_cfg");
    let mut h = Headless::with_cfg(1280.0, 800.0, cfg.clone());
    h.app.settings.provider = "deepseek".into();
    h.app.state.connection = Connection::Connected;
    h.app.state.busy = false;
    h.app.rpc = None;
    h.app.pending.clear();
    h.app.composer_history.clear();
    h.app.queued_prompts.clear();
    h.app.state.composer_quote = Some("quoted context".into());
    h.app.pending_images.push(PendingImage { path: "shot.png".into(), media_type: "image/png".into(), width: 2, height: 2 });
    h.app.state.toasts.clear();

    // No RPC handle: rpc_request fails (and toasts), so the send is rejected.
    assert!(!h.app.send_prompt("hello".into(), &h.ctx), "a prompt that never reached a sidecar is not accepted");
    assert_eq!(h.app.pending_images.len(), 1, "attachments stay in the composer when the send fails");
    assert_eq!(h.app.pending_images[0].path, "shot.png");
    assert_eq!(h.app.state.composer_quote.as_deref(), Some("quoted context"), "the quote is only consumed by an accepted send");
    assert!(h.app.composer_history.is_empty(), "a failed send is not remembered for recall");
    assert!(!h.app.awaiting_turn_start, "a failed send never arms the awaiting-turn-start latch");
    assert!(h.app.queued_prompts.is_empty(), "a failed send is not queued");
    assert!(h.app.pending.is_empty(), "a failed send registers no pending RPC request");
    assert!(
        h.app.state.toasts.iter().any(|t| t.level == "error"),
        "the failure is surfaced: {:?}",
        h.app.state.toasts.iter().map(|t| &t.text).collect::<Vec<_>>()
    );

    // Write failure (handle with closed stdin) behaves identically.
    h.app.rpc = Some(RpcHandle { pid: 7, stdin: None });
    h.app.state.connection = Connection::Connected;
    h.app.state.toasts.clear();
    assert!(!h.app.send_prompt("second".into(), &h.ctx), "a failed RPC write rejects the prompt");
    assert_eq!(h.app.pending_images.len(), 1);
    assert_eq!(h.app.state.composer_quote.as_deref(), Some("quoted context"));
    assert!(h.app.composer_history.is_empty());
    assert!(!h.app.awaiting_turn_start);
    assert!(h.app.queued_prompts.is_empty());
    assert!(h.app.pending.is_empty());
    assert!(h.app.state.toasts.iter().any(|t| t.level == "error"));

    let _ = std::fs::remove_dir_all(&cfg);
}

#[test]
fn awaiting_turn_start_times_out_and_esc_cancels_pending_start() {
    use crate::rpc::RpcHandle;
    use crate::state::Connection;
    use std::time::{Duration, Instant};

    let cfg = temp_dir("awaiting_cfg");
    let mut h = Headless::with_cfg(1280.0, 800.0, cfg.clone());
    h.app.settings.provider = "deepseek".into();
    h.app.state.connection = Connection::Connected;
    h.app.state.busy = false;
    h.app.rpc = Some(RpcHandle { pid: 77, stdin: None });
    h.app.state.toasts.clear();
    h.app.composer_history.clear();

    // Inside the 30 s grace period the latch stays armed.
    h.app.awaiting_turn_start = true;
    h.app.awaiting_since = Some(Instant::now() - Duration::from_secs(29));
    assert_eq!(h.app.session_phase(), "turn_pending");
    h.app.pump();
    assert!(h.app.awaiting_turn_start, "29 s is still inside the grace period");
    assert!(h.app.awaiting_since.is_some());
    assert_eq!(h.app.awaiting_turn_start_remaining().map(|d| d.as_secs() < 30), Some(true));

    // A latch armed without a clock (e.g. a direct test assignment) starts its clock lazily.
    h.app.clear_awaiting_turn_start();
    h.app.awaiting_turn_start = true;
    h.app.awaiting_since = None;
    h.app.pump();
    assert!(h.app.awaiting_turn_start);
    assert!(h.app.awaiting_since.is_some(), "the timeout clock is initialised on the first pump");

    // Past the grace period the latch is released with a warning toast.
    h.app.awaiting_since = Some(Instant::now() - Duration::from_secs(31));
    h.app.state.toasts.clear();
    h.app.pump();
    assert!(!h.app.awaiting_turn_start, "the timeout releases the soft busy latch");
    assert!(h.app.awaiting_since.is_none(), "the timeout clears its clock with the latch");
    assert!(
        h.app.state.toasts.iter().any(|t| t.level == "warn" && !t.text.is_empty()),
        "the timeout warns the user: {:?}",
        h.app.state.toasts.iter().map(|t| &t.text).collect::<Vec<_>>()
    );
    assert_eq!(h.app.session_phase(), "ready");
    // Composer/queue are usable again: the next send is attempted directly and rejected
    // by the dead fake handle instead of being queued behind the stale latch.
    assert!(!h.app.send_prompt("after timeout".into(), &h.ctx));
    assert!(h.app.queued_prompts.is_empty(), "the timed-out latch no longer forces messages into the queue");
    assert!(!h.app.awaiting_turn_start);

    // Esc cancels a pending start: Cancel is sent to the sidecar, the latch clears and
    // the queue is drained.
    h.app.awaiting_turn_start = true;
    h.app.awaiting_since = Some(Instant::now());
    h.app.state.toasts.clear();
    h.key(Key::Escape, Modifiers::NONE);
    assert!(!h.app.awaiting_turn_start, "Esc clears the awaiting-turn-start latch");
    assert!(h.app.awaiting_since.is_none(), "Esc clears the timeout clock with the latch");
    assert!(
        h.app.state.toasts.iter().any(|t| t.level == "error"),
        "Esc attempts Cancel on the fake handle (write fails and toasts): {:?}",
        h.app.state.toasts.iter().map(|t| &t.text).collect::<Vec<_>>()
    );

    // Without an RPC handle Esc clears the latch locally without a spurious cancel toast.
    h.app.rpc = None;
    h.app.awaiting_turn_start = true;
    h.app.awaiting_since = Some(Instant::now());
    h.app.state.toasts.clear();
    h.key(Key::Escape, Modifiers::NONE);
    assert!(!h.app.awaiting_turn_start);
    assert!(h.app.awaiting_since.is_none());
    assert!(!h.app.state.toasts.iter().any(|t| t.level == "error"), "no RPC handle: Esc does not toast a cancel failure");

    // Even with `busy` also set, Esc releases the pending-start latch.
    h.app.state.busy = true;
    h.app.awaiting_turn_start = true;
    h.app.awaiting_since = Some(Instant::now());
    h.app.state.toasts.clear();
    h.key(Key::Escape, Modifiers::NONE);
    assert!(!h.app.awaiting_turn_start);
    assert!(h.app.awaiting_since.is_none());
    h.app.state.busy = false;

    let _ = std::fs::remove_dir_all(&cfg);
}

/// A summary that the model writes takes a while, and nothing else can run until then.
#[test]
fn a_running_compaction_can_be_stopped() {
    let cfg = temp_dir("stop_compaction");
    let mut h = Headless::with_cfg(1280.0, 800.0, cfg.clone());
    h.app.set_active_tab("agent");
    h.app.state.connection = crate::state::Connection::Connected;
    let commands = sent(&mut h, |h| {
        assert!(h.app.compact_context());
        h.step(vec![]);
        h.step(vec![]);
        let stop = find_text_rect(&h.shapes, "■").expect("the stop button is shown").center();
        h.click(stop.x, stop.y);
        h.key(Key::Escape, Modifiers::NONE);
    });
    assert_eq!(commands.iter().map(|c| c["type"].as_str().unwrap()).collect::<Vec<_>>(), ["compact", "cancel", "cancel"]);

    let reply = serde_json::json!({"type": "response", "id": commands[0]["id"], "command": "compact", "success": false, "error": "cancelled"});
    h.app.handle_msg(crate::rpc::UiMsg::Record(reply), &h.ctx);
    h.step(vec![]);
    h.step(vec![]);
    assert!(find_text_rect(&h.shapes, "■").is_none(), "nothing is running any more");
    let errors: Vec<_> = h.app.state.toasts.iter().filter(|toast| toast.level == "error").map(|toast| &toast.text).collect();
    assert!(errors.is_empty(), "the user asked for it, so it is no error: {errors:?}");
    let _ = std::fs::remove_dir_all(&cfg);
}
