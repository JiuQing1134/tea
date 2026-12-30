//! Public board data types, validation limits and [`TeamError`].

use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;
use std::fmt;

/// Maximum length of a task title in Unicode scalar values.
pub const MAX_TITLE_CHARS: usize = 200;
/// Maximum length of a task description in bytes (16 KiB).
pub const MAX_DESCRIPTION_BYTES: usize = 16 * 1024;
/// Maximum length of a comment or message body in bytes (8 KiB).
pub const MAX_TEXT_BYTES: usize = 8 * 1024;
/// Maximum number of items in `deps`, `tags` or `files`.
pub const MAX_LIST_ITEMS: usize = 32;
/// Maximum length of one `deps` / `tags` / `files` entry in Unicode scalar values.
pub const MAX_LIST_ITEM_CHARS: usize = 200;
/// Maximum length of a task `result` in bytes (16 KiB).
pub const MAX_RESULT_BYTES: usize = 16 * 1024;
/// Maximum length of a member id in Unicode scalar values.
pub const MAX_MEMBER_ID_CHARS: usize = 200;
/// Maximum length of a member display name in Unicode scalar values.
pub const MAX_MEMBER_NAME_CHARS: usize = 200;
/// Maximum length of free-form member fields (`note`, `context_summary`,
/// `branch`, `worktree`, session ids) in bytes (16 KiB).
pub const MAX_MEMBER_FIELD_BYTES: usize = 16 * 1024;

/// Message kinds accepted by [`Board::message_send`](crate::Board::message_send);
/// an empty kind defaults to `"note"`.
pub const MESSAGE_KINDS: [&str; 5] = ["note", "question", "answer", "status", "nudge"];

/// Lifecycle/activity state of a team member.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum MemberStatus {
    /// Available, not currently executing work.
    Idle,
    /// Actively executing a task.
    Working,
    /// Blocked on an approval prompt.
    WaitingApproval,
    /// Blocked on a dependency or external condition.
    Blocked,
    /// Disconnected or left the team.
    Offline,
}

impl MemberStatus {
    /// Canonical snake_case wire string.
    pub fn as_str(self) -> &'static str {
        match self {
            MemberStatus::Idle => "idle",
            MemberStatus::Working => "working",
            MemberStatus::WaitingApproval => "waiting_approval",
            MemberStatus::Blocked => "blocked",
            MemberStatus::Offline => "offline",
        }
    }

    /// Parse a canonical snake_case status; `None` for unknown strings.
    #[allow(clippy::should_implement_trait)] // inherent Option-returning helper requested by the API surface
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "idle" => Some(MemberStatus::Idle),
            "working" => Some(MemberStatus::Working),
            "waiting_approval" => Some(MemberStatus::WaitingApproval),
            "blocked" => Some(MemberStatus::Blocked),
            "offline" => Some(MemberStatus::Offline),
            _ => None,
        }
    }
}

impl fmt::Display for MemberStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for MemberStatus {
    type Err = TeamError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        MemberStatus::from_str(s).ok_or_else(|| TeamError::Invalid(format!("unknown member status `{s}`")))
    }
}

/// Lifecycle state of a board task.
///
/// `Done` and `Cancelled` are terminal: `task_update` rejects changes to a
/// terminal task from normal actors, and only [`USER_MEMBER`](crate::USER_MEMBER)
/// may reopen it (to `Todo` or `InProgress`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    /// Not started.
    Todo,
    /// Claimed and being worked on.
    InProgress,
    /// Waiting on something external.
    Blocked,
    /// Ready for review.
    Review,
    /// Completed.
    Done,
    /// Abandoned without completion.
    Cancelled,
}

impl TaskStatus {
    /// Canonical snake_case wire string.
    pub fn as_str(self) -> &'static str {
        match self {
            TaskStatus::Todo => "todo",
            TaskStatus::InProgress => "in_progress",
            TaskStatus::Blocked => "blocked",
            TaskStatus::Review => "review",
            TaskStatus::Done => "done",
            TaskStatus::Cancelled => "cancelled",
        }
    }

    /// Parse a canonical snake_case status; `None` for unknown strings.
    #[allow(clippy::should_implement_trait)] // inherent Option-returning helper requested by the API surface
    pub fn from_str(s: &str) -> Option<Self> {
        match s {
            "todo" => Some(TaskStatus::Todo),
            "in_progress" => Some(TaskStatus::InProgress),
            "blocked" => Some(TaskStatus::Blocked),
            "review" => Some(TaskStatus::Review),
            "done" => Some(TaskStatus::Done),
            "cancelled" => Some(TaskStatus::Cancelled),
            _ => None,
        }
    }
}

