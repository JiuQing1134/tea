//! Interactive approval abstraction for policy `Ask` decisions (Phase 1).
//!
//! Headless callers without an approver keep the fail-closed behavior. RPC/TUI
//! clients install an `ApprovalHandler` that asks a human and returns a
//! decision; the kernel records `approval/requested` + `approval/decided`
//! events and remembers session/always grants for identical action+resource.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ApprovalRequest {
    pub call_id: String,
    pub tool: String,
    pub action: String,
    pub resource: String,
    pub reason: String,
    pub preview: String,
    /// False when the policy marked the request as dynamic/unparseable/sensitive
    /// (`Decision.rememberable == false`): `AllowSession` / `AllowAlways` then
    /// degrade to a one-time allow and no grant is remembered.
    #[serde(default = "default_true")]
    pub rememberable: bool,
    /// False when files in the repository decide what the request does
    /// (`Decision.persistable == false`): `AllowAlways` then degrades to
    /// `AllowSession` and nothing is stored.
    #[serde(default = "default_true")]
    pub persistable: bool,
    /// Coarse risk level for the request (`low` | `medium` | `high` |
    /// `critical`), derived from the tool call and the policy engine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub risk: Option<String>,
    /// Optional unified-diff preview of the change a mutating file tool would
    /// apply (write / edit / apply_patch).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<String>,
}

impl ApprovalRequest {
    /// What an answer really grants: an answer that lasts longer than the
    /// policy allows shrinks to the longest grant that it does allow.
    pub fn granted_by(&self, answer: ApprovalDecision) -> ApprovalDecision {
        match answer {
            ApprovalDecision::AllowSession | ApprovalDecision::AllowAlways if !self.rememberable => ApprovalDecision::AllowOnce,
            ApprovalDecision::AllowAlways if !self.persistable => ApprovalDecision::AllowSession,
            other => other,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum ApprovalDecision {
    AllowOnce,
    AllowSession,
    AllowAlways,
    Deny {
        #[serde(default)]
        feedback: Option<String>,
    },
}

impl ApprovalDecision {
    pub fn label(&self) -> &'static str {
        match self {
            ApprovalDecision::AllowOnce => "allow_once",
            ApprovalDecision::AllowSession => "allow_session",
            ApprovalDecision::AllowAlways => "allow_always",
            ApprovalDecision::Deny { .. } => "deny",
        }
    }

    pub fn is_allowed(&self) -> bool {
        !matches!(self, ApprovalDecision::Deny { .. })
    }
}

#[async_trait]
pub trait ApprovalHandler: Send + Sync {
    async fn approve(&self, request: ApprovalRequest) -> ApprovalDecision;
}

/// Convenience for tests / CLI `--yes`-style auto approval.
pub struct AutoApprover {
    pub decision: ApprovalDecision,
}

#[async_trait]
impl ApprovalHandler for AutoApprover {
    async fn approve(&self, _request: ApprovalRequest) -> ApprovalDecision {
        self.decision.clone()
    }
}

/// Persistence hook for `AllowAlways` decisions (Phase 5). The kernel calls it
/// only when the policy marked the request `rememberable`; the host (CLI/RPC)
/// stores the grant so later sessions can auto-allow the exact same request.
pub trait GrantSink: Send + Sync {
    fn record_always(&self, request: &ApprovalRequest);
}
