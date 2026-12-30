//! Interactive consent plumbing for Computer Use tools.
//!
//! The `computer` / `computer_act` tools never touch an application that the
//! user has not approved for its current executable fingerprint. A host (RPC,
//! TUI, desktop settings) installs a [`ConsentHandler`] through
//! [`crate::tool::ToolCtx::consent`] (the kernel wires it from
//! `Runner::with_consent`); without one, unapproved applications fail closed
//! with `APP_ACCESS_DENIED`.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// A request to let the agent access one application's window.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ConsentRequest {
    /// Stable request id (`"consent_<tool call id>"`), used to correlate the
    /// host's answer with the tool call that is waiting.
    pub id: String,
    /// Application id: the lowercase executable path (canonical CUA app id).
    pub app_id: String,
    /// Display name of the application (executable file stem).
    pub app_name: String,
    /// Executable path the consent applies to (same canonical path as `app_id`).
    pub exe_path: String,
    /// Human-readable explanation of the action that needs access.
    pub reason: String,
}

/// The user's answer to a [`ConsentRequest`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsentDecision {
    /// Allow this single action only (the next action asks again).
    AllowOnce,
    /// Allow this application for the rest of the session.
    AllowSession,
    /// Allow this application permanently (persisted in `cua_config.json`).
    AllowAlways,
    /// Refuse the action.
    Deny,
}

impl ConsentDecision {
    /// Wire/event name (`"allow_once"`, `"allow_session"`, `"allow_always"`,
    /// `"deny"`), matching the serde representation.
    pub fn as_str(self) -> &'static str {
        match self {
            ConsentDecision::AllowOnce => "allow_once",
            ConsentDecision::AllowSession => "allow_session",
            ConsentDecision::AllowAlways => "allow_always",
            ConsentDecision::Deny => "deny",
        }
    }
}

/// Host-provided interactive consent prompt for Computer Use.
///
/// Implementations should resolve quickly with the user's answer (or
/// [`ConsentDecision::Deny`] on timeout/cancellation). The handler is shared
/// across the session (`Send + Sync`) and may be invoked concurrently.
#[async_trait]
pub trait ConsentHandler: Send + Sync {
    /// Ask the user whether the agent may access the application described by
    /// `request` and return their decision.
    async fn request_consent(&self, request: ConsentRequest) -> ConsentDecision;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decision_wire_names_are_snake_case() {
        let cases = [
            (ConsentDecision::AllowOnce, "allow_once"),
            (ConsentDecision::AllowSession, "allow_session"),
            (ConsentDecision::AllowAlways, "allow_always"),
            (ConsentDecision::Deny, "deny"),
        ];
        for (decision, name) in cases {
            assert_eq!(decision.as_str(), name);
            assert_eq!(serde_json::to_string(&decision).unwrap(), format!("\"{name}\""));
            let round: ConsentDecision = serde_json::from_str(&format!("\"{name}\"")).unwrap();
            assert_eq!(round, decision);
        }
    }

    #[test]
    fn request_roundtrips_and_derives() {
        let req = ConsentRequest {
            id: "consent_c1".into(),
            app_id: "c:\\apps\\demo.exe".into(),
            app_name: "demo".into(),
            exe_path: "c:\\apps\\demo.exe".into(),
            reason: "run `click`".into(),
        };
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(serde_json::from_str::<ConsentRequest>(&json).unwrap(), req);
        assert_eq!(req.clone(), req);
        assert!(format!("{req:?}").contains("consent_c1"));
        let _: &dyn ConsentHandler = &NoConsent;
    }

    struct NoConsent;

    #[async_trait]
    impl ConsentHandler for NoConsent {
        async fn request_consent(&self, _request: ConsentRequest) -> ConsentDecision {
            ConsentDecision::Deny
        }
    }
}