impl fmt::Display for TaskStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::str::FromStr for TaskStatus {
    type Err = TeamError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        TaskStatus::from_str(s).ok_or_else(|| TeamError::Invalid(format!("unknown task status `{s}`")))
    }
}

/// A member of the team board (explicitly joined or observed).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Member {
    /// Unique member id (also used as event `actor`).
    pub member_id: String,
    /// Agent vendor / kind (e.g. `tea`, `claude`, `codex`, `observed`).
    pub vendor: String,
    /// Display name.
    pub name: String,
    /// Whether the member is attached as a full participant (`false` for
    /// auto-joined observed actors).
    pub attached: bool,
    /// Current activity status.
    pub status: MemberStatus,
    /// Task id or short description the member is currently working on.
    pub current_task: Option<String>,
    /// Free-form scratch note.
    pub note: Option<String>,
    /// Compact summary of the member's working context.
    pub context_summary: Option<String>,
    /// Git branch checked out by the member's workspace.
    pub branch: Option<String>,
    /// Git worktree path used by the member.
    pub worktree: Option<String>,
    /// Session key (vendor-specific session identifier).
    pub session_key: Option<String>,
    /// Session id (Tea session id or external transcript session id).
    pub session_id: Option<String>,
    /// RFC3339 time of the member's last recorded activity.
    pub last_activity_at: Option<String>,
    /// Sequence number of the `member/joined` event that created the member.
    pub joined_seq: u64,
}

/// Request to join (or re-join) a member. Joining is an idempotent upsert.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MemberJoin {
    /// Unique member id.
    pub member_id: String,
    /// Agent vendor / kind.
    pub vendor: String,
    /// Display name.
    pub name: String,
    /// Whether the member is a full participant. Defaults to `true`.
    #[serde(default = "default_true")]
    pub attached: bool,
    /// Optional session key (updated on re-join).
    pub session_key: Option<String>,
    /// Optional session id (updated on re-join).
    pub session_id: Option<String>,
    /// Optional working directory reported by the client. Accepted for
    /// protocol compatibility; [`Member`] does not persist a `cwd`.
    pub cwd: Option<String>,
    /// Optional git branch (stored; updated on re-join when provided).
    pub branch: Option<String>,
    /// Optional git worktree path (stored; updated on re-join when provided).
    pub worktree: Option<String>,
}

fn default_true() -> bool {
    true
}

/// Partial update for a member. `Option<Option<T>>` fields mean: `None` keeps
/// the current value, `Some(Some(v))` sets `v`, `Some(None)` clears it.
///
/// In JSON the same convention works because missing fields deserialize to
/// `None`, explicit `null` deserializes to `Some(None)`, and any value
/// deserializes to `Some(Some(v))`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct MemberPatch {
    /// New status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<MemberStatus>,
    /// Current task (`None` keep, `Some(None)` clear, `Some(Some(v))` set).
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_double_option")]
    pub current_task: Option<Option<String>>,
    /// Scratch note.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_double_option")]
    pub note: Option<Option<String>>,
    /// Context summary.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_double_option")]
    pub context_summary: Option<Option<String>>,
    /// Git branch.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_double_option")]
    pub branch: Option<Option<String>>,
    /// Git worktree path.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_double_option")]
    pub worktree: Option<Option<String>>,
    /// New display name (cannot be cleared; empty is rejected).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// A task on the board.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Task {
    /// Sequential id `T-1`, `T-2`, ...
    pub id: String,
    /// Short title (non-empty, <= 200 chars).
    pub title: String,
    /// Long description (<= 16 KiB).
    pub description: String,
    /// Workflow status.
    pub status: TaskStatus,
    /// Member id currently owning the task.
    pub owner: Option<String>,
    /// Task ids this task depends on.
    pub deps: Vec<String>,
    /// Priority: `normal` (default), `high` or `low`.
    pub priority: String,
    /// Free-form tags (<= 32 items, each <= 200 chars).
    pub tags: Vec<String>,
    /// Related workspace file paths (<= 32 items, each <= 200 chars).
    pub files: Vec<String>,
    /// Result / completion summary.
    pub result: Option<String>,
    /// Actor that created the task.
    pub created_by: String,
    /// Sequence number of the `task/created` event.
    pub created_seq: u64,
    /// Optimistic revision: `1` on creation, incremented by every
    /// [`Board::task_update`](crate::Board::task_update). Comments and notes do
    /// not bump it.
    pub rev: u64,
    /// Comments (and update notes), ordered by `seq`.
    pub comments: Vec<Comment>,
}

/// A comment on a task.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Comment {
    /// Member id of the commenter.
    pub actor: String,
    /// Comment body (<= 8 KiB).
    pub text: String,
    /// RFC3339 timestamp (same as the carrying event).
    pub ts: String,
    /// Sequence number of the carrying event (or the `task/updated` event for
    /// an update `note`).
    pub seq: u64,
}

