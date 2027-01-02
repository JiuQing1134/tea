//! Property tests for multi-tasking / queue / Esc / background-session state machines
//! (BUG-097 queued prompts, BUG-098 Esc + deferred compact, BUG-108 background sessions).

use eframe::egui::{self, Event, Key, Modifiers, Pos2, RawInput, Rect};
use proptest::prelude::*;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use super::*;
use crate::state::ApprovalRequest;

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 6, max_shrink_iters: 512, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("tea_native_flow_props_{tag}_{}_{}_{}", std::process::id(), nanos, n));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A child process that drains its stdin to a null device. Gives `RpcHandle` a real,
/// writable `ChildStdin` so `rpc_request` succeeds (and only a successful write dequeues
/// a queued prompt) without ever spawning a real sidecar.
struct Sink {
    child: Child,
    stdin: Option<ChildStdin>,
}

impl Sink {
    fn spawn() -> Self {
        let mut cmd = if cfg!(windows) {
            let mut c = Command::new("cmd");
            c.args(["/C", "more"]);
            c
        } else {
            let mut c = Command::new("sh");
            c.args(["-c", "cat >/dev/null"]);
            c
        };
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().expect("spawn stdin-drain sink");
        let stdin = child.stdin.take();
        Self { child, stdin }
    }
    fn handle(&mut self, pid: u32) -> RpcHandle {
        RpcHandle { pid, stdin: self.stdin.take() }
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn new_flow_app(tmp: &TempDir, ctx: &egui::Context) -> NativeApp {
    let cfg = tmp.path().join("cfg");
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&cfg).unwrap();
    std::fs::create_dir_all(&ws).unwrap();
    let mut app = NativeApp::with_ctx_test(ctx, cfg);
    app.state.workspace = ws.to_string_lossy().to_string();
    app.settings.provider = "deepseek".into();
    app.state.connection = Connection::Connected;
    app
}

fn pending_prompt_texts(app: &NativeApp) -> Vec<String> {
    let mut v: Vec<(u64, String)> = app
        .pending
        .iter()
        .filter_map(|(k, p)| match p {
            Pending::Prompt { text, .. } => Some((k.trim_start_matches('c').parse::<u64>().unwrap_or(0), text.clone())),
            _ => None,
        })
        .collect();
    v.sort_by_key(|(id, _)| *id);
    v.into_iter().map(|(_, t)| t).collect()
}

fn count_pending(app: &NativeApp, pred: impl Fn(&Pending) -> bool) -> usize {
    app.pending.values().filter(|p| pred(p)).count()
}

fn model_drain(
    queue: &mut Vec<String>,
    pending_prompts: &mut Vec<String>,
    pending_compacts: &mut usize,
    awaiting: &mut bool,
    pending_compact: &mut bool,
    busy: bool,
    connecting: bool,
    has_rpc: bool,
) {
    if !busy && !*awaiting && !connecting && has_rpc {
        if *pending_compact {
            *pending_compacts += 1;
            *pending_compact = false;
        }
        if !queue.is_empty() {
            let head = queue.remove(0);
            pending_prompts.push(head);
            *awaiting = true;
        }
    }
}

// =====================================================================
// BUG-097: queued prompts are never dropped; only successful sends dequeue
// =====================================================================

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-097: over arbitrary sequences of sends (while busy / awaiting / idle), turn
    /// start/end events, rejections, manual compactions and drains, every user message is
    /// conserved (queued + in-flight == sends so far), queued prompts keep FIFO order, a
    /// rejected prompt returns to the HEAD of the queue, a prompt is dequeued only when
    /// the RPC write succeeded (awaiting_turn_start flips true), and deferred compaction
    /// is dispatched once the turn ends.
    #[test]
    fn prop_bug_097_queued_prompts_conserved_ordered_and_retried(
        ops in prop::collection::vec((0u8..6, "[a-z]{1,5}"), 1..=10),
    ) {
        let tmp = TempDir::new("queue");
        let ctx = egui::Context::default();
        let mut sink = Sink::spawn();
        let mut app = new_flow_app(&tmp, &ctx);
        app.rpc = Some(sink.handle(4242));
        app.state.busy = false;

        let mut queue: Vec<String> = Vec::new();
        let mut pending_prompts: Vec<String> = Vec::new();
        let mut pending_compacts = 0usize;
        let mut awaiting = false;
        let mut busy = false;
        let mut pending_compact = false;
        let mut sends = 0usize;
        let mut seq = 1u64;

        // Model of `drain_queued` when the RPC write path works: pending compaction first,
        // then the head of the queue (removed only after the write succeeds).
        if false {
            let _ = (&mut queue, &mut pending_prompts, &mut pending_compacts, &mut awaiting, &mut pending_compact);
        }

        for (step, (code, salt)) in ops.iter().enumerate() {
            let ctxs = format!("step {step} code {code}");
            match code {
                0 => {
                    // Send a prompt (the exact behavior depends on busy/awaiting state).
                    sends += 1;
                    let ok = app.send_prompt(salt.clone(), &ctx);
                    assert!(ok, "{ctxs}: send_prompt accepted");
                    if busy || awaiting || app.connecting {
                        queue.push(salt.clone());
                    } else {
                        pending_prompts.push(salt.clone());
                        awaiting = true;
                    }
                }
                1 => {
                    // turn/started event: clears the soft latch and marks the chat busy.
                    app.handle_msg(
                        UiMsg::Record(json!({"type": "event", "event": {"seq": seq, "ts": "2026-01-01T00:00:00Z", "session_id": "ses_flow", "type": "turn/started", "data": {"input": "x"}}})),
                        &ctx,
                    );
                    seq += 1;
                    busy = true;
                    awaiting = false;
                }
                2 => {
                    // turn/ended: the active turn is over and the next queued message drains.
                    app.state.busy = false;
                    app.on_turn_ended();
                    busy = false;
                    awaiting = false;
                    model_drain(&mut queue, &mut pending_prompts, &mut pending_compacts, &mut awaiting, &mut pending_compact, busy, app.connecting, app.rpc.is_some());
                }
                3 => {
                    // Sidecar rejects the oldest in-flight prompt with "turn already running".
                    let mut ids: Vec<(u64, String)> = app
                        .pending
                        .iter()
                        .filter_map(|(k, p)| match p {
                            Pending::Prompt { .. } => Some((k.trim_start_matches('c').parse::<u64>().unwrap_or(0), k.clone())),
                            _ => None,
                        })
                        .collect();
                    ids.sort_by_key(|(n, _)| *n);
                    if let Some((_, id)) = ids.first() {
                        app.handle_msg(
                            UiMsg::Record(json!({"type": "response", "id": id, "command": "prompt", "success": false, "error": "turn already running"})),
                            &ctx,
                        );
                        let text = pending_prompts.remove(0);
                        queue.insert(0, text);
                        awaiting = false;
                        assert!(app.drain_retry_at.is_some(), "{ctxs}: a turn-end race rejection schedules a drain retry");
                    }
                }
                4 => {
                    // Manual "Compact now": deferred while a turn is running, sent when idle.
                    let ret = app.compact_context();
                    assert!(ret, "{ctxs}: compact_context reports the request was accepted/deferred");
                    if busy || app.connecting || awaiting {
                        pending_compact = true;
                    } else {
                        pending_compacts += 1;
                    }
                }
                _ => {
                    // Explicit drain attempt (Esc idle / retry tick).
                    let sent = app.drain_queued();
                    let should_send = !busy && !awaiting && !app.connecting && app.rpc.is_some() && (pending_compact || !queue.is_empty());
                    assert_eq!(sent, should_send, "{ctxs}: drain_queued return value");
                    model_drain(&mut queue, &mut pending_prompts, &mut pending_compacts, &mut awaiting, &mut pending_compact, busy, app.connecting, app.rpc.is_some());
                }
            }
            assert_eq!(app.queued_prompts.iter().map(|p| p.text.clone()).collect::<Vec<_>>(), queue.clone(), "{}", ctxs);
            assert_eq!(pending_prompt_texts(&app), pending_prompts.clone(), "{}", ctxs);
            assert_eq!(app.awaiting_turn_start, awaiting, "{}", ctxs);
            assert_eq!(app.pending_compact, pending_compact, "{}", ctxs);
            assert_eq!(app.state.busy, busy, "{}", ctxs);
            assert_eq!(count_pending(&app, |p| matches!(p, Pending::Compact)), pending_compacts, "{}", ctxs);
            assert_eq!(
                queue.len() + pending_prompts.len(),
                sends,
                "{}: no user message may be lost or duplicated (queue={:?} pending={:?})",
                ctxs,
                queue,
                pending_prompts
            );
        }
    }
}

