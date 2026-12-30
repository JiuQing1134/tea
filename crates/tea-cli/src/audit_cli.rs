//! `te audit ...` — CLI front-end for the poison-detection audit gate
//! (`tea-audit`): inspect the ledger, list records, revoke, trust a specific
//! content hash, re-run an audit, or run the deterministic scan alone.
//!
//! The ledger lives at `<config dir>/audit_config.json` (see
//! [`crate::audit_gate::audit_ledger_path`]). `te skills install`,
//! `te plugins install` and `te mcp add` consult the same ledger through
//! [`crate::audit_gate`] — only while the opt-in `tea-audit` plugin is
//! installed and enabled; otherwise the gates are dormant. `te audit status`
//! reports the plugin state.

use clap::{Args, Subcommand};
use std::path::{Path, PathBuf};
use tea_audit::{AuditKind, AuditLedger, AuditRecord, Finding, Verdict};

#[derive(Args)]
pub struct AuditCli {
    #[command(subcommand)]
    pub cmd: AuditCmd,
    /// Print JSON
    #[arg(long, global = true)]
    pub json: bool,
}

#[derive(Subcommand)]
pub enum AuditCmd {
    /// Show the audit ledger summary (path, record count, counts by verdict, user overrides)
    Status,
    /// List audit records (kind, id, verdict, model, audited_at, user_override, summary)
    List {
        /// Only show records with this verdict (safe | suspicious | malicious)
        #[arg(long)]
        verdict: Option<String>,
    },
    /// Remove every audit record for one artifact (kind + id)
    Revoke { kind: String, id: String },
    /// Trust one artifact version (writes a user override for its content hash)
    Trust {
        kind: String,
        id: String,
        /// Content hash (SHA-256 hex) to trust
        #[arg(long)]
        hash: Option<String>,
        /// Artifact directory: collect it and trust the computed content hash
        #[arg(long)]
        path: Option<PathBuf>,
    },
    /// Re-run the audit for an artifact and update the ledger
    Rescan {
        kind: String,
        id: String,
        /// Artifact directory (required for skill/plugin; MCP reads the user config)
        #[arg(long)]
        path: Option<PathBuf>,
        /// Deterministic scan only: the model closure reports "no audit model"
        #[arg(long)]
        no_llm: bool,
        /// mock | deepseek | openai-compatible | anthropic (overrides config)
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        base_url: Option<String>,
    },
    /// Run only the deterministic scan over a directory (no model, no ledger write)
    Scan {
        #[arg(long)]
        path: PathBuf,
        /// skill | plugin | mcp
        #[arg(long, default_value = "skill")]
        kind: String,
    },
}

fn parse_kind(raw: &str) -> anyhow::Result<AuditKind> {
    AuditKind::from_str(raw).ok_or_else(|| anyhow::anyhow!("unknown audit kind `{raw}` (expected skill|plugin|mcp)"))
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars.saturating_sub(3)).collect();
    out.push_str("...");
    out
}

fn format_finding(f: &Finding) -> String {
    let mut line = format!("  [{}] {} @ {}", f.severity.as_str(), f.rule, f.location());
    if let Some(q) = f.quote.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
        line.push_str(&format!(" — \"{q}\""));
    }
    if !f.reason.trim().is_empty() {
        line.push_str(&format!(" — {}", f.reason.trim()));
    }
    line
}

pub fn run(a: AuditCli) -> anyhow::Result<i32> {
    let json = a.json;
    match a.cmd {
        AuditCmd::Status => cmd_status(json),
        AuditCmd::List { verdict } => cmd_list(verdict.as_deref(), json),
        AuditCmd::Revoke { kind, id } => cmd_revoke(&kind, &id, json),
        AuditCmd::Trust { kind, id, hash, path } => cmd_trust(&kind, &id, hash.as_deref(), path.as_deref(), json),
        AuditCmd::Rescan { kind, id, path, no_llm, provider, model, base_url } => {
            cmd_rescan(&kind, &id, path.as_deref(), no_llm, provider, model, base_url, json)
        }
        AuditCmd::Scan { path, kind } => cmd_scan(&path, &kind, json),
    }
}

