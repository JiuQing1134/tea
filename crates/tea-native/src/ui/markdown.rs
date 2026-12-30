//! Small, safe Markdown renderer for assistant replies.
//!
//! This is deliberately a renderer rather than an HTML/JavaScript interpreter:
//! unknown constructs stay literal text. It covers the constructs coding
//! assistants use most often (paragraphs, headings, lists, quotes, tables,
//! inline code, fenced code) and keeps long code lines horizontally scrollable
//! instead of wrapping their indentation into an unreadable block.
//!
//! Inline code spans (`` `src/foo.rs` ``) and Markdown links (`[label](docs/HELP.md)`)
//! that resolve to an existing file inside the workspace become clickable when drawn via
//! [`draw_with_links`]: hover shows a pointing hand plus a tooltip, a plain click (never a
//! drag-selection) opens the file, and `:line` / `:line:col` / `#Lline` suffixes jump to a
//! line. Everything else (`cargo test`, URLs, missing paths) stays plain text.

use eframe::egui;
use eframe::egui::text::{LayoutJob, TextFormat};
use eframe::egui::{Align, Color32, CornerRadius, CursorIcon, FontId, Galley, Grid, Label, Margin, Pos2, Rect, RichText, ScrollArea, Sense, Stroke, Ui};
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::i18n::t;
use crate::theme::Palette;

const BODY_SIZE: f32 = 13.5;
const INLINE_CODE_SIZE: f32 = 12.5;
/// Inline code is slightly smaller than the surrounding body text; derive it from the
/// body size so the compact tool-preview renderer scales consistently.
const INLINE_CODE_RATIO: f32 = INLINE_CODE_SIZE / BODY_SIZE;

fn code_font(size: f32) -> FontId {
    FontId::monospace(size)
}

fn plain_format(font: FontId, color: Color32) -> TextFormat {
    TextFormat { font_id: font, color, ..Default::default() }
}

fn append_plain(job: &mut LayoutJob, text: &str, font: &FontId, pal: &Palette) {
    if !text.is_empty() {
        job.append(text, 0.0, plain_format(font.clone(), pal.text));
    }
}

// ------------------------------------------------------------------ file references

/// A workspace file referenced from assistant Markdown (an inline code span such as
/// `` `src/foo.rs` `` or a Markdown link `[label](docs/HELP.md)`), resolved to the
/// normalized workspace-relative path used by `NativeApp::files`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileLink {
    /// Workspace-relative, `/`-separated path (as stored in `NativeApp::files`).
    pub path: String,
    /// Optional 1-based line number (`path:12`, `path:12:4`, `path#L12`).
    pub line: Option<usize>,
    /// Optional 1-based column (`path:12:4`, `path#L12C4`).
    pub col: Option<usize>,
    /// Human-readable target shown in the hover tooltip (`docs/HELP.md:12`).
    pub display: String,
}

impl FileLink {
    /// 1-based `(line, column)` jump target (defaults to the top of the file).
    pub fn line_col(&self) -> (usize, usize) {
        (self.line.unwrap_or(1).max(1), self.col.unwrap_or(1).max(1))
    }
}

/// Resolves inline-code / Markdown-link file references against a workspace root.
/// Built once per chat draw pass (the root is canonicalized once); every `resolve`
/// call canonicalizes the candidate path to prove it is an existing regular file inside
/// the workspace, so symlinks or `..` escaping the root are never accepted.
pub struct FileLinkResolver {
    root: Option<PathBuf>,
}

/// Per-context memo of `FileLinkResolver` lookups (raw token → resolved link or `None`),
/// so unchanged chat messages do not re-run `canonicalize` + `is_file` syscalls every
/// frame. Bounded; cleared on workspace change, file creation/deletion hooks and explicit
/// refresh via [`invalidate_link_cache`].
#[derive(Default)]
struct LinkCacheState {
    generation: u64,
    root_key: u64,
    map: HashMap<String, Option<FileLink>>,
}

type LinkCache = Arc<Mutex<LinkCacheState>>;

const LINK_CACHE_MAX: usize = 4096;

fn link_cache_arc(ctx: &egui::Context) -> LinkCache {
    ctx.data_mut(|d| d.get_temp_mut_or_default::<LinkCache>(egui::Id::new("tea-markdown-link-cache")).clone())
}

fn root_cache_key(root: Option<&Path>) -> u64 {
    match root {
        None => 0,
        Some(r) => {
            let s = r.to_string_lossy();
            let mut bytes = Vec::with_capacity(s.len() + 1);
            bytes.push(1u8);
            bytes.extend_from_slice(s.as_bytes());
            crate::ui::hash_bytes(&bytes) | 1
        }
    }
}

impl FileLinkResolver {
    pub fn new(root: Option<&Path>) -> Self {
        let root = root.and_then(|r| r.canonicalize().ok()).filter(|r| r.is_dir());
        Self { root }
    }

    /// Resolve a raw reference (inline code content or Markdown link URL). Returns
    /// `None` for anything that is not an existing file inside the workspace.
    pub fn resolve(&self, raw: &str) -> Option<FileLink> {
        resolve_in_canonical_root(self.root.as_deref()?, raw)
    }

    /// Identity of the canonical workspace root for render-cache keys.
    fn cache_key(&self) -> u64 {
        root_cache_key(self.root.as_deref())
    }

    /// Memoized [`FileLinkResolver::resolve`] against the context-wide [`LinkCache`].
    fn resolve_cached(&self, raw: &str, cache: &LinkCache) -> Option<FileLink> {
        let root = self.root.as_deref()?;
        let root_key = self.cache_key();
        if let Ok(mut guard) = cache.lock() {
            if guard.root_key != root_key {
                guard.root_key = root_key;
                guard.map.clear();
            }
            if let Some(hit) = guard.map.get(raw) {
                return hit.clone();
            }
            let value = resolve_in_canonical_root(root, raw);
            if guard.map.len() >= LINK_CACHE_MAX {
                guard.map.clear();
            }
            guard.map.insert(raw.to_string(), value.clone());
            return value;
        }
        resolve_in_canonical_root(root, raw)
    }
}

/// Invalidate every cached markdown block and file-link resolution: bump the link
/// generation (part of the block-cache key), clear both maps. Call on workspace switch,
/// file create/delete events (accept/revert), explorer/changes refresh and explicit
/// settings refresh; newly created files become clickable after the next such refresh.
pub(crate) fn invalidate_link_cache(ctx: &egui::Context) {
    {
        let links = link_cache_arc(ctx);
        if let Ok(mut guard) = links.lock() {
            guard.generation = guard.generation.wrapping_add(1);
            guard.map.clear();
        };
    }
    {
        let md = markdown_cache_arc(ctx);
        if let Ok(mut guard) = md.lock() {
            guard.entries.clear();
        };
    }
}

