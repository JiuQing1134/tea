use crate::question::{format_answer, QuestionAnswer, QuestionMode, QuestionOption, QuestionRequest};
use crate::tool::*;
use async_trait::async_trait;
use serde_json::{json, Value};
use std::time::Duration;
use tea_protocol::{ToolCall, ToolResult, ToolSpec};

const MAX_OPTIONS: usize = 12;
const DEFAULT_TIMEOUT_SECS: u32 = 60;

/// Ask the user a question (blocking or timed with a late answer).
pub struct AskUserQuestionTool;

fn emit(ctx: &ToolCtx, kind: &str, data: Value) {
    if let Some(events) = &ctx.events {
        events(kind, data);
    }
}

fn parse_options(args: &Value) -> Result<Vec<QuestionOption>, String> {
    let Some(v) = args.get("options") else {
        return Ok(Vec::new());
    };
    if v.is_null() {
        return Ok(Vec::new());
    }
    let Some(arr) = v.as_array() else {
        return Err("`options` must be an array".to_string());
    };
    if arr.len() > MAX_OPTIONS {
        return Err(format!("at most {MAX_OPTIONS} options are supported (got {})", arr.len()));
    }
    let mut out = Vec::with_capacity(arr.len());
    for (i, item) in arr.iter().enumerate() {
        let Some(label) = item.get("label").and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty()) else {
            return Err(format!("options[{i}].label must be a non-empty string"));
        };
        let description = item.get("description").and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
        out.push(QuestionOption { label: label.to_string(), description });
    }
    Ok(out)
}

async fn finish_answer(call_id: &str, ctx: &ToolCtx, id: &str, answer: QuestionAnswer) -> ToolResult {
    emit(ctx, "user_question/answered", json!({"id": id, "answer": &answer, "late": false}));
    if matches!(answer, QuestionAnswer::Cancelled) {
        ToolResult::error(call_id, "the user cancelled the question")
    } else {
        ToolResult::ok(call_id, format_answer(&answer))
    }
}