fn cmd_status(json: bool) -> anyhow::Result<i32> {
    let path = crate::audit_gate::audit_ledger_path();
    let ledger = AuditLedger::load(&path);
    let records = ledger.list();
    let (mut safe, mut suspicious, mut malicious, mut user_overrides) = (0usize, 0usize, 0usize, 0usize);
    for r in &records {
        match r.verdict {
            Verdict::Safe => safe += 1,
            Verdict::Suspicious => suspicious += 1,
            Verdict::Malicious => malicious += 1,
        }
        if r.user_override {
            user_overrides += 1;
        }
    }
    let total = records.len();
    let plugin = tea_workspace::plugins::audit_plugin_status(&tea_config::default_config_dir());
    let plugin_state = if plugin.enabled {
        "enabled"
    } else if plugin.installed {
        "disabled"
    } else {
        "not-installed"
    };
    if json {
        println!(
            "{}",
            serde_json::json!({
                "path": path.display().to_string(),
                "total": total,
                "by_verdict": {"safe": safe, "suspicious": suspicious, "malicious": malicious},
                "user_overrides": user_overrides,
                "plugin": {
                    "name": plugin.name,
                    "installed": plugin.installed,
                    "enabled": plugin.enabled,
                    "state": plugin_state,
                },
            })
        );
    } else {
        println!("audit ledger: {}", path.display());
        println!("records: {total}");
        println!("  safe: {safe}");
        println!("  suspicious: {suspicious}");
        println!("  malicious: {malicious}");
        println!("user overrides: {user_overrides}");
        match plugin_state {
            "enabled" => println!("audit gate: {} (enabled)", plugin.name),
            "disabled" => println!("audit gate: {} (installed, disabled — enable it in Settings → Plugins)", plugin.name),
            _ => println!("audit gate: {} (not installed — install and enable it in Settings → Plugins; gates are dormant)", plugin.name),
        }
    }
    Ok(0)
}

fn cmd_list(verdict: Option<&str>, json: bool) -> anyhow::Result<i32> {
    let filter = match verdict {
        Some(v) => Some(Verdict::from_str(v).ok_or_else(|| anyhow::anyhow!("unknown verdict `{v}` (expected safe|suspicious|malicious)"))?),
        None => None,
    };
    let path = crate::audit_gate::audit_ledger_path();
    let ledger = AuditLedger::load(&path);
    let records: Vec<AuditRecord> = ledger.list().into_iter().filter(|r| filter.map(|v| r.verdict == v).unwrap_or(true)).collect();
    if json {
        println!("{}", serde_json::json!({"path": path.display().to_string(), "records": records}));
    } else if records.is_empty() {
        match filter {
            Some(v) => println!("no audit records with verdict {}", v.as_str()),
            None => println!("no audit records"),
        }
    } else {
        for r in &records {
            let summary: String = r.summary.split_whitespace().collect::<Vec<_>>().join(" ");
            println!(
                "{:<7} {:<22} {:<10} model={:<16} audited_at={:<24} user_override={} {}",
                r.kind.as_str(),
                r.id,
                r.verdict.as_str(),
                if r.model.is_empty() { "-" } else { r.model.as_str() },
                if r.audited_at.is_empty() { "-" } else { r.audited_at.as_str() },
                r.user_override,
                truncate_chars(&summary, 100)
            );
        }
        eprintln!("{} record(s)", records.len());
    }
    Ok(0)
}

fn cmd_revoke(kind_raw: &str, id: &str, json: bool) -> anyhow::Result<i32> {
    let kind = parse_kind(kind_raw)?;
    let id = id.trim();
    let path = crate::audit_gate::audit_ledger_path();
    let mut ledger = AuditLedger::load(&path);
    let removed = ledger.revoke(kind, id);
    if removed {
        ledger.save().map_err(|e| anyhow::anyhow!("{e}"))?;
    }
    if json {
        println!("{}", serde_json::json!({"revoked": removed, "kind": kind.as_str(), "id": id, "path": path.display().to_string()}));
    } else if removed {
        println!("revoked audit record(s) for {} `{id}`", kind.as_str());
    } else {
        println!("no audit records for {} `{id}`", kind.as_str());
    }
    Ok(0)
}

