//! Property tests for CRLF-aware editing and patching (BUG-001, BUG-002).
//! Pure splice/hunk invariants live in `src/edit_props.rs`; this file exercises
//! the public `EditTool` end-to-end and `apply_hunks` / `parse_patch`.

use proptest::prelude::*;
use serde_json::json;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use tea_protocol::ToolCall;
use tea_tools::edit::{apply_eol, detect_eol, normalize_newlines, EditTool, Eol};
use tea_tools::patch::{apply_hunks, parse_patch, Hunk, PatchLine};
use tea_tools::read::ReadTool;
use tea_tools::tool::{Tool, ToolCtx};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 32, max_shrink_iters: 2_048, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

fn prop_cfg_pure() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let path = std::env::temp_dir().join(format!("tea-prop-editpatch-{tag}-{}-{nanos}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        TempDir { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime")
}

fn line_text() -> impl Strategy<Value = String> {
    // Non-empty so the raw text round-trips into exactly the generated line list.
    prop::collection::vec(prop::sample::select(vec!["a", "b", "foo", "bar", "let x = 1;", "中", "😀", "a b", "x = y;"]), 1..=3).prop_map(|v| v.join(" "))
}

fn eol_choice() -> impl Strategy<Value = &'static str> {
    prop::sample::select(vec!["\n", "\r\n"])
}

// ---------------------------------------------------------------------------
// BUG-001: multi-line edit on CRLF / mixed-EOL files through EditTool
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct EditCase {
    raw: String,
    old_string: String,
    new_string: String,
    new_norm: String,
    block_start_line: usize,
    block_line_count: usize,
    region_uniform: bool,
    /// EOL style of the matched raw region when it spans more than one line.
    region_eol: Option<Eol>,
}

fn edit_case() -> impl Strategy<Value = EditCase> {
    (prop::collection::vec((line_text(), eol_choice()), 2..=5), any::<bool>(), 0usize..8, 1usize..4, prop::collection::vec(line_text(), 1..=3), eol_choice())
        .prop_map(|(mut lines, drop_last_eol, start, count, mut new_lines, new_eol)| {
            let n = lines.len();
            let start = start % n;
            let count = count.min(n - start);
            // Unique markers: the old block and the replacement each occur once.
            lines[start].0 = format!("MARK {}", lines[start].0);
            new_lines[0] = format!("NEWMARK {}", new_lines[0]);
            let old_norm = lines[start..start + count].iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>().join("\n");
            let new_raw = new_lines.join(new_eol);
            let new_norm = normalize_newlines(&new_raw);
            let mut raw = String::new();
            for (i, (t, eol)) in lines.iter().enumerate() {
                raw.push_str(t);
                if !(i + 1 == n && drop_last_eol) {
                    raw.push_str(eol);
                }
            }
            // Determine whether the matched raw block has a uniform EOL style;
            // only then is a byte-exact edit round trip guaranteed.
            let mut raw_matched = String::new();
            for (i, (t, eol)) in lines[start..start + count].iter().enumerate() {
                raw_matched.push_str(t);
                let is_last_file_line = start + i + 1 == n && drop_last_eol;
                if !is_last_file_line {
                    raw_matched.push_str(eol);
                }
            }
            let region_eol = raw_matched.find('\n').map(|_| replacement_eol_public(&raw_matched, detect_eol(&raw)));
            let region_uniform = region_eol.is_none() || apply_eol(&normalize_newlines(&raw_matched), region_eol.unwrap()) == raw_matched;
            EditCase {
                raw,
                old_string: old_norm,
                new_string: new_raw,
                new_norm,
                block_start_line: start + 1,
                block_line_count: count,
                region_uniform,
                region_eol,
            }
        })
}

/// Public-side restatement of the replacement EOL rule: the matched region's
/// newline style when it contains a line break, otherwise the file's dominant
/// EOL.
fn replacement_eol_public(raw_matched: &str, file_eol: Eol) -> Eol {
    match raw_matched.find('\n') {
        Some(i) if i > 0 && raw_matched.as_bytes()[i - 1] == b'\r' => Eol::Crlf,
        Some(_) => Eol::Lf,
        None => file_eol,
    }
}

