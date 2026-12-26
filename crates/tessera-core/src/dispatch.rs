use futures_util::future::join_all;
use std::sync::Arc;
use tessera_protocol::{ToolCall, ToolResult};
use tessera_tools::tool::{ToolCtx, ToolRegistry};

/// Execute tool calls: consecutive read-only/parallel-safe calls run concurrently,
/// everything else runs serially in order (§10.4, §16.4).
pub async fn dispatch_calls(
    registry: Arc<ToolRegistry>,
    calls: Vec<ToolCall>,
    ctx: &ToolCtx,
) -> Vec<ToolResult> {
    let mut results = Vec::with_capacity(calls.len());
    let mut i = 0;
    while i < calls.len() {
        if is_parallel(&registry, &calls[i]) {
            let mut j = i;
            while j < calls.len() && is_parallel(&registry, &calls[j]) {
                j += 1;
            }
            let batch: Vec<ToolCall> = calls[i..j].to_vec();
            let futs = batch.into_iter().map(|call| {
                let reg = registry.clone();
                let ctx = ctx.clone();
                async move { run_one(reg, call, ctx).await }
            });
            results.extend(join_all(futs).await);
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
    registry
        .get(&call.name)
        .map(|t| {
            let s = t.spec();
            s.read_only && s.parallel_safe
        })
        .unwrap_or(false)
}

async fn run_one(registry: Arc<ToolRegistry>, call: ToolCall, ctx: ToolCtx) -> ToolResult {
    match registry.get(&call.name) {
        Some(tool) => tool.execute(&call, &ctx).await,
        None => ToolResult::error(
            &call.id,
            format!(
                "unknown tool `{}`. Available tools: {}",
                call.name,
                registry.names().join(", ")
            ),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use std::sync::Mutex;
    use std::time::Duration;
    use tessera_protocol::{ToolResult, ToolSpec};
    use tessera_tools::tool::{schema_object, Tool};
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
}
