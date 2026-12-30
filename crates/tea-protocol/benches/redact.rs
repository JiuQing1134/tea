//! Zero-dependency micro-benchmark for the secret redaction engine.
//! Run: cargo bench --offline -p tea-protocol --bench redact
//! CI runs `cargo test --workspace --all-targets`, which also builds & executes
//! harness=false benches in the debug/test profile — the guard below makes that
//! a no-op.

use std::hint::black_box;
use std::time::{Duration, Instant};

fn truncate_to(mut s: String, target: usize) -> String {
    let mut end = target.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
    s
}

fn median(samples: &mut [Duration]) -> Duration {
    samples.sort_unstable();
    samples[samples.len() / 2]
}

/// Time one call per sample (large inputs).
fn bench_single(name: &str, iters: usize, mut f: impl FnMut()) {
    for _ in 0..2 {
        f();
    }
    let mut samples = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t = Instant::now();
        f();
        samples.push(t.elapsed());
    }
    let med = median(&mut samples);
    println!("{name:44} median={med:>12?}  n={iters}");
}

/// Time a batch of `batch` calls per sample (small inputs).
fn bench_batch(name: &str, batch: usize, iters: usize, mut f: impl FnMut()) {
    for _ in 0..2 {
        f();
    }
    let mut samples = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t = Instant::now();
        for _ in 0..batch {
            f();
        }
        samples.push(t.elapsed() / batch as u32);
    }
    let med = median(&mut samples);
    let ns = med.as_nanos();
    let us = med.as_secs_f64() * 1e6;
    println!("{name:44} median={med:>12?} ({ns} ns / {us:.2} us)  batch={batch} n={iters}");
}

/// Deterministic code-like document (roughly `target` bytes) with realistic
/// benign code expressions plus a handful of planted fake secrets.
fn code_doc(target: usize) -> String {
    let block = "\
pub struct TokenConfig {\n\
    pub token: String,\n\
    pub api_key: String,\n\
}\n\
\n\
impl TokenConfig {\n\
    pub fn load(self: &Self, cfg: &Config) -> Result<TokenConfig, Error> {\n\
        // Keep source expressions intact: token: self.token.clone(), password: bcrypt\n\
        let token = self.token.clone();\n\
        let password = cfg.password.clone();\n\
        let api_key = config.api_key;\n\
        let secret_key = \"development\";\n\
        let hint = \"token: configuration\";\n\
        let path = \"/var/run/tea/token.sock\";\n\
        let hashed = format!(\"{token}:{password}:{api_key}:{secret_key}:{hint}:{path}\");\n\
        if hashed.contains(\"token\") && hashed.len() > 12 {\n\
            log::debug!(\"loaded credentials for task-management job: disk-usage={}\", hashed.len());\n\
        }\n\
        Ok(TokenConfig { token, api_key })\n\
    }\n\
}\n\
\n\
fn retry_policy(attempt: u32, cfg: &RetryConfig) -> Duration {\n\
    let base = cfg.base_ms.max(50);\n\
    Duration::from_millis(base.saturating_mul(1u64 << attempt.min(6)))\n\
}\n\
\n";
    let mut out = String::with_capacity(target + block.len() + 256);
    let mut i = 0usize;
    while out.len() < target {
        // Plant one fake credential every ~40 blocks so the redactor's rewrite
        // path (copy + allocate) is exercised, not just the no-match path.
        if i % 40 == 20 {
            out.push_str("const OPENAI_API_KEY: &str = \"sk-proj-abcdef0123456789ABCDEFGH\";\n");
        }
        if i % 40 == 35 {
            out.push_str("let password: &str = \"hunter2!x9\";\n");
        }
        out.push_str(block);
        i += 1;
    }
    truncate_to(out, target)
}

/// Deterministic prose-like document (roughly `target` bytes) with a planted
/// Bearer credential.
fn prose_doc(target: usize) -> String {
    let para = "The quick brown fox jumps over the lazy dog while the release manager reads the \
                deployment notes for the staging cluster and confirms that every service reports \
                a healthy status after the rolling restart completes without errors or warnings. \
                Build artifacts are copied to the shared output folder and the verification \
                suite runs against the freshly generated binary on each platform.\n\n";
    let mut out = String::with_capacity(target + para.len() + 128);
    let mut i = 0usize;
    while out.len() < target {
        if i % 20 == 7 {
            out.push_str("Authorization: Bearer abcdef1234567890ABCDEFxyz\n\n");
        }
        out.push_str(para);
        i += 1;
    }
    truncate_to(out, target)
}