/// Request to create a task.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct NewTask {
    /// Short title (non-empty, <= 200 chars).
    pub title: String,
    /// Long description (<= 16 KiB).
    pub description: String,
    /// Dependency task ids (each must refer to an existing task).
    #[serde(default)]
    pub deps: Vec<String>,
    /// Optional priority (`normal` when absent; `high` / `low` allowed).
    #[serde(default)]
    pub priority: Option<String>,
    /// Tags.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Related files.
    #[serde(default)]
    pub files: Vec<String>,
}

/// Partial update for a task, applied with optimistic revision checking.
///
/// `owner` and `result` use `Option<Option<T>>`: `None` keeps, `Some(Some(v))`
/// sets, `Some(None)` clears (JSON: missing keeps, `null` clears, value sets).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TaskPatch {
    /// New title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// New description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// New status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<TaskStatus>,
    /// Owner: claim with `Some(Some(actor))`, release with `Some(None)`.
    /// Non-`user` actors may only claim an unowned task (or re-claim their
    /// own) and may not assign ownership to another member; only the current
    /// owner or `user` may release.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_double_option")]
    pub owner: Option<Option<String>>,
    /// Replacement dependency list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deps: Option<Vec<String>>,
    /// New priority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
    /// Replacement tags.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tags: Option<Vec<String>>,
    /// Replacement files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<String>>,
    /// Result: set with `Some(Some(text))`, clear with `Some(None)`.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "deserialize_double_option")]
    pub result: Option<Option<String>>,
    /// Optional note recorded as a [`Comment`] by the acting member in the
    /// same atomic revision update (<= 8 KiB; blank notes are ignored).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A direct or broadcast message on the board.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct BoardMessage {
    /// Sequential id `M-1`, `M-2`, ...
    pub id: String,
    /// Sender member id.
    pub from: String,
    /// Recipient member id; `None` means broadcast to everyone.
    pub to: Option<String>,
    /// Message body (<= 8 KiB).
    pub text: String,
    /// One of [`MESSAGE_KINDS`].
    pub kind: String,
    /// Referenced task/message ids or free-form references.
    pub refs: Vec<String>,
    /// RFC3339 timestamp (same as the `message/sent` event).
    pub ts: String,
    /// Sequence number of the `message/sent` event.
    pub seq: u64,
}

/// Full board projection, deterministically replayed from `board.jsonl`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct BoardState {
    /// Known members keyed by member id.
    #[serde(default)]
    pub members: BTreeMap<String, Member>,
    /// Tasks keyed by task id.
    #[serde(default)]
    pub tasks: BTreeMap<String, Task>,
    /// All messages ordered by sequence number.
    #[serde(default)]
    pub messages: Vec<BoardMessage>,
    /// Per-member last-read message sequence numbers.
    #[serde(default)]
    pub read_cursors: BTreeMap<String, u64>,
    /// Sequence number of the last applied event (`0` for an empty board).
    #[serde(default)]
    pub last_seq: u64,
    /// Highest task number seen (`T-<n>`); next task is `T-<task_counter + 1>`.
    #[serde(default)]
    pub task_counter: u32,
    /// Highest message number seen (`M-<n>`); next message is `M-<message_counter + 1>`.
    #[serde(default)]
    pub message_counter: u32,
}

/// Errors returned by Team board operations.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum TeamError {
    /// Filesystem failure (message includes the path and OS error).
    Io(String),
    /// Malformed log line or event payload / serialization failure.
    Json(String),
    /// Input failed validation.
    Invalid(String),
    /// Optimistic revision mismatch; `current` is the up-to-date task.
    RevConflict {
        /// Task that was being updated.
        task_id: String,
        /// Revision the caller expected.
        expected_rev: u64,
        /// Current revision on the board.
        current_rev: u64,
        /// Current full task snapshot.
        current: Box<Task>,
    },
    /// The referenced member or task does not exist.
    NotFound(String),
}

impl fmt::Display for TeamError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TeamError::Io(msg) => write!(f, "team board I/O error: {msg}"),
            TeamError::Json(msg) => write!(f, "team board JSON error: {msg}"),
            TeamError::Invalid(msg) => write!(f, "invalid team board input: {msg}"),
            TeamError::RevConflict { task_id, expected_rev, current_rev, .. } => {
                write!(f, "task {task_id} revision conflict: expected rev {expected_rev}, current rev {current_rev}")
            }
            TeamError::NotFound(msg) => write!(f, "team board: not found: {msg}"),
        }
    }
}

impl std::error::Error for TeamError {}

