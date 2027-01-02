//! Full-screen ratatui terminal UI for `te tui` (interactive TTY only).
//!
//! The line-oriented implementation in `run::tui` remains the fallback for
//! piped stdin / non-TTY environments (`TEA_TUI_PLAIN=1` forces it).
//!
//! Architecture:
//! - `TuiState` is a pure state machine: `on_key` / `on_ui_msg` mutate state and
//!   return a `TuiAction` for the event loop; `render(&self, &mut Frame)` draws
//!   it. All of it is unit-tested with ratatui's `TestBackend`.
//! - `run()` builds the same engine as the line-mode TUI, runs each turn in a
//!   spawned task and communicates through an unbounded `UiMsg` channel
//!   (`Delta` from the Runner's delta hook, `Approval` from the approver +
//!   oneshot reply, `TurnDone` with stats from the event log).
//! - A dedicated thread reads crossterm key events and forwards them to the
//!   async select loop; terminal size is re-queried on every draw.

use crate::config::AppConfig;
use crate::run::{
    apply_effective_settings, attach_mcp, hook_specs, parse_policy_mode, register_new_session, register_subagent, resolve_session_path, role_models,
    shutdown_mcp, subagent_config, verifier_model, FileGrantSink, TuiArgs,
};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};
use ratatui::{Frame, Terminal};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tea_core::{ApprovalDecision, ApprovalHandler, ApprovalRequest, Budget, RunConfig, RunOutcome, Runner};
use tea_protocol::EventLog;
use tea_tools::tool::ToolCtx;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

const SPINNER: [&str; 8] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧"];

pub enum UiMsg {
    Delta(String),
    Approval { req: ApprovalRequest, reply: oneshot::Sender<ApprovalDecision> },
    TurnDone { outcome: RunOutcome, stats: TurnStats },
}

#[derive(Debug, Clone, Default)]
pub struct TurnStats {
    pub steps: u64,
    pub tools: Vec<(String, u64)>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub events_total: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TuiAction {
    None,
    Submit(String),
    Cancel,
    Quit,
}

struct PendingApproval {
    req: ApprovalRequest,
    reply: Option<oneshot::Sender<ApprovalDecision>>,
    selected: usize,
    feedback: String,
    edit_feedback: bool,
}

enum Entry {
    User(String),
    Assistant(String),
    System(String),
    Status { text: String, ok: bool },
}

pub struct TuiState {
    provider: String,
    model: String,
    policy_mode: String,
    session_id: String,
    events_path: String,
    cwd: String,
    entries: Vec<Entry>,
    stream: String,
    input: String,
    cursor: usize,
    history: Vec<String>,
    history_idx: Option<usize>,
    draft: String,
    /// Visual lines scrolled up from the bottom (0 = follow output).
    scroll_back: usize,
    pub busy: bool,
    cancel_requested: bool,
    spin: usize,
    approval: Option<PendingApproval>,
    should_quit: bool,
    events_total: usize,
    usage: TurnStats,
    turns: u32,
}

impl TuiState {
    pub fn new(
        provider: impl Into<String>,
        model: impl Into<String>,
        policy_mode: impl Into<String>,
        session_id: impl Into<String>,
        events_path: impl Into<String>,
        cwd: impl Into<String>,
        events_total: usize,
    ) -> Self {
        let provider = provider.into();
        let model = model.into();
        let policy_mode = policy_mode.into();
        let mut st = Self {
            provider,
            model,
            policy_mode,
            session_id: session_id.into(),
            events_path: events_path.into(),
            cwd: cwd.into(),
            entries: Vec::new(),
            stream: String::new(),
            input: String::new(),
            cursor: 0,
            history: Vec::new(),
            history_idx: None,
            draft: String::new(),
            scroll_back: 0,
            busy: false,
            cancel_requested: false,
            spin: 0,
            approval: None,
            should_quit: false,
            events_total,
            usage: TurnStats::default(),
            turns: 0,
        };
        st.push_system(format!("Tea TUI · provider {} · model {} · policy {}", st.provider, st.model, st.policy_mode));
        st.push_system("Type a task and press Enter. /help for commands · PgUp/PgDn scroll · Esc cancel turn · Ctrl+C quit".to_string());
        st
    }

    fn push_system(&mut self, text: impl Into<String>) {
        self.entries.push(Entry::System(text.into()));
    }

    fn byte_idx(&self, char_idx: usize) -> usize {
        self.input.char_indices().nth(char_idx).map(|(b, _)| b).unwrap_or(self.input.len())
    }

    fn cursor_char(&self) -> usize {
        self.input.chars().count().min(self.cursor)
    }

    fn insert_char(&mut self, c: char) {
        let b = self.byte_idx(self.cursor);
        self.input.insert(b, c);
        self.cursor += 1;
    }

    fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let end = self.byte_idx(self.cursor);
        let start = self.byte_idx(self.cursor - 1);
        self.input.replace_range(start..end, "");
        self.cursor -= 1;
    }

    fn delete(&mut self) {
        let n = self.input.chars().count();
        if self.cursor >= n {
            return;
        }
        let start = self.byte_idx(self.cursor);
        let end = self.byte_idx(self.cursor + 1);
        self.input.replace_range(start..end, "");
    }

    fn delete_word(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let chars: Vec<char> = self.input.chars().collect();
        let mut i = self.cursor;
        while i > 0 && chars[i - 1].is_whitespace() {
            i -= 1;
        }
        while i > 0 && !chars[i - 1].is_whitespace() {
            i -= 1;
        }
        let start = self.byte_idx(i);
        let end = self.byte_idx(self.cursor);
        self.input.replace_range(start..end, "");
        self.cursor = i;
    }

    fn set_input(&mut self, s: String) {
        self.input = s;
        self.cursor = self.input.chars().count();
    }

    fn history_up(&mut self) {
        if self.history.is_empty() {
            return;
        }
        let next = match self.history_idx {
            None => {
                self.draft = self.input.clone();
                self.history.len() - 1
            }
            Some(i) if i > 0 => i - 1,
            Some(i) => i,
        };
        self.history_idx = Some(next);
        let s = self.history[next].clone();
        self.set_input(s);
    }

    fn history_down(&mut self) {
        let Some(i) = self.history_idx else { return };
        if i + 1 < self.history.len() {
            self.history_idx = Some(i + 1);
            let s = self.history[i + 1].clone();
            self.set_input(s);
        } else {
            self.history_idx = None;
            let d = self.draft.clone();
            self.set_input(d);
        }
    }

