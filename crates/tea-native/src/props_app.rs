//! Property tests for `NativeApp` editor/close/draft/catalog/dialog state
//! (BUG-080 close confirmation, BUG-081 stale-write protection, BUG-082 crash drafts,
//! BUG-105 folder-picker single-instance guard, BUG-106 catalog detail clearing).

use proptest::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::*;

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 10, max_shrink_iters: 512, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

fn fs_cfg() -> ProptestConfig {
    ProptestConfig { cases: 12, max_shrink_iters: 512, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("tea_native_app_props_{tag}_{}_{}_{}", std::process::id(), nanos, n));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn new_app(ctx: &egui::Context, cfg: &Path) -> NativeApp {
    NativeApp::with_ctx_test(ctx, cfg.to_path_buf())
}

/// Run one trivial frame to flush queued viewport commands; returns the root commands.
fn frame_commands(ctx: &egui::Context, mut f: impl FnMut(&egui::Context)) -> Vec<egui::ViewportCommand> {
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 640.0));
    let out = ctx.run(egui::RawInput { screen_rect: Some(screen), time: Some(1.0), ..Default::default() }, |ctx| f(ctx));
    out.viewport_output.get(&egui::ViewportId::ROOT).map(|v| v.commands.clone()).unwrap_or_default()
}

fn has_close(cmd: &[egui::ViewportCommand]) -> bool {
    cmd.iter().any(|c| matches!(c, egui::ViewportCommand::Close))
}

// =====================================================================
// BUG-080: dirty editor close confirmation state machine
// =====================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ModelIntent {
    Tab(usize),
    App,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ModelConfirm {
    intent: ModelIntent,
    paths: Vec<String>,
}

struct EditorModel {
    names: Vec<String>,
    open: Vec<bool>,
    dirty: Vec<bool>,
    buf: Vec<String>,
    disk: Vec<String>,
    original: Vec<String>,
    confirm: Option<ModelConfirm>,
}

impl EditorModel {
    fn dirty_paths(&self) -> Vec<String> {
        let mut v: Vec<String> = (0..self.names.len()).filter(|&i| self.open[i] && self.dirty[i]).map(|i| self.names[i].clone()).collect();
        v.sort();
        v
    }
}

/// Compare the app's confirmation state against the model's, using the tab path string.
fn assert_confirm_matches(app: &NativeApp, model: &EditorModel, context: &str) {
    match (&app.close_confirm, &model.confirm) {
        (None, None) => {}
        (Some(c), Some(m)) => {
            let mut paths = c.paths.clone();
            paths.sort();
            assert_eq!(paths, m.paths, "{context}: confirm paths");
            match (&c.intent, &m.intent) {
                (CloseIntent::App, ModelIntent::App) => {}
                (CloseIntent::Tab(id), ModelIntent::Tab(idx)) => {
                    assert_eq!(id, &format!("file:{}", model.names[*idx]), "{context}: confirm tab id");
                }
                other => panic!("{context}: confirm intent mismatch: {other:?}"),
            }
        }
        (app_c, model_c) => panic!("{context}: close_confirm mismatch: app={:?} model={model_c:?}", app_c.as_ref().map(|c| &c.paths)),
    }
}

