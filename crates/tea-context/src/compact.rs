//! Evidence-preserving deterministic compaction (M1, §13.5, upgraded in Phase 0).
//!
//! The older part of the conversation is folded into a structured 9-section
//! checkpoint (openclaw layout) that is appended to the first user message:
//!   Goal / Pending asks / In progress / Next / Done / Decisions /
//!   Constraints / Exact identifiers / Unverified
//!
//! A later compaction reads that checkpoint back and updates it, so a session
//! carries one checkpoint of bounded size however often it is compacted. The
//! request being worked on stays word for word, the most recent messages stay
//! as they are, and the message sequence remains valid (no orphan tool results;
//! cuts happen only at assistant turn boundaries).

use crate::tokens::{estimate_messages_tokens, estimate_text_tokens};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ops::Range;
use tea_protocol::{Block, Message, Role};

pub const DEFAULT_KEEP_RECENT: usize = 8;
/// Largest checkpoint, in estimated tokens.
pub const MAX_SUMMARY_TOKENS: u64 = 6_000;
/// Fewest recent messages kept when more room is needed: the last tool calls
/// and their results, which the model has not worked with yet.
const MIN_KEEP_RECENT: usize = 2;

const LINE_CHARS: usize = 240;
const GOAL_CHARS: usize = 400;
/// The model wrote these summaries to replace messages it removed itself.
const CONTEXT_EDIT_CHARS: usize = 1_000;
const MAX_ITEMS: usize = 24;
const MAX_IDENTIFIERS: usize = 80;
/// Longest copy of a request that is no longer being worked on.
const EARLIER_REQUEST_CHARS: usize = 4_000;

const SUMMARY_MARK: &str = "[compacted] ";
const NARRATIVE_TITLE: &str = "## Narrative summary (LLM, advisory)";
const EARLIER_REQUEST: &str = "[earlier request, word for word]";
const CURRENT_REQUEST: &str = "[current request, word for word]";
const PLAN_NOTE: &str = "[plan]";
const CONTEXT_EDIT_NOTE: &str = "[context edit]";
const LATE_ANSWER_NOTE: &str = "[late answer";

/// How the messages begin that Tea itself adds to the conversation in the user role.
const HARNESS_NOTES: [&str; 11] = [
    PLAN_NOTE,
    CONTEXT_EDIT_NOTE,
    LATE_ANSWER_NOTE,
    "[anti-cheat guard]",
    "[auto-verify]",
    "[citation gate]",
    "[completion gate]",
    "[diagnostics",
    "[harness continuation]",
    "[verifier]",
    "[verify gate]",
];

/// True for a user-role message that Tea wrote, as opposed to a request.
pub fn is_harness_note(text: &str) -> bool {
    HARNESS_NOTES.iter().any(|note| text.starts_with(note))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceRecord {
    pub tool: String,
    pub target: String,
    pub outcome: String,
    pub detail: String,
}

/// Structured compaction checkpoint (9 sections). Stored in events
/// (`context/checkpoint`) so a resumed session can reuse the ledger verbatim.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub goal: String,
    pub pending_asks: Vec<String>,
    pub in_progress: Vec<String>,
    pub next: Vec<String>,
    pub done: Vec<String>,
    pub decisions: Vec<String>,
    pub constraints: Vec<String>,
    pub exact_identifiers: Vec<String>,
    pub unverified: Vec<String>,
}

impl Checkpoint {
    pub fn render(&self) -> String {
        let goal = self.goal.trim();
        let mut out = format!("## Goal\n{}\n", if goal.is_empty() { "(none)" } else { goal });
        for (title, items) in Self::section_titles().into_iter().skip(1).zip(self.lists()) {
            out.push_str(&format!("## {title}\n"));
            if items.is_empty() {
                out.push_str("- (none)\n");
            }
            for item in items {
                out.push_str(&format!("- {item}\n"));
            }
        }
        out.trim_end().to_string()
    }

    pub fn section_titles() -> [&'static str; 9] {
        ["Goal", "Pending asks", "In progress", "Next", "Done", "Decisions", "Constraints", "Exact identifiers", "Unverified"]
    }

