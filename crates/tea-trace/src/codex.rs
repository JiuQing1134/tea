//! Read-only parser for Codex CLI rollouts
//! (`~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl`).
//!
//! # Log records used
//!
//! * `session_meta` — `payload.base_instructions.text` (system prompt),
//!   `payload.session_id` / `id`, `model_provider`, `cli_version`, `cwd`.
//! * `turn_context` — per-turn model and settings (`model`, `effort`,
//!   `summary`, approval / sandbox policies, ...).
//! * `response_item` — the Responses-API conversation items:
//!   `message` (`role` developer / user / assistant, `content[].text`),
//!   `reasoning` (`content[].text` — the model's reasoning原文 — and
//!   `summary`), `function_call` (`name`, `arguments` JSON string,
//!   `call_id`), `function_call_output` (`call_id`, `output`),
//!   `custom_tool_call` (`name`, `input`, `call_id`),
//!   `custom_tool_call_output`, `agent_message`, `additional_tools`.
//! * `token_usage_record` — `payload.usage` (`input_tokens`,
//!   `cached_input_tokens`, `cache_write_input_tokens`, `output_tokens`, ...)
//!   and `response_id`.
//! * `compacted` — a compaction result: `message` (the hand-off wrapper text),
//!   `replacement_history` (the conversation after compaction),
//!   `compaction_response_id`, `latest_token_usage_record`.
//! * `event_msg` (`token_count`, `item_completed`, `task_started`, ...) and
//!   `world_state` duplicate information already present in the records above
//!   and are ignored, except `turn_aborted`, which closes an in-flight call.
//!
//! # Grouping: one [`TraceRecord`] per model call ("response group")
//!
//! A call accumulates `reasoning`, assistant `message`, `function_call` /
//! `custom_tool_call` items. It is **closed** (and emitted) when:
//!
//! * a `token_usage_record` arrives (newer rollouts log it right after the
//!   response items and before the tool outputs) — usage attaches and later
//!   `*_output` items attach to the call by `call_id`; or
//! * a new call-opening item (`reasoning`, assistant `message`, tool call)
//!   arrives after the current call already made tool calls and every one of
//!   their outputs has been logged (older rollouts have no per-call
//!   `token_usage_record`); or
//! * a developer/user/system message arrives while no tool output is pending
//!   (the call finished, the next turn begins); or
//! * `turn_aborted` / `compacted` arrives, or the log ends.
//!
//! A `token_usage_record` with no open call becomes its own record: role
//! `other` + `role_label: "usage_only"` (or `compaction` when its
//! `response_id` equals the following `compacted.compaction_response_id`).
//! When a `compacted` record follows a call, that call is re-labelled
//! `role: compaction` (it produced the hand-off summary) and
//! `replacement_history` replaces the conversation window for later calls.
//! If no preceding call can be attributed, the `compacted` event itself
//! becomes a `compaction` record.
//!
//! # What is reconstructed — and what is not
//!
//! * `request.system` = `session_meta.base_instructions.text`.
//! * `request.model` / `request.params` = the latest `turn_context` payload
//!   (`model`, `effort`, `summary`, policies, ...) and its `model`.
//! * `request.messages` = the **conversation items logged since the previous
//!   call** (first call: everything logged before it), verbatim payloads minus
//!   `internal_chat_message_metadata_passthrough`. Item shapes are the
//!   Responses-API items the rollout logs: `{"type":"message","role":...,
//!   "content":[{"type":"input_text"|"output_text","text":...}]}`,
//!   `{"type":"function_call","name","arguments","call_id"}`,
//!   `{"type":"function_call_output","call_id","output"}`, `custom_tool_call`
//!   / `custom_tool_call_output`, `agent_message`. Concatenating each record's
//!   `request.messages` in order reproduces the whole conversation; a full
//!   snapshot per call would be quadratic in log size, and the rollout does
//!   not contain the actual wire payload anyway.
//! * `request.tools` = tool definitions seen in `additional_tools` items so
//!   far (partial: Codex's built-in tool schemas are not logged, so this is
//!   usually empty or only the extra namespaces).
//! * `response.reasoning` = `reasoning_text` content joined with `"\n\n"`;
//!   `response.text` = assistant message text joined with `"\n\n"`;
//!   `response.tool_calls` = `function_call` / `custom_tool_call` items
//!   (`function_call.arguments` is parsed from its JSON string; raw-text
//!   custom inputs such as `apply_patch` stay JSON strings);
//!   `response.usage` = `token_usage_record.usage`.
//! * `tool_results` = `function_call_output` / `custom_tool_call_output`
//!   outputs matched by `call_id` (no error flag is logged, so `is_error` is
//!   always `false`).
//! * `user_input` = text of the most recent role=user message item that is not
//!   a known Codex-injected wrapper (`<environment_context>`,
//!   `<user_instructions>`, `<INSTRUCTIONS>`, `<turn_aborted>`, or the
//!   "Another language model started to solve this problem..." compaction
//!   wrapper).
//!
//! Not reconstructable from the rollout: the exact wire request (system
//! prompt layering, tool schemas, sampling params other than `turn_context`),
//! `finish_reason`, encrypted reasoning payloads, and `is_error` for tools.
//! `reasoning` items are not put into `request.messages` (they stay in each
//! call's `response.reasoning`).

use crate::model::{CallRole, ModelRequest, ModelResponse, ToolCallView, ToolResultView, TraceRecord, TraceSource, TraceUsage};
use crate::time::parse_timestamp_value;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

const INTERNAL_KEY: &str = "internal_chat_message_metadata_passthrough";
const SYNTHETIC_USER_PREFIXES: [&str; 5] =
    ["<environment_context>", "<user_instructions>", "<INSTRUCTIONS>", "<turn_aborted>", "Another language model started to solve this problem"];
const NOTE_USAGE_ONLY: &str = "usage-only model call: token_usage_record logged without request/response items (auxiliary or compaction call)";
const NOTE_IMPLICIT_CLOSE: &str = "call ended before the next response item (no token_usage_record was logged)";
const NOTE_CLOSED_BY_MESSAGE: &str = "call ended before a new user/developer message (no token_usage_record was logged)";
const NOTE_ABORTED: &str = "call ended by turn_aborted before token_usage_record";
const NOTE_BEFORE_COMPACTED: &str = "call ended before a compacted event (no token_usage_record was logged)";
const NOTE_EOF: &str = "call has no token_usage_record (end of log)";
const NOTE_COMPACTION_CALL: &str =
    "compaction call: its summary was applied by a following compacted event; subsequent records' request.messages start from replacement_history";

