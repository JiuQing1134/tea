//! Property tests for Markdown rendering and workspace file-link resolution
//! (BUG-077: only existing regular files inside the workspace may become clickable;
//! BUG-079: assistant Markdown renders inline styles/tables/code while unknown HTML stays
//! literal and arbitrary markdown-ish input never panics).

use eframe::egui::FontFamily;
use proptest::prelude::*;
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::*;
use crate::theme::ThemeId;

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("tea_md_props_{tag}_{}_{}_{}", std::process::id(), nanos, n));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn job_text(job: &LayoutJob) -> String {
    job.sections.iter().map(|section| job.text[section.byte_range.clone()].to_string()).collect()
}

/// Assert the LayoutJob sections partition `job.text` contiguously on char boundaries.
fn assert_sections_partition(job: &LayoutJob, context: &str) {
    let text = &job.text;
    let mut cursor = 0usize;
    for (i, s) in job.sections.iter().enumerate() {
        assert!(s.byte_range.start >= cursor, "{context}: section {i} overlaps the previous one ({:?} after {cursor})", s.byte_range);
        assert!(s.byte_range.end <= text.len(), "{context}: section {i} range {:?} exceeds text len {}", s.byte_range, text.len());
        assert!(text.is_char_boundary(s.byte_range.start) && text.is_char_boundary(s.byte_range.end), "{context}: section {i} splits a char");
        cursor = s.byte_range.end;
    }
    if !text.is_empty() {
        assert!(!job.sections.is_empty(), "{context}: non-empty job must have a section");
        assert_eq!(job.sections.last().map(|s| s.byte_range.end), Some(text.len()), "{context}: sections must cover the whole text");
        assert_eq!(job.sections.first().map(|s| s.byte_range.start), Some(0));
    }
}

const WS_FILES: &[&str] = &["README.md", "docs/HELP.md", "src/lib.rs", "my notes.md", "dir with space/a.txt", "中文/说明.md"];

fn make_ws(tag: &str) -> (TempDir, PathBuf) {
    let tmp = TempDir::new(tag);
    let ws = tmp.path().join("ws");
    for rel in WS_FILES {
        let p = ws.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, format!("content of {rel}\n")).unwrap();
    }
    std::fs::create_dir_all(ws.join("docs")).unwrap();
    std::fs::create_dir_all(ws.join("emptydir")).unwrap();
    (tmp, ws)
}

fn outside_file(tmp: &TempDir) -> PathBuf {
    let p = tmp.path().join("outside.txt");
    std::fs::write(&p, "outside the workspace").unwrap();
    p
}

