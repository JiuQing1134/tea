//! What the policy decides about a tool call, and how the call is presented
//! when the user has to approve it.

use crate::approval::ApprovalRequest;
use std::path::Path;
use tea_policy::{Decision, Effect, PolicyEngine, PolicyMode};
use tea_protocol::ToolCall;
use tea_tools::edit::{make_diff, preview_edit};
use tea_tools::text_file::TextFile;
use tea_tools::tool::ToolCtx;

/// Tools with side effects: once tainted, these always need explicit,
/// non-rememberable approval (prompt-injection containment). Centralized so
/// the per-call policy escalation ([`evaluate_call`]) and the same-step
/// mixed-batch ordering (`Runner::run_allowed_calls`) share one classification.
///
/// Beyond the file/shell/memory mutators this includes every tool that can
/// act outside the conversation: `debug` (launches programs), `job`
/// (background shell jobs), `verify` (runs build/test commands), `subagent`
/// (spawns a child agent that may run with the parent's policy) and every
/// MCP tool (`mcp__*` / `mcp.*`) — MCP servers are external and all their
/// tools are reported `read_only: false`, so the default is "has side effect".
/// `plugin_market` installs code that later sessions run, and `computer_act`
/// clicks and types in other programs.
/// Pure read/inspect tools (`read`, `read_handle`, `glob`, `grep`, `todo`,
/// `skill`, `context`, `office_read`, `office_check`, `web_fetch`,
/// `web_search`) are not escalated here. A `web_fetch` can send data out, but
/// its approvals are bound to one site (see [`tool_part`]).
pub(crate) fn is_taint_side_effect_tool(name: &str) -> bool {
    matches!(
        name,
        "shell"
            | "write"
            | "edit"
            | "apply_patch"
            | "revert"
            | "office_create"
            | "office_edit"
            | "memory"
            | "debug"
            | "job"
            | "verify"
            | "subagent"
            | "plugin_market"
            | "computer_act"
    ) || name.starts_with("mcp__")
        || name.starts_with("mcp.")
}

/// The part of a tool that an approval covers, for tools whose name alone says
/// too little: one site for `web_fetch`, and for `plugin_market` either looking
/// around or one change to what is installed.
fn tool_part(call: &ToolCall) -> String {
    let arg = |name: &str| call.arguments.get(name).and_then(|v| v.as_str()).map(str::trim).filter(|v| !v.is_empty());
    match call.name.as_str() {
        "web_fetch" => arg("url").and_then(tea_tools::web_fetch::site).unwrap_or_else(|| call.name.clone()),
        "plugin_market" if market_changes(call) => {
            let words: Vec<&str> = ["action", "kind", "id", "query", "url", "path"].into_iter().filter_map(arg).collect();
            format!("plugin_market({})", words.join(" "))
        }
        "plugin_market" => "plugin_market(browse)".into(),
        _ => call.name.clone(),
    }
}

/// Whether a `plugin_market` call changes what is installed or enabled.
fn market_changes(call: &ToolCall) -> bool {
    let action = call.arguments.get("action").and_then(|v| v.as_str()).unwrap_or("").trim().to_ascii_lowercase();
    !matches!(action.as_str(), "list_sources" | "search" | "show" | "installed")
}

/// Evaluate a tool call; when `tainted`, side-effect tools are escalated to
/// non-rememberable `Ask` (an `Allow` becomes `Ask`; an existing `Ask` loses
/// its rememberability) with a `[taint]` reason prefix. This prompt-injection
/// containment applies in Smart authorization (`WorkspaceWrite`) and
/// `ReadOnly` only: `FullAccess` is the explicit "no authorization prompts"
/// mode, so taint still raises events and envelopes content but does not
/// escalate tool calls there.
pub(crate) fn evaluate_call(policy: &PolicyEngine, call: &ToolCall, tainted: bool) -> Decision {
    let mut decision = evaluate_call_base(policy, call);
    if tainted && is_taint_side_effect_tool(&call.name) && policy.active_mode() != PolicyMode::FullAccess {
        match decision.effect {
            Effect::Allow => {
                let reason = format!(
                    "[taint] untrusted external content is in context; side-effect tool `{}` needs explicit confirmation (policy: {})",
                    call.name, decision.reason
                );
                decision = Decision::new(Effect::Ask, reason).once();
            }
            Effect::Ask => {
                decision.reason = format!("[taint] untrusted external content is in context; {}", decision.reason);
                decision = decision.once();
            }
            Effect::Deny => {
                decision.reason = format!("[taint] {}", decision.reason);
            }
        }
    }
    decision
}

