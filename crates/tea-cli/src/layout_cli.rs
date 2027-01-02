//! `te layout show|check|clean` — inspect and maintain the workspace layout
//! convention (naming + storage rules enforced for agent-created files).

use clap::{Args, Subcommand};
use std::path::PathBuf;

#[derive(Args)]
pub struct LayoutCli {
    #[command(subcommand)]
    pub cmd: LayoutCmd,
    /// Workspace directory (default: current directory)
    #[arg(long, global = true)]
    pub cwd: Option<PathBuf>,
}

#[derive(Subcommand)]
pub enum LayoutCmd {
    /// Show the effective layout convention (profile, directories, allow lists, system-prompt section)
    Show {
        /// Print JSON
        #[arg(long)]
        json: bool,
    },
    /// Audit the workspace for files/directories that break the convention (read-only)
    Check {
        /// Print JSON
        #[arg(long)]
        json: bool,
    },
    /// Remove agent scratch files and/or agent-created files (dry-run unless --yes)
    Clean {
        /// Remove the scratch directory contents (`.tea/scratch`)
        #[arg(long)]
        scratch: bool,
        /// Remove agent-created files whose content is unchanged (from `.tea/agent-files.jsonl`)
        #[arg(long)]
        agent_files: bool,
        /// Apply the removal (without this flag it is a dry run)
        #[arg(long)]
        yes: bool,
        /// Print JSON
        #[arg(long)]
        json: bool,
    },
}

fn resolve_cwd(cwd: Option<PathBuf>) -> anyhow::Result<PathBuf> {
    let cwd = match cwd {
        Some(c) => c,
        None => std::env::current_dir()?,
    };
    Ok(cwd.canonicalize().unwrap_or(cwd))
}

/// Display form without the Windows `\\?\` verbatim prefix.
fn display_path(p: &std::path::Path) -> String {
    let s = p.display().to_string();
    s.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(s)
}

/// The rules for new files in `cwd`. Says so if what the user has set has no effect.
pub(crate) fn rules(cwd: &std::path::Path) -> tea_layout::LayoutRules {
    let rules = tea_layout::resolve_for(cwd);
    if let Some(problem) = &rules.problem {
        eprintln!("config warning: {problem}");
    }
    rules
}

pub fn run(a: LayoutCli) -> anyhow::Result<i32> {
    let cwd = resolve_cwd(a.cwd)?;
    let rules = rules(&cwd);
    match a.cmd {
        LayoutCmd::Show { json } => {
            if json {
                let value = serde_json::json!({
                    "cwd": display_path(&cwd),
                    "mode": rules.mode.as_str(),
                    "profiles": rules.profiles.iter().map(|p| p.label()).collect::<Vec<_>>(),
                    "configured": rules.configured,
                    "lenient": rules.lenient(),
                    "scratch_dir": rules.scratch_dir,
                    "dirs": {
                        "src": rules.dirs.src,
                        "tests": rules.dirs.tests,
                        "docs": rules.dirs.docs,
                        "scripts": rules.dirs.scripts,
                        "examples": rules.dirs.examples,
                        "benches": rules.dirs.benches,
                        "fixtures": rules.dirs.fixtures,
                        "assets": rules.dirs.assets,
                        "config": rules.dirs.config,
                        "data": rules.dirs.data,
                    },
                    "allow_root_files": rules.allow_root_files,
                    "allow_root_dirs": rules.allow_root_dirs,
                    "ignore": rules.ignore,
                    "problem": rules.problem,
                    "prompt": tea_layout::render_prompt(&rules, rules.mode),
                });
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                println!("Workspace: {}", display_path(&cwd));
                print!("{}", rules.summarize());
                let section = tea_layout::render_prompt(&rules, rules.mode);
                if !section.is_empty() {
                    println!("--- system prompt section (mode: {}) ---\n{section}", rules.mode.as_str());
                }
            }
            Ok(0)
        }
        LayoutCmd::Check { json } => {
            let findings = tea_layout::audit_workspace(&rules);
            if json {
                let arr: Vec<serde_json::Value> =
                    findings.iter().map(|f| serde_json::json!({"path": f.path, "rule": f.rule, "message": f.message, "suggestion": f.suggestion})).collect();
                let value = serde_json::json!({
                    "cwd": display_path(&cwd),
                    "mode": rules.mode.as_str(),
                    "findings": arr,
                });
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else if findings.is_empty() {
                println!("layout check: OK — no convention violations in {}", display_path(&cwd));
            } else {
                println!("layout check: {} finding(s) in {}", findings.len(), display_path(&cwd));
                for f in &findings {
                    match &f.suggestion {
                        Some(s) => println!("  {}  [{}] {} (suggested: {})", f.path, f.rule, f.message, s),
                        None => println!("  {}  [{}] {}", f.path, f.rule, f.message),
                    }
                }
            }
            Ok(if findings.is_empty() { 0 } else { 1 })
        }
        LayoutCmd::Clean { scratch, agent_files, yes, json } => {
            let both = !scratch && !agent_files;
            let scratch_out = if scratch || both { Some(tea_layout::clean_scratch(&cwd, &rules.scratch_dir, yes)) } else { None };
            let agent_out = if agent_files || both { Some(tea_layout::clean_agent_files(&cwd, yes)) } else { None };
            if json {
                let value = serde_json::json!({
                    "cwd": display_path(&cwd),
                    "dry_run": !yes,
                    "scratch": scratch_out.as_ref().map(|o| serde_json::json!({"removed": o.removed, "skipped": o.skipped})),
                    "agent_files": agent_out.as_ref().map(|o| serde_json::json!({"removed": o.removed, "skipped": o.skipped})),
                });
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                let verb = if yes { "removed" } else { "would remove (dry run — pass --yes to apply)" };
                if let Some(o) = &scratch_out {
                    if o.removed.is_empty() {
                        println!("scratch: nothing to remove under {}", rules.scratch_dir);
                    } else {
                        println!("scratch: {verb} {} file(s) under {}", o.removed.len(), rules.scratch_dir);
                        for p in &o.removed {
                            println!("  {p}");
                        }
                    }
                    for s in &o.skipped {
                        println!("  skipped {s}");
                    }
                }
                if let Some(o) = &agent_out {
                    if o.removed.is_empty() && o.skipped.is_empty() {
                        println!("agent-files: nothing recorded");
                    } else {
                        if !o.removed.is_empty() {
                            println!("agent-files: {verb} {} file(s)", o.removed.len());
                            for p in &o.removed {
                                println!("  {p}");
                            }
                        }
                        for s in &o.skipped {
                            println!("  skipped {s}");
                        }
                    }
                }
            }
            Ok(0)
        }
    }
}
