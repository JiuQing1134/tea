//! Where new files go and what they are called: the rules of `tea_layout`,
//! applied to the calls of a turn.

use super::*;
use std::collections::BTreeSet;
use tea_layout::{LayoutMode, LayoutRules, Violation};

/// Files that one note lists.
const MAX_LISTED: usize = 5;

/// What the rules have to say about the calls of one step.
#[derive(Default)]
pub(super) struct LayoutStep {
    /// Notes for the model, by call.
    notes: HashMap<String, Vec<String>>,
    /// The files that each call creates.
    new_files: HashMap<String, Vec<String>>,
    /// The calls that run commands.
    commands: Vec<String>,
    /// What was at the top level of the workspace before the first of them.
    names_before: BTreeSet<String>,
}

impl LayoutStep {
    fn note(&mut self, call_id: &str, note: String) {
        self.notes.entry(call_id.to_string()).or_default().push(note);
    }
}

/// Whether `call` may create files without saying so.
fn creates_silently(call: &ToolCall) -> bool {
    match call.name.as_str() {
        "shell" => !tea_policy::shell::only_moves_git_state(call.arguments["command"].as_str().unwrap_or_default()),
        name => matches!(name, "verify" | tea_ptc::RUN_CODE_NAME) || name.starts_with("mcp__"),
    }
}

/// The files that `call` says it will create, if they do not exist.
fn targets(call: &ToolCall) -> Vec<String> {
    let argument = |name: &str| call.arguments[name].as_str().unwrap_or_default();
    match call.name.as_str() {
        "write" | "office_create" => vec![argument("path").to_string()],
        "apply_patch" => tea_layout::patch_ops(argument("patch")).into_iter().filter(|op| op.is_new).map(|op| op.to.unwrap_or(op.path)).collect(),
        _ => Vec::new(),
    }
}

/// Whether `text` names the file `path`, which is relative to `root`.
fn mentions(text: &str, path: &str, root: &Path) -> bool {
    let text = text.replace('\\', "/");
    let root = format!("{}/", root.to_string_lossy().replace('\\', "/"));
    let in_name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/');
    text.match_indices(path).any(|(at, _)| {
        let (before, after) = (&text[..at], &text[at + path.len()..]);
        let before = before.strip_suffix(&root).or_else(|| before.strip_suffix("./")).unwrap_or(before);
        // A full stop may end the sentence.
        !before.ends_with(in_name) && !after.trim_start_matches('.').starts_with(in_name)
    })
}

fn refusal(rules: &LayoutRules, found: &[(String, Violation)]) -> String {
    let reasons: Vec<String> = found.iter().map(|(_, violation)| violation.to_string()).collect();
    let way_out = if rules.configured {
        "The user has set these rules in `.tea/layout.toml`."
    } else {
        "Only if another program needs exactly this path, send the same call again."
    };
    let problem = rules.problem.as_ref().map(|problem| format!(" Tell the user: {problem}.")).unwrap_or_default();
    format!("[layout] blocked: {} {way_out}{problem}", reasons.join(" "))
}

impl Runner {
    /// How strictly the rules apply in this turn.
    pub(super) fn layout_mode(&self, cfg: &RunConfig) -> LayoutMode {
        self.layout.as_ref().map_or(LayoutMode::Off, |rules| rules.effective_mode(cfg.layout_mode))
    }

    /// `path` relative to the workspace and with forward slashes, if it is inside.
    fn layout_path(&self, path: &str) -> Option<String> {
        let path = tea_layout::normalize_rel(&workspace_path(&self.ctx.cwd, path));
        let outside = path.starts_with('/') || path.starts_with("..") || Path::new(&path).is_absolute();
        (!outside && !path.is_empty() && path != ".").then_some(path)
    }

    /// Whether the user has asked for this file. A name alone says nothing about
    /// the folder, so that is still up to the rules.
    fn user_asked_for(&self, path: &str, violation: &Violation) -> bool {
        if self.ctx.subagent_depth > 0 {
            // Here the messages come from another model.
            return false;
        }
        let name = path.rsplit('/').next().filter(|_| violation.is_about_name()).unwrap_or(path);
        let Ok(log) = self.events.lock() else { return false };
        let mut texts = log.events().iter().filter(|e| e.kind == "message/user").filter_map(|e| e.data["content"].as_str());
        texts.any(|text| [path, name].iter().any(|wanted| mentions(text, wanted, &self.ctx.cwd)))
    }