/// Map a tool call to its policy action and evaluate it.
pub(crate) fn evaluate_call_base(policy: &PolicyEngine, call: &ToolCall) -> Decision {
    let path = call.arguments.get("path").and_then(|v| v.as_str()).map(|p| policy.resolve_path(p));
    match call.name.as_str() {
        "read" | "read_handle" | "skill" | "todo" | "office_read" | "office_check" => match &path {
            Some(p) => policy.check_path("fs.read", p),
            None => policy.check("fs.read", "read"),
        },
        "glob" | "grep" => match &path {
            Some(p) => policy.check_path("fs.read", p),
            None => policy.check_path("fs.read", policy.workspace_root()),
        },
        "write" | "edit" | "revert" | "office_create" | "office_edit" => match &path {
            Some(p) => policy.check_path("fs.write", p),
            None => policy.check("fs.write", "write"),
        },
        // Multi-file patch: every referenced path is checked; the strictest
        // decision wins (Deny > Ask > Allow) and a non-rememberable Ask always
        // beats a rememberable one. An unparseable patch is asked fail-closed
        // outside full-access (full-access keeps its no-prompt semantics).
        "apply_patch" => {
            let patch = call.arguments.get("patch").and_then(|v| v.as_str()).unwrap_or("");
            match tea_tools::patch::patch_paths(patch) {
                Ok(paths) if !paths.is_empty() => {
                    let mut combined: Option<Decision> = None;
                    for p in &paths {
                        let d = policy.check_path("fs.write", &policy.resolve_path(p));
                        combined = Some(match combined {
                            None => d,
                            Some(cur) => combine_decisions(cur, d),
                        });
                    }
                    combined.unwrap_or_else(|| Decision::new(Effect::Deny, "apply_patch: patch references no paths").once())
                }
                _ if policy.active_mode() == PolicyMode::FullAccess => {
                    Decision::new(Effect::Allow, "apply_patch: cannot parse patch paths for policy check (allowed by full access)")
                }
                _ => Decision::new(Effect::Ask, "apply_patch: cannot parse patch paths for policy check (fail-closed)").once(),
            }
        }
        "shell" => {
            let cmd = call.arguments.get("command").and_then(|v| v.as_str()).unwrap_or("");
            let cwd = call.arguments.get("cwd").and_then(|v| v.as_str());
            policy.check_shell_in_dir(cmd, cwd)
        }
        // `verify(commands=[...])` is shell execution in disguise. Analyze every
        // explicit command through the same shell policy as `shell`, bind the
        // approval resource to the exact command list, and never remember it.
        // Auto-detected verify (`commands` absent) keeps its stable resource.
        // FullAccess starts from Allow instead of a one-time Ask, but each
        // command's shell decision still applies (critical/privileged Deny and
        // explicit configured rules are honored).
        "verify" => {
            let mut decision = policy.check("tool.verify", &verify_resource(call));
            if let Some(commands) = verify_explicit_commands(call) {
                let mut explicit = if policy.active_mode() == PolicyMode::FullAccess {
                    Decision::new(Effect::Allow, "verify: explicit commands allowed by full access").once()
                } else {
                    Decision::new(Effect::Ask, "verify: explicit commands require one-time approval").once()
                };
                for cmd in commands {
                    explicit = combine_decisions(explicit, policy.check_shell(&cmd).once());
                }
                decision = combine_decisions(decision, explicit);
            }
            if call.arguments.get("commands").is_some() {
                decision = decision.once();
            }
            decision
        }
        // Debug launches execute a program: evaluate the mode default on a
        // resource that includes action/program/cwd, and in WorkspaceWrite /
        // ReadOnly require any launch `cwd`/`program` outside the workspace to
        // be explicitly approved (Ask, not rememberable; Deny in read-only).
        // FullAccess skips the workspace containment check.
        "debug" => {
            let mut decision = policy.check("tool.debug", &debug_resource(call));
            let action = call.arguments.get("action").and_then(|v| v.as_str()).unwrap_or("");
            if action == "launch" {
                // A launch approval is bound to the complete program/args/cwd
                // tuple and can never be widened through session/always grants.
                decision = decision.once();
                let mode = policy.active_mode();
                if mode != PolicyMode::FullAccess {
                    for field in ["cwd", "program"] {
                        if let Some(p) = call.arguments.get(field).and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
                            if !policy.is_inside_workspace(p) {
                                let effect = if mode == PolicyMode::ReadOnly { Effect::Deny } else { Effect::Ask };
                                let escape = Decision::new(effect, format!("debug {field} escapes workspace: {p}")).once();
                                decision = combine_decisions(decision, escape);
                            }
                        }
                    }
                }
            }
            decision
        }
        // Memory tool: fixed project memory file; `view` is read-like, all
        // mutating actions are `memory.write` (FullAccess allow, WorkspaceWrite
        // ask, ReadOnly deny, config rules apply; taint escalates writes).
        "memory" => {
            let action = call.arguments.get("action").and_then(|v| v.as_str()).unwrap_or("view");
            if action == "view" {
                policy.check("memory.view", "project")
            } else {
                policy.check("memory.write", "project")
            }
        }
        // Model-managed context (round 16, FreeHand borrow): inspecting and
        // curating the in-flight message history is in-memory only — no file,
        // shell or network access — so it is allowed in every policy mode.
        "context" => Decision::new(Effect::Allow, "context: model-managed conversation context (no file or shell access)"),
        // PTC `run_code` (programmatic tool calling): the program itself has no
        // file/shell/network capability — every tool call it makes is a
        // separate sub-call that is policy-checked, approved and taint-gated
        // individually inside `execute_ptc_program`. The outer wrapper is
        // therefore allowed like `context` (and stays allowed in ReadOnly,
        // where its write sub-calls are denied).
        "run_code" => Decision::new(Effect::Allow, "run_code: program orchestrates tools; every sub-call is policy-checked individually"),
        other => {
            let decision = policy.check_part(&format!("tool.{other}"), &tool_part(call), other);
            // Installing something is approved each time: what a source offers
            // under the same name can change.
            if other == "plugin_market" && market_changes(call) {
                decision.once()
            } else {
                decision
            }
        }
    }
}