/// True for tokens that could plausibly be a path: no control characters (newlines/tabs)
/// and no URL scheme. Spaces are allowed so files such as `my notes.md` work; the
/// filesystem existence check is the real gate, so shell commands like `cargo test` still
/// never resolve unless a workspace file literally has that name.
fn plausible_path_token(token: &str) -> bool {
    !token.is_empty() && token.len() <= 1024 && !token.contains("://") && !token.chars().any(|c| c.is_control())
}

fn strip_wrapping_quotes(s: &str) -> &str {
    for q in ['"', '\'', '`'] {
        if s.len() >= 2 && s.starts_with(q) && s.ends_with(q) {
            return &s[1..s.len() - 1];
        }
    }
    s
}

/// Candidate `(path, line, col)` splits for a token: the whole token first, then with a
/// `#L12` / `#L12C4` / `#L12-L20` fragment removed, then with a trailing `:line` /
/// `:line:col` removed. Only numeric suffixes are split off, so Windows drive letters
/// (`C:\...`) stay intact; the caller checks each candidate against the filesystem.
fn ref_candidates(token: &str) -> Vec<(&str, Option<usize>, Option<usize>)> {
    let mut out: Vec<(&str, Option<usize>, Option<usize>)> = vec![(token, None, None)];
    if let Some((path, frag)) = token.rsplit_once('#') {
        if !path.is_empty() {
            let frag = frag.strip_prefix(['L', 'l']).unwrap_or(frag);
            let (line_part, rest) = match frag.find(['C', 'c', '-']) {
                Some(i) => (&frag[..i], Some(&frag[i..])),
                None => (frag, None),
            };
            if let Ok(line) = line_part.parse::<usize>() {
                if line > 0 {
                    let col = rest
                        .and_then(|r| r.strip_prefix(['C', 'c']))
                        .and_then(|c| c.split('-').next())
                        .and_then(|c| c.parse::<usize>().ok())
                        .filter(|c| *c > 0);
                    out.push((path, Some(line), col));
                }
            }
        }
    }
    if let Some((head, tail)) = token.rsplit_once(':') {
        if let Ok(last) = tail.parse::<usize>() {
            if !head.is_empty() {
                if last > 0 {
                    out.push((head, Some(last), None));
                }
                if let Some((head2, mid)) = head.rsplit_once(':') {
                    if let Ok(line) = mid.parse::<usize>() {
                        if !head2.is_empty() && line > 0 && last > 0 {
                            out.push((head2, Some(line), Some(last)));
                        }
                    }
                }
            }
        }
    }
    out
}

/// If `candidate` names an existing file inside `root` (canonical), return its
/// workspace-relative `/`-separated path.
fn workspace_file(root: &Path, candidate: &str) -> Option<String> {
    let normalized = candidate.replace('\\', "/");
    let p = Path::new(&normalized);
    let joined = if p.is_absolute() { p.to_path_buf() } else { root.join(p) };
    let resolved = joined.canonicalize().ok()?;
    if !resolved.is_file() {
        return None;
    }
    let rel = resolved.strip_prefix(root).ok()?;
    let rel = rel.to_string_lossy().replace('\\', "/");
    (!rel.is_empty()).then_some(rel)
}

fn resolve_in_canonical_root(root: &Path, raw: &str) -> Option<FileLink> {
    let token = raw.trim();
    if !plausible_path_token(token) {
        return None;
    }
    for (candidate, line, col) in ref_candidates(token) {
        let candidate = strip_wrapping_quotes(candidate.trim());
        if candidate.is_empty() || candidate.contains("://") {
            continue;
        }
        if let Some(path) = workspace_file(root, candidate) {
            let display = match (line, col) {
                (Some(l), Some(c)) => format!("{path}:{l}:{c}"),
                (Some(l), None) => format!("{path}:{l}"),
                _ => path.clone(),
            };
            return Some(FileLink { path, line, col, display });
        }
    }
    None
}

/// A clickable range inside the laid-out inline job text (char indices, matching
/// `epaint::text::CCursor::index` and `Galley` row char counts).
#[derive(Clone, Debug)]
struct LinkSpan {
    range: Range<usize>,
    link: FileLink,
}

/// Resolver + click sink threaded through one Markdown draw pass (and through the chat
/// timeline's helper functions).
pub struct LinkCtx<'a> {
    pub resolver: Option<&'a FileLinkResolver>,
    /// Invoked with the resolved target when a link is clicked (not when text is dragged).
    pub on_open: &'a mut dyn FnMut(FileLink),
    /// When set, every rendered file link records its screen rect (headless UI tests).
    pub rects: Option<&'a mut Vec<(FileLink, Rect)>>,
}

// ------------------------------------------------------------------ inline parser

#[cfg(test)]
fn inline_job_links(text: &str, font: FontId, pal: &Palette, resolver: Option<&FileLinkResolver>) -> (LayoutJob, Vec<LinkSpan>) {
    inline_job_links_sized(text, font, pal, resolver, INLINE_CODE_SIZE)
}

#[cfg(test)]
fn inline_job_links_sized(text: &str, font: FontId, pal: &Palette, resolver: Option<&FileLinkResolver>, code_size: f32) -> (LayoutJob, Vec<LinkSpan>) {
    inline_job_links_sized_cached(text, font, pal, resolver, code_size, None)
}

fn inline_job_links_sized_cached(
    text: &str,
    font: FontId,
    pal: &Palette,
    resolver: Option<&FileLinkResolver>,
    code_size: f32,
    link_cache: Option<&LinkCache>,
) -> (LayoutJob, Vec<LinkSpan>) {
    let mut job = LayoutJob::default();
    let mut links: Vec<LinkSpan> = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('\\') {
            let mut chars = after.chars();
            if let Some(ch) = chars.next().filter(|ch| matches!(ch, '`' | '*' | '[' | '\\')) {
                job.append(&ch.to_string(), 0.0, plain_format(font.clone(), pal.text));
                rest = &after[ch.len_utf8()..];
                continue;
            }
        }
        if let Some(after) = rest.strip_prefix('`') {
            if let Some(end) = after.find('`') {
                let code = &after[..end];
                let mut format = plain_format(FontId::monospace(code_size), pal.primary_ink);
                format.background = pal.code_bg;
                let link = resolver.and_then(|r| match link_cache {
                    Some(cache) => r.resolve_cached(code, cache),
                    None => r.resolve(code),
                });
                if link.is_some() {
                    // File references keep the inline-code background and gain a link underline.
                    format.underline = Stroke::new(1.0_f32, pal.primary_ink);
                }
                let start = job.text.chars().count();
                job.append(code, 0.0, format);
                if let Some(link) = link {
                    let len = code.chars().count();
                    if len > 0 {
                        links.push(LinkSpan { range: start..start + len, link });
                    }
                }
                rest = &after[end + 1..];
                continue;
            }
        }
        if let Some(after) = rest.strip_prefix("**") {
            if let Some(end) = after.find("**") {
                job.append(&after[..end], 0.0, plain_format(font.clone(), pal.primary_ink));
                rest = &after[end + 2..];
                continue;
            }
        }
        if let Some(after) = rest.strip_prefix('[') {
            if let (Some(label_end), Some(url_start)) = (after.find(']'), after.find("](")) {
                if label_end == url_start {
                    if let Some(url_end) = after[url_start + 2..].find(')') {
                        let label = &after[..label_end];
                        let url = &after[url_start + 2..url_start + 2 + url_end];
                        let mut format = plain_format(font.clone(), pal.primary_ink);
                        format.underline = Stroke::new(1.0_f32, pal.primary_ink);
                        // External links stay inert like before; a Markdown link that points at a
                        // workspace file becomes clickable across its label.
                        let link = resolver.and_then(|r| match link_cache {
                            Some(cache) => r.resolve_cached(url, cache),
                            None => r.resolve(url),
                        });
                        let start = job.text.chars().count();
                        job.append(label, 0.0, format);
                        if let Some(link) = link {
                            let len = label.chars().count();
                            if len > 0 {
                                links.push(LinkSpan { range: start..start + len, link });
                            }
                        }
                        rest = &after[url_start + 2 + url_end + 1..];
                        continue;
                    }
                }
            }
        }

        let next = rest.char_indices().skip(1).find(|(_, ch)| matches!(ch, '`' | '*' | '[' | '\\')).map(|(index, _)| index).unwrap_or(rest.len());
        append_plain(&mut job, &rest[..next], &font, pal);
        rest = &rest[next..];
    }
    (job, links)
}