fn expected_after_edit(raw: &str, old_norm: &str, new_norm: &str) -> String {
    let norm = normalize_newlines(raw);
    let pos = norm.find(old_norm).expect("old text present in LF view");
    // Map the normalized match back to raw byte offsets.
    let mut map: Vec<usize> = Vec::with_capacity(norm.len() + 1);
    let bytes = raw.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let raw_start = i;
        let len = if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            i += 1;
            1
        } else {
            raw[i..].chars().next().unwrap().len_utf8()
        };
        for _ in 0..len {
            map.push(raw_start);
        }
        i += len;
    }
    map.push(raw.len());
    let raw_start = map[pos];
    let raw_end = map[pos + old_norm.len()];
    let raw_matched = &raw[raw_start..raw_end];
    let file_eol = detect_eol(raw);
    let eol = replacement_eol_public(raw_matched, file_eol);
    format!("{}{}{}", &raw[..raw_start], apply_eol(new_norm, eol), &raw[raw_end..])
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_001_multiline_edit_on_mixed_eol_file_preserves_bytes_and_roundtrips(case in edit_case()) {
        let dir = TempDir::new("edit");
        let path = dir.path.join("file.txt");
        std::fs::write(&path, &case.raw).unwrap();
        let ctx = ToolCtx::new(&dir.path, dir.path.join("artifacts"));
        let rt = runtime();

        let read = ToolCall { id: "r1".into(), name: "read".into(), arguments: json!({"path": "file.txt"}) };
        let rr = rt.block_on(ReadTool.execute(&read, &ctx));
        prop_assert!(!rr.status.is_error(), "read failed: {}", rr.preview);
        prop_assert!(!rr.preview.contains('\r'), "read output must stay LF: {:?}", rr.preview);

        let edit = ToolCall {
            id: "e1".into(),
            name: "edit".into(),
            arguments: json!({"path": "file.txt", "old_string": case.old_string, "new_string": case.new_string}),
        };
        let er = rt.block_on(EditTool.execute(&edit, &ctx));
        prop_assert!(!er.status.is_error(), "edit failed (lines {}..+{}): {} raw={:?}", case.block_start_line, case.block_line_count, er.preview, case.raw);
        let expected = expected_after_edit(&case.raw, &case.old_string, &case.new_norm);
        let after1 = std::fs::read_to_string(&path).unwrap();
        prop_assert_eq!(&after1, &expected, "raw={:?} old={:?} new={:?}", case.raw, case.old_string, case.new_string);
        prop_assert!(!er.preview.contains('\r'), "diff preview must stay LF: {:?}", er.preview);

        // Pre-image is the exact original bytes (CRLF preserved).
        let handle = er.artifact.clone().expect("pre-image handle");
        let saved = tea_tools::ArtifactStore::new(ctx.artifact_dir.clone()).load(&handle).unwrap();
        prop_assert_eq!(&saved, &case.raw);

        // Second edit restores the original normalized content.
        let read2 = ToolCall { id: "r2".into(), name: "read".into(), arguments: json!({"path": "file.txt"}) };
        rt.block_on(ReadTool.execute(&read2, &ctx));
        let revert = ToolCall {
            id: "e2".into(),
            name: "edit".into(),
            arguments: json!({"path": "file.txt", "old_string": case.new_norm, "new_string": case.old_string}),
        };
        let rr2 = rt.block_on(EditTool.execute(&revert, &ctx));
        prop_assert!(!rr2.status.is_error(), "revert edit failed: {}", rr2.preview);
        let after2 = std::fs::read_to_string(&path).unwrap();
        // The reverse edit follows the same documented EOL rules.
        let expected2 = expected_after_edit(&after1, &case.new_norm, &case.old_string);
        prop_assert_eq!(&after2, &expected2, "second edit output mismatch for raw={:?}", case.raw);
        prop_assert_eq!(normalize_newlines(&after2), normalize_newlines(&case.raw), "normalized content must round trip");
        // Byte-exact round trip when the matched region has a uniform EOL and
        // the reverse replacement either spans lines or the file's dominant EOL
        // matches the region's EOL.
        let exact_ok = case.region_uniform
            && (case.new_norm.contains('\n') || case.region_eol.is_none() || Some(detect_eol(&after1)) == case.region_eol);
        if exact_ok {
            prop_assert_eq!(&after2, &case.raw, "uniform-EOL region must round trip byte-for-byte");
        }
        if !case.raw.contains('\r') {
            prop_assert!(!after1.contains('\r') && !after2.contains('\r'), "pure LF file gained CR");
        }
        if case.raw.contains('\n') && case.raw.matches('\n').count() == case.raw.matches("\r\n").count() {
            prop_assert_eq!(after1.matches('\n').count(), after1.matches("\r\n").count(), "pure CRLF file gained bare LF: {:?}", after1);
        }
    }
}