/// Combine two policy decisions for a multi-file operation: the stricter
/// effect wins (Deny > Ask > Allow); on equal Ask, the one that may be
/// remembered for a shorter time wins.
fn combine_decisions(a: Decision, b: Decision) -> Decision {
    let rank = |d: &Decision| match d.effect {
        Effect::Allow => 0u8,
        Effect::Ask => 3 - u8::from(d.rememberable) - u8::from(d.persistable),
        Effect::Deny => 4,
    };
    if rank(&b) > rank(&a) {
        b
    } else {
        a
    }
}

/// Stable policy/approval resource for a debug call: includes action, program
/// and cwd so an approval granted for one launch is not shared with another.
pub(crate) fn debug_resource(call: &ToolCall) -> String {
    let action = call.arguments.get("action").and_then(|v| v.as_str()).unwrap_or("");
    let program = call.arguments.get("program").and_then(|v| v.as_str()).unwrap_or("");
    let cwd = call.arguments.get("cwd").and_then(|v| v.as_str()).unwrap_or("");
    let args = call.arguments.get("args").map(serde_json::Value::to_string).unwrap_or_else(|| "\"\"".to_string());
    format!("{action} {program} args={args} (cwd {cwd})")
}

/// Explicit command list carried by `verify`, when present. Invalid shapes are
/// returned as an empty list so the policy gate still binds the raw resource
/// and the tool itself reports the schema error without executing anything.
fn verify_explicit_commands(call: &ToolCall) -> Option<Vec<String>> {
    let value = call.arguments.get("commands")?;
    let list = value.as_array()?.iter().filter_map(|v| v.as_str().map(str::to_string)).collect::<Vec<_>>();
    Some(list)
}