    fn submit(&mut self, text: String) -> TuiAction {
        let text = text.trim().to_string();
        if text.is_empty() {
            return TuiAction::None;
        }
        if self.history.last().map(|s| s != &text).unwrap_or(true) {
            self.history.push(text.clone());
        }
        self.history_idx = None;
        self.draft.clear();
        if let Some(cmd) = text.strip_prefix('/') {
            let name = cmd.split_whitespace().next().unwrap_or("");
            let rest = cmd[name.len()..].trim();
            match name {
                "quit" | "exit" | "q" => {
                    if self.busy {
                        self.push_system("turn in progress — press Esc to cancel first".to_string());
                        TuiAction::None
                    } else {
                        self.should_quit = true;
                        TuiAction::Quit
                    }
                }
                "help" | "h" | "?" => {
                    self.push_system(
                        "commands:\n  /help      show this help\n  /status    session id, model, policy, usage, events path\n  /mode <m>  show policy mode (fixed at startup; use --policy-mode)\n  /clear     clear the transcript\n  /plugin    Claude /plugin & Codex /plugins marketplaces (/plugin marketplace add <source>, /plugin help; /plugins alias)\n  /quit      exit\nkeys: Enter submit · Up/Down history · PgUp/PgDn scroll · End follow · Esc cancel turn · Ctrl+C quit\napproval: o=once · s=session · a=always · d=deny · i=type deny feedback · ←/→ select · Enter confirm",
                    );
                    TuiAction::None
                }
                "status" => {
                    let msg = format!(
                        "session: {}\nprovider: {}  model: {}\npolicy mode: {}  cwd: {}\nturns: {}  steps: {}  tokens in={} out={} cache_read={}\nevents: {}  path: {}",
                        self.session_id,
                        self.provider,
                        self.model,
                        self.policy_mode,
                        self.cwd,
                        self.turns,
                        self.usage.steps,
                        self.usage.input_tokens,
                        self.usage.output_tokens,
                        self.usage.cache_read_tokens,
                        self.events_total,
                        self.events_path
                    );
                    self.push_system(msg);
                    TuiAction::None
                }
                "mode" => {
                    self.push_system(format!("policy mode is fixed for this session ({}); restart with --policy-mode to change it", self.policy_mode,));
                    TuiAction::None
                }
                "clear" => {
                    if self.busy {
                        self.push_system("cannot clear while a turn is running".to_string());
                    } else {
                        self.entries.clear();
                        self.stream.clear();
                        self.scroll_back = 0;
                    }
                    TuiAction::None
                }
                "plugin" | "plugins" => {
                    let out = crate::plugin_cli::run_plugin_command(
                        std::path::Path::new(&self.cwd),
                        &tea_workspace::config_dir(),
                        tea_workspace::home_dir().as_deref(),
                        rest,
                    );
                    self.push_system(out);
                    TuiAction::None
                }
                other => {
                    self.push_system(format!("unknown command `/{other}` — /help lists commands"));
                    TuiAction::None
                }
            }
        } else {
            self.entries.push(Entry::User(text.clone()));
            self.busy = true;
            self.cancel_requested = false;
            self.stream.clear();
            self.scroll_back = 0;
            TuiAction::Submit(text)
        }
    }

    fn answer_approval(&mut self, selected: usize, feedback: Option<String>) {
        let Some(pending) = self.approval.take() else { return };
        let dec = match selected {
            0 => ApprovalDecision::AllowOnce,
            1 => pending.req.granted_by(ApprovalDecision::AllowSession),
            2 => pending.req.granted_by(ApprovalDecision::AllowAlways),
            _ => {
                let fb = feedback.unwrap_or_default();
                let fb = fb.trim();
                ApprovalDecision::Deny { feedback: if fb.is_empty() { None } else { Some(fb.to_string()) } }
            }
        };
        let label = dec.label().to_string();
        let tool = pending.req.tool.clone();
        if let Some(tx) = pending.reply {
            let _ = tx.send(dec);
        }
        self.push_system(format!("approval answered: {label} ({tool})"));
    }

    fn approval_key(&mut self, key: KeyEvent) -> TuiAction {
        let Some(p) = self.approval.as_mut() else { return TuiAction::None };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if p.edit_feedback {
            match key.code {
                KeyCode::Enter => {
                    let fb = p.feedback.clone();
                    self.answer_approval(3, Some(fb));
                }
                KeyCode::Esc => {
                    if let Some(p) = self.approval.as_mut() {
                        p.edit_feedback = false;
                    }
                }
                KeyCode::Backspace => {
                    p.feedback.pop();
                }
                KeyCode::Char(c) if !ctrl => p.feedback.push(c),
                _ => {}
            }
            return TuiAction::None;
        }
        match key.code {
            KeyCode::Left | KeyCode::Up | KeyCode::BackTab => {
                p.selected = (p.selected + 3) % 4;
            }
            KeyCode::Right | KeyCode::Down | KeyCode::Tab => {
                p.selected = (p.selected + 1) % 4;
            }
            KeyCode::Char('o') | KeyCode::Char('O') => self.answer_approval(0, None),
            KeyCode::Char('s') | KeyCode::Char('S') => self.answer_approval(1, None),
            KeyCode::Char('a') | KeyCode::Char('A') => self.answer_approval(2, None),
            KeyCode::Char('d') | KeyCode::Char('D') => {
                let fb = self.approval.as_ref().map(|p| p.feedback.clone()).unwrap_or_default();
                self.answer_approval(3, Some(fb));
            }
            KeyCode::Char('i') | KeyCode::Char('I') | KeyCode::F(2) => {
                if let Some(p) = self.approval.as_mut() {
                    p.edit_feedback = true;
                }
            }
            KeyCode::Enter => {
                let selected = self.approval.as_ref().map(|p| p.selected).unwrap_or(0);
                let fb = self.approval.as_ref().map(|p| p.feedback.clone()).unwrap_or_default();
                self.answer_approval(selected, Some(fb));
            }
            _ => {}
        }
        TuiAction::None
    }