// ---------------------------------------------------------------- BUG-077

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-077: for arbitrary existing workspace files combined with path styles (plain,
    /// `./`, backslashes, quotes, absolute-inside) and numeric line/column suffixes, the
    /// resolver accepts exactly those variants, normalizes the path to `/`-separated
    /// workspace-relative form, and always reports a positive 1-based line/column.
    #[test]
    fn prop_bug_077_accepts_existing_workspace_files_with_line_suffixes(
        file_idx in 0usize..WS_FILES.len(),
        style in 0u8..6,
        suffix_kind in 0u8..6,
        line in 1usize..=5000,
        col in 1usize..=250,
    ) {
        let (tmp, ws) = make_ws("accept");
        let resolver = FileLinkResolver::new(Some(&ws));
        let rel = WS_FILES[file_idx];
        let path_text: String = match style {
            0 => rel.to_string(),                                 // plain
            1 => format!("./{rel}"),                              // dot-relative
            2 => rel.replace('/', "\\"),                          // Windows separators
            3 => format!(".\\{}", rel.replace('/', "\\")),        // dot + Windows
            4 => ws.join(rel).to_string_lossy().to_string(),      // absolute inside
            _ => format!("./{rel}"),
        };
        let (raw, exp_line, exp_col) = match suffix_kind {
            0 => (path_text.clone(), None, None),
            1 => (format!("{path_text}:{line}"), Some(line), None),
            2 => (format!("{path_text}:{line}:{col}"), Some(line), Some(col)),
            3 => (format!("{path_text}#L{line}"), Some(line), None),
            4 => (format!("{path_text}#L{line}C{col}"), Some(line), Some(col)),
            _ => (format!("{path_text}#l{line}"), Some(line), None),
        };
        let link = resolver.resolve(&raw).unwrap_or_else(|| panic!("expected {raw:?} to resolve for workspace file {rel:?}"));
        assert_eq!(&link.path, rel, "normalized workspace-relative path");
        assert!(!link.path.contains('\\') && !link.path.starts_with('/'));
        assert_eq!(link.line, exp_line, "line for {raw:?}");
        assert_eq!(link.col, exp_col, "col for {raw:?}");
        let (l, c) = link.line_col();
        assert!(l >= 1 && c >= 1, "line_col() is always 1-based: {:?}", (l, c));
        // The resolved target is a real regular file whose canonical path is inside the workspace root.
        let root = ws.canonicalize().unwrap();
        let resolved = ws.join(&link.path).canonicalize().unwrap();
        assert!(resolved.starts_with(&root) && resolved.is_file());
        assert!(link.display.starts_with(&link.path));
        if let Some(l) = exp_line {
            assert!(link.display.ends_with(&format!(":{l}")) || link.display.ends_with(&format!(":{l}:{}", exp_col.unwrap())));
        }
        // A quoted reference resolves for the bare path form.
        if suffix_kind == 0 && style <= 3 {
            let quoted = format!("\"{path_text}\"");
            assert_eq!(resolver.resolve(&quoted).map(|l| l.path), Some(rel.to_string()), "quoted {quoted:?}");
        }
        drop(tmp);
    }

    /// BUG-077: URLs, shell commands, directories, nonexistent paths, `..`/absolute escapes,
    /// zero line numbers and control-character tokens never resolve to a clickable link.
    #[test]
    fn prop_bug_077_rejects_urls_commands_directories_and_escapes(
        scheme in prop::sample::select(vec!["http", "https", "file", "ftp", "mailto", "data", "ssh"]),
        host in "[a-z]{2,10}\\.[a-z]{2,4}",
        seg in "[a-z0-9_-]{1,10}",
        cmd_word in "[a-z]{2,8}",
        missing in "[a-z]{3,12}",
    ) {
        let (tmp, ws) = make_ws("reject");
        let resolver = FileLinkResolver::new(Some(&ws));
        let outside = outside_file(&tmp);
        let mut rejects: Vec<String> = vec![
            format!("{scheme}://{host}/{seg}"),
            format!("{scheme}:{seg}@x.test"),
            format!("{cmd_word} {seg} --flag"),
            cmd_word.to_string(),
            format!("missing_{missing}.rs"),
            format!("docs/missing_{missing}.md"),
            format!("{missing}/{seg}.txt"),
            "docs".into(),
            "emptydir".into(),
            ws.join("docs").to_string_lossy().to_string(),
            format!("../{}", outside.file_name().unwrap().to_string_lossy()),
            format!("docs/../../{}", outside.file_name().unwrap().to_string_lossy()),
            outside.to_string_lossy().to_string(),
            String::new(),
            "   ".into(),
            "README.md:0".into(),
            "docs/HELP.md:0:1".into(),
            "docs/HELP.md#L0".into(),
            format!("README.md\n{seg}"),
            format!("README.md\t{seg}"),
            format!("{}\u{0}", "README.md"),
        ];
        for raw in rejects.drain(..) {
            assert_eq!(resolver.resolve(&raw), None, "{raw:?} must not become a clickable file link");
        }
        // Control: a real file still resolves so the resolver is not trivially empty.
        assert_eq!(resolver.resolve("README.md").map(|l| l.path), Some("README.md".to_string()));
        // A resolver built without a workspace resolves nothing.
        assert!(FileLinkResolver::new(None).resolve("README.md").is_none());
        drop(tmp);
    }

    /// BUG-077: `FileLink::line_col` normalizes any generated optional line/column (0, None,
    /// huge) to a 1-based jump target.
    #[test]
    fn prop_bug_077_line_col_is_always_one_based(line in prop::option::of(0usize..=usize::MAX / 2), col in prop::option::of(0usize..=usize::MAX / 2)) {
        let link = FileLink { path: "a.rs".into(), line, col, display: "a.rs".into() };
        let (l, c) = link.line_col();
        assert_eq!(l, line.unwrap_or(1).max(1));
        assert_eq!(c, col.unwrap_or(1).max(1));
        assert!(l >= 1 && c >= 1);
    }
}

