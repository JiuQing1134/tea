//! Inline property tests for `parse_breakpoint` (BUG-118).
//!
//! `PATH:LINE[,COND]` must keep Windows drive paths (`C:/x/y.py`, `D:\proj\app.py`), UNC
//! paths (`\\server\share\app.py`) and POSIX absolute paths intact on every host (they are
//! already absolute even when the CLI runs on Linux/macOS), while relative paths resolve
//! against the base directory. Conditions, hit counts and logpoints are parsed as before.

use super::*;
use proptest::prelude::*;

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-118: absolute breakpoint locations — Windows drive (`X:\` or `X:/`), UNC and
    /// POSIX — are never joined onto the base directory, regardless of the host OS.
    #[test]
    fn prop_bug_118_parse_breakpoint_keeps_absolute_paths_absolute(
        drive in prop::sample::select(vec!['C', 'D', 'c', 'z']),
        sep in prop::sample::select(vec!['/', '\\']),
        segs in prop::collection::vec("[a-z][a-z0-9_]{1,8}", 1..=3),
        form in 0u8..3,
        line in 1u32..500,
    ) {
        let base = Path::new("/work/base");
        let path = match form {
            0 => format!("{drive}:{sep}{}.py", segs.join(&sep.to_string())),
            1 => format!("\\\\server\\share\\{}.py", segs.join("\\")),
            _ => format!("/{}.py", segs.join("/")),
        };
        let spec = format!("{path}:{line}");
        let (p, bp) = parse_breakpoint(&spec, base).expect("absolute breakpoint must parse");
        prop_assert_eq!(p, PathBuf::from(&path), "absolute path must be kept intact for {:?}", spec);
        prop_assert_eq!(bp.line, line);
        prop_assert!(bp.condition.is_none() && bp.hit_condition.is_none() && bp.log_message.is_none());
    }

    /// BUG-118: relative breakpoint locations still resolve against the base directory, and
    /// a trailing condition after the first comma is preserved verbatim.
    #[test]
    fn prop_bug_118_parse_breakpoint_resolves_relative_paths_against_base(
        segs in prop::collection::vec("[a-z][a-z0-9_]{1,8}", 1..=3),
        line in 1u32..500,
        cond in "[!-~]{1,20}",
    ) {
        prop_assume!(!cond.starts_with("hit=") && !cond.starts_with("log="));
        let base = Path::new("/work/base");
        let rel = format!("{}.py", segs.join("/"));
        let spec = format!("{rel}:{line},{cond}");
        let (p, bp) = parse_breakpoint(&spec, base).expect("relative breakpoint must parse");
        prop_assert_eq!(p, base.join(&rel));
        prop_assert_eq!(bp.line, line);
        prop_assert_eq!(bp.condition.as_deref(), Some(cond.as_str()));
        prop_assert!(bp.hit_condition.is_none() && bp.log_message.is_none());
    }

    /// BUG-118: hit-count conditions, logpoints and plain conditions are recognised from
    /// the suffix after line numbers, for arbitrary values and generated line numbers.
    #[test]
    fn prop_bug_118_parse_breakpoint_suffixes(line in 1u32..1000, val in "[a-zA-Z0-9_=<>.!]{1,12}") {
        let base = Path::new("/work");
        let (p, bp) = parse_breakpoint(&format!("src/mod.py:{line},hit={val}"), base).expect("hit condition");
        prop_assert_eq!(p, base.join("src/mod.py"));
        prop_assert_eq!(bp.line, line);
        prop_assert_eq!(bp.hit_condition.as_deref(), Some(val.as_str()));
        prop_assert!(bp.condition.is_none() && bp.log_message.is_none());

        let (_, bp) = parse_breakpoint(&format!("src/mod.py:{line},log={val}"), base).expect("logpoint");
        prop_assert_eq!(bp.log_message.as_deref(), Some(val.as_str()));
        prop_assert!(bp.condition.is_none() && bp.hit_condition.is_none());

        let (_, bp) = parse_breakpoint(&format!("src/mod.py:{line},x == {val}"), base).expect("condition");
        let want_cond = format!("x == {val}");
        prop_assert_eq!(bp.condition.as_deref(), Some(want_cond.as_str()));
        prop_assert!(bp.hit_condition.is_none() && bp.log_message.is_none());
    }

    /// BUG-118: line numbers must be positive integers; malformed specs are rejected
    /// cleanly (never panic) for arbitrary input text.
    #[test]
    fn prop_bug_118_parse_breakpoint_rejects_bad_lines_and_never_panics(
        raw in prop::collection::vec(any::<char>(), 0..40).prop_map(|v| v.into_iter().collect::<String>()),
        word in "[a-z]{1,8}",
    ) {
        let base = Path::new("/work");
        let _ = parse_breakpoint(&raw, base); // Ok or Err, must never panic
        let zero = format!("{word}.py:0");
        let zero_cond = format!("{word}.py:0,cond");
        let alpha = format!("{word}.py:abc");
        let empty_hit = format!("{word}.py:{},hit=", 1 + word.len());
        let empty_log = format!("{word}.py:{},log=", 1 + word.len());
        prop_assert!(parse_breakpoint(&zero, base).is_err(), "line 0 is invalid");
        prop_assert!(parse_breakpoint(&zero_cond, base).is_err(), "line 0 with condition is invalid");
        prop_assert!(parse_breakpoint(&alpha, base).is_err(), "non-numeric line is invalid");
        prop_assert!(parse_breakpoint(&empty_hit, base).is_err(), "empty hit= is invalid");
        prop_assert!(parse_breakpoint(&empty_log, base).is_err(), "empty log= is invalid");
        prop_assert!(parse_breakpoint(word.as_str(), base).is_err(), "a spec without :LINE is invalid");
    }
}