    /// Handle one key press. Returns an action for the event loop (submit a
    /// task, cancel the running turn, quit, or nothing).
    pub fn on_key(&mut self, key: KeyEvent) -> TuiAction {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if key.kind == KeyEventKind::Release {
            return TuiAction::None;
        }
        // Global keys first.
        if ctrl && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('C')) {
            if self.busy {
                self.cancel_requested = true;
                return TuiAction::Cancel;
            }
            self.should_quit = true;
            return TuiAction::Quit;
        }
        if ctrl && matches!(key.code, KeyCode::Char('q') | KeyCode::Char('Q')) {
            if self.busy {
                self.cancel_requested = true;
                return TuiAction::Cancel;
            }
            self.should_quit = true;
            return TuiAction::Quit;
        }
        if self.approval.is_some() {
            return self.approval_key(key);
        }
        if self.should_quit {
            return TuiAction::None;
        }
        match key.code {
            KeyCode::Esc => {
                if self.busy {
                    self.cancel_requested = true;
                    return TuiAction::Cancel;
                }
                self.input.clear();
                self.cursor = 0;
                self.history_idx = None;
                return TuiAction::None;
            }
            KeyCode::PageUp => {
                self.scroll_back = self.scroll_back.saturating_add(10);
                return TuiAction::None;
            }
            KeyCode::PageDown => {
                self.scroll_back = self.scroll_back.saturating_sub(10);
                return TuiAction::None;
            }
            KeyCode::End => {
                self.scroll_back = 0;
                if !self.busy {
                    self.cursor = self.input.chars().count();
                }
                return TuiAction::None;
            }
            _ => {}
        }
        if self.busy {
            return TuiAction::None;
        }
        match key.code {
            KeyCode::Enter => {
                let text = self.input.clone();
                self.input.clear();
                self.cursor = 0;
                self.history_idx = None;
                return self.submit(text);
            }
            KeyCode::Char(c) if !ctrl && !alt => {
                self.insert_char(c);
                self.history_idx = None;
            }
            KeyCode::Backspace => self.backspace(),
            KeyCode::Delete => self.delete(),
            KeyCode::Left => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Right => {
                let n = self.input.chars().count();
                if self.cursor < n {
                    self.cursor += 1;
                }
            }
            KeyCode::Home => self.cursor = 0,
            KeyCode::Up => self.history_up(),
            KeyCode::Down => self.history_down(),
            KeyCode::Char('u') if ctrl => {
                self.input.clear();
                self.cursor = 0;
            }
            KeyCode::Char('w') if ctrl => self.delete_word(),
            KeyCode::Char('a') if ctrl => self.cursor = 0,
            KeyCode::Char('e') if ctrl => self.cursor = self.input.chars().count(),
            _ => {}
        }
        TuiAction::None
    }

    pub fn on_ui_msg(&mut self, msg: UiMsg) {
        match msg {
            UiMsg::Delta(d) => {
                self.stream.push_str(&d);
            }
            UiMsg::Approval { req, reply } => {
                self.approval = Some(PendingApproval { req, reply: Some(reply), selected: 0, feedback: String::new(), edit_feedback: false });
            }
            UiMsg::TurnDone { outcome, stats } => {
                if !self.stream.is_empty() {
                    let s = std::mem::take(&mut self.stream);
                    self.entries.push(Entry::Assistant(s));
                }
                self.turns += 1;
                self.usage.steps += stats.steps;
                self.usage.input_tokens += stats.input_tokens;
                self.usage.output_tokens += stats.output_tokens;
                self.usage.cache_read_tokens += stats.cache_read_tokens;
                self.events_total = stats.events_total;
                let label = match &outcome {
                    RunOutcome::Finished { .. } => "finished",
                    RunOutcome::MaxSteps { .. } => "max_steps",
                    RunOutcome::Cancelled => "cancelled",
                    RunOutcome::Error { .. } => "error",
                };
                let tools = if stats.tools.is_empty() {
                    String::new()
                } else {
                    let mut t = stats.tools.clone();
                    t.sort();
                    format!(" · tools={}", t.iter().map(|(n, c)| format!("{n}×{c}")).collect::<Vec<_>>().join(","))
                };
                let ok = matches!(&outcome, RunOutcome::Finished { .. });
                self.entries.push(Entry::Status {
                    text: format!(
                        "[{label} · steps={}{} · tokens in={} out={} cache_read={}]",
                        stats.steps, tools, stats.input_tokens, stats.output_tokens, stats.cache_read_tokens
                    ),
                    ok,
                });
                if let RunOutcome::Error { message } = &outcome {
                    self.push_system(format!("error: {message}"));
                }
                if self.cancel_requested && matches!(outcome, RunOutcome::Cancelled) {
                    self.push_system("turn cancelled".to_string());
                }
                self.busy = false;
                self.cancel_requested = false;
                // A stale approval should not survive a finished turn.
                self.approval = None;
            }
        }
    }

    fn transcript_lines(&self, width: usize) -> Vec<Line<'static>> {
        let w = width.max(1);
        let mut lines: Vec<Line<'static>> = Vec::new();
        let push_blank = |lines: &mut Vec<Line<'static>>| {
            if !lines.is_empty() {
                lines.push(Line::from(""));
            }
        };
        let user_style = Style::default().fg(Color::Cyan).add_modifier(Modifier::BOLD);
        let sys_style = Style::default().fg(Color::DarkGray);
        let status_ok = Style::default().fg(Color::Green);
        let status_bad = Style::default().fg(Color::Yellow);
        for entry in &self.entries {
            push_blank(&mut lines);
            match entry {
                Entry::User(text) => {
                    for (i, l) in text.split('\n').enumerate() {
                        if i == 0 {
                            lines.push(Line::from(vec![Span::styled("› ", user_style), Span::styled(l.to_string(), user_style)]));
                        } else {
                            lines.push(Line::from(format!("  {l}")));
                        }
                    }
                }
                Entry::Assistant(text) => {
                    for l in text.split('\n') {
                        lines.push(Line::from(l.to_string()));
                    }
                }
                Entry::System(text) => {
                    for l in text.split('\n') {
                        lines.push(Line::from(Span::styled(format!("· {l}"), sys_style)));
                    }
                }
                Entry::Status { text, ok } => {
                    lines.push(Line::from(Span::styled(text.clone(), if *ok { status_ok } else { status_bad })));
                }
            }
        }
        if self.busy {
            push_blank(&mut lines);
            if self.stream.is_empty() {
                let frame = SPINNER[self.spin % SPINNER.len()];
                let label = if self.cancel_requested { "cancelling…" } else { "thinking…" };
                lines.push(Line::from(Span::styled(format!("{frame} {label}"), Style::default().fg(Color::DarkGray))));
            } else {
                let parts: Vec<&str> = self.stream.split('\n').collect();
                let last = parts.len().saturating_sub(1);
                for (i, l) in parts.iter().enumerate() {
                    if i == last {
                        lines.push(Line::from(format!("{l}▌")));
                    } else {
                        lines.push(Line::from(l.to_string()));
                    }
                }
            }
        }
        let _ = w;
        lines
    }

    fn visual_line_count(lines: &[Line<'static>], width: usize) -> usize {
        let w = width.max(1);
        let mut total = 0usize;
        for line in lines {
            let chars: usize = line.spans.iter().map(|s| s.content.chars().count()).sum();
            total += chars.max(1).div_ceil(w);
        }
        total.max(1)
    }

    fn approval_lines(&self, width: usize) -> Vec<Line<'static>> {
        let Some(p) = &self.approval else { return Vec::new() };
        let inner = width.saturating_sub(4).max(10);
        let wrap = |s: &str| -> Vec<String> {
            let mut out = Vec::new();
            for para in s.split('\n') {
                let chars: Vec<char> = para.chars().collect();
                if chars.is_empty() {
                    out.push(String::new());
                    continue;
                }
                for chunk in chars.chunks(inner) {
                    out.push(chunk.iter().collect());
                }
            }
            out
        };
        let mut lines: Vec<Line<'static>> = Vec::new();
        lines.push(Line::from(vec![
            Span::styled("tool: ", Style::default().fg(Color::DarkGray)),
            Span::raw(format!("{}  ", p.req.tool)),
            Span::styled("action: ", Style::default().fg(Color::DarkGray)),
            Span::raw(format!("{}  ", p.req.action)),
            Span::styled("resource: ", Style::default().fg(Color::DarkGray)),
            Span::raw(p.req.resource.clone()),
        ]));
        if !p.req.reason.is_empty() {
            for l in wrap(&format!("reason: {}", p.req.reason)) {
                lines.push(Line::from(l));
            }
        }
        let preview: String = p.req.preview.chars().take(240).collect();
        if !preview.trim().is_empty() {
            for l in wrap(&format!("preview: {preview}")) {
                lines.push(Line::from(l));
            }
        }
        let limit = match (p.req.rememberable, p.req.persistable) {
            (false, _) => Some("(non-rememberable: s/a act as allow once and nothing is persisted)"),
            (true, false) => Some("(runs repository code: a lasts for this session only and nothing is persisted)"),
            _ => None,
        };
        if let Some(limit) = limit {
            lines.push(Line::from(Span::styled(limit, Style::default().fg(Color::Yellow))));
        }
        lines.push(Line::from(""));
        if p.edit_feedback {
            lines.push(Line::from(vec![Span::styled("deny feedback: ", Style::default().fg(Color::Yellow)), Span::raw(format!("{}█", p.feedback))]));
            lines.push(Line::from(Span::styled("Enter = deny with feedback · Esc = back to choices", Style::default().fg(Color::DarkGray))));
        } else {
            let opts = [("o", "allow once", 0usize), ("s", "allow for session", 1usize), ("a", "always allow", 2usize), ("d", "deny", 3usize)];
            let mut spans: Vec<Span<'static>> = Vec::new();
            for (key, label, idx) in opts {
                let selected = p.selected == idx;
                let mut st = Style::default();
                if selected {
                    st = st.bg(Color::Blue).fg(Color::White).add_modifier(Modifier::BOLD);
                }
                if (idx == 1 && !p.req.rememberable) || (idx == 2 && limit.is_some()) {
                    st = st.add_modifier(Modifier::DIM);
                }
                spans.push(Span::styled(format!(" [{key}] {label} "), st));
                spans.push(Span::raw(" "));
            }
            lines.push(Line::from(spans));
            if !p.feedback.is_empty() {
                lines.push(Line::from(Span::styled(format!("deny feedback: {}", p.feedback), Style::default().fg(Color::Yellow))));
            }
            lines.push(Line::from(Span::styled("o/s/a/d direct · ←/→ select · Enter confirm · i type deny feedback", Style::default().fg(Color::DarkGray))));
        }
        lines
    }

    pub fn render(&self, frame: &mut Frame) {
        let area = frame.area();
        let chunks = Layout::vertical([Constraint::Min(3), Constraint::Length(3), Constraint::Length(1)]).split(area);
        let main = chunks[0];
        let input_area = chunks[1];
        let status_area = chunks[2];

        // Transcript.
        let lines = self.transcript_lines(main.width as usize);
        let total = Self::visual_line_count(&lines, main.width as usize);
        let viewport = main.height as usize;
        let max_scroll = total.saturating_sub(viewport);
        let scroll = max_scroll.saturating_sub(self.scroll_back.min(max_scroll));
        let para = Paragraph::new(Text::from(lines)).wrap(Wrap { trim: false }).scroll((scroll.min(u16::MAX as usize) as u16, 0));
        frame.render_widget(para, main);

        // Input box.
        let busy = self.busy;
        let input_border = if busy { Style::default().fg(Color::DarkGray) } else { Style::default().fg(Color::Cyan) };
        let input_title = if busy { " Working " } else { " Input " };
        let input_block = Block::default().borders(Borders::ALL).border_style(input_border).title(Span::styled(input_title, input_border));
        if busy {
            let msg =
                if self.cancel_requested { "cancelling… (waiting for the turn to stop)" } else { "running… Esc cancels the turn · PgUp/PgDn scrolls" };
            frame.render_widget(Paragraph::new(Span::styled(msg, Style::default().fg(Color::DarkGray))).block(input_block), input_area);
        } else {
            let spans = vec![Span::styled("› ", Style::default().fg(Color::Cyan)), Span::raw(self.input.clone())];
            frame.render_widget(Paragraph::new(Line::from(spans)).block(input_block), input_area);
            // Place the terminal cursor after the typed text.
            let before: usize = self.input.chars().take(self.cursor_char()).map(|c| if c == '\t' { 4 } else { 1 }).sum();
            let max_x = input_area.x + input_area.width.saturating_sub(2);
            let x = (input_area.x + 3 + before as u16).min(max_x);
            let y = input_area.y + 1;
            frame.set_cursor_position((x, y));
        }

        // Status bar.
        let prompt_tokens = self.usage.input_tokens.saturating_add(self.usage.cache_read_tokens);
        let hit = 100u64.saturating_mul(self.usage.cache_read_tokens).checked_div(prompt_tokens).unwrap_or(0);
        let phase = if busy {
            format!("{} {}", SPINNER[self.spin % SPINNER.len()], if self.cancel_requested { "cancelling" } else { "working" })
        } else {
            "ready".to_string()
        };
        let short_sid: String = self.session_id.chars().take(12).collect();
        let left = format!(" {}/{} · {} · {} · {} ", self.provider, self.model, self.policy_mode, short_sid, phase);
        let right = format!("in {} · out {} · cache {}% · {} ev · PgUp/PgDn ", self.usage.input_tokens, self.usage.output_tokens, hit, self.events_total);
        let width = status_area.width as usize;
        let pad = width.saturating_sub(left.chars().count() + right.chars().count());
        let status = format!("{left}{}{right}", " ".repeat(pad));
        frame.render_widget(Paragraph::new(Span::styled(status, Style::default().bg(Color::DarkGray).fg(Color::White))), status_area);

        // Approval modal overlay.
        if self.approval.is_some() {
            let w = area.width.saturating_sub(4).clamp(30, 84);
            let modal_lines = self.approval_lines(w as usize);
            let inner_w = w.saturating_sub(2) as usize;
            let h = ((Self::visual_line_count(&modal_lines, inner_w) as u16) + 2).min(area.height);
            let modal = Rect { x: area.x + (area.width.saturating_sub(w)) / 2, y: area.y + (area.height.saturating_sub(h)) / 2, width: w, height: h };
            frame.render_widget(Clear, modal);
            let block = Block::default()
                .borders(Borders::ALL)
                .border_style(Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD))
                .title(Span::styled(" approval required ", Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD)));
            let p = Paragraph::new(Text::from(modal_lines)).block(block).wrap(Wrap { trim: false });
            frame.render_widget(p, modal);
        }
    }
}