// ---------------------------------------------------------------------------
// BUG-002: apply_hunks on CRLF / mixed-EOL files
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct HunkCase {
    raw: String,
    lines: Vec<(String, String)>, // text, eol ("\r\n" | "\n" | "")
    start: usize,
    hunk: Hunk,
}

fn hunk_case() -> impl Strategy<Value = HunkCase> {
    (
        prop::collection::vec((line_text(), eol_choice()), 2..=5),
        any::<bool>(),
        0usize..8,
        1usize..4,
        prop::collection::vec((0usize..2, 0usize..2), 1..=4),
        prop::collection::vec(line_text(), 0..=2),
        prop::collection::vec(any::<bool>(), 0..=8),
    )
        .prop_map(|(mut lines, drop_last_eol, start, count, actions, extra_adds, cr_flags)| {
            let n = lines.len();
            let start = start % n;
            let count = count.min(n - start);
            lines[start].0 = format!("UNIQ {}", lines[start].0);
            let mut raw = String::new();
            let mut file_lines: Vec<(String, String)> = Vec::new();
            for (i, (t, eol)) in lines.iter().enumerate() {
                raw.push_str(t);
                let no_eol = i + 1 == n && drop_last_eol;
                if !no_eol {
                    raw.push_str(eol);
                }
                file_lines.push((t.clone(), if no_eol { String::new() } else { eol.to_string() }));
            }
            let mut hunk_lines: Vec<PatchLine> = Vec::new();
            let mut has_change = false;
            let mut cr_i = 0usize;
            let mut cr = |text: &str| -> String {
                let use_cr = cr_flags.get(cr_i).copied().unwrap_or(false);
                cr_i += 1;
                if use_cr {
                    format!("{text}\r")
                } else {
                    text.to_string()
                }
            };
            for k in 0..count {
                let text = &lines[start + k].0;
                let (act, add_new) = actions[(k + start) % actions.len()];
                if act == 0 {
                    hunk_lines.push(PatchLine::Context(cr(text)));
                } else {
                    has_change = true;
                    hunk_lines.push(PatchLine::Remove(cr(text)));
                    if add_new == 1 {
                        // Deterministic replacement text (does not contain UNIQ).
                        hunk_lines.push(PatchLine::Add(cr(&format!("replaced {k}"))));
                    }
                }
            }
            if !has_change {
                // Force a real change: append an added line.
                hunk_lines.push(PatchLine::Add(cr("added tail")));
            }
            for (j, extra) in extra_adds.iter().enumerate() {
                hunk_lines.push(PatchLine::Add(cr(&format!("extra {j} {extra}"))));
            }
            HunkCase { raw, lines: file_lines, start, hunk: Hunk { anchor: None, lines: hunk_lines } }
        })
}

fn strip_cr(s: &str) -> &str {
    s.strip_suffix('\r').unwrap_or(s)
}

