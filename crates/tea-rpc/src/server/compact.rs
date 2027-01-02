use super::*;

/// Manual compaction shares the main turn slot but has its own RPC response.
pub(super) async fn run(id: Option<String>, runner: Arc<Runner>, log: Arc<Mutex<EventLog>>, cfg: RunConfig, cancel: CancellationToken) -> RpcOut {
    let prior = tea_session::resume_state(log.lock().unwrap().events()).messages;
    let task = tea_core::current_request(&prior);
    let mut messages = vec![Message::system(runner.build_system_prompt_for(&cfg))];
    messages.extend(prior);
    let before = messages.len();
    let mut response = None;
    // Four recent messages let an explicit request fold even a short history.
    let folded = runner
        .compact_cancellable(&messages, &task, &cfg, 4, &cancel, |after, result| {
            let snapshot: Vec<_> = after.iter().filter(|m| m.role != tea_protocol::Role::System).collect();
            let mut data = serde_json::json!({
                "manual": true,
                "before_messages": before,
                "after_messages": snapshot.len(),
                "dropped_messages": result.dropped_messages,
                "evidence_records": result.evidence.len(),
                "summary_chars": result.summary.chars().count(),
                "llm_summary": cfg.compaction_llm,
            });
            let mut log = log.lock().unwrap();
            log.emit("context/compacted", data.clone());
            log.emit("context/checkpoint", serde_json::to_value(&result.checkpoint).unwrap_or_default());
            log.emit("context/snapshot", serde_json::json!({"messages": snapshot, "reason": "manual"}));
            data.as_object_mut().unwrap().remove("manual");
            data["compacted"] = true.into();
            response = Some(data);
        })
        .await;
    if response.is_some() && folded.is_none() {
        return RpcOut::err(id, "compact", "could not persist compacted history");
    }
    if response.is_none() && cancel.is_cancelled() {
        return RpcOut::err(id, "compact", "cancelled");
    }
    RpcOut::ok(
        id,
        "compact",
        Some(response.unwrap_or_else(|| {
            serde_json::json!({
                "compacted": false, "reason": "nothing to compact", "before_messages": before,
            })
        })),
    )
}
