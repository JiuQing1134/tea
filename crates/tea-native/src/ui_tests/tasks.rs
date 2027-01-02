//! Isolated tasks in the sidebar.

use super::*;
use crate::app::Pending;
use crate::rpc::UiMsg;
use serde_json::json;

fn answer(h: &mut Headless, success: bool) {
    h.app.pending.insert("c1".into(), Pending::TaskAction { verb: "cleanup".into(), id: "task_1".into() });
    let task = json!({"id": "task_1", "title": "job", "status": "done"});
    h.app.handle_msg(
        UiMsg::Record(
            json!({"type": "response", "id": "c1", "command": "task_cleanup", "success": success, "error": "uncommitted changes", "data": {"task": task}}),
        ),
        &h.ctx,
    );
}

/// An agent rarely commits, so the first answer to "Clean up" is usually a refusal.
#[test]
fn work_is_only_discarded_when_the_user_insists() {
    let mut h = Headless::new(1280.0, 800.0);
    let cleanup = |h: &mut Headless, id: &str| sent(h, |h| h.app.task_action("cleanup", id)).remove(0)["force"].clone();
    assert_eq!(cleanup(&mut h, "task_1"), false);
    answer(&mut h, false);
    assert!(h.app.state.toasts.last().unwrap().text.contains("uncommitted changes"), "the reason is shown");
    assert_eq!(cleanup(&mut h, "task_2"), false, "only the task that was asked about");
    assert_eq!(cleanup(&mut h, "task_1"), true);
    answer(&mut h, true);
    assert_eq!(cleanup(&mut h, "task_1"), false);
}
