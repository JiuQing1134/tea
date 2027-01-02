//! `te agents merge --all`.

use super::{checks_for, hub, print_warnings, wait_for_idle};
use anyhow::anyhow;
use serde_json::json;
use tea_agents::merge_all::{MergePlan, MergeReport, MergeResult};
use tea_agents::types::Provider;
use tea_agents::worktree;

pub fn run(checks: Vec<String>, no_detect: bool, timeout_secs: u64, hand_back: bool, json: bool) -> anyhow::Result<i32> {
    let here = std::env::current_dir()?;
    let repo = worktree::repo_root(&here).ok_or_else(|| anyhow!("{} is not in a git repository", here.display()))?;
    let mut hub = hub();
    let snap = hub.refresh();
    let plan = hub.merge_plan(&repo);
    if !json {
        print_warnings(&snap);
        print_plan(&plan);
    }
    let mut reports = Vec::new();
    if !plan.agents.is_empty() {
        let checks = checks_for(&plan.repo, checks, no_detect, json)?;
        let mut on_result = |report: &MergeReport| {
            if !json {
                print_report(report);
            }
        };
        reports = hub.merge_all(&plan, &checks, timeout_secs, hand_back, &mut on_result).map_err(|e| anyhow!(e))?;
    }

    // The turns of these agents end together with this command.
    for report in &reports {
        if let MergeResult::Conflict { sent: Some(sent), .. } = &report.result {
            if matches!(sent.provider, Provider::Codex | Provider::Acp) {
                if !json {
                    println!("Waiting for {} to resolve its conflicts…", sent.key);
                }
                let snap = wait_for_idle(&mut hub, &sent.key, timeout_secs.max(1), false);
                let busy = snap.agents.iter().any(|agent| agent.key == sent.key && agent.status.is_occupied());
                if busy {
                    eprintln!("warning: {} did not finish; see `te agents show {}`", sent.key, sent.key);
                }
            }
        }
    }

    let open = reports.iter().filter(|report| report.result.is_open()).count();
    if json {
        println!("{}", serde_json::to_string_pretty(&json!({"ok": open == 0, "plan": plan, "results": reports}))?);
    } else if !reports.is_empty() {
        let merged = reports.iter().filter(|report| matches!(report.result, MergeResult::Merged { .. })).count();
        println!("\n{merged} merged, {open} not merged, {} skipped.", plan.skipped.len());
        if open > 0 {
            println!("Run `te agents merge --all` again once the agents above are done.");
        }
        if merged > 0 {
            println!("The worktrees are kept; remove one with `te agents cleanup <key>`.");
        }
    }
    Ok(i32::from(open > 0))
}

fn print_plan(plan: &MergePlan) {
    for skipped in &plan.skipped {
        print_report(skipped);
    }
    if plan.agents.is_empty() {
        println!("No agent has work to merge into {}.", plan.repo);
        return;
    }
    println!("Merging into {}, in this order:", plan.repo);
    for (n, agent) in plan.agents.iter().enumerate() {
        println!("  {}. {agent}", n + 1);
    }
    if !plan.overlaps.is_empty() {
        println!("Changed by more than one agent (may conflict):");
        for overlap in &plan.overlaps {
            println!("  {}: {}", overlap.path, overlap.agents.join(", "));
        }
    }
}

fn print_report(report: &MergeReport) {
    let agent = &report.agent;
    match &report.result {
        MergeResult::Merged { .. } => println!("✓ {agent}: merged"),
        MergeResult::Skipped { reason } => println!("- {agent}: skipped, {reason}"),
        MergeResult::Failed { error } => println!("✗ {agent}: not merged. {error}"),
        MergeResult::Conflict { files, in_worktree, sent, error } => {
            println!("✗ {agent}: not merged, conflicts in {}", files.join(", "));
            match sent {
                Some(sent) if sent.key != *agent => println!("  Asked the agent to resolve them. It goes on as {}.", sent.key),
                Some(_) => println!("  Asked the agent to resolve them."),
                None if *in_worktree => {
                    if let Some(error) = error {
                        println!("  The agent could not be asked: {error}");
                    }
                    println!("  The conflicts are marked in its worktree. Resolve them there and stage the files with `git add`,");
                    println!("  or undo this with `te agents sync {agent} --abort`.");
                }
                None => println!("  To get the conflicts into its worktree, run `te agents sync {agent}`."),
            }
        }
    }
}