fn assert_editor_state(app: &NativeApp, model: &EditorModel, context: &str) {
    let open_tabs: Vec<String> = app.tabs.iter().filter(|t| t.kind == TabKind::File).filter_map(|t| t.path.clone()).collect();
    for (i, name) in model.names.iter().enumerate() {
        assert_eq!(open_tabs.contains(name), model.open[i], "{context}: tab presence for {name}");
        match app.files.get(name) {
            Some(buf) if model.open[i] => {
                assert_eq!(buf.content, model.buf[i], "{context}: buffer content for {name}");
                assert_eq!(buf.dirty, model.dirty[i], "{context}: dirty flag for {name}");
                assert_eq!(buf.original, model.original[i], "{context}: original snapshot for {name}");
            }
            None if !model.open[i] => {}
            other => panic!("{context}: file buffer presence mismatch for {name}: {:?}", other.map(|b| b.dirty)),
        }
        let on_disk = std::fs::read_to_string(app.root_path.as_ref().unwrap().join(name)).unwrap_or_default();
        assert_eq!(on_disk, model.disk[i], "{context}: on-disk content for {name}");
    }
    assert_confirm_matches(app, model, context);
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-080: for arbitrary edits followed by tab-close / window-close / cancel /
    /// save-and-close / discard-and-close sequences, a dirty buffer is never discarded
    /// without an explicit decision: closing a dirty tab or window surfaces a CloseConfirm
    /// and keeps buffer + file intact; Cancel changes nothing; Discard closes/clears without
    /// writing; Save writes the buffer then closes; clean tabs close immediately.
    #[test]
    fn prop_bug_080_dirty_close_requires_explicit_decision(
        init_a in "[a-z ]{0,24}",
        init_b in "[a-z ]{0,24}",
        edits in prop::collection::vec(("[a-z]{1,4}", "[a-z ]{0,8}"), 0..=4),
        ops in prop::collection::vec(0u8..=13, 1..=9),
    ) {
        let tmp = TempDir::new("close");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let names = vec!["a.txt".to_string(), "b.txt".to_string()];
        let init = [init_a.clone(), init_b.clone()];
        for (i, name) in names.iter().enumerate() {
            std::fs::write(ws.join(name), &init[i]).unwrap();
        }
        let cfg = tmp.path().join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        let ctx = egui::Context::default();
        let mut app = new_app(&ctx, &cfg);
        app.root_path = Some(ws.clone());
        app.state.workspace = ws.to_string_lossy().to_string();
        app.open_file(&names[0]);
        app.open_file(&names[1]);

        let mut model = EditorModel {
            names: names.clone(),
            open: vec![true, true],
            dirty: vec![false, false],
            buf: vec![init[0].clone(), init[1].clone()],
            disk: vec![init[0].clone(), init[1].clone()],
            original: vec![init[0].clone(), init[1].clone()],
            confirm: None,
        };
        assert_editor_state(&app, &model, "initial");

        let mut edit_i = 0usize;
        for (step, code) in ops.iter().enumerate() {
            let ctxs = format!("step {step} code {code}");
            match code {
                0 | 1 => {
                    let idx = (code % 2) as usize;
                    let (salt, text) = edits.get(edit_i % edits.len().max(1)).map(|(a, b)| (a.as_str(), b.as_str())).unwrap_or(("e", ""));
                    edit_i += 1;
                    if model.open[idx] {
                        let added = format!("{salt}{text}");
                        if let Some(buf) = app.files.get_mut(&names[idx]) {
                            buf.content.push_str(&added);
                            buf.dirty = true;
                        }
                        model.buf[idx].push_str(&added);
                        model.dirty[idx] = true;
                    }
                }
                2 | 3 => {
                    let idx = (code % 2) as usize;
                    app.close_tab(&format!("file:{}", names[idx]));
                    if model.open[idx] {
                        if model.dirty[idx] {
                            if model.confirm.is_none() {
                                model.confirm = Some(ModelConfirm { intent: ModelIntent::Tab(idx), paths: vec![names[idx].clone()] });
                            }
                        } else {
                            model.open[idx] = false;
                            model.dirty[idx] = false;
                        }
                    }
                }
                4 => {
                    // Window close: dirty buffers need confirmation; clean window closes.
                    let dirty = model.dirty_paths();
                    let cmds = frame_commands(&ctx, |ctx| app.request_window_close(ctx));
                    if dirty.is_empty() {
                        assert!(has_close(&cmds), "{ctxs}: clean window close must emit ViewportCommand::Close");
                    } else {
                        assert!(!has_close(&cmds), "{ctxs}: dirty window close must not emit Close without a decision");
                        if model.confirm.is_none() {
                            model.confirm = Some(ModelConfirm { intent: ModelIntent::App, paths: dirty });
                        }
                    }
                }
                5 => {
                    app.cancel_close_confirm();
                    model.confirm = None;
                }
                6 => {
                    // Save & close: on success writes then closes; with no pending confirm: no-op.
                    let cmds = frame_commands(&ctx, |ctx| app.save_and_confirm_close(ctx));
                    if let Some(c) = model.confirm.take() {
                        for p in &c.paths {
                            let idx = model.names.iter().position(|n| n == p).unwrap();
                            model.disk[idx] = model.buf[idx].clone();
                            model.original[idx] = model.buf[idx].clone();
                            model.dirty[idx] = false;
                        }
                        match c.intent {
                            ModelIntent::Tab(idx) => {
                                model.open[idx] = false;
                            }
                            ModelIntent::App => {
                                // Window Save & Close saves every currently dirty
                                // buffer, including ones edited after the close
                                // confirmation was raised.
                                for idx in 0..model.names.len() {
                                    if model.open[idx] {
                                        model.disk[idx] = model.buf[idx].clone();
                                        model.original[idx] = model.buf[idx].clone();
                                        model.dirty[idx] = false;
                                    }
                                }
                                assert!(has_close(&cmds), "{ctxs}: save-and-close emits ViewportCommand::Close");
                            }
                        }
                    } else {
                        assert!(!has_close(&cmds), "{ctxs}: save_and_confirm_close without a confirmation is a no-op");
                    }
                }
                7 => {
                    // Discard & close: closes without writing to disk, clears the dirty flag.
                    let cmds = frame_commands(&ctx, |ctx| app.discard_and_confirm_close(ctx));
                    if let Some(c) = model.confirm.take() {
                        for p in &c.paths {
                            let idx = model.names.iter().position(|n| n == p).unwrap();
                            model.dirty[idx] = false;
                        }
                        match c.intent {
                            ModelIntent::Tab(idx) => {
                                model.open[idx] = false;
                            }
                            ModelIntent::App => {
                                assert!(has_close(&cmds), "{ctxs}: discard-and-close emits ViewportCommand::Close");
                            }
                        }
                    } else {
                        assert!(!has_close(&cmds));
                    }
                }
                8..=11 => {
                    // Random edits on either file.
                    let idx = (code % 2) as usize;
                    if model.open[idx] {
                        let added = format!("e{}", code);
                        if let Some(buf) = app.files.get_mut(&names[idx]) {
                            buf.content.push_str(&added);
                            buf.dirty = true;
                        }
                        model.buf[idx].push_str(&added);
                        model.dirty[idx] = true;
                    }
                }
                _ => {
                    // Cancel is always safe; clean tab close / window close again.
                    app.cancel_close_confirm();
                    model.confirm = None;
                }
            }
            assert_editor_state(&app, &model, &ctxs);
            if let Some(c) = &model.confirm {
                // The pending decision keeps every dirty buffer intact and on disk unchanged.
                for p in &c.paths {
                    let idx = model.names.iter().position(|n| n == p).unwrap();
                    assert!(model.open[idx] && model.dirty[idx], "{ctxs}: pending confirmation must keep dirty buffer {p} open");
                    assert_ne!(model.buf[idx], model.disk[idx], "{ctxs}: buffered edits differ from disk while confirming");
                }
            }
        }
    }
}