fn cmd_trust(kind_raw: &str, id: &str, hash: Option<&str>, path: Option<&Path>, json: bool) -> anyhow::Result<i32> {
    let kind = parse_kind(kind_raw)?;
    let id = id.trim();
    if id.is_empty() {
        anyhow::bail!("artifact id is required");
    }
    let ledger_path = crate::audit_gate::audit_ledger_path();
    let mut ledger = AuditLedger::load(&ledger_path);
    let content_hash = match (path, hash) {
        (Some(dir), _) => crate::audit_gate::artifact_for_installed(kind, id, None, dir).map_err(anyhow::Error::msg)?.content_hash,
        (None, Some(h)) => {
            let h = h.trim();
            if h.is_empty() {
                anyhow::bail!("--hash must not be empty");
            }
            h.to_string()
        }
        (None, None) => {
            let latest = ledger.list().into_iter().filter(|r| r.kind == kind && r.id == id).max_by(|a, b| a.audited_at.cmp(&b.audited_at));
            match latest {
                Some(r) => r.content_hash,
                None => anyhow::bail!("no audit record for {} `{id}`: pass --hash <sha256> or --path <dir>", kind.as_str()),
            }
        }
    };
    let record = ledger.trust(kind, id, &content_hash, "user");
    ledger.save().map_err(|e| anyhow::anyhow!("{e}"))?;
    if json {
        println!("{}", serde_json::to_value(&record)?);
    } else {
        println!("trusted {} `{id}` (content_hash={content_hash}, verdict=safe, user_override=true)", kind.as_str());
    }
    Ok(0)
}

#[allow(clippy::too_many_arguments)]
fn cmd_rescan(
    kind_raw: &str,
    id: &str,
    path: Option<&Path>,
    no_llm: bool,
    provider: Option<String>,
    model: Option<String>,
    base_url: Option<String>,
    json: bool,
) -> anyhow::Result<i32> {
    let kind = parse_kind(kind_raw)?;
    let id = id.trim().to_string();
    if id.is_empty() {
        anyhow::bail!("artifact id is required");
    }
    let artifact = match kind {
        AuditKind::Skill | AuditKind::Plugin => {
            let dir = path.ok_or_else(|| anyhow::anyhow!("`te audit rescan {kind_raw} {id}` requires --path <dir>"))?;
            crate::audit_gate::artifact_for_installed(kind, &id, None, dir).map_err(anyhow::Error::msg)?
        }
        AuditKind::Mcp => {
            let cfg_dir = tea_config::default_config_dir();
            let cfg = tea_config::mcp_config::load_user_mcp_config(&cfg_dir).map_err(anyhow::Error::msg)?;
            let entry = cfg
                .servers
                .into_iter()
                .find(|s| s.name.trim() == id)
                .ok_or_else(|| anyhow::anyhow!("MCP server `{id}` not found in {}", tea_config::user_mcp_config_path(&cfg_dir).display()))?;
            crate::audit_gate::mcp_artifact_for_entry(&entry)
        }
    };
    let (model_name, mut llm): (String, crate::audit_gate::AuditLlmFn) = if no_llm {
        ("no-llm".to_string(), Box::new(|_system: &str, _user: &str| Err("no audit model".to_string())))
    } else {
        let target = crate::audit_gate::resolve_audit_target(provider, model, base_url);
        let name = target.model.clone();
        (name, crate::audit_gate::llm_for_target(&target))
    };
    let (outcome, _ledger) = crate::audit_gate::rescan_artifact(&artifact, &model_name, llm.as_mut()).map_err(anyhow::Error::msg)?;
    let record = &outcome.record;
    if json {
        println!("{}", serde_json::to_value(record)?);
    } else {
        println!("verdict: {}", record.verdict.as_str());
        println!("summary: {}", record.summary);
        if let Some(failed) = &record.audit_failed {
            println!("audit_failed: {failed}");
        }
        if record.findings.is_empty() {
            println!("findings: none");
        } else {
            println!("findings: {}", record.findings.len());
            for f in &record.findings {
                println!("{}", format_finding(f));
            }
        }
    }
    Ok(0)
}