/// Deterministic ~4 MiB build-log document (LF), with a few planted secrets.
fn build_log_doc(target: usize) -> String {
    let line = "   Compiling tea-workspace v0.1.0 (D:/work/tea/crates/tea-workspace)\n";
    let warn = "warning: unused variable `config_value` in function `handle_request` [warn(unused)]\n";
    let mut out = String::with_capacity(target + 256);
    let mut i = 0usize;
    while out.len() < target {
        if i % 8000 == 4000 {
            out.push_str("  GITHUB_TOKEN=ghp_1234567890abcdefXYZ0123456789abcdef\n");
        } else if i.is_multiple_of(3) {
            out.push_str(warn);
        } else {
            out.push_str(line);
        }
        i += 1;
    }
    truncate_to(out, target)
}

fn main() {
    if cfg!(debug_assertions) {
        // `cargo test --all-targets` (test profile) lands here; `cargo bench` does not.
        return;
    }
    // One fixed fake credential env var so the env-value pass is deterministic
    // across machines (a real dev box usually has provider keys in its env).
    std::env::set_var("TEA_BENCH_REDACT_API_KEY", "Zx9Qw8Er7Ty6Ui5Op4As3Df2");

    let abc = String::from("abc");
    let short60 = String::from("user=alice request_id=7f3a9c2e path=/api/v1/items status=200 ok");
    let prose = prose_doc(20_000);
    let code = code_doc(22_000);
    let big = build_log_doc(4 * 1024 * 1024);
    assert_eq!(abc.len(), 3);
    assert!((60..=64).contains(&short60.len()), "{}", short60.len());
    assert!((19_900..=20_100).contains(&prose.len()), "{}", prose.len());
    assert!((21_900..=22_100).contains(&code.len()), "{}", code.len());
    assert_eq!(big.len(), 4 * 1024 * 1024);

    let preview = prose_doc(6_000);
    let event = serde_json::json!({
        "call_id": "call_17",
        "tool": "shell",
        "status": "ok",
        "command": "cargo test --workspace",
        "preview": preview,
        "stderr_head": "warning: unused variable `config_value`",
        "session_id": "ses_0123456789abcdef",
    });
    // Sanity: each corpus has at least one redaction to exercise the rewrite path.
    let redacted_preview = tea_protocol::redact_secrets(&preview);
    assert_ne!(redacted_preview, preview, "prose corpus must contain a secret");
    assert_ne!(tea_protocol::redact_secrets(&code), code, "code corpus must contain a secret");
    assert_ne!(tea_protocol::redact_secrets(&big), big, "log corpus must contain a secret");

    println!("-- redaction (corpus sizes: abc=3B short60=60B prose={}B code={}B event_preview={}B big={}B)", prose.len(), code.len(), preview.len(), big.len());
    bench_batch("redact_secrets short \"abc\" (3 B)", 2000, 9, || {
        black_box(tea_protocol::redact_secrets(black_box(&abc)));
    });
    bench_batch("redact_secrets short 60 B", 2000, 9, || {
        black_box(tea_protocol::redact_secrets(black_box(&short60)));
    });
    bench_batch("redact_secrets prose 20 KB", 20, 9, || {
        black_box(tea_protocol::redact_secrets(black_box(&prose)));
    });
    bench_batch("redact_secrets code 22 KB", 20, 9, || {
        black_box(tea_protocol::redact_secrets(black_box(&code)));
    });
    // redact_json on a 6-string event: fresh clones are prepared outside the timer.
    {
        let batch = 100usize;
        for _ in 0..2 {
            let mut events: Vec<serde_json::Value> = (0..batch).map(|_| event.clone()).collect();
            for v in &mut events {
                tea_protocol::redact_json(v);
            }
        }
        let mut samples = Vec::new();
        for _ in 0..9 {
            let mut events: Vec<serde_json::Value> = (0..batch).map(|_| event.clone()).collect();
            let t = Instant::now();
            for v in &mut events {
                tea_protocol::redact_json(black_box(v));
            }
            samples.push(t.elapsed() / batch as u32);
            black_box(events);
        }
        let med = median(&mut samples);
        println!("{:44} median={med:>12?} ({} ns / {:.2} us)  batch={batch} n=9", "redact_json 6-string event", med.as_nanos(), med.as_secs_f64() * 1e6);
    }
    bench_single("redact_secrets build log 4 MiB", 5, || {
        black_box(tea_protocol::redact_secrets(black_box(&big)));
    });
}