// =====================================================================
// BUG-081: stale buffer save protection
// =====================================================================

proptest! {
    #![proptest_config(fs_cfg())]

    /// BUG-081: saving a buffer whose on-disk file changed since it was opened must fail
    /// with an error toast and leave the external file untouched; when the disk still
    /// matches the loaded snapshot the save writes the buffer, updates the snapshot and
    /// clears the dirty flag; re-saving a clean buffer is an idempotent no-op; reloading
    /// the external version makes a later save succeed again.
    #[test]
    fn prop_bug_081_save_refuses_to_overwrite_external_changes(
        original in "[a-z\n ]{0,40}",
        edited in "[a-z\n ]{1,40}",
        external in prop::option::of("[a-z\n ]{0,40}"),
        edited2 in "[a-z\n ]{1,30}",
    ) {
        let tmp = TempDir::new("stale");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let cfg = tmp.path().join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        let path = "f.txt";
        std::fs::write(ws.join(path), &original).unwrap();
        let ctx = egui::Context::default();
        let mut app = new_app(&ctx, &cfg);
        app.root_path = Some(ws.clone());
        app.state.workspace = ws.to_string_lossy().to_string();
        app.open_file(path);
        {
            let buf = app.files.get_mut(path).expect("opened file buffer");
            buf.content = edited.clone();
            buf.dirty = true;
        }
        let external_changed = match &external {
            Some(ext) => ext != &original,
            None => false,
        };
        if let Some(ext) = &external {
            std::fs::write(ws.join(path), ext).unwrap();
        }
        app.save_file_path(path);
        let last = app.state.toasts.last().cloned().expect("save shows a toast");
        if external_changed {
            let ext = external.as_ref().unwrap();
            assert_eq!(std::fs::read_to_string(ws.join(path)).unwrap(), ext.clone(), "external content must not be overwritten");
            assert_eq!(last.level, "error", "stale save reports an error toast: {last:?}");
            assert!(!last.text.is_empty(), "toast explains the save failure: {last:?}");
            let buf = app.files.get(path).unwrap();
            assert_eq!(&buf.content, &edited);
            assert_eq!(&buf.original, &original, "snapshot stays at the loaded version until reload");
            assert!(buf.dirty, "buffer stays dirty after a refused save");
            // Second attempt without reloading is refused again and still writes nothing.
            app.save_file_path(path);
            assert_eq!(std::fs::read_to_string(ws.join(path)).unwrap(), ext.clone());
            assert_eq!(app.state.toasts.last().unwrap().level, "error");
            // Reload from disk adopts the external version, then a fresh edit saves.
            app.reload_open_file_from_disk(path);
            let buf = app.files.get(path).unwrap();
            assert_eq!(&buf.content, ext);
            assert_eq!(&buf.original, ext);
            assert!(!buf.dirty);
            {
                let buf = app.files.get_mut(path).unwrap();
                buf.content = edited2.clone();
                buf.dirty = true;
            }
            app.save_file_path(path);
            assert_eq!(std::fs::read_to_string(ws.join(path)).unwrap(), edited2.clone());
            assert_eq!(app.state.toasts.last().unwrap().level, "success");
            assert!(!app.files.get(path).unwrap().dirty);
        } else {
            assert_eq!(std::fs::read_to_string(ws.join(path)).unwrap(), edited.clone(), "matching disk → buffer is written");
            assert_eq!(last.level, "success", "successful save toast: {last:?}");
            let buf = app.files.get(path).unwrap();
            assert!(!buf.dirty);
            assert_eq!(&buf.original, &edited);
            assert_eq!(&buf.content, &edited);
            // Re-saving a clean buffer is a no-op (file unchanged, still success).
            std::fs::write(ws.join(path), "sentinel-not-from-buffer").unwrap();
            app.save_file_path(path);
            assert_eq!(std::fs::read_to_string(ws.join(path)).unwrap(), "sentinel-not-from-buffer".to_string(), "clean buffer must not be rewritten");
        }
        drop(tmp);
    }
}