    /// Everything but the goal, in the order of [`Checkpoint::section_titles`].
    fn lists(&self) -> [&Vec<String>; 8] {
        [&self.pending_asks, &self.in_progress, &self.next, &self.done, &self.decisions, &self.constraints, &self.exact_identifiers, &self.unverified]
    }

    fn list_mut(&mut self, title: &str) -> Option<&mut Vec<String>> {
        Some(match title {
            "Pending asks" => &mut self.pending_asks,
            "In progress" => &mut self.in_progress,
            "Next" => &mut self.next,
            "Done" => &mut self.done,
            "Decisions" => &mut self.decisions,
            "Constraints" => &mut self.constraints,
            "Exact identifiers" => &mut self.exact_identifiers,
            "Unverified" => &mut self.unverified,
            _ => return None,
        })
    }

    /// Add what [`Checkpoint::render`] wrote to this checkpoint.
    fn read_back(&mut self, text: &str) {
        let mut title = "";
        let mut lines = text.lines();
        while let Some(line) = lines.next() {
            if line == "## Goal" {
                // A request can look like anything, including a heading.
                self.goal = lines.next().filter(|goal| *goal != "(none)").unwrap_or_default().to_string();
            } else if line.starts_with('#') {
                title = line.trim_start_matches('#').trim();
            } else if let Some(item) = line.strip_prefix("- ").filter(|item| *item != "(none)") {
                if let Some(list) = self.list_mut(title) {
                    push_latest(list, item.to_string(), usize::MAX);
                }
            }
        }
    }

    /// Drop the oldest entries of the longest lists until the whole fits. What
    /// the user asked for goes last.
    fn fit(&mut self, max_tokens: u64) {
        fn cost(items: &[String]) -> u64 {
            items.iter().map(|item| estimate_text_tokens(item) + 1).sum()
        }
        loop {
            if estimate_text_tokens(&self.render()) <= max_tokens {
                return;
            }
            let routine = [&mut self.done, &mut self.decisions, &mut self.exact_identifiers, &mut self.unverified];
            let longest = match routine.into_iter().max_by_key(|items| cost(items)) {
                Some(items) if !items.is_empty() => items,
                _ if !self.pending_asks.is_empty() => &mut self.pending_asks,
                _ if !self.constraints.is_empty() => &mut self.constraints,
                _ => return,
            };
            longest.remove(0);
        }
    }
}

/// What one compaction keeps, and how small the result should be.
#[derive(Debug, Clone, Copy)]
pub struct CompactionPlan<'a> {
    /// Trailing messages that stay as they are.
    pub keep_recent: usize,
    /// Text of the request being worked on; the latest request when absent.
    pub request: Option<&'a str>,
    /// Largest checkpoint, in estimated tokens.
    pub summary_tokens: u64,
    /// Fold more of the recent messages, and then shorten their tool results,
    /// until the conversation takes no more than this many estimated tokens.
    pub fit_tokens: Option<u64>,
}

impl Default for CompactionPlan<'_> {
    fn default() -> Self {
        Self { keep_recent: DEFAULT_KEEP_RECENT, request: None, summary_tokens: MAX_SUMMARY_TOKENS, fit_tokens: None }
    }
}

#[derive(Debug, Clone)]
pub struct CompactionResult {
    pub messages: Vec<Message>,
    pub dropped_messages: usize,
    pub evidence: Vec<EvidenceRecord>,
    pub checkpoint: Checkpoint,
    pub summary: String,
    pub changed: bool,
    /// Tool results in the recent messages that were cut to make room.
    pub shortened_results: usize,
    /// The messages of the input that were folded.
    folded: Range<usize>,
    /// Messages folded since the session began.
    folded_total: usize,
    /// Written summary carried over from an earlier compaction.
    narrative: String,
    /// Position of the message that holds the checkpoint.
    holder: usize,
}

impl CompactionResult {
    fn unchanged(messages: &[Message]) -> Self {
        Self {
            messages: messages.to_vec(),
            dropped_messages: 0,
            evidence: Vec::new(),
            checkpoint: Checkpoint::default(),
            summary: String::new(),
            changed: false,
            shortened_results: 0,
            folded: 0..0,
            folded_total: 0,
            narrative: String::new(),
            holder: 0,
        }
    }

