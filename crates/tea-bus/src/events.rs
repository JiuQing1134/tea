//! Event envelope, event-kind names, and deterministic log replay.
//!
//! `bus.jsonl` stores one compact JSON envelope per line:
//! `{"seq":1,"ts":"...","actor":"<peer id>","kind":"<event kind>","data":{...}}`.
//! The data payloads carry the full resulting entity (`PeerState`,
//! `BusMessage`, `Handoff`, ...) so replay is a simple last-write-wins
//! projection:
//!
//! - `bus/created`: marker only (`{"version":1}`), always seq 1.
//! - `peer/state`: full [`PeerState`] (keyed by `peer`).
//! - `peer/transcript`: `{"peer":"...","entries":[TranscriptEntry, ...]}`,
//!   appended per peer in order; entry `seq` values drive
//!   `next_transcript_seq`.
//! - `peer/message`: full [`BusMessage`].
//! - `peer/message_read`: `{"peer":"...","cursor":<n>}` where `cursor` is the
//!   highest message number (`M-<n>`) the peer has read.
//! - `peer/handoff`: full [`Handoff`].
//!
//! Unknown future event kinds are ignored while still advancing `last_seq`.

use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::types::{BusError, BusMessage, BusState, Handoff, PeerState, TranscriptEntry};

/// Actor recorded on the synthetic `bus/created` marker event.
pub(crate) const SYSTEM_ACTOR: &str = "bus";

/// Canonical event kind strings stored in the envelope's `kind` field.
pub mod kinds {
    /// Bus creation marker (always the first event of a non-empty log).
    pub const BUS_CREATED: &str = "bus/created";
    /// A peer published its full state (also emitted by heartbeat / removal).
    pub const PEER_STATE: &str = "peer/state";
    /// One or more transcript entries were appended for a peer.
    pub const PEER_TRANSCRIPT: &str = "peer/transcript";
    /// A message was sent; carries the full message.
    pub const PEER_MESSAGE: &str = "peer/message";
    /// A peer's read cursor advanced; carries the highest read message number.
    pub const PEER_MESSAGE_READ: &str = "peer/message_read";
    /// A handoff was created; carries the full handoff.
    pub const PEER_HANDOFF: &str = "peer/handoff";
}

/// One event line in `bus.jsonl`.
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

/// Payload of a `peer/transcript` event: the batch of entries appended for
/// one peer in a single atomic event.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct TranscriptBatch {
    pub peer: String,
    pub entries: Vec<TranscriptEntry>,
}

/// Payload of a `peer/message_read` event.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct MessageReadData {
    peer: String,
    cursor: u64,
}

/// Full internal projection replayed from `bus.jsonl`: the public [`BusState`]
/// plus read cursors, id counters and per-peer transcripts used by the API.
#[derive(Debug, Clone, Default)]
pub(crate) struct Projection {
    pub state: BusState,
    pub last_seq: u64,
    pub read_cursors: BTreeMap<String, u64>,
    pub message_counter: u64,
    pub handoff_counter: u64,
    pub transcripts: BTreeMap<String, Vec<TranscriptEntry>>,
}

/// Extract the numeric suffix of ids like `T-12` / `M-7` / `H-3`.
pub(crate) fn id_counter(id: &str, prefix: &str) -> Option<u64> {
    let rest = id.strip_prefix(prefix)?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse::<u64>().ok()
}

/// Replay a byte slice consisting only of complete (newline-terminated) lines.
///
/// Event sequence numbers must be strictly consecutive starting at 1; id
/// counters are recovered from the ids carried by events (monotonic maximum),
/// never from external state.
pub(crate) fn replay(bytes: &[u8]) -> Result<Projection, BusError> {
    let mut proj = Projection::default();
    for (idx, line) in bytes.split(|&b| b == b'\n').enumerate() {
        if line.is_empty() {
            continue;
        }
        let line_no = idx + 1;
        let env: Envelope = serde_json::from_slice(line).map_err(|e| BusError::Json(format!("bus.jsonl line {line_no}: invalid event envelope: {e}")))?;
        apply(&mut proj, env, line_no)?;
    }
    Ok(proj)
}