#[test]
fn prop_bug_097_drain_never_dequeues_when_the_rpc_write_fails() {
    let tmp = TempDir::new("drain_fail");
    let ctx = egui::Context::default();
    let mut app = new_flow_app(&tmp, &ctx);
    // A handle with a closed stdin makes every rpc_request fail.
    app.rpc = Some(RpcHandle { pid: 9, stdin: None });
    app.state.busy = false;
    app.queued_prompts.push(QueuedPrompt { text: "first".into(), images: Vec::new() });
    app.queued_prompts.push(QueuedPrompt { text: "second".into(), images: Vec::new() });
    app.pending_compact = true;
    assert!(!app.drain_queued(), "drain_queued fails when the write fails");
    assert_eq!(app.queued_prompts.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(), vec!["first", "second"], "the failed write must not pop the queue");
    assert!(!app.awaiting_turn_start, "no latch set for a write that never happened");
    assert!(app.pending_compact, "the deferred compaction stays pending when it could not be sent");
    assert!(app.pending.is_empty(), "failed writes register no pending request");
    // compact_context on an unwritable handle also reports failure and keeps no state.
    assert!(!app.compact_context());
    assert!(app.pending.is_empty());
}

#[test]
fn prop_bug_097_exit_releases_latches_and_keeps_the_queue() {
    let tmp = TempDir::new("exit_latch");
    let ctx = egui::Context::default();
    let mut sink = Sink::spawn();
    let mut app = new_flow_app(&tmp, &ctx);
    app.rpc = Some(RpcHandle { pid: 77, stdin: None });
    app.awaiting_turn_start = true;
    app.drain_retry_at = Some(Instant::now());
    app.queued_prompts.push(QueuedPrompt { text: "keep me".into(), images: Vec::new() });
    app.handle_msg(UiMsg::Exit { pid: 77, code: Some(1), success: false }, &ctx);
    assert!(app.rpc.is_none(), "dead sidecar clears the active handle");
    assert!(!app.awaiting_turn_start, "Exit releases the awaiting-start latch");
    assert!(app.drain_retry_at.is_none(), "Exit clears any scheduled drain retry");
    assert_eq!(app.queued_prompts.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(), vec!["keep me"], "queued prompts survive the sidecar exit");
    assert!(!app.expecting_exit, "a real exit does not keep the expected-exit flag");
    // A new session can start and drain the surviving queue.
    app.rpc = Some(sink.handle(78));
    app.state.connection = Connection::Connected;
    assert!(app.drain_queued(), "the new connected session drains the queue");
    assert!(app.queued_prompts.is_empty());
    assert!(app.awaiting_turn_start);
    assert_eq!(pending_prompt_texts(&app), vec!["keep me".to_string()]);
}