/// Approval handler that forwards requests to the TUI and awaits the answer.
struct UiApprover {
    tx: mpsc::UnboundedSender<UiMsg>,
}

#[async_trait::async_trait]
impl ApprovalHandler for UiApprover {
    async fn approve(&self, req: ApprovalRequest) -> ApprovalDecision {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self.tx.send(UiMsg::Approval { req, reply: reply_tx }).is_err() {
            return ApprovalDecision::Deny { feedback: Some("UI closed (fail-closed)".into()) };
        }
        match reply_rx.await {
            Ok(dec) => dec,
            Err(_) => ApprovalDecision::Deny { feedback: Some("approval channel closed (fail-closed)".into()) },
        }
    }
}

fn compute_stats(log: &Arc<Mutex<EventLog>>, before_len: usize) -> TurnStats {
    let l = log.lock().unwrap();
    let all = l.events();
    let start = before_len.min(all.len());
    let mut stats = TurnStats::default();
    for e in &all[start..] {
        match e.kind.as_str() {
            "step/started" => stats.steps += 1,
            "tool/call" => {
                let name = e.data["name"].as_str().unwrap_or("?").to_string();
                match stats.tools.iter_mut().find(|(n, _)| *n == name) {
                    Some((_, c)) => *c += 1,
                    None => stats.tools.push((name, 1)),
                }
            }
            "usage/reported" => {
                stats.input_tokens += e.data["input_tokens"].as_u64().unwrap_or(0);
                stats.output_tokens += e.data["output_tokens"].as_u64().unwrap_or(0);
                stats.cache_read_tokens += e.data["cache_read_tokens"].as_u64().unwrap_or(0);
            }
            _ => {}
        }
    }
    stats.events_total = all.len();
    stats
}

