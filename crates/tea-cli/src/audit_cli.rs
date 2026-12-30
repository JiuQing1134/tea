//! `te audit ...` — CLI front-end for the opt-in `tea-audit` plugin.
//!
//! The audit engine (ledger operations, deterministic scan, model audit) is
//! NOT compiled into Tea: it lives in the standalone `plugins/tea-audit` crate,
//! is compiled on demand when the user installs the plugin and runs as the
//! `tea-audit-plugin` binary. This module only parses the CLI arguments and
//! forwards one `audit_cli` request to the plugin engine
//! (`tea_workspace::plugins::call_audit_plugin`), relaying its stdout/stderr
//! and exit code. Without an installed, compiled and enabled plugin the command
//! fails with a pointer to Settings → Plugins.

use clap::{Args, Subcommand};
use std::path::PathBuf;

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
    /// Show the audit ledger summary (path, record count, counts by verdict, plugin state)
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

fn cmd_payload(a: &AuditCli) -> anyhow::Result<serde_json::Value> {
    Ok(match &a.cmd {
        AuditCmd::Status => serde_json::json!({"name": "status"}),
        AuditCmd::List { verdict } => serde_json::json!({"name": "list", "verdict": verdict}),
        AuditCmd::Revoke { kind, id } => serde_json::json!({"name": "revoke", "kind": kind, "id": id}),
        AuditCmd::Trust { kind, id, hash, path } => serde_json::json!({
            "name": "trust",
            "kind": kind,
            "id": id,
            "hash": hash,
            "path": path.as_ref().map(|p| p.display().to_string()),
        }),
        AuditCmd::Rescan { kind, id, path, no_llm, provider, model, base_url } => {
            let mut cmd = serde_json::json!({
                "name": "rescan",
                "kind": kind,
                "id": id,
                "path": path.as_ref().map(|p| p.display().to_string()),
                "no_llm": no_llm,
                "provider": provider,
                "model": model,
                "base_url": base_url,
            });
            if kind.trim().eq_ignore_ascii_case("mcp") {
                // The plugin engine has no tea-config dependency: resolve the
                // configured MCP server here and pass its sanitized definition.
                let cfg_dir = tea_config::default_config_dir();
                let cfg = tea_config::mcp_config::load_user_mcp_config(&cfg_dir).map_err(anyhow::Error::msg)?;
                let id_trim = id.trim();
                let entry = cfg
                    .servers
                    .into_iter()
                    .find(|s| s.name.trim() == id_trim)
                    .ok_or_else(|| anyhow::anyhow!("MCP server `{id_trim}` not found in {}", tea_config::user_mcp_config_path(&cfg_dir).display()))?;
                cmd["mcp"] = crate::audit_gate::mcp_payload(&entry);
            }
            cmd
        }
        AuditCmd::Scan { path, kind } => serde_json::json!({"name": "scan", "path": path.display().to_string(), "kind": kind}),
    })
}

pub fn run(a: AuditCli) -> anyhow::Result<i32> {
    let cfg_dir = tea_config::default_config_dir();
    if !tea_workspace::plugins::audit_plugin_active(&cfg_dir) {
        anyhow::bail!(
            "the `tea-audit` plugin is not installed or enabled — install and enable it in Settings → Plugins (plugins/tea-audit); `te audit` runs the plugin engine"
        );
    }
    let cmd = cmd_payload(&a)?;
    let status = tea_workspace::plugins::audit_plugin_status(&cfg_dir);
    let plugin_state = if status.enabled && status.ready {
        "enabled"
    } else if status.installed {
        "disabled"
    } else {
        "not-installed"
    };
    let mut request = serde_json::json!({
        "op": "audit_cli",
        "json": a.json,
        "ledger": crate::audit_gate::audit_ledger_path().display().to_string(),
        "config_dir": cfg_dir.display().to_string(),
        "cmd": cmd,
        "plugin": {
            "name": status.name,
            "installed": status.installed,
            "enabled": status.enabled,
            "state": plugin_state,
        },
    });
    if let Ok(exe) = std::env::current_exe() {
        request["te_bin"] = serde_json::json!(exe.display().to_string());
    }
    let response = tea_workspace::plugins::call_audit_plugin(&cfg_dir, &request).map_err(anyhow::Error::msg)?;
    if let Some(out) = response.get("stdout").and_then(|v| v.as_str()) {
        print!("{out}");
    }
    if let Some(err) = response.get("stderr").and_then(|v| v.as_str()) {
        eprint!("{err}");
    }
    Ok(response.get("exit").and_then(|v| v.as_i64()).unwrap_or(0) as i32)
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
