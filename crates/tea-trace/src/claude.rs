//! Read-only parser for Claude Code session transcripts
//! (`~/.claude/projects/<project>/<session>.jsonl`, Claude Code 2.1.358
//! instrumentation format).
//!
//! # Log records used
//!
//! Claude Code's session JSONL interleaves two layers:
//!
//! * **Conversation records** — `user` (message content blocks `text` /
//!   `tool_result`) and `assistant` (one record per content block: `thinking`
//!   with `signature`, `text`, `tool_use` with `id`/`name`/`input`;
//!   `apiBlockIndex` orders blocks within a response and `requestRef` links the
//!   records to the `api-request` id that produced them; the record's
//!   `message` carries `model`, `stop_reason` and `usage`).
//! * **Request instrumentation** — `api-request-shape` (`shapeHash` →
//!   `{system: [...], tools: [...]}`), `api-request-blob` (content-addressed
//!   message: `hash` → `message`), `api-request` (`id`, `timestamp`,
//!   `shapeHash`, `params`, `base`, `keep`, `tail`, `querySource`, `thread`,
//!   `cacheControl`, `requestDigest`), plus `call-started`, `last-prompt`,
//!   `ai-title`, `tools-used`, `attachment`, ... which are not needed here.
//!
//! # What is reconstructed (and how)
//!
//! * **System prompt & tools**: from the `api-request-shape` named by the
//!   request's `shapeHash`. `request.system` is the shape's system blocks'
//!   text joined with `"\n\n"`; `request.tools` is the shape's `tools` array
//!   verbatim.
//! * **Params**: the request's `params` object verbatim (model, max_tokens,
//!   thinking, output_config, betas, ...). Request-level instrumentation is
//!   added under `params.trace` (`request_id`, `base`, `keep`, `tail`,
//!   `query_source`, `thread`, `cache_control`, `request_digest`,
//!   `echo_wire_tool_inputs`, `version`).
//! * **Wire message list**: each `api-request` addresses the message list the
//!   client sent as `messages = messages(base)[..keep] ++ tail`, where `base`
//!   is the id of an earlier `api-request` in the same file, `keep` is how many
//!   leading messages of that request's list were reused (the cached prefix),
//!   and `tail` is a list of message hashes. A hash resolves to a message via:
//!   1. an `api-request-blob` record with that `hash` (written by Claude Code
//!      for blobs it re-loaded from disk, e.g. after a resume, and for the
//!      first prompt), or
//!   2. a **hash-verified reconstruction** from conversation records: the
//!      assistant message assembled from the `assistant` records that share
//!      `requestRef == base request id`, the user message assembled from the
//!      `tool_result` blocks answering that assistant message's `tool_use`
//!      ids, or a single `tool_result` block message. A candidate is used only
//!      when `sha256(canonical_json(candidate))` equals the referenced hash
//!      (the hash is `sha256` of compact JSON with sorted object keys, UTF-8).
//!
//!   This is decidable and verified: over a full 198 MB local session
//!   (5,832 requests, 30,543 tail references) 99.4% of tail references resolve
//!   this way. Whatever still cannot be resolved (typically a fresh user text
//!   prompt the client wrapped with injected context, whose blob was never
//!   written) stays in the list as a positional placeholder
//!   `{"_tea_trace_unresolved": {"reason": "missing_blob", "blob_hash": "..."}}`
//!   and is described in the record's `note`; the slot count always matches the
//!   real request length so `keep` indices stay aligned.
//! * **Response**: `response.text`, `response.reasoning` (+ first
//!   `signature`), `response.tool_calls` and `response.finish_reason` /
//!   `response.usage` come from the `assistant` records linked by
//!   `requestRef == api-request.id` (blocks ordered by `apiBlockIndex`).
//! * **Tool results**: `tool_result` blocks whose `tool_use_id` matches one of
//!   the request's `tool_use` ids; `output` is the block's `content` string (or
//!   its text blocks joined, non-text blocks kept as JSON).
//! * **`user_input`**: the most recent non-meta `user` record containing only
//!   text blocks before the request.
//! * **`role`**: `querySource` maps `sdk`/`main` → `main`, `compact` →
//!   `compaction`, `sidechain`/`subagent`/`agent` → `subagent`, `planner`,
//!   `verifier`; any other value → `other` with `role_label` = the raw value.
//!   Sidechain assistant records also mark the request `subagent`.
//!
//! # What cannot be reconstructed
//!
//! * A `tail` hash with neither a blob record nor a hash-verified conversation
//!   candidate (see placeholder above). Most often this is a new user prompt
//!   that Claude Code wrapped with system reminders before sending; the raw
//!   user text is still in `user_input`.
//! * `api-request` records that reference a `shapeHash` whose
//!   `api-request-shape` is not in the file (system and tools stay empty and
//!   the note says so).
//! * Requests whose `base` request is not present in the file: the `keep`
//!   prefix slots are placeholders with reason `base_request_missing`.
//! * Transcripts with no instrumentation records at all (older Claude Code
//!   versions, or `subagents/agent-*.jsonl` sidechain transcripts): each
//!   assistant response becomes a response-only record (`request: None`) with
//!   the note [`EXTRA_NOTE`], so the response text, thinking, tool calls and
//!   tool results are still visible.
//! * Non-text, non-thinking, non-tool_use content blocks are not mapped into
//!   `ModelResponse` fields (they remain in the raw wire messages when the
//!   message list is reconstructed).
//! * `call-started` is redundant with the `tool_use` blocks and is not used.
//!
//! # Memory
//!
//! [`parse_claude_transcript`] materializes every record's full message list.
//! That is the real wire payload and can be large for long sessions (message
//! lists are quadratic across a session by nature). For big transcripts use
//! [`ClaudeTranscript::open`] and [`ClaudeTranscript::record`] to materialize
//! one call at a time.

use crate::model::{CallRole, ModelRequest, ModelResponse, ToolCallView, ToolResultView, TraceRecord, TraceSource, TraceUsage};
use crate::time::parse_timestamp_value;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;

/// Note attached to response-only records reconstructed from assistant
/// records that have no `api-request` in the log (legacy or sidechain
/// transcripts).
pub const EXTRA_NOTE: &str =
    "assistant response without a matching api-request record in this log (request payload unavailable; response and tool results only)";

/// Upper bound for `keep` padding when a base request is missing or a log is
/// corrupt; keeps placeholder generation bounded.
const MAX_KEEP_PAD: usize = 10_000;

#[derive(Debug, Default, Clone)]
struct Shape {
    system: Vec<Value>,
    tools: Vec<Value>,
}

#[derive(Debug)]
struct AsstGroup {
    first_pos: usize,
    blocks: Vec<(i64, Vec<Value>)>,
    is_sidechain: bool,
    ts_ms: Option<u64>,
    user_input: Option<String>,
    model: Option<String>,
    stop_reason: Option<String>,
    usage: Option<TraceUsage>,
    response: ModelResponse,
}