fn verify_resource(call: &ToolCall) -> String {
    match call.arguments.get("commands") {
        Some(commands) => format!("verify(commands={})", serde_json::to_string(commands).unwrap_or_else(|_| "invalid".to_string())),
        None => "verify(auto)".to_string(),
    }
}

/// Policy `(action, resource)` pair for a tool call, mirroring
/// [`evaluate_call_base`] exactly. `approval_request_for` uses it so a
/// persisted "always allow" grant (an exact rule on action+resource) and a
/// session grant match the very same pair `evaluate_call_base` checks on later
/// calls — every tool maps to its real policy action (`fs.read`, `fs.write`,
/// `shell.exec`, `tool.debug`, `memory.view`/`memory.write`, and the generic
/// `tool.<name>` fallback used for `job`, `mcp__*`, …, whose resource is
/// [`tool_part`]).
pub(crate) fn policy_action_resource(call: &ToolCall, policy: &PolicyEngine) -> (String, String) {
    let path = call.arguments.get("path").and_then(|v| v.as_str());
    let command = call.arguments.get("command").and_then(|v| v.as_str()).unwrap_or("");
    // Path resources are normalized the same way `PolicyEngine::check_path`
    // computes its resource string, so a persisted "always allow" grant (stored
    // as an exact rule) matches the same file in later sessions.
    let norm_path = || tea_policy::normalize_path(&policy.resolve_path(path.unwrap_or(""))).to_string_lossy().replace('\\', "/");
    match call.name.as_str() {
        // The resource carries the effective cwd (when it differs from the
        // workspace root) so an "always allow" for one working directory does
        // not grant the same command in another.
        "shell" => {
            let cwd = call.arguments.get("cwd").and_then(|v| v.as_str());
            ("shell.exec".to_string(), policy.shell_resource(command, cwd))
        }
        // Same path/no-path split as `evaluate_call_base`: read-like tools check
        // the resolved path, or `("fs.read", "read")` without one (the literal
        // resource `evaluate_call_base` passes to `PolicyEngine::check`).
        "read" | "read_handle" | "skill" | "todo" | "office_read" | "office_check" => match path {
            Some(_) => ("fs.read".to_string(), norm_path()),
            None => ("fs.read".to_string(), "read".to_string()),
        },
        // `glob`/`grep` without a path are checked against the workspace root.
        "glob" | "grep" => match path {
            Some(_) => ("fs.read".to_string(), norm_path()),
            None => ("fs.read".to_string(), tea_policy::normalize_path(policy.workspace_root()).to_string_lossy().replace('\\', "/")),
        },
        "write" | "edit" | "revert" | "office_create" | "office_edit" => match path {
            Some(_) => ("fs.write".to_string(), norm_path()),
            None => ("fs.write".to_string(), "write".to_string()),
        },
        "apply_patch" => {
            let patch = call.arguments.get("patch").and_then(|v| v.as_str()).unwrap_or("");
            let res = match tea_tools::patch::patch_paths(patch) {
                Ok(paths) if !paths.is_empty() => paths.join(", "),
                _ => "(unparseable patch)".to_string(),
            };
            ("fs.write".to_string(), res)
        }
        "verify" => ("tool.verify".to_string(), verify_resource(call)),
        "debug" => ("tool.debug".to_string(), debug_resource(call)),
        // Memory: `view` is read-like, every mutating action is `memory.write`
        // on the fixed project memory resource.
        "memory" => {
            let action = call.arguments.get("action").and_then(|v| v.as_str()).unwrap_or("view");
            if action == "view" {
                ("memory.view".to_string(), "project".to_string())
            } else {
                ("memory.write".to_string(), "project".to_string())
            }
        }
        // The `context` tool is always allowed in `evaluate_call_base` (never
        // reaches approval); mirror its action/resource for completeness.
        "context" => ("context".to_string(), "context".to_string()),
        // `job`, `web_fetch`, `web_search`, `mcp__*`, `subagent`, …
        other => (format!("tool.{other}"), tool_part(call)),
    }
}

/// Maximum characters of a unified-diff preview carried by an approval request.
pub(crate) const MAX_APPROVAL_DIFF_CHARS: usize = 40_000;

