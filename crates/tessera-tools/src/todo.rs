use crate::tool::*;
use async_trait::async_trait;
use serde_json::json;
use tessera_protocol::{ToolCall, ToolResult, ToolSpec};

/// Session-scoped todo list (in-memory). Replaces the list when `todos` is
/// provided; returns the current list otherwise.
pub struct TodoTool;

fn render(items: &[TodoItem]) -> String {
    if items.is_empty() {
        return "(todo list is empty)".to_string();
    }
    let mut out = String::new();
    let mut done = 0usize;
    for it in items {
        let mark = match it.status.as_str() {
            "completed" => {
                done += 1;
                "[x]"
            }
            "in_progress" => "[~]",
            _ => "[ ]",
        };
        out.push_str(&format!("{mark} {}\n", it.content));
    }
    out.push_str(&format!("({done}/{} completed)", items.len()));
    out
}

#[async_trait]
impl Tool for TodoTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "todo".into(),
            description: "Maintain a short session todo list. Provide `todos` to replace the whole list (status: pending | in_progress | completed); omit it to read the current list. Keep at most one item in_progress.".into(),
            schema: schema_object(
                json!({
                    "todos": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "content": {"type": "string"},
                                "status": {"type": "string", "enum": ["pending", "in_progress", "completed"]}
                            },
                            "required": ["content", "status"]
                        }
                    }
                }),
                &[],
            ),
            read_only: false,
            parallel_safe: false,
            irreversible: false,
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        if let Some(arr) = call.arguments.get("todos") {
            let Some(items_arr) = arr.as_array() else {
                return ToolResult::error(&call.id, "`todos` must be an array");
            };
            let mut items = Vec::with_capacity(items_arr.len());
            let mut in_progress = 0usize;
            for (i, v) in items_arr.iter().enumerate() {
                let content = v.get("content").and_then(|x| x.as_str()).unwrap_or("").trim();
                if content.is_empty() {
                    return ToolResult::error(&call.id, format!("todos[{i}].content must be non-empty"));
                }
                let status = v.get("status").and_then(|x| x.as_str()).unwrap_or("");
                if !matches!(status, "pending" | "in_progress" | "completed") {
                    return ToolResult::error(
                        &call.id,
                        format!("todos[{i}].status must be pending | in_progress | completed"),
                    );
                }
                if status == "in_progress" {
                    in_progress += 1;
                }
                items.push(TodoItem { content: content.to_string(), status: status.to_string() });
            }
            if in_progress > 1 {
                return ToolResult::error(
                    &call.id,
                    format!("at most one todo can be in_progress (got {in_progress})"),
                );
            }
            // Recover from a poisoned lock instead of panicking: a previous panic while
            // holding the list must not take the todo tool down permanently.
            *ctx.todos.lock().unwrap_or_else(|e| e.into_inner()) = items;
        }
        let items = ctx.todos.lock().unwrap_or_else(|e| e.into_inner()).clone();
        ToolResult::ok(&call.id, render(&items))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn replace_read_and_validate() {
        let dir = std::env::temp_dir().join(format!("tessera_todo_test_{}", std::process::id()));
        let ctx = ToolCtx::new(&dir, dir.join("artifacts"));
        let set = ToolCall {
            id: "c1".into(),
            name: "todo".into(),
            arguments: json!({"todos": [
                {"content": "read code", "status": "completed"},
                {"content": "write fix", "status": "in_progress"}
            ]}),
        };
        let r = TodoTool.execute(&set, &ctx).await;
        assert_eq!(r.status, tessera_protocol::ToolStatus::Ok);
        assert!(r.preview.contains("[x] read code"));
        assert!(r.preview.contains("[~] write fix"));
        assert!(r.preview.contains("(1/2 completed)"));

        let read = ToolCall { id: "c2".into(), name: "todo".into(), arguments: json!({}) };
        let r = TodoTool.execute(&read, &ctx).await;
        assert!(r.preview.contains("write fix"));

        let bad = ToolCall {
            id: "c3".into(),
            name: "todo".into(),
            arguments: json!({"todos": [{"content": "x", "status": "doing"}]}),
        };
        let r = TodoTool.execute(&bad, &ctx).await;
        assert_eq!(r.status, tessera_protocol::ToolStatus::Error);
        // Existing list unchanged after invalid update.
        let r = TodoTool.execute(&read, &ctx).await;
        assert!(r.preview.contains("write fix"));
    }

    #[tokio::test]
    async fn poisoned_mutex_does_not_panic() {
        let dir = std::env::temp_dir().join(format!("tessera_todo_poison_test_{}", std::process::id()));
        let ctx = ToolCtx::new(&dir, dir.join("artifacts"));
        let todos = ctx.todos.clone();
        let _ = std::thread::spawn(move || {
            let _guard = todos.lock().unwrap();
            panic!("poison the todo mutex");
        })
        .join();
        assert!(ctx.todos.is_poisoned());

        let call = ToolCall {
            id: "p1".into(),
            name: "todo".into(),
            arguments: json!({"todos": [{"content": "still works", "status": "pending"}]}),
        };
        let r = TodoTool.execute(&call, &ctx).await;
        assert_eq!(r.status, tessera_protocol::ToolStatus::Ok);
        assert!(r.preview.contains("[ ] still works"));
    }
}