async fn event_loop(
    terminal: &mut Terminal<ratatui::backend::CrosstermBackend<std::io::Stdout>>,
    state: &mut TuiState,
    to_ui: mpsc::UnboundedSender<UiMsg>,
    mut ui_rx: mpsc::UnboundedReceiver<UiMsg>,
    mut key_rx: mpsc::UnboundedReceiver<KeyEvent>,
    first_turn: &mut bool,
    log: &Arc<Mutex<EventLog>>,
    runner: &Arc<Runner>,
    run_cfg: &RunConfig,
) -> anyhow::Result<()> {
    let mut cancel: Option<CancellationToken> = None;
    let mut ticker = tokio::time::interval(Duration::from_millis(120));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            biased;
            key = key_rx.recv() => {
                let Some(key) = key else { break };
                let action = state.on_key(key);
                match action {
                    TuiAction::None => {}
                    TuiAction::Quit => break,
                    TuiAction::Cancel => {
                        if let Some(tok) = &cancel {
                            tok.cancel();
                        }
                    }
                    TuiAction::Submit(text) => {
                        let history = if *first_turn {
                            None
                        } else {
                            let l = log.lock().unwrap();
                            Some(tea_session::resume_state(l.events()).messages)
                        };
                        let tok = CancellationToken::new();
                        cancel = Some(tok.clone());
                        let runner2 = runner.clone();
                        let log2 = log.clone();
                        let tx2 = to_ui.clone();
                        let cfg2 = run_cfg.clone();
                        let before_len = log.lock().unwrap().len();
                        tokio::spawn(async move {
                            let outcome = match history {
                                Some(h) => runner2.resume_turn(h, &text, &cfg2, tok).await,
                                None => runner2.run_turn(&text, &cfg2, tok).await,
                            };
                            let stats = compute_stats(&log2, before_len);
                            let _ = tx2.send(UiMsg::TurnDone { outcome, stats });
                        });
                    }
                }
            }
            msg = ui_rx.recv() => {
                let Some(msg) = msg else { break };
                let done = matches!(msg, UiMsg::TurnDone { .. });
                state.on_ui_msg(msg);
                if done {
                    *first_turn = false;
                    cancel = None;
                }
            }
            _ = ticker.tick() => {
                if state.busy {
                    state.spin = state.spin.wrapping_add(1);
                }
            }
        }
        terminal.draw(|f| state.render(f))?;
        if state.should_quit {
            break;
        }
    }
    Ok(())
}