/// Styled inline text with only visual formatting (no file links).
#[cfg(test)]
fn inline_job(text: &str, font: FontId, pal: &Palette) -> LayoutJob {
    inline_job_links(text, font, pal, None).0
}

// ------------------------------------------------------------------ link hit testing

/// Char index under `pos` (galley-local) with glyph precision: the pointer over either
/// half of a glyph maps to that glyph (unlike `Galley::cursor_from_pos`, which maps to
/// the nearest caret boundary and would miss the right half of a link's last character).
fn char_index_at(galley: &Galley, pos: egui::Vec2) -> Option<usize> {
    let mut base = 0usize;
    for placed in &galley.rows {
        let rect = placed.rect();
        if pos.y >= rect.top() && pos.y <= rect.bottom() {
            for (i, glyph) in placed.glyphs.iter().enumerate() {
                let x0 = placed.pos.x + glyph.pos.x;
                let x1 = x0 + glyph.advance_width;
                if pos.x >= x0 - 0.5 && pos.x <= x1 + 0.5 {
                    return Some(base + i);
                }
            }
            return None;
        }
        base += placed.char_count_including_newline();
    }
    None
}

/// The link span under `pos` (galley-local), if any.
fn hit_link<'a>(galley: &Galley, links: &'a [LinkSpan], pos: egui::Vec2) -> Option<&'a LinkSpan> {
    let index = char_index_at(galley, pos)?;
    links.iter().find(|span| span.range.contains(&index))
}

/// Screen rect covering `range` (char indices) of an already laid-out galley.
#[cfg(test)]
fn span_screen_rect(galley: &Galley, galley_pos: Pos2, range: &Range<usize>) -> Option<Rect> {
    let offset = galley_pos.to_vec2();
    let mut base = 0usize;
    let mut out: Option<Rect> = None;
    for placed in &galley.rows {
        for (i, glyph) in placed.glyphs.iter().enumerate() {
            let index = base + i;
            if index >= range.start && index < range.end {
                let r = glyph.logical_rect().translate(placed.pos.to_vec2() + offset);
                out = Some(match out {
                    Some(prev) => prev.union(r),
                    None => r,
                });
            }
        }
        base += placed.char_count_including_newline();
        if base >= range.end {
            break;
        }
    }
    out
}

/// Screen rect of every link span in one pass over the galley rows/glyphs, appended in
/// span order (same rects the per-span `span_screen_rect` loop produces, without re-scanning
/// the galley prefix for each link). Spans come from the inline parser in ascending,
/// non-overlapping char-range order.
fn append_span_screen_rects(galley: &Galley, galley_pos: Pos2, links: &[LinkSpan], out: &mut Vec<(FileLink, Rect)>) {
    if links.is_empty() {
        return;
    }
    let offset = galley_pos.to_vec2();
    let mut rects: Vec<Option<Rect>> = vec![None; links.len()];
    let mut next_span = 0usize;
    let mut base = 0usize;
    for placed in &galley.rows {
        let row_len = placed.char_count_including_newline();
        for (i, glyph) in placed.glyphs.iter().enumerate() {
            let index = base + i;
            while next_span < links.len() && links[next_span].range.end <= index {
                next_span += 1;
            }
            let mut s = next_span;
            while s < links.len() && links[s].range.start <= index {
                if index < links[s].range.end {
                    let r = glyph.logical_rect().translate(placed.pos.to_vec2() + offset);
                    rects[s] = Some(match rects[s] {
                        Some(prev) => prev.union(r),
                        None => r,
                    });
                }
                s += 1;
            }
        }
        base += row_len;
        if next_span >= links.len() || links.last().is_some_and(|l| l.range.end <= base) {
            break;
        }
    }
    for (span, rect) in links.iter().zip(rects) {
        if let Some(rect) = rect {
            out.push((span.link.clone(), rect));
        }
    }
}

/// Draw a wrapped label like `Label::new(job).wrap()` (same layout and painting), while
/// keeping the laid-out galley for link hover/click hit testing. The label senses clicks
/// so a plain click opens a link; drag selection is handled globally by `crate::selection`
/// (a drag never registers as a click).
fn link_label(ui: &mut Ui, job: LayoutJob, links: &[LinkSpan], ctx: &mut LinkCtx<'_>) {
    let label = Label::new(job).wrap().sense(Sense::click());
    let (galley_pos, galley, response) = label.layout_in_ui(ui);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, ui.is_enabled(), galley.text()));

    if ui.is_rect_visible(response.rect) {
        let response_color = ui.style().visuals.text_color();
        let underline = if response.has_focus() || response.highlighted() { Stroke::new(1.0_f32, response_color) } else { Stroke::NONE };
        ui.painter().add(egui::epaint::TextShape::new(galley_pos, galley.clone(), response_color).with_underline(underline));
    }

    if links.is_empty() {
        return;
    }
    if let Some(rects) = ctx.rects.as_deref_mut() {
        append_span_screen_rects(&galley, galley_pos, links, rects);
    }

    // Hover feedback only while not drag-selecting text over the link.
    if !ui.input(|i| i.pointer.primary_down()) {
        if let Some(span) = response.hover_pos().and_then(|pointer| hit_link(&galley, links, pointer - galley_pos)) {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            let text = format!("{}\n{}", t("Open file"), span.link.display);
            let _ = egui::Tooltip::for_widget(&response).at_pointer().show(|ui| {
                ui.label(text);
            });
        }
    }
    if response.clicked() {
        if let Some(span) = response.interact_pointer_pos().and_then(|pointer| hit_link(&galley, links, pointer - galley_pos)) {
            (ctx.on_open)(span.link.clone());
        }
    }
}

