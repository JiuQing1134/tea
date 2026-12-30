//! Property tests for native-layer invariants (INV-B-32, INV-B-45).
//!
//! The crate is binary-only, so these live in a `#[cfg(test)]` sibling module
//! declared from `main.rs`. Failure persistence is disabled so no
//! `proptest-regressions/` files are written.

use crate::diff::{side_by_side, side_stats, SideKind};
use crate::syntax::highlight;
use crate::theme::ThemeId;
use eframe::egui::text::LayoutJob;
use eframe::egui::FontId;
use proptest::prelude::*;

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

fn job_text(job: &LayoutJob) -> String {
    job.sections.iter().filter_map(|s| job.text.get(s.byte_range.clone())).collect()
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// INV-B-32: the syntax highlighter covers the input text exactly once:
    /// section byte ranges are ordered, contiguous, within the text and on
    /// char boundaries, and concatenating them reconstructs the input verbatim.
    #[test]
    fn prop_inv_b32_highlight_covers_input_exactly_once(
        path in prop_oneof![
            Just("a.rs"), Just("a.py"), Just("a.ts"), Just("a.cpp"), Just("a.json"),
            Just("a.md"), Just("a.toml"), Just("a.sh"), Just("a.go"), Just("a.txt"),
        ],
        lines in prop::collection::vec(
            prop::collection::vec(
                prop_oneof![
                    Just('a'), Just(' '), Just('\t'), Just('/'), Just('*'), Just('"'), Just('\''),
                    Just('`'), Just('#'), Just(';'), Just('{'), Just('}'), Just('('), Just(')'),
                    Just('\\'), Just('中'), Just('😀'), Just('\r'),
                ],
                0..24,
            )
            .prop_map(|v| v.into_iter().collect::<String>()),
            0..6,
        ),
    ) {
        let text = lines.join("\n");
        let pal = ThemeId::Light.palette();
        let font = FontId::monospace(12.5);
        let job = highlight(&path, &text, &font, &pal);
        let mut cursor = 0usize;
        for s in &job.sections {
            prop_assert_eq!(s.byte_range.start, cursor, "sections must be contiguous; path={} text={:?}", path, text);
            prop_assert!(s.byte_range.end <= job.text.len());
            prop_assert!(job.text.is_char_boundary(s.byte_range.start));
            prop_assert!(job.text.is_char_boundary(s.byte_range.end));
            cursor = s.byte_range.end;
        }
        prop_assert_eq!(cursor, job.text.len(), "sections must cover the whole text");
        prop_assert_eq!(&job.text, &text, "LayoutJob.text must equal the input");
        prop_assert_eq!(job_text(&job), text, "concatenated sections must equal the input");
    }

    /// INV-B-45: side-by-side alignment reconstructs both inputs in order,
    /// each row kind carries exactly the line numbers it claims, Changed rows
    /// never pair identical text, and side_stats counts Changed as +1/-1.
    #[test]
    fn prop_inv_b45_side_by_side_aligns_and_reconstructs(
        before_lines in prop::collection::vec(
            prop_oneof![Just("a"), Just("b"), Just("c"), Just("d"), Just("e"), Just("")],
            0..9,
        ),
        after_lines in prop::collection::vec(
            prop_oneof![Just("a"), Just("b"), Just("c"), Just("x"), Just("y"), Just("")],
            0..9,
        ),
        crlf in any::<bool>(),
        trailing in any::<bool>(),
    ) {
        let join = |lines: &[&str]| -> String {
            let eol = if crlf { "\r\n" } else { "\n" };
            let mut s = lines.join(eol);
            if trailing && !lines.is_empty() {
                s.push_str(eol);
            }
            s
        };
        // Model of what `str::lines()` yields for the generated text: a final
        // empty element without a trailing newline collapses into the terminator.
        let expected = |lines: &[&str]| -> Vec<String> {
            let mut v: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
            if !trailing && v.last().map(|s| s.is_empty()).unwrap_or(false) {
                v.pop();
            }
            v
        };
        let before = join(&before_lines);
        let after = join(&after_lines);
        let want_old = expected(&before_lines);
        let want_new = expected(&after_lines);
        let rows = side_by_side(&before, &after);

        // Reconstruction: old cells (skipping Added) == before, new cells == after.
        let old_from_rows: Vec<String> = rows.iter().filter(|r| r.kind != SideKind::Added).map(|r| r.old.clone()).collect();
        let new_from_rows: Vec<String> = rows.iter().filter(|r| r.kind != SideKind::Removed).map(|r| r.new.clone()).collect();
        prop_assert_eq!(&old_from_rows, &want_old);
        prop_assert_eq!(&new_from_rows, &want_new);

        // Row kinds and 1-based per-side line numbers.
        let mut next_old = 1u32;
        let mut next_new = 1u32;
        for r in &rows {
            match r.kind {
                SideKind::Context => {
                    prop_assert_eq!(r.old_no, Some(next_old));
                    prop_assert_eq!(r.new_no, Some(next_new));
                    next_old += 1;
                    next_new += 1;
                    prop_assert_eq!(&r.old, &r.new, "context rows pair equal lines");
                }
                SideKind::Removed => {
                    prop_assert_eq!(r.old_no, Some(next_old));
                    prop_assert_eq!(r.new_no, None);
                    prop_assert!(r.new.is_empty());
                    next_old += 1;
                }
                SideKind::Added => {
                    prop_assert_eq!(r.new_no, Some(next_new));
                    prop_assert_eq!(r.old_no, None);
                    prop_assert!(r.old.is_empty());
                    next_new += 1;
                }
                SideKind::Changed => {
                    prop_assert_eq!(r.old_no, Some(next_old));
                    prop_assert_eq!(r.new_no, Some(next_new));
                    prop_assert_ne!(&r.old, &r.new, "Changed must never pair identical text");
                    next_old += 1;
                    next_new += 1;
                }
            }
        }
        prop_assert_eq!(next_old as usize, want_old.len() + 1);
        prop_assert_eq!(next_new as usize, want_new.len() + 1);

        // Stats: Changed counts as one added and one removed.
        let (added, removed) = side_stats(&rows);
        let exp_added = rows.iter().filter(|r| matches!(r.kind, SideKind::Added | SideKind::Changed)).count() as u32;
        let exp_removed = rows.iter().filter(|r| matches!(r.kind, SideKind::Removed | SideKind::Changed)).count() as u32;
        prop_assert_eq!((added, removed), (exp_added, exp_removed));
    }
}
