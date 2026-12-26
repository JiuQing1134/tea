//! Planner role (Phase 0 / D4/D19): before acting, turn the task into an
//! explicit goal + Done checklist + steps. The kernel injects the rendered
//! checklist so completion can be checked against criteria instead of vibes.
//! When the planner call fails or returns invalid JSON the turn continues with
//! a `plan/fallback` event (never silently blocks).

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tessera_llm::provider::{ModelRequest, Provider, StreamEvent};
use tessera_protocol::Message;
use tokio_util::sync::CancellationToken;

pub const PLANNER_SYSTEM_PROMPT: &str = "You are the planner role of a coding/office agent harness. \
Do NOT solve the task yet. Turn it into a short plan with verifiable Done criteria. \
Return ONLY strict JSON: {\"goal\": string, \"done_criteria\": [string], \"steps\": [string]}. \
Each done criterion must be something the harness can check (a command, test, file content, slide count, etc.).";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub goal: String,
    #[serde(default)]
    pub done_criteria: Vec<String>,
    #[serde(default)]
    pub steps: Vec<String>,
}

pub fn parse_plan(text: &str) -> Result<Plan, String> {
    let start = text.find('{').ok_or_else(|| "planner response has no JSON object".to_string())?;
    let end = text.rfind('}').ok_or_else(|| "planner response has unterminated JSON".to_string())?;
    if end < start {
        return Err("invalid planner JSON boundaries".into());
    }
    let plan: Plan = serde_json::from_str(&text[start..=end])
        .map_err(|e| format!("invalid planner JSON: {e}"))?;
    if plan.done_criteria.is_empty() {
        return Err("planner returned no done_criteria".into());
    }
    Ok(plan)
}

pub fn render_plan_message(plan: &Plan) -> String {
    let mut out = String::from("[plan] Done checklist (verify against these before finishing):\n");
    if !plan.goal.trim().is_empty() {
        out.push_str(&format!("Goal: {}\n", plan.goal.trim()));
    }
    out.push_str("Done criteria:\n");
    for c in &plan.done_criteria {
        out.push_str(&format!("- [ ] {c}\n"));
    }
    if !plan.steps.is_empty() {
        out.push_str("Steps:\n");
        for (i, s) in plan.steps.iter().enumerate() {
            out.push_str(&format!("{}. {s}\n", i + 1));
        }
    }
    out.trim_end().to_string()
}

pub struct Planner {
    provider: Arc<dyn Provider>,
    model: String,
}

impl Planner {
    pub fn new(provider: Arc<dyn Provider>, model: impl Into<String>) -> Self {
        Self { provider, model: model.into() }
    }

    pub async fn plan(&self, task: &str) -> Result<Plan, String> {
        let req = ModelRequest {
            model: self.model.clone(),
            messages: vec![
                Message::system(PLANNER_SYSTEM_PROMPT),
                Message::user(format!("TASK:\n{task}\n\nReturn the JSON plan now.")),
            ],
            tools: Vec::new(),
            max_output_tokens: Some(700),
            temperature: Some(0.0),
        };
        let mut stream = self
            .provider
            .stream(req, CancellationToken::new())
            .await
            .map_err(|e| format!("planner model call failed: {e}"))?;
        let mut text = String::new();
        while let Some(item) = stream.next().await {
            match item {
                Ok(StreamEvent::TextDelta { text: t }) => text.push_str(&t),
                Ok(_) => {}
                Err(e) => return Err(format!("planner stream failed: {e}")),
            }
        }
        parse_plan(&text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tessera_llm::mock::MockProvider;

    #[test]
    fn parses_plan_and_requires_done_criteria() {
        let p = parse_plan("```json\n{\"goal\":\"fix\",\"done_criteria\":[\"cargo test passes\"],\"steps\":[\"edit\"]}\n```").unwrap();
        assert_eq!(p.done_criteria, vec!["cargo test passes"]);
        let rendered = render_plan_message(&p);
        assert!(rendered.contains("- [ ] cargo test passes"));
        assert!(parse_plan("{\"goal\":\"x\",\"done_criteria\":[]}").is_err());
        assert!(parse_plan("nope").is_err());
    }

    #[tokio::test]
    async fn planner_uses_provider_once() {
        let provider: Arc<dyn Provider> = Arc::new(MockProvider::new(vec![MockProvider::text(
            r#"{"goal":"g","done_criteria":["tests pass"],"steps":["s1"]}"#,
        )]));
        let planner = Planner::new(provider, "mock");
        let plan = planner.plan("do it").await.unwrap();
        assert_eq!(plan.goal, "g");
    }
}