    /// What a summarizer has to know: the summary written so far and the
    /// messages folded now. `messages` is the input of the compaction.
    pub fn transcript(&self, messages: &[Message], max_chars: usize) -> String {
        let folded = render_transcript(messages.get(self.folded.clone()).unwrap_or_default(), max_chars);
        if self.narrative.is_empty() {
            return folded;
        }
        format!("[summary of everything before this part]\n{}\n\n{folded}", self.narrative)
    }

    /// Put a written summary in front of the checkpoint, in place of the previous one.
    pub fn set_narrative(&mut self, text: &str) {
        // Headings separate the parts of the summary, so the text has none of its own.
        let plain = |line: &str| if line.starts_with('#') { line.trim_start_matches(['#', ' ']).to_string() } else { line.to_string() };
        self.narrative = text.trim().lines().map(plain).collect::<Vec<_>>().join("\n");
        self.summary = render_summary(self.folded_total, &self.narrative, &self.checkpoint);
        let holder = self.messages.get_mut(self.holder).map(|m| m.content.as_mut_slice()).unwrap_or_default();
        if let Some(block) = holder.iter_mut().skip(1).find(|block| is_summary(block)) {
            *block = Block::text(self.summary.clone());
        }
    }
}

fn is_summary(block: &Block) -> bool {
    block.as_text().is_some_and(|text| text.starts_with(SUMMARY_MARK))
}

fn render_summary(folded: usize, narrative: &str, checkpoint: &Checkpoint) -> String {
    let (how, written) = if narrative.is_empty() {
        ("deterministic fallback; not an LLM summary", String::new())
    } else {
        ("LLM narrative summary + deterministic sections; the deterministic sections below are authoritative", format!("\n{NARRATIVE_TITLE}\n{narrative}\n\n"))
    };
    format!("{SUMMARY_MARK}{folded} earlier messages folded into a structured checkpoint ({how}).\n{written}{}", checkpoint.render())
}

fn one_line(s: &str, max: usize) -> String {
    let line = s.replace(['\n', '\r'], " ");
    let line = line.trim();
    if line.chars().count() <= max {
        return line.to_string();
    }
    let mut out: String = line.chars().take(max).collect();
    out.push('…');
    out
}

/// The beginning and the end of a long text, with `note` in between.
fn keep_ends(text: &str, max: usize, note: &str) -> String {
    let total = text.chars().count();
    if total <= max {
        return text.to_string();
    }
    let head: String = text.chars().take(max * 2 / 3).collect();
    let tail: String = text.chars().skip(total - max / 3).collect();
    format!("{head}{note}{tail}")
}

/// Add `item` as the newest entry; the oldest ones leave when there are more than `max`.
fn push_latest(list: &mut Vec<String>, item: String, max: usize) {
    if item.is_empty() {
        return;
    }
    list.retain(|known| *known != item);
    list.push(item);
    let excess = list.len().saturating_sub(max);
    list.drain(..excess);
}

/// What a tool call was about, for the evidence lines.
fn target_of(arguments: &serde_json::Value) -> String {
    let first_of = |keys: &[&str]| {
        keys.iter().find_map(|key| arguments.get(key)).map(|value| match value {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string(),
        })
    };
    let what = first_of(&["command", "pattern", "query", "url", "question", "task", "prompt"]);
    let place = first_of(&["path", "file", "paths", "handle", "id", "name"]);
    let target = match (what, place) {
        (Some(what), Some(place)) => format!("{what} in {place}"),
        (Some(only), None) | (None, Some(only)) => only,
        (None, None) => match arguments.as_object() {
            Some(fields) if !fields.is_empty() => one_line(&arguments.to_string(), LINE_CHARS / 2),
            _ => "∅".to_string(),
        },
    };
    one_line(&target, LINE_CHARS)
}

fn text_of(content: &[Block]) -> String {
    content.iter().filter_map(Block::as_text).collect::<Vec<_>>().join("\n")
}

fn extract_exit_code(detail: &str) -> Option<String> {
    let idx = detail.find("exit_code=")?;
    let rest = &detail[idx + "exit_code=".len()..];
    let code: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == '-').collect();
    (!code.is_empty() && code != "-").then_some(code)
}