pub(crate) fn apply(proj: &mut Projection, env: Envelope, line_no: usize) -> Result<(), BusError> {
    let expected = proj.last_seq + 1;
    if env.seq != expected {
        return Err(BusError::Json(format!("bus.jsonl line {line_no}: expected seq {expected}, found {}", env.seq)));
    }
    proj.last_seq = env.seq;
    match env.kind.as_str() {
        kinds::BUS_CREATED => {}
        kinds::PEER_STATE => {
            let state: PeerState = parse_data(&env, line_no)?;
            proj.state.peers.insert(state.peer.clone(), state);
        }
        kinds::PEER_TRANSCRIPT => {
            let batch: TranscriptBatch = parse_data(&env, line_no)?;
            for mut entry in batch.entries {
                if entry.peer.is_empty() {
                    entry.peer.clone_from(&batch.peer);
                }
                proj.state.next_transcript_seq = proj.state.next_transcript_seq.max(entry.seq.saturating_add(1));
                proj.transcripts.entry(entry.peer.clone()).or_default().push(entry);
            }
        }
        kinds::PEER_MESSAGE => {
            let message: BusMessage = parse_data(&env, line_no)?;
            if let Some(n) = id_counter(&message.id, "M-") {
                proj.message_counter = proj.message_counter.max(n);
            }
            proj.state.messages.push(message);
        }
        kinds::PEER_MESSAGE_READ => {
            let data: MessageReadData = parse_data(&env, line_no)?;
            let current = proj.read_cursors.get(&data.peer).copied().unwrap_or(0);
            proj.read_cursors.insert(data.peer, current.max(data.cursor));
        }
        kinds::PEER_HANDOFF => {
            let handoff: Handoff = parse_data(&env, line_no)?;
            if let Some(n) = id_counter(&handoff.id, "H-") {
                proj.handoff_counter = proj.handoff_counter.max(n);
            }
            proj.state.handoffs.push(handoff);
        }
        // Forward compatibility: an unknown kind still consumes its sequence
        // number but does not change the projection.
        _ => {}
    }
    Ok(())
}

fn parse_data<T: DeserializeOwned>(env: &Envelope, line_no: usize) -> Result<T, BusError> {
    serde_json::from_value(env.data.clone()).map_err(|e| BusError::Json(format!("bus.jsonl line {line_no}: invalid `{}` payload: {e}", env.kind)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id_counter_parses_only_positive_decimal_suffixes() {
        assert_eq!(id_counter("M-1", "M-"), Some(1));
        assert_eq!(id_counter("M-42", "M-"), Some(42));
        assert_eq!(id_counter("H-007", "H-"), Some(7));
        assert_eq!(id_counter("M-", "M-"), None);
        assert_eq!(id_counter("M-x", "M-"), None);
        assert_eq!(id_counter("H-1", "M-"), None);
        assert_eq!(id_counter("M-1-2", "M-"), None);
        assert_eq!(id_counter("M-99999999999999999999999999", "M-"), None);
    }

    #[test]
    fn replay_rejects_non_consecutive_seqs_and_tolerates_unknown_kinds() {
        let created = r#"{"seq":1,"ts":"2026-01-01T00:00:00Z","actor":"bus","kind":"bus/created","data":{"version":1}}"#;
        let future = r#"{"seq":2,"ts":"t","actor":"x","kind":"future/thing","data":{}}"#;
        let proj = replay(format!("{created}\n{future}\n").as_bytes()).unwrap();
        assert_eq!(proj.last_seq, 2);
        assert!(proj.state.peers.is_empty() && proj.state.messages.is_empty() && proj.state.handoffs.is_empty());
        assert_eq!(proj.state.next_transcript_seq, 1);

        let dup = format!("{created}\n{created}\n");
        match replay(dup.as_bytes()) {
            Err(BusError::Json(msg)) => assert!(msg.contains("expected seq 2"), "{msg}"),
            other => panic!("expected Json error, got {other:?}"),
        }
    }
}