fn cmd_scan(path: &Path, kind_raw: &str, json: bool) -> anyhow::Result<i32> {
    let kind = parse_kind(kind_raw)?;
    let id = path.file_name().and_then(|n| n.to_str()).filter(|n| !n.is_empty()).unwrap_or("scan").to_string();
    let artifact = crate::audit_gate::artifact_for_installed(kind, &id, None, path).map_err(anyhow::Error::msg)?;
    let findings = tea_audit::scan_artifact(&artifact);
    let malicious = tea_audit::has_deterministic_malicious(&findings);
    if json {
        println!(
            "{}",
            serde_json::json!({
                "path": path.display().to_string(),
                "kind": kind.as_str(),
                "id": id,
                "content_hash": artifact.content_hash,
                "files": artifact.files.len(),
                "unread_binaries": &artifact.unread_binaries,
                "malicious": malicious,
                "findings": &findings,
            })
        );
    } else if findings.is_empty() {
        println!(
            "no findings in {} ({} text file(s), {} unread, hash {})",
            path.display(),
            artifact.files.len(),
            artifact.unread_binaries.len(),
            artifact.content_hash
        );
    } else {
        println!("{} finding(s) in {} ({}):", findings.len(), path.display(), if malicious { "malicious" } else { "suspicious" });
        for f in &findings {
            println!("{}", format_finding(f));
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Cmd;
    use clap::Parser;

    fn parse(args: &[&str]) -> AuditCli {
        let cli = crate::Cli::try_parse_from(args).expect("parse te audit");
        match cli.cmd {
            Cmd::Audit(a) => a,
            _ => panic!("expected audit command"),
        }
    }

    #[test]
    fn audit_scan_and_global_json_parse() {
        let a = parse(&["te", "audit", "scan", "--path", "some/dir", "--json"]);
        assert!(a.json);
        match a.cmd {
            AuditCmd::Scan { path, kind } => {
                assert_eq!(path, PathBuf::from("some/dir"));
                assert_eq!(kind, "skill", "default scan kind is skill");
            }
            _ => panic!("expected scan"),
        }
        let a = parse(&["te", "audit", "--json", "scan", "--path", "p", "--kind", "plugin"]);
        assert!(a.json);
        match a.cmd {
            AuditCmd::Scan { kind, .. } => assert_eq!(kind, "plugin"),
            _ => panic!("expected scan"),
        }
    }

    #[test]
    fn audit_trust_revoke_rescan_parse() {
        let a = parse(&["te", "audit", "trust", "skill", "foo", "--hash", "abc", "--json"]);
        assert!(a.json);
        match a.cmd {
            AuditCmd::Trust { kind, id, hash, path } => {
                assert_eq!(kind, "skill");
                assert_eq!(id, "foo");
                assert_eq!(hash.as_deref(), Some("abc"));
                assert!(path.is_none());
            }
            _ => panic!("expected trust"),
        }
        match parse(&["te", "audit", "revoke", "mcp", "docs"]).cmd {
            AuditCmd::Revoke { kind, id } => {
                assert_eq!(kind, "mcp");
                assert_eq!(id, "docs");
            }
            _ => panic!("expected revoke"),
        }
        match parse(&["te", "audit", "list", "--verdict", "malicious"]).cmd {
            AuditCmd::List { verdict } => assert_eq!(verdict.as_deref(), Some("malicious")),
            _ => panic!("expected list"),
        }
        match parse(&["te", "audit", "rescan", "mcp", "docs", "--no-llm"]).cmd {
            AuditCmd::Rescan { kind, id, path, no_llm, provider, model, base_url } => {
                assert_eq!(kind, "mcp");
                assert_eq!(id, "docs");
                assert!(path.is_none());
                assert!(no_llm);
                assert!(provider.is_none() && model.is_none() && base_url.is_none());
            }
            _ => panic!("expected rescan"),
        }
    }
}