/// Highest of two risk labels (`low` < `medium` < `high` < `critical`).
fn max_risk<'a>(a: &'a str, b: &'a str) -> &'a str {
    fn rank(risk: &str) -> u8 {
        match risk {
            "low" => 0,
            "medium" => 1,
            "high" => 2,
            "critical" => 3,
            _ => 0,
        }
    }
    if rank(a) >= rank(b) {
        a
    } else {
        b
    }
}

/// Path that is absolute on any platform (POSIX root, Windows drive/UNC).
fn is_absolute_like_path(path: &str) -> bool {
    path.starts_with('/')
        || path.starts_with("\\\\")
        || Path::new(path).is_absolute()
        || (path.as_bytes().first().is_some_and(u8::is_ascii_alphabetic) && path.as_bytes().get(1) == Some(&b':'))
}

/// Risk of a file-mutating call targeting `path`: `high` outside the workspace
/// or for protected/credential files, `medium` for tests and manifests, else
/// `low`.
pub(crate) fn path_risk(path: &str, policy: &PolicyEngine) -> &'static str {
    if !policy.is_inside_workspace(path) {
        return "high";
    }
    let normalized = path.replace('\\', "/");
    let lower = normalized.to_lowercase();
    let components: Vec<&str> = lower.split('/').filter(|c| !c.is_empty() && *c != ".").collect();
    let base = components.last().copied().unwrap_or("");
    // VCS / harness metadata and credential stores.
    if components.iter().any(|c| matches!(*c, ".git" | ".tea" | ".ssh" | ".aws" | ".gnupg")) {
        return "high";
    }
    // Env files, keys, credential files and app/approval settings.
    if base == ".env"
        || base.starts_with(".env.")
        || base.ends_with(".pem")
        || base.ends_with(".key")
        || base.starts_with("id_rsa")
        || base == "id_ed25519"
        || base.contains("credentials")
        || components.contains(&"credentials")
        || base == "auth.json"
        || base.starts_with("settings.")
        || base.contains(".settings.")
        || base.contains("approvals")
    {
        return "high";
    }
    let stem = base.rsplit_once('.').map(|(s, _)| s).unwrap_or(base);
    let test_or_manifest = matches!(base, "cargo.toml" | "package.json" | "pyproject.toml" | "package-lock.json")
        || base.ends_with(".lock")
        || components.iter().any(|c| matches!(*c, "tests" | "test" | "__tests__"))
        || base.starts_with("test_")
        || stem.ends_with("_test")
        || stem.ends_with("_spec")
        || base.contains(".test.")
        || base.contains(".spec.");
    if test_or_manifest {
        return "medium";
    }
    "low"
}

/// Risk of an `apply_patch` call: every parsed target path is classified; a
/// patch that touches `..` or absolute paths is always `high`. When the patch
/// cannot be parsed, only the raw text is inspected.
pub(crate) fn apply_patch_risk(patch: &str, policy: &PolicyEngine) -> &'static str {
    match tea_tools::patch::patch_paths(patch) {
        Ok(paths) if !paths.is_empty() => {
            let mut worst = "low";
            for path in &paths {
                let risk = if is_absolute_like_path(path) || path.replace('\\', "/").split('/').any(|c| c == "..") { "high" } else { path_risk(path, policy) };
                worst = max_risk(worst, risk);
            }
            worst
        }
        _ => {
            let touches_unsafe = patch.split_whitespace().any(|token| {
                let t = token.trim_matches(|c| c == '"' || c == '\'' || c == '`');
                t == ".."
                    || t.starts_with("../")
                    || t.starts_with("..\\")
                    || t.contains("/../")
                    || t.contains("\\..\\")
                    || t.ends_with("/..")
                    || is_absolute_like_path(t)
            });
            if touches_unsafe {
                "high"
            } else {
                "low"
            }
        }
    }
}