// =====================================================================
// BUG-082: editor crash drafts
// =====================================================================

fn norm_ws(ws: &Path) -> String {
    let s = ws.canonicalize().unwrap_or_else(|_| ws.to_path_buf()).to_string_lossy().replace('\\', "/");
    if cfg!(windows) {
        s.to_lowercase()
    } else {
        s
    }
}

proptest! {
    #![proptest_config(fs_cfg())]

    /// BUG-082: saving drafts for arbitrary (path, content, original) round-trips through
    /// `load_editor_drafts` (normalized `/` path, exact content/original, sorted, one entry
    /// per path), overwrites updates in place, `clear_editor_draft` removes only that
    /// draft, drafts are scoped to their workspace, and every draft file is a hashed JSON
    /// file inside `<config>/native-drafts` (even for paths containing `..` / backslashes).
    #[test]
    fn prop_bug_082_editor_drafts_roundtrip_scope_and_path_normalization(
        base in "[a-z]{2,8}",
        entries in prop::collection::vec(("[a-zA-Z0-9_ /.-]{1,12}\\\\.txt", "[a-zA-Z0-9 \\n\\u{4e2d}]{0,24}", "[a-zA-Z0-9 ]{0,24}"), 1..=3),
        extra_content in "[a-z]{1,16}",
    ) {
        let tmp = TempDir::new("drafts");
        let cfg = tmp.path().join("cfg");
        let ws = tmp.path().join("ws");
        let ws2 = tmp.path().join("ws2");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&ws2).unwrap();

        // Unique relative paths (with optional backslashes / spaces / unicode from the generator).
        let mut saved: std::collections::BTreeMap<String, (String, String)> = std::collections::BTreeMap::new();
        for (i, (raw_path, content, original)) in entries.iter().enumerate() {
            let rel = format!("{base}/{i}_{raw_path}");
            settings::save_editor_draft(&cfg, &ws, &rel, content, original).unwrap();
            saved.insert(rel.replace('\\', "/"), (content.clone(), original.clone()));
        }
        let loaded = settings::load_editor_drafts(&cfg, &ws);
        let got: Vec<(String, String, String)> = loaded.iter().map(|d| (d.path.clone(), d.content.clone(), d.original.clone())).collect();
        let want: Vec<(String, String, String)> = saved.iter().map(|(p, (c, o))| (p.clone(), c.clone(), o.clone())).collect();
        assert_eq!(&got, &want, "drafts round-trip exactly, sorted by normalized path");
        for d in &loaded {
            assert_eq!(&d.workspace, &norm_ws(&ws), "draft records the normalized workspace root");
            assert!(!d.path.contains('\\'), "draft paths are stored with '/' separators");
            assert!(!d.path.is_empty());
        }

        // Overwrite one path: still one entry per path, new content.
        let first_rel = saved.keys().next().unwrap().clone();
        settings::save_editor_draft(&cfg, &ws, &first_rel, &extra_content, "orig").unwrap();
        saved.insert(first_rel.clone(), (extra_content.clone(), "orig".to_string()));
        let loaded = settings::load_editor_drafts(&cfg, &ws);
        assert_eq!(loaded.len(), saved.len(), "overwriting a draft does not duplicate it");
        let d = loaded.iter().find(|d| d.path == first_rel).unwrap();
        assert_eq!(&d.content, &extra_content);
        assert_eq!(&d.original, "orig");

        // Workspace scoping: another workspace sees none of these drafts; its own are isolated.
        settings::save_editor_draft(&cfg, &ws2, "other.txt", "other body", "other orig").unwrap();
        assert_eq!(settings::load_editor_drafts(&cfg, &ws).len(), saved.len(), "drafts are scoped to their workspace");
        let other = settings::load_editor_drafts(&cfg, &ws2);
        assert_eq!(other.len(), 1);
        assert_eq!(other[0].path, "other.txt");

        // Draft files live only inside <cfg>/native-drafts as draft-<16 hex>.json.
        let dir = cfg.join("native-drafts");
        let mut draft_files = 0usize;
        for entry in std::fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().to_string();
            assert!(name.starts_with("draft-") && name.ends_with(".json"), "unexpected draft file name {name}");
            let hex = &name["draft-".len()..name.len() - ".json".len()];
            assert_eq!(hex.len(), 16);
            assert!(hex.chars().all(|c| c.is_ascii_hexdigit()));
            assert!(std::fs::metadata(entry.path()).unwrap().is_file());
            draft_files += 1;
        }
        assert_eq!(draft_files, saved.len() + 1, "one hashed file per workspace/path draft, all inside native-drafts");
        // Junk and foreign JSON in the drafts dir are ignored, never panic.
        std::fs::write(dir.join("draft-junk.json"), "not json at all").unwrap();
        std::fs::write(dir.join("notes.txt"), "ignored").unwrap();
        assert_eq!(settings::load_editor_drafts(&cfg, &ws).len(), saved.len());

        // Clearing removes only the selected draft.
        settings::clear_editor_draft(&cfg, &ws, &first_rel);
        let after = settings::load_editor_drafts(&cfg, &ws);
        assert_eq!(after.len(), saved.len() - 1);
        assert!(after.iter().all(|d| d.path != first_rel));
        // Clearing an unknown draft is a harmless no-op.
        settings::clear_editor_draft(&cfg, &ws, "no/such/file.rs");
        assert_eq!(settings::load_editor_drafts(&cfg, &ws).len(), saved.len() - 1);
        drop(tmp);
    }
}