// ------------------------------------------------------------------ block renderer

/// One table cell of a parsed Markdown table: the header row keeps plain strings (drawn as
/// strong labels), body cells carry their pre-built inline job + link spans.
enum MdCell {
    Header(String),
    Body { job: LayoutJob, spans: Vec<LinkSpan> },
}

/// A parsed Markdown block with its inline `LayoutJob`s and resolved link spans already
/// built. `wrap.max_width` is left for draw time (it depends on the available width), so
/// cached jobs are palette/size-specific but width-independent.
enum MdBlock {
    Paragraph { job: LayoutJob, spans: Vec<LinkSpan> },
    Heading { level: usize, text: String },
    ListItem { indent: usize, marker: String, job: LayoutJob, spans: Vec<LinkSpan> },
    Quote { job: LayoutJob, spans: Vec<LinkSpan> },
    Code { lang: String, job: LayoutJob, id: String },
    Table { id: String, rows: Vec<Vec<MdCell>> },
    Rule,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct MdCacheKey {
    text_len: usize,
    text_hash: u64,
    pal_hash: u64,
    body_size_bits: u32,
    resolver_key: u64,
    link_gen: u64,
}

#[derive(Default)]
struct MarkdownCache {
    entries: HashMap<MdCacheKey, Arc<Vec<MdBlock>>>,
}

/// Bound on cached messages/documents (code-block jobs dominate the size).
const MARKDOWN_CACHE_MAX: usize = 64;

fn markdown_cache_arc(ctx: &egui::Context) -> Arc<Mutex<MarkdownCache>> {
    ctx.data_mut(|d| d.get_temp_mut_or_default::<Arc<Mutex<MarkdownCache>>>(egui::Id::new("tea-markdown-block-cache")).clone())
}

/// Parse `text` into cached blocks. Every input that affects the produced jobs/spans is in
/// the key: text content, palette, body size, workspace root (resolver identity) and the
/// link-cache generation (bumped when files may have appeared/disappeared).
fn cached_markdown(ui_ctx: &egui::Context, pal: &Palette, text: &str, resolver: Option<&FileLinkResolver>, body_size: f32) -> Arc<Vec<MdBlock>> {
    let link_cache = link_cache_arc(ui_ctx);
    let link_gen = link_cache.lock().map(|g| g.generation).unwrap_or(0);
    let key = MdCacheKey {
        text_len: text.len(),
        text_hash: crate::ui::hash_bytes(text.as_bytes()),
        pal_hash: crate::ui::palette_hash(pal),
        body_size_bits: body_size.to_bits(),
        resolver_key: resolver.map(|r| r.cache_key()).unwrap_or(0),
        link_gen,
    };
    let cache = markdown_cache_arc(ui_ctx);
    if let Ok(guard) = cache.lock() {
        if let Some(hit) = guard.entries.get(&key) {
            return Arc::clone(hit);
        }
    }
    let blocks = Arc::new(build_markdown_blocks(text, pal, resolver, &link_cache, body_size));
    if let Ok(mut guard) = cache.lock() {
        if guard.entries.len() >= MARKDOWN_CACHE_MAX {
            guard.entries.clear();
        }
        guard.entries.insert(key, Arc::clone(&blocks));
    }
    blocks
}

fn build_markdown_blocks(text: &str, pal: &Palette, resolver: Option<&FileLinkResolver>, link_cache: &LinkCache, body_size: f32) -> Vec<MdBlock> {
    let stable = stable_id(text);
    let lines: Vec<&str> = text.split('\n').collect();
    let mut blocks: Vec<MdBlock> = Vec::new();
    let mut index = 0usize;
    let mut paragraph_lines: Vec<String> = Vec::new();
    let code_size = body_size * INLINE_CODE_RATIO;

    fn flush_paragraph(
        blocks: &mut Vec<MdBlock>,
        paragraph_lines: &mut Vec<String>,
        pal: &Palette,
        resolver: Option<&FileLinkResolver>,
        link_cache: &LinkCache,
        body_size: f32,
        code_size: f32,
    ) {
        if paragraph_lines.is_empty() {
            return;
        }
        let joined = paragraph_lines.join("\n");
        let (job, spans) = inline_job_links_sized_cached(&joined, FontId::proportional(body_size), pal, resolver, code_size, Some(link_cache));
        blocks.push(MdBlock::Paragraph { job, spans });
        paragraph_lines.clear();
    }

    while index < lines.len() {
        let line = lines[index];
        let trimmed = line.trim();

        if trimmed.starts_with("```") {
            flush_paragraph(&mut blocks, &mut paragraph_lines, pal, resolver, link_cache, body_size, code_size);
            let language = trimmed.trim_start_matches('`').trim().to_string();
            index += 1;
            let mut code_lines = Vec::new();
            while index < lines.len() && !lines[index].trim_start().starts_with("```") {
                code_lines.push(lines[index]);
                index += 1;
            }
            if index < lines.len() {
                index += 1;
            }
            let code = code_lines.join("\n");
            let scale = (body_size / BODY_SIZE).clamp(0.8, 1.2);
            let job = crate::syntax::highlight(code_language_path(&language), code.trim_end_matches('\n'), &code_font(12.2 * scale), pal);
            blocks.push(MdBlock::Code { lang: language, job, id: format!("{stable}-{index}") });
            continue;
        }

        if trimmed.is_empty() {
            flush_paragraph(&mut blocks, &mut paragraph_lines, pal, resolver, link_cache, body_size, code_size);
            index += 1;
            continue;
        }

        let heading_level = trimmed.chars().take_while(|ch| *ch == '#').count();
        if (1..=6).contains(&heading_level) && trimmed.chars().nth(heading_level) == Some(' ') {
            flush_paragraph(&mut blocks, &mut paragraph_lines, pal, resolver, link_cache, body_size, code_size);
            let text = trimmed.trim_start_matches('#').trim().to_string();
            blocks.push(MdBlock::Heading { level: heading_level, text });
            index += 1;
            continue;
        }

        if let Some((indent, marker, item_text)) = list_parts(line) {
            flush_paragraph(&mut blocks, &mut paragraph_lines, pal, resolver, link_cache, body_size, code_size);
            let (job, spans) = inline_job_links_sized_cached(&item_text, FontId::proportional(body_size), pal, resolver, code_size, Some(link_cache));
            blocks.push(MdBlock::ListItem { indent, marker, job, spans });
            index += 1;
            continue;
        }

        if trimmed.starts_with('>') {
            flush_paragraph(&mut blocks, &mut paragraph_lines, pal, resolver, link_cache, body_size, code_size);
            let mut quoted = Vec::new();
            while index < lines.len() && lines[index].trim_start().starts_with('>') {
                quoted.push(lines[index].trim_start().trim_start_matches('>').trim_start().to_string());
                index += 1;
            }
            let size = 12.8 * (body_size / BODY_SIZE).clamp(0.85, 1.1);
            let (job, spans) =
                inline_job_links_sized_cached(&quoted.join("\n"), FontId::proportional(size), pal, resolver, size * INLINE_CODE_RATIO, Some(link_cache));
            blocks.push(MdBlock::Quote { job, spans });
            continue;
        }

        if index + 1 < lines.len() && line.contains('|') && is_table_separator(lines[index + 1]) {
            flush_paragraph(&mut blocks, &mut paragraph_lines, pal, resolver, link_cache, body_size, code_size);
            let mut rows = vec![split_table_row(line)];
            index += 2;
            while index < lines.len() && lines[index].contains('|') && !lines[index].trim().is_empty() {
                rows.push(split_table_row(lines[index]));
                index += 1;
            }
            let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
            let mut cells: Vec<Vec<MdCell>> = Vec::with_capacity(rows.len());
            if columns > 0 {
                let scale = (body_size / BODY_SIZE).clamp(0.8, 1.2);
                let cell_size = 12.2 * scale;
                for (row_index, row) in rows.iter().enumerate() {
                    let mut out_row = Vec::with_capacity(columns);
                    for column in 0..columns {
                        let value = row.get(column).map(String::as_str).unwrap_or("");
                        if row_index == 0 {
                            out_row.push(MdCell::Header(value.to_string()));
                        } else {
                            let (job, spans) = inline_job_links_sized_cached(
                                value,
                                FontId::proportional(cell_size),
                                pal,
                                resolver,
                                cell_size * INLINE_CODE_RATIO,
                                Some(link_cache),
                            );
                            out_row.push(MdCell::Body { job, spans });
                        }
                    }
                    cells.push(out_row);
                }
            }
            blocks.push(MdBlock::Table { id: format!("{stable}-{index}"), rows: cells });
            continue;
        }

        if matches!(trimmed, "---" | "***" | "___") {
            flush_paragraph(&mut blocks, &mut paragraph_lines, pal, resolver, link_cache, body_size, code_size);
            blocks.push(MdBlock::Rule);
            index += 1;
            continue;
        }

        paragraph_lines.push(line.to_string());
        index += 1;
    }
    flush_paragraph(&mut blocks, &mut paragraph_lines, pal, resolver, link_cache, body_size, code_size);
    blocks
}

fn heading(ui: &mut Ui, pal: &Palette, level: usize, text: &str, body_size: f32) {
    let scale = body_size / BODY_SIZE;
    let size = match level {
        1 => 17.0,
        2 => 15.5,
        3 => 14.5,
        _ => 13.5,
    } * scale;
    let text = text.trim_end_matches('#').trim();
    ui.add(Label::new(RichText::new(text).size(size).color(pal.text).strong()).wrap().selectable(false));
    if level <= 2 {
        ui.add_space(4.0);
    } else {
        ui.add_space(2.0);
    }
}

fn list_item_cached(ui: &mut Ui, pal: &Palette, marker: &str, job: &LayoutJob, spans: &[LinkSpan], indent: usize, ctx: &mut LinkCtx<'_>, body_size: f32) {
    let scale = body_size / BODY_SIZE;
    ui.horizontal(|ui| {
        ui.add_space((indent.min(4) * 14) as f32 + 4.0);
        ui.add_sized([22.0, 18.0], Label::new(RichText::new(marker).size(12.5 * scale).color(pal.primary_ink)).halign(Align::Min));
        let width = (ui.available_width() - 4.0).max(80.0);
        let mut job = job.clone();
        job.wrap.max_width = width;
        link_label(ui, job, spans, ctx);
    });
    ui.add_space(3.0);
}

fn quote_cached(ui: &mut Ui, pal: &Palette, job: &LayoutJob, spans: &[LinkSpan], ctx: &mut LinkCtx<'_>, body_size: f32) {
    egui::Frame::new()
        .fill(pal.surface_2)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(crate::ui::R_MD))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            let mut job = job.clone();
            job.wrap.max_width = ui.available_width().max(80.0);
            link_label(ui, job, spans, ctx);
        });
    ui.add_space(7.0 * (body_size / BODY_SIZE).clamp(0.8, 1.2));
}