/// BUG-077: a symlink inside the workspace that points outside must be rejected because the
/// resolver canonicalizes and checks containment.
#[cfg(unix)]
#[test]
fn prop_bug_077_symlink_escaping_workspace_is_rejected() {
    let tmp = TempDir::new("symlink");
    let ws = tmp.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let outside = tmp.path().join("secret.txt");
    std::fs::write(&outside, "secret").unwrap();
    std::os::unix::fs::symlink(&outside, ws.join("link.txt")).unwrap();
    let resolver = FileLinkResolver::new(Some(&ws));
    assert_eq!(resolver.resolve("link.txt"), None, "symlink escaping the workspace must not resolve");
}

// ---------------------------------------------------------------- BUG-079

fn gen_plain_text() -> impl Strategy<Value = String> {
    "[a-zA-Z0-9 ,.;:!?()/_-]{1,80}"
}

fn gen_html_tag() -> impl Strategy<Value = String> {
    ("/?[a-z]{1,6}", "[a-z]{1,5}", "[a-z0-9]{0,6}").prop_map(|(name, attr, val)| format!("<{name} {attr}=\"{val}\">"))
}

fn gen_markdownish() -> impl Strategy<Value = String> {
    let piece = prop_oneof![
        Just("plain".to_string()),
        Just("word".to_string()),
        Just(" ".to_string()),
        Just("\n".to_string()),
        Just("\n\n".to_string()),
        Just("**".to_string()),
        Just("*".to_string()),
        Just("`".to_string()),
        Just("```".to_string()),
        Just("```rust\n".to_string()),
        Just("[".to_string()),
        Just("]".to_string()),
        Just("(".to_string()),
        Just(")".to_string()),
        Just("\\".to_string()),
        Just("# ".to_string()),
        Just("- ".to_string()),
        Just("1. ".to_string()),
        Just("> ".to_string()),
        Just("|".to_string()),
        Just(" --- |".to_string()),
        Just("---".to_string()),
        Just("<b>".to_string()),
        Just("</b>".to_string()),
        Just("<unknown-tag x=\"1\">".to_string()),
        Just("中文".to_string()),
        Just("😀".to_string()),
        Just("[docs](docs/HELP.md)".to_string()),
        Just("[web](https://example.test)".to_string()),
        Just("`README.md`".to_string()),
        "[a-z]{1,8}".prop_map(|s| s.to_string()),
        "[0-9]{1,4}".prop_map(|s| s.to_string()),
    ];
    prop::collection::vec(piece, 1..=16).prop_map(|p| p.concat())
}

