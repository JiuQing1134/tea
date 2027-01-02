use std::sync::Arc;
use std::time::{Duration, Instant};
use tea_protocol::{ToolCall, ToolResult, ToolStatus};
use tea_tools::change_gate::ChangeGate;
use tea_tools::tool::{Tool, ToolCtx, ToolRegistry};

/// How much longer than its time limit a call may take that is already
/// changing files. That is a matter of milliseconds unless the disk hangs.
const CHANGE_GRACE: Duration = Duration::from_secs(30);

/// A call that is dropped while it waits must not change files later on.
struct GiveUpOnDrop(ChangeGate);

impl Drop for GiveUpOnDrop {
    fn drop(&mut self) {
        self.0.give_up();
    }
}

/// Execute tool calls: consecutive read-only/parallel-safe calls run concurrently,
/// everything else runs serially in order (§10.4, §16.4).
pub async fn dispatch_calls(registry: Arc<ToolRegistry>, calls: Vec<ToolCall>, ctx: &ToolCtx) -> Vec<ToolResult> {
    let mut results = Vec::with_capacity(calls.len());
    let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(2, 16);
    let permits = Arc::new(tokio::sync::Semaphore::new(workers));
    let mut i = 0;
    while i < calls.len() {
        if is_parallel(&registry, &calls[i]) {
            let mut j = i;
            while j < calls.len() && is_parallel(&registry, &calls[j]) {
                j += 1;
            }
            // Spawn onto Tokio workers so synchronous CPU/FS tool futures actually
            // overlap; `join_all` on same-task futures ran them sequentially.
            let handles: Vec<(String, tokio::task::JoinHandle<ToolResult>)> = calls[i..j]
                .iter()
                .cloned()
                .map(|call| {
                    let id = call.id.clone();
                    let reg = registry.clone();
                    let ctx = ctx.clone();
                    let permits = permits.clone();
                    let handle = tokio::spawn(async move {
                        let _permit = permits.acquire_owned().await.ok();
                        run_one(reg, call, ctx).await
                    });
                    (id, handle)
                })
                .collect();
            for (id, handle) in handles {
                match handle.await {
                    Ok(result) => results.push(result),
                    Err(error) => results.push(ToolResult::error(&id, format!("parallel tool task failed: {error}"))),
                }
            }
            i = j;
        } else {
            let r = run_one(registry.clone(), calls[i].clone(), ctx.clone()).await;
            results.push(r);
            i += 1;
        }
    }
    results
}

fn is_parallel(registry: &ToolRegistry, call: &ToolCall) -> bool {
    registry.is_parallel_safe(&call.name)
}

async fn run_one(registry: Arc<ToolRegistry>, call: ToolCall, ctx: ToolCtx) -> ToolResult {
    match registry.get(&call.name) {
        Some(tool) => execute_with_step_timeout(tool.as_ref(), &call, &ctx).await,
        None => ToolResult::error(&call.id, format!("unknown tool `{}`. Available tools: {}", call.name, registry.names().join(", "))),
    }
}

/// Format a millisecond timeout as a compact seconds label ("120s", "0.3s").
pub fn step_timeout_label(ms: u64) -> String {
    if ms == 0 {
        return "0s".to_string();
    }
    if ms.is_multiple_of(1000) {
        format!("{}s", ms / 1000)
    } else {
        let secs = format!("{:.3}", ms as f64 / 1000.0);
        format!("{}s", secs.trim_end_matches('0').trim_end_matches('.'))
    }
}

/// Build the `ToolStatus::Timeout` result returned to the model when a tool
/// call exceeds the per-step timeout. The preview explains what happened and
/// what can be done next, so the agent itself decides whether to keep waiting,
/// read existing output, skip, or finish with what it has.
pub fn step_timeout_result(call: &ToolCall, elapsed: Duration, step_timeout_ms: u64) -> ToolResult {
    let label = step_timeout_label(step_timeout_ms);
    let preview = if call.name == "job" {
        let id = call.arguments.get("id").and_then(|v| v.as_str()).unwrap_or("...");
        format!(
            "[step timeout] `job` exceeded the {label} step timeout while waiting; the job is still running in the background. Decide what to do next: continue waiting with job(action=\"wait\", id=\"{id}\"), read existing output with job(action=\"output\", id=\"{id}\"), stop it with job(action=\"kill\", id=\"{id}\"), or skip it and finish with what you have."
        )
    } else {
        format!(
            "[step timeout] `{}` exceeded the {label} step timeout. Decide what to do next: continue waiting (e.g. job wait / retry in background), read existing output, skip, or finish with what you have. (No partial output is available from this tool; the call was interrupted.)",
            call.name
        )
    };
    let mut r = ToolResult::error(&call.id, preview);
    r.status = ToolStatus::Timeout;
    r.duration_ms = elapsed.as_millis() as u64;
    r
}

