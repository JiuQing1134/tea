//! Zero-dependency micro-benchmark for `tea_tools::glob::glob_match`.
//! Run: cargo bench --offline -p tea-tools --bench glob
//! CI runs `cargo test --workspace --all-targets`, which also builds & executes
//! harness=false benches in the debug/test profile — the guard below makes that
//! a no-op.

use std::hint::black_box;
use std::time::{Duration, Instant};

fn median(samples: &mut [Duration]) -> Duration {
    samples.sort_unstable();
    samples[samples.len() / 2]
}

fn main() {
    if cfg!(debug_assertions) {
        // `cargo test --all-targets` (test profile) lands here; `cargo bench` does not.
        return;
    }
    // 20,000 realistic repository paths: Rust sources, tests, TypeScript, docs.
    let mut paths: Vec<String> = Vec::with_capacity(20_000);
    for i in 0..20_000usize {
        let p = match i % 5 {
            0 => format!("crates/tea-workspace/src/module_{}/file_{}.rs", i % 97, i),
            1 => format!("src/module_{}/test_{}.rs", i % 53, i),
            2 => format!("src/module_{}/file_{}.ts", i % 53, i),
            3 => format!("docs/guide_{}.md", i % 311),
            _ => format!("tests/it_{}.rs", i % 211),
        };
        paths.push(p);
    }
    let patterns = ["**/*.rs", "src/**/test_*.rs"];
    let mut reported = Vec::new();
    for pattern in patterns {
        let mut count = 0usize;
        for p in &paths {
            if tea_tools::glob::glob_match(pattern, p) {
                count += 1;
            }
        }
        reported.push((pattern, count));
        // Warm-up.
        for _ in 0..2 {
            let mut n = 0usize;
            for p in &paths {
                n += tea_tools::glob::glob_match(pattern, p) as usize;
            }
            black_box(n);
        }
        let mut samples: Vec<Duration> = Vec::new();
        for _ in 0..7 {
            let mut n = 0usize;
            let t = Instant::now();
            for p in &paths {
                n += tea_tools::glob::glob_match(black_box(pattern), black_box(p)) as usize;
            }
            samples.push(t.elapsed());
            black_box(n);
        }
        let med = median(&mut samples);
        let per_path_ns = med.as_nanos() / paths.len() as u128;
        println!(
            "glob_match {pattern:<20} paths={} matches={} median={:.3} ms ({per_path_ns} ns/path) n={}",
            paths.len(),
            count,
            med.as_secs_f64() * 1e3,
            samples.len()
        );
    }
    println!("glob match counts: {reported:?}");
}
