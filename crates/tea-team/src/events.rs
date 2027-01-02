//! Event envelope, event-kind names, and deterministic log replay.
//!
//! `board.jsonl` stores one compact JSON envelope per line:
//! `{"seq":1,"ts":"...","actor":"<member id>","kind":"<event kind>","data":{...}}`.
//! The data payloads carry the full resulting entity (`Member`, `Task`,
//! `BoardMessage`) so replay is a simple last-write-wins projection:
//!
//! - `team/created`: marker only (`{"version":1}`), always seq 1.
//! - `member/joined`, `member/updated`: full [`Member`].
//! - `member/left`: `{"member_id","reason"}`.
//! - `task/created`, `task/updated`, `task/comment`: full [`Task`].
//! - `message/sent`: full [`BoardMessage`].
//! - `message/read`: `{"member_id","last_seq"}`.
//!
//! Unknown future event kinds are ignored while still advancing `last_seq`.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::types::{BoardMessage, BoardState, Member, MemberStatus, Task, TeamError};

/// Canonical event kind strings stored in the envelope's `kind` field.
pub mod kinds {
    /// Board creation marker (always the first event of a non-empty board).
    pub const TEAM_CREATED: &str = "team/created";
    /// A member joined the board (explicitly or auto-joined as observed).
    pub const MEMBER_JOINED: &str = "member/joined";
    /// A member's fields changed.
    pub const MEMBER_UPDATED: &str = "member/updated";
    /// A member went offline / left the team.
    pub const MEMBER_LEFT: &str = "member/left";
    /// A task was created.
    pub const TASK_CREATED: &str = "task/created";
    /// A task was updated (revision bumped); carries the full resulting task.
    pub const TASK_UPDATED: &str = "task/updated";
    /// A comment was added to a task; carries the full resulting task.
    pub const TASK_COMMENT: &str = "task/comment";
    /// A message was sent; carries the full message.
    pub const MESSAGE_SENT: &str = "message/sent";
    /// A member's read cursor advanced.
    pub const MESSAGE_READ: &str = "message/read";
}

/// One event line in `board.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Envelope {
    pub seq: u64,
    pub ts: String,
    pub actor: String,
    pub kind: String,
    pub data: Value,
}

/// An event computed by a mutation but not yet written / sequenced in the file.
#[derive(Debug, Clone)]
pub(crate) struct PendingEvent {
    pub actor: String,
    pub kind: &'static str,
    pub ts: String,
    pub data: Value,
}

#[derive(Deserialize)]
struct MemberLeftData {
    member_id: String,
}

#[derive(Deserialize)]
struct MessageReadData {
    member_id: String,
    last_seq: u64,
}

/// Extract the numeric suffix of ids like `T-12` / `M-7`.
pub(crate) fn id_counter(id: &str, prefix: &str) -> Option<u32> {
    let rest = id.strip_prefix(prefix)?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse::<u32>().ok()
}

/// Replay a byte slice consisting only of complete (newline-terminated) lines.
///
/// Sequence numbers must be strictly consecutive starting at 1; counters are
/// recovered from the ids carried by events (monotonic maximum), never from
/// external state.
pub(crate) fn replay(bytes: &[u8]) -> Result<BoardState, TeamError> {
    let mut state = BoardState::default();
    for (idx, line) in bytes.split(|&b| b == b'\n').enumerate() {
        if line.is_empty() {
            continue;
        }
        let line_no = idx + 1;
        let env: Envelope = serde_json::from_slice(line).map_err(|e| TeamError::Json(format!("board.jsonl line {line_no}: invalid event envelope: {e}")))?;
        apply(&mut state, env, line_no)?;
    }
    Ok(state)
}

pub(crate) fn apply(state: &mut BoardState, env: Envelope, line_no: usize) -> Result<(), TeamError> {
    let expected = state.last_seq + 1;
    if env.seq != expected {
        return Err(TeamError::Json(format!("board.jsonl line {line_no}: expected seq {expected}, found {}", env.seq)));
    }
    state.last_seq = env.seq;
    match env.kind.as_str() {
        kinds::TEAM_CREATED => {}
        kinds::MEMBER_JOINED | kinds::MEMBER_UPDATED => {
            let member: Member = parse_data(&env, line_no)?;
            state.members.insert(member.member_id.clone(), member);
        }
        kinds::MEMBER_LEFT => {
            let data: MemberLeftData = parse_data(&env, line_no)?;
            if let Some(member) = state.members.get_mut(&data.member_id) {
                member.status = MemberStatus::Offline;
                member.last_activity_at = Some(env.ts);
            }
        }
        kinds::TASK_CREATED | kinds::TASK_UPDATED | kinds::TASK_COMMENT => {
            let task: Task = parse_data(&env, line_no)?;
            if let Some(n) = id_counter(&task.id, "T-") {
                state.task_counter = state.task_counter.max(n);
            }
            state.tasks.insert(task.id.clone(), task);
        }
        kinds::MESSAGE_SENT => {
            let message: BoardMessage = parse_data(&env, line_no)?;
            if let Some(n) = id_counter(&message.id, "M-") {
                state.message_counter = state.message_counter.max(n);
            }
            state.messages.push(message);
        }
        kinds::MESSAGE_READ => {
            let data: MessageReadData = parse_data(&env, line_no)?;
            let current = state.read_cursors.get(&data.member_id).copied().unwrap_or(0);
            state.read_cursors.insert(data.member_id, current.max(data.last_seq));
        }
        // Forward compatibility: an unknown kind still consumes its sequence
        // number but does not change the projection.
        _ => {}
    }
    Ok(())
}

fn parse_data<T: DeserializeOwned>(env: &Envelope, line_no: usize) -> Result<T, TeamError> {
    serde_json::from_value(env.data.clone()).map_err(|e| TeamError::Json(format!("board.jsonl line {line_no}: invalid `{}` payload: {e}", env.kind)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_counter_parses_only_positive_decimal_suffixes() {
        assert_eq!(id_counter("T-1", "T-"), Some(1));
        assert_eq!(id_counter("T-42", "T-"), Some(42));
        assert_eq!(id_counter("M-007", "M-"), Some(7));
        assert_eq!(id_counter("T-", "T-"), None);
        assert_eq!(id_counter("T-x", "T-"), None);
        assert_eq!(id_counter("M-1", "T-"), None);
        assert_eq!(id_counter("T-1-2", "T-"), None);
        assert_eq!(id_counter("T-99999999999999999999", "T-"), None);
    }
}