fn code_language_path(lang: &str) -> &'static str {
    match lang.trim().to_ascii_lowercase().as_str() {
        "rust" | "rs" => "snippet.rs",
        "python" | "py" => "snippet.py",
        "javascript" | "js" | "jsx" | "typescript" | "ts" | "tsx" => "snippet.ts",
        "c" | "h" | "cpp" | "c++" | "cc" | "cxx" => "snippet.cpp",
        "json" => "snippet.json",
        "markdown" | "md" => "snippet.md",
        _ => "snippet.txt",
    }
}

fn code_block_cached(ui: &mut Ui, pal: &Palette, lang: &str, job: &LayoutJob, id: &str, body_size: f32) {
    let scale = (body_size / BODY_SIZE).clamp(0.8, 1.2);
    egui::Frame::new()
        .fill(pal.code_bg)
        .stroke(Stroke::new(1.0_f32, pal.border))
        .corner_radius(CornerRadius::same(crate::ui::R_LG))
        .inner_margin(Margin::symmetric(11, 9))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            if !lang.trim().is_empty() {
                ui.label(RichText::new(lang.trim()).size(11.0 * scale).color(pal.muted));
                ui.add_space(3.0);
            }
            ScrollArea::horizontal().scroll_source(crate::ui::wheel_scroll()).id_salt(("markdown-code", id)).auto_shrink([false, true]).show(ui, |ui| {
                ui.add(Label::new(job.clone()).selectable(false));
            });
        });
    ui.add_space(8.0);
}

fn split_table_row(line: &str) -> Vec<String> {
    line.trim().trim_matches('|').split('|').map(|cell| cell.trim().to_string()).collect()
}

fn is_table_separator(line: &str) -> bool {
    let cells = split_table_row(line);
    !cells.is_empty()
        && cells.iter().all(|cell| {
            let cell = cell.trim_matches(':');
            cell.len() >= 3 && cell.chars().all(|ch| ch == '-')
        })
}

fn table_cached(ui: &mut Ui, pal: &Palette, rows: &[Vec<MdCell>], id: &str, ctx: &mut LinkCtx<'_>, body_size: f32) {
    if rows.is_empty() {
        return;
    }
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    if columns == 0 {
        return;
    }
    let scale = (body_size / BODY_SIZE).clamp(0.8, 1.2);
    let cell_size = 12.2 * scale;
    ScrollArea::horizontal().scroll_source(crate::ui::wheel_scroll()).id_salt(("markdown-table", id)).auto_shrink([false, true]).show(ui, |ui| {
        Grid::new(("markdown-grid", id)).striped(true).spacing([18.0, 7.0]).show(ui, |ui| {
            for row in rows {
                for cell in row {
                    match cell {
                        MdCell::Header(value) => {
                            ui.add(Label::new(RichText::new(value.as_str()).size(cell_size).color(pal.text).strong()).selectable(false));
                        }
                        MdCell::Body { job, spans } => {
                            let mut job = job.clone();
                            job.wrap.max_width = 230.0;
                            link_label(ui, job, spans, ctx);
                        }
                    }
                }
                ui.end_row();
            }
        });
    });
    ui.add_space(8.0);
}

