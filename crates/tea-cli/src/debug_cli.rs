//! `te debug <program>` — headless one-shot DAP debugging.
//!
//! Spawns a debug adapter (inferred: `.py` → `python -m debugpy.adapter`,
//! `.rs/.c/.cpp/...` → `lldb-dap`; override with `--adapter` or
//! `TEA_DAP_ADAPTER`), launches the program, stops on entry or at the
//! first breakpoint, prints the stop location + locals (+ optional `--eval`
//! results), then disconnects. Wired from `main.rs` by the parent.

use clap::Args;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Args)]
pub struct DebugCli {
    /// Program to debug (e.g. script.py or a compiled binary)
    pub program: String,
    /// Breakpoint as PATH:LINE[,COND] (repeatable; relative paths resolve
    /// against --cwd). COND is a conditional-breakpoint expression, `hit=N`
    /// for a hit-count condition, or `log=MSG` for a logpoint.
    #[arg(long = "break", value_name = "PATH:LINE[,COND]")]
    pub breakpoints: Vec<String>,
    /// Stop at program entry before running
    #[arg(long)]
    pub stop_on_entry: bool,
    /// Evaluate an expression at the first stop (repeatable)
    #[arg(long = "eval", value_name = "EXPR")]
    pub evals: Vec<String>,
    /// Arguments passed to the debuggee (repeatable)
    #[arg(long = "args")]
    pub program_args: Vec<String>,
    /// Debug adapter command line (e.g. "python -m debugpy.adapter"); default: inferred from
    /// the program extension or TEA_DAP_ADAPTER
    #[arg(long)]
    pub adapter: Option<String>,
    /// Working directory for the debuggee (default: current directory)
    #[arg(long)]
    pub cwd: Option<PathBuf>,
    /// Print the result as JSON
    #[arg(long)]
    pub json: bool,
    /// Seconds to wait for the first stop/exit
    #[arg(long, default_value_t = 30)]
    pub timeout_secs: u64,
}

fn parse_breakpoint(spec: &str, base: &Path) -> Result<(PathBuf, tea_dap::BreakpointSpec), String> {
    // `PATH:LINE[,COND]` — the comma separates optional breakpoint features;
    // the line number is split on the last ':' inside the location part so
    // Windows drive letters (`C:/x/y.py:3`) keep working.
    let (loc, extras) = match spec.split_once(',') {
        Some((l, e)) => (l, Some(e.trim()).filter(|e| !e.is_empty())),
        None => (spec, None),
    };
    let (path, line) = loc.rsplit_once(':').ok_or_else(|| format!("invalid breakpoint `{spec}` (expected PATH:LINE)"))?;
    let line: u32 = line.trim().parse().map_err(|_| format!("invalid line in breakpoint `{spec}` (expected a positive integer)"))?;
    if line == 0 {
        return Err(format!("invalid line 0 in breakpoint `{spec}`"));
    }
    let p = PathBuf::from(path);
    // A Windows drive/UNC path is already absolute even when this CLI runs on Linux/macOS.
    let p = if p.is_absolute() || crate::ab::is_abs_path_any_platform(path) { p } else { base.join(p) };
    let mut bp = tea_dap::BreakpointSpec::line(line);
    if let Some(extra) = extras {
        if let Some(hit) = extra.strip_prefix("hit=") {
            let hit = hit.trim();
            if hit.is_empty() {
                return Err(format!("empty hit condition in breakpoint `{spec}`"));
            }
            bp.hit_condition = Some(hit.to_string());
        } else if let Some(msg) = extra.strip_prefix("log=") {
            let msg = msg.trim();
            if msg.is_empty() {
                return Err(format!("empty log message in breakpoint `{spec}`"));
            }
            bp.log_message = Some(msg.to_string());
        } else {
            bp.condition = Some(extra.to_string());
        }
    }
    Ok((p, bp))
}