/// Read-only parse of a Codex rollout JSONL file into trace records.
/// Returns an empty vector when the file cannot be read; malformed or unknown
/// lines are skipped.
pub fn parse_codex_rollout(path: &Path) -> Vec<TraceRecord> {
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let fallback_session = path.file_stem().and_then(|stem| stem.to_str()).unwrap_or("").to_string();
    let mut builder = CodexBuilder::new(fallback_session);
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(obj) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        builder.on_record(&obj);
    }
    builder.finish();
    builder.records
}

struct CodexCall {
    ts_ms: u64,
    input_messages: Vec<Value>,
    reasoning: Vec<String>,
    text: Vec<String>,
    tool_calls: Vec<ToolCallView>,
    pending_outputs: HashSet<String>,
    call_names: HashMap<String, String>,
    tool_results: Vec<ToolResultView>,
    usage: Option<TraceUsage>,
}

struct CodexBuilder {
    fallback_session_id: String,
    session_id: Option<String>,
    base_instructions: String,
    model: Option<String>,
    turn_params: Value,
    additional_tools: Vec<Value>,
    last_user_input: Option<String>,
    pending: Vec<Value>,
    current: Option<CodexCall>,
    records: Vec<TraceRecord>,
    /// call_id -> (index of the emitted record, tool name) for outputs that
    /// arrive after the call was closed (newer rollouts log usage first).
    owners: HashMap<String, (usize, String)>,
    /// Most recent call record that a following `compacted` may claim.
    last_call_record: Option<usize>,
    last_call_response_id: Option<String>,
}

impl CodexBuilder {
    fn new(fallback_session_id: String) -> Self {
        Self {
            fallback_session_id,
            session_id: None,
            base_instructions: String::new(),
            model: None,
            turn_params: Value::Null,
            additional_tools: Vec::new(),
            last_user_input: None,
            pending: Vec::new(),
            current: None,
            records: Vec::new(),
            owners: HashMap::new(),
            last_call_record: None,
            last_call_response_id: None,
        }
    }

    fn session_id(&self) -> String {
        self.session_id.clone().unwrap_or_else(|| self.fallback_session_id.clone())
    }

    fn finish(&mut self) {
        self.finish_open(NOTE_EOF);
    }

    fn on_record(&mut self, obj: &Value) {
        let ts_ms = obj.get("timestamp").and_then(parse_timestamp_value).unwrap_or(0);
        let payload = obj.get("payload");
        match obj.get("type").and_then(Value::as_str).unwrap_or("") {
            "session_meta" => self.on_session_meta(payload),
            "turn_context" => self.on_turn_context(payload),
            "token_usage_record" => self.on_token_usage(ts_ms, payload),
            "compacted" => self.on_compacted(ts_ms, payload),
            "response_item" => self.on_response_item(ts_ms, payload),
            "event_msg" if payload.and_then(|p| p.get("type")).and_then(Value::as_str) == Some("turn_aborted") => {
                self.finish_open(NOTE_ABORTED);
            }
            // world_state, inter_agent_communication_metadata and unknown
            // record types carry nothing this view represents.
            _ => {}
        }
    }

    fn on_session_meta(&mut self, payload: Option<&Value>) {
        let Some(payload) = payload else {
            return;
        };
        let id = payload.get("session_id").and_then(Value::as_str).or_else(|| payload.get("id").and_then(Value::as_str));
        if let Some(id) = id.filter(|id| !id.is_empty()) {
            self.session_id = Some(id.to_string());
        }
        let base = match payload.get("base_instructions") {
            Some(Value::String(text)) => Some(text.clone()),
            Some(other) => other.get("text").and_then(Value::as_str).map(str::to_string),
            None => None,
        };
        if let Some(text) = base {
            self.base_instructions = text;
        }
    }

    fn on_turn_context(&mut self, payload: Option<&Value>) {
        let Some(payload) = payload.filter(|p| p.is_object()) else {
            return;
        };
        if let Some(model) = payload.get("model").and_then(Value::as_str) {
            self.model = Some(model.to_string());
        }
        self.turn_params = payload.clone();
    }

    fn open_call(&mut self, ts_ms: u64) {
        if self.current.is_some() {
            return;
        }
        self.last_call_record = None;
        self.last_call_response_id = None;
        self.current = Some(CodexCall {
            ts_ms,
            input_messages: std::mem::take(&mut self.pending),
            reasoning: Vec::new(),
            text: Vec::new(),
            tool_calls: Vec::new(),
            pending_outputs: HashSet::new(),
            call_names: HashMap::new(),
            tool_results: Vec::new(),
            usage: None,
        });
    }

    /// Close the open call if it already issued tool calls and every one of
    /// their outputs has been logged (older rollouts have no per-call usage).
    fn maybe_roll_over(&mut self) {
        let should_close = self.current.as_ref().is_some_and(|call| !call.tool_calls.is_empty() && call.pending_outputs.is_empty());
        if should_close {
            self.finish_open(NOTE_IMPLICIT_CLOSE);
        }
    }

    fn finish_open(&mut self, note: &str) {
        let Some(call) = self.current.take() else {
            return;
        };
        let idx = self.emit_call(call, Some(note), None);
        self.last_call_record = Some(idx);
        self.last_call_response_id = None;
    }

    fn emit_call(&mut self, call: CodexCall, note: Option<&str>, model_override: Option<String>) -> usize {
        let text = call.text.join("\n\n");
        let reasoning = if call.reasoning.is_empty() { None } else { Some(call.reasoning.join("\n\n")) };
        let response = ModelResponse { text, reasoning, reasoning_signature: None, tool_calls: call.tool_calls, finish_reason: None, usage: call.usage };
        let seq = self.records.len() as u64 + 1;
        let record = TraceRecord {
            seq,
            ts_ms: call.ts_ms,
            session_id: self.session_id(),
            source: TraceSource::Codex,
            role: CallRole::Main,
            role_label: None,
            user_input: self.last_user_input.clone(),
            request: Some(ModelRequest {
                model: model_override.or_else(|| self.model.clone()).unwrap_or_default(),
                system: self.base_instructions.clone(),
                messages: call.input_messages,
                tools: self.additional_tools.clone(),
                params: self.turn_params.clone(),
            }),
            response: Some(response),
            tool_results: call.tool_results,
            note: note.map(str::to_string),
        };
        let idx = self.records.len();
        if let Some(response) = &record.response {
            for call in &response.tool_calls {
                if !call.id.is_empty() {
                    self.owners.insert(call.id.clone(), (idx, call.name.clone()));
                }
            }
        }
        self.records.push(record);
        idx
    }