fn stable_id(text: &str) -> String {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    format!("{:x}", hasher.finish())
}

fn list_parts(line: &str) -> Option<(usize, String, String)> {
    let indent = line.chars().take_while(|ch| *ch == ' ' || *ch == '\t').count() / 2;
    let trimmed = line.trim_start();
    for marker in ["- ", "* ", "+ "] {
        if let Some(text) = trimmed.strip_prefix(marker) {
            return Some((indent, "•".to_string(), text.to_string()));
        }
    }
    let digit_count = trimmed.chars().take_while(char::is_ascii_digit).count();
    if digit_count > 0 {
        let (number, tail) = trimmed.split_at(digit_count);
        if let Some(text) = tail.strip_prefix(". ") {
            return Some((indent, format!("{number}."), text.to_string()));
        }
    }
    None
}

/// Render assistant Markdown into `ui` using the active palette (no clickable file links;
/// used by the Help window and other plain Markdown surfaces).
pub fn draw(ui: &mut Ui, pal: &Palette, text: &str) {
    draw_with_links_sized(ui, pal, text, None, &mut |_: FileLink| {}, None, BODY_SIZE);
}

/// Compact-size variant of [`draw`] for embedded previews (tool cards). `body_size` scales
/// headings, lists, quotes, tables and code blocks proportionally.
pub fn draw_sized(ui: &mut Ui, pal: &Palette, text: &str, body_size: f32) {
    draw_with_links_sized(ui, pal, text, None, &mut |_: FileLink| {}, None, body_size);
}

/// Render assistant Markdown where inline code spans and Markdown links that resolve to
/// an existing workspace file via `resolver` are clickable: pointing-hand cursor, tooltip
/// (`Open file` + target path), link underline, and a click (never a drag-selection)
/// invokes `on_open`. Text selection/copy keeps working. When `rects` is given, every
/// visible link span's screen rect is recorded there (hover/click hit-testing + tests).
pub fn draw_with_links(
    ui: &mut Ui,
    pal: &Palette,
    text: &str,
    resolver: Option<&FileLinkResolver>,
    on_open: &mut dyn FnMut(FileLink),
    rects: Option<&mut Vec<(FileLink, Rect)>>,
) {
    draw_with_links_sized(ui, pal, text, resolver, on_open, rects, BODY_SIZE);
}

/// [`draw_with_links`] with an explicit body font size (compact embedded previews).
pub fn draw_with_links_sized(
    ui: &mut Ui,
    pal: &Palette,
    text: &str,
    resolver: Option<&FileLinkResolver>,
    on_open: &mut dyn FnMut(FileLink),
    rects: Option<&mut Vec<(FileLink, Rect)>>,
    body_size: f32,
) {
    let mut ctx = LinkCtx { resolver, on_open, rects };
    draw_markdown(ui, pal, text, &mut ctx, body_size.clamp(10.0, 20.0));
}

