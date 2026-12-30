//! Property tests for the private CRLF-aware edit primitives (BUG-001).
//! Declared from `edit.rs` as `#[cfg(test)] #[path = "edit_props.rs"] mod props;`.

use super::*;
use proptest::prelude::*;

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

fn line_text() -> impl Strategy<Value = String> {
    prop::collection::vec(prop::sample::select(vec!["a", "b", "foo", "bar", "let x = 1;", "中", "😀", "a b"]), 0..=3).prop_map(|v| v.join(" "))
}

fn eol_choice() -> impl Strategy<Value = &'static str> {
    prop::sample::select(vec!["\n", "\r\n"])
}

#[derive(Clone, Debug)]
struct DocEdit {
    raw: String,
    old_norm: String,
    new_norm: String,
}

/// Build a document (per-line LF/CRLF, optional missing final newline) plus a
/// unique LF-normalized `old_string` (whole lines, multi-line allowed) and a
/// generated LF-normalized replacement.
fn doc_edit() -> impl Strategy<Value = DocEdit> {
    (prop::collection::vec((line_text(), eol_choice()), 2..=5), any::<bool>(), 0usize..8, 1usize..4, prop::collection::vec(line_text(), 0..=3), eol_choice())
        .prop_map(|(mut lines, drop_last_eol, start, count, new_lines, new_eol)| {
            let n = lines.len();
            let start = start % n;
            let count = count.min(n - start);
            // A unique marker guarantees the block matches exactly once.
            lines[start].0 = format!("MARK {}", lines[start].0);
            let old_norm = lines[start..start + count].iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>().join("\n");
            let mut raw = String::new();
            for (i, (t, eol)) in lines.iter().enumerate() {
                raw.push_str(t);
                if !(i + 1 == n && drop_last_eol) {
                    raw.push_str(eol);
                }
            }
            let new_raw = new_lines.join(new_eol);
            let new_norm = normalize_newlines(&new_raw);
            DocEdit { raw, old_norm, new_norm }
        })
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_001_splice_preserves_surrounding_bytes_and_eol(edit in doc_edit()) {
        let DocEdit { raw, old_norm, new_norm } = edit;
        let (norm, map) = normalize_for_match(&raw);
        prop_assert_eq!(&norm, &normalize_newlines(&raw));
        prop_assert_eq!(map.len(), norm.len() + 1);
        prop_assert_eq!(map[0], 0);
        prop_assert_eq!(map[norm.len()], raw.len());
        prop_assert!(map.windows(2).all(|w| w[0] <= w[1]), "boundary map must be monotone");

        let pos = norm.find(&old_norm).expect("generated old text must match the LF view");
        prop_assert_eq!(norm.match_indices(&old_norm).count(), 1, "generated block is unique");

        let raw_start = map[pos];
        let raw_end = map[pos + old_norm.len()];
        prop_assert!(raw.is_char_boundary(raw_start) && raw.is_char_boundary(raw_end));
        let raw_matched = &raw[raw_start..raw_end];
        prop_assert_eq!(normalize_newlines(raw_matched), old_norm.as_str(), "matched raw slice normalizes to old");

        let file_eol = detect_eol(&raw);
        let out = splice_replacements(&raw, &map, &[pos], old_norm.len(), &new_norm, file_eol);

        // The LF-normalized output is exactly the normalized file with the match replaced.
        let expected_norm = format!("{}{}{}", &norm[..pos], new_norm, &norm[pos + old_norm.len()..]);
        prop_assert_eq!(normalize_newlines(&out), expected_norm);

        // Bytes outside the match are untouched.
        prop_assert!(out.starts_with(&raw[..raw_start]));
        prop_assert!(out.ends_with(&raw[raw_end..]));

        // The inserted text uses the matched region's EOL (or the file's dominant EOL).
        let inserted_end = out.len() - (raw.len() - raw_end);
        let inserted = &out[raw_start..inserted_end];
        let eol_used = replacement_eol(raw_matched, file_eol);
        prop_assert_eq!(inserted, apply_eol(&new_norm, eol_used));

        // Dominant EOL preservation: a uniformly-CRLF file never gains bare LF,
        // a uniformly-LF file never gains CR.
        if raw.contains('\n') && raw.matches('\n').count() == raw.matches("\r\n").count() {
            prop_assert_eq!(out.matches('\n').count(), out.matches("\r\n").count(), "CRLF file gained a bare LF: {:?}", out);
        }
        if !raw.contains('\r') {
            prop_assert!(!out.contains('\r'), "LF file gained CR: {:?}", out);
        }

        // Replacing the matched block with its own normalized text is a byte
        // identity whenever the matched region has a uniform EOL style.
        let region_uniform = !raw_matched.contains('\n')
            || apply_eol(&normalize_newlines(raw_matched), replacement_eol(raw_matched, file_eol)) == raw_matched;
        if region_uniform {
            let same = splice_replacements(&raw, &map, &[pos], old_norm.len(), &old_norm, file_eol);
            prop_assert_eq!(same, raw, "identity splice must restore the original bytes");
        }
    }

    #[test]
    fn prop_bug_001_apply_eol_and_detect_roundtrip(
        s in "[ -~中😀\n]{0,60}",
        eol in prop::sample::select(vec![Eol::Lf, Eol::Crlf]),
    ) {
        prop_assume!(!s.contains('\r'));
        let encoded = apply_eol(&s, eol);
        prop_assert_eq!(normalize_newlines(&encoded), s.as_str());
        if s.contains('\n') {
            prop_assert_eq!(detect_eol(&encoded), eol);
        }
        match eol {
            Eol::Lf => prop_assert!(!encoded.contains('\r')),
            Eol::Crlf => prop_assert_eq!(encoded.matches('\n').count(), encoded.matches("\r\n").count()),
        }
    }

    #[test]
    fn prop_bug_001_replace_all_splice_matches_lf_view(
        reps in 1usize..=4,
        a_eols in prop::collection::vec(eol_choice(), 1..=4),
        b_eols in prop::collection::vec(eol_choice(), 1..=4),
        new_lines in prop::collection::vec(line_text(), 0..=2),
        new_eol in eol_choice(),
        drop_last in any::<bool>(),
    ) {
        // Repeat the two-line block "alpha" / "beta" with per-line EOLs so the
        // LF view contains `alpha\nbeta` exactly once per repetition.
        let reps = reps.min(a_eols.len()).min(b_eols.len());
        let mut raw = String::new();
        let mut view = String::new();
        for i in 0..reps {
            raw.push_str("alpha");
            raw.push_str(a_eols[i]);
            raw.push_str("beta");
            raw.push_str(b_eols[i]);
            view.push_str("alpha\nbeta\n");
        }
        if drop_last {
            raw.truncate(raw.len() - b_eols[reps - 1].len());
            view.truncate(view.len() - 1);
        }
        prop_assert_eq!(normalize_for_match(&raw).0, view);
        let old_norm = "alpha\nbeta".to_string();
        let new_norm = normalize_newlines(&new_lines.join(new_eol));
        let (view, map) = normalize_for_match(&raw);
        let positions: Vec<usize> = view.match_indices(&old_norm).map(|(i, _)| i).collect();
        prop_assert_eq!(positions.len(), reps, "view must contain one block per repetition");
        let file_eol = detect_eol(&raw);
        let out = splice_replacements(&raw, &map, &positions, old_norm.len(), &new_norm, file_eol);
        let expected_norm = view.replacen(&old_norm, &new_norm, positions.len());
        prop_assert_eq!(normalize_newlines(&out), expected_norm);
        if !raw.contains('\r') {
            prop_assert!(!out.contains('\r'));
        }
    }
}