/// Deserialize a present JSON field into `Some(Option<T>)`: `null` becomes
/// `Some(None)` and any value becomes `Some(Some(v))`. Missing fields are
/// handled by `#[serde(default)]` and stay `None`.
fn deserialize_double_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_wire_strings_and_roundtrip() {
        let cases = [
            (TaskStatus::Todo, "todo"),
            (TaskStatus::InProgress, "in_progress"),
            (TaskStatus::Blocked, "blocked"),
            (TaskStatus::Review, "review"),
            (TaskStatus::Done, "done"),
            (TaskStatus::Cancelled, "cancelled"),
        ];
        for (status, wire) in cases {
            assert_eq!(status.as_str(), wire);
            assert_eq!(TaskStatus::from_str(wire), Some(status));
            assert_eq!(serde_json::to_string(&status).unwrap(), format!("\"{wire}\""));
            assert_eq!(serde_json::from_str::<TaskStatus>(&format!("\"{wire}\"")).unwrap(), status);
            assert_eq!(wire.parse::<TaskStatus>().unwrap(), status);
        }
        assert_eq!(TaskStatus::from_str("in-progress"), None);
        assert!(serde_json::from_str::<TaskStatus>("\"doing\"").is_err());
        assert!("doing".parse::<TaskStatus>().is_err());

        let mcases = [
            (MemberStatus::Idle, "idle"),
            (MemberStatus::Working, "working"),
            (MemberStatus::WaitingApproval, "waiting_approval"),
            (MemberStatus::Blocked, "blocked"),
            (MemberStatus::Offline, "offline"),
        ];
        for (status, wire) in mcases {
            assert_eq!(status.as_str(), wire);
            assert_eq!(MemberStatus::from_str(wire), Some(status));
            assert_eq!(serde_json::to_string(&status).unwrap(), format!("\"{wire}\""));
            assert_eq!(serde_json::from_str::<MemberStatus>(&format!("\"{wire}\"")).unwrap(), status);
        }
        assert_eq!(MemberStatus::from_str("waiting"), None);
        assert!(serde_json::from_str::<MemberStatus>("\"waiting\"").is_err());
    }

    #[test]
    fn patch_double_options_distinguish_missing_null_and_value() {
        let empty: TaskPatch = serde_json::from_str("{}").unwrap();
        assert_eq!(empty, TaskPatch::default());
        assert_eq!(empty.owner, None);
        assert_eq!(empty.result, None);

        let clear: TaskPatch = serde_json::from_str(r#"{"owner":null,"result":null}"#).unwrap();
        assert_eq!(clear.owner, Some(None));
        assert_eq!(clear.result, Some(None));

        let set: TaskPatch = serde_json::from_str(r#"{"owner":"alice","result":"done"}"#).unwrap();
        assert_eq!(set.owner, Some(Some("alice".to_string())));
        assert_eq!(set.result, Some(Some("done".to_string())));

        let serialized = serde_json::to_string(&TaskPatch { owner: Some(None), result: Some(Some("ok".to_string())), ..Default::default() }).unwrap();
        assert!(serialized.contains("\"owner\":null"), "{serialized}");
        assert!(serialized.contains("\"result\":\"ok\""), "{serialized}");
        assert!(!serialized.contains("note"), "{serialized}");

        let empty_serialized = serde_json::to_string(&TaskPatch::default()).unwrap();
        assert_eq!(empty_serialized, "{}");

        // Unknown status strings are rejected at the serde boundary.
        assert!(serde_json::from_str::<TaskPatch>(r#"{"status":"doing"}"#).is_err());

        let mclear: MemberPatch = serde_json::from_str(r#"{"current_task":null,"note":"n"}"#).unwrap();
        assert_eq!(mclear.current_task, Some(None));
        assert_eq!(mclear.note, Some(Some("n".to_string())));
        assert_eq!(mclear.context_summary, None);
        assert_eq!(mclear.status, None);
        let mempty: MemberPatch = serde_json::from_str("{}").unwrap();
        assert_eq!(MemberPatch::default(), mempty);
    }

    #[test]
    fn member_join_attached_defaults_true_and_new_task_defaults() {
        let join: MemberJoin = serde_json::from_str(r#"{"member_id":"a","vendor":"claude","name":"A"}"#).unwrap();
        assert!(join.attached);
        assert_eq!(join.session_key, None);
        let observed: MemberJoin = serde_json::from_str(r#"{"member_id":"a","vendor":"claude","name":"A","attached":false}"#).unwrap();
        assert!(!observed.attached);

        let new_task: NewTask = serde_json::from_str(r#"{"title":"t","description":""}"#).unwrap();
        assert!(new_task.deps.is_empty() && new_task.tags.is_empty() && new_task.files.is_empty());
        assert_eq!(new_task.priority, None);
    }
}