    fn on_response_item(&mut self, ts_ms: u64, payload: Option<&Value>) {
        let Some(p) = payload else {
            return;
        };
        match p.get("type").and_then(Value::as_str).unwrap_or("") {
            "reasoning" => {
                self.maybe_roll_over();
                self.open_call(ts_ms);
                let text = join_content_text(p.get("content"));
                if let Some(call) = &mut self.current {
                    if !text.is_empty() {
                        call.reasoning.push(text);
                    }
                }
            }
            "message" => {
                let role = p.get("role").and_then(Value::as_str).unwrap_or("");
                if role == "assistant" {
                    self.maybe_roll_over();
                    self.open_call(ts_ms);
                    let text = join_content_text(p.get("content"));
                    if let Some(call) = &mut self.current {
                        call.text.push(text);
                    }
                    self.pending.push(sanitize_item(p));
                } else {
                    // A developer/user message after a call whose tool outputs
                    // are all in means the call finished (older rollouts do
                    // not log token_usage_record per call). Close it before
                    // this message can become the next call's user_input.
                    if self.current.as_ref().is_some_and(|call| call.pending_outputs.is_empty()) {
                        self.finish_open(NOTE_CLOSED_BY_MESSAGE);
                    }
                    if role == "user" {
                        let text = join_content_text(p.get("content"));
                        if !text.is_empty() && !is_synthetic_user_text(&text) {
                            self.last_user_input = Some(text);
                        }
                    }
                    self.last_call_record = None;
                    self.last_call_response_id = None;
                    self.pending.push(sanitize_item(p));
                }
            }
            "function_call" | "custom_tool_call" => {
                self.maybe_roll_over();
                self.open_call(ts_ms);
                let call_id = p.get("call_id").and_then(Value::as_str).or_else(|| p.get("id").and_then(Value::as_str)).unwrap_or("").to_string();
                let name = p.get("name").and_then(Value::as_str).unwrap_or("").to_string();
                let arguments = if p.get("type").and_then(Value::as_str) == Some("function_call") {
                    parse_jsonish(p.get("arguments"))
                } else {
                    parse_jsonish(p.get("input"))
                };
                if let Some(call) = &mut self.current {
                    if !call_id.is_empty() {
                        call.pending_outputs.insert(call_id.clone());
                        call.call_names.insert(call_id.clone(), name.clone());
                    }
                    call.tool_calls.push(ToolCallView { id: call_id, name, arguments });
                }
                self.pending.push(sanitize_item(p));
            }
            "function_call_output" | "custom_tool_call_output" => {
                let call_id = p.get("call_id").and_then(Value::as_str).unwrap_or("").to_string();
                let output = output_value_text(p.get("output"));
                self.attach_output(&call_id, output);
                self.pending.push(sanitize_item(p));
            }
            "agent_message" => {
                self.last_call_record = None;
                self.last_call_response_id = None;
                self.pending.push(sanitize_item(p));
            }
            "additional_tools" => {
                if let Some(tools) = p.get("tools").and_then(Value::as_array) {
                    self.additional_tools.extend(tools.iter().cloned());
                }
            }
            // configuration_update and unknown item types are skipped.
            _ => {}
        }
    }

    fn attach_output(&mut self, call_id: &str, output: String) {
        if call_id.is_empty() {
            return;
        }
        if let Some(call) = &mut self.current {
            if call.pending_outputs.remove(call_id) {
                let name = call.call_names.get(call_id).cloned();
                call.tool_results.push(ToolResultView { call_id: call_id.to_string(), name, output, is_error: false });
                return;
            }
        }
        if let Some(&(idx, ref name)) = self.owners.get(call_id) {
            let record = &mut self.records[idx];
            if record.tool_results.iter().all(|result| result.call_id != call_id) {
                record.tool_results.push(ToolResultView { call_id: call_id.to_string(), name: Some(name.clone()), output, is_error: false });
            }
        }
    }

    fn on_token_usage(&mut self, ts_ms: u64, payload: Option<&Value>) {
        let payload = payload.cloned().unwrap_or(Value::Null);
        let usage = payload.get("usage").and_then(parse_codex_usage);
        let model = payload.get("model").and_then(Value::as_str).map(str::to_string);
        let response_id = payload.get("response_id").and_then(Value::as_str).map(str::to_string);
        if let Some(mut call) = self.current.take() {
            if usage.is_some() {
                call.usage = usage;
            }
            let idx = self.emit_call(call, None, model);
            self.last_call_record = Some(idx);
            self.last_call_response_id = response_id;
        } else {
            // No open call: this is an auxiliary request logged only as usage
            // (title generation, compaction summarization, ...).
            let seq = self.records.len() as u64 + 1;
            self.records.push(TraceRecord {
                seq,
                ts_ms,
                session_id: self.session_id(),
                source: TraceSource::Codex,
                role: CallRole::Other,
                role_label: Some("usage_only".to_string()),
                user_input: self.last_user_input.clone(),
                request: None,
                response: Some(ModelResponse { usage, ..ModelResponse::default() }),
                tool_results: Vec::new(),
                note: Some(NOTE_USAGE_ONLY.to_string()),
            });
            self.last_call_record = Some(self.records.len() - 1);
            self.last_call_response_id = response_id;
        }
    }

    fn on_compacted(&mut self, ts_ms: u64, payload: Option<&Value>) {
        let payload = payload.cloned().unwrap_or(Value::Null);
        self.finish_open(NOTE_BEFORE_COMPACTED);

        // Post-compaction conversation window for all later calls.
        let mut replacement: Vec<Value> =
            payload.get("replacement_history").and_then(Value::as_array).map(|items| items.iter().map(sanitize_item).collect()).unwrap_or_default();
        if replacement.is_empty() {
            if let Some(message) = payload.get("message").and_then(Value::as_str).filter(|m| !m.is_empty()) {
                replacement.push(json!({"type": "message", "role": "user", "content": [{"type": "input_text", "text": message}]}));
            }
        }

        let compaction_response_id = payload.get("compaction_response_id").and_then(Value::as_str);
        let mut marked = false;
        if let Some(idx) = self.last_call_record.take() {
            let record = &self.records[idx];
            let usage_only = record.response.as_ref().is_some_and(|r| r.text.is_empty() && r.reasoning.is_none() && r.tool_calls.is_empty());
            let response_matches = match (self.last_call_response_id.as_deref(), compaction_response_id) {
                (Some(a), Some(b)) => a == b,
                _ => !usage_only,
            };
            if !usage_only || response_matches {
                let record = &mut self.records[idx];
                record.role = CallRole::Compaction;
                record.role_label = None;
                append_note(&mut record.note, &format!("{NOTE_COMPACTION_CALL} ({} replacement_history items)", replacement.len()));
                marked = true;
            }
        }
        self.last_call_response_id = None;
        self.pending = replacement;

        if !marked {
            // Keep an unattributable compaction event visible as its own record.
            let latest_usage = payload.get("latest_token_usage_record").and_then(|r| r.get("usage")).and_then(parse_codex_usage);
            let summary = payload.get("message").and_then(Value::as_str).unwrap_or("").to_string();
            let seq = self.records.len() as u64 + 1;
            let note = format!(
                "compacted event with no attributable preceding model call; replacement_history has {} items (applied to subsequent calls)",
                self.pending.len()
            );
            self.records.push(TraceRecord {
                seq,
                ts_ms,
                session_id: self.session_id(),
                source: TraceSource::Codex,
                role: CallRole::Compaction,
                role_label: None,
                user_input: self.last_user_input.clone(),
                request: None,
                response: Some(ModelResponse { text: summary, usage: latest_usage, ..ModelResponse::default() }),
                tool_results: Vec::new(),
                note: Some(note),
            });
            self.last_call_record = None;
        }
    }
}