/// Sentences of a request that read like standing rules. They stay in force
/// after the request itself has been dealt with.
fn rules_in(text: &str) -> impl Iterator<Item = String> + '_ {
    const WORDS: [&str; 14] = ["must", "never", "do not", "don't", "always", "必须", "不要", "不能", "不得", "不准", "禁止", "只能", "务必", "一律"];
    text.split(['\n', '。', '；', '！'])
        .flat_map(|part| part.split(". "))
        .filter(|sentence| {
            let sentence = sentence.to_lowercase();
            WORDS.iter().any(|word| sentence.contains(word))
        })
        .map(|sentence| one_line(sentence.trim_start_matches(['-', '*', ' ']), LINE_CHARS))
}

fn has_tool_results(m: &Message) -> bool {
    m.content.iter().any(|b| matches!(b, Block::ToolResult { .. }))
}

/// Something the user asked for, as opposed to tool results and harness notes.
fn is_request(m: &Message) -> bool {
    m.role == Role::User && !has_tool_results(m) && !is_harness_note(request_text(&m.content))
}

/// The user's own words: the first text of the message.
fn request_text(blocks: &[Block]) -> &str {
    blocks.iter().find_map(Block::as_text).unwrap_or_default()
}

/// An assistant message that ends a piece of work instead of calling tools.
fn is_answer(m: &Message) -> bool {
    m.role == Role::Assistant && !m.content.iter().any(|b| matches!(b, Block::ToolCall { .. })) && !text_of(&m.content).trim().is_empty()
}

/// The message that opens the conversation and holds the checkpoint later on.
fn first_request(messages: &[Message]) -> Option<usize> {
    messages.iter().position(|m| m.role == Role::User && !has_tool_results(m))
}

/// A request kept word for word although its message was folded.
#[derive(Debug, Clone)]
struct Carried {
    /// It was being worked on when it was folded.
    current: bool,
    blocks: Vec<Block>,
}

/// The first user message, taken apart after earlier compactions.
#[derive(Debug, Default)]
struct Opening {
    /// What the user sent.
    own: Vec<Block>,
    folded: usize,
    narrative: String,
    checkpoint: Checkpoint,
    carried: Vec<Carried>,
    /// The checklist for the request that was current.
    plan: Option<Block>,
}

impl Opening {
    fn read(message: &Message) -> Self {
        let mut opening = Opening::default();
        for (i, block) in message.content.iter().enumerate() {
            match block.as_text() {
                // Sessions written by earlier versions hold one summary per compaction.
                Some(text) if i > 0 && text.starts_with(SUMMARY_MARK) => opening.read_summary(text),
                Some(EARLIER_REQUEST) if opening.folded > 0 => opening.carried.push(Carried { current: false, blocks: Vec::new() }),
                Some(CURRENT_REQUEST) if opening.folded > 0 => opening.carried.push(Carried { current: true, blocks: Vec::new() }),
                Some(text) if opening.folded > 0 && text.starts_with(PLAN_NOTE) => opening.plan = Some(block.clone()),
                _ => match opening.carried.last_mut() {
                    Some(carried) => carried.blocks.push(block.clone()),
                    None => opening.own.push(block.clone()),
                },
            }
        }
        opening
    }

    fn read_summary(&mut self, text: &str) {
        let count = text[SUMMARY_MARK.len()..].split(' ').next().and_then(|n| n.parse().ok());
        self.folded += count.unwrap_or(1).max(1);
        let sections = text.find("\n## Goal\n").map_or("", |at| &text[at..]);
        if let Some(at) = text.find(NARRATIVE_TITLE) {
            let written = &text[at + NARRATIVE_TITLE.len()..text.len() - sections.len()];
            self.narrative = written.trim().to_string();
        }
        self.checkpoint.read_back(sections);
    }
}

/// Where the request being worked on is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Current {
    /// It is the first user message.
    First,
    /// An earlier compaction folded its message and carried its words.
    Carried(usize),
    /// It is this message of the conversation.
    Message(usize),
}

struct Folding<'a> {
    messages: &'a [Message],
    first: usize,
    opening: Opening,
    current: Current,
    summary_tokens: u64,
}