/// Run the full-screen TUI (requires an interactive TTY on stdin/stdout).
pub async fn run(args: TuiArgs) -> anyhow::Result<i32> {
    let cwd = match args.cwd.clone() {
        Some(c) => c,
        None => std::env::current_dir()?,
    };
    let eff = tea_config::load_effective(&cwd);
    let provider_arg = args.provider.clone().or_else(|| eff.config.provider.clone()).unwrap_or_else(|| "mock".to_string());
    let model_arg = args.model.clone().or_else(|| eff.config.model.clone());
    let cfg = AppConfig::resolve(provider_arg, model_arg, args.base_url.clone(), None, None);
    let provider = cfg.build_provider()?;
    let policy_mode = parse_policy_mode(args.policy_mode.clone().or_else(|| eff.config.policy_mode.clone()).as_deref())?;
    let config_dir = tea_config::default_config_dir();
    let rules = crate::run::build_policy_rules(&cwd, &config_dir, &eff);
    let policy = Arc::new(tea_policy::PolicyEngine::new(&cwd, policy_mode, rules));
    let session_id = format!("ses_{}", uuid::Uuid::new_v4().simple());
    let events_path = tea_workspace::sessions::new_session_events_path(&cwd, &session_id);
    let (log, has_history) = match &args.resume {
        Some(session) => {
            let path = resolve_session_path(&cwd, session)?;
            let mut log = EventLog::replay(&path)?;
            let orphans = log.mark_orphans_unknown();
            log.emit(
                "session/resumed",
                serde_json::json!({"cwd": cwd.display().to_string(), "model": cfg.model, "provider": cfg.provider, "transport": "tui", "recovered_orphan_calls": orphans}),
            );
            (log, true)
        }
        None => {
            let mut log = EventLog::with_file(&session_id, &events_path)?;
            log.emit(
                "session/created",
                serde_json::json!({"cwd": cwd.display().to_string(), "model": cfg.model, "provider": cfg.provider, "transport": "tui", "trusted": eff.trusted}),
            );
            register_new_session(&cwd, &session_id, &events_path, None);
            (log, false)
        }
    };
    let log = Arc::new(Mutex::new(log));
    let artifacts = cwd.join(".tea/artifacts");
    let mut registry = tea_tools::default_registry(&artifacts);
    let mcp_sessions = attach_mcp(&mut registry, &eff).await;
    let sub_model = eff.config.subagent_model.clone().unwrap_or_else(|| cfg.model.clone());
    if let Some(sa) = subagent_config(&eff) {
        register_subagent(&mut registry, provider.clone(), &policy, &sub_model, sa);
    }
    let registry = Arc::new(registry);
    let mut ctx = ToolCtx::new(&cwd, &artifacts);
    ctx.verify_commands = eff.verify_commands();
    let (to_ui, ui_rx) = mpsc::unbounded_channel::<UiMsg>();
    let delta_tx = to_ui.clone();
    let provider_for_verifier = provider.clone();
    let layout = Arc::new(tea_layout::resolve_for(&cwd));
    let mut runner = Runner::new(provider, registry, log.clone(), ctx)
        .with_policy(policy)
        .with_layout(layout.clone())
        .with_approver(Arc::new(UiApprover { tx: to_ui.clone() }))
        .with_delta_hook(Arc::new(move |_step, kind, delta| {
            if kind == "text" {
                let _ = delta_tx.send(UiMsg::Delta(delta.to_string()));
            }
        }))
        .with_grant_sink(Arc::new(FileGrantSink { config_dir: config_dir.clone(), workspace: cwd.clone(), ttl_days: eff.config.approval_grant_ttl_days }));
    let trace_target = log.lock().ok().and_then(|l| tea_core::trace::TraceTarget::from_event_log(&l));
    if let Some(vm) = verifier_model(&eff, &cfg.model) {
        let mut verifier = tea_core::ProviderVerifier::new(provider_for_verifier, vm);
        if let Some(target) = trace_target.clone() {
            verifier = verifier.with_trace(target);
        }
        runner = runner.with_verifier(Arc::new(verifier));
    }
    let hooks = hook_specs(&eff);
    if !hooks.is_empty() {
        runner = runner.with_hooks(Arc::new(tea_core::CommandHookRunner { hooks, workspace: cwd.clone() }));
    }
    let mut run_cfg = RunConfig {
        model: cfg.model.clone(),
        max_output_tokens: cfg.max_output_tokens,
        temperature: cfg.temperature,
        budget: Budget { max_steps: 0, max_tool_calls: 0 },
        context_window: args.context_window.or(eff.config.context_window),
        verify_gate: !(args.no_verify || eff.config.no_verify.unwrap_or(false)),
        no_progress_limit: 0,
        plan_first: !args.no_plan && eff.config.plan_first.unwrap_or(false),
        scope_allow: eff.config.scope_allow.clone(),
        role_models: role_models(&eff),
        compaction_llm: args.compact_llm || eff.config.compaction_llm.unwrap_or(false),
        reasoning_effort: None,
        step_timeout_ms: 300_000,
        compaction_threshold_ratio: 0.9,
        compaction_headroom_tokens: 32_768,
        compaction_summary_max_tokens: 2048,
        team_enabled: true,
        team_home: None,
        ptc: args.ptc,
        ptc_limits: Default::default(),
        layout_mode: crate::run::parse_layout_mode_arg(args.layout_mode.as_deref())?,
        trace_role: tea_core::trace::CallRole::Main,
        trace_target: None,
    };
    apply_effective_settings(&mut run_cfg, &eff);
    let runner = Arc::new(runner);
    let mut first_turn = !has_history;
    let (key_tx, key_rx) = mpsc::unbounded_channel::<KeyEvent>();
    std::thread::spawn(move || loop {
        match event::read() {
            Ok(Event::Key(k)) => {
                if k.kind != KeyEventKind::Release && key_tx.send(k).is_err() {
                    break;
                }
            }
            Ok(_) => {} // resize/mouse/focus: redrawn on next tick
            Err(_) => break,
        }
    });

    let mut state = TuiState::new(
        cfg.provider.clone(),
        cfg.model.clone(),
        format!("{policy_mode:?}").to_lowercase(),
        session_id.clone(),
        events_path.display().to_string(),
        cwd.display().to_string(),
        log.lock().unwrap().len(),
    );
    for w in eff.warnings.iter().chain(&layout.problem) {
        state.push_system(format!("config warning: {w}"));
    }
    if let Some(advice) = tea_tools::sandbox::advice() {
        state.push_system(format!("sandbox warning: {advice}"));
    }
    if has_history {
        state.push_system(format!("resumed session {} ({} events)", session_id, log.lock().unwrap().len()));
    }

    let mut terminal = ratatui::init();
    let res = event_loop(&mut terminal, &mut state, to_ui.clone(), ui_rx, key_rx, &mut first_turn, &log, &runner, &run_cfg).await;
    ratatui::restore();
    shutdown_mcp(&mcp_sessions).await;
    res?;
    Ok(0)
}

