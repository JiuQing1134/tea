//! Canonical agent lifecycle state shared by the hub, the interop bus and the
//! team board, plus exhaustive adapters between the surface-specific status
//! enums (`AgentStatus` in `tea-agents`, [`PeerStatus`] here and
//! `tea_team::MemberStatus`).
//!
//! Each adapter is a single mapping table so a new state can only be added by
//! handling it in every projection. Lossy directions are documented on the
//! `From` impl.

use serde::{Deserialize, Serialize};

use crate::types::PeerStatus;
use tea_team::MemberStatus;

/// Canonical lifecycle state of an agent, independent of which surface (hub
/// summary, bus peer, team member) reports it.
///
/// Wire format is `snake_case`. [`AgentState::Unknown`] means "no reliable
/// signal" and must never be projected onto an online/idle state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    /// Process / session is starting up.
    Starting,
    /// Actively executing a turn or task.
    Working,
    /// Blocked on an approval prompt (tool or command consent).
    WaitingApproval,
    /// Blocked on a user answer / question.
    WaitingInput,
    /// Paused (conflict coordinator or user), not executing work.
    Paused,
    /// Blocked on a dependency or external condition.
    Blocked,
    /// Available, not currently executing work.
    Idle,
    /// Finished its current assignment.
    Done,
    /// The last run failed.
    Failed,
    /// Stopped; the conversation / session may still be resumable.
    Stopped,
    /// Disconnected, removed, or known from history only.
    Offline,
    /// No reliable signal (stale or missing status).
    #[default]
    Unknown,
}

impl AgentState {
    /// Canonical `snake_case` key (identical to the serde wire format).
    pub fn key(self) -> &'static str {
        match self {
            AgentState::Starting => "starting",
            AgentState::Working => "working",
            AgentState::WaitingApproval => "waiting_approval",
            AgentState::WaitingInput => "waiting_input",
            AgentState::Paused => "paused",
            AgentState::Blocked => "blocked",
            AgentState::Idle => "idle",
            AgentState::Done => "done",
            AgentState::Failed => "failed",
            AgentState::Stopped => "stopped",
            AgentState::Offline => "offline",
            AgentState::Unknown => "unknown",
        }
    }

    /// Whether the state describes a reachable / reporting agent: everything
    /// except [`AgentState::Offline`] and [`AgentState::Unknown`].
    pub fn is_online(self) -> bool {
        !matches!(self, AgentState::Offline | AgentState::Unknown)
    }
}

impl std::fmt::Display for AgentState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.key())
    }
}

/// Structured reason why an agent is paused (carried on hub agent summaries).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PauseReason {
    /// The conflict coordinator paused the later writer of a shared file.
    Conflict {
        /// Workspace-relative path both agents wrote.
        path: String,
        /// Other agent involved in the overlap.
        other: String,
    },
    /// Waiting on a dependency or external condition.
    Dependency,
    /// Paused explicitly by the user.
    User,
}

impl PauseReason {
    /// Canonical `snake_case` kind key (matches the serde `kind` tag).
    pub fn key(&self) -> &'static str {
        match self {
            PauseReason::Conflict { .. } => "conflict",
            PauseReason::Dependency => "dependency",
            PauseReason::User => "user",
        }
    }
}

// ---------------------------------------------------------------------------
// AgentState <-> PeerStatus (interop bus)
// ---------------------------------------------------------------------------

impl From<AgentState> for PeerStatus {
    /// Canonical -> bus projection.
    ///
    /// Every state has a dedicated bus status except [`AgentState::Unknown`],
    /// which has no peer-level equivalent and maps to [`PeerStatus::Offline`]
    /// so an unknown agent is never published as an online `Idle` peer.
    fn from(state: AgentState) -> Self {
        match state {
            AgentState::Starting => PeerStatus::Starting,
            AgentState::Working => PeerStatus::Working,
            AgentState::WaitingApproval => PeerStatus::WaitingApproval,
            AgentState::WaitingInput => PeerStatus::WaitingInput,
            AgentState::Paused => PeerStatus::Paused,
            AgentState::Blocked => PeerStatus::Blocked,
            AgentState::Idle => PeerStatus::Idle,
            AgentState::Done => PeerStatus::Done,
            AgentState::Failed => PeerStatus::Failed,
            AgentState::Stopped => PeerStatus::Stopped,
            AgentState::Offline => PeerStatus::Offline,
            AgentState::Unknown => PeerStatus::Offline,
        }
    }
}

