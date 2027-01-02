//! Undoing an AI change must not silently take the user's own work along.

use super::*;
use crate::app::{FileBuf, Pending};
use crate::rpc::UiMsg;
use crate::ui::revert_confirm::{AtStake, RevertConfirm, WINDOW};
use serde_json::{json, Value};

fn answer(h: &mut Headless, response: Value) {
    h.app.pending.insert("c1".into(), Pending::ChangeRevert { path: "a.rs".into(), editor: None });
    h.app.handle_msg(UiMsg::Record(response), &h.ctx);
}

#[test]
fn a_refused_undo_asks_and_then_insists() {
    let mut h = Headless::new(1280.0, 800.0);
    let commands = sent(&mut h, |h| h.app.request_change_revert("./a.rs"));
    assert_eq!((&commands[0]["path"], &commands[0]["force"]), (&json!("a.rs"), &json!(false)), "{commands:?}");

    let toasts = h.app.state.toasts.len();
    answer(&mut h, json!({"type": "response", "id": "c1", "command": "change_revert", "success": false, "error": "no", "data": {"code": "other_changes"}}));
    assert_eq!(h.app.revert_confirm, Some(RevertConfirm { path: "a.rs".into(), at_stake: AtStake::OtherChanges }));
    assert_eq!(h.app.state.toasts.len(), toasts, "the question takes the place of the error");
    h.step(vec![]);
    h.step(vec![]);
    assert!(h.app.window_rects.contains_key(WINDOW), "the question is drawn");
    assert!(h.app.blocking_modal_active());

    let commands = sent(&mut h, |h| h.app.confirm_change_revert());
    assert_eq!((&commands[0]["path"], &commands[0]["force"]), (&json!("a.rs"), &json!(true)), "{commands:?}");
    assert!(h.app.revert_confirm.is_none());

    // Where the user's version went is worth knowing.
    answer(
        &mut h,
        json!({"type": "response", "id": "c1", "command": "change_revert", "success": true,
            "data": {"path": "a.rs", "reverted": true, "existed": true, "new_artifact": "art_1", "other_changes": true}}),
    );
    assert!(h.app.state.toasts.last().unwrap().text.contains(".tea/artifacts/art_1"));
}

#[test]
fn unsaved_text_is_not_discarded_without_asking() {
    let mut h = Headless::new(1280.0, 800.0);
    h.app.files.insert("a.rs".into(), FileBuf { content: "typed".into(), original: "saved".into(), dirty: true, ..Default::default() });
    let commands = sent(&mut h, |h| h.app.request_change_revert("a.rs"));
    assert!(commands.is_empty(), "{commands:?}");
    assert_eq!(h.app.revert_confirm.as_ref().map(|question| question.at_stake), Some(AtStake::Unsaved));

    // Esc means no, and the text stays.
    h.step(vec![]);
    h.key(Key::Escape, Modifiers::NONE);
    assert!(h.app.revert_confirm.is_none());
    assert_eq!(h.app.files["a.rs"].content, "typed");

    // A yes is about the text in the editor only. The file may hold other changes.
    h.app.revert_confirm = Some(RevertConfirm { path: "a.rs".into(), at_stake: AtStake::Unsaved });
    let commands = sent(&mut h, |h| h.app.confirm_change_revert());
    assert_eq!(commands[0]["force"], false, "{commands:?}");
}