#[cfg(test)]
fn buffer_text(buf: &ratatui::buffer::Buffer) -> String {
    let area = buf.area;
    let mut out = String::new();
    for y in 0..area.height {
        for x in 0..area.width {
            let cell = &buf[(x, y)];
            out.push_str(cell.symbol());
        }
        out.push('\n');
    }
    out
}

#[cfg(test)]
fn render_text(state: &TuiState, w: u16, h: u16) -> String {
    let backend = ratatui::backend::TestBackend::new(w, h);
    let mut terminal = ratatui::Terminal::new(backend).unwrap();
    terminal.draw(|f| state.render(f)).unwrap();
    buffer_text(terminal.backend().buffer())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::KeyEvent;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    fn state() -> TuiState {
        TuiState::new("deepseek", "deepseek-flash", "workspace-write", "ses_test1234567890", "events.jsonl", "/tmp/ws", 8)
    }

    fn approval_req(rememberable: bool) -> ApprovalRequest {
        ApprovalRequest {
            call_id: "c1".into(),
            tool: "shell".into(),
            action: "shell.exec".into(),
            resource: "cargo test".into(),
            reason: "unrecognized command".into(),
            preview: "cargo test --all".into(),
            rememberable,
            persistable: rememberable,
            risk: None,
            diff: None,
        }
    }

    #[test]
    fn initial_screen_shows_header_status_input_and_help_hint() {
        let st = state();
        let text = render_text(&st, 110, 24);
        assert!(text.contains("Tea TUI"), "{text}");
        assert!(text.contains("deepseek-flash"), "{text}");
        assert!(text.contains("workspace-write"), "{text}");
        assert!(text.contains("Input"), "{text}");
        assert!(text.contains("›"), "{text}");
        assert!(text.contains("ready"), "{text}");
        assert!(text.contains("in 0 · out 0 · cache 0% · 8 ev"), "{text}");
    }

    #[test]
    fn typing_editing_and_submit_flow() {
        let mut st = state();
        for c in "helo".chars() {
            st.on_key(key(KeyCode::Char(c)));
        }
        st.on_key(key(KeyCode::Left));
        st.on_key(key(KeyCode::Char('l')));
        assert_eq!(st.input, "hello");
        st.on_key(key(KeyCode::Home));
        st.on_key(key(KeyCode::Delete));
        assert_eq!(st.input, "ello");
        st.on_key(key(KeyCode::End));
        st.on_key(ctrl('w'));
        assert_eq!(st.input, "");
        for c in "run tests".chars() {
            st.on_key(key(KeyCode::Char(c)));
        }
        let action = st.on_key(key(KeyCode::Enter));
        assert_eq!(action, TuiAction::Submit("run tests".into()));
        assert!(st.busy);
        // While busy, typing is ignored and Esc cancels.
        st.on_key(key(KeyCode::Char('x')));
        assert_eq!(st.input, "");
        assert_eq!(st.on_key(key(KeyCode::Esc)), TuiAction::Cancel);
        // History: Up recalls the last submitted task when idle again.
        st.busy = false;
        st.on_key(key(KeyCode::Up));
        assert_eq!(st.input, "run tests");
        st.on_key(key(KeyCode::Down));
        assert_eq!(st.input, "");
    }

    #[test]
    fn streaming_delta_and_turn_done_render_transcript_and_usage() {
        let mut st = state();
        for c in "hi".chars() {
            st.on_key(key(KeyCode::Char(c)));
        }
        assert_eq!(st.on_key(key(KeyCode::Enter)), TuiAction::Submit("hi".into()));
        st.on_ui_msg(UiMsg::Delta("Hello ".into()));
        st.on_ui_msg(UiMsg::Delta("world".into()));
        let text = render_text(&st, 110, 24);
        assert!(text.contains("Hello world"), "{text}");
        assert!(text.contains("working"), "{text}");
        st.on_ui_msg(UiMsg::TurnDone {
            outcome: RunOutcome::Finished { text: "Hello world".into() },
            stats: TurnStats {
                steps: 2,
                tools: vec![("read".into(), 1), ("edit".into(), 2)],
                input_tokens: 1200,
                output_tokens: 80,
                cache_read_tokens: 900,
                events_total: 14,
            },
        });
        assert!(!st.busy);
        let text = render_text(&st, 130, 30);
        assert!(text.contains("Hello world"), "{text}");
        assert!(text.contains("[finished · steps=2 · tools=edit×2,read×1 · tokens in=1200 out=80 cache_read=900]"), "{text}");
        assert!(text.contains("in 1200 · out 80 · cache 42% · 14 ev"), "{text}");
    }

    #[test]
    fn approval_modal_renders_and_hotkeys_answer() {
        let mut st = state();
        st.on_ui_msg(UiMsg::Delta("let me check".into()));
        let (tx, mut rx) = oneshot::channel();
        st.on_ui_msg(UiMsg::Approval { req: approval_req(true), reply: tx });
        let text = render_text(&st, 110, 30);
        assert!(text.contains("approval required"), "{text}");
        assert!(text.contains("shell"), "{text}");
        assert!(text.contains("cargo test"), "{text}");
        assert!(text.contains("allow once"), "{text}");
        assert!(text.contains("always allow"), "{text}");
        assert!(text.contains("deny"), "{text}");
        // While the modal is open, regular typing does not go to the input.
        st.on_key(key(KeyCode::Char('x')));
        assert_eq!(st.input, "");
        // 's' → AllowSession when rememberable.
        st.on_key(key(KeyCode::Char('s')));
        assert_eq!(rx.try_recv().unwrap(), ApprovalDecision::AllowSession);
        assert!(st.approval.is_none());
        assert!(!render_text(&st, 110, 30).contains("approval required"));
    }

    #[test]
    fn approval_non_rememberable_degrades_and_feedback_path_denies() {
        // Non-rememberable: 'a' becomes AllowOnce.
        let mut st = state();
        let (tx, mut rx) = oneshot::channel();
        st.on_ui_msg(UiMsg::Approval { req: approval_req(false), reply: tx });
        let text = render_text(&st, 110, 30);
        assert!(text.contains("non-rememberable"), "{text}");
        st.on_key(key(KeyCode::Char('a')));
        assert_eq!(rx.try_recv().unwrap(), ApprovalDecision::AllowOnce);

        // Runs repository code: 'a' becomes AllowSession.
        let (tx, mut rx) = oneshot::channel();
        st.on_ui_msg(UiMsg::Approval { req: ApprovalRequest { persistable: false, ..approval_req(true) }, reply: tx });
        let text = render_text(&st, 110, 30);
        assert!(text.contains("this session only"), "{text}");
        st.on_key(key(KeyCode::Char('a')));
        assert_eq!(rx.try_recv().unwrap(), ApprovalDecision::AllowSession);

        // Keyboard selection: Right moves to "allow for session"; Enter confirms.
        let (tx, mut rx) = oneshot::channel();
        st.on_ui_msg(UiMsg::Approval { req: approval_req(true), reply: tx });
        st.on_key(key(KeyCode::Right));
        st.on_key(key(KeyCode::Enter));
        assert_eq!(rx.try_recv().unwrap(), ApprovalDecision::AllowSession);

        // 'i' enters feedback editing; typing + Enter denies with that feedback.
        let (tx, mut rx) = oneshot::channel();
        st.on_ui_msg(UiMsg::Approval { req: approval_req(true), reply: tx });
        st.on_key(key(KeyCode::Char('i')));
        for c in "use python".chars() {
            st.on_key(key(KeyCode::Char(c)));
        }
        let text = render_text(&st, 110, 30);
        assert!(text.contains("deny feedback: use python"), "{text}");
        st.on_key(key(KeyCode::Enter));
        assert_eq!(rx.try_recv().unwrap(), ApprovalDecision::Deny { feedback: Some("use python".into()) });

        // Plain 'd' denies without feedback.
        let (tx, mut rx) = oneshot::channel();
        st.on_ui_msg(UiMsg::Approval { req: approval_req(true), reply: tx });
        st.on_key(key(KeyCode::Char('d')));
        assert_eq!(rx.try_recv().unwrap(), ApprovalDecision::Deny { feedback: None });
    }

    #[test]
    fn slash_commands_help_status_clear_and_quit() {
        let mut st = state();
        for c in "/help".chars() {
            st.on_key(key(KeyCode::Char(c)));
        }
        assert_eq!(st.on_key(key(KeyCode::Enter)), TuiAction::None);
        let text = render_text(&st, 130, 40);
        assert!(text.contains("/status"), "{text}");
        assert!(text.contains("/clear"), "{text}");
        assert!(text.contains("/plugin"), "{text}");

        // `/plugin help` is a local slash command (never sent to the model).
        st.entries.clear();
        for c in "/plugin help".chars() {
            st.on_key(key(KeyCode::Char(c)));
        }
        assert_eq!(st.on_key(key(KeyCode::Enter)), TuiAction::None);
        let text = render_text(&st, 160, 50);
        assert!(text.contains("/plugin marketplace add"), "{text}");
        assert!(!st.busy, "/plugin must not start a model turn");

        for c in "/status".chars() {
            st.on_key(key(KeyCode::Char(c)));
        }
        st.on_key(key(KeyCode::Enter));
        let text = render_text(&st, 130, 40);
        assert!(text.contains("session: ses_test1234567890"), "{text}");
        assert!(text.contains("policy mode: workspace-write"), "{text}");

        for c in "/clear".chars() {
            st.on_key(key(KeyCode::Char(c)));
        }
        st.on_key(key(KeyCode::Enter));
        let text = render_text(&st, 130, 40);
        assert!(!text.contains("session: ses_test1234567890"), "{text}");

        for c in "/quit".chars() {
            st.on_key(key(KeyCode::Char(c)));
        }
        assert_eq!(st.on_key(key(KeyCode::Enter)), TuiAction::Quit);
        assert!(st.should_quit);
    }

    #[test]
    fn ctrl_c_quits_when_idle_and_cancels_when_busy() {
        let mut st = state();
        assert_eq!(st.on_key(ctrl('c')), TuiAction::Quit);
        let mut st = state();
        for c in "go".chars() {
            st.on_key(key(KeyCode::Char(c)));
        }
        st.on_key(key(KeyCode::Enter));
        assert!(st.busy);
        assert_eq!(st.on_key(ctrl('c')), TuiAction::Cancel);
        assert!(st.cancel_requested);
        assert!(!st.should_quit);
        let text = render_text(&st, 110, 24);
        assert!(text.contains("cancelling"), "{text}");
        st.on_ui_msg(UiMsg::TurnDone { outcome: RunOutcome::Cancelled, stats: TurnStats::default() });
        assert!(!st.busy);
        assert_eq!(st.on_key(ctrl('c')), TuiAction::Quit);
    }

    #[test]
    fn long_transcript_scrolls_with_page_keys_and_end_follows() {
        let mut st = state();
        for i in 0..60 {
            st.push_system(format!("line number {i}"));
        }
        // 60+ lines in a 12-row main area: PageUp scrolls back, End follows again.
        st.on_key(key(KeyCode::PageUp));
        assert_eq!(st.scroll_back, 10);
        let up = render_text(&st, 90, 16);
        assert!(up.contains("line number"), "{up}");
        st.on_key(key(KeyCode::End));
        assert_eq!(st.scroll_back, 0);
        let bottom = render_text(&st, 90, 16);
        assert!(bottom.contains("line number 59"), "{bottom}");
        assert!(!bottom.contains("line number 0\n"), "{bottom}");
        // PageDown lowers the offset but never underflows.
        st.on_key(key(KeyCode::PageDown));
        st.on_key(key(KeyCode::PageDown));
        assert_eq!(st.scroll_back, 0);
    }

    #[test]
    fn approval_wraps_and_renders_in_narrow_terminal() {
        let mut st = state();
        let (tx, _rx) = oneshot::channel();
        st.on_ui_msg(UiMsg::Approval { req: approval_req(true), reply: tx });
        let text = render_text(&st, 50, 20);
        assert!(text.contains("approval required"), "{text}");
        assert!(text.contains("allow once"), "{text}");
        assert!(text.contains("deny"), "{text}");
    }
}