impl From<PeerStatus> for AgentState {
    /// Bus -> canonical projection (total; every peer status has an exact
    /// canonical counterpart).
    fn from(status: PeerStatus) -> Self {
        match status {
            PeerStatus::Starting => AgentState::Starting,
            PeerStatus::Working => AgentState::Working,
            PeerStatus::WaitingApproval => AgentState::WaitingApproval,
            PeerStatus::WaitingInput => AgentState::WaitingInput,
            PeerStatus::Paused => AgentState::Paused,
            PeerStatus::Blocked => AgentState::Blocked,
            PeerStatus::Idle => AgentState::Idle,
            PeerStatus::Done => AgentState::Done,
            PeerStatus::Failed => AgentState::Failed,
            PeerStatus::Stopped => AgentState::Stopped,
            PeerStatus::Offline => AgentState::Offline,
        }
    }
}

// ---------------------------------------------------------------------------
// AgentState <-> MemberStatus (team board)
// ---------------------------------------------------------------------------

impl From<AgentState> for MemberStatus {
    /// Canonical -> team board projection. The team vocabulary is smaller
    /// than [`AgentState`], so the closest member status is chosen:
    ///
    /// | canonical | member |
    /// |---|---|
    /// | `Idle` | `Idle` |
    /// | `Working`, `Starting` | `Working` |
    /// | `WaitingApproval` | `WaitingApproval` |
    /// | `WaitingInput` | `WaitingApproval` (board has no `waiting_input`) |
    /// | `Blocked`, `Paused`, `Failed` | `Blocked` (not working; needs attention) |
    /// | `Done` | `Idle` (finished, available again) |
    /// | `Stopped`, `Offline`, `Unknown` | `Offline` (never shown available) |
    fn from(state: AgentState) -> Self {
        match state {
            AgentState::Idle => MemberStatus::Idle,
            AgentState::Working | AgentState::Starting => MemberStatus::Working,
            AgentState::WaitingApproval => MemberStatus::WaitingApproval,
            AgentState::WaitingInput => MemberStatus::WaitingApproval,
            AgentState::Blocked | AgentState::Paused | AgentState::Failed => MemberStatus::Blocked,
            AgentState::Done => MemberStatus::Idle,
            AgentState::Stopped | AgentState::Offline | AgentState::Unknown => MemberStatus::Offline,
        }
    }
}