#[derive(Debug)]
struct RequestPlan {
    ts_ms: u64,
    base: Option<String>,
    keep: usize,
    tail: Vec<String>,
    role: CallRole,
    role_label: Option<String>,
    user_input: Option<String>,
    model: String,
    system: String,
    tools: Vec<Value>,
    params: Value,
    response: Option<ModelResponse>,
    tool_results: Vec<ToolResultView>,
    shape_missing: Option<String>,
}

#[derive(Debug)]
struct ExtraPlan {
    ts_ms: u64,
    role: CallRole,
    user_input: Option<String>,
    response: ModelResponse,
    tool_results: Vec<ToolResultView>,
}

#[derive(Debug, Clone, Copy)]
enum Entry {
    Request(usize),
    Extra(usize),
}

#[derive(Debug, Clone)]
enum Slot {
    Msg(Value),
    Missing { reason: &'static str, hash: Option<String> },
}

/// Parsed, indexed Claude Code transcript. Holds the raw message table
/// (blobs + hash-verified candidates) and one plan per call; full message lists
/// are materialized on demand by [`ClaudeTranscript::record`].
pub struct ClaudeTranscript {
    session_id: String,
    entries: Vec<Entry>,
    requests: Vec<RequestPlan>,
    request_index: HashMap<String, usize>,
    extras: Vec<ExtraPlan>,
    known: HashMap<String, Value>,
}

impl ClaudeTranscript {
    /// Parse a Claude Code session JSONL file. Only I/O errors are returned;
    /// malformed or unknown lines are skipped.
    pub fn open(path: &Path) -> io::Result<Self> {
        let bytes = fs::read(path)?;
        let text = String::from_utf8_lossy(&bytes);
        let fallback_id = path.file_stem().and_then(|stem| stem.to_str()).unwrap_or("").to_string();
        Ok(Self::from_text(&text, &fallback_id))
    }

    /// Session id: the transcript's `sessionId` (or the `agentId` for a
    /// sidechain subagent transcript that has `agentId` but no `api-request`
    /// records), falling back to the file stem.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Number of records this transcript yields.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True when the transcript yields no records.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Materialize record `index` (0-based) with its full reconstructed
    /// message list. Returns `None` when `index` is out of range.
    pub fn record(&self, index: usize) -> Option<TraceRecord> {
        let entry = *self.entries.get(index)?;
        let seq = index as u64 + 1;
        match entry {
            Entry::Request(ri) => {
                let plan = &self.requests[ri];
                let (messages, mut notes) = self.resolve_messages(ri);
                if let Some(shape_hash) = &plan.shape_missing {
                    notes.push(format!("api-request-shape {shape_hash} is not present in the log (system and tools unavailable)"));
                }
                Some(TraceRecord {
                    seq,
                    ts_ms: plan.ts_ms,
                    session_id: self.session_id.clone(),
                    source: TraceSource::Claude,
                    role: plan.role,
                    role_label: plan.role_label.clone(),
                    user_input: plan.user_input.clone(),
                    request: Some(ModelRequest {
                        model: plan.model.clone(),
                        system: plan.system.clone(),
                        messages,
                        tools: plan.tools.clone(),
                        params: plan.params.clone(),
                    }),
                    response: plan.response.clone(),
                    tool_results: plan.tool_results.clone(),
                    note: join_notes(notes),
                })
            }
            Entry::Extra(xi) => {
                let extra = &self.extras[xi];
                Some(TraceRecord {
                    seq,
                    ts_ms: extra.ts_ms,
                    session_id: self.session_id.clone(),
                    source: TraceSource::Claude,
                    role: extra.role,
                    role_label: None,
                    user_input: extra.user_input.clone(),
                    request: None,
                    response: Some(extra.response.clone()),
                    tool_results: extra.tool_results.clone(),
                    note: Some(EXTRA_NOTE.to_string()),
                })
            }
        }
    }

    /// Materialize all records. For large transcripts prefer
    /// [`ClaudeTranscript::record`] one call at a time.
    pub fn records(&self) -> Vec<TraceRecord> {
        (0..self.entries.len()).filter_map(|index| self.record(index)).collect()
    }

