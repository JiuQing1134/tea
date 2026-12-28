use serde::{Deserialize, Serialize};
use tea_protocol::Event;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandFrame {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(flatten)]
    pub command: RpcCommand,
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
    ApprovalResponse {
        request_id: String,
        decision: String,
        #[serde(default)]
        feedback: Option<String>,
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
    /// Live per-turn step budget for subsequent turns (clamped 1..=2000; the
    /// tool-call budget scales with it).
    SetMaxSteps {
        max_steps: u32,
    },
    /// Live per-tool-step timeout for subsequent turns, in seconds (`0` = no
    /// limit; clamped 0..=3600). The running turn keeps the config it started
    /// with; the next prompt picks up the new value.
    SetStepTimeout {
        secs: u32,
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
        let f: CommandFrame = serde_json::from_str(r#"{"type":"clear_taint"}"#).unwrap();
        assert_eq!(f.command, RpcCommand::ClearTaint);
        let f: CommandFrame = serde_json::from_str(r#"{"type":"approvals_list"}"#).unwrap();
        assert_eq!(f.command, RpcCommand::ApprovalsList);
        let f: CommandFrame = serde_json::from_str(r#"{"type":"approval_revoke","index":2}"#).unwrap();
        assert_eq!(f.command, RpcCommand::ApprovalRevoke { index: Some(2) });
        let f: CommandFrame = serde_json::from_str(r#"{"type":"approval_revoke"}"#).unwrap();
        assert_eq!(f.command, RpcCommand::ApprovalRevoke { index: None });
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