/// Reference model of the documented apply_hunks algorithm for a single hunk
/// whose first old line is unique (UNIQ marker).
fn expected_apply_hunks(case: &HunkCase) -> String {
    let file_eol = detect_eol(&case.raw).as_str();
    let ended = case.raw.ends_with('\n');
    let old_block: Vec<&str> = case
        .hunk
        .lines
        .iter()
        .filter_map(|l| match l {
            PatchLine::Context(s) | PatchLine::Remove(s) => Some(strip_cr(s)),
            PatchLine::Add(_) => None,
        })
        .collect();
    // Unique marker on the first block line: the match starts at `start`.
    let pos = case.start;
    assert!(pos + old_block.len() <= case.lines.len());
    let mut replacement: Vec<(String, String)> = Vec::new();
    let mut old_idx = 0usize;
    for line in &case.hunk.lines {
        match line {
            PatchLine::Context(_) => {
                let src = &case.lines[pos + old_idx];
                replacement.push(src.clone());
                old_idx += 1;
            }
            PatchLine::Remove(_) => old_idx += 1,
            PatchLine::Add(s) => replacement.push((strip_cr(s).to_string(), file_eol.to_string())),
        }
    }
    let mut out_lines: Vec<(String, String)> = Vec::new();
    out_lines.extend(case.lines[..pos].iter().cloned());
    out_lines.extend(replacement);
    out_lines.extend(case.lines[pos + old_block.len()..].iter().cloned());
    let last = out_lines.len().saturating_sub(1);
    let mut out = String::new();
    for (i, (text, eol)) in out_lines.iter().enumerate() {
        out.push_str(text);
        if i == last && !ended {
            continue;
        }
        if eol.is_empty() {
            out.push_str(file_eol);
        } else {
            out.push_str(eol);
        }
    }
    out
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_002_apply_hunks_matches_reference_on_mixed_eol_files(case in hunk_case()) {
        let expected = expected_apply_hunks(&case);
        let got = apply_hunks(&case.raw, std::slice::from_ref(&case.hunk));
        prop_assert_eq!(&got, &Ok(expected.clone()), "raw={:?} hunk={:?}", &case.raw, &case.hunk);

        // EOL hygiene.
        let out = got.unwrap();
        if !case.raw.contains('\r') {
            prop_assert!(!out.contains('\r'), "LF file gained CR: {:?}", out);
        }
        if case.raw.contains('\n') && case.raw.matches('\n').count() == case.raw.matches("\r\n").count() {
            prop_assert_eq!(out.matches('\n').count(), out.matches("\r\n").count(), "CRLF file gained bare LF: {:?}", out);
        }
        // Missing trailing newline is preserved. Removing every line yields
        // the empty file, which has no trailing newline by definition.
        if !out.is_empty() {
            prop_assert_eq!(out.ends_with('\n'), case.raw.ends_with('\n'), "trailing newline changed: raw={:?} out={:?}", case.raw, out);
        }
    }
}

#[derive(Clone, Debug)]
struct RoundTripCase {
    raw: String,
    line_text: String,
    line_index: usize,
}

fn roundtrip_case() -> impl Strategy<Value = RoundTripCase> {
    (
        prop::collection::vec((line_text(), eol_choice()), 1..=5),
        any::<bool>(), // uniform CRLF
        any::<bool>(), // drop final newline
        0usize..8,
    )
        .prop_map(|(mut lines, crlf, drop_last, idx)| {
            let n = lines.len();
            let idx = idx % n;
            lines[idx].0 = format!("UNIQ {}", lines[idx].0);
            let eol = if crlf { "\r\n" } else { "\n" };
            let mut raw = String::new();
            for (i, (t, _)) in lines.iter().enumerate() {
                raw.push_str(t);
                if !(i + 1 == n && drop_last) {
                    raw.push_str(eol);
                }
            }
            let line_text = lines[idx].0.clone();
            RoundTripCase { raw, line_text, line_index: idx }
        })
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_002_delete_then_add_roundtrip_restores_uniform_file(case in roundtrip_case()) {
        let raw = case.raw.clone();
        let old_text = case.line_text.clone();
        let _ = case.line_index;
        let hunk_replace = Hunk { anchor: None, lines: vec![PatchLine::Remove(format!("{old_text}\r")), PatchLine::Add("TMP-MARKER-LINE".into())] };
        let after1 = apply_hunks(&raw, std::slice::from_ref(&hunk_replace)).expect("replacement hunk must apply");
        prop_assert!(after1.contains("TMP-MARKER-LINE"));
        prop_assert!(!after1.contains(&old_text));
        let hunk_restore = Hunk { anchor: None, lines: vec![PatchLine::Remove("TMP-MARKER-LINE\r".into()), PatchLine::Add(format!("{old_text}\r"))] };
        let after2 = apply_hunks(&after1, std::slice::from_ref(&hunk_restore)).expect("restore hunk must apply");
        prop_assert_eq!(&after2, &raw, "delete-then-add round trip must restore the uniform-EOL file byte-for-byte");
        if raw.contains('\n') && raw.matches('\n').count() == raw.matches("\r\n").count() {
            prop_assert_eq!(after1.matches('\n').count(), after1.matches("\r\n").count());
        }
    }
}