impl From<MemberStatus> for AgentState {
    /// Team board -> canonical projection (exact for every member status).
    fn from(status: MemberStatus) -> Self {
        match status {
            MemberStatus::Idle => AgentState::Idle,
            MemberStatus::Working => AgentState::Working,
            MemberStatus::WaitingApproval => AgentState::WaitingApproval,
            MemberStatus::Blocked => AgentState::Blocked,
            MemberStatus::Offline => AgentState::Offline,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_STATES: [AgentState; 12] = [
        AgentState::Starting,
        AgentState::Working,
        AgentState::WaitingApproval,
        AgentState::WaitingInput,
        AgentState::Paused,
        AgentState::Blocked,
        AgentState::Idle,
        AgentState::Done,
        AgentState::Failed,
        AgentState::Stopped,
        AgentState::Offline,
        AgentState::Unknown,
    ];

    const ALL_PEER_STATUSES: [PeerStatus; 11] = [
        PeerStatus::Starting,
        PeerStatus::Working,
        PeerStatus::WaitingApproval,
        PeerStatus::WaitingInput,
        PeerStatus::Paused,
        PeerStatus::Blocked,
        PeerStatus::Idle,
        PeerStatus::Done,
        PeerStatus::Failed,
        PeerStatus::Stopped,
        PeerStatus::Offline,
    ];

    const ALL_MEMBER_STATUSES: [MemberStatus; 5] =
        [MemberStatus::Idle, MemberStatus::Working, MemberStatus::WaitingApproval, MemberStatus::Blocked, MemberStatus::Offline];

    #[test]
    fn agent_state_key_matches_serde_and_default_is_unknown() {
        for state in ALL_STATES {
            let json = serde_json::to_string(&state).unwrap();
            assert_eq!(json, format!("\"{}\"", state.key()), "{state:?}");
            assert_eq!(state.to_string(), state.key());
            let back: AgentState = serde_json::from_str(&json).unwrap();
            assert_eq!(back, state);
        }
        assert_eq!(AgentState::default(), AgentState::Unknown);
    }

    #[test]
    fn agent_state_online_only_for_reporting_states() {
        for state in ALL_STATES {
            let expected = !matches!(state, AgentState::Offline | AgentState::Unknown);
            assert_eq!(state.is_online(), expected, "{state:?}");
        }
    }

    #[test]
    fn pause_reason_kind_matches_serde_tag() {
        let reasons = [
            (PauseReason::Conflict { path: "src/lib.rs".into(), other: "codex:xyz".into() }, "conflict"),
            (PauseReason::Dependency, "dependency"),
            (PauseReason::User, "user"),
        ];
        for (reason, kind) in &reasons {
            assert_eq!(reason.key(), *kind);
            let value = serde_json::to_value(reason).unwrap();
            assert_eq!(value["kind"], *kind);
            let back: PauseReason = serde_json::from_value(value).unwrap();
            assert_eq!(&back, reason);
        }
        let conflict = serde_json::to_value(&reasons[0].0).unwrap();
        assert_eq!(conflict["path"], "src/lib.rs");
        assert_eq!(conflict["other"], "codex:xyz");
    }

    #[test]
    fn agent_state_to_peer_status_is_exhaustive_and_faithful() {
        let cases = [
            (AgentState::Starting, PeerStatus::Starting),
            (AgentState::Working, PeerStatus::Working),
            (AgentState::WaitingApproval, PeerStatus::WaitingApproval),
            (AgentState::WaitingInput, PeerStatus::WaitingInput),
            (AgentState::Paused, PeerStatus::Paused),
            (AgentState::Blocked, PeerStatus::Blocked),
            (AgentState::Idle, PeerStatus::Idle),
            (AgentState::Done, PeerStatus::Done),
            (AgentState::Failed, PeerStatus::Failed),
            (AgentState::Stopped, PeerStatus::Stopped),
            (AgentState::Offline, PeerStatus::Offline),
            // Unknown never becomes an online Idle peer.
            (AgentState::Unknown, PeerStatus::Offline),
        ];
        assert_eq!(cases.len(), ALL_STATES.len());
        for (state, peer) in cases {
            assert_eq!(PeerStatus::from(state), peer, "{state:?}");
        }
        // Unknown maps to offline, so it is never live.
        let unknown_peer = PeerStatus::from(AgentState::Unknown);
        assert_eq!(unknown_peer, PeerStatus::Offline);
        assert_eq!(unknown_peer.as_str(), "offline");
    }

    #[test]
    fn agent_state_keys_match_peer_status_wire_strings() {
        for state in ALL_STATES {
            assert_eq!(state.is_online(), PeerStatus::from(state).is_online(), "{state:?}");
            match PeerStatus::from_str(state.key()) {
                Some(peer) => assert_eq!(peer, PeerStatus::from(state), "{state:?}"),
                None => {
                    assert_eq!(state, AgentState::Unknown);
                    assert_eq!(PeerStatus::from(state), PeerStatus::Offline);
                }
            }
        }
        for peer in ALL_PEER_STATUSES {
            let state = AgentState::from(peer);
            assert_eq!(state.key(), peer.as_str(), "{peer:?}");
            assert_eq!(PeerStatus::from_str(state.key()), Some(peer), "{peer:?}");
        }
    }

    #[test]
    fn peer_status_to_agent_state_roundtrips_every_online_state() {
        for peer in ALL_PEER_STATUSES {
            let state = AgentState::from(peer);
            assert_eq!(PeerStatus::from(state), peer, "peer {peer:?} -> {state:?}");
        }
        // Canonical -> peer -> canonical is the identity except for Unknown,
        // which collapses onto Offline.
        for state in ALL_STATES {
            let back = AgentState::from(PeerStatus::from(state));
            let expected = if state == AgentState::Unknown { AgentState::Offline } else { state };
            assert_eq!(back, expected, "{state:?}");
        }
    }

    #[test]
    fn agent_state_to_member_status_is_exhaustive_with_documented_folding() {
        let cases = [
            (AgentState::Starting, MemberStatus::Working),
            (AgentState::Working, MemberStatus::Working),
            (AgentState::WaitingApproval, MemberStatus::WaitingApproval),
            (AgentState::WaitingInput, MemberStatus::WaitingApproval),
            (AgentState::Paused, MemberStatus::Blocked),
            (AgentState::Blocked, MemberStatus::Blocked),
            (AgentState::Idle, MemberStatus::Idle),
            (AgentState::Done, MemberStatus::Idle),
            (AgentState::Failed, MemberStatus::Blocked),
            (AgentState::Stopped, MemberStatus::Offline),
            (AgentState::Offline, MemberStatus::Offline),
            (AgentState::Unknown, MemberStatus::Offline),
        ];
        assert_eq!(cases.len(), ALL_STATES.len());
        for (state, member) in cases {
            assert_eq!(MemberStatus::from(state), member, "{state:?}");
        }
    }

    #[test]
    fn member_status_to_agent_state_roundtrips_every_member_status() {
        for member in ALL_MEMBER_STATUSES {
            let state = AgentState::from(member);
            assert_eq!(MemberStatus::from(state), member, "member {member:?} -> {state:?}");
        }
    }
}