fn draw_markdown(ui: &mut Ui, pal: &Palette, text: &str, ctx: &mut LinkCtx<'_>, body_size: f32) {
    let blocks = cached_markdown(ui.ctx(), pal, text, ctx.resolver, body_size);
    for block in blocks.iter() {
        match block {
            MdBlock::Paragraph { job, spans } => {
                let mut job = job.clone();
                job.wrap.max_width = ui.available_width().max(80.0);
                link_label(ui, job, spans, ctx);
                ui.add_space(7.0 * (body_size / BODY_SIZE).clamp(0.8, 1.2));
            }
            MdBlock::Heading { level, text } => heading(ui, pal, *level, text, body_size),
            MdBlock::ListItem { indent, marker, job, spans } => list_item_cached(ui, pal, marker, job, spans, *indent, ctx, body_size),
            MdBlock::Quote { job, spans } => quote_cached(ui, pal, job, spans, ctx, body_size),
            MdBlock::Code { lang, job, id } => code_block_cached(ui, pal, lang, job, id, body_size),
            MdBlock::Table { id, rows } => table_cached(ui, pal, rows, id, ctx, body_size),
            MdBlock::Rule => {
                ui.separator();
                ui.add_space(5.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ThemeId;

    fn job_text(job: &LayoutJob) -> String {
        job.sections.iter().map(|section| job.text[section.byte_range.clone()].to_string()).collect()
    }

    fn temp_ws(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("tea_md_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("docs")).unwrap();
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::write(d.join("README.md"), "# demo\nline two\n").unwrap();
        std::fs::write(d.join("docs/HELP.md"), "# help\n").unwrap();
        std::fs::write(d.join("src/lib.rs"), "pub fn x() {}\n").unwrap();
        d
    }

    #[test]
    fn inline_markup_is_visual_but_unknown_html_stays_literal() {
        let pal = ThemeId::Light.palette();
        let job = inline_job("Use `cargo test`, **carefully**, see [docs](https://example.test), <b>raw</b>", FontId::proportional(BODY_SIZE), pal);
        let text = job_text(&job);
        assert_eq!(text, "Use cargo test, carefully, see docs, <b>raw</b>");
        assert!(job.sections.iter().any(|section| section.format.background == pal.code_bg));
        assert!(job.sections.iter().any(|section| section.format.underline.width > 0.0));
    }

    #[test]
    fn table_separator_and_list_markers_parse() {
        assert!(is_table_separator("| --- | :---: | ---: |"));
        assert!(!is_table_separator("| a | b |"));
        assert_eq!(list_parts("  - nested"), Some((1, "•".to_string(), "nested".to_string())));
        assert_eq!(list_parts("12. twelfth"), Some((0, "12.".to_string(), "twelfth".to_string())));
    }

    #[test]
    fn file_reference_resolver_accepts_workspace_files_and_rejects_commands_urls_and_escapes() {
        let ws = temp_ws("resolve");
        let parent_file = ws.parent().unwrap().join(format!("tea_md_outside_{}.txt", std::process::id()));
        std::fs::write(&parent_file, "outside").unwrap();
        let resolver = FileLinkResolver::new(Some(&ws));

        // Plain, relative, dot-relative, nested and absolute paths inside the workspace.
        assert_eq!(resolver.resolve("README.md").map(|l| (l.path, l.line, l.col)), Some(("README.md".into(), None, None)));
        assert_eq!(resolver.resolve("docs/HELP.md").map(|l| l.path), Some("docs/HELP.md".into()));
        assert_eq!(resolver.resolve("./src/lib.rs").map(|l| l.path), Some("src/lib.rs".into()));
        assert_eq!(resolver.resolve("src\\lib.rs").map(|l| l.path), Some("src/lib.rs".into()));
        let abs = ws.join("docs").join("HELP.md");
        assert_eq!(resolver.resolve(&abs.to_string_lossy()).map(|l| l.path), Some("docs/HELP.md".into()));
        // Line suffixes: :line, :line:col and #Lline / #LlineCcol.
        let at = resolver.resolve("docs/HELP.md:12").expect("line suffix");
        assert_eq!((at.path.as_str(), at.line, at.col, at.display.as_str()), ("docs/HELP.md", Some(12), None, "docs/HELP.md:12"));
        let at = resolver.resolve("src/lib.rs:3:7").expect("line:col suffix");
        assert_eq!((at.path.as_str(), at.line, at.col), ("src/lib.rs", Some(3), Some(7)));
        let at = resolver.resolve("docs/HELP.md#L8").expect("#L suffix");
        assert_eq!((at.line, at.col), (Some(8), None));
        let at = resolver.resolve("docs/HELP.md#L8C4").expect("#L..C suffix");
        assert_eq!((at.line, at.col), (Some(8), Some(4)));
        // Quoted reference inside inline code.
        assert_eq!(resolver.resolve("\"README.md\"").map(|l| l.path), Some("README.md".into()));
        // Non-files stay non-clickable.
        for raw in [
            "cargo test",
            "git log --oneline",
            "https://example.com/docs",
            "mailto:a@b.test",
            "missing.rs",
            "docs",
            "src/../../etc/passwd",
            "",
            "   ",
            "README.md:0",
        ] {
            assert_eq!(resolver.resolve(raw), None, "{raw:?} must not resolve");
        }
        // A path that escapes the workspace (even if the file exists) is rejected.
        let escape = format!("../{}", parent_file.file_name().unwrap().to_string_lossy());
        assert_eq!(resolver.resolve(&escape), None, "paths outside the workspace are rejected");
        assert_eq!(resolver.resolve(&parent_file.to_string_lossy()), None, "absolute paths outside the workspace are rejected");
        let _ = std::fs::remove_file(&parent_file);
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[test]
    fn inline_job_links_marks_only_existing_file_references() {
        let ws = temp_ws("inline");
        let resolver = FileLinkResolver::new(Some(&ws));
        let pal = ThemeId::Light.palette();
        let (job, links) = inline_job_links(
            "已写入 `README.md`（5109 字节），运行 `cargo test`，见 [帮助](docs/HELP.md#L2) 与 [web](https://example.test)",
            FontId::proportional(BODY_SIZE),
            pal,
            Some(&resolver),
        );
        let texts: Vec<(String, String)> = links
            .iter()
            .map(|span| {
                let text: String = job.text.chars().skip(span.range.start).take(span.range.end - span.range.start).collect();
                (text, span.link.display.clone())
            })
            .collect();
        assert_eq!(
            texts,
            vec![("README.md".to_string(), "README.md".to_string()), ("帮助".to_string(), "docs/HELP.md:2".to_string())],
            "only the workspace file reference and the workspace Markdown link are clickable"
        );
        // The clickable inline code keeps its code background and gains an underline.
        let readme = job.sections.iter().find(|section| &job.text[section.byte_range.clone()] == "README.md").expect("README section");
        assert_eq!(readme.format.background, pal.code_bg);
        assert!(readme.format.underline.width > 0.0);
        // Commands keep the plain inline-code look (no underline).
        let cmd = job.sections.iter().find(|section| &job.text[section.byte_range.clone()] == "cargo test").expect("command section");
        assert_eq!(cmd.format.background, pal.code_bg);
        assert_eq!(cmd.format.underline.width, 0.0);
        // Without a resolver nothing is clickable.
        let (_, none) = inline_job_links("`README.md`", FontId::proportional(BODY_SIZE), pal, None);
        assert!(none.is_empty());
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[test]
    fn hit_test_maps_pointer_glyphs_to_link_spans() {
        let ws = temp_ws("hit");
        let resolver = FileLinkResolver::new(Some(&ws));
        let pal = ThemeId::Light.palette();
        let (mut job, spans) = inline_job_links("see `README.md` now", FontId::proportional(BODY_SIZE), pal, Some(&resolver));
        job.wrap.max_width = 600.0;
        let mut checked = false;
        let ctx = egui::Context::default();
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0))), ..Default::default() };
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let galley = ui.fonts_mut(|f| f.layout_job(job.clone()));
                // Glyph 4 is the 'R' of README.md ("see " is 4 chars); the pointer inside it hits the link.
                let glyph = galley.rows[0].glyphs[4].logical_rect().translate(galley.rows[0].pos.to_vec2());
                let hit = hit_link(&galley, &spans, glyph.center().to_vec2());
                assert_eq!(hit.map(|s| s.link.path.as_str()), Some("README.md"), "pointer over the file reference hits the link span");
                // Its last glyph's right half still hits (glyph-accurate, not caret-boundary).
                let last = galley.rows[0].glyphs[4 + "README.md".len() - 1].logical_rect().translate(galley.rows[0].pos.to_vec2());
                let right_half = egui::vec2(last.left() + last.width() * 0.9, last.center().y);
                assert_eq!(hit_link(&galley, &spans, right_half).map(|s| s.link.path.as_str()), Some("README.md"));
                // The plain word "see" and the word after the span are not links.
                assert!(hit_link(&galley, &spans, egui::vec2(1.0, glyph.center().y - glyph.top() + 1.0)).is_none());
                let after = galley.rows[0].glyphs[4 + "README.md".len() + 1].logical_rect().translate(galley.rows[0].pos.to_vec2());
                assert!(hit_link(&galley, &spans, after.center().to_vec2()).is_none(), "plain text after the link is not clickable");
                // The recorded screen rect covers the link glyphs.
                let rect = span_screen_rect(&galley, Pos2::ZERO, &spans[0].range).expect("link rect");
                assert!(rect.contains(glyph.center()), "link rect {rect:?} contains its first glyph");
                checked = true;
            });
        });
        assert!(checked, "headless layout pass ran");
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[test]
    fn scaled_inline_code_uses_the_requested_code_size() {
        let pal = ThemeId::Light.palette();
        let (job, _) = inline_job_links_sized("use `x` here", FontId::proportional(12.0), pal, None, 11.0);
        let code = job.sections.iter().find(|s| &job.text[s.byte_range.clone()] == "x").expect("inline code section");
        assert_eq!(code.format.font_id.size, 11.0);
        // Default wrapper keeps the legacy 12.5 px inline-code size.
        let (default_job, _) = inline_job_links("use `x` here", FontId::proportional(BODY_SIZE), pal, None);
        let default_code = default_job.sections.iter().find(|s| &default_job.text[s.byte_range.clone()] == "x").unwrap();
        assert_eq!(default_code.format.font_id.size, 12.5);
    }

    #[test]
    fn sized_draw_renders_markdown_headlessly_without_panicking() {
        let pal = ThemeId::Light.palette();
        let ctx = egui::Context::default();
        let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(600.0, 800.0))), ..Default::default() };
        let mut rendered_h = 0.0;
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                ui.set_width(500.0);
                let top = ui.cursor().top();
                draw_sized(ui, pal, "# Title\n\n- **bold** item\n- second\n\n| a | b |\n| --- | --- |\n| 1 | 2 |\n\n```rust\nfn main() {}\n```", 12.0);
                rendered_h = ui.cursor().top() - top;
            });
        });
        assert!(rendered_h > 40.0, "compact Markdown rendered content (height {rendered_h})");
    }
    #[test]
    fn markdown_block_and_link_caches_invalidate_on_explicit_refresh() {
        let ws = temp_ws("cache");
        let pal = ThemeId::Light.palette();
        let ctx = egui::Context::default();
        let render = |ctx: &egui::Context, text: &str| -> Vec<(FileLink, Rect)> {
            let resolver = FileLinkResolver::new(Some(&ws));
            let mut rects: Vec<(FileLink, Rect)> = Vec::new();
            let mut on_open = |_: FileLink| {};
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(800.0, 600.0))), ..Default::default() };
            let _ = ctx.run(input, |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let mut link_ctx = LinkCtx { resolver: Some(&resolver), on_open: &mut on_open, rects: Some(&mut rects) };
                    draw_markdown(ui, pal, text, &mut link_ctx, BODY_SIZE);
                });
            });
            rects
        };
        let text = "See `README.md` and `docs/new_file.md`.";
        let first = render(&ctx, text);
        assert_eq!(first.iter().map(|(l, _)| l.path.as_str()).collect::<Vec<_>>(), vec!["README.md"]);
        // A file created after the first render stays unresolved while the cache is warm...
        std::fs::write(ws.join("docs/new_file.md"), "# new\n").unwrap();
        let cached = render(&ctx, text);
        assert_eq!(cached.iter().map(|(l, _)| l.path.as_str()).collect::<Vec<_>>(), vec!["README.md"]);
        // ...until the explicit invalidation hook bumps the link generation and clears both caches.
        invalidate_link_cache(&ctx);
        let refreshed = render(&ctx, text);
        let names: Vec<&str> = refreshed.iter().map(|(l, _)| l.path.as_str()).collect();
        assert!(names.contains(&"README.md") && names.contains(&"docs/new_file.md"), "invalidation re-resolves links: {names:?}");
        let _ = std::fs::remove_dir_all(&ws);
    }


    /// INV-B-33: the inline Markdown parser terminates on arbitrary input,
    /// never panics on UTF-8, covers the produced text exactly once, keeps link
    /// spans as non-empty char ranges into `job.text`, and only links files
    /// resolved inside the workspace.
    mod inv_b33_props {
        use super::*;
        use proptest::prelude::*;

        fn prop_cfg() -> ProptestConfig {
            ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
        }

        fn input_units() -> impl Strategy<Value = String> {
            prop::collection::vec(
                prop_oneof![
                    Just("`README.md`".to_string()),
                    Just("[x](docs/HELP.md)".to_string()),
                    Just("[wiki](src/lib.rs:3:7)".to_string()),
                    Just("[web](https://example.test)".to_string()),
                    Just("**bold**".to_string()),
                    Just("\\`".to_string()),
                    Just("``".to_string()),
                    Just("[]()".to_string()),
                    Just("`".to_string()),
                    Just("*".to_string()),
                    Just("\\".to_string()),
                    Just("[".to_string()),
                    Just("](".to_string()),
                    Just(")".to_string()),
                    Just("中".to_string()),
                    Just("😀".to_string()),
                    Just("\n".to_string()),
                    Just("<b>".to_string()),
                    Just("a b ".to_string()),
                ],
                0..14,
            )
            .prop_map(|v| v.concat())
        }

        proptest! {
            #![proptest_config(prop_cfg())]

            #[test]
            fn prop_inv_b33_inline_parser_terminates_covers_and_links_inside_workspace(text in input_units()) {
                let ws = temp_ws("b33prop");
                let resolver = FileLinkResolver::new(Some(&ws));
                let pal = ThemeId::Light.palette();
                let font = FontId::proportional(BODY_SIZE);
                let (job, links) = inline_job_links_sized(&text, font.clone(), pal, Some(&resolver), INLINE_CODE_SIZE);
                // Sections cover job.text exactly once (ordered, contiguous).
                let mut cursor = 0usize;
                for s in &job.sections {
                    prop_assert_eq!(s.byte_range.start, cursor, "text={:?}", text);
                    prop_assert!(job.text.is_char_boundary(s.byte_range.start));
                    prop_assert!(job.text.is_char_boundary(s.byte_range.end));
                    cursor = s.byte_range.end;
                }
                prop_assert_eq!(cursor, job.text.len(), "text={:?}", text);
                // Link spans are non-empty, ordered, non-overlapping char ranges.
                let total_chars = job.text.chars().count();
                let mut prev_end = 0usize;
                for l in &links {
                    prop_assert!(l.range.start < l.range.end, "empty link span {:?} for {:?}", l.range, text);
                    prop_assert!(l.range.end <= total_chars, "span {:?} out of char bounds {total_chars}", l.range);
                    prop_assert!(l.range.start >= prev_end, "link spans must be ordered and non-overlapping");
                    prev_end = l.range.end;
                    let label: String = job.text.chars().skip(l.range.start).take(l.range.end - l.range.start).collect();
                    prop_assert!(!label.is_empty());
                    // The resolver only returns workspace-relative, normalized paths.
                    prop_assert!(!l.link.path.is_empty());
                    prop_assert!(!l.link.path.starts_with('/') && !l.link.path.contains('\\') && !l.link.path.contains(".."), "link path escaped workspace: {}", l.link.path);
                }
                let _ = std::fs::remove_dir_all(&ws);

                // Without a resolver no link spans are produced.
                let (job2, links2) = inline_job_links_sized(&text, font.clone(), pal, None, INLINE_CODE_SIZE);
                prop_assert!(links2.is_empty());
                let mut cur2 = 0usize;
                for s in &job2.sections {
                    prop_assert_eq!(s.byte_range.start, cur2);
                    cur2 = s.byte_range.end;
                }
                prop_assert_eq!(cur2, job2.text.len());
            }

            #[test]
            fn prop_inv_b33_plain_text_is_preserved(
                text in prop::collection::vec(
                    prop_oneof![Just('a'), Just(' '), Just('\n'), Just('中'), Just('😀'), Just('<'), Just('!'), Just('\t')],
                    0..40,
                ).prop_map(|v| v.into_iter().collect::<String>()),
            ) {
                let pal = ThemeId::Light.palette();
                let (job, links) = inline_job_links_sized(&text, FontId::proportional(BODY_SIZE), pal, None, INLINE_CODE_SIZE);
                prop_assert!(links.is_empty());
                prop_assert_eq!(&job.text, &text);
            }
        }
    }
}

#[cfg(test)]
#[path = "props_markdown.rs"]
mod props;