proptest! {
    #![proptest_config(fs_cfg())]

    /// BUG-082: restoring drafts at startup loads every draft whose content differs from
    /// the original into the editor buffer (dirty, original snapshot kept), and discards
    /// (clears) drafts equal to the original without opening them.
    #[test]
    fn prop_bug_082_restore_loads_changed_drafts_and_drops_equal_ones(
        entries in prop::collection::vec(("[a-z]{1,10}", "[A-Za-z0-9 ]{0,30}"), 1..=3),
        seed in any::<u64>(),
    ) {
        let tmp = TempDir::new("restore");
        let cfg = tmp.path().join("cfg");
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        let mut model: Vec<(String, String, String)> = Vec::new();
        for (i, (original, edited)) in entries.iter().enumerate() {
            let path = format!("f{i}.txt");
            std::fs::write(ws.join(&path), original).unwrap();
            let content = if (seed >> (i % 64)) & 1 == 0 { edited.clone() } else { original.clone() };
            settings::save_editor_draft(&cfg, &ws, &path, &content, original).unwrap();
            model.push((path, content, original.clone()));
        }
        let ctx = egui::Context::default();
        let mut app = new_app(&ctx, &cfg);
        app.root_path = Some(ws.canonicalize().unwrap_or_else(|_| ws.clone()));
        app.restore_editor_drafts();

        let remaining = settings::load_editor_drafts(&cfg, &ws);
        let expected_remaining: Vec<(String, String, String)> =
            model.iter().filter(|(_, c, o)| c != o).map(|(p, c, o)| (p.clone(), c.clone(), o.clone())).collect();
        let got_remaining: Vec<(String, String, String)> = remaining.iter().map(|d| (d.path.clone(), d.content.clone(), d.original.clone())).collect();
        assert_eq!(got_remaining, expected_remaining, "only unequal drafts remain persisted after restore");

        let opened: Vec<String> = app.files.keys().cloned().collect();
        for (path, content, original) in &model {
            if content != original {
                let buf = app.files.get(path).unwrap_or_else(|| panic!("changed draft {path} must be restored into the editor"));
                assert_eq!(&buf.content, content);
                assert_eq!(&buf.original, original);
                assert!(buf.dirty);
                assert!(buf.error.is_none() && buf.office.is_none() && !buf.truncated);
                assert!(app.tabs.iter().any(|t| t.id == format!("file:{path}")), "restored draft gets a tab");
            } else {
                assert!(!opened.contains(path), "equal draft {path} must not be opened");
            }
        }
        drop(tmp);
    }
}