    /// Whether `path` was refused before. A model that sends it again may have a
    /// reason that the rules do not know, unless it has used the better path.
    fn was_refused(&self, path: &str) -> bool {
        let Ok(log) = self.events.lock() else { return false };
        let refused = log.events().iter().rev().find(|e| e.kind == "layout/violation" && e.data["path"] == path && e.data["mode"] != "warn");
        refused.is_some_and(|e| e.data["suggestion"].as_str().is_none_or(|better| !self.ctx.cwd.join(better).exists()))
    }

    /// Check the files that `call` creates before it runs. `Ok(Some(..))` is the
    /// call with better paths, and `Err(..)` tells the model what is wrong.
    pub(super) fn layout_gate(&self, call: &ToolCall, mode: LayoutMode, step: &mut LayoutStep) -> Result<Option<ToolCall>, Box<ToolResult>> {
        let Some(rules) = self.layout.as_deref() else { return Ok(None) };
        let root = self.ctx.cwd.as_path();
        let mut paths: Vec<String> = Vec::new();
        for path in targets(call).iter().filter_map(|path| self.layout_path(path)) {
            if !root.join(&path).exists() && !paths.contains(&path) {
                paths.push(path);
            }
        }
        let mut found: Vec<(String, Violation)> = Vec::new();
        for path in paths.iter().filter(|_| mode.is_active()) {
            let Some(violation) = tea_layout::check_new_path(rules, root, path).filter(|violation| !self.user_asked_for(path, violation)) else {
                continue;
            };
            if !rules.configured && mode != LayoutMode::Warn && self.was_refused(path) {
                step.note(&call.id, format!("[layout] `{path}` was created because you sent the call again."));
                continue;
            }
            self.emit(
                "layout/violation",
                serde_json::json!({
                    "call_id": call.id,
                    "tool": call.name,
                    "path": path,
                    "rule": violation.rule,
                    "message": violation.message,
                    "suggestion": violation.suggestion,
                    "mode": mode.as_str(),
                }),
            );
            found.push((path.clone(), violation));
        }
        let mut better = None;
        if mode == LayoutMode::Warn {
            found.iter().for_each(|(_, violation)| step.note(&call.id, format!("[layout] note (not blocked): {violation}")));
        } else if !found.is_empty() {
            let moves: HashMap<String, String> = found.iter().filter_map(|(path, violation)| Some((path.clone(), violation.suggestion.clone()?))).collect();
            if mode != LayoutMode::Fix || moves.len() < found.len() {
                return Err(Box::new(ToolResult::error(&call.id, refusal(rules, &found))));
            }
            better = Some(self.with_better_paths(call, &moves));
            for path in &mut paths {
                let Some(to) = moves.get(path.as_str()) else { continue };
                self.emit("layout/fixed", serde_json::json!({"call_id": call.id, "tool": call.name, "from": path, "to": to}));
                step.note(&call.id, format!("[layout] wrote `{to}` automatically (moved from `{path}`)."));
                path.clone_from(to);
            }
        }
        if !paths.is_empty() {
            step.new_files.insert(call.id.clone(), paths);
        }
        Ok(better)
    }

    fn with_better_paths(&self, call: &ToolCall, moves: &HashMap<String, String>) -> ToolCall {
        let better = |path: &str| self.layout_path(path).and_then(|path| moves.get(&path).cloned());
        let mut call = call.clone();
        if let Some(path) = call.arguments["path"].as_str().and_then(better) {
            call.arguments["path"] = path.into();
        } else if let Some(patch) = call.arguments["patch"].as_str() {
            call.arguments["patch"] = tea_layout::rewrite_patch(patch, &better).0.into();
        }
        call
    }

    /// The names at the top level of the workspace.
    fn top_level_names(&self) -> BTreeSet<String> {
        let entries = std::fs::read_dir(self.ctx.cwd.as_path()).into_iter().flatten().flatten();
        entries.map(|entry| entry.file_name().to_string_lossy().into_owned()).collect()
    }

    /// To be called right before `calls` run, so that [`Self::check_command_files`]
    /// can tell what they have created.
    pub(super) fn before_commands(&self, calls: &[ToolCall], mode: LayoutMode, step: &mut LayoutStep) {
        let commands: Vec<String> = calls.iter().filter(|call| mode.is_active() && creates_silently(call)).map(|call| call.id.clone()).collect();
        if step.commands.is_empty() && !commands.is_empty() {
            step.names_before = self.top_level_names();
        }
        step.commands.extend(commands);
    }