fn append_note(note: &mut Option<String>, extra: &str) {
    match note {
        Some(existing) if !existing.is_empty() => {
            existing.push_str("; ");
            existing.push_str(extra);
        }
        _ => *note = Some(extra.to_string()),
    }
}

fn sanitize_item(payload: &Value) -> Value {
    let mut item = payload.clone();
    if let Some(map) = item.as_object_mut() {
        map.remove(INTERNAL_KEY);
    }
    item
}

fn join_content_text(content: Option<&Value>) -> String {
    let Some(content) = content else {
        return String::new();
    };
    match content {
        Value::String(text) => text.clone(),
        Value::Array(blocks) => {
            let texts: Vec<&str> = blocks
                .iter()
                .filter_map(|block| match block {
                    Value::String(text) => Some(text.as_str()),
                    other => other.get("text").and_then(Value::as_str),
                })
                .collect();
            texts.join("\n")
        }
        other => other.to_string(),
    }
}

fn is_synthetic_user_text(text: &str) -> bool {
    let trimmed = text.trim_start();
    SYNTHETIC_USER_PREFIXES.iter().any(|prefix| trimmed.starts_with(prefix))
}

fn parse_jsonish(value: Option<&Value>) -> Value {
    match value {
        None | Some(Value::Null) => Value::Null,
        Some(Value::String(raw)) => serde_json::from_str::<Value>(raw).unwrap_or_else(|_| Value::String(raw.clone())),
        Some(other) => other.clone(),
    }
}

fn output_value_text(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    }
}