/// Execute one tool call with the per-step timeout applied when
/// `ctx.step_timeout_ms > 0`. Tools that enforce the step timeout themselves
/// (`shell` hands a still-running process to the job registry) are awaited
/// directly so their own Timeout result wins.
pub async fn execute_with_step_timeout(tool: &dyn Tool, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
    let step_ms = ctx.step_timeout_ms;
    let changes = ChangeGate::default();
    let _stop = GiveUpOnDrop(changes.clone());
    let ctx = &ToolCtx { changes: changes.clone(), ..ctx.clone() };
    if step_ms == 0 || tool.handles_step_timeout_for(call) {
        return tool.execute(call, ctx).await;
    }
    let started = Instant::now();
    let mut running = tool.execute(call, ctx);
    if let Ok(result) = tokio::time::timeout(Duration::from_millis(step_ms), &mut running).await {
        return result;
    }
    if changes.give_up() {
        return step_timeout_result(call, started.elapsed(), step_ms);
    }
    // Files are changing. Only the real result tells which, and how to undo it.
    tokio::time::timeout(CHANGE_GRACE, running).await.unwrap_or_else(|_| {
        let mut result = step_timeout_result(call, started.elapsed(), step_ms);
        result.preview.push_str(" It had begun to change files and may still do so: read them again before you go on.");
        result
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::Mutex;
    use std::time::Duration;
    use tea_protocol::{ToolResult, ToolSpec, ToolStatus};
    use tea_tools::tool::{schema_object, Tool};
    use tokio::sync::Barrier;

    struct BarrierRead {
        barrier: Arc<Barrier>,
    }
    #[async_trait]
    impl Tool for BarrierRead {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "bread".into(),
                description: "".into(),
                schema: schema_object(serde_json::json!({}), &[]),
                read_only: true,
                parallel_safe: true,
                irreversible: false,
            }
        }
        async fn execute(&self, call: &ToolCall, _ctx: &ToolCtx) -> ToolResult {
            self.barrier.wait().await;
            ToolResult::ok(&call.id, "ok")
        }
    }

    struct OrderWrite {
        log: Arc<Mutex<Vec<String>>>,
    }
    #[async_trait]
    impl Tool for OrderWrite {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: "bwrite".into(),
                description: "".into(),
                schema: schema_object(serde_json::json!({}), &[]),
                read_only: false,
                parallel_safe: false,
                irreversible: true,
            }
        }
        async fn execute(&self, call: &ToolCall, _ctx: &ToolCtx) -> ToolResult {
            tokio::time::sleep(Duration::from_millis(10)).await;
            self.log.lock().unwrap().push(call.id.clone());
            ToolResult::ok(&call.id, "ok")
        }
    }

    fn call(id: &str, name: &str) -> ToolCall {
        ToolCall { id: id.into(), name: name.into(), arguments: serde_json::json!({}) }
    }

    #[tokio::test]
    async fn parallel_reads_overlap() {
        let barrier = Arc::new(Barrier::new(2));
        let mut reg = ToolRegistry::new();
        reg.register(Arc::new(BarrierRead { barrier: barrier.clone() }));
        let reg = Arc::new(reg);
        let ctx = ToolCtx::new(std::env::temp_dir(), std::env::temp_dir().join("art"));
        // If calls ran serially this would deadlock; wrap in a timeout.
        let fut = dispatch_calls(reg, vec![call("c1", "bread"), call("c2", "bread")], &ctx);
        let res = tokio::time::timeout(Duration::from_secs(2), fut).await.expect("reads should run concurrently");
        assert_eq!(res.len(), 2);
        assert!(res.iter().all(|r| !r.status.is_error()));
    }

    #[tokio::test]
    async fn writes_run_serially_in_order() {
        let log = Arc::new(Mutex::new(Vec::new()));
        let mut reg = ToolRegistry::new();
        reg.register(Arc::new(OrderWrite { log: log.clone() }));
        let reg = Arc::new(reg);
        let ctx = ToolCtx::new(std::env::temp_dir(), std::env::temp_dir().join("art"));
        let res = dispatch_calls(reg, vec![call("w1", "bwrite"), call("w2", "bwrite")], &ctx).await;
        assert_eq!(res.len(), 2);
        assert_eq!(*log.lock().unwrap(), vec!["w1".to_string(), "w2".to_string()]);
    }

    #[tokio::test]
    async fn unknown_tool_is_error_result() {
        let reg = Arc::new(ToolRegistry::new());
        let ctx = ToolCtx::new(std::env::temp_dir(), std::env::temp_dir().join("art"));
        let res = dispatch_calls(reg, vec![call("c1", "nope")], &ctx).await;
        assert!(res[0].status.is_error());
        assert!(res[0].preview.contains("unknown tool"));
    }

    struct SlowTool {
        name: &'static str,
    }
    #[async_trait]
    impl Tool for SlowTool {
        fn spec(&self) -> ToolSpec {
            ToolSpec {
                name: self.name.into(),
                description: "".into(),
                schema: schema_object(serde_json::json!({}), &[]),
                read_only: false,
                parallel_safe: false,
                irreversible: false,
            }
        }
        async fn execute(&self, call: &ToolCall, _ctx: &ToolCtx) -> ToolResult {
            tokio::time::sleep(Duration::from_secs(30)).await;
            ToolResult::ok(&call.id, "too late")
        }
    }

    #[tokio::test]
    async fn explicit_verify_timeout_overrides_short_step_limit() {
        let dir = std::env::temp_dir().join(format!("tea_verify_step_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut ctx = ToolCtx::new(&dir, dir.join("artifacts"));
        ctx.step_timeout_ms = 10;
        let slow = if cfg!(windows) { "ping -n 2 127.0.0.1 >nul" } else { "sleep 0.1" };
        let mut check = call("check", "verify");
        check.arguments = serde_json::json!({"commands":[slow],"timeout_secs":5});
        let result = execute_with_step_timeout(&tea_tools::VerifyTool, &check, &ctx).await;
        assert_eq!(result.status, tea_protocol::ToolStatus::Ok, "{}", result.preview);
        check.arguments = serde_json::json!({"commands":[slow]});
        let result = execute_with_step_timeout(&tea_tools::VerifyTool, &check, &ctx).await;
        assert_eq!(result.status, tea_protocol::ToolStatus::Timeout);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn step_timeout_interrupts_slow_tool_and_returns_guidance() {
        let mut reg = ToolRegistry::new();
        reg.register(Arc::new(SlowTool { name: "slow" }));
        let reg = Arc::new(reg);
        let mut ctx = ToolCtx::new(std::env::temp_dir(), std::env::temp_dir().join("art"));
        ctx.step_timeout_ms = 50;
        let started = std::time::Instant::now();
        let res = dispatch_calls(reg, vec![call("c1", "slow")], &ctx).await;
        assert!(started.elapsed() < Duration::from_secs(5), "step timeout must interrupt promptly");
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].status, ToolStatus::Timeout, "{}", res[0].preview);
        let p = &res[0].preview;
        assert!(p.contains("[step timeout] `slow` exceeded the 0.05s step timeout"), "{p}");
        assert!(p.contains("No partial output is available from this tool"), "{p}");
        assert!(p.contains("Decide what to do next: continue waiting"), "{p}");
        assert!(p.contains("skip, or finish with what you have"), "{p}");
        assert!(res[0].duration_ms >= 40, "{}", res[0].duration_ms);
    }

    #[tokio::test]
    async fn step_timeout_of_job_wait_explains_the_job_is_still_running() {
        let mut reg = ToolRegistry::new();
        reg.register(Arc::new(SlowTool { name: "job" }));
        let reg = Arc::new(reg);
        let mut ctx = ToolCtx::new(std::env::temp_dir(), std::env::temp_dir().join("art"));
        ctx.step_timeout_ms = 200;
        let c = ToolCall { id: "j1".into(), name: "job".into(), arguments: serde_json::json!({"action":"wait","id":"job_7"}) };
        let res = dispatch_calls(reg, vec![c], &ctx).await;
        assert_eq!(res[0].status, ToolStatus::Timeout, "{}", res[0].preview);
        let p = &res[0].preview;
        assert!(p.contains("`job` exceeded the 0.2s step timeout"), "{p}");
        assert!(p.contains("the job is still running in the background"), "{p}");
        assert!(p.contains("job(action=\"output\", id=\"job_7\")"), "{p}");
        assert!(p.contains("job(action=\"wait\", id=\"job_7\")"), "{p}");
        assert!(p.contains("job(action=\"kill\", id=\"job_7\")"), "{p}");
        assert!(p.contains("or skip it and finish with what you have"), "{p}");
    }
}