// =====================================================================
// BUG-098: Esc ordering (modal > popup > cancel > drain) and deferred compaction
// =====================================================================

struct Headless {
    ctx: egui::Context,
    app: NativeApp,
    time: f64,
}

impl Headless {
    fn new(tmp: &TempDir) -> Self {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let app = new_flow_app(tmp, &ctx);
        Self { ctx, app, time: 0.0 }
    }
    fn step(&mut self, events: Vec<Event>) {
        self.time += 1.0 / 60.0;
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(1280.0, 800.0));
        let input = RawInput { screen_rect: Some(screen), time: Some(self.time), events, ..Default::default() };
        let _ = self.ctx.run(input, |ctx| crate::ui::draw(&mut self.app, ctx));
    }
    fn press_escape(&mut self) {
        let ev = Event::Key { key: Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE };
        self.step(vec![ev]);
        let rel = Event::Key { key: Key::Escape, physical_key: None, pressed: false, repeat: false, modifiers: Modifiers::NONE };
        self.step(vec![rel]);
        self.step(vec![]);
    }
}

fn approval_req() -> ApprovalRequest {
    ApprovalRequest {
        id: "apr_x".into(),
        call_id: "c1".into(),
        tool: "shell".into(),
        action: "run".into(),
        resource: "ls".into(),
        reason: String::new(),
        preview: String::new(),
        rememberable: false,
        persistable: false,
        task_id: None,
        risk: None,
        diff: None,
    }
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-098: Esc closes the topmost thing first: an open confirmation/popup is dismissed
    /// before anything else; the fail-closed approval modal blocks Esc entirely; Esc during a
    /// running turn sends exactly one cancel request and leaves the queue untouched; Esc while
    /// idle with queued messages drains the head (and any deferred compaction first); Esc with
    /// nothing to do is a no-op. Manual "Compact now" is accepted while busy by deferring.
    #[test]
    fn prop_bug_098_escape_order_cancel_drain_and_compact_deferral(
        busy in any::<bool>(),
        queue_len in 0usize..=2,
        modal in 0u8..3,
        popup_open in any::<bool>(),
        pending_compact in any::<bool>(),
        compact_action in any::<bool>(),
        salt in "[a-z]{1,6}",
    ) {
        let tmp = TempDir::new("esc");
        let mut sink = Sink::spawn();
        let mut h = Headless::new(&tmp);
        h.app.rpc = Some(sink.handle(555));
        h.app.state.busy = busy;
        for i in 0..queue_len {
            h.app.queued_prompts.push(QueuedPrompt { text: format!("{salt}{i}"), images: Vec::new() });
        }
        let queue_before: Vec<String> = h.app.queued_prompts.iter().map(|p| p.text.clone()).collect();
        h.app.pending_compact = pending_compact;
        match modal {
            1 => h.app.state.pending_approvals.push(approval_req()),
            2 => h.app.close_confirm = Some(CloseConfirm { intent: CloseIntent::App, paths: vec!["x.txt".into()] }),
            _ => {}
        }
        if popup_open {
            h.app.model_popup = true;
        }
        // Draw one frame so the popup/state is established before the key.
        h.step(vec![]);
        let pending_before = h.app.pending.len();
        let compact_before = count_pending(&h.app, |p| matches!(p, Pending::Compact));
        let prompt_before = count_pending(&h.app, |p| matches!(p, Pending::Prompt { .. }));
        let modal_open = !h.app.state.pending_approvals.is_empty() || h.app.close_confirm.is_some();

        if compact_action {
            let ret = h.app.compact_context();
            assert!(ret, "compact_context reports the request as accepted or deferred");
            let compact_after = count_pending(&h.app, |p| matches!(p, Pending::Compact));
            if busy || h.app.connecting || h.app.awaiting_turn_start {
                assert!(h.app.pending_compact, "manual compact while busy is deferred");
                assert_eq!(compact_after, compact_before, "no compact request is sent mid-turn");
            } else {
                assert_eq!(compact_after, compact_before + 1, "manual compact while idle sends the compact request immediately");
                assert_eq!(h.app.pending_compact, pending_compact, "deferred flag is untouched by an immediate compact");
            }
            assert_eq!(h.app.queued_prompts.iter().map(|p| p.text.clone()).collect::<Vec<_>>(), queue_before.clone());
        } else {
            h.press_escape();
            let compact_after = count_pending(&h.app, |p| matches!(p, Pending::Compact));
            let prompt_after = count_pending(&h.app, |p| matches!(p, Pending::Prompt { .. }));
            let pending_after = h.app.pending.len();
            if modal == 2 {
                assert!(h.app.close_confirm.is_none(), "Esc cancels the close confirmation first");
                assert_eq!(h.app.pending.len(), pending_before, "cancelling the close confirmation sends no RPC");
                assert_eq!(h.app.queued_prompts.iter().map(|p| p.text.clone()).collect::<Vec<_>>(), queue_before.clone());
            } else if modal == 1 {
                // T8 overlay order: fail-closed pending prompts sit above every
                // popup and block Esc entirely (even a model popup stays open).
                assert!(modal_open);
                assert_eq!(h.app.model_popup, popup_open, "Esc must not dismiss a popup underneath an approval modal");
                assert_eq!(h.app.pending.len(), pending_before, "Esc is blocked by the approval modal: no cancel/drain");
                assert_eq!(h.app.state.pending_approvals.len(), 1, "the approval request stays pending");
                assert_eq!(h.app.queued_prompts.iter().map(|p| p.text.clone()).collect::<Vec<_>>(), queue_before.clone());
                assert_eq!(h.app.state.busy, busy, "turn state unchanged");
            } else if popup_open {
                assert!(!h.app.model_popup, "Esc closes the open popup before touching the turn");
                assert_eq!(h.app.pending.len(), pending_before, "closing a popup sends no RPC");
                assert_eq!(h.app.queued_prompts.iter().map(|p| p.text.clone()).collect::<Vec<_>>(), queue_before.clone());
                assert_eq!(h.app.state.pending_approvals.len(), 0, "no approval modal in this branch");
            } else if busy {
                assert_eq!(h.app.pending.len(), pending_before + 1, "Esc during a running turn sends exactly one cancel");
                assert_eq!(count_pending(&h.app, |p| matches!(p, Pending::Other)), 1, "the request is the cancel command");
                assert_eq!(h.app.queued_prompts.iter().map(|p| p.text.clone()).collect::<Vec<_>>(), queue_before.clone(), "queued prompts wait for turn end");
                assert!(!h.app.awaiting_turn_start, "cancel does not latch awaiting_turn_start");
            } else if !queue_before.is_empty() {
                assert_eq!(compact_after, compact_before + usize::from(pending_compact), "a deferred manual compact runs before the queued prompt");
                assert_eq!(prompt_after, prompt_before + 1, "Esc idle with queued messages sends the head immediately");
                assert_eq!(h.app.queued_prompts.iter().map(|p| p.text.clone()).collect::<Vec<_>>(), queue_before[1..].to_vec(), "queue pops the head only");
                assert!(h.app.awaiting_turn_start, "the drained prompt latches awaiting_turn_start");
                assert!(!h.app.pending_compact, "deferred compaction flag clears after dispatch");
                assert_eq!(pending_after, pending_before + 1 + usize::from(pending_compact));
                let sent = pending_prompt_texts(&h.app);
                assert_eq!(sent.last().cloned(), Some(queue_before[0].clone()), "the head is the prompt sent");
            } else {
                assert_eq!(h.app.pending.len(), pending_before, "Esc with nothing to do is a no-op");
                assert_eq!(h.app.queued_prompts.iter().map(|p| p.text.clone()).collect::<Vec<_>>(), queue_before.clone());
                assert_eq!(h.app.pending_compact, pending_compact, "pending_compact untouched when nothing drains");
            }
        }
        drop(h);
        drop(sink);
    }
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-098: a manual compaction requested while a turn runs is remembered and dispatched
    /// exactly once when the turn ends (before any queued prompt), after which repeated
    /// turn-end notifications never dispatch it again.
    #[test]
    fn prop_bug_098_deferred_compact_dispatches_once_at_turn_end(
        busy in any::<bool>(),
        pending_compact in any::<bool>(),
        queued in prop::option::of("[a-z]{1,8}"),
    ) {
        let tmp = TempDir::new("compact_end");
        let mut sink = Sink::spawn();
        let mut h = Headless::new(&tmp);
        h.app.rpc = Some(sink.handle(666));
        h.app.state.busy = busy;
        h.app.pending_compact = pending_compact;
        if let Some(q) = &queued {
            h.app.queued_prompts.push(QueuedPrompt { text: q.clone(), images: Vec::new() });
        }
        if busy {
            let ret = h.app.compact_context();
            assert!(ret);
            assert!(h.app.pending_compact, "compact while busy is deferred");
            assert_eq!(count_pending(&h.app, |p| matches!(p, Pending::Compact)), 0, "nothing sent mid-turn");
        }
        // Turn ends: the deferred compact (if any) is dispatched once, then the queued head.
        h.app.state.busy = false;
        h.app.on_turn_ended();
        let expect_compact = if busy { true } else { pending_compact };
        assert_eq!(count_pending(&h.app, |p| matches!(p, Pending::Compact)), usize::from(expect_compact), "deferred compaction dispatched exactly once at turn end");
        assert!(!h.app.pending_compact, "pending_compact clears after dispatch");
        let queue_after = h.app.queued_prompts.len();
        let prompts_after = count_pending(&h.app, |p| matches!(p, Pending::Prompt { .. }));
        if queued.is_some() {
            assert_eq!(queue_after, 0, "queued prompt is drained after compaction");
            assert_eq!(prompts_after, 1);
            assert!(h.app.awaiting_turn_start);
        } else {
            assert_eq!(queue_after, 0);
            assert_eq!(prompts_after, 0);
            assert!(!h.app.awaiting_turn_start);
        }
        // A duplicate turn-end notification with nothing queued dispatches nothing new.
        h.app.on_turn_ended();
        assert_eq!(count_pending(&h.app, |p| matches!(p, Pending::Compact)), usize::from(expect_compact), "compaction is never dispatched twice");
        assert_eq!(count_pending(&h.app, |p| matches!(p, Pending::Prompt { .. })), prompts_after);
        drop(h);
        drop(sink);
    }
}