// =====================================================================
// BUG-105: folder picker single-instance guard
// =====================================================================

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-105: the folder-picker guard allows only one native dialog at a time: repeated
    /// triggers while open are refused (and would raise the existing dialog), the guard
    /// stays set until `FolderPicked` arrives, and both a chosen path and a cancelled
    /// picker (`None`) release the guard and close the lingering workspace popup.
    #[test]
    fn prop_bug_105_folder_picker_guard_allows_single_open_dialog(
        ops in prop::collection::vec((0u8..3, "[a-z]{1,8}"), 1..=10),
    ) {
        let tmp = TempDir::new("picker");
        let cfg = tmp.path().join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        let ctx = egui::Context::default();
        let mut app = new_app(&ctx, &cfg);
        assert!(!app.folder_picker_open, "guard begins closed");
        let mut open = false;
        for (i, (code, salt)) in ops.iter().enumerate() {
            match code {
                0 | 1 => {
                    let spawned = begin_folder_picker(&mut app.folder_picker_open);
                    assert_eq!(spawned, !open, "step {i}: trigger spawns iff no picker is open");
                    open = true;
                    assert!(app.folder_picker_open, "step {i}: guard stays set after a trigger");
                }
                _ => {
                    // FolderPicked (cancel or a missing path): always releases the guard and
                    // closes the workspace popup; a missing path never opens a workspace.
                    app.ws_popup = true;
                    let picked = if i % 2 == 0 { None } else { Some(tmp.path().join(format!("missing_{salt}")).to_string_lossy().to_string()) };
                    app.handle_msg(UiMsg::FolderPicked(picked), &ctx);
                    open = false;
                    assert!(!app.folder_picker_open, "step {i}: FolderPicked clears the single-instance guard");
                    assert!(!app.ws_popup, "step {i}: FolderPicked closes the stale workspace popup");
                    assert!(app.state.workspace.is_empty(), "step {i}: neither cancel nor a missing folder opens a workspace");
                }
            }
            assert_eq!(app.folder_picker_open, open, "step {i}: guard matches the model");
        }
        // Once closed, a fresh trigger opens again.
        app.handle_msg(UiMsg::FolderPicked(None), &ctx);
        assert!(begin_folder_picker(&mut app.folder_picker_open), "after release a new picker can open");
    }
}