impl<'a> Folding<'a> {
    fn new(messages: &'a [Message], request: Option<&str>, summary_tokens: u64) -> Option<Self> {
        let first = first_request(messages)?;
        let opening = Opening::read(&messages[first]);
        let locate = |wanted: Option<&str>| {
            let matches = |blocks: &[Block]| wanted.is_none_or(|text| request_text(blocks).trim() == text.trim());
            (first + 1..messages.len())
                .rev()
                .find(|i| is_request(&messages[*i]) && matches(&messages[*i].content))
                .map(Current::Message)
                .or_else(|| opening.carried.iter().rposition(|c| matches(&c.blocks)).map(Current::Carried))
                .or_else(|| matches(&opening.own).then_some(Current::First))
        };
        let current = locate(request).or_else(|| locate(None))?;
        Some(Self { messages, first, opening, current, summary_tokens })
    }

    fn current_blocks(&self) -> &[Block] {
        match self.current {
            Current::First => &self.opening.own,
            Current::Carried(i) => &self.opening.carried[i].blocks,
            Current::Message(i) => &self.messages[i].content,
        }
    }

    /// The messages to fold when `keep_recent` messages stay. Cuts only at an
    /// assistant message, so tool calls are never separated from their results.
    fn range(&self, keep_recent: usize) -> Option<Range<usize>> {
        let start = self.first + 1;
        let mut end = self.messages.len().checked_sub(keep_recent)?;
        while end > start && end < self.messages.len() && self.messages[end].role != Role::Assistant {
            end -= 1;
        }
        (end > start).then_some(start..end)
    }

    fn fold(&self, keep_recent: usize) -> Option<CompactionResult> {
        let range = self.range(keep_recent)?;
        let (dropped, kept) = (&self.messages[range.clone()], &self.messages[range.end..]);

        // The current request is kept as it is. Every other one is listed once,
        // when it is folded or stops being the current one.
        let known = &self.opening.checkpoint;
        let mut ledger = Ledger::resume(known.clone());
        let opened = request_text(&self.opening.own);
        if self.current != Current::First && (self.opening.folded == 0 || known.goal == one_line(opened, GOAL_CHARS)) {
            ledger.request(opened);
        }
        for (i, carried) in self.opening.carried.iter().enumerate() {
            if carried.current && self.current != Current::Carried(i) {
                ledger.request(request_text(&carried.blocks));
            }
        }
        for (i, message) in range.clone().zip(dropped) {
            if self.current != Current::Message(i) {
                ledger.message(message);
            }
        }
        if kept.iter().any(is_answer) {
            ledger.settle("");
        }
        let (mut checkpoint, evidence) = ledger.finish(kept);
        checkpoint.goal = one_line(request_text(self.current_blocks()), GOAL_CHARS);
        checkpoint.fit(self.summary_tokens);

        let folded_total = self.opening.folded + range.len();
        let narrative = self.opening.narrative.clone();
        let summary = render_summary(folded_total, &narrative, &checkpoint);

        let mut holder = self.messages[self.first].clone();
        holder.content = self.own_blocks();
        holder.content.push(Block::text(summary.clone()));
        holder.content.extend(self.requests(&range));
        holder.content.extend(self.plan(&range));
        let mut messages = self.messages[..self.first].to_vec();
        messages.push(holder);
        messages.extend_from_slice(kept);

        Some(CompactionResult {
            messages,
            dropped_messages: range.len(),
            evidence,
            checkpoint,
            summary,
            changed: true,
            shortened_results: 0,
            folded: range,
            folded_total,
            narrative,
            holder: self.first,
        })
    }

    /// The first user message; only an outline once the work has moved on.
    fn own_blocks(&self) -> Vec<Block> {
        if self.current == Current::First {
            return self.opening.own.clone();
        }
        self.opening.own.iter().map(outline).collect()
    }

