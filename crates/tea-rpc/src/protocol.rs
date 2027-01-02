use serde::{Deserialize, Serialize};
use tea_protocol::Event;

#[derive(Debug, Clone, Serialize)]
pub struct CommandFrame {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(flatten)]
    pub command: RpcCommand,
}

impl<'de> Deserialize<'de> for CommandFrame {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let mut map = serde_json::Map::<String, serde_json::Value>::deserialize(deserializer)?;
        let cmd_type = map.get("type").and_then(|v| v.as_str()).unwrap_or("").to_string();
        // `user_question_response` / `user_question_cancel` carry the question id
        // in `id` (the same key as the outer request-correlation id), and
        // `team_task_update` / `team_task_comment` carry the task id in `id`;
        // those commands keep `id` for the inner variant and have no outer id.
        let id = if matches!(cmd_type.as_str(), "user_question_response" | "user_question_cancel" | "team_task_update" | "team_task_comment") {
            None
        } else {
            match map.remove("id") {
                Some(serde_json::Value::String(s)) => Some(s),
                None | Some(serde_json::Value::Null) => None,
                Some(_) => return Err(serde::de::Error::custom("invalid type for `id`: expected a string")),
            }
        };
        let command = RpcCommand::deserialize(serde_json::Value::Object(map)).map_err(serde::de::Error::custom)?;
        Ok(CommandFrame { id, command })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RpcCommand {
    GetState,
    GetEvents {
        #[serde(default)]
        after_seq: u64,
        #[serde(default)]
        limit: Option<usize>,
    },
    Prompt {
        text: String,
        /// Optional image attachments (files on disk, saved by the client).
        #[serde(default)]
        images: Vec<tea_protocol::ImageRef>,
    },
    /// Immediately compact the current session history (manual Context "Compact" button).
    Compact,
    Cancel,
    /// Ask a question about the current conversation in a separate side panel.
    /// The side context sees the main conversation (derived from the session
    /// event log) but never modifies it, never writes events to the log and
    /// never calls tools. The outer frame `id` correlates the final
    /// `side_question` response; streamed pieces arrive as `side_question_delta`
    /// records (`{"kind": "text" | "reasoning", "delta": "..."}`).
    SideQuestion {
        text: String,
    },
    /// Cancel the in-flight side question. Acknowledged as
    /// `side_question_cancel`; the side question then completes with its own
    /// `side_question` response carrying the partial answer and
    /// `cancelled: true`.
    SideQuestionCancel,
    /// Clear the in-memory side-question history and cancel any in-flight side
    /// question. Acknowledged as `side_question_reset`.
    SideQuestionReset,
    ApprovalResponse {
        request_id: String,
        decision: String,
        #[serde(default)]
        feedback: Option<String>,
    },
    /// Answer to a `consent_request` (Computer Use per-application consent prompt).
    /// `decision` is `allow_once | allow_session | allow_always | deny`; any other
    /// value is treated as `deny` by the server (fail-closed).
    ConsentResponse {
        request_id: String,
        decision: String,
    },
    /// Answer to a `user_question_request` (from `ask_user_question`). When no
    /// question with this id is currently pending, the answer is queued as a
    /// late answer and delivered on the next model step of a running turn (or
    /// the next turn).
    UserQuestionResponse {
        id: String,
        #[serde(default)]
        selected: Vec<String>,
        #[serde(default)]
        text: Option<String>,
        #[serde(default)]
        cancelled: bool,
    },
    /// Cancel a pending (or timed-out) user question.
    UserQuestionCancel {
        id: String,
    },
    SetPolicyMode {
        mode: String,
    },
    /// Live reasoning-effort switch for subsequent turns. `effort` is
    /// `off | minimal | low | medium | high | xhigh | max | ultra | ultrahigh`
    /// or any custom safe level (lowercase letters/digits/`-`/`_`, ≤32 chars;
    /// `none` is an alias for `off`), or absent/null/`default`/`auto` to reset
    /// to the provider default. Allowed while a turn is running (the running
    /// turn keeps the config it started with).
    SetReasoningEffort {
        #[serde(default)]
        effort: Option<String>,
    },
    /// Live per-turn step budget for subsequent turns (`0` = unlimited, the
    /// default). There is no upper clamp; positive values scale the tool-call
    /// budget as `max_steps * 4`.
    SetMaxSteps {
        max_steps: u32,
    },
    /// Live per-tool-step timeout for subsequent turns, in seconds (`0` = no
    /// limit; clamped 0..=3600). The running turn keeps the config it started
    /// with; the next prompt picks up the new value.
    SetStepTimeout {
        secs: u32,
    },
    /// Live PTC (Programmatic Tool Calling) mode switch for subsequent turns:
    /// when enabled the model sees only `run_code` plus the generated SDK.
    /// The running turn keeps the config it started with.
    SetPtcMode {
        enabled: bool,
    },
    /// Live layout-convention mode switch for subsequent turns:
    /// `off | warn | enforce | fix`. The next turn's system prompt section and
    /// new-file gate use it; the running turn keeps its starting config.
    SetLayoutMode {
        mode: String,
    },
    /// Explicitly acknowledge untrusted content and keep later turns untainted.
    /// This is rejected while a turn is active so an in-flight tainted result
    /// cannot be "cleared" out from under the kernel.
    ClearTaint,
    /// Persisted "always allow" grants for the current workspace.
    ApprovalsList,
    /// Revoke one persisted grant by its 1-based workspace index. With no
    /// index, revoke every persisted grant for the current workspace.
    ApprovalRevoke {
        #[serde(default)]
        index: Option<usize>,
    },
    /// Accept an AI file change (records a `change/accepted` event in the log).
    ChangeAccept {
        path: String,
    },
    /// Put `path` back to what it was before the AI's changes that are not
    /// accepted yet (records `change/reverted`). Without `force` this fails
    /// with `data.code = "other_changes"` if the file also holds changes that
    /// the AI did not make.
    ChangeRevert {
        path: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        force: bool,
    },
    /// Read an artifact (pre-image snapshot / spilled output) by handle;
    /// content is capped at 512 KiB.
    ArtifactRead {
        handle: String,
    },
    /// Orchestrator: list items (durable work themes).
    ItemList,
    ItemCreate {
        title: String,
        #[serde(default)]
        goal: String,
        #[serde(default)]
        brief: String,
        #[serde(default)]
        projects: Vec<String>,
    },
    ItemUpdate {
        item_id: String,
        #[serde(default)]
        title: Option<String>,
        #[serde(default)]
        goal: Option<String>,
        #[serde(default)]
        brief: Option<String>,
        #[serde(default)]
        projects: Option<Vec<String>>,
    },
    ItemDelete {
        item_id: String,
    },
    /// Orchestrator: list tasks (optionally filtered by item).
    TaskList {
        #[serde(default)]
        item_id: Option<String>,
    },
    TaskGet {
        task_id: String,
    },
    /// Dispatch a new task (runs asynchronously; updates stream as `task_update`).
    TaskDispatch {
        prompt: String,
        #[serde(default)]
        item_id: Option<String>,
        #[serde(default)]
        item_title: Option<String>,
        #[serde(default)]
        title: Option<String>,
        /// Git worktree isolation: `Some(true)` requires a git repo with a
        /// commit, `Some(false)` disables, absent → auto when git HEAD exists.
        #[serde(default)]
        isolate: Option<bool>,
    },
    TaskCancel {
        task_id: String,
    },
    TaskPause {
        task_id: String,
    },
    TaskSteer {
        task_id: String,
        text: String,
    },
    /// Remove the git worktree created for an isolated task.
    TaskCleanup {
        task_id: String,
        #[serde(default)]
        force: bool,
        #[serde(default)]
        delete_branch: bool,
    },
    /// Unified diff of a task's worktree (or the main workspace).
    TaskDiff {
        task_id: String,
    },
    /// Apply an isolated task's worktree delta to the clean main workspace.
    TaskApply {
        task_id: String,
    },
    /// Full-text search across this workspace's past session event logs.
    SearchSessions {
        query: String,
        /// Restrict the search to one session id.
        #[serde(default)]
        session: Option<String>,
        /// Restrict matching docs to these fields (`title`, `user`, `assistant`,
        /// `thinking`, `tool_name`, `tool_args`); absent/empty = every field.
        #[serde(default)]
        fields: Option<Vec<String>>,
        /// Maximum number of session hits (clamped by the engine to 1..=500).
        #[serde(default)]
        limit: Option<usize>,
        /// Also return per-document hits for each matching session under `within`.
        #[serde(default)]
        include_within: bool,
    },
    /// Team board: full board snapshot (members, tasks, messages, read cursors).
    TeamSnapshot,
    /// Team board: create a task as `user`.
    TeamTaskCreate {
        title: String,
        #[serde(default)]
        description: String,
        #[serde(default)]
        deps: Vec<String>,
        #[serde(default)]
        priority: Option<String>,
        #[serde(default)]
        tags: Vec<String>,
        #[serde(default)]
        files: Vec<String>,
    },
    /// Team board: update a task with optimistic revision checking. The task id
    /// is the inner `id` (the outer request-correlation id is not used for this
    /// command, matching `user_question_response`).
    TeamTaskUpdate {
        id: String,
        rev: u64,
        #[serde(default)]
        status: Option<String>,
        #[serde(default)]
        claim: bool,
        #[serde(default)]
        release: bool,
        #[serde(default)]
        owner: Option<String>,
        #[serde(default)]
        note: Option<String>,
        #[serde(default)]
        result: Option<String>,
    },
    /// Team board: append a comment to a task. The task id is the inner `id`.
    TeamTaskComment {
        id: String,
        text: String,
    },
    /// Team board: send a direct message (`to = member id`) or broadcast (omit
    /// / `*`) as `user`.
    TeamMessageSend {
        #[serde(default)]
        to: Option<String>,
        text: String,
        #[serde(default)]
        kind: Option<String>,
        #[serde(default)]
        refs: Vec<String>,
    },
    /// Team board: read a teammate's record, owned tasks and recent comments.
    TeamMemberRead {
        member_id: String,
    },
    /// Team board: advance `user`'s message read cursor.
    TeamMarkRead {
        last_seq: u64,
    },
    Shutdown,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RpcOut {
    Response {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        command: String,
        success: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<serde_json::Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
    Event {
        event: Event,
    },
    ApprovalRequest {
        id: String,
        call_id: String,
        tool: String,
        action: String,
        resource: String,
        reason: String,
        preview: String,
        /// False for dynamic/unparseable/sensitive requests: session/always
        /// grants are downgraded to a one-time allow by the kernel.
        #[serde(default = "default_true")]
        rememberable: bool,
        /// False when the request runs code from the repository: an always
        /// grant is downgraded to a session grant by the kernel.
        #[serde(default = "default_true")]
        persistable: bool,
        /// Coarse risk level (`low` | `medium` | `high` | `critical`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        risk: Option<String>,
        /// Unified-diff preview for file-mutating tool calls.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diff: Option<String>,
        /// Present when the request comes from an orchestrated task (as
        /// opposed to the main chat session).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        task_id: Option<String>,
    },
    StreamDelta {
        item_id: String,
        kind: String,
        delta: String,
    },
    /// Orchestrator task snapshot changed (status, tokens, report, ...).
    TaskUpdate {
        task: serde_json::Value,
    },
    /// Streaming text delta from an orchestrated task.
    TaskDelta {
        task_id: String,
        kind: String,
        delta: String,
    },
}

impl RpcOut {
    pub fn ok(id: Option<String>, command: &str, data: Option<serde_json::Value>) -> Self {
        RpcOut::Response { id, command: command.to_string(), success: true, data, error: None }
    }
    pub fn err(id: Option<String>, command: &str, error: impl Into<String>) -> Self {
        RpcOut::Response { id, command: command.to_string(), success: false, data: None, error: Some(error.into()) }
    }
    /// An error that the client can tell from others by its `code`.
    pub fn err_code(id: Option<String>, command: &str, code: &str, error: impl Into<String>) -> Self {
        RpcOut::Response { id, command: command.to_string(), success: false, data: Some(serde_json::json!({"code": code})), error: Some(error.into()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_commands_with_optional_id() {
        let f: CommandFrame = serde_json::from_str(r#"{"id":"req-1","type":"get_state"}"#).unwrap();
        assert_eq!(f.id.as_deref(), Some("req-1"));
        assert_eq!(f.command, RpcCommand::GetState);

        let f: CommandFrame = serde_json::from_str(r#"{"id":"2","type":"prompt","text":"hi"}"#).unwrap();
        assert_eq!(f.command, RpcCommand::Prompt { text: "hi".into(), images: vec![] });
        // Prompt with image attachments (path + media type; media_type defaults to PNG).
        let f: CommandFrame =
            serde_json::from_str(r#"{"type":"prompt","text":"look","images":[{"path":"a.png"},{"path":"b.jpg","media_type":"image/jpeg"}]}"#).unwrap();
        assert_eq!(
            f.command,
            RpcCommand::Prompt {
                text: "look".into(),
                images: vec![tea_protocol::ImageRef::new("a.png", "image/png"), tea_protocol::ImageRef::new("b.jpg", "image/jpeg"),],
            }
        );

        let f: CommandFrame = serde_json::from_str(r#"{"type":"get_events","after_seq":5,"limit":10}"#).unwrap();
        assert_eq!(f.command, RpcCommand::GetEvents { after_seq: 5, limit: Some(10) });

        let f: CommandFrame = serde_json::from_str(r#"{"type":"get_events"}"#).unwrap();
        assert_eq!(f.command, RpcCommand::GetEvents { after_seq: 0, limit: None });

        let f: CommandFrame = serde_json::from_str(r#"{"id":"3","type":"approval_response","request_id":"a1","decision":"allow_once"}"#).unwrap();
        assert_eq!(f.command, RpcCommand::ApprovalResponse { request_id: "a1".into(), decision: "allow_once".into(), feedback: None });
        let f: CommandFrame =
            serde_json::from_str(r#"{"id":"c1","type":"consent_response","request_id":"consent_call_1","decision":"allow_session"}"#).unwrap();
        assert_eq!(f.id.as_deref(), Some("c1"));
        assert_eq!(f.command, RpcCommand::ConsentResponse { request_id: "consent_call_1".into(), decision: "allow_session".into() });
        let f: CommandFrame = serde_json::from_str(r#"{"type":"clear_taint"}"#).unwrap();
        assert_eq!(f.command, RpcCommand::ClearTaint);
        let f: CommandFrame = serde_json::from_str(r#"{"type":"approvals_list"}"#).unwrap();
        assert_eq!(f.command, RpcCommand::ApprovalsList);
        let f: CommandFrame = serde_json::from_str(r#"{"type":"approval_revoke","index":2}"#).unwrap();
        assert_eq!(f.command, RpcCommand::ApprovalRevoke { index: Some(2) });
        let f: CommandFrame = serde_json::from_str(r#"{"type":"approval_revoke"}"#).unwrap();
        assert_eq!(f.command, RpcCommand::ApprovalRevoke { index: None });
        let f: CommandFrame = serde_json::from_str(r#"{"type":"user_question_response","id":"q_c1","selected":["A"]}"#).unwrap();
        assert_eq!(f.command, RpcCommand::UserQuestionResponse { id: "q_c1".into(), selected: vec!["A".into()], text: None, cancelled: false });
        let f: CommandFrame = serde_json::from_str(r#"{"type":"user_question_cancel","id":"q_c1"}"#).unwrap();
        assert_eq!(f.command, RpcCommand::UserQuestionCancel { id: "q_c1".into() });
    }

    #[test]
    fn parses_and_serializes_side_question_commands() {
        // The outer frame id is the correlation id for side questions and
        // their cancel/reset acknowledgements.
        let f: CommandFrame = serde_json::from_str(r#"{"id":"sq1","type":"side_question","text":"why?"}"#).unwrap();
        assert_eq!(f.id.as_deref(), Some("sq1"));
        assert_eq!(f.command, RpcCommand::SideQuestion { text: "why?".into() });

        let f: CommandFrame = serde_json::from_str(r#"{"id":"c1","type":"side_question_cancel"}"#).unwrap();
        assert_eq!(f.id.as_deref(), Some("c1"));
        assert_eq!(f.command, RpcCommand::SideQuestionCancel);

        let f: CommandFrame = serde_json::from_str(r#"{"type":"side_question_reset"}"#).unwrap();
        assert_eq!(f.id, None);
        assert_eq!(f.command, RpcCommand::SideQuestionReset);

        // Missing required fields are rejected.
        assert!(serde_json::from_str::<CommandFrame>(r#"{"type":"side_question"}"#).is_err());

        // Round-trip serialization keeps the snake_case tags.
        let s = serde_json::to_string(&RpcCommand::SideQuestion { text: "why?".into() }).unwrap();
        assert_eq!(s, r#"{"type":"side_question","text":"why?"}"#);
        assert_eq!(serde_json::to_string(&RpcCommand::SideQuestionCancel).unwrap(), r#"{"type":"side_question_cancel"}"#);
        assert_eq!(serde_json::to_string(&RpcCommand::SideQuestionReset).unwrap(), r#"{"type":"side_question_reset"}"#);

        // Streaming delta records carry no correlation id; the final response does.
        let delta = RpcOut::ok(None, "side_question_delta", Some(serde_json::json!({"kind": "text", "delta": "hi"})));
        assert_eq!(
            serde_json::to_value(&delta).unwrap(),
            serde_json::json!({"type": "response", "command": "side_question_delta", "success": true, "data": {"kind": "text", "delta": "hi"}})
        );
        let final_out = RpcOut::ok(Some("sq1".into()), "side_question", Some(serde_json::json!({"answer": "full", "cancelled": false})));
        let v = serde_json::to_value(&final_out).unwrap();
        assert_eq!(v["type"], "response");
        assert_eq!(v["command"], "side_question");
        assert_eq!(v["id"], "sq1");
        assert_eq!(v["success"], true);
        assert_eq!(v["data"]["answer"], "full");
        assert_eq!(v["data"]["cancelled"], false);
        let failed = RpcOut::err(Some("sq2".into()), "side_question", "side question failed: boom");
        let v = serde_json::to_value(&failed).unwrap();
        assert_eq!(v["success"], false);
        assert_eq!(v["command"], "side_question");
        assert_eq!(v["error"], "side question failed: boom");
    }

    #[test]
    fn parses_consent_response_command() {
        for decision in ["allow_once", "allow_session", "allow_always", "deny"] {
            let line = format!(r#"{{"type":"consent_response","request_id":"consent_c1","decision":"{decision}"}}"#);
            let f: CommandFrame = serde_json::from_str(&line).unwrap();
            assert_eq!(f.id, None, "consent_response carries the request id in `request_id`, not the outer id");
            assert_eq!(f.command, RpcCommand::ConsentResponse { request_id: "consent_c1".into(), decision: decision.into() });
        }
        let with_outer: CommandFrame = serde_json::from_str(r#"{"id":"r9","type":"consent_response","request_id":"consent_c1","decision":"deny"}"#).unwrap();
        assert_eq!(with_outer.id.as_deref(), Some("r9"));
        let s = serde_json::to_string(&RpcCommand::ConsentResponse { request_id: "consent_c1".into(), decision: "allow_always".into() }).unwrap();
        assert_eq!(s, r#"{"type":"consent_response","request_id":"consent_c1","decision":"allow_always"}"#);
        // Missing required fields are rejected.
        assert!(serde_json::from_str::<CommandFrame>(r#"{"type":"consent_response","decision":"deny"}"#).is_err());
    }

    #[test]
    fn parses_search_sessions_command() {
        let f: CommandFrame = serde_json::from_str(r#"{"id":"ss1","type":"search_sessions","query":"widget"}"#).unwrap();
        assert_eq!(f.id.as_deref(), Some("ss1"));
        assert_eq!(f.command, RpcCommand::SearchSessions { query: "widget".into(), session: None, fields: None, limit: None, include_within: false });
        let f: CommandFrame = serde_json::from_str(
            r#"{"type":"search_sessions","query":"widget","session":"ses_a","fields":["user","tool_name"],"limit":10,"include_within":true}"#,
        )
        .unwrap();
        assert_eq!(
            f.command,
            RpcCommand::SearchSessions {
                query: "widget".into(),
                session: Some("ses_a".into()),
                fields: Some(vec!["user".into(), "tool_name".into()]),
                limit: Some(10),
                include_within: true,
            }
        );
    }

    #[test]
    fn parses_reasoning_effort_and_max_steps_commands() {
        let f: CommandFrame = serde_json::from_str(r#"{"id":"r1","type":"set_reasoning_effort","effort":"Low"}"#).unwrap();
        assert_eq!(f.id.as_deref(), Some("r1"));
        assert_eq!(f.command, RpcCommand::SetReasoningEffort { effort: Some("Low".into()) });
        let f: CommandFrame = serde_json::from_str(r#"{"type":"set_reasoning_effort","effort":null}"#).unwrap();
        assert_eq!(f.command, RpcCommand::SetReasoningEffort { effort: None });
        let f: CommandFrame = serde_json::from_str(r#"{"type":"set_reasoning_effort"}"#).unwrap();
        assert_eq!(f.command, RpcCommand::SetReasoningEffort { effort: None });
        let f: CommandFrame = serde_json::from_str(r#"{"type":"set_max_steps","max_steps":128}"#).unwrap();
        assert_eq!(f.command, RpcCommand::SetMaxSteps { max_steps: 128 });
        // Round-trip serialization uses the snake_case command tags.
        let s = serde_json::to_string(&RpcCommand::SetReasoningEffort { effort: None }).unwrap();
        assert_eq!(s, r#"{"type":"set_reasoning_effort","effort":null}"#);
        let s = serde_json::to_string(&RpcCommand::SetMaxSteps { max_steps: 64 }).unwrap();
        assert_eq!(s, r#"{"type":"set_max_steps","max_steps":64}"#);
    }

    #[test]
    fn parses_and_serializes_set_step_timeout_command() {
        let f: CommandFrame = serde_json::from_str(r#"{"id":"t1","type":"set_step_timeout","secs":120}"#).unwrap();
        assert_eq!(f.id.as_deref(), Some("t1"));
        assert_eq!(f.command, RpcCommand::SetStepTimeout { secs: 120 });
        let f: CommandFrame = serde_json::from_str(r#"{"type":"set_step_timeout","secs":0}"#).unwrap();
        assert_eq!(f.command, RpcCommand::SetStepTimeout { secs: 0 });
        let s = serde_json::to_string(&RpcCommand::SetStepTimeout { secs: 300 }).unwrap();
        assert_eq!(s, r#"{"type":"set_step_timeout","secs":300}"#);
    }

    #[test]
    fn parses_change_review_and_artifact_commands() {
        let f: CommandFrame = serde_json::from_str(r#"{"id":"c1","type":"change_accept","path":"src/a.rs"}"#).unwrap();
        assert_eq!(f.id.as_deref(), Some("c1"));
        assert_eq!(f.command, RpcCommand::ChangeAccept { path: "src/a.rs".into() });

        let f: CommandFrame = serde_json::from_str(r#"{"id":"c2","type":"change_revert","path":"src\\a.rs"}"#).unwrap();
        assert_eq!(f.id.as_deref(), Some("c2"));
        assert_eq!(f.command, RpcCommand::ChangeRevert { path: "src\\a.rs".into(), force: false });

        let f: CommandFrame = serde_json::from_str(r#"{"id":"c2","type":"change_revert","path":"a.rs","force":true}"#).unwrap();
        assert_eq!(f.command, RpcCommand::ChangeRevert { path: "a.rs".into(), force: true });

        let f: CommandFrame = serde_json::from_str(r#"{"id":"c3","type":"artifact_read","handle":"art_0123"}"#).unwrap();
        assert_eq!(f.id.as_deref(), Some("c3"));
        assert_eq!(f.command, RpcCommand::ArtifactRead { handle: "art_0123".into() });

        assert_eq!(serde_json::to_string(&RpcCommand::ChangeAccept { path: "a.txt".into() }).unwrap(), r#"{"type":"change_accept","path":"a.txt"}"#);
        assert_eq!(
            serde_json::to_string(&RpcCommand::ChangeRevert { path: "a.txt".into(), force: false }).unwrap(),
            r#"{"type":"change_revert","path":"a.txt"}"#
        );
        assert_eq!(serde_json::to_string(&RpcCommand::ArtifactRead { handle: "art_x".into() }).unwrap(), r#"{"type":"artifact_read","handle":"art_x"}"#);
        // Missing required fields are rejected.
        assert!(serde_json::from_str::<CommandFrame>(r#"{"type":"change_accept"}"#).is_err());
        assert!(serde_json::from_str::<CommandFrame>(r#"{"type":"change_revert"}"#).is_err());
        assert!(serde_json::from_str::<CommandFrame>(r#"{"type":"artifact_read"}"#).is_err());
    }

    #[test]
    fn approval_request_out_serializes_optional_risk_and_diff() {
        let out = RpcOut::ApprovalRequest {
            id: "apr-1".into(),
            call_id: "c1".into(),
            tool: "edit".into(),
            action: "fs.write".into(),
            resource: "/ws/a.rs".into(),
            reason: "ask".into(),
            preview: "edit(...)".into(),
            rememberable: true,
            persistable: false,
            risk: Some("low".into()),
            diff: Some("@@ -1,1 +1,1 @@\n-    1| old\n+    1| new".into()),
            task_id: None,
        };
        let v = serde_json::to_value(&out).unwrap();
        assert_eq!(v["type"], "approval_request");
        assert_eq!(v["risk"], "low");
        assert_eq!((&v["rememberable"], &v["persistable"]), (&true.into(), &false.into()));
        assert!(v["diff"].as_str().unwrap().contains("-    1| old"));
        assert!(v.get("task_id").is_none());
        // Optional risk/diff are omitted when absent (back-compat with old hosts).
        let legacy = RpcOut::ApprovalRequest {
            id: "apr-2".into(),
            call_id: "c2".into(),
            tool: "shell".into(),
            action: "shell.exec".into(),
            resource: "echo hi".into(),
            reason: "ask".into(),
            preview: "shell(...)".into(),
            rememberable: false,
            persistable: false,
            risk: None,
            diff: None,
            task_id: None,
        };
        let v = serde_json::to_value(&legacy).unwrap();
        assert!(v.get("risk").is_none());
        assert!(v.get("diff").is_none());
        assert_eq!(v["rememberable"], false);
    }

    #[test]
    fn parses_and_serializes_set_ptc_mode_command() {
        let f: CommandFrame = serde_json::from_str(r#"{"id":"p1","type":"set_ptc_mode","enabled":true}"#).unwrap();
        assert_eq!(f.id.as_deref(), Some("p1"));
        assert_eq!(f.command, RpcCommand::SetPtcMode { enabled: true });
        let f: CommandFrame = serde_json::from_str(r#"{"type":"set_ptc_mode","enabled":false}"#).unwrap();
        assert_eq!(f.command, RpcCommand::SetPtcMode { enabled: false });
        let s = serde_json::to_string(&RpcCommand::SetPtcMode { enabled: true }).unwrap();
        assert_eq!(s, r#"{"type":"set_ptc_mode","enabled":true}"#);
        // Missing `enabled` is rejected (fail-closed parse, no silent default).
        assert!(serde_json::from_str::<CommandFrame>(r#"{"type":"set_ptc_mode"}"#).is_err());
    }

    #[test]
    fn parses_and_serializes_set_layout_mode_command() {
        let f: CommandFrame = serde_json::from_str(r#"{"id":"l1","type":"set_layout_mode","mode":"fix"}"#).unwrap();
        assert_eq!(f.id.as_deref(), Some("l1"));
        assert_eq!(f.command, RpcCommand::SetLayoutMode { mode: "fix".into() });
        let f: CommandFrame = serde_json::from_str(r#"{"type":"set_layout_mode","mode":"off"}"#).unwrap();
        assert_eq!(f.command, RpcCommand::SetLayoutMode { mode: "off".into() });
        let s = serde_json::to_string(&RpcCommand::SetLayoutMode { mode: "enforce".into() }).unwrap();
        assert_eq!(s, r#"{"type":"set_layout_mode","mode":"enforce"}"#);
        assert!(serde_json::from_str::<CommandFrame>(r#"{"type":"set_layout_mode"}"#).is_err());
    }

    #[test]
    fn parses_orchestrator_isolation_cleanup_and_diff_commands() {
        let f: CommandFrame = serde_json::from_str(r#"{"id":"d1","type":"task_dispatch","prompt":"x","item_title":"Inbox","isolate":true}"#).unwrap();
        assert_eq!(
            f.command,
            RpcCommand::TaskDispatch { prompt: "x".into(), item_id: None, item_title: Some("Inbox".into()), title: None, isolate: Some(true) }
        );
        let f: CommandFrame = serde_json::from_str(r#"{"type":"task_dispatch","prompt":"x"}"#).unwrap();
        assert!(matches!(f.command, RpcCommand::TaskDispatch { isolate: None, .. }));
        let f: CommandFrame = serde_json::from_str(r#"{"type":"task_cleanup","task_id":"task_1","delete_branch":true}"#).unwrap();
        assert_eq!(f.command, RpcCommand::TaskCleanup { task_id: "task_1".into(), force: false, delete_branch: true });
        let f: CommandFrame = serde_json::from_str(r#"{"type":"task_diff","task_id":"task_1"}"#).unwrap();
        assert_eq!(f.command, RpcCommand::TaskDiff { task_id: "task_1".into() });
    }

    #[test]
    fn parses_team_commands() {
        let f: CommandFrame = serde_json::from_str(r#"{"id":"s1","type":"team_snapshot"}"#).unwrap();
        assert_eq!(f.id.as_deref(), Some("s1"));
        assert_eq!(f.command, RpcCommand::TeamSnapshot);

        let f: CommandFrame = serde_json::from_str(r#"{"id":"c1","type":"team_task_create","title":"Wire search"}"#).unwrap();
        assert_eq!(f.id.as_deref(), Some("c1"));
        assert_eq!(
            f.command,
            RpcCommand::TeamTaskCreate { title: "Wire search".into(), description: String::new(), deps: vec![], priority: None, tags: vec![], files: vec![] }
        );
        let f: CommandFrame = serde_json::from_str(
            r#"{"id":"c2","type":"team_task_create","title":"T","description":"d","deps":["T-1"],"priority":"high","tags":["bug"],"files":["a.rs"]}"#,
        )
        .unwrap();
        assert_eq!(
            f.command,
            RpcCommand::TeamTaskCreate {
                title: "T".into(),
                description: "d".into(),
                deps: vec!["T-1".into()],
                priority: Some("high".into()),
                tags: vec!["bug".into()],
                files: vec!["a.rs".into()],
            }
        );

        // `team_task_update` / `team_task_comment` carry the task id in `id`, so
        // the outer request-correlation id is absent (like user_question_*).
        let f: CommandFrame = serde_json::from_str(r#"{"type":"team_task_update","id":"T-1","rev":2,"claim":true}"#).unwrap();
        assert_eq!(f.id, None);
        assert_eq!(
            f.command,
            RpcCommand::TeamTaskUpdate { id: "T-1".into(), rev: 2, status: None, claim: true, release: false, owner: None, note: None, result: None }
        );
        let f: CommandFrame =
            serde_json::from_str(r#"{"type":"team_task_update","id":"T-1","rev":3,"status":"done","release":true,"owner":"me","note":"n","result":"ok"}"#)
                .unwrap();
        assert_eq!(
            f.command,
            RpcCommand::TeamTaskUpdate {
                id: "T-1".into(),
                rev: 3,
                status: Some("done".into()),
                claim: false,
                release: true,
                owner: Some("me".into()),
                note: Some("n".into()),
                result: Some("ok".into()),
            }
        );
        let f: CommandFrame = serde_json::from_str(r#"{"type":"team_task_comment","id":"T-1","text":"hello"}"#).unwrap();
        assert_eq!(f.id, None);
        assert_eq!(f.command, RpcCommand::TeamTaskComment { id: "T-1".into(), text: "hello".into() });

        let f: CommandFrame = serde_json::from_str(r#"{"id":"m1","type":"team_message_send","text":"hi"}"#).unwrap();
        assert_eq!(f.id.as_deref(), Some("m1"));
        assert_eq!(f.command, RpcCommand::TeamMessageSend { to: None, text: "hi".into(), kind: None, refs: vec![] });
        let f: CommandFrame =
            serde_json::from_str(r#"{"id":"m2","type":"team_message_send","to":"user","text":"hi","kind":"question","refs":["T-1"]}"#).unwrap();
        assert_eq!(
            f.command,
            RpcCommand::TeamMessageSend { to: Some("user".into()), text: "hi".into(), kind: Some("question".into()), refs: vec!["T-1".into()] }
        );

        let f: CommandFrame = serde_json::from_str(r#"{"id":"r1","type":"team_member_read","member_id":"user"}"#).unwrap();
        assert_eq!(f.command, RpcCommand::TeamMemberRead { member_id: "user".into() });
        let f: CommandFrame = serde_json::from_str(r#"{"id":"r2","type":"team_mark_read","last_seq":7}"#).unwrap();
        assert_eq!(f.command, RpcCommand::TeamMarkRead { last_seq: 7 });

        // Round-trip serialization keeps the snake_case tags.
        let s = serde_json::to_string(&RpcCommand::TeamSnapshot).unwrap();
        assert_eq!(s, r#"{"type":"team_snapshot"}"#);
        let s = serde_json::to_string(&RpcCommand::TeamMarkRead { last_seq: 4 }).unwrap();
        assert_eq!(s, r#"{"type":"team_mark_read","last_seq":4}"#);
    }

    #[test]
    fn serializes_responses_and_events() {
        let r = RpcOut::ok(Some("1".into()), "get_state", Some(serde_json::json!({"ok": true})));
        let s = serde_json::to_string(&r).unwrap();
        assert!(s.contains("\"type\":\"response\""));
        assert!(s.contains("\"id\":\"1\""));

        let mut log = tea_protocol::EventLog::new("ses_rpc");
        log.emit("turn/started", serde_json::json!({"input": "hi"}));
        let out = RpcOut::Event { event: log.events()[0].clone() };
        let s = serde_json::to_string(&out).unwrap();
        assert!(s.contains("\"type\":\"event\""));
        assert!(s.contains("\"kind\"") || s.contains("\"type\":\"turn/started\""));
    }
}