#[async_trait]
impl Tool for AskUserQuestionTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "ask_user_question".into(),
            description: "Ask the user a question when a decision genuinely requires human input (ambiguous requirements, risky choice, preference). Use sparingly; if no answerer is available you must decide yourself. In timed mode the question stays answerable after the timeout.".into(),
            schema: schema_object(
                json!({
                    "question": {"type": "string"},
                    "options": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "label": {"type": "string"},
                                "description": {"type": "string"}
                            },
                            "required": ["label"]
                        }
                    },
                    "multi_select": {"type": "boolean", "default": false},
                    "mode": {"type": "string", "enum": ["blocking", "timed"], "default": "blocking"},
                    "timeout_secs": {"type": "integer", "default": DEFAULT_TIMEOUT_SECS}
                }),
                &["question"],
            ),
            read_only: true,
            parallel_safe: false,
            irreversible: false,
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let Some(handler) = ctx.questioner.clone() else {
            return ToolResult::error(
                &call.id,
                "ask_user_question: no interactive answerer is available in this run; make the best decision yourself and continue",
            );
        };
        let question = call.arguments.get("question").and_then(|v| v.as_str()).map(str::trim).unwrap_or("");
        if question.is_empty() {
            return ToolResult::error(&call.id, "ask_user_question: `question` must be a non-empty string");
        }
        let options = match parse_options(&call.arguments) {
            Ok(o) => o,
            Err(e) => return ToolResult::error(&call.id, format!("ask_user_question: {e}")),
        };
        let multi_select = call.arguments.get("multi_select").and_then(|v| v.as_bool()).unwrap_or(false);
        let mode = match call.arguments.get("mode").and_then(|v| v.as_str()).unwrap_or("blocking") {
            "blocking" => QuestionMode::Blocking,
            "timed" => QuestionMode::Timed,
            other => return ToolResult::error(&call.id, format!("ask_user_question: unknown mode `{other}` (use blocking | timed)")),
        };
        let timeout_secs: Option<u32> = if mode == QuestionMode::Timed {
            match call.arguments.get("timeout_secs") {
                None | Some(Value::Null) => Some(DEFAULT_TIMEOUT_SECS),
                Some(v) => match v.as_i64() {
                    Some(-1) => None,
                    Some(n) if n >= 0 => Some(n.min(i64::from(u32::MAX)) as u32),
                    Some(_) => {
                        return ToolResult::error(
                            &call.id,
                            "ask_user_question: `timeout_secs` must be -1 (wait indefinitely) or a non-negative number of seconds",
                        )
                    }
                    None => return ToolResult::error(&call.id, "ask_user_question: `timeout_secs` must be an integer"),
                },
            }
        } else {
            None
        };
        let id = format!("q_{}", call.id);
        let request = QuestionRequest { id: id.clone(), question: question.to_string(), options, multi_select, mode, timeout_secs };
        emit(ctx, "user_question/asked", serde_json::to_value(&request).unwrap_or(Value::Null));

        // Timed with an explicit timeout: wait up to `timeout_secs`, else return pending.
        if let (QuestionMode::Timed, Some(secs)) = (mode, timeout_secs) {
            let answer = tokio::select! {
                biased;
                _ = ctx.cancel.cancelled() => {
                    emit(ctx, "user_question/cancelled", json!({"id": id}));
                    return ToolResult::error(&call.id, "cancelled while waiting for the user's answer");
                }
                res = tokio::time::timeout(Duration::from_secs(u64::from(secs)), handler.ask(request)) => res,
            };
            return match answer {
                Ok(ans) => finish_answer(&call.id, ctx, &id, ans).await,
                Err(_) => {
                    emit(ctx, "user_question/pending", json!({"id": id}));
                    ToolResult::ok(
                        &call.id,
                        format!(
                            "{{\"status\":\"pending\",\"question_id\":\"{id}\"}}\nThe question was shown to the user but not answered yet. Continue without it; a late answer will arrive as a follow-up user message."
                        ),
                    )
                }
            };
        }

        // Blocking (or timed with no timeout): wait until answered or cancelled.
        let answer = tokio::select! {
            biased;
            _ = ctx.cancel.cancelled() => {
                emit(ctx, "user_question/cancelled", json!({"id": id}));
                return ToolResult::error(&call.id, "cancelled while waiting for the user's answer");
            }
            ans = handler.ask(request) => ans,
        };
        finish_answer(&call.id, ctx, &id, answer).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::question::{QuestionAnswer, QuestionHandler};
    use std::sync::{Arc, Mutex};

    struct FakeQuestioner {
        answer: QuestionAnswer,
        late: Mutex<Vec<(String, QuestionAnswer)>>,
        hang: bool,
        seen: Mutex<Vec<QuestionRequest>>,
    }

    impl FakeQuestioner {
        fn answering(answer: QuestionAnswer) -> Self {
            Self { answer, late: Mutex::new(Vec::new()), hang: false, seen: Mutex::new(Vec::new()) }
        }
        fn hanging() -> Self {
            Self { answer: QuestionAnswer::Cancelled, late: Mutex::new(Vec::new()), hang: true, seen: Mutex::new(Vec::new()) }
        }
    }

    #[async_trait]
    impl QuestionHandler for FakeQuestioner {
        async fn ask(&self, request: QuestionRequest) -> QuestionAnswer {
            self.seen.lock().unwrap().push(request);
            if self.hang {
                std::future::pending::<()>().await;
            }
            self.answer.clone()
        }
        fn take_late_answers(&self) -> Vec<(String, QuestionAnswer)> {
            std::mem::take(&mut *self.late.lock().unwrap())
        }
    }

    type Recorded = Arc<Mutex<Vec<(String, Value)>>>;

    fn ctx_with(q: Arc<dyn QuestionHandler>) -> (ToolCtx, Recorded) {
        let dir = std::env::temp_dir().join(format!("tea_ask_{}_{}", std::process::id(), rand_suffix()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let recorded: Recorded = Arc::new(Mutex::new(Vec::new()));
        let sink = recorded.clone();
        let mut ctx = ToolCtx::new(&dir, dir.join("artifacts"));
        ctx.events = Some(Arc::new(move |kind, data| {
            sink.lock().unwrap().push((kind.to_string(), data));
        }));
        ctx.questioner = Some(q);
        (ctx, recorded)
    }

    fn rand_suffix() -> u128 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
    }

    fn call(args: Value) -> ToolCall {
        ToolCall { id: "c1".into(), name: "ask_user_question".into(), arguments: args }
    }

    #[tokio::test]
    async fn no_answerer_returns_clear_error() {
        let dir = std::env::temp_dir().join(format!("tea_ask_none_{}", std::process::id()));
        let ctx = ToolCtx::new(&dir, dir.join("artifacts"));
        let r = AskUserQuestionTool.execute(&call(json!({"question": "Which?"})), &ctx).await;
        assert!(r.status.is_error());
        assert!(r.preview.contains("no interactive answerer is available"), "{}", r.preview);
    }

    #[tokio::test]
    async fn blocking_returns_selected_answer() {
        let q = Arc::new(FakeQuestioner::answering(QuestionAnswer::Selected { selected: vec!["A".into(), "B".into()] }));
        let (ctx, recorded) = ctx_with(q.clone());
        let r =
            AskUserQuestionTool.execute(&call(json!({"question": "Pick", "options": [{"label": "A"}, {"label": "B", "description": "second"}]})), &ctx).await;
        assert!(!r.status.is_error(), "{}", r.preview);
        assert_eq!(r.preview, "selected: A, B");
        let seen = q.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].id, "q_c1");
        assert_eq!(seen[0].options.len(), 2);
        assert_eq!(seen[0].options[1].description.as_deref(), Some("second"));
        assert_eq!(seen[0].mode, QuestionMode::Blocking);
        let evs = recorded.lock().unwrap();
        let kinds: Vec<&str> = evs.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(kinds, vec!["user_question/asked", "user_question/answered"]);
        assert_eq!(evs[1].1["late"], false);
        assert_eq!(evs[1].1["answer"]["outcome"], "selected");
    }

    #[tokio::test]
    async fn cancelled_answer_is_error() {
        let q = Arc::new(FakeQuestioner::answering(QuestionAnswer::Cancelled));
        let (ctx, recorded) = ctx_with(q);
        let r = AskUserQuestionTool.execute(&call(json!({"question": "Pick"})), &ctx).await;
        assert!(r.status.is_error());
        assert!(r.preview.contains("cancelled the question"), "{}", r.preview);
        assert!(recorded.lock().unwrap().iter().any(|(k, _)| k == "user_question/answered"));
    }

    #[tokio::test]
    async fn timed_timeout_returns_pending() {
        let q = Arc::new(FakeQuestioner::hanging());
        let (ctx, recorded) = ctx_with(q);
        let started = std::time::Instant::now();
        let r = AskUserQuestionTool.execute(&call(json!({"question": "Pick", "mode": "timed", "timeout_secs": 1})), &ctx).await;
        assert!(started.elapsed() < Duration::from_secs(5), "timed mode must not hang");
        assert!(!r.status.is_error(), "{}", r.preview);
        assert!(r.preview.contains("\"status\":\"pending\""), "{}", r.preview);
        assert!(r.preview.contains("\"question_id\":\"q_c1\""), "{}", r.preview);
        let evs = recorded.lock().unwrap();
        let kinds: Vec<&str> = evs.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(kinds, vec!["user_question/asked", "user_question/pending"]);
    }

    #[tokio::test]
    async fn timed_minus_one_waits_for_answer() {
        let q = Arc::new(FakeQuestioner::answering(QuestionAnswer::FreeText { text: "custom".into() }));
        let (ctx, _recorded) = ctx_with(q.clone());
        let r = AskUserQuestionTool.execute(&call(json!({"question": "Pick", "mode": "timed", "timeout_secs": -1})), &ctx).await;
        assert!(!r.status.is_error(), "{}", r.preview);
        assert_eq!(r.preview, "answer: custom");
        assert_eq!(q.seen.lock().unwrap()[0].timeout_secs, None);
    }

    #[tokio::test]
    async fn validates_question_and_options() {
        let q = Arc::new(FakeQuestioner::answering(QuestionAnswer::Cancelled));
        let (ctx, _recorded) = ctx_with(q);
        let empty = AskUserQuestionTool.execute(&call(json!({"question": "   "})), &ctx).await;
        assert!(empty.status.is_error());
        let too_many: Vec<Value> = (0..13).map(|i| json!({"label": format!("o{i}")})).collect();
        let r = AskUserQuestionTool.execute(&call(json!({"question": "Pick", "options": too_many})), &ctx).await;
        assert!(r.status.is_error());
        assert!(r.preview.contains("at most 12 options"), "{}", r.preview);
        let empty_label = AskUserQuestionTool.execute(&call(json!({"question": "Pick", "options": [{"label": " "}]})), &ctx).await;
        assert!(empty_label.status.is_error());
    }
}
