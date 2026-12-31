//! Claude Code–compatible `/plugin` slash command for the Tea harness.
//!
//! Supported forms (matching Claude Code's plugin marketplace workflow):
//!   /plugin
//!   /plugin help
//!   /plugin marketplace [list]
//!   /plugin marketplace add <owner/repo | url | local-dir> [more...]
//!   /plugin marketplace remove <name-or-id>
//!   /plugin marketplace update [name-or-id]
//!   /plugin install <plugin>[@marketplace]
//!   /plugin uninstall <plugin>[@marketplace]
//!   /plugin enable <plugin>
//!   /plugin disable <plugin>
//!   /plugin list
//!
//! Marketplaces are stored in Tea's plugin-scope repository registry
//! (`<config dir>/sources_config.json`, scope `plugins`); `.claude-plugin/marketplace.json`
//! repositories and local folders are understood by `tea_workspace::sources`.

use std::path::{Path, PathBuf};
use tea_workspace::plugins;
use tea_workspace::sources::{self, SourceRecord, SCOPE_PLUGINS};

pub const HELP: &str = "Claude /plugin and Codex /plugins plugin commands (marketplaces use Tea's plugin repository scope):\n  /plugin marketplace list                              list connected plugin marketplaces\n  /plugin marketplace add <owner/repo|url|path> [--ref R]  add a Claude/Codex marketplace (also preset-id; Codex @ref accepted)\n  /plugin marketplace remove <name|id>                  disconnect a marketplace (installed plugins stay)\n  /plugin marketplace update|upgrade [name|id]          refresh marketplace metadata (all when omitted)\n  /plugin install|add <plugin>[@marketplace] [-m M]     install a plugin from a connected marketplace\n  /plugin uninstall|remove <plugin>[@marketplace] [-m M] remove a Tea-installed copy (external plugins are hidden)\n  /plugin enable <plugin> / disable <plugin>            toggle an installed plugin\n  /plugin list                                          list installed plugins\n  /plugin search <query>                                search plugin catalogs\n  /plugin help                                          show this help\n  (/plugins is an alias of /plugin, matching Codex's /plugins command)";

/// Split a command tail into words, honouring single/double quotes and keeping
/// backslashes verbatim (Windows paths such as `C:\plugins\my-market`).
pub fn split_args(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut has_token = false;
    for ch in input.chars() {
        match quote {
            Some(q) => {
                if ch == q {
                    quote = None;
                } else {
                    cur.push(ch);
                }
            }
            None => match ch {
                '\'' | '"' => {
                    quote = Some(ch);
                    has_token = true;
                }
                c if c.is_whitespace() => {
                    if has_token || !cur.is_empty() {
                        out.push(std::mem::take(&mut cur));
                        has_token = false;
                    }
                }
                c => cur.push(c),
            },
        }
    }
    if has_token || !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Marketplace name declared by a local marketplace manifest (Claude/Codex/Cursor layouts).
fn marketplace_manifest_name(rec: &SourceRecord) -> Option<String> {
    if rec.path.trim().is_empty() {
        return None;
    }
    let root = Path::new(&rec.path);
    for rel in [".claude-plugin/marketplace.json", ".agents/plugins/marketplace.json", ".cursor-plugin/marketplace.json"] {
        if let Ok(text) = std::fs::read_to_string(root.join(rel)) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Some(name) = v.get("name").and_then(|n| n.as_str()).map(str::trim).filter(|n| !n.is_empty()) {
                    return Some(name.to_string());
                }
            }
        }
    }
    None
}

fn find_marketplace(cfg: &Path, key: &str) -> Result<SourceRecord, String> {
    let key = key.trim();
    if key.is_empty() {
        return Err("missing marketplace name or id".into());
    }
    let list = sources::list_sources_scoped(cfg, SCOPE_PLUGINS);
    let norm = |u: &str| u.trim().trim_end_matches('/').trim_end_matches(".git").to_ascii_lowercase();
    let hits: Vec<SourceRecord> = list
        .into_iter()
        .filter(|s| {
            s.id.eq_ignore_ascii_case(key)
                || s.name.eq_ignore_ascii_case(key)
                || s.url.eq_ignore_ascii_case(key)
                || norm(&s.url) == norm(key)
                || marketplace_manifest_name(s).is_some_and(|n| n.eq_ignore_ascii_case(key))
        })
        .collect();
    match hits.len() {
        0 => Err(format!("no connected plugin marketplace matches `{key}` (see /plugin marketplace list)")),
        1 => Ok(hits.into_iter().next().unwrap()),
        _ => Err(format!("`{key}` matches several marketplaces ({}); use the id instead", hits.iter().map(|s| s.id.as_str()).collect::<Vec<_>>().join(", "))),
    }
}

