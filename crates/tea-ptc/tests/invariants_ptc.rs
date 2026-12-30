//! Property tests for tea-ptc limits and TypeScript stripping (INV-R-20 PTC
//! limits clamp; no-panic stripping). No proptest-regressions files persisted.

use proptest::prelude::*;
use tea_ptc::{compile_program, strip_typescript, PtcLimits, MAX_TIMEOUT_MS};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 24, max_shrink_iters: 1_024, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_ptc_limits_normalized_clamps_and_is_idempotent(
        timeout_ms in any::<u64>(),
        max_subcalls in any::<usize>(),
        max_parallel in any::<usize>(),
        max_output_chars in any::<usize>(),
        loop_iteration_limit in any::<u64>(),
    ) {
        let raw = PtcLimits { timeout_ms, max_subcalls, max_parallel, max_output_chars, loop_iteration_limit };
        let n = raw.clone().normalized();
        prop_assert!((1_000..=MAX_TIMEOUT_MS).contains(&n.timeout_ms));
        prop_assert!((1..=10_000).contains(&n.max_subcalls));
        prop_assert!((1..=64).contains(&n.max_parallel));
        prop_assert!((256..=1_000_000).contains(&n.max_output_chars));
        prop_assert!((1..=u64::MAX / 2).contains(&n.loop_iteration_limit));
        // Never widens beyond the requested guard (except the minimum floors).
        prop_assert!(n.timeout_ms <= timeout_ms.max(1_000));
        prop_assert!(n.max_subcalls <= max_subcalls.max(1));
        prop_assert!(n.max_parallel <= max_parallel.max(1));
        prop_assert_eq!(n.clone().normalized(), n, "normalized() is idempotent");
    }

    #[test]
    fn prop_strip_typescript_never_panics(src in "[a-zA-Z0-9_ ()\\[\\]{}\";:=+.,\n-]{0,48}") {
        // Arbitrary source either strips to JavaScript or returns an error; it
        // never panics, and errors always carry a message.
        match strip_typescript(&src) {
            Ok(js) => prop_assert!(js.len() <= src.len() * 4 + 64, "output bounded: {}", js.len()),
            Err(e) => prop_assert!(!e.is_empty()),
        }
        match compile_program(&src) {
            Ok(js) => prop_assert!(js.contains("async") || js.contains("function") || !js.is_empty()),
            Err(e) => prop_assert!(!e.is_empty()),
        }
    }
}

#[test]
fn ptc_strip_keeps_runtime_code_and_removes_types() {
    let js = strip_typescript("const x: number = 1; function add(a: number, b: number): number { return a + b; }").expect("valid TS");
    assert!(js.contains("const x = 1"), "{js}");
    assert!(js.contains("function add(a, b)"), "{js}");
    assert!(!js.contains(": number"), "type annotations stripped: {js}");
    let program = compile_program("const r = await tools.read({ path: 'a' }); return r.length;").expect("valid program");
    assert!(program.contains("async"), "{program}");
    assert!(strip_typescript("const = ;").is_err(), "syntax errors are reported");
}