// ---------------------------------------------------------------------------
// BUG-002: parse_patch tolerates CRLF patch text (strips trailing \r)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum PatchOpSpec {
    Add { path: String, lines: Vec<String> },
    Delete { path: String },
    Update { path: String, move_to: Option<String>, lines: Vec<(u8, String)> },
}

fn patch_op_spec() -> impl Strategy<Value = PatchOpSpec> {
    prop_oneof![
        (line_text(), prop::collection::vec(line_text(), 0..=3), 0usize..5)
            .prop_map(|(p, lines, k)| PatchOpSpec::Add { path: format!("add_{k}_{p}.txt"), lines }),
        (line_text(), 0usize..5).prop_map(|(p, k)| PatchOpSpec::Delete { path: format!("del_{k}_{p}.txt") }),
        (line_text(), 0usize..5, any::<bool>(), prop::collection::vec((prop::sample::select(vec![0u8, 1, 2, 3]), line_text()), 1..=3)).prop_map(
            |(p, k, mv, mut lines)| {
                if !lines.iter().any(|(kind, _)| *kind != 0) {
                    lines[0].0 = 2; // ensure at least one Add/Remove line
                }
                PatchOpSpec::Update { path: format!("upd_{k}_{p}.txt"), move_to: if mv { Some(format!("moved_{k}_{p}.txt")) } else { None }, lines }
            },
        ),
    ]
}

fn render_patch(ops: &[PatchOpSpec], eol: &str) -> String {
    let mut lines: Vec<String> = vec!["*** Begin Patch".into()];
    for op in ops {
        match op {
            PatchOpSpec::Add { path, lines: content } => {
                lines.push(format!("*** Add File: {path}"));
                for l in content {
                    lines.push(format!("+{l}"));
                }
            }
            PatchOpSpec::Delete { path } => lines.push(format!("*** Delete File: {path}")),
            PatchOpSpec::Update { path, move_to, lines: body } => {
                lines.push(format!("*** Update File: {path}"));
                if let Some(m) = move_to {
                    lines.push(format!("*** Move to: {m}"));
                }
                lines.push("@@".into());
                for (kind, l) in body {
                    let prefix = match kind {
                        0 => ' ',
                        1 => '-',
                        _ => '+',
                    };
                    lines.push(format!("{prefix}{l}"));
                }
            }
        }
    }
    lines.push("*** End Patch".into());
    let mut out = lines.join(eol);
    out.push_str(eol);
    out
}

proptest! {
    #![proptest_config(prop_cfg_pure())]

    #[test]
    fn prop_bug_002_parse_patch_crlf_matches_lf(ops in prop::collection::vec(patch_op_spec(), 1..=3)) {
        // Paths must be unique across Add/Delete/Update/move; prefixes differ and
        // the numeric suffix makes collisions unlikely, but check uniqueness.
        let lf_text = render_patch(&ops, "\n");
        let crlf_text = render_patch(&ops, "\r\n");
        let parsed_lf = parse_patch(&lf_text);
        let parsed_crlf = parse_patch(&crlf_text);
        if let Ok(p) = &parsed_lf {
            // Sanity: the LF form parsed; the CRLF form must parse identically.
            prop_assert_eq!(&parsed_crlf, &parsed_lf, "CRLF patch text must parse identically to LF:\n{}\n---\n{}", lf_text, crlf_text);
            prop_assert_eq!(p.len(), ops.len());
            for (op_spec, parsed) in ops.iter().zip(p.iter()) {
                prop_assert_eq!(parsed.path(), match op_spec {
                    PatchOpSpec::Add { path, .. } | PatchOpSpec::Delete { path } | PatchOpSpec::Update { path, .. } => path.as_str(),
                });
            }
            let mixed: String = lf_text.lines().enumerate().map(|(i, l)| if i.is_multiple_of(2) { format!("{l}\n") } else { format!("{l}\r\n") }).collect();
            prop_assert_eq!(parse_patch(&mixed), parsed_lf, "mixed-EOL patch text must parse identically");
        } else {
            // If our random paths collided, both forms must still fail the same way.
            prop_assert_eq!(parsed_crlf, parsed_lf);
        }
    }
}
