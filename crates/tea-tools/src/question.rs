//! Interactive user-question abstraction.
//!
//! `ask_user_question` hands a `QuestionRequest` to an installed
//! `QuestionHandler` (RPC / TUI). In timed mode the tool stops waiting after
//! the timeout and returns a pending marker; the handler can surface the late
//! answer via [`QuestionHandler::take_late_answers`] and the kernel appends it
//! to the conversation as a follow-up user message.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QuestionOption {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum QuestionMode {
    #[default]
    Blocking,
    Timed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct QuestionRequest {
    pub id: String,
    pub question: String,
    #[serde(default)]
    pub options: Vec<QuestionOption>,
    #[serde(default)]
    pub multi_select: bool,
    #[serde(default)]
    pub mode: QuestionMode,
    /// Only meaningful for `QuestionMode::Timed`. `None` on a timed request
    /// means wait indefinitely (blocking-equivalent).
    #[serde(default)]
    pub timeout_secs: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum QuestionAnswer {
    Selected { selected: Vec<String> },
    FreeText { text: String },
    Cancelled,
}

#[async_trait]
pub trait QuestionHandler: Send + Sync {
    async fn ask(&self, request: QuestionRequest) -> QuestionAnswer;
    /// Late answers for requests that timed out as pending: `(request id, answer)`.
    fn take_late_answers(&self) -> Vec<(String, QuestionAnswer)> {
        Vec::new()
    }
}

pub fn format_answer(answer: &QuestionAnswer) -> String {
    match answer {
        QuestionAnswer::Selected { selected } => format!("selected: {}", selected.join(", ")),
        QuestionAnswer::FreeText { text } => format!("answer: {text}"),
        QuestionAnswer::Cancelled => "the user cancelled the question".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serde_round_trips_request_and_answer() {
        let req = QuestionRequest {
            id: "q_1".into(),
            question: "Which?".into(),
            options: vec![QuestionOption { label: "A".into(), description: None }],
            multi_select: false,
            mode: QuestionMode::Timed,
            timeout_secs: Some(30),
        };
        let s = serde_json::to_string(&req).unwrap();
        assert!(s.contains("\"mode\":\"timed\""), "{s}");
        assert_eq!(serde_json::from_str::<QuestionRequest>(&s).unwrap(), req);

        let ans = QuestionAnswer::Selected { selected: vec!["A".into()] };
        assert_eq!(serde_json::to_value(&ans).unwrap()["outcome"], "selected");
        assert_eq!(serde_json::from_value::<QuestionAnswer>(serde_json::json!({"outcome": "cancelled"})).unwrap(), QuestionAnswer::Cancelled);
        assert_eq!(format_answer(&ans), "selected: A");
        assert_eq!(format_answer(&QuestionAnswer::FreeText { text: "blue".into() }), "answer: blue");
        assert_eq!(format_answer(&QuestionAnswer::Cancelled), "the user cancelled the question");
    }
}
