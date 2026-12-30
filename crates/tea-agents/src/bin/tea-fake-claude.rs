//! Fake Claude Code CLI for Tea hub tests (`tea-fake-claude`).
//!
//! It mirrors the subset of the real CLI that the hub uses:
//! `agents --json [--all]`, `--bg [--resume <sid>] [--fork-session] [--model M]
//! [--permission-mode P] [--mcp-config=F] [--settings=F] [--plugin-dir=D]
//! [--strict-mcp-config] -- <prompt>`, `stop <short>`, `rm <short>`, `logs <short>`.
//! Session-scoped injection flags count as "flags" (like the real CLI, passing any
//! flag to `--resume` starts a copy); the `--mcp-config` / `--settings` file contents
//! are captured on the session record at launch so tests can assert what was injected.
//! State lives in `$TEA_FAKE_CLAUDE_DIR/state.json`; transcripts are written as
//! `$TEA_FAKE_CLAUDE_DIR/projects/<project>/<sessionId>.jsonl` so the real transcript
//! scanner in `claude.rs` parses them.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Rec {
    #[serde(default)]
    pid: u32,
    id: String,
    cwd: String,
    kind: String,
    #[serde(rename = "sessionId")]
    session_id: String,
    #[serde(default)]
    name: String,
    #[serde(rename = "startedAt", default)]
    started_at: i64,
    /// `working` | `stopped`
    #[serde(default = "default_state")]
    state: String,
    /// When the simulated turn finishes (epoch ms).
    #[serde(default)]
    busy_until_ms: u64,
    #[serde(default)]
    saved_opts: Vec<String>,
    /// Content of the `--mcp-config=<path>` file at launch (captured for assertions).
    #[serde(default)]
    mcp_config_json: Option<String>,
    /// Content of the `--settings=<path>` file at launch (captured for assertions).
    #[serde(default)]
    settings_json: Option<String>,
}