    /// The words of folded requests: the current one in full, and as many of the
    /// latest earlier ones as fit in half the size of the checkpoint.
    fn requests(&self, range: &Range<usize>) -> Vec<Block> {
        let carried = self.opening.carried.iter().enumerate().map(|(i, c)| (self.current == Current::Carried(i), &c.blocks));
        let dropped = range.clone().filter(|i| is_request(&self.messages[*i])).map(|i| (self.current == Current::Message(i), &self.messages[i].content));
        let mut room = self.summary_tokens / 2;
        let mut kept: Vec<Vec<Block>> = Vec::new();
        for (current, blocks) in carried.chain(dropped).collect::<Vec<_>>().into_iter().rev() {
            if current {
                kept.push([&[Block::text(CURRENT_REQUEST)], blocks.as_slice()].concat());
                continue;
            }
            let blocks: Vec<Block> = blocks.iter().map(outline).collect();
            let cost = estimate_text_tokens(&text_of(&blocks)) + estimate_text_tokens(EARLIER_REQUEST);
            if cost <= room {
                room -= cost;
                kept.push([&[Block::text(EARLIER_REQUEST)], blocks.as_slice()].concat());
            } else {
                room = 0;
            }
        }
        kept.into_iter().rev().flatten().collect()
    }

    /// The checklist made for the current request.
    fn plan(&self, range: &Range<usize>) -> Option<Block> {
        let is_plan = |block: &&Block| block.as_text().is_some_and(|text| text.starts_with(PLAN_NOTE));
        let (from, known) = match self.current {
            Current::Message(i) => (i.max(range.start), None),
            Current::First | Current::Carried(_) => (range.start, self.opening.plan.clone()),
        };
        let folded = self.messages.get(from..range.end).unwrap_or_default();
        folded.iter().rev().filter(|m| m.role == Role::User).find_map(|m| m.content.first().filter(is_plan)).cloned().or(known)
    }
}

/// A block of a request that is no longer being worked on.
fn outline(block: &Block) -> Block {
    match block {
        Block::Text { text } => Block::text(keep_ends(text, EARLIER_REQUEST_CHARS, "\n…[part of this earlier request was removed]…\n")),
        Block::Image { .. } => Block::text("[image of an earlier request, removed]"),
        other => other.clone(),
    }
}

/// Builds the checkpoint from the folded messages, oldest first.
struct Ledger {
    checkpoint: Checkpoint,
    evidence: Vec<EvidenceRecord>,
    calls: HashMap<String, (String, serde_json::Value)>,
    /// The last thing the model said.
    said: Option<String>,
}

impl Ledger {
    fn resume(checkpoint: Checkpoint) -> Self {
        Self { said: checkpoint.in_progress.iter().find(|item| !item.starts_with("[~]")).cloned(), checkpoint, evidence: Vec::new(), calls: HashMap::new() }
    }

    fn ask(&mut self, text: &str) {
        push_latest(&mut self.checkpoint.pending_asks, one_line(text, LINE_CHARS), MAX_ITEMS);
    }

    fn request(&mut self, text: &str) {
        self.ask(text);
        for rule in rules_in(text) {
            push_latest(&mut self.checkpoint.constraints, rule, MAX_ITEMS);
        }
    }

    fn decide(&mut self, line: String) {
        push_latest(&mut self.checkpoint.decisions, line, MAX_ITEMS);
    }

    /// The model finished what had been asked so far. Notes from the harness
    /// are only worth keeping until then. Returns false when nobody had asked.
    fn settle(&mut self, answer: &str) -> bool {
        let mut asked: Vec<String> = self.checkpoint.pending_asks.drain(..).filter(|ask| !is_harness_note(ask)).collect();
        let Some(latest) = asked.pop() else {
            return false;
        };
        let done = &mut self.checkpoint.done;
        asked.into_iter().for_each(|ask| push_latest(done, format!("asked: {ask} -> answered"), MAX_ITEMS));
        let answer = if answer.is_empty() { String::new() } else { format!(": {answer}") };
        push_latest(done, format!("asked: {latest} -> answered{answer}"), MAX_ITEMS);
        true
    }