fn list_marketplaces(cfg: &Path) -> String {
    let list = sources::list_sources_scoped(cfg, SCOPE_PLUGINS);
    if list.is_empty() {
        return "No Claude plugin marketplaces connected yet.\nAdd one with: /plugin marketplace add anthropics/claude-plugins-official  (or a GitHub owner/repo, URL, or local folder)".to_string();
    }
    let mut out = format!("Connected Claude plugin marketplaces ({}):\n", list.len());
    for s in &list {
        let mut detail = format!("  - {}  [{}]  {}", s.name, s.id, if s.url.is_empty() { s.path.as_str() } else { s.url.as_str() });
        if s.plugins > 0 {
            detail.push_str(&format!("  · {} plugin(s)", s.plugins));
        }
        if !s.kind.is_empty() {
            detail.push_str(&format!("  · {}", s.kind));
        }
        out.push_str(&detail);
        out.push('\n');
    }
    out.trim_end().to_string()
}

fn add_marketplace(cfg: &Path, tokens: &[String]) -> String {
    let mut targets: Vec<String> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let t = &tokens[i];
        if t == "--scope" || t == "--ref" || t == "--sparse" {
            if t == "--ref" {
                if let Some(v) = tokens.get(i + 1) {
                    notes.push(format!("note: --ref {v} is not supported by Tea sources; using the repository default branch"));
                }
            }
            i += 2;
            continue;
        }
        if t == "--json" {
            i += 1;
            continue;
        }
        if t.starts_with("--scope=") || t.starts_with("--ref=") || t.starts_with("--sparse=") {
            i += 1;
            continue;
        }
        targets.push(t.clone());
        i += 1;
    }
    if targets.is_empty() {
        return "usage: /plugin marketplace add <owner/repo | url | local-dir> [--ref REF] [--scope user]".to_string();
    }
    let mut lines = Vec::new();
    for raw in targets {
        // Codex accepts `owner/repo@ref`; Tea's GitHub sources have no ref pinning, so strip
        // the `@ref` suffix (not valid in a GitHub owner/repo) and use the default branch.
        let target = match raw.rsplit_once('@') {
            Some((repo, r)) if !raw.contains("://") && repo.contains('/') && !r.is_empty() => {
                notes.push(format!("note: ref `{r}` in `{raw}` is not supported by Tea sources; using the repository default branch"));
                repo.to_string()
            }
            _ => raw.clone(),
        };
        match sources::add_source_scoped(cfg, &target, None, SCOPE_PLUGINS) {
            Ok(rec) => {
                let n = if rec.plugins > 0 { format!(" — {} plugin(s)", rec.plugins) } else { String::new() };
                let manifest = marketplace_manifest_name(&rec).filter(|m| !m.eq_ignore_ascii_case(&rec.name));
                let alias = manifest.map(|m| format!(" (marketplace name `{m}`)")).unwrap_or_default();
                lines.push(format!(
                    "ok: connected plugin marketplace `{}`{alias} ({}){n}",
                    rec.name,
                    if rec.url.is_empty() { rec.path.as_str() } else { rec.url.as_str() }
                ));
            }
            Err(e) => lines.push(format!("error: failed to add marketplace `{target}`: {e}")),
        }
    }
    for n in notes {
        lines.push(n);
    }
    lines.join("\n")
}

fn remove_marketplace(cfg: &Path, key: Option<&str>) -> String {
    let Some(key) = key else {
        return "usage: /plugin marketplace remove <name|id>".to_string();
    };
    match find_marketplace(cfg, key) {
        Err(e) => format!("error: {e}"),
        Ok(rec) => match sources::remove_source_scoped(cfg, SCOPE_PLUGINS, &rec.id) {
            Ok(()) => format!("ok: disconnected marketplace `{}` ({}); installed plugins were kept", rec.name, rec.id),
            Err(e) => format!("error: failed to remove `{}`: {e}", rec.name),
        },
    }
}