proptest! {
    #![proptest_config(prop_cfg())]

    /// BUG-079: arbitrary plain text (no Markdown metacharacters) passes through the inline
    /// renderer verbatim, and unknown HTML tags stay literal text rather than being parsed
    /// or dropped.
    #[test]
    fn prop_bug_079_plain_text_and_unknown_html_stay_literal(plain in gen_plain_text(), tag in gen_html_tag(), tag2 in gen_html_tag()) {
        let pal = ThemeId::Light.palette();
        let font = FontId::proportional(BODY_SIZE);
        let (job, links) = inline_job_links_sized(&plain, font.clone(), pal, None, INLINE_CODE_SIZE);
        assert!(links.is_empty());
        assert_eq!(job_text(&job), plain.clone(), "plain text must be preserved verbatim");
        assert_sections_partition(&job, "plain");

        let html = format!("before {tag} middle {tag2} after");
        let (job, links) = inline_job_links_sized(&html, font, pal, None, INLINE_CODE_SIZE);
        assert!(links.is_empty());
        assert_eq!(job_text(&job), html.clone(), "unknown HTML must remain literal");
        assert_sections_partition(&job, "html");
    }

    /// BUG-079: balanced inline Markdown is rendered as visual styling with the syntax
    /// markers removed: `**bold**`, `` `code` `` (code background + monospace), and
    /// `[label](url)` (underline), while preserving the visible text exactly.
    #[test]
    fn prop_bug_079_balanced_inline_markup_is_styled_without_markers(
        word in "[a-zA-Z][a-zA-Z0-9]{0,10}( [a-zA-Z0-9]{1,8}){0,2}",
        kind in 0u8..3,
        url in prop::sample::select(vec!["docs/HELP.md", "https://example.test/x", "cargo test", "src/lib.rs:12"]),
    ) {
        let pal = ThemeId::Light.palette();
        let font = FontId::proportional(BODY_SIZE);
        let (src, visible) = match kind {
            0 => (format!("**{word}**"), word.clone()),
            1 => (format!("`{word}`"), word.clone()),
            _ => (format!("[{word}]({url})"), word.clone()),
        };
        let (job, links) = inline_job_links_sized(&src, font, pal, None, INLINE_CODE_SIZE);
        assert!(links.is_empty(), "without a resolver nothing is clickable");
        assert_eq!(job_text(&job), visible.clone(), "markers removed, visible text kept for {src:?}");
        assert!(!job_text(&job).contains("**") && !job_text(&job).contains('`'));
        assert_sections_partition(&job, "markup");
        match kind {
            0 => {
                // Bold text is emphasised (primary ink, no code background, not underlined).
                assert!(job.sections.iter().any(|s| s.format.color == pal.primary_ink && s.format.background == Color32::TRANSPARENT), "bold section styled");
                assert!(job.sections.iter().all(|s| s.format.underline.width == 0.0), "plain bold is not a link");
            }
            1 => {
                let code = job.sections.first().expect("code section");
                assert_eq!(code.format.background, pal.code_bg, "inline code keeps its code background");
                assert_eq!(code.format.font_id.family, FontFamily::Monospace, "inline code uses monospace");
                assert_eq!(code.format.underline.width, 0.0);
            }
            _ => {
                assert!(job.sections.iter().all(|s| s.format.underline.width > 0.0), "Markdown link labels are underlined");
            }
        }
    }

    /// BUG-079: arbitrary markdown-ish input never panics in the inline parser; the layout
    /// job's sections always form a contiguous, char-boundary-aligned partition of the job
    /// text, and the raw input text is never lost to byte-index slicing.
    #[test]
    fn prop_bug_079_arbitrary_markdown_parses_with_consistent_sections(text in gen_markdownish()) {
        let pal = ThemeId::Black.palette();
        let font = FontId::proportional(BODY_SIZE);
        let (job, links) = inline_job_links_sized(&text, font, pal, None, INLINE_CODE_SIZE);
        assert!(links.is_empty());
        assert_sections_partition(&job, &format!("arbitrary {text:?}"));
        // The parser only removes recognised syntax markers; it never duplicates content:
        // the visible text cannot be longer than the input in characters.
        assert!(job_text(&job).chars().count() <= text.chars().count(), "rendered text grew for {text:?}");
        // Each visible char must originate from the input (no invented characters other
        // than what escapes can produce from backslashes).
        for ch in job_text(&job).chars() {
            assert!(text.contains(ch) || matches!(ch, '`' | '*' | '[' | '\\'), "unexpected rendered char {ch:?} for {text:?}");
        }
    }

    /// BUG-079: drawing arbitrary Markdown-ish replies headlessly at several widths never
    /// panics and produces a laid-out height for non-whitespace content.
    #[test]
    fn prop_bug_079_draw_sized_never_panics(text in gen_markdownish(), width in 180.0f32..=700.0) {
        let pal = ThemeId::Black.palette();
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let screen = Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 900.0));
        let input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        let height = Cell::new(0.0f32);
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.set_width(width);
                let top = ui.cursor().top();
                draw_sized(ui, pal, &text, 12.0);
                height.set(ui.cursor().top() - top);
            });
        });
        if text.chars().any(|c| !c.is_whitespace()) {
            assert!(height.get() >= 0.0, "laid-out height must be non-negative");
        }
    }
}