fn parse_codex_usage(usage: &Value) -> Option<TraceUsage> {
    let obj = usage.as_object()?;
    let get = |key: &str| obj.get(key).and_then(Value::as_u64).unwrap_or(0);
    Some(TraceUsage {
        input_tokens: get("input_tokens"),
        output_tokens: get("output_tokens"),
        cache_read_tokens: get("cached_input_tokens"),
        cache_write_tokens: get("cache_write_input_tokens"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

    fn line(value: Value) -> String {
        serde_json::to_string(&value).unwrap()
    }

    fn write_rollout(dir: &Path, lines: &[String]) {
        fs::write(dir.join("rollout-test.jsonl"), lines.join("\n") + "\n").unwrap();
    }

    fn msg(ts: &str, role: &str, text: &str) -> String {
        line(json!({
            "timestamp": ts, "ordinal": 0, "type": "response_item",
            "payload": {
                "type": "message", "id": format!("msg-{role}"), "role": role,
                "content": [{"type": if role == "assistant" { "output_text" } else { "input_text" }, "text": text}],
                "internal_chat_message_metadata_passthrough": {"turn_id": "turn-1"}
            }
        }))
    }

    fn usage_line(ts: &str, response_id: &str, input: u64, output: u64, cached: u64) -> String {
        line(json!({
            "timestamp": ts, "ordinal": 0, "type": "token_usage_record",
            "payload": {
                "thread_id": "th-1", "turn_id": "turn-1", "session_id": "codex-ses", "response_id": response_id, "model": "gpt-codex",
                "usage": {"input_tokens": input, "cached_input_tokens": cached, "cache_write_input_tokens": 7, "output_tokens": output, "reasoning_output_tokens": 3, "total_tokens": input + output}
            }
        }))
    }

    /// Synthetic newer-format rollout: session_meta, turn_context, developer +
    /// user messages, call 1 (reasoning + message + function_call + usage +
    /// output), call 2 (custom_tool_call + usage + output), call 3 (reasoning +
    /// final message + usage) followed by a compacted event, then a call after
    /// compaction, then a usage-only record, then an older-style implicit call
    /// (no usage) closed by a user message.
    fn newer_fixture() -> Vec<String> {
        vec![
            line(json!({
                "timestamp": "2026-12-28T00:00:00.000Z", "ordinal": 0, "type": "session_meta",
                "payload": {
                    "session_id": "codex-ses", "id": "codex-ses", "cwd": "D:\\work", "model_provider": "openai", "cli_version": "0.99.0",
                    "base_instructions": {"text": "You are Codex.", "provenance": {"type": "model"}}
                }
            })),
            msg("2026-12-28T00:00:01.000Z", "developer", "AGENTS.md says: be careful"),
            msg("2026-12-28T00:00:02.000Z", "user", "<environment_context>\n<cwd>D:\\work</cwd>\n</environment_context>"),
            msg("2026-12-28T00:00:03.000Z", "user", "run the tests"),
            line(json!({
                "timestamp": "2026-12-28T00:00:04.000Z", "ordinal": 1, "type": "turn_context",
                "payload": {"turn_id": "turn-1", "model": "gpt-codex", "effort": "high", "summary": "auto", "cwd": "D:\\work"}
            })),
            // Call 1 items.
            line(json!({
                "timestamp": "2026-12-28T00:00:05.000Z", "ordinal": 2, "type": "response_item",
                "payload": {"type": "reasoning", "id": "rs-1", "summary": [], "content": [{"type": "reasoning_text", "text": "need to run cargo test"}], "encrypted_content": "enc"}
            })),
            msg("2026-12-28T00:00:05.100Z", "assistant", "Running the test suite."),
            line(json!({
                "timestamp": "2026-12-28T00:00:05.200Z", "ordinal": 3, "type": "response_item",
                "payload": {"type": "function_call", "status": "completed", "id": "fc-1", "name": "exec_command", "arguments": "{\"cmd\":\"cargo test\"}", "call_id": "call_1", "internal_chat_message_metadata_passthrough": {"turn_id": "turn-1"}}
            })),
            usage_line("2026-12-28T00:00:05.500Z", "resp_1", 100, 20, 40),
            line(json!({
                "timestamp": "2026-12-28T00:00:06.000Z", "ordinal": 4, "type": "response_item",
                "payload": {"type": "function_call_output", "id": "fco-1", "call_id": "call_1", "output": "20 passed", "internal_chat_message_metadata_passthrough": {"turn_id": "turn-1"}}
            })),
            // Call 2: custom tool with raw text input.
            line(json!({
                "timestamp": "2026-12-28T00:00:07.000Z", "ordinal": 5, "type": "response_item",
                "payload": {"type": "custom_tool_call", "status": "completed", "id": "ctc-1", "call_id": "call_2", "name": "apply_patch", "input": "*** Begin Patch\n*** End Patch"}
            })),
            usage_line("2026-12-28T00:00:07.500Z", "resp_2", 120, 30, 50),
            line(json!({
                "timestamp": "2026-12-28T00:00:08.000Z", "ordinal": 6, "type": "response_item",
                "payload": {"type": "custom_tool_call_output", "id": "ctco-1", "call_id": "call_2", "output": "Done"}
            })),
            // Call 3: final answer, no tool call; then compacted claims it.
            line(json!({
                "timestamp": "2026-12-28T00:00:09.000Z", "ordinal": 7, "type": "response_item",
                "payload": {"type": "reasoning", "id": "rs-3", "summary": [], "content": [{"type": "reasoning_text", "text": "write the handoff"}]}
            })),
            msg("2026-12-28T00:00:09.500Z", "assistant", "Handoff summary text"),
            usage_line("2026-12-28T00:00:10.000Z", "resp_compact", 500, 80, 100),
            line(json!({
                "timestamp": "2026-12-28T00:00:10.500Z", "ordinal": 8, "type": "compacted",
                "payload": {
                    "message": "Another language model started to solve this problem and produced a summary of its thinking process.",
                    "replacement_history": [
                        {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "run the tests"}], "internal_chat_message_metadata_passthrough": {"turn_id": "turn-1"}},
                        {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Another language model started to solve this problem and produced a summary of its thinking process."}]}
                    ],
                    "compaction_response_id": "resp_compact",
                    "window_number": 1,
                    "latest_token_usage_record": {"response_id": "resp_compact", "usage": {"input_tokens": 500, "output_tokens": 80, "cached_input_tokens": 100, "cache_write_input_tokens": 7}}
                }
            })),
            // Call 4 after compaction: its request.messages is the replacement_history.
            line(json!({
                "timestamp": "2026-12-28T00:00:11.000Z", "ordinal": 9, "type": "response_item",
                "payload": {"type": "reasoning", "id": "rs-4", "summary": [], "content": [{"type": "reasoning_text", "text": "continue"}]}
            })),
            msg("2026-12-28T00:00:11.500Z", "assistant", "Continuing after compaction."),
            usage_line("2026-12-28T00:00:12.000Z", "resp_4", 200, 10, 60),
            // Usage-only record (no response items) with a distinct response id.
            usage_line("2026-12-28T00:00:13.000Z", "resp_aux", 5, 1, 0),
            // Older-style call with no token_usage_record: closed by the next user message.
            line(json!({
                "timestamp": "2026-12-28T00:00:14.000Z", "ordinal": 10, "type": "response_item",
                "payload": {"type": "reasoning", "id": "rs-5", "summary": [], "content": [{"type": "reasoning_text", "text": "implicit call thinking"}]}
            })),
            line(json!({
                "timestamp": "2026-12-28T00:00:14.100Z", "ordinal": 11, "type": "response_item",
                "payload": {"type": "function_call", "id": "fc-5", "name": "exec_command", "arguments": "{\"cmd\":\"dir\"}", "call_id": "call_5"}
            })),
            line(json!({
                "timestamp": "2026-12-28T00:00:14.200Z", "ordinal": 12, "type": "response_item",
                "payload": {"type": "function_call_output", "id": "fco-5", "call_id": "call_5", "output": "file.txt"}
            })),
            // turn_aborted closes the implicit call.
            line(
                json!({"timestamp": "2026-12-28T00:00:14.300Z", "ordinal": 13, "type": "event_msg", "payload": {"type": "turn_aborted", "reason": "interrupted"}}),
            ),
            msg("2026-12-28T00:00:15.000Z", "user", "thanks"),
        ]
    }

    #[test]
    fn groups_calls_reconstructs_request_response_usage_and_tool_results() {
        let tmp = TempDir::new("codex_newer");
        write_rollout(tmp.path(), &newer_fixture());
        let records = parse_codex_rollout(&tmp.path().join("rollout-test.jsonl"));
        // Call 1, call 2, call 3 (compaction), call 4, usage-only, implicit call 5.
        assert_eq!(records.len(), 6, "{:#?}", records.iter().map(|r| (&r.role, &r.note)).collect::<Vec<_>>());
        for (i, record) in records.iter().enumerate() {
            assert_eq!(record.seq, i as u64 + 1);
            assert_eq!(record.source, TraceSource::Codex);
            assert_eq!(record.session_id, "codex-ses");
        }

        // ---- Call 1
        let r1 = &records[0];
        assert_eq!(r1.role, CallRole::Main);
        assert_eq!(r1.ts_ms, 1_798_416_005_000);
        assert_eq!(r1.user_input.as_deref(), Some("run the tests"), "environment_context wrapper is not user input");
        assert!(r1.note.is_none());
        let req1 = r1.request.as_ref().unwrap();
        assert_eq!(req1.model, "gpt-codex");
        assert_eq!(req1.system, "You are Codex.");
        assert_eq!(req1.params["effort"], "high");
        assert_eq!(req1.params["model"], "gpt-codex");
        assert!(req1.tools.is_empty());
        // First call sees the conversation items logged before it (minus internal metadata).
        assert_eq!(req1.messages.len(), 3);
        assert_eq!(req1.messages[0]["role"], "developer");
        assert_eq!(req1.messages[0]["content"][0]["text"], "AGENTS.md says: be careful");
        assert!(req1.messages[0].get(INTERNAL_KEY).is_none());
        assert_eq!(req1.messages[1]["role"], "user");
        assert!(req1.messages[1]["content"][0]["text"].as_str().unwrap().starts_with("<environment_context>"));
        assert_eq!(req1.messages[2]["content"][0]["text"], "run the tests");
        let resp1 = r1.response.as_ref().unwrap();
        assert_eq!(resp1.reasoning.as_deref(), Some("need to run cargo test"));
        assert_eq!(resp1.text, "Running the test suite.");
        assert_eq!(resp1.finish_reason, None);
        assert_eq!(resp1.tool_calls, vec![ToolCallView { id: "call_1".into(), name: "exec_command".into(), arguments: json!({"cmd": "cargo test"}) }]);
        assert_eq!(resp1.usage, Some(TraceUsage { input_tokens: 100, output_tokens: 20, cache_read_tokens: 40, cache_write_tokens: 7 }));
        assert_eq!(
            r1.tool_results,
            vec![ToolResultView { call_id: "call_1".into(), name: Some("exec_command".into()), output: "20 passed".into(), is_error: false }]
        );

        // ---- Call 2: delta messages = call 1's assistant message + function_call + its output.
        let r2 = &records[1];
        let req2 = r2.request.as_ref().unwrap();
        assert_eq!(req2.messages.len(), 3);
        assert_eq!(req2.messages[0]["type"], "message");
        assert_eq!(req2.messages[0]["role"], "assistant");
        assert_eq!(req2.messages[0]["content"][0]["text"], "Running the test suite.");
        assert_eq!(req2.messages[1]["type"], "function_call");
        assert_eq!(req2.messages[1]["call_id"], "call_1");
        assert_eq!(req2.messages[1]["arguments"], "{\"cmd\":\"cargo test\"}");
        assert!(req2.messages[1].get(INTERNAL_KEY).is_none());
        assert_eq!(req2.messages[2]["type"], "function_call_output");
        assert_eq!(req2.messages[2]["output"], "20 passed");
        let resp2 = r2.response.as_ref().unwrap();
        assert_eq!(resp2.text, "");
        assert_eq!(resp2.reasoning, None);
        assert_eq!(
            resp2.tool_calls,
            vec![ToolCallView { id: "call_2".into(), name: "apply_patch".into(), arguments: json!("*** Begin Patch\n*** End Patch") }]
        );
        assert_eq!(resp2.usage, Some(TraceUsage { input_tokens: 120, output_tokens: 30, cache_read_tokens: 50, cache_write_tokens: 7 }));
        assert_eq!(
            r2.tool_results,
            vec![ToolResultView { call_id: "call_2".into(), name: Some("apply_patch".into()), output: "Done".into(), is_error: false }]
        );

        // ---- Call 3: claimed by compacted -> Compaction role, replacement_history applied.
        let r3 = &records[2];
        assert_eq!(r3.role, CallRole::Compaction);
        assert_eq!(r3.role_key(), "compaction");
        let resp3 = r3.response.as_ref().unwrap();
        assert_eq!(resp3.text, "Handoff summary text");
        assert_eq!(resp3.reasoning.as_deref(), Some("write the handoff"));
        let note3 = r3.note.as_deref().unwrap();
        assert!(note3.contains("compaction call"), "{note3}");
        assert!(note3.contains("2 replacement_history items"), "{note3}");

        // ---- Call 4: request.messages starts from replacement_history.
        let r4 = &records[3];
        assert_eq!(r4.role, CallRole::Main);
        let req4 = r4.request.as_ref().unwrap();
        assert_eq!(req4.messages.len(), 2);
        assert_eq!(req4.messages[0]["content"][0]["text"], "run the tests");
        assert!(req4.messages[0].get(INTERNAL_KEY).is_none());
        assert!(req4.messages[1]["content"][0]["text"].as_str().unwrap().starts_with("Another language model started"));
        assert_eq!(r4.response.as_ref().unwrap().text, "Continuing after compaction.");
        assert_eq!(r4.response.as_ref().unwrap().usage.unwrap().input_tokens, 200);
        assert!(r4.note.is_none());

        // ---- Usage-only auxiliary call.
        let r5 = &records[4];
        assert_eq!(r5.role, CallRole::Other);
        assert_eq!(r5.role_label.as_deref(), Some("usage_only"));
        assert_eq!(r5.role_key(), "usage_only");
        assert!(r5.request.is_none());
        assert_eq!(r5.note.as_deref(), Some(NOTE_USAGE_ONLY));
        assert_eq!(r5.ts_ms, 1_798_416_013_000);
        assert_eq!(r5.response.as_ref().unwrap().usage, Some(TraceUsage { input_tokens: 5, output_tokens: 1, cache_read_tokens: 0, cache_write_tokens: 7 }));
        assert_eq!(r5.user_input.as_deref(), Some("run the tests"));

        // ---- Implicit call 5 (no token_usage_record), closed by turn_aborted.
        let r6 = &records[5];
        assert_eq!(r6.role, CallRole::Main);
        assert_eq!(r6.note.as_deref(), Some(NOTE_ABORTED));
        assert_eq!(r6.ts_ms, 1_798_416_014_000);
        let req6 = r6.request.as_ref().unwrap();
        // The call opened before its own tool call: the conversation at request
        // time is just call 4's assistant message. Its tool call and output
        // join `pending` for the next call.
        assert_eq!(req6.messages.len(), 1);
        assert_eq!(req6.messages[0]["content"][0]["text"], "Continuing after compaction.");
        let resp6 = r6.response.as_ref().unwrap();
        assert_eq!(resp6.reasoning.as_deref(), Some("implicit call thinking"));
        assert_eq!(resp6.tool_calls, vec![ToolCallView { id: "call_5".into(), name: "exec_command".into(), arguments: json!({"cmd": "dir"}) }]);
        assert_eq!(
            r6.tool_results,
            vec![ToolResultView { call_id: "call_5".into(), name: Some("exec_command".into()), output: "file.txt".into(), is_error: false }]
        );
        assert_eq!(resp6.usage, None);
    }

    #[test]
    fn older_style_rollout_closes_calls_implicitly_and_handles_agent_message_and_additional_tools() {
        let tmp = TempDir::new("codex_older");
        let lines = vec![
            line(json!({
                "timestamp": "2026-11-22T20:00:00.000Z", "type": "session_meta",
                "payload": {"session_id": "old-ses", "base_instructions": "Be concise.", "model_provider": "openai"}
            })),
            line(json!({
                "timestamp": "2026-11-22T20:00:01.000Z", "type": "response_item",
                "payload": {"type": "additional_tools", "id": "at-1", "role": "developer", "tools": [{"type": "namespace", "name": "multi_agent", "description": "", "tools": []}]}
            })),
            line(json!({
                "timestamp": "2026-11-22T20:00:02.000Z", "type": "turn_context",
                "payload": {"model": "old-model", "effort": "medium"}
            })),
            msg("2026-11-22T20:00:03.000Z", "user", "hello old codex"),
            // Call 1: reasoning + assistant text + tool call + output, no usage record.
            line(json!({
                "timestamp": "2026-11-22T20:00:04.000Z", "type": "response_item",
                "payload": {"type": "reasoning", "id": "r1", "summary": [], "content": [{"type": "reasoning_text", "text": "first thought"}]}
            })),
            msg("2026-11-22T20:00:04.100Z", "assistant", "Trying."),
            line(json!({
                "timestamp": "2026-11-22T20:00:04.200Z", "type": "response_item",
                "payload": {"type": "function_call", "name": "exec_command", "arguments": "{\"cmd\":\"ls\"}", "call_id": "c1"}
            })),
            line(json!({
                "timestamp": "2026-11-22T20:00:04.300Z", "type": "response_item",
                "payload": {"type": "function_call_output", "call_id": "c1", "output": "a.txt"}
            })),
            // Call 2 opens on the next reasoning; call 1 was closed implicitly.
            line(json!({
                "timestamp": "2026-11-22T20:00:05.000Z", "type": "response_item",
                "payload": {"type": "reasoning", "id": "r2", "summary": [], "content": [{"type": "reasoning_text", "text": "second thought"}]}
            })),
            msg("2026-11-22T20:00:05.100Z", "assistant", "All done."),
            // A user message closes call 2 (it had no tool calls).
            msg("2026-11-22T20:00:06.000Z", "user", "thanks"),
            // agent_message joins the conversation for the next call.
            line(json!({
                "timestamp": "2026-11-22T20:00:06.500Z", "type": "response_item",
                "payload": {"type": "agent_message", "id": "am-1", "author": "agent", "recipient": "main", "content": [{"type": "input_text", "text": "subagent reporting"}]}
            })),
            line(json!({
                "timestamp": "2026-11-22T20:00:07.000Z", "type": "response_item",
                "payload": {"type": "configuration_update", "reasoning": {"effort": "high"}}
            })),
            line(json!({
                "timestamp": "2026-11-22T20:00:08.000Z", "type": "response_item",
                "payload": {"type": "reasoning", "id": "r3", "summary": [], "content": [{"type": "reasoning_text", "text": "third thought"}]}
            })),
            msg("2026-11-22T20:00:08.100Z", "assistant", "Third answer."),
        ];
        write_rollout(tmp.path(), &lines);
        let records = parse_codex_rollout(&tmp.path().join("rollout-test.jsonl"));
        assert_eq!(records.len(), 3);

        // Call 1: closed implicitly when call 2's reasoning arrived.
        let r1 = &records[0];
        assert_eq!(r1.note.as_deref(), Some(NOTE_IMPLICIT_CLOSE));
        assert_eq!(r1.request.as_ref().unwrap().tools.len(), 1);
        assert_eq!(r1.request.as_ref().unwrap().tools[0]["name"], "multi_agent");
        assert_eq!(r1.request.as_ref().unwrap().messages.len(), 1);
        assert_eq!(r1.request.as_ref().unwrap().messages[0]["content"][0]["text"], "hello old codex");
        assert_eq!(r1.response.as_ref().unwrap().text, "Trying.");
        assert_eq!(r1.response.as_ref().unwrap().reasoning.as_deref(), Some("first thought"));
        assert_eq!(r1.tool_results.len(), 1);
        assert_eq!(r1.tool_results[0].output, "a.txt");

        // Call 2: closed by the next user message (no tool calls at all).
        let r2 = &records[1];
        assert_eq!(r2.note.as_deref(), Some(NOTE_CLOSED_BY_MESSAGE));
        assert_eq!(r2.user_input.as_deref(), Some("hello old codex"));
        let req2 = r2.request.as_ref().unwrap();
        // Delta since call 1: call 1's assistant text, tool call, output.
        assert_eq!(req2.messages.len(), 3);
        assert_eq!(req2.messages[0]["role"], "assistant");
        assert_eq!(req2.messages[1]["type"], "function_call");
        assert_eq!(req2.messages[2]["type"], "function_call_output");
        assert_eq!(r2.response.as_ref().unwrap().text, "All done.");
        assert_eq!(r2.response.as_ref().unwrap().usage, None);
        assert_eq!(req2.model, "old-model");
        assert_eq!(req2.system, "Be concise.");
        assert_eq!(req2.params["effort"], "medium");

        // Call 3: sees the user message + agent_message, and the new user prompt as user_input.
        let r3 = &records[2];
        assert_eq!(r3.user_input.as_deref(), Some("thanks"));
        let req3 = r3.request.as_ref().unwrap();
        assert_eq!(req3.messages.len(), 3);
        assert_eq!(req3.messages[0]["role"], "assistant");
        assert_eq!(req3.messages[0]["content"][0]["text"], "All done.");
        assert_eq!(req3.messages[1]["role"], "user");
        assert_eq!(req3.messages[1]["content"][0]["text"], "thanks");
        assert_eq!(req3.messages[2]["type"], "agent_message");
        assert_eq!(req3.messages[2]["content"][0]["text"], "subagent reporting");
        assert_eq!(r3.response.as_ref().unwrap().text, "Third answer.");
        assert_eq!(r3.note.as_deref(), Some(NOTE_EOF), "final call closed at end of log without a usage record");
    }

    #[test]
    fn compacted_without_attributable_call_becomes_its_own_record() {
        let tmp = TempDir::new("codex_compacted_only");
        let lines = vec![
            line(json!({
                "timestamp": "2026-12-28T00:00:00.000Z", "type": "session_meta",
                "payload": {"id": "ses-c", "base_instructions": {"text": "sys"}}
            })),
            msg("2026-12-28T00:00:01.000Z", "user", "start"),
            line(json!({
                "timestamp": "2026-12-28T00:00:02.000Z", "type": "compacted",
                "payload": {
                    "message": "Handoff wrapper", "replacement_history": [],
                    "compaction_response_id": "resp-x",
                    "latest_token_usage_record": {"usage": {"input_tokens": 9, "output_tokens": 4, "cached_input_tokens": 1, "cache_write_input_tokens": 0}}
                }
            })),
            line(json!({
                "timestamp": "2026-12-28T00:00:03.000Z", "type": "response_item",
                "payload": {"type": "reasoning", "id": "r1", "summary": [], "content": [{"type": "reasoning_text", "text": "after"}]}
            })),
            msg("2026-12-28T00:00:03.500Z", "assistant", "answer"),
            usage_line("2026-12-28T00:00:04.000Z", "resp-y", 10, 2, 0),
        ];
        write_rollout(tmp.path(), &lines);
        let records = parse_codex_rollout(&tmp.path().join("rollout-test.jsonl"));
        assert_eq!(records.len(), 2);
        let compact = &records[0];
        assert_eq!(compact.role, CallRole::Compaction);
        assert!(compact.request.is_none());
        assert_eq!(compact.response.as_ref().unwrap().text, "Handoff wrapper");
        assert_eq!(
            compact.response.as_ref().unwrap().usage,
            Some(TraceUsage { input_tokens: 9, output_tokens: 4, cache_read_tokens: 1, cache_write_tokens: 0 })
        );
        assert!(compact.note.as_deref().unwrap().contains("no attributable preceding model call"));

        // Empty replacement_history falls back to the wrapper message as the next call's window.
        let after = &records[1];
        assert_eq!(after.role, CallRole::Main);
        let req = after.request.as_ref().unwrap();
        assert_eq!(req.messages.len(), 1);
        assert_eq!(req.messages[0]["role"], "user");
        assert_eq!(req.messages[0]["content"][0]["text"], "Handoff wrapper");
        assert_eq!(after.response.as_ref().unwrap().text, "answer");
        assert_eq!(after.note, None);
    }

    #[test]
    fn usage_only_compaction_call_is_marked_by_response_id() {
        let tmp = TempDir::new("codex_usage_compaction");
        let lines = vec![
            line(json!({
                "timestamp": "2026-11-21T20:00:00.000Z", "type": "session_meta",
                "payload": {"id": "ses-u", "base_instructions": "sys"}
            })),
            msg("2026-11-21T20:00:01.000Z", "user", "go"),
            // Normal call closed by its own usage record; its output arrives afterwards.
            line(
                json!({"timestamp": "2026-11-21T20:00:02.000Z", "type": "response_item", "payload": {"type": "reasoning", "id": "r1", "summary": [], "content": [{"type": "reasoning_text", "text": "t"}]}}),
            ),
            line(
                json!({"timestamp": "2026-11-21T20:00:02.100Z", "type": "response_item", "payload": {"type": "custom_tool_call", "name": "exec", "input": "{\"cmd\":\"ls\"}", "call_id": "c1"}}),
            ),
            usage_line("2026-11-21T20:00:02.150Z", "resp_normal", 100, 20, 10),
            line(
                json!({"timestamp": "2026-11-21T20:00:02.200Z", "type": "response_item", "payload": {"type": "custom_tool_call_output", "call_id": "c1", "output": "ok"}}),
            ),
            // Compaction request logged only as usage, then compacted.
            usage_line("2026-11-21T20:00:03.000Z", "resp_compact_only", 1000, 500, 900),
            line(json!({
                "timestamp": "2026-11-21T20:00:03.500Z", "type": "compacted",
                "payload": {
                    "message": "wrapper", "replacement_history": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "summary prompt"}]}],
                    "compaction_response_id": "resp_compact_only"
                }
            })),
        ];
        write_rollout(tmp.path(), &lines);
        let records = parse_codex_rollout(&tmp.path().join("rollout-test.jsonl"));
        assert_eq!(records.len(), 2);
        // The normal call stays Main with its own usage and late-attached tool result.
        let r1 = &records[0];
        assert_eq!(r1.role, CallRole::Main);
        assert_eq!(r1.response.as_ref().unwrap().tool_calls[0].arguments, json!({"cmd": "ls"}));
        assert_eq!(r1.tool_results, vec![ToolResultView { call_id: "c1".into(), name: Some("exec".into()), output: "ok".into(), is_error: false }]);
        assert_eq!(r1.note, None);
        assert_eq!(
            r1.response.as_ref().unwrap().usage,
            Some(TraceUsage { input_tokens: 100, output_tokens: 20, cache_read_tokens: 10, cache_write_tokens: 7 })
        );
        // The usage-only record whose response_id matches compaction_response_id is the compaction call.
        let r2 = &records[1];
        assert_eq!(r2.role, CallRole::Compaction);
        assert_eq!(r2.role_label, None);
        let note = r2.note.as_deref().unwrap();
        assert!(note.contains(NOTE_USAGE_ONLY), "{note}");
        assert!(note.contains("compaction call"), "{note}");
        assert_eq!(r2.response.as_ref().unwrap().usage.unwrap().output_tokens, 500);
    }

    #[test]
    fn usage_only_compaction_without_prior_call_is_marked_compaction() {
        let tmp = TempDir::new("codex_usage_compaction2");
        let lines = vec![
            line(json!({"timestamp": "2026-11-21T20:00:00.000Z", "type": "session_meta", "payload": {"id": "ses-u2", "base_instructions": "sys"}})),
            msg("2026-11-21T20:00:01.000Z", "user", "go"),
            usage_line("2026-11-21T20:00:03.000Z", "resp_c", 100, 50, 20),
            line(json!({
                "timestamp": "2026-11-21T20:00:03.500Z", "type": "compacted",
                "payload": {"message": "wrapper", "replacement_history": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "summary prompt"}]}], "compaction_response_id": "resp_c"}
            })),
        ];
        write_rollout(tmp.path(), &lines);
        let records = parse_codex_rollout(&tmp.path().join("rollout-test.jsonl"));
        // The usage-only record is claimed by compacted and becomes the compaction record.
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].role, CallRole::Compaction);
        assert_eq!(records[0].role_label, None);
        assert!(records[0].note.as_deref().unwrap().contains("compaction call"));
        assert_eq!(records[0].response.as_ref().unwrap().usage.unwrap().output_tokens, 50);
    }

    #[test]
    fn missing_file_and_garbage_lines_are_tolerated() {
        let tmp = TempDir::new("codex_missing");
        assert!(parse_codex_rollout(&tmp.path().join("absent.jsonl")).is_empty());
        let lines = vec![
            "not json".to_string(),
            line(json!({"type": "world_state", "payload": {"full": true}})),
            line(json!({"type": "response_item", "payload": {"type": "reasoning", "content": [{"type": "reasoning_text", "text": "solo"}]}})),
        ];
        write_rollout(tmp.path(), &lines);
        let records = parse_codex_rollout(&tmp.path().join("rollout-test.jsonl"));
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].session_id, "rollout-test");
        assert_eq!(records[0].note.as_deref(), Some(NOTE_EOF));
        assert_eq!(records[0].response.as_ref().unwrap().reasoning.as_deref(), Some("solo"));
        assert_eq!(records[0].request.as_ref().unwrap().system, "");
    }
}