fn default_state() -> String {
    "working".into()
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct State {
    #[serde(default)]
    agents: Vec<Rec>,
    #[serde(default)]
    counter: u32,
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn now_secs() -> i64 {
    (now_ms() / 1000) as i64
}

fn fake_dir() -> PathBuf {
    std::env::var("TEA_FAKE_CLAUDE_DIR").map(PathBuf::from).unwrap_or_else(|_| std::env::temp_dir().join("tea-fake-claude"))
}

fn state_path(dir: &Path) -> PathBuf {
    dir.join("state.json")
}

fn load_state(dir: &Path) -> State {
    std::fs::read(state_path(dir)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save_state(dir: &Path, st: &State) {
    let _ = std::fs::create_dir_all(dir);
    if let Ok(bytes) = serde_json::to_vec_pretty(st) {
        let tmp = dir.join(format!(".state.{}.tmp", std::process::id()));
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::rename(&tmp, state_path(dir));
        }
    }
}

fn turn_ms() -> u64 {
    std::env::var("TEA_FAKE_CLAUDE_TURN_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(60)
}

fn reply_for(prompt: &str) -> String {
    let suffix = std::env::var("TEA_FAKE_CLAUDE_REPLY_SUFFIX").unwrap_or_default();
    format!("ack: {prompt}{suffix}")
}

fn sanitize_project(cwd: &str) -> String {
    cwd.replace('\\', "/").chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect::<String>().trim_matches('-').to_string()
}

fn transcript_path_for(dir: &Path, rec: &Rec) -> PathBuf {
    dir.join("projects").join(sanitize_project(&rec.cwd).chars().take(80).collect::<String>()).join(format!("{}.jsonl", rec.session_id))
}

fn find_transcript(dir: &Path, session_id: &str) -> Option<PathBuf> {
    let projects = dir.join("projects");
    let entries = std::fs::read_dir(&projects).ok()?;
    for e in entries.flatten() {
        let candidate = e.path().join(format!("{session_id}.jsonl"));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn append_line(path: &Path, value: &Value) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{}", value);
    }
}

fn append_turn(dir: &Path, rec: &Rec, prompt: &str, reply: &str) {
    let path = if transcript_path_for(dir, rec).is_file() {
        transcript_path_for(dir, rec)
    } else {
        find_transcript(dir, &rec.session_id).unwrap_or_else(|| transcript_path_for(dir, rec))
    };
    let ts = now_secs();
    let n = now_ms();
    append_line(
        &path,
        &json!({"type":"user","uuid":format!("u-{n}"),"timestamp":ts,"sessionId":rec.session_id,"cwd":rec.cwd,"message":{"role":"user","content":prompt}}),
    );
    append_line(
        &path,
        &json!({"type":"assistant","uuid":format!("a-{n}"),"timestamp":ts,"message":{"role":"assistant","content":[{"type":"text","text":reply}]}}),
    );
    if let Ok(tool_path) = std::env::var("TEA_FAKE_CLAUDE_TOOL_PATH") {
        if !tool_path.trim().is_empty() {
            append_line(
                &path,
                &json!({"type":"assistant","uuid":format!("t-{n}"),"timestamp":ts,"message":{"role":"assistant","content":[{"type":"tool_use","id":"toolu_fake","name":"Write","input":{"file_path":tool_path}}]}}),
            );
        }
    }
    append_line(&path, &json!({"type":"system","subtype":"turn_duration","durationMs":50,"timestamp":ts,"uuid":format!("s-{n}")}));
}

fn write_initial_transcript(dir: &Path, rec: &Rec) {
    let path = transcript_path_for(dir, rec);
    if path.is_file() {
        return;
    }
    let ts = now_secs();
    append_line(
        &path,
        &json!({"type":"user","uuid":format!("u0-{}", rec.id),"timestamp":ts,"sessionId":rec.session_id,"cwd":rec.cwd,"message":{"role":"user","content":rec.name}}),
    );
    append_line(
        &path,
        &json!({"type":"assistant","uuid":format!("a0-{}", rec.id),"timestamp":ts,"message":{"role":"assistant","content":[{"type":"text","text":format!("seeded ack: {}", rec.name)}]}}),
    );
    append_line(&path, &json!({"type":"system","subtype":"turn_duration","durationMs":10,"timestamp":ts}));
}

fn is_busy(rec: &Rec) -> bool {
    rec.state != "stopped" && now_ms() < rec.busy_until_ms
}

fn json_out(rec: &Rec) -> Value {
    if rec.kind == "interactive" {
        json!({"pid":rec.pid,"cwd":rec.cwd,"kind":rec.kind,"startedAt":rec.started_at,"sessionId":rec.session_id,"name":rec.name,"status": if is_busy(rec) { "busy" } else { "idle" }})
    } else if rec.state == "stopped" {
        json!({"pid":rec.pid,"id":rec.id,"cwd":rec.cwd,"kind":rec.kind,"startedAt":rec.started_at,"sessionId":rec.session_id,"name":rec.name,"state":"stopped"})
    } else {
        json!({"pid":rec.pid,"id":rec.id,"cwd":rec.cwd,"kind":rec.kind,"startedAt":rec.started_at,"sessionId":rec.session_id,"name":rec.name,"status": if is_busy(rec) { "busy" } else { "idle" },"state":"working"})
    }
}

fn new_rec(st: &mut State, cwd: &str, prompt: &str, opts: Vec<String>, mcp_config_json: Option<String>, settings_json: Option<String>) -> Rec {
    st.counter += 1;
    let short = format!("{:08x}", 0xabc00000u32.wrapping_add(st.counter));
    let session_id = format!("{short}-1111-4222-8333-{:012x}", st.counter);
    let rec = Rec {
        pid: 40_000 + st.counter,
        id: short,
        cwd: cwd.to_string(),
        kind: "background".into(),
        session_id,
        name: prompt.chars().take(80).collect(),
        started_at: now_ms() as i64,
        state: "working".into(),
        busy_until_ms: now_ms() + turn_ms(),
        saved_opts: opts,
        mcp_config_json,
        settings_json,
    };
    st.agents.push(rec.clone());
    rec
}

fn read_first(paths: &[String]) -> Option<String> {
    paths.last().and_then(|p| std::fs::read_to_string(p).ok())
}

fn find_existing(st: &State, dir: &Path, sid: &str) -> Option<(Option<usize>, Rec)> {
    if let Some(i) = st.agents.iter().position(|a| a.session_id == sid || a.id == sid || sid.starts_with(&format!("{}-", a.id)) || a.id.starts_with(sid)) {
        return Some((Some(i), st.agents[i].clone()));
    }
    if find_transcript(dir, sid).is_some() {
        return Some((
            None,
            Rec {
                pid: 0,
                id: sid.chars().take(8).collect(),
                cwd: std::env::current_dir().map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
                kind: "interactive".into(),
                session_id: sid.to_string(),
                name: String::new(),
                started_at: now_secs(),
                state: "stopped".into(),
                busy_until_ms: 0,
                saved_opts: vec![],
                mcp_config_json: None,
                settings_json: None,
            },
        ));
    }
    None
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Ok(path) = std::env::var("TEA_FAKE_CLAUDE_ENV_FILE") {
        let record = json!({
            "args": &args,
            "anthropic_base_url": std::env::var("ANTHROPIC_BASE_URL").ok(),
            "disable_autoupdater": std::env::var("DISABLE_AUTOUPDATER").ok(),
        });
        let _ = std::fs::write(path, serde_json::to_vec(&record).unwrap_or_default());
    }
    let dir = fake_dir();
    let _ = std::fs::create_dir_all(&dir);
    let mut st = load_state(&dir);
    for rec in &st.agents {
        if rec.kind == "interactive" && !rec.name.is_empty() {
            write_initial_transcript(&dir, rec);
        }
    }
    if args.is_empty() {
        eprintln!("tea-fake-claude: missing arguments");
        std::process::exit(2);
    }
    match args[0].as_str() {
        "agents" => {
            let all = args.iter().any(|a| a == "--all");
            let list: Vec<Value> = st.agents.iter().filter(|a| all || a.kind == "interactive" || a.state != "removed").map(json_out).collect();
            println!("{}", serde_json::to_string_pretty(&list).unwrap());
        }
        "stop" => {
            let Some(id) = args.get(1) else {
                eprintln!("stop: missing id");
                std::process::exit(2)
            };
            if let Some(a) = st.agents.iter_mut().find(|a| &a.id == id || &a.session_id == id || a.session_id.starts_with(id.as_str())) {
                a.state = "stopped".into();
                a.busy_until_ms = 0;
                let stopped_id = a.id.clone();
                save_state(&dir, &st);
                println!("stopped {stopped_id}");
            } else {
                eprintln!("No session matching '{id}'");
                std::process::exit(1);
            }
        }
        "rm" => {
            let Some(id) = args.get(1) else {
                eprintln!("rm: missing id");
                std::process::exit(2)
            };
            let before = st.agents.len();
            st.agents.retain(|a| !(&a.id == id || &a.session_id == id || a.session_id.starts_with(id.as_str())));
            if st.agents.len() == before {
                eprintln!("No session matching '{id}'");
                std::process::exit(1);
            }
            save_state(&dir, &st);
            println!("removed {id}");
        }
        "logs" => {
            let Some(id) = args.get(1) else {
                eprintln!("logs: missing id");
                std::process::exit(2)
            };
            match st.agents.iter().find(|a| &a.id == id || &a.session_id == id || a.session_id.starts_with(id.as_str())) {
                Some(a) => println!("fake logs for {}\n{}", a.id, a.name),
                None => {
                    eprintln!("No session matching '{id}'");
                    std::process::exit(1);
                }
            }
        }
        "--bg" | "-p" | "--print" => {
            let mut resume: Option<String> = None;
            let mut fork = false;
            let mut opts: Vec<String> = Vec::new();
            let mut mcp_paths: Vec<String> = Vec::new();
            let mut settings_paths: Vec<String> = Vec::new();
            let mut prompt = String::new();
            let mut i = 0;
            while i < args.len() {
                match args[i].as_str() {
                    "--bg" => {}
                    "--resume" | "-r" => {
                        i += 1;
                        resume = args.get(i).cloned();
                    }
                    "--fork-session" => {
                        fork = true;
                        opts.push("--fork-session".into());
                    }
                    "--model" | "--permission-mode" => {
                        opts.push(args[i].clone());
                        i += 1;
                        if let Some(v) = args.get(i) {
                            opts.push(v.clone());
                        }
                    }
                    "--mcp-config" | "--settings" | "--plugin-dir" => {
                        let flag = args[i].clone();
                        i += 1;
                        if let Some(v) = args.get(i) {
                            // Normalize to the single-token form (`--flag=value`).
                            opts.push(format!("{flag}={v}"));
                            match flag.as_str() {
                                "--mcp-config" => mcp_paths.push(v.clone()),
                                "--settings" => settings_paths.push(v.clone()),
                                _ => {}
                            }
                        }
                    }
                    "--strict-mcp-config" => opts.push("--strict-mcp-config".into()),
                    "--" => {
                        prompt = args[i + 1..].join(" ");
                        break;
                    }
                    other if other.starts_with("--resume=") => resume = other.strip_prefix("--resume=").map(str::to_string),
                    other if other.starts_with("--mcp-config=") => {
                        opts.push(other.to_string());
                        if let Some(v) = other.strip_prefix("--mcp-config=") {
                            mcp_paths.push(v.to_string());
                        }
                    }
                    other if other.starts_with("--settings=") => {
                        opts.push(other.to_string());
                        if let Some(v) = other.strip_prefix("--settings=") {
                            settings_paths.push(v.to_string());
                        }
                    }
                    other if other.starts_with("--plugin-dir=") => opts.push(other.to_string()),
                    other => {
                        // Bare positional prompt (or unknown flag): treat the rest as prompt.
                        let _ = other;
                        prompt = args[i..].join(" ");
                        break;
                    }
                }
                i += 1;
            }
            if prompt.trim().is_empty() {
                eprintln!("tea-fake-claude: empty prompt");
                std::process::exit(2);
            }
            let cwd = std::env::current_dir().map(|p| p.to_string_lossy().to_string()).unwrap_or_else(|_| dir.to_string_lossy().to_string());
            // Capture the injected files while they exist (temp dirs are removed after the session).
            let mcp_json = read_first(&mcp_paths);
            let settings_json = read_first(&settings_paths);
            match resume {
                None => {
                    let rec = new_rec(&mut st, &cwd, &prompt, opts, mcp_json, settings_json);
                    save_state(&dir, &st);
                    append_turn(&dir, &rec, &prompt, &reply_for(&prompt));
                    println!("Starting background service…");
                    println!("backgrounded · {}\n  claude agents             list sessions\n  claude stop {}      stop this session", rec.id, rec.id);
                }
                Some(sid) => {
                    let found = find_existing(&st, &dir, &sid);
                    let Some((idx, mut old)) = found else {
                        eprintln!("No conversation found with session ID: {sid}");
                        std::process::exit(1);
                    };
                    let running_bg = old.kind == "background" && old.state != "stopped";
                    let interactive_running = old.kind == "interactive" && old.state != "stopped";
                    let copy = fork || !opts.is_empty() || old.kind == "background" && (running_bg || idx.is_none()) || interactive_running && idx.is_some();
                    if copy {
                        let newrec = new_rec(&mut st, &cwd, &prompt, opts, mcp_json, settings_json);
                        // Copy the previous transcript into the new session.
                        if let Some(src) = find_transcript(&dir, &old.session_id) {
                            if let Ok(body) = std::fs::read(&src) {
                                let dest = transcript_path_for(&dir, &newrec);
                                if let Some(parent) = dest.parent() {
                                    let _ = std::fs::create_dir_all(parent);
                                }
                                let _ = std::fs::write(&dest, body);
                            }
                        }
                        save_state(&dir, &st);
                        append_turn(&dir, &newrec, &prompt, &reply_for(&prompt));
                        if fork || !newrec.saved_opts.is_empty() {
                            println!(
                                "note: background session {} keeps its own saved options, so the flags you passed started a copy as {}.",
                                old.id, newrec.id
                            );
                        } else {
                            println!("note: session {} is already running in the background, so this started a copy as {}.", old.id, newrec.id);
                        }
                        println!("backgrounded · {}", newrec.id);
                    } else {
                        // Wake the same stopped background session (no flags).
                        old.state = "working".into();
                        old.busy_until_ms = now_ms() + turn_ms();
                        old.name = prompt.chars().take(80).collect();
                        if let Some(i) = idx {
                            st.agents[i] = old.clone();
                        } else {
                            st.agents.push(old.clone());
                        }
                        save_state(&dir, &st);
                        append_turn(&dir, &old, &prompt, &reply_for(&prompt));
                        println!("note: woke session {} with its saved options.", old.id);
                        println!("backgrounded · {}", old.id);
                    }
                }
            }
        }
        other => {
            eprintln!("tea-fake-claude: unsupported argument '{other}'");
            std::process::exit(2);
        }
    }
}