fn update_marketplaces(cfg: &Path, key: Option<&str>) -> String {
    let targets = match key {
        Some(k) => match find_marketplace(cfg, k) {
            Ok(rec) => vec![rec],
            Err(e) => return format!("error: {e}"),
        },
        None => sources::list_sources_scoped(cfg, SCOPE_PLUGINS),
    };
    if targets.is_empty() {
        return "No Claude plugin marketplaces connected yet (see /plugin marketplace add).".to_string();
    }
    let mut lines = Vec::new();
    for rec in targets {
        match sources::refresh_source_scoped(cfg, SCOPE_PLUGINS, &rec.id) {
            Ok(updated) => lines.push(format!("ok: refreshed `{}` — {} plugin(s), {} skill(s)", updated.name, updated.plugins, updated.skills)),
            Err(e) => lines.push(format!("error: failed to refresh `{}`: {e}", rec.name)),
        }
    }
    lines.join("\n")
}

fn marketplace_command(cfg: &Path, tokens: &[String]) -> String {
    match tokens.first().map(String::as_str) {
        None | Some("list") | Some("ls") => list_marketplaces(cfg),
        Some("add") => add_marketplace(cfg, &tokens[1..]),
        Some("remove") | Some("rm") | Some("delete") => remove_marketplace(cfg, tokens.get(1).map(String::as_str)),
        Some("update") | Some("refresh") | Some("upgrade") => update_marketplaces(cfg, tokens.get(1).map(String::as_str)),
        Some("help") | Some("-h") | Some("--help") => HELP.to_string(),
        Some(other) => format!("error: unknown marketplace command `{other}`\n{HELP}"),
    }
}

/// Strip an optional `@marketplace` qualifier from a Claude plugin spec.
fn plugin_spec_name(spec: &str) -> &str {
    spec.split('@').next().unwrap_or(spec).trim()
}

fn list_plugins(cwd: &Path, cfg: &Path) -> String {
    let list = plugins::list(cwd, cfg);
    if list.is_empty() {
        return "No plugins installed. Add a marketplace with /plugin marketplace add <owner/repo|url|dir>, then /plugin install <name>.".to_string();
    }
    let mut out = format!("Installed plugins ({}):\n", list.len());
    for p in &list {
        out.push_str(&format!(
            "  - {}  v{}  [{}]  skills={} hooks={} mcp={}  {}\n",
            p.name,
            p.version,
            if p.enabled { "enabled" } else { "disabled" },
            p.skills,
            p.hooks,
            p.mcp,
            p.description
        ));
    }
    out.trim_end().to_string()
}