    fn message(&mut self, m: &Message) {
        if is_answer(m) {
            let answer = one_line(&text_of(&m.content), LINE_CHARS);
            if !self.settle(&answer) {
                self.decide(answer.clone());
            }
            self.said = Some(answer);
            return;
        }
        if is_request(m) {
            self.request(request_text(&m.content));
            return;
        }
        for block in &m.content {
            match block {
                Block::ToolCall { id, name, arguments } => {
                    self.calls.insert(id.clone(), (name.clone(), arguments.clone()));
                }
                Block::ToolResult { call_id, content, is_error } => self.result(call_id, &text_of(content), *is_error),
                Block::Text { text } if m.role == Role::Assistant => {
                    let line = one_line(text, LINE_CHARS);
                    if !line.is_empty() {
                        self.decide(line.clone());
                        self.said = Some(line);
                    }
                }
                Block::Text { text } => self.note(text),
                _ => {}
            }
        }
    }

    fn note(&mut self, text: &str) {
        if let Some(summary) = text.strip_prefix(CONTEXT_EDIT_NOTE) {
            self.decide(one_line(summary, CONTEXT_EDIT_CHARS));
        } else if text.starts_with(LATE_ANSWER_NOTE) {
            self.decide(one_line(text, LINE_CHARS));
        } else if !text.starts_with(PLAN_NOTE) {
            self.ask(text);
        }
    }

    fn result(&mut self, call_id: &str, text: &str, is_error: bool) {
        let (tool, arguments) = self.calls.get(call_id).cloned().unwrap_or_else(|| ("unknown".to_string(), serde_json::Value::Null));
        if tool == "todo" && !is_error {
            self.todos(text);
            return;
        }
        let target = target_of(&arguments);
        // The reason for a failure tends to be at the end of the output.
        let detail = if is_error { one_line(&keep_ends(text, LINE_CHARS, " … "), LINE_CHARS + 4) } else { one_line(text, LINE_CHARS * 2 / 3) };
        let exit_code = extract_exit_code(&detail);
        let outcome = if is_error { "error" } else { "ok" };

        // The latest outcome replaces earlier ones of the same call. A failed
        // edit does not undo an earlier one, but a program that now fails is no
        // longer known to work.
        let subject = format!("{tool}({target}) -> ");
        if !is_error || exit_code.is_some() {
            self.checkpoint.done.retain(|line| !line.starts_with(&subject));
        }
        self.checkpoint.unverified.retain(|line| !line.starts_with(&subject));
        let line = one_line(&format!("{subject}{outcome}: {detail}"), LINE_CHARS * 2);
        push_latest(if is_error { &mut self.checkpoint.unverified } else { &mut self.checkpoint.done }, line, MAX_ITEMS);

        if target != "∅" {
            let name = one_line(&format!("{tool}: {target}"), LINE_CHARS);
            self.checkpoint.exact_identifiers.retain(|known| *known != name && !known.starts_with(&format!("{name} (exit_code=")));
            let item = exit_code.map_or(name.clone(), |code| format!("{name} (exit_code={code})"));
            push_latest(&mut self.checkpoint.exact_identifiers, item, MAX_IDENTIFIERS);
        }
        self.evidence.push(EvidenceRecord { tool, target, outcome: outcome.to_string(), detail });
    }

    /// The todo list says what is going on and what comes next.
    fn todos(&mut self, list: &str) {
        self.forget_todos();
        for line in list.lines() {
            if line.starts_with("[~]") {
                self.checkpoint.in_progress.push(one_line(line, LINE_CHARS));
            } else if line.starts_with("[ ]") {
                push_latest(&mut self.checkpoint.next, one_line(line, LINE_CHARS), MAX_ITEMS);
            }
        }
    }

    fn forget_todos(&mut self) {
        self.checkpoint.in_progress.retain(|item| !item.starts_with("[~]"));
        self.checkpoint.next.retain(|item| !item.starts_with("[ ]"));
    }

    fn finish(mut self, kept: &[Message]) -> (Checkpoint, Vec<EvidenceRecord>) {
        // A newer todo list among the recent messages speaks for itself.
        let calls = kept.iter().flat_map(|m| &m.content);
        if calls.into_iter().any(|b| matches!(b, Block::ToolCall { name, .. } if name == "todo")) {
            self.forget_todos();
        }
        let checkpoint = &mut self.checkpoint;
        checkpoint.in_progress.retain(|item| item.starts_with("[~]"));
        checkpoint.in_progress.extend(self.said);
        checkpoint.next.retain(|item| item.starts_with("[ ]"));
        if !checkpoint.unverified.is_empty() {
            checkpoint.next.push("resolve the failures listed under Unverified".to_string());
        }
        (self.checkpoint, self.evidence)
    }
}