// =====================================================================
// BUG-106: opening a catalog detail clears the opposite kind
// =====================================================================

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-106: skills and plugins share one detail window. Opening a plugin detail must
    /// clear any stale skill detail (and vice versa), so the drawn detail is always the
    /// kind last opened, for arbitrary generated item payloads and arbitrary open sequences.
    #[test]
    fn prop_bug_106_open_catalog_detail_clears_the_opposite_kind(
        opens in prop::collection::vec((any::<bool>(), "[a-z0-9-]{1,12}"), 1..=6),
    ) {
        let tmp = TempDir::new("catalog");
        let cfg = tmp.path().join("cfg");
        std::fs::create_dir_all(&cfg).unwrap();
        let ctx = egui::Context::default();
        let mut app = new_app(&ctx, &cfg);
        assert!(app.skills.detail.is_none() && app.plugins.detail.is_none());
        for (i, (is_plugin, name)) in opens.iter().enumerate() {
            let item = serde_json::json!({"name": name, "version": i, "description": format!("detail {name} {i}")});
            let _ = ctx.run(egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(900.0, 640.0))), ..Default::default() }, |_| {
                app.open_catalog_detail(&ctx, item.clone(), *is_plugin);
            });
            if *is_plugin {
                assert_eq!(app.plugins.detail.as_ref(), Some(&item), "step {i}: plugin detail is the clicked plugin");
                assert!(app.skills.detail.is_none(), "step {i}: stale skill detail is cleared when opening a plugin");
            } else {
                assert_eq!(app.skills.detail.as_ref(), Some(&item), "step {i}: skill detail is the clicked skill");
                assert!(app.plugins.detail.is_none(), "step {i}: stale plugin detail is cleared when opening a skill");
            }
        }
        drop(tmp);
    }
}