/// Parse a Codex-style plugin selector plus optional `-m/--marketplace` flag.
/// Returns `(plugin_spec, marketplace, ignored_flags)`.
fn parse_plugin_selector(tokens: &[String]) -> (Option<String>, Option<String>, Vec<String>) {
    let mut spec: Option<String> = None;
    let mut marketplace: Option<String> = None;
    let mut ignored = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let t = &tokens[i];
        if t == "-m" || t == "--marketplace" {
            if let Some(v) = tokens.get(i + 1) {
                marketplace = Some(v.clone());
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        if let Some(v) = t.strip_prefix("--marketplace=") {
            marketplace = Some(v.to_string());
            i += 1;
            continue;
        }
        if t == "--json" {
            ignored.push(t.clone());
            i += 1;
            continue;
        }
        if spec.is_none() {
            spec = Some(t.clone());
        } else {
            ignored.push(t.clone());
        }
        i += 1;
    }
    (spec, marketplace, ignored)
}

fn install_plugin(cwd: &Path, cfg: &Path, spec: &str, marketplace: Option<&str>) -> String {
    if let Some(m) = marketplace {
        if let Err(e) = find_marketplace(cfg, m) {
            return format!("error: marketplace `{m}` is not connected ({e}) — add it with /plugin marketplace add");
        }
    }
    let name = plugin_spec_name(spec);
    if name.is_empty() {
        return "usage: /plugin install <plugin>[@marketplace]".to_string();
    }
    match plugins::install(cwd, cfg, Some(name), None, None) {
        Ok(info) => {
            let state = if info.enabled { "enabled" } else { "disabled — run /plugin enable <name> to enable it" };
            format!("ok: installed plugin `{}` v{} ({state})\n  path: {}", info.name, info.version, info.path)
        }
        Err(e) => format!("error: failed to install `{name}`: {e}"),
    }
}

fn search_plugins(cwd: &Path, cfg: &Path, home: Option<&Path>, query: &str) -> String {
    let hits = plugins::search_all(cwd, cfg, query, home);
    if hits.is_empty() {
        return format!("No plugins match `{query}` (add marketplaces with /plugin marketplace add).");
    }
    let mut out = format!("Plugins matching `{query}` ({}):\n", hits.len());
    for p in hits.iter().take(20) {
        let state = if p.installed {
            if p.enabled {
                "installed, enabled"
            } else {
                "installed, disabled"
            }
        } else {
            "not installed"
        };
        out.push_str(&format!("  - {}  v{}  [{} · {}]  {}\n", p.name, p.version, p.source, state, p.description));
    }
    if hits.len() > 20 {
        out.push_str(&format!("  … {} more", hits.len() - 20));
    }
    out.trim_end().to_string()
}

/// Execute a `/plugin ...` command. `args` is the text after `/plugin`.
pub fn run_plugin_command(cwd: &Path, config_dir: &Path, home: Option<&Path>, args: &str) -> String {
    run_plugin_tokens(cwd, config_dir, home, &split_args(args))
}

/// Execute a `/plugin ...` command from already-tokenized arguments (used by the
/// `te plugin ...` CLI so paths containing spaces survive shell argv unchanged).
pub fn run_plugin_tokens(cwd: &Path, config_dir: &Path, home: Option<&Path>, tokens: &[String]) -> String {
    let Some(first) = tokens.first().map(String::as_str) else {
        let mut overview = format!("{}\n\n{}", list_plugins(cwd, config_dir), list_marketplaces(config_dir));
        // Keep the no-arg view compact: show command help after the two summaries.
        overview.push('\n');
        overview.push_str(HELP);
        return overview;
    };
    match first {
        "help" | "-h" | "--help" | "?" => HELP.to_string(),
        "marketplace" | "marketplaces" | "market" => marketplace_command(config_dir, &tokens[1..]),
        "list" | "ls" | "installed" => list_plugins(cwd, config_dir),
        "install" | "add" => {
            let (spec, flag_market, _) = parse_plugin_selector(&tokens[1..]);
            let Some(spec) = spec else {
                return "usage: /plugin install <plugin>[@marketplace] [-m MARKETPLACE]".to_string();
            };
            let (name, at_market) = match spec.split_once('@') {
                Some((n, m)) if !m.trim().is_empty() => (n, Some(m.trim().to_string())),
                _ => (spec.as_str(), None),
            };
            let market = at_market.or(flag_market);
            install_plugin(cwd, config_dir, name, market.as_deref())
        }
        "uninstall" | "remove" | "rm" => {
            let (spec, flag_market, _) = parse_plugin_selector(&tokens[1..]);
            let Some(spec) = spec else {
                return "usage: /plugin uninstall <plugin>[@marketplace] [-m MARKETPLACE]".to_string();
            };
            let name = plugin_spec_name(&spec);
            let at_market = spec.split_once('@').and_then(|(_, m)| (!m.trim().is_empty()).then(|| m.trim().to_string()));
            if let Some(m) = at_market.or(flag_market) {
                if let Err(e) = find_marketplace(config_dir, &m) {
                    return format!("error: marketplace `{m}` is not connected ({e}) — see /plugin marketplace list");
                }
            }
            match plugins::remove_with_home(cwd, config_dir, name, home) {
                Ok(true) => format!("ok: uninstalled plugin `{name}`"),
                Ok(false) => format!("ok: hid plugin `{name}` from Tea (external plugin source files were not deleted)"),
                Err(e) => format!("error: failed to uninstall `{name}`: {e}"),
            }
        }
        "enable" => {
            let Some(spec) = tokens.get(1) else {
                return "usage: /plugin enable <plugin>".to_string();
            };
            match plugins::set_enabled(config_dir, plugin_spec_name(spec), true) {
                Ok(info) => format!("ok: enabled plugin `{}`", info.name),
                Err(e) => format!("error: {e}"),
            }
        }
        "disable" => {
            let Some(spec) = tokens.get(1) else {
                return "usage: /plugin disable <plugin>".to_string();
            };
            match plugins::set_enabled(config_dir, plugin_spec_name(spec), false) {
                Ok(info) => format!("ok: disabled plugin `{}`", info.name),
                Err(e) => format!("error: {e}"),
            }
        }
        "search" | "find" => {
            let query = tokens[1..].join(" ");
            search_plugins(cwd, config_dir, home, query.trim())
        }
        other => format!("error: unknown /plugin subcommand `{other}`\n{HELP}"),
    }
}

/// `te plugin ...` — Codex-compatible CLI spelling of the `/plugin` slash command:
/// `te plugin add <plugin>[@marketplace]`, `te plugin list`, `te plugin remove <plugin>`,
/// `te plugin marketplace add|list|upgrade|remove ...` (Claude's `install/uninstall/update`
/// spellings are accepted too).
#[derive(clap::Args, Debug)]
pub struct PluginCommand {
    /// Codex/Claude plugin command words: add|list|remove|install|uninstall|enable|disable|search|marketplace ...
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub args: Vec<String>,
    /// Workspace directory (default: current directory)
    #[arg(long)]
    pub cwd: Option<PathBuf>,
}

pub fn run_cli(cmd: PluginCommand) -> anyhow::Result<i32> {
    let cwd = match cmd.cwd {
        Some(c) => c,
        None => std::env::current_dir()?,
    };
    let out = run_plugin_tokens(&cwd, &tea_workspace::config_dir(), tea_workspace::home_dir().as_deref(), &cmd.args);
    println!("{out}");
    Ok(if out.lines().any(|l| l.starts_with("error:")) { 2 } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(std::path::PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!(
                "tea_plugin_slash_{tag}_{}_{}",
                std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
            ));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write_marketplace(dir: &Path, market_name: &str, plugin_name: &str) {
        std::fs::create_dir_all(dir.join(".claude-plugin")).unwrap();
        std::fs::create_dir_all(dir.join("plugins").join(plugin_name).join(".claude-plugin")).unwrap();
        std::fs::create_dir_all(dir.join("plugins").join(plugin_name).join("skills").join("demo")).unwrap();
        std::fs::write(
            dir.join(".claude-plugin/marketplace.json"),
            serde_json::json!({
                "name": market_name,
                "owner": {"name": "Test"},
                "plugins": [{
                    "name": plugin_name,
                    "description": "Demo plugin from a Claude marketplace",
                    "version": "0.1.0",
                    "source": format!("./plugins/{plugin_name}")
                }]
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(
            dir.join("plugins").join(plugin_name).join(".claude-plugin/plugin.json"),
            serde_json::json!({
                "name": plugin_name,
                "version": "0.1.0",
                "description": "Demo plugin from a Claude marketplace"
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(dir.join("plugins").join(plugin_name).join("skills/demo/SKILL.md"), "---\nname: demo\ndescription: demo skill\n---\n# Demo\n").unwrap();
    }

    #[test]
    fn split_args_handles_quotes_and_windows_paths() {
        assert_eq!(split_args("marketplace add owner/repo"), vec!["marketplace", "add", "owner/repo"]);
        assert_eq!(
            split_args(r#"marketplace add "C:\My Plugins\market" --scope user"#),
            vec!["marketplace", "add", r#"C:\My Plugins\market"#, "--scope", "user"]
        );
        assert_eq!(split_args("  install  demo@my-market  "), vec!["install", "demo@my-market"]);
    }

    #[test]
    fn tokenized_cli_keeps_paths_with_spaces_and_resolves_manifest_marketplace_name() {
        let root = TempDir::new("tokens");
        let cfg = root.0.join("cfg");
        let ws = root.0.join("ws");
        let home = root.0.join("home");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let market = root.0.join("folder name with spaces");
        write_marketplace(&market, "manifest-market", "demo");
        let tokens: Vec<String> = vec!["marketplace".into(), "add".into(), market.to_string_lossy().into_owned()];
        let added = run_plugin_tokens(&ws, &cfg, Some(&home), &tokens);
        assert!(added.contains("ok: connected plugin marketplace"), "{added}");
        assert!(added.contains("marketplace name `manifest-market`"), "{added}");
        // The manifest-declared marketplace name resolves for remove even when the folder name differs.
        let removed = run_plugin_tokens(&ws, &cfg, Some(&home), &["marketplace".into(), "remove".into(), "manifest-market".into()]);
        assert!(removed.contains("ok: disconnected marketplace"), "{removed}");
    }

    #[test]
    fn marketplace_add_list_update_install_enable_remove_roundtrip() {
        let root = TempDir::new("roundtrip");
        let cfg = root.0.join("cfg");
        let ws = root.0.join("ws");
        let home = root.0.join("home");
        let market = root.0.join("my-market");
        std::fs::create_dir_all(&cfg).unwrap();
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        write_marketplace(&market, "my-market", "demo");

        // Empty state is helpful, not an error.
        let list = run_plugin_command(&ws, &cfg, Some(&home), "marketplace list");
        assert!(list.contains("No Claude plugin marketplaces"), "{list}");
        let help = run_plugin_command(&ws, &cfg, Some(&home), "help");
        assert!(help.contains("/plugin marketplace add"), "{help}");

        // `/plugin marketplace add <local path>` connects the Claude marketplace.
        let added = run_plugin_command(&ws, &cfg, Some(&home), &format!("marketplace add \"{}\"", market.display()));
        assert!(added.contains("ok: connected plugin marketplace `my-market`"), "{added}");
        let listed = run_plugin_command(&ws, &cfg, Some(&home), "marketplace list");
        assert!(listed.contains("my-market") && listed.contains("plugin(s)"), "{listed}");

        // Alias / no-arg marketplace list and update.
        assert!(run_plugin_command(&ws, &cfg, Some(&home), "marketplace").contains("my-market"));
        let updated = run_plugin_command(&ws, &cfg, Some(&home), "marketplace update my-market");
        assert!(updated.contains("ok: refreshed `my-market`"), "{updated}");

        // `/plugin install demo@my-market` installs from the marketplace into the isolated config.
        let installed = run_plugin_command(&ws, &cfg, Some(&home), "install demo@my-market");
        assert!(installed.contains("ok: installed plugin `demo`"), "{installed}");
        let listed_plugins = run_plugin_command(&ws, &cfg, Some(&home), "list");
        assert!(listed_plugins.contains("demo"), "{listed_plugins}");
        assert!(cfg.join("plugins/demo").is_dir());
        // Unknown marketplace qualifier is rejected before touching the catalog.
        let bad_market = run_plugin_command(&ws, &cfg, Some(&home), "install demo@nope");
        assert!(bad_market.starts_with("error:"), "{bad_market}");

        // enable / disable round-trip.
        assert!(run_plugin_command(&ws, &cfg, Some(&home), "enable demo").contains("ok: enabled"));
        assert!(plugins::list(&ws, &cfg).iter().any(|p| p.name == "demo" && p.enabled));
        assert!(run_plugin_command(&ws, &cfg, Some(&home), "disable demo").contains("ok: disabled"));
        assert!(!plugins::list(&ws, &cfg).iter().any(|p| p.name == "demo" && p.enabled));

        // search finds the marketplace plugin.
        let found = run_plugin_command(&ws, &cfg, Some(&home), "search demo");
        assert!(found.contains("demo"), "{found}");

        // uninstall removes the Tea copy.
        let uninstalled = run_plugin_command(&ws, &cfg, Some(&home), "uninstall demo");
        assert!(uninstalled.contains("uninstalled plugin `demo`"), "{uninstalled}");
        assert!(!cfg.join("plugins/demo").exists());

        // Removing the marketplace keeps the local folder untouched.
        let removed = run_plugin_command(&ws, &cfg, Some(&home), "marketplace remove my-market");
        assert!(removed.contains("ok: disconnected marketplace `my-market`"), "{removed}");
        assert!(market.join(".claude-plugin/marketplace.json").is_file());
        assert!(run_plugin_command(&ws, &cfg, Some(&home), "marketplace remove my-market").starts_with("error:"));
        // Codex-style CLI wording (`plugin add/remove`, `--marketplace/-m`, `marketplace upgrade`).
        write_marketplace(&root.0.join("codex-market"), "codex-market", "codex-demo");
        let added2 = run_plugin_command(&ws, &cfg, Some(&home), &format!("marketplace add \"{}\"", root.0.join("codex-market").display()));
        assert!(added2.contains("ok: connected plugin marketplace `codex-market`"), "{added2}");
        let installed2 = run_plugin_command(&ws, &cfg, Some(&home), "add codex-demo --marketplace codex-market --json");
        assert!(installed2.contains("ok: installed plugin `codex-demo`"), "{installed2}");
        assert!(run_plugin_command(&ws, &cfg, Some(&home), "enable codex-demo -m codex-market").contains("ok: enabled"));
        let removed2 = run_plugin_command(&ws, &cfg, Some(&home), "remove codex-demo -m codex-market");
        assert!(removed2.contains("uninstalled plugin `codex-demo`") || removed2.contains("hid plugin `codex-demo`"), "{removed2}");
        assert!(run_plugin_command(&ws, &cfg, Some(&home), "marketplace upgrade codex-market").contains("ok: refreshed `codex-market`"));
        let _ = run_plugin_command(&ws, &cfg, Some(&home), "marketplace remove codex-market");

        // Unknown subcommands give help instead of panicking.
        assert!(run_plugin_command(&ws, &cfg, Some(&home), "bogus").starts_with("error:"));
        assert!(run_plugin_command(&ws, &cfg, Some(&home), "marketplace bogus").starts_with("error:"));
    }
}