/// Cut long tool results until the conversation fits. Returns how many were cut.
fn shorten_results(messages: &mut [Message], limit: u64) -> usize {
    const NOTE: &str = "\n…[this part was removed to fit the context window; repeat the call with a narrower range to see it]…\n";
    let original = messages.to_vec();
    let mut cut = 0;
    for max_chars in [16_000, 6_000, 2_000, 600] {
        if estimate_messages_tokens(messages) <= limit {
            break;
        }
        cut = 0;
        messages.clone_from_slice(&original);
        for block in messages.iter_mut().flat_map(|m| &mut m.content) {
            let Block::ToolResult { content, .. } = block else { continue };
            for part in content {
                if let Block::Text { text } = part {
                    if text.chars().count() > max_chars + NOTE.len() {
                        *text = keep_ends(text, max_chars, NOTE);
                        cut += 1;
                    }
                }
            }
        }
    }
    cut
}

/// Fold everything except the system prompt, the first user message and the
/// last `keep_recent` messages into the checkpoint.
pub fn compact(messages: &[Message], keep_recent: usize) -> CompactionResult {
    compact_with(messages, &CompactionPlan { keep_recent, ..CompactionPlan::default() })
}

/// [`compact`] for a known request and a size to reach.
pub fn compact_with(messages: &[Message], plan: &CompactionPlan<'_>) -> CompactionResult {
    let unchanged = || CompactionResult::unchanged(messages);
    let Some(folding) = Folding::new(messages, plan.request, plan.summary_tokens) else {
        return unchanged();
    };
    let mut keep = plan.keep_recent;
    let mut result = folding.fold(keep).unwrap_or_else(unchanged);
    let Some(limit) = plan.fit_tokens else {
        return result;
    };
    while keep > MIN_KEEP_RECENT && estimate_messages_tokens(&result.messages) > limit {
        keep = (keep / 2).max(MIN_KEEP_RECENT);
        result = folding.fold(keep).unwrap_or(result);
    }
    if estimate_messages_tokens(&result.messages) > limit {
        result.shortened_results = shorten_results(&mut result.messages, limit);
        result.changed |= result.shortened_results > 0;
    }
    result
}

/// Index of the message holding the active request. A carried request
/// lives in the opening checkpoint, even after several compactions.
pub fn current_request_index(messages: &[Message]) -> Option<usize> {
    let folding = Folding::new(messages, None, 0)?;
    Some(match folding.current {
        Current::Message(i) => i,
        Current::First | Current::Carried(_) => folding.first,
    })
}

/// The request being worked on, in the user's words. Empty when there is none.
pub fn current_request(messages: &[Message]) -> String {
    Folding::new(messages, None, 0).map(|folding| request_text(folding.current_blocks()).to_string()).unwrap_or_default()
}

/// The messages as plain text for a summarizer. System prompts, reasoning and
/// images are left out, and long parts are cut.
fn render_transcript(messages: &[Message], max_chars: usize) -> String {
    let mut out = String::new();
    for m in messages {
        let role = match m.role {
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::System => continue,
        };
        for b in &m.content {
            match b {
                Block::Text { text } if !text.trim().is_empty() => {
                    out.push_str(&format!("[{role}] {}\n", keep_ends(text, 1_200, " … ")));
                }
                Block::ToolCall { name, arguments, .. } => {
                    out.push_str(&format!("[{role} tool_call] {name}({})\n", keep_ends(&arguments.to_string(), 240, " … ")));
                }
                Block::ToolResult { content, is_error, .. } => {
                    let outcome = if *is_error { " error" } else { "" };
                    out.push_str(&format!("[tool_result{outcome}] {}\n", keep_ends(&text_of(content), 360, " … ")));
                }
                _ => {}
            }
        }
    }
    keep_ends(&out, max_chars, "\n...[middle of transcript omitted]...\n")
}

#[cfg(test)]
#[path = "compact_tests.rs"]
mod tests;