// =====================================================================
// BUG-108: switching chats detaches sidecars into the background
// =====================================================================

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-108: over generated chat-switch / turn-event / stream-delta sequences across
    /// 2–3 sessions, switching chats never shuts down a running sidecar: every session
    /// keeps exactly one live sidecar (active or background), the detached session keeps
    /// its pid, busy flag, queued prompts and pending compaction, re-attaching restores
    /// busy state and queued prompts, background records never leak into the active chat,
    /// and a background turn/ended marks only that background session idle.
    #[test]
    fn prop_bug_108_chat_switching_detaches_and_reattaches_sidecars(
        session_count in 2usize..=3,
        busy_bits in any::<u8>(),
        compact_bits in any::<u8>(),
        queued_words in prop::collection::vec("[a-z]{1,5}", 0..=4),
        ops in prop::collection::vec((0u8..5, 0usize..=3, "[a-z]{1,4}"), 1..=6),
    ) {
        let tmp = TempDir::new("bg");
        let ctx = egui::Context::default();
        let mut app = new_flow_app(&tmp, &ctx);
        let sids: Vec<String> = (0..session_count).map(|i| format!("ses_{i}")).collect();
        let pids: Vec<u32> = (0..session_count).map(|i| 1000 + i as u32).collect();
        let mut busy: Vec<bool> = (0..session_count).map(|i| (busy_bits >> i) & 1 == 1).collect();
        let compact: Vec<bool> = (0..session_count).map(|i| (compact_bits >> i) & 1 == 1).collect();
        let mut queued: Vec<Vec<String>> = (0..session_count).map(|_| Vec::new()).collect();
        for (j, w) in queued_words.iter().enumerate() {
            queued[j % session_count].push(w.clone());
        }
        let mut active = 0usize;

        app.state.session_id = Some(sids[0].clone());
        app.state.connection = Connection::Connected;
        app.state.busy = busy[0];
        // Hydration is in flight for the initially shown chat, so selecting it again is a
        // no-op and never takes the explicit-restart path.
        app.connecting = true;
        app.rpc = Some(RpcHandle { pid: pids[0], stdin: None });
        app.queued_prompts = queued[0].iter().map(|t| QueuedPrompt { text: t.clone(), images: Vec::new() }).collect();
        app.pending_compact = compact[0];
        for i in 1..session_count {
            app.background.insert(
                sids[i].clone(),
                BackgroundSession {
                    handle: RpcHandle { pid: pids[i], stdin: None },
                    session_id: Some(sids[i].clone()),
                    busy: busy[i],
                    queued_prompts: queued[i].iter().map(|t| QueuedPrompt { text: t.clone(), images: Vec::new() }).collect(),
                    pending_compact: compact[i],
                    pending_approvals: Vec::new(),
                    pending_consents: Vec::new(),
                },
            );
        }
        let mut active_stream: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        let mut seq = 1u64;

        let verify = |app: &NativeApp, active: usize, busy: &Vec<bool>, compact: &Vec<bool>, queued: &Vec<Vec<String>>, active_stream: &std::collections::HashMap<String, String>, ctxs: &str| {
            assert!(app.rpc.is_some(), "{ctxs}: an active sidecar is always attached");
            assert_eq!(app.rpc.as_ref().unwrap().pid, pids[active], "{ctxs}: active pid");
            assert_eq!(app.state.session_id.as_deref(), Some(sids[active].as_str()), "{ctxs}: active session id");
            assert_eq!(app.state.busy, busy[active], "{ctxs}: active busy state");
            assert_eq!(app.queued_prompts.iter().map(|p| p.text.clone()).collect::<Vec<_>>(), queued[active], "{ctxs}: active queued prompts");
            assert_eq!(app.pending_compact, compact[active], "{ctxs}: active pending_compact");
            assert!(!app.expecting_exit, "{ctxs}: switching never requests a sidecar shutdown");
            for i in 0..sids.len() {
                if i == active {
                    assert!(!app.background.contains_key(&sids[i]), "{ctxs}: active session is not also in background");
                    assert!(!app.background_busy(&sids[i]), "{ctxs}: active session is not reported as background-busy");
                    continue;
                }
                let bg = app.background.get(&sids[i]).unwrap_or_else(|| panic!("{ctxs}: background session {} missing", sids[i]));
                assert_eq!(bg.handle.pid, pids[i], "{ctxs}: background pid for {}", sids[i]);
                assert_eq!(bg.session_id.as_deref(), Some(sids[i].as_str()), "{ctxs}: background session id for {}", sids[i]);
                assert_eq!(bg.busy, busy[i], "{ctxs}: background busy for {}", sids[i]);
                assert_eq!(bg.queued_prompts.iter().map(|p| p.text.clone()).collect::<Vec<_>>(), queued[i], "{ctxs}: background queue for {}", sids[i]);
                assert_eq!(bg.pending_compact, compact[i], "{ctxs}: background pending_compact for {}", sids[i]);
                assert_eq!(app.background_busy(&sids[i]), busy[i], "{ctxs}: background_busy({})", sids[i]);
            }
            assert_eq!(app.background.len() + 1, sids.len(), "{ctxs}: exactly one live sidecar per session");
            assert_eq!(app.background.len() + app.rpc.is_some() as usize, sids.len(), "{ctxs}: live sidecars == chats");
            for (k, v) in active_stream {
                assert_eq!(app.state.stream.get(k).map(|s| s.text.as_str()), Some(v.as_str()), "{ctxs}: active stream buffer {k}");
            }
            assert_eq!(app.state.stream.len(), active_stream.len(), "{ctxs}: no background stream leaked into the active chat");
        };

        verify(&app, active, &busy, &compact, &queued, &active_stream, "initial");

        for (step, (code, target_raw, salt)) in ops.iter().enumerate() {
            let ctxs = format!("step {step} code {code}");
            match code {
                0 | 1 => {
                    let target = target_raw % session_count;
                    let old = active;
                    let was_busy = busy[old] || app.awaiting_turn_start;
                    app.start_session(Some(sids[target].clone()), &ctx);
                    if target != old {
                        busy[old] = was_busy;
                        active = target;
                        active_stream.clear();
                        assert!(app.connecting, "{ctxs}: promoting a background chat starts hydration");
                        assert!(app.rpc.as_ref().unwrap().stdin.is_none(), "{ctxs}: detach never closes or replaces the retained handle");
                    }
                    verify(&app, active, &busy, &compact, &queued, &active_stream, &ctxs);
                }
                2 => {
                    let owner = target_raw % session_count;
                    let pid = pids[owner];
                    let item_id = format!("item_{step}");
                    app.handle_msg(UiMsg::RpcRecord { pid, record: json!({"type": "stream_delta", "item_id": item_id, "kind": "text", "delta": salt}) }, &ctx);
                    if owner == active {
                        active_stream.entry(item_id).and_modify(|s| s.push_str(salt)).or_insert_with(|| salt.clone());
                    }
                    verify(&app, active, &busy, &compact, &queued, &active_stream, &ctxs);
                }
                3 | 4 => {
                    let owner = target_raw % session_count;
                    let pid = pids[owner];
                    let sid = sids[owner].clone();
                    let started = seq % 2 == 1;
                    seq += 1;
                    let (etype, data) = if started { ("turn/started", json!({"input": "x"})) } else { ("turn/ended", json!({"outcome": "finished"})) };
                    app.handle_msg(
                        UiMsg::RpcRecord { pid, record: json!({"type": "event", "event": {"seq": seq, "ts": "2026-01-01T00:00:00Z", "session_id": sid, "type": etype, "data": data}}) },
                        &ctx,
                    );
                    if started {
                        busy[owner] = true;
                        if owner == active {
                            active_stream.clear();
                        }
                    } else {
                        busy[owner] = false;
                        if owner == active {
                            // Active turn end clears the live stream; with no writable stdin the
                            // queued prompts and deferred compaction are never dropped.
                            active_stream.clear();
                            assert_eq!(app.queued_prompts.iter().map(|p| p.text.clone()).collect::<Vec<_>>(), queued[active].clone());
                            assert_eq!(app.pending_compact, compact[active]);
                        }
                    }
                    verify(&app, active, &busy, &compact, &queued, &active_stream, &ctxs);
                }
                _ => {}
            }
        }
    }
}