pub async fn run(a: DebugCli) -> anyhow::Result<i32> {
    let cwd = match &a.cwd {
        Some(c) => c.clone(),
        None => std::env::current_dir()?,
    };
    let program = {
        let p = PathBuf::from(&a.program);
        if p.is_absolute() || crate::ab::is_abs_path_any_platform(&a.program) {
            p
        } else {
            cwd.join(p)
        }
    };
    if !program.is_file() {
        eprintln!("debug error: program not found: {}", program.display());
        return Ok(1);
    }
    let mut breakpoints: Vec<(PathBuf, tea_dap::BreakpointSpec)> = Vec::new();
    for spec in &a.breakpoints {
        match parse_breakpoint(spec, &cwd) {
            Ok(bp) => breakpoints.push(bp),
            Err(e) => {
                eprintln!("debug error: {e}");
                return Ok(1);
            }
        }
    }
    let timeout = Duration::from_secs(a.timeout_secs.max(1));
    let summary =
        match tea_dap::debug_program_specs(&program, &a.program_args, &breakpoints, a.stop_on_entry, a.adapter.as_deref(), Some(&cwd), &a.evals, timeout).await
        {
            Ok(s) => s,
            Err(e) => {
                eprintln!("debug error: {e}");
                return Ok(1);
            }
        };
    if a.json {
        println!("{}", serde_json::to_string_pretty(&summary)?);
    } else {
        let adapter = summary["adapter"].as_str().unwrap_or("?");
        let verified = summary["breakpoints_verified"].as_u64().unwrap_or(0);
        let total = summary["breakpoints_total"].as_u64().unwrap_or(0);
        println!("adapter: {adapter} · breakpoints verified {verified}/{total}");
        match summary.get("stopped") {
            Some(stop) if !stop.is_null() => {
                let frame = &stop["frame"];
                println!(
                    "stopped ({}): {}:{}:{} in {} (thread {})",
                    stop["reason"].as_str().unwrap_or("stopped"),
                    frame["path"].as_str().unwrap_or("?"),
                    frame["line"].as_i64().unwrap_or(0),
                    frame["column"].as_i64().unwrap_or(0),
                    frame["name"].as_str().unwrap_or("?"),
                    stop["thread_id"].as_i64().unwrap_or(0),
                );
                if let Some(desc) = stop["description"].as_str().filter(|d| !d.is_empty()) {
                    println!("  description: {desc}");
                }
                if let Some(text) = stop["text"].as_str().filter(|t| !t.is_empty()) {
                    println!("  text: {text}");
                }
                let locals = stop["locals"].as_array().cloned().unwrap_or_default();
                if locals.is_empty() {
                    println!("locals: (none)");
                } else {
                    let items: Vec<String> = locals
                        .iter()
                        .map(|v| {
                            let n = v["name"].as_str().unwrap_or("");
                            let val = v["value"].as_str().unwrap_or("");
                            let ty = v["type"].as_str().unwrap_or("");
                            if ty.is_empty() {
                                format!("{n}={val}")
                            } else {
                                format!("{n}={val} ({ty})")
                            }
                        })
                        .collect();
                    println!("locals: {}", items.join(", "));
                }
                if let Some(evals) = stop["evals"].as_array() {
                    for e in evals {
                        let expr = e["expr"].as_str().unwrap_or("");
                        match e.get("result").and_then(|r| r.as_str()) {
                            Some(r) => println!("eval: {expr} = {r}"),
                            None => println!("eval: {expr} ! {}", e["error"].as_str().unwrap_or("error")),
                        }
                    }
                }
            }
            _ => {
                let detail = summary.pointer("/exited/detail").and_then(|d| d.as_str()).unwrap_or("program exited before stopping");
                println!("{detail}");
            }
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn parses_breakpoint_specs() {
        let base = Path::new("/work");
        let (p, bp) = parse_breakpoint("src/app.py:12", base).unwrap();
        assert_eq!(p, PathBuf::from("/work").join("src/app.py"));
        assert_eq!(bp.line, 12);
        assert!(bp.condition.is_none() && bp.hit_condition.is_none() && bp.log_message.is_none());
        let (p, bp) = parse_breakpoint("C:/x/y.py:3", base).unwrap();
        assert_eq!(p, PathBuf::from("C:/x/y.py"));
        assert_eq!(bp.line, 3);
        // Windows drive/UNC paths stay absolute regardless of the host OS.
        let (p, bp) = parse_breakpoint("D:\\proj\\app.py:5", base).unwrap();
        assert_eq!(p, PathBuf::from("D:\\proj\\app.py"));
        assert_eq!(bp.line, 5);
        let (p, _) = parse_breakpoint(r"\\server\share\app.py:2", base).unwrap();
        assert_eq!(p, PathBuf::from(r"\\server\share\app.py"));
        // Conditional breakpoint, hit-count condition and logpoint.
        let (_, bp) = parse_breakpoint("src/app.py:12,i > 3 && ok", base).unwrap();
        assert_eq!(bp.line, 12);
        assert_eq!(bp.condition.as_deref(), Some("i > 3 && ok"));
        let (p, bp) = parse_breakpoint("C:/x/y.py:7,hit=>= 5", base).unwrap();
        assert_eq!(p, PathBuf::from("C:/x/y.py"));
        assert_eq!(bp.hit_condition.as_deref(), Some(">= 5"));
        let (_, bp) = parse_breakpoint("a.py:9,log=x={x}", base).unwrap();
        assert_eq!(bp.log_message.as_deref(), Some("x={x}"));
        assert!(parse_breakpoint("no-colon", base).is_err());
        assert!(parse_breakpoint("a.py:zero", base).is_err());
        assert!(parse_breakpoint("a.py:0", base).is_err());
        assert!(parse_breakpoint("a.py:0,i>1", base).is_err());
        assert!(parse_breakpoint("a.py:3,hit=", base).is_err());
    }
}

#[cfg(test)]
#[path = "debug_cli_props.rs"]
mod props;
