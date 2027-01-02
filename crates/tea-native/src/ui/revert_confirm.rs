//! Undoing an AI change, and the question that comes first if that would undo
//! something of the user's as well.

use super::overlays::{commit_window, float_pos, overlay_frame, window_header, window_layer_id, window_order};
use super::{Btn, RowButton};
use crate::app::{normalize_change_path, NativeApp, Pending};
use crate::i18n::{t, tv};
use eframe::egui::{self, Align, Layout, RichText};
use serde_json::{json, Value};

pub const WINDOW: &str = "revert-confirm";

/// An undo that waits for the user's answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RevertConfirm {
    pub path: String,
    pub at_stake: AtStake,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AtStake {
    /// Text in the editor that is not saved yet.
    Unsaved,
    /// Changes in the file that the AI did not make.
    OtherChanges,
}

impl NativeApp {
    /// Send `change_revert` for a pending AI change. Without a running session, toast
    /// and do nothing.
    pub fn request_change_revert(&mut self, path: &str) {
        if self.rpc.is_none() {
            self.state.toast("error", t("No session running"));
            return;
        }
        let path = normalize_change_path(path);
        if self.files.get(&path).is_some_and(|buffer| buffer.dirty) {
            self.revert_confirm = Some(RevertConfirm { path, at_stake: AtStake::Unsaved });
            return;
        }
        self.send_change_revert(path, false);
    }

    fn send_change_revert(&mut self, path: String, force: bool) {
        let editor = self.files.get(&path).map(|buffer| buffer.content.clone());
        self.rpc_request(json!({"type": "change_revert", "path": path, "force": force}), Pending::ChangeRevert { path, editor });
    }

    /// The user wants the undo in spite of what is at stake.
    pub fn confirm_change_revert(&mut self) {
        let Some(RevertConfirm { path, at_stake }) = self.revert_confirm.take() else { return };
        // After unsaved text, the file itself may raise the other question.
        self.send_change_revert(path, at_stake == AtStake::OtherChanges);
    }

    pub(crate) fn change_revert_failed(&mut self, path: &str, response: &Value) {
        if response["data"]["code"] == "other_changes" {
            self.revert_confirm = Some(RevertConfirm { path: normalize_change_path(path), at_stake: AtStake::OtherChanges });
            return;
        }
        let error = response["error"].as_str().unwrap_or("unknown error");
        self.state.toast("error", error.to_string());
    }
}

/// What to say after an undo.
pub(crate) fn reverted_text(data: &Value) -> String {
    match data["new_artifact"].as_str() {
        Some(copy) if data["other_changes"] == true => {
            tv("Change reverted. The version with the other changes is kept in {file}", &[("file", &format!(".tea/artifacts/{copy}"))])
        }
        _ => t("Change reverted"),
    }
}

/// Esc is handled by the single Esc dispatcher (`ui::dispatch_escape`).
pub(super) fn draw(app: &mut NativeApp, ctx: &egui::Context) {
    let Some(RevertConfirm { path, at_stake }) = app.revert_confirm.clone() else { return };
    let pal = app.theme.palette();
    let (pos, dragging) = float_pos(app, ctx, WINDOW, 420.0, 190.0);
    ctx.move_to_top(window_layer_id(WINDOW));
    let question = match at_stake {
        AtStake::Unsaved => "“{path}” has unsaved changes in the editor. Reverting loads the file again and discards them.",
        AtStake::OtherChanges => {
            "“{path}” also holds changes that the AI did not make, for example your own. Reverting takes the file back to before the AI's first change, so they go too. A copy of the current file is kept."
        }
    };
    let mut answer = None;
    let area = egui::Area::new(window_layer_id(WINDOW).id).order(window_order(WINDOW)).fixed_pos(pos).show(ctx, |ui| {
        overlay_frame(pal).show(ui, |ui| {
            ui.set_width(380.0);
            ui.with_layout(Layout::top_down(Align::Min), |ui| {
                if window_header(ui, pal, WINDOW, &t("Revert change"), true) {
                    answer = Some(false);
                }
                ui.add(egui::Label::new(RichText::new(tv(question, &[("path", &path)])).size(12.0).color(pal.text_2)).wrap());
                ui.add_space(10.0);
                let (cancel, revert) = (t("Cancel"), t("Revert change"));
                match super::split_button_row(ui, pal, &[RowButton::new(&cancel, Btn::Ghost, true)], &[RowButton::new(&revert, Btn::Danger, true)]) {
                    Some(0) => answer = Some(false),
                    Some(_) => answer = Some(true),
                    None => {}
                }
            });
        });
    });
    commit_window(app, WINDOW, pos, dragging, area.response.rect);
    match answer {
        Some(true) => app.confirm_change_revert(),
        Some(false) => app.revert_confirm = None,
        None => {}
    }
}