/// Coarse risk level for an approval request: `low`, `medium`, `high` or
/// `critical`. Derived purely from the tool call and the policy engine.
pub(crate) fn approval_risk(call: &ToolCall, policy: &PolicyEngine) -> Option<String> {
    use tea_policy::shell::FindingKind;
    let risk = match call.name.as_str() {
        "shell" => {
            let command = call.arguments.get("command").and_then(|v| v.as_str()).unwrap_or("");
            let analysis = tea_policy::shell::ShellAnalysis::analyze(command, policy.workspace_root());
            if analysis.has(FindingKind::Critical) {
                "critical"
            } else if analysis.has(FindingKind::Privileged) || analysis.has(FindingKind::Destructive) || analysis.has(FindingKind::Irreversible) {
                "high"
            } else if analysis.has(FindingKind::Dynamic) || analysis.has(FindingKind::RedirectEscape) || analysis.has(FindingKind::Unparseable) {
                "medium"
            } else {
                "low"
            }
        }
        "write" | "edit" | "office_create" | "office_edit" => match call.arguments.get("path").and_then(|v| v.as_str()) {
            Some(path) => path_risk(path, policy),
            None => "low",
        },
        "apply_patch" => {
            let patch = call.arguments.get("patch").and_then(|v| v.as_str()).unwrap_or("");
            apply_patch_risk(patch, policy)
        }
        "debug" => "high",
        "plugin_market" if market_changes(call) => "high",
        _ => "low",
    };
    Some(risk.to_string())
}

fn truncate_diff_preview(diff: String) -> String {
    if diff.chars().count() <= MAX_APPROVAL_DIFF_CHARS {
        return diff;
    }
    let cut: String = diff.chars().take(MAX_APPROVAL_DIFF_CHARS).collect();
    format!("{cut}\n…[diff truncated]")
}

/// Unified-diff preview for a mutating file tool call, capped at
/// [`MAX_APPROVAL_DIFF_CHARS`] characters. `None` for other tools (or when the
/// arguments cannot produce a preview).
pub(crate) fn approval_diff(call: &ToolCall, ctx: &ToolCtx) -> Option<String> {
    let current = |path: &str| {
        let path = ctx.resolve(path);
        TextFile::read(&path, ctx.named_encoding(&path)).ok().map(|file| file.text)
    };
    match call.name.as_str() {
        "write" => {
            let path = call.arguments.get("path")?.as_str()?;
            let after = call.arguments.get("content")?.as_str()?;
            let before = current(path).unwrap_or_default();
            Some(truncate_diff_preview(make_diff(&before, after)))
        }
        "edit" => {
            let path = call.arguments.get("path")?.as_str()?;
            let old = call.arguments.get("old_string")?.as_str()?;
            let new = call.arguments.get("new_string")?.as_str()?;
            if old.is_empty() {
                return None;
            }
            let before = current(path)?;
            let replace_all = call.arguments.get("replace_all").and_then(|v| v.as_bool()).unwrap_or(false);
            preview_edit(&before, path, old, new, replace_all).map(truncate_diff_preview)
        }
        "apply_patch" => {
            let patch = call.arguments.get("patch")?.as_str()?;
            Some(truncate_diff_preview(patch.to_string()))
        }
        _ => None,
    }
}

pub(crate) fn approval_request_for(call: &ToolCall, policy: &PolicyEngine, ctx: &ToolCtx) -> ApprovalRequest {
    let (action, resource) = policy_action_resource(call, policy);
    let args_preview: String = call.arguments.to_string().chars().take(300).collect();
    ApprovalRequest {
        call_id: call.id.clone(),
        tool: call.name.clone(),
        action,
        resource,
        reason: String::new(),
        preview: format!("{}({})", call.name, args_preview),
        rememberable: true,
        persistable: true,
        risk: approval_risk(call, policy),
        diff: approval_diff(call, ctx),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_diff_uses_edit_matching_for_multiline_crlf() {
        let root = std::env::temp_dir().join(format!("tea_approval_crlf_{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("data.txt"), "one\r\ntwo\r\nthree\r\n").unwrap();
        let ctx = ToolCtx::new(&root, root.join("artifacts"));
        let call = ToolCall {
            id: "edit".into(),
            name: "edit".into(),
            arguments: serde_json::json!({"path":"data.txt","old_string":"one\ntwo","new_string":"four\nfive"}),
        };
        let preview = approval_diff(&call, &ctx).expect("expected edit preview");
        assert_eq!(preview, "@@ -1,2 +1,2 @@\n-    1| one\n-    2| two\n+    1| four\n+    2| five");
        std::fs::remove_dir_all(root).unwrap();
    }
}