    fn from_text(text: &str, fallback_session_id: &str) -> Self {
        // Pass 1: collect shapes, blobs, assistant block groups, tool results
        // and the user prompts that precede each assistant group.
        let mut shapes: HashMap<String, Shape> = HashMap::new();
        let mut blobs: HashMap<String, Value> = HashMap::new();
        let mut groups: HashMap<String, AsstGroup> = HashMap::new();
        let mut group_order: Vec<String> = Vec::new();
        let mut tool_result_blocks: HashMap<String, Value> = HashMap::new();
        let mut tool_result_order: Vec<Value> = Vec::new();
        let mut session_id: Option<String> = None;
        let mut agent_id: Option<String> = None;
        let mut saw_api_request = false;
        let mut current_user_input: Option<String> = None;

        for (pos, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let Ok(obj) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if session_id.is_none() {
                if let Some(id) = obj.get("sessionId").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    session_id = Some(id.to_string());
                }
            }
            if agent_id.is_none() {
                if let Some(id) = obj.get("agentId").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    agent_id = Some(id.to_string());
                }
            }
            match obj.get("type").and_then(Value::as_str).unwrap_or("") {
                "api-request-shape" => {
                    let (Some(hash), Some(shape)) = (obj.get("shapeHash").and_then(Value::as_str), obj.get("shape")) else {
                        continue;
                    };
                    let system = shape.get("system").and_then(Value::as_array).cloned().unwrap_or_default();
                    let tools = shape.get("tools").and_then(Value::as_array).cloned().unwrap_or_default();
                    shapes.insert(hash.to_string(), Shape { system, tools });
                }
                "api-request-blob" => {
                    let (Some(hash), Some(message)) = (obj.get("hash").and_then(Value::as_str), obj.get("message")) else {
                        continue;
                    };
                    if message.is_object() {
                        blobs.insert(hash.to_string(), message.clone());
                    }
                }
                "api-request" => {
                    saw_api_request = true;
                }
                "assistant" => {
                    let key = match obj.get("requestRef").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        Some(request_ref) => request_ref.to_string(),
                        None => format!("__noref_{pos}"),
                    };
                    if !groups.contains_key(&key) {
                        let message = obj.get("message");
                        let group = AsstGroup {
                            first_pos: pos,
                            blocks: Vec::new(),
                            is_sidechain: obj.get("isSidechain").and_then(Value::as_bool).unwrap_or(false),
                            ts_ms: obj.get("timestamp").and_then(parse_timestamp_value),
                            user_input: current_user_input.clone(),
                            model: message.and_then(|m| m.get("model")).and_then(Value::as_str).map(str::to_string),
                            stop_reason: message.and_then(|m| m.get("stop_reason")).and_then(Value::as_str).map(str::to_string),
                            usage: message.and_then(|m| m.get("usage")).and_then(parse_claude_usage),
                            response: ModelResponse::default(),
                        };
                        group_order.push(key.clone());
                        groups.insert(key.clone(), group);
                    }
                    if let Some(group) = groups.get_mut(&key) {
                        group.is_sidechain |= obj.get("isSidechain").and_then(Value::as_bool).unwrap_or(false);
                        if group.ts_ms.is_none() {
                            group.ts_ms = obj.get("timestamp").and_then(parse_timestamp_value);
                        }
                        if let Some(message) = obj.get("message") {
                            if group.model.is_none() {
                                group.model = message.get("model").and_then(Value::as_str).map(str::to_string);
                            }
                            if group.stop_reason.is_none() {
                                group.stop_reason = message.get("stop_reason").and_then(Value::as_str).map(str::to_string);
                            }
                            if group.usage.is_none() {
                                group.usage = message.get("usage").and_then(parse_claude_usage);
                            }
                            let blocks = message.get("content").and_then(Value::as_array).cloned().unwrap_or_default();
                            let block_index = obj.get("apiBlockIndex").and_then(Value::as_i64).unwrap_or(group.blocks.len() as i64);
                            group.blocks.push((block_index, blocks));
                        }
                    }
                }
                "user" => {
                    if let Some(input) = user_record_text(&obj) {
                        current_user_input = Some(input);
                    }
                    if let Some(blocks) = obj.get("message").and_then(|m| m.get("content")).and_then(Value::as_array) {
                        for block in blocks {
                            if block.get("type").and_then(Value::as_str) != Some("tool_result") {
                                continue;
                            }
                            let Some(id) = block.get("tool_use_id").and_then(Value::as_str) else {
                                continue;
                            };
                            if !tool_result_blocks.contains_key(id) {
                                tool_result_blocks.insert(id.to_string(), block.clone());
                                tool_result_order.push(block.clone());
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        // Hash-verified candidate table: blobs are authoritative; assistant
        // messages and tool-result user messages rebuilt from conversation
        // records join when their content hash matches a referenced hash.
        let mut known: HashMap<String, Value> = blobs;
        for key in &group_order {
            let Some(group) = groups.get_mut(key) else {
                continue;
            };
            group.blocks.sort_by_key(|(block_index, _)| *block_index);
            let content: Vec<Value> = group.blocks.iter().flat_map(|(_, blocks)| blocks.iter().cloned()).collect();
            let candidate = json!({"role": "assistant", "content": content});
            let hash = sha256_hex(candidate.to_string().as_bytes());
            known.entry(hash).or_insert(candidate);
            group.response = build_response(&group.blocks, group.stop_reason.clone(), group.usage);
        }
        for key in &group_order {
            let Some(group) = groups.get(key) else {
                continue;
            };
            let ids: Vec<&str> = group.response.tool_calls.iter().map(|call| call.id.as_str()).collect();
            if ids.is_empty() || ids.iter().any(|id| id.is_empty()) {
                continue;
            }
            let mut blocks = Vec::with_capacity(ids.len());
            let mut complete = true;
            for id in ids {
                match tool_result_blocks.get(id) {
                    Some(block) => blocks.push(block.clone()),
                    None => {
                        complete = false;
                        break;
                    }
                }
            }
            if complete {
                let candidate = json!({"role": "user", "content": blocks});
                let hash = sha256_hex(candidate.to_string().as_bytes());
                known.entry(hash).or_insert(candidate);
            }
        }
        for block in &tool_result_order {
            let candidate = json!({"role": "user", "content": [block.clone()]});
            let hash = sha256_hex(candidate.to_string().as_bytes());
            known.entry(hash).or_insert(candidate);
        }

        // Pass 2: build one plan per api-request (in file order) and one
        // response-only extra per assistant group that no request claimed.
        let mut requests: Vec<RequestPlan> = Vec::new();
        let mut request_index: HashMap<String, usize> = HashMap::new();
        let mut placements: Vec<(usize, Entry)> = Vec::new();
        let mut current_user_input: Option<String> = None;
        for (pos, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let Ok(obj) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            match obj.get("type").and_then(Value::as_str).unwrap_or("") {
                "user" => {
                    if let Some(input) = user_record_text(&obj) {
                        current_user_input = Some(input);
                    }
                }
                "api-request" => {
                    let id = obj.get("id").and_then(Value::as_str).unwrap_or("").to_string();
                    let group = groups.get(&id);
                    let shape_hash = obj.get("shapeHash").and_then(Value::as_str).map(str::to_string);
                    let shape = shape_hash.as_deref().and_then(|hash| shapes.get(hash));
                    let system = shape.map(|s| join_system(&s.system)).unwrap_or_default();
                    let tools = shape.map(|s| s.tools.clone()).unwrap_or_default();
                    let shape_missing = if shape.is_none() { shape_hash } else { None };
                    let mut params = obj.get("params").cloned().unwrap_or(Value::Null);
                    attach_trace_meta(&mut params, &obj);
                    let model =
                        params.get("model").and_then(Value::as_str).map(str::to_string).or_else(|| group.and_then(|g| g.model.clone())).unwrap_or_default();
                    let (role, role_label) = claude_role(obj.get("querySource").and_then(Value::as_str), group.is_some_and(|g| g.is_sidechain));
                    let base = obj.get("base").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
                    let keep = obj.get("keep").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let tail: Vec<String> = obj
                        .get("tail")
                        .and_then(Value::as_array)
                        .map(|items| items.iter().filter_map(|item| item.as_str().map(str::to_string)).collect())
                        .unwrap_or_default();
                    let response = group.map(|g| g.response.clone());
                    let tool_results = attach_tool_results(response.as_ref(), &tool_result_blocks);
                    let idx = requests.len();
                    requests.push(RequestPlan {
                        ts_ms: obj.get("timestamp").and_then(parse_timestamp_value).unwrap_or(0),
                        base,
                        keep,
                        tail,
                        role,
                        role_label,
                        user_input: current_user_input.clone(),
                        model,
                        system,
                        tools,
                        params,
                        response,
                        tool_results,
                        shape_missing,
                    });
                    if !id.is_empty() {
                        request_index.insert(id, idx);
                    }
                    placements.push((pos, Entry::Request(idx)));
                }
                _ => {}
            }
        }

        let mut extras: Vec<ExtraPlan> = Vec::new();
        for key in &group_order {
            if request_index.contains_key(key) {
                continue;
            }
            let Some(group) = groups.get(key) else {
                continue;
            };
            let role = if group.is_sidechain { CallRole::Subagent } else { CallRole::Main };
            extras.push(ExtraPlan {
                ts_ms: group.ts_ms.unwrap_or(0),
                role,
                user_input: group.user_input.clone(),
                tool_results: attach_tool_results(Some(&group.response), &tool_result_blocks),
                response: group.response.clone(),
            });
            placements.push((group.first_pos, Entry::Extra(extras.len() - 1)));
        }
        placements.sort_by_key(|(pos, _)| *pos);
        let entries = placements.into_iter().map(|(_, entry)| entry).collect();

        // Sidechain subagent transcripts carry the parent session's
        // `sessionId`; when no api-request exists and every assistant record
        // is a sidechain, the transcript's own `agentId` is the useful id.
        let all_sidechain = !group_order.is_empty() && group_order.iter().all(|key| groups.get(key).is_some_and(|g| g.is_sidechain));
        let resolved_session_id = if !saw_api_request && all_sidechain {
            agent_id.or(session_id).unwrap_or_else(|| fallback_session_id.to_string())
        } else {
            session_id.unwrap_or_else(|| fallback_session_id.to_string())
        };

        Self { session_id: resolved_session_id, entries, requests, request_index, extras, known }
    }

    /// Resolve the message list of request `ri` by walking its `base` chain and
    /// replaying `keep` / `tail` with the shared message table.
    fn resolve_messages(&self, ri: usize) -> (Vec<Value>, Vec<String>) {
        let mut chain = vec![ri];
        let mut cursor = ri;
        let mut base_missing: Option<String> = None;
        while let Some(base) = self.requests[cursor].base.as_deref() {
            match self.request_index.get(base) {
                Some(&parent) if !chain.contains(&parent) => {
                    chain.push(parent);
                    cursor = parent;
                }
                _ => {
                    base_missing = Some(base.to_string());
                    break;
                }
            }
        }
        chain.reverse();

        let first = &self.requests[chain[0]];
        let mut slots: Vec<Slot> = Vec::new();
        if base_missing.is_some() {
            let pad = first.keep.min(MAX_KEEP_PAD);
            slots.extend(std::iter::repeat_n(Slot::Missing { reason: "base_request_missing", hash: None }, pad));
        }
        for (step, &pi) in chain.iter().enumerate() {
            let plan = &self.requests[pi];
            if step > 0 {
                if plan.keep < slots.len() {
                    slots.truncate(plan.keep);
                } else if plan.keep > slots.len() {
                    let pad = (plan.keep - slots.len()).min(MAX_KEEP_PAD);
                    slots.extend(std::iter::repeat_n(Slot::Missing { reason: "keep_beyond_base", hash: None }, pad));
                }
            }
            for hash in &plan.tail {
                match self.known.get(hash) {
                    Some(message) => slots.push(Slot::Msg(message.clone())),
                    None => slots.push(Slot::Missing { reason: "missing_blob", hash: Some(hash.clone()) }),
                }
            }
        }

        let total = slots.len();
        let mut missing_blobs = 0usize;
        let mut missing_hashes: Vec<String> = Vec::new();
        let mut other_missing = 0usize;
        let mut messages = Vec::with_capacity(total);
        for slot in slots {
            match slot {
                Slot::Msg(message) => messages.push(message),
                Slot::Missing { reason, hash } => {
                    if reason == "missing_blob" {
                        missing_blobs += 1;
                        if let Some(hash) = &hash {
                            if !missing_hashes.contains(hash) {
                                missing_hashes.push(hash.clone());
                            }
                        }
                    } else {
                        other_missing += 1;
                    }
                    let mut inner = Map::new();
                    inner.insert("reason".to_string(), Value::String(reason.to_string()));
                    if let Some(hash) = hash {
                        inner.insert("blob_hash".to_string(), Value::String(hash));
                    }
                    let mut outer = Map::new();
                    outer.insert("_tea_trace_unresolved".to_string(), Value::Object(inner));
                    messages.push(Value::Object(outer));
                }
            }
        }

        let mut notes = Vec::new();
        if let Some(base) = &base_missing {
            notes.push(format!("base request {base} is not present in the log"));
        }
        let unresolved = missing_blobs + other_missing;
        if unresolved > 0 {
            let mut note = format!("messages incomplete: {unresolved} of {total} message slots unresolved");
            if !missing_hashes.is_empty() {
                note.push_str(&format!(" (blobs not present in the log: {})", missing_hashes.join(", ")));
            }
            note.push_str("; unresolved slots are kept as _tea_trace_unresolved placeholders to preserve message positions");
            notes.push(note);
        }
        (messages, notes)
    }
}

/// Read-only parse of a Claude Code session transcript into trace records.
///
/// Returns an empty vector when the file cannot be read. See the module docs
/// for exactly what is reconstructed and what is left as placeholders.
pub fn parse_claude_transcript(path: &Path) -> Vec<TraceRecord> {
    match ClaudeTranscript::open(path) {
        Ok(transcript) => transcript.records(),
        Err(_) => Vec::new(),
    }
}

fn join_notes(notes: Vec<String>) -> Option<String> {
    if notes.is_empty() {
        None
    } else {
        Some(notes.join("; "))
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Text of a human user prompt record: non-meta `user` records whose content
/// is text only (a `tool_result` record is a tool response, not user input).
fn user_record_text(obj: &Value) -> Option<String> {
    if obj.get("isMeta").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let content = obj.get("message")?.get("content")?;
    match content {
        Value::String(text) => (!text.is_empty()).then(|| text.clone()),
        Value::Array(blocks) => {
            if blocks.iter().any(|block| block.get("type").and_then(Value::as_str) != Some("text")) {
                return None;
            }
            let texts: Vec<&str> = blocks.iter().filter_map(|block| block.get("text").and_then(Value::as_str)).filter(|text| !text.is_empty()).collect();
            if texts.is_empty() {
                None
            } else {
                Some(texts.join("\n\n"))
            }
        }
        _ => None,
    }
}

fn parse_claude_usage(usage: &Value) -> Option<TraceUsage> {
    let obj = usage.as_object()?;
    let get = |key: &str| obj.get(key).and_then(Value::as_u64).unwrap_or(0);
    Some(TraceUsage {
        input_tokens: get("input_tokens"),
        output_tokens: get("output_tokens"),
        cache_read_tokens: get("cache_read_input_tokens"),
        cache_write_tokens: get("cache_creation_input_tokens"),
    })
}

fn build_response(blocks: &[(i64, Vec<Value>)], stop_reason: Option<String>, usage: Option<TraceUsage>) -> ModelResponse {
    let mut texts = Vec::new();
    let mut thinkings = Vec::new();
    let mut signature: Option<String> = None;
    let mut tool_calls = Vec::new();
    for (_, record_blocks) in blocks {
        for block in record_blocks {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(text) = block.get("text").and_then(Value::as_str) {
                        texts.push(text.to_string());
                    }
                }
                Some("thinking") => {
                    if let Some(text) = block.get("thinking").and_then(Value::as_str) {
                        thinkings.push(text.to_string());
                    }
                    if signature.is_none() {
                        signature = block.get("signature").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
                    }
                }
                Some("tool_use") => {
                    tool_calls.push(ToolCallView {
                        id: block.get("id").and_then(Value::as_str).unwrap_or("").to_string(),
                        name: block.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
                        arguments: block.get("input").cloned().unwrap_or(Value::Null),
                    });
                }
                _ => {}
            }
        }
    }
    ModelResponse {
        text: texts.join("\n\n"),
        reasoning: if thinkings.is_empty() { None } else { Some(thinkings.join("\n\n")) },
        reasoning_signature: signature,
        tool_calls,
        finish_reason: stop_reason,
        usage,
    }
}

fn join_system(blocks: &[Value]) -> String {
    let mut parts = Vec::new();
    for block in blocks {
        match block {
            Value::String(text) => parts.push(text.clone()),
            other => {
                if let Some(text) = other.get("text").and_then(Value::as_str) {
                    parts.push(text.to_string());
                }
            }
        }
    }
    parts.join("\n\n")
}

fn attach_trace_meta(params: &mut Value, obj: &Value) {
    let mut trace = Map::new();
    let fields = [
        ("id", "request_id"),
        ("base", "base"),
        ("keep", "keep"),
        ("tail", "tail"),
        ("querySource", "query_source"),
        ("thread", "thread"),
        ("cacheControl", "cache_control"),
        ("requestDigest", "request_digest"),
        ("echoWireToolInputs", "echo_wire_tool_inputs"),
        ("version", "version"),
    ];
    for (source, target) in fields {
        if let Some(value) = obj.get(source) {
            trace.insert(target.to_string(), value.clone());
        }
    }
    if params.is_null() {
        *params = Value::Object(Map::new());
    }
    if let Some(map) = params.as_object_mut() {
        map.insert("trace".to_string(), Value::Object(trace));
    }
}

fn claude_role(query_source: Option<&str>, is_sidechain: bool) -> (CallRole, Option<String>) {
    if is_sidechain {
        return (CallRole::Subagent, None);
    }
    match query_source {
        None | Some("") | Some("sdk") | Some("main") => (CallRole::Main, None),
        Some("compact") | Some("compaction") | Some("summarizer") | Some("summarize") => (CallRole::Compaction, None),
        Some("sidechain") | Some("subagent") | Some("agent") | Some("task") => (CallRole::Subagent, None),
        Some("planner") => (CallRole::Planner, None),
        Some("verifier") => (CallRole::Verifier, None),
        Some(other) => (CallRole::Other, Some(other.to_string())),
    }
}

fn attach_tool_results(response: Option<&ModelResponse>, tool_results_by_id: &HashMap<String, Value>) -> Vec<ToolResultView> {
    let Some(response) = response else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for call in &response.tool_calls {
        if call.id.is_empty() {
            continue;
        }
        if let Some(block) = tool_results_by_id.get(&call.id) {
            out.push(ToolResultView {
                call_id: call.id.clone(),
                name: Some(call.name.clone()),
                output: tool_result_output(block.get("content").unwrap_or(&Value::Null)),
                is_error: block.get("is_error").and_then(Value::as_bool).unwrap_or(false),
            });
        }
    }
    out
}

fn tool_result_output(content: &Value) -> String {
    match content {
        Value::String(text) => text.clone(),
        Value::Array(parts) => {
            let mut out = Vec::with_capacity(parts.len());
            for part in parts {
                match part.get("type").and_then(Value::as_str) {
                    Some("text") => out.push(part.get("text").and_then(Value::as_str).unwrap_or("").to_string()),
                    _ => out.push(part.to_string()),
                }
            }
            out.join("\n")
        }
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;

    fn blob_hash(message: &Value) -> String {
        sha256_hex(message.to_string().as_bytes())
    }

    const SESSION: &str = "sess-claude-1";
    const REQ1: &str = "11111111-1111-4111-8111-111111111111";
    const REQ2: &str = "22222222-2222-4222-8222-222222222222";
    const REQ3: &str = "33333333-3333-4333-8333-333333333333";
    const REQ4: &str = "44444444-4444-4444-8444-444444444444";
    const REQ5: &str = "55555555-5555-4555-8555-555555555555";

    fn write_lines(dir: &Path, lines: &[String]) {
        let body = lines.join("\n") + "\n";
        fs::write(dir.join("session.jsonl"), body).unwrap();
    }

    fn line(value: Value) -> String {
        serde_json::to_string(&value).unwrap()
    }

    /// Tiny synthetic 2.1.358-style fixture: shape (2 system blocks + 1 tool),
    /// blobs, two chained requests with hash-reconstructed tail, one degraded
    /// request with a missing blob and missing shape/base, one custom
    /// querySource, plus records the parser must skip.
    fn fixture_lines() -> Vec<String> {
        let user_msg = json!({"role": "user", "content": [{"type": "text", "text": "explain the build"}]});
        let system_msg = json!({"role": "system", "content": "runtime system note"});
        let h_user = blob_hash(&user_msg);
        let h_sys = blob_hash(&system_msg);

        let thinking = json!({"type": "thinking", "thinking": "let me check", "signature": "sig-1"});
        let text = json!({"type": "text", "text": "Checking."});
        let tool_use = json!({"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "cargo test"}});
        let asst_msg = json!({"role": "assistant", "content": [thinking, text, tool_use]});
        let h_asst = blob_hash(&asst_msg);
        let tool_result = json!({"type": "tool_result", "tool_use_id": "toolu_1", "content": "test ok", "is_error": false});
        let tool_result_msg = json!({"role": "user", "content": [tool_result.clone()]});
        let h_tr = blob_hash(&tool_result_msg);
        let missing_hash = "deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef";

        let usage = json!({
            "input_tokens": 10,
            "output_tokens": 5,
            "cache_read_input_tokens": 3,
            "cache_creation_input_tokens": 2,
        });
        let asst_meta = |id: &str, stop: &str| {
            json!({
                "id": id,
                "type": "message",
                "role": "assistant",
                "model": "claude-x",
                "stop_reason": stop,
                "content": [],
                "usage": usage,
            })
        };

        vec![
            // Unknown instrumentation and junk lines are skipped.
            line(json!({"type": "queue-operation", "operation": "enqueue", "timestamp": "2026-12-30T05:14:00.000Z", "sessionId": SESSION})),
            line(json!({"type": "mystery-record", "foo": 1})),
            "{not valid json".to_string(),
            // Shape: 2 system blocks, 1 tool definition.
            line(json!({
                "type": "api-request-shape",
                "sessionId": SESSION,
                "shapeHash": "sh1",
                "timestamp": "2026-12-30T05:14:10.000Z",
                "version": "2.1.358",
                "shape": {
                    "system": [{"type": "text", "text": "sys-a"}, {"type": "text", "text": "sys-b"}],
                    "tools": [{"name": "Bash", "description": "run a command", "input_schema": {"type": "object"}}]
                }
            })),
            // The real user prompt (non-meta, text only).
            line(json!({
                "type": "user", "uuid": "u-prompt", "parentUuid": null, "isSidechain": false,
                "sessionId": SESSION, "timestamp": "2026-12-30T05:14:14.000Z",
                "message": {"role": "user", "content": [{"type": "text", "text": "explain the build"}]}
            })),
            // A meta user record (injected context) must not replace user_input.
            line(json!({
                "type": "user", "uuid": "u-meta", "parentUuid": "u-prompt", "isSidechain": false, "isMeta": true,
                "sessionId": SESSION, "timestamp": "2026-12-30T05:14:14.500Z",
                "message": {"role": "user", "content": "injected context"}
            })),
            // Blobs referenced by request 1.
            line(json!({"type": "api-request-blob", "sessionId": SESSION, "hash": h_user, "message": user_msg})),
            line(json!({"type": "api-request-blob", "sessionId": SESSION, "hash": h_sys, "message": system_msg})),
            // Request 1: first call, base absent, keep 0, tail = 2 blobs.
            line(json!({
                "type": "api-request", "sessionId": SESSION, "id": REQ1, "timestamp": "2026-12-30T05:14:15.664Z",
                "version": "2.1.358", "querySource": "sdk", "shapeHash": "sh1",
                "params": {"model": "claude-x", "max_tokens": 32000, "thinking": {"type": "adaptive"}},
                "thread": {"type": "none"}, "echoWireToolInputs": false, "keep": 0, "tail": [h_user, h_sys],
                "cacheControl": [{"path": ["system", 0], "value": {"type": "ephemeral"}}], "requestDigest": "digest-1"
            })),
            line(json!({"type": "last-prompt", "lastPrompt": "explain the build", "leafUuid": "u-prompt", "sessionId": SESSION})),
            line(json!({"type": "ai-title", "aiTitle": "Build talk", "sessionId": SESSION})),
            // Assistant response 1: three block records sharing requestRef.
            line(json!({
                "type": "assistant", "uuid": "a1", "parentUuid": "u-meta", "isSidechain": false,
                "apiBlockIndex": 0, "requestRef": REQ1, "sessionId": SESSION, "timestamp": "2026-12-30T05:14:16.000Z",
                "message": {"id": "msg-1", "type": "message", "role": "assistant", "model": "claude-x", "stop_reason": "tool_use", "content": [thinking], "usage": usage}
            })),
            line(json!({
                "type": "assistant", "uuid": "a2", "parentUuid": "a1", "isSidechain": false,
                "apiBlockIndex": 1, "requestRef": REQ1, "sessionId": SESSION, "timestamp": "2026-12-30T05:14:16.100Z",
                "message": {"id": "msg-1", "type": "message", "role": "assistant", "model": "claude-x", "stop_reason": "tool_use", "content": [text], "usage": usage}
            })),
            line(json!({
                "type": "assistant", "uuid": "a3", "parentUuid": "a2", "isSidechain": false,
                "apiBlockIndex": 2, "requestRef": REQ1, "sessionId": SESSION, "timestamp": "2026-12-30T05:14:16.200Z",
                "message": {"id": "msg-1", "type": "message", "role": "assistant", "model": "claude-x", "stop_reason": "tool_use", "content": [tool_use], "usage": usage}
            })),
            // call-started is redundant instrumentation (not used by the parser).
            line(
                json!({"type": "call-started", "sessionId": SESSION, "timestamp": "2026-12-30T05:14:16.300Z", "toolUseId": "toolu_1", "name": "Bash", "input": {"command": "cargo test"}, "promptUuid": "u-prompt"}),
            ),
            // Tool result as a user record.
            line(json!({
                "type": "user", "uuid": "u-result", "parentUuid": "a3", "isSidechain": false,
                "sessionId": SESSION, "timestamp": "2026-12-30T05:14:17.000Z",
                "message": {"role": "user", "content": [tool_result]}
            })),
            // Request 2: base = REQ1, keep 2, tail = hash-reconstructed assistant + tool-result messages.
            line(json!({
                "type": "api-request", "sessionId": SESSION, "id": REQ2, "timestamp": "2026-12-30T05:14:20.000Z",
                "version": "2.1.358", "querySource": "sdk", "shapeHash": "sh1", "base": REQ1, "keep": 2,
                "tail": [h_asst, h_tr], "params": {"model": "claude-x", "max_tokens": 32000},
                "thread": {"type": "none"}, "echoWireToolInputs": false, "requestDigest": "digest-2"
            })),
            // Assistant response 2: text-only final answer.
            line(json!({
                "type": "assistant", "uuid": "a4", "parentUuid": "u-result", "isSidechain": false,
                "apiBlockIndex": 0, "requestRef": REQ2, "sessionId": SESSION, "timestamp": "2026-12-30T05:14:21.000Z",
                "message": {"id": "msg-2", "type": "message", "role": "assistant", "model": "claude-x", "stop_reason": "end_turn", "content": [{"type": "text", "text": "All green."}], "usage": {"input_tokens": 40, "output_tokens": 2, "cache_read_input_tokens": 8, "cache_creation_input_tokens": 0}}
            })),
            // Request 3: base = REQ2, keep 4, tail has one blob the log never wrote.
            line(json!({
                "type": "api-request", "sessionId": SESSION, "id": REQ3, "timestamp": "2026-12-30T05:14:25.000Z",
                "version": "2.1.358", "querySource": "sdk", "shapeHash": "sh1", "base": REQ2, "keep": 4,
                "tail": [missing_hash], "params": {"model": "claude-x", "max_tokens": 32000},
                "thread": {"type": "none"}, "echoWireToolInputs": false, "requestDigest": "digest-3"
            })),
            // Request 4: missing base request, unknown shape, compact role.
            line(json!({
                "type": "api-request", "sessionId": SESSION, "id": REQ4, "timestamp": "2026-12-30T05:14:30.000Z",
                "version": "2.1.358", "querySource": "compact", "shapeHash": "sh-missing",
                "base": "99999999-9999-4999-8999-999999999999", "keep": 1, "tail": [h_user],
                "params": {"model": "claude-x", "max_tokens": 8000}
            })),
            // Request 5: custom querySource -> Other + role_label, and an empty tail after base=None.
            line(json!({
                "type": "api-request", "sessionId": SESSION, "id": REQ5, "timestamp": "2026-12-30T05:14:35.000Z",
                "version": "2.1.358", "querySource": "weird-src", "shapeHash": "sh1",
                "keep": 0, "tail": [], "params": {"model": "claude-mini"}
            })),
            // Stray assistant record with no requestRef -> response-only extra.
            line(json!({
                "type": "assistant", "uuid": "a-stray", "parentUuid": "a4", "isSidechain": false,
                "apiBlockIndex": 0, "sessionId": SESSION, "timestamp": "2026-12-30T05:14:40.000Z",
                "message": asst_meta("msg-stray", "end_turn")
            })),
        ]
    }

    #[test]
    fn reconstructs_requests_shapes_messages_response_and_tool_results() {
        let tmp = TempDir::new("claude_full");
        write_lines(tmp.path(), &fixture_lines());
        let transcript = ClaudeTranscript::open(&tmp.path().join("session.jsonl")).unwrap();
        assert_eq!(transcript.session_id(), SESSION);
        // 5 api-requests + 1 stray assistant record (no requestRef -> response-only extra).
        assert_eq!(transcript.len(), 6);
        assert!(!transcript.is_empty());
        let records = transcript.records();
        assert_eq!(records, parse_claude_transcript(&tmp.path().join("session.jsonl")));
        assert_eq!(records.len(), 6);

        // ---- Request 1: blobs resolve the two tail messages.
        let r1 = &records[0];
        assert_eq!(r1.seq, 1);
        assert_eq!(r1.source, TraceSource::Claude);
        assert_eq!(r1.session_id, SESSION);
        assert_eq!(r1.role, CallRole::Main);
        assert_eq!(r1.role_key(), "main");
        assert_eq!(r1.ts_ms, 1_798_607_655_664);
        assert_eq!(r1.user_input.as_deref(), Some("explain the build"));
        assert!(r1.note.is_none(), "fully resolved request has no note: {:?}", r1.note);
        let req = r1.request.as_ref().unwrap();
        assert_eq!(req.model, "claude-x");
        assert_eq!(req.system, "sys-a\n\nsys-b");
        assert_eq!(req.tools, vec![json!({"name": "Bash", "description": "run a command", "input_schema": {"type": "object"}})]);
        assert_eq!(
            req.messages,
            vec![
                json!({"role": "user", "content": [{"type": "text", "text": "explain the build"}]}),
                json!({"role": "system", "content": "runtime system note"}),
            ]
        );
        // Raw params are kept and request instrumentation is attached under trace.
        assert_eq!(req.params["model"], "claude-x");
        assert_eq!(req.params["max_tokens"], 32000);
        assert_eq!(req.params["thinking"]["type"], "adaptive");
        assert_eq!(req.params["trace"]["request_id"], REQ1);
        assert_eq!(req.params["trace"]["keep"], 0);
        assert_eq!(req.params["trace"]["query_source"], "sdk");
        assert_eq!(req.params["trace"]["cache_control"][0]["path"], json!(["system", 0]));
        assert_eq!(req.params["trace"]["request_digest"], "digest-1");
        assert!(req.params["trace"].get("base").is_none());

        let resp = r1.response.as_ref().unwrap();
        assert_eq!(resp.text, "Checking.");
        assert_eq!(resp.reasoning.as_deref(), Some("let me check"));
        assert_eq!(resp.reasoning_signature.as_deref(), Some("sig-1"));
        assert_eq!(resp.finish_reason.as_deref(), Some("tool_use"));
        assert_eq!(resp.tool_calls, vec![ToolCallView { id: "toolu_1".into(), name: "Bash".into(), arguments: json!({"command": "cargo test"}) }]);
        assert_eq!(resp.usage, Some(TraceUsage { input_tokens: 10, output_tokens: 5, cache_read_tokens: 3, cache_write_tokens: 2 }));
        assert_eq!(r1.tool_results, vec![ToolResultView { call_id: "toolu_1".into(), name: Some("Bash".into()), output: "test ok".into(), is_error: false }]);

        // ---- Request 2: base/keep prefix + hash-verified assistant & tool-result messages.
        let r2 = &records[1];
        assert_eq!(r2.seq, 2);
        assert!(r2.note.is_none(), "hash-verified reconstruction is complete: {:?}", r2.note);
        let req2 = r2.request.as_ref().unwrap();
        assert_eq!(req2.messages.len(), 4);
        assert_eq!(req2.messages[0], req.messages[0]);
        assert_eq!(req2.messages[1], req.messages[1]);
        assert_eq!(req2.messages[2]["role"], "assistant");
        assert_eq!(req2.messages[2]["content"][0]["type"], "thinking");
        assert_eq!(req2.messages[2]["content"][1]["text"], "Checking.");
        assert_eq!(req2.messages[2]["content"][2]["name"], "Bash");
        assert_eq!(
            req2.messages[3],
            json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": "test ok", "is_error": false}]})
        );
        assert_eq!(req2.params["trace"]["base"], REQ1);
        assert_eq!(req2.params["trace"]["keep"], 2);
        assert_eq!(
            req2.params["trace"]["tail"],
            json!([
                blob_hash(&json!({"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "let me check", "signature": "sig-1"},
                    {"type": "text", "text": "Checking."},
                    {"type": "tool_use", "id": "toolu_1", "name": "Bash", "input": {"command": "cargo test"}}
                ]})),
                blob_hash(&json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_1", "content": "test ok", "is_error": false}]}))
            ])
        );
        let resp2 = r2.response.as_ref().unwrap();
        assert_eq!(resp2.text, "All green.");
        assert!(resp2.reasoning.is_none());
        assert!(resp2.tool_calls.is_empty());
        assert_eq!(resp2.finish_reason.as_deref(), Some("end_turn"));
        assert_eq!(resp2.usage, Some(TraceUsage { input_tokens: 40, output_tokens: 2, cache_read_tokens: 8, cache_write_tokens: 0 }));
        assert!(r2.tool_results.is_empty());

        // ---- Request 3: keeps the 4 resolved messages aligned, last slot is a placeholder.
        let r3 = &records[2];
        let req3 = r3.request.as_ref().unwrap();
        assert_eq!(req3.messages.len(), 5);
        assert_eq!(&req3.messages[..4], &req2.messages[..]);
        assert_eq!(
            req3.messages[4],
            json!({"_tea_trace_unresolved": {"reason": "missing_blob", "blob_hash": "deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef"}})
        );
        let note3 = r3.note.as_deref().unwrap();
        assert!(note3.contains("messages incomplete: 1 of 5 message slots unresolved"), "{note3}");
        assert!(note3.contains("deadbeefdeadbeef"), "{note3}");
        assert!(r3.response.is_none(), "request 3 has no assistant records");

        // ---- Request 4: missing base + missing shape + compact role.
        let r4 = &records[3];
        assert_eq!(r4.role, CallRole::Compaction);
        assert_eq!(r4.role_key(), "compaction");
        let req4 = r4.request.as_ref().unwrap();
        assert!(req4.system.is_empty());
        assert!(req4.tools.is_empty());
        assert_eq!(req4.messages.len(), 2);
        assert_eq!(req4.messages[0], json!({"_tea_trace_unresolved": {"reason": "base_request_missing"}}));
        assert_eq!(req4.messages[1]["role"], "user");
        let note4 = r4.note.as_deref().unwrap();
        assert!(note4.contains("base request 99999999-9999-4999-8999-999999999999 is not present in the log"), "{note4}");
        assert!(note4.contains("api-request-shape sh-missing is not present in the log"), "{note4}");
        assert!(note4.contains("1 of 2 message slots unresolved"), "{note4}");

        // ---- Request 5: custom querySource -> Other with role_label; empty messages.
        let r5 = &records[4];
        assert_eq!(r5.role, CallRole::Other);
        assert_eq!(r5.role_label.as_deref(), Some("weird-src"));
        assert_eq!(r5.role_key(), "weird-src");
        let req5 = r5.request.as_ref().unwrap();
        assert_eq!(req5.model, "claude-mini");
        assert!(req5.messages.is_empty());
        assert!(r5.note.is_none());

        // ---- Extra: assistant record with no matching api-request.
        let extra = &records[5];
        assert_eq!(extra.seq, 6);
        assert!(extra.request.is_none());
        assert_eq!(extra.role, CallRole::Main);
        assert_eq!(extra.note.as_deref(), Some(EXTRA_NOTE));
        assert!(extra.user_input.is_some());
        assert_eq!(extra.response.as_ref().unwrap().text, "");
        assert_eq!(extra.response.as_ref().unwrap().finish_reason.as_deref(), Some("end_turn"));

        // ---- Lazy API agrees with the full parse, record by record.
        for (index, full) in records.iter().enumerate() {
            assert_eq!(transcript.record(index).as_ref(), Some(full), "lazy record {index} differs");
        }
        assert!(transcript.record(records.len()).is_none());
    }

    #[test]
    fn legacy_transcript_without_instrumentation_yields_response_records() {
        let tmp = TempDir::new("claude_legacy");
        let lines = [
            line(json!({
                "type": "user", "uuid": "u1", "isSidechain": false, "sessionId": "legacy-ses", "timestamp": "2026-12-30T05:00:00.000Z",
                "message": {"role": "user", "content": [{"type": "text", "text": "fix the failing test"}]}
            })),
            line(json!({
                "type": "assistant", "uuid": "a1", "isSidechain": false, "apiBlockIndex": 0, "requestRef": "legacy-req-1",
                "sessionId": "legacy-ses", "timestamp": "2026-12-30T05:00:01.000Z",
                "message": {"id": "m1", "role": "assistant", "model": "claude-old", "stop_reason": "tool_use", "content": [{"type": "thinking", "thinking": "need the test output", "signature": "s"}], "usage": {"input_tokens": 5, "output_tokens": 2, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}}
            })),
            line(json!({
                "type": "assistant", "uuid": "a2", "isSidechain": false, "apiBlockIndex": 1, "requestRef": "legacy-req-1",
                "sessionId": "legacy-ses", "timestamp": "2026-12-30T05:00:01.100Z",
                "message": {"id": "m1", "role": "assistant", "model": "claude-old", "stop_reason": "tool_use", "content": [{"type": "tool_use", "id": "toolu_9", "name": "Read", "input": {"path": "a.rs"}}], "usage": {"input_tokens": 5, "output_tokens": 2, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}}
            })),
            line(json!({
                "type": "user", "uuid": "u2", "isSidechain": false, "sessionId": "legacy-ses", "timestamp": "2026-12-30T05:00:02.000Z",
                "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "toolu_9", "content": [{"type": "text", "text": "file body"}], "is_error": true}]}
            })),
        ];
        fs::write(tmp.path().join("session.jsonl"), lines.join("\n") + "\n").unwrap();
        let records = parse_claude_transcript(&tmp.path().join("session.jsonl"));
        assert_eq!(records.len(), 1);
        let rec = &records[0];
        assert_eq!(rec.source, TraceSource::Claude);
        assert_eq!(rec.session_id, "legacy-ses");
        assert_eq!(rec.role, CallRole::Main);
        assert_eq!(rec.user_input.as_deref(), Some("fix the failing test"));
        assert!(rec.request.is_none());
        assert_eq!(rec.note.as_deref(), Some(EXTRA_NOTE));
        let resp = rec.response.as_ref().unwrap();
        assert_eq!(resp.reasoning.as_deref(), Some("need the test output"));
        assert_eq!(resp.reasoning_signature.as_deref(), Some("s"));
        assert_eq!(resp.finish_reason.as_deref(), Some("tool_use"));
        assert_eq!(resp.tool_calls, vec![ToolCallView { id: "toolu_9".into(), name: "Read".into(), arguments: json!({"path": "a.rs"}) }]);
        assert_eq!(rec.tool_results, vec![ToolResultView { call_id: "toolu_9".into(), name: Some("Read".into()), output: "file body".into(), is_error: true }]);
        assert_eq!(rec.ts_ms, 1_798_606_801_000);
    }

    #[test]
    fn sidechain_subagent_transcript_uses_agent_id_and_subagent_role() {
        let tmp = TempDir::new("claude_subagent");
        let lines = [
            line(json!({"type": "fork-context-ref", "agentId": "agent-abc", "parentSessionId": "parent-xyz", "contextLength": 12})),
            line(json!({
                "type": "assistant", "uuid": "sa1", "isSidechain": true, "agentId": "agent-abc", "apiBlockIndex": 0, "requestRef": "sub-req-1",
                "sessionId": "parent-xyz", "timestamp": "2026-12-30T06:00:00.000Z",
                "message": {"id": "sm1", "role": "assistant", "model": "claude-sub", "stop_reason": "end_turn", "content": [{"type": "text", "text": "subagent done"}], "usage": {"input_tokens": 1, "output_tokens": 1, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0}}
            })),
        ];
        fs::write(tmp.path().join("agent-abc.jsonl"), lines.join("\n") + "\n").unwrap();
        let records = parse_claude_transcript(&tmp.path().join("agent-abc.jsonl"));
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].session_id, "agent-abc");
        assert_eq!(records[0].role, CallRole::Subagent);
        assert_eq!(records[0].role_key(), "subagent");
        assert_eq!(records[0].response.as_ref().unwrap().text, "subagent done");
        assert!(records[0].request.is_none());
    }

    #[test]
    fn missing_file_and_empty_file_yield_no_records() {
        let tmp = TempDir::new("claude_missing");
        assert!(parse_claude_transcript(&tmp.path().join("absent.jsonl")).is_empty());
        fs::write(tmp.path().join("empty.jsonl"), "").unwrap();
        assert!(parse_claude_transcript(&tmp.path().join("empty.jsonl")).is_empty());
        let transcript = ClaudeTranscript::open(&tmp.path().join("empty.jsonl")).unwrap();
        assert!(transcript.is_empty());
        assert_eq!(transcript.session_id(), "empty");
    }
}