    /// Nothing stops a command from creating files, so tell the model about those
    /// that the rules would have refused. `reported` are those that file tools have
    /// made.
    pub(super) fn check_command_files(&self, watch: &WorkspaceWatch, reported: &[String], step: &mut LayoutStep) {
        let (Some(rules), Some(call_id)) = (self.layout.as_deref(), step.commands.first().cloned()) else { return };
        let mut new: BTreeSet<String> = self.top_level_names().difference(&step.names_before).cloned().collect();
        // A whole new folder comes from a generator or an archive, with its own names in it.
        let in_old_folder = |path: &String| path.split_once('/').is_some_and(|(top, _)| !new.contains(top));
        let deeper: Vec<String> = step.commands.iter().flat_map(|call_id| watch.created(call_id)).filter(in_old_folder).collect();
        new.extend(deeper);
        let is_reported =
            |path: &String| reported.iter().any(|known| known.strip_prefix(path.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')));
        let mut found: Vec<String> = Vec::new();
        for path in new.iter().filter(|path| !is_reported(path)) {
            let Some(violation) = tea_layout::check_created(rules, &self.ctx.cwd, path).filter(|violation| !self.user_asked_for(path, violation)) else {
                continue;
            };
            let data = serde_json::json!({
                "call_id": call_id,
                "source": "shell",
                "path": path,
                "rule": violation.rule,
                "suggestion": violation.suggestion,
            });
            self.emit("layout/suspicious", data);
            found.push(violation.to_string());
        }
        if !found.is_empty() {
            let more = if found.len() > MAX_LISTED { format!(" The same goes for {} more.", found.len() - MAX_LISTED) } else { String::new() };
            found.truncate(MAX_LISTED);
            step.note(&call_id, format!("[layout] note: a command created files that need another place or name. {}{more}", found.join(" ")));
        }
    }

    /// Add the notes to the results, and record which files the model has
    /// created, so that they can be told from those of the user.
    pub(super) fn finish_layout(&self, step: &LayoutStep, tool: impl Fn(&str) -> String, results: &mut [ToolResult]) {
        if self.layout.is_none() {
            return;
        }
        let session_id = self.events.lock().map(|log| log.session_id.clone()).unwrap_or_default();
        for result in results {
            for note in step.notes.get(&result.call_id).into_iter().flatten() {
                result.preview.push('\n');
                result.preview.push_str(note);
            }
            let created = step.new_files.get(&result.call_id).filter(|_| result.status == ToolStatus::Ok);
            for path in created.into_iter().flatten() {
                let full = self.ctx.cwd.join(path);
                if !full.is_file() {
                    continue;
                }
                let entry = tea_layout::LedgerEntry {
                    path: path.clone(),
                    action: "created".into(),
                    tool: tool(&result.call_id),
                    call_id: result.call_id.clone(),
                    session_id: session_id.clone(),
                    at_ms: tea_layout::ledger::now_ms(),
                    kind: tea_layout::classify(path).label().to_string(),
                    sha256: tea_layout::sha256_file(&full),
                };
                let _ = tea_layout::append_entry(self.ctx.cwd.as_path(), &entry);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_mentioned_by_its_whole_name() {
        let root = Path::new("/work/shop");
        for text in ["helper.rs", "Put it into `helper.rs`.", "写到helper.rs。", "See ./helper.rs, please", "/work/shop/helper.rs:", "Is it (helper.rs)?"] {
            assert!(mentions(text, "helper.rs", root), "{text}");
        }
        for text in ["src/helper.rs", "../helper.rs", "my_helper.rs", "helper.rs.bak", "helper.rst", "helper", "/other/helper.rs"] {
            assert!(!mentions(text, "helper.rs", root), "{text}");
        }
        assert!(mentions(r"Create src\ui\helper.rs", "src/ui/helper.rs", root));
    }

    #[test]
    fn commands_may_create_files_without_saying_so() {
        let call = |name: &str, command: &str| ToolCall { id: "c".into(), name: name.into(), arguments: serde_json::json!({"command": command}) };
        assert!(
            creates_silently(&call("shell", "cargo new tool")) && creates_silently(&call("verify", "")) && creates_silently(&call("mcp__files__write", ""))
        );
        assert!(!creates_silently(&call("shell", "git checkout main")) && !creates_silently(&call("write", "")));
    }
}
