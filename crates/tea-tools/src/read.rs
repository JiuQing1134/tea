use crate::text_file::{is_wide, Encoding, TextFile};
use crate::tool::*;
use async_trait::async_trait;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::io::BufRead;
use tea_protocol::{ToolCall, ToolResult, ToolSpec};

pub struct ReadTool;

const MAX_READ_BYTES: usize = 50_000;
/// First 8 KiB of a window line suffice to render 2,000 UTF-8 characters
/// (2,000 four-byte code points take at most 8,000 bytes).
const LINE_PREFIX_CAP: usize = 8192;
const STREAM_BUF_BYTES: usize = 64 * 1024;
/// Largest file in another encoding than UTF-8, which is held in memory.
const MAX_DECODED_BYTES: u64 = 64 * 1024 * 1024;
const BYTE_ORDER_MARK: &[u8] = "\u{feff}".as_bytes();

struct CapturedLine {
    bytes: Vec<u8>,
    raw_len: u64,
}

fn push_utf8_chunk(pending: &mut Vec<u8>, scratch: &mut Vec<u8>, bytes: &[u8], eof: bool) -> bool {
    let slice = if pending.is_empty() {
        bytes
    } else {
        scratch.clear();
        scratch.extend_from_slice(pending);
        scratch.extend_from_slice(bytes);
        scratch.as_slice()
    };
    match std::str::from_utf8(slice) {
        Ok(_) => {
            pending.clear();
            true
        }
        Err(e) if !eof && e.error_len().is_none() => {
            pending.clear();
            pending.extend_from_slice(&slice[e.valid_up_to()..]);
            true
        }
        Err(_) => false,
    }
}

/// A part of a text file.
struct Window {
    fingerprint: FileFingerprint,
    encoding: Encoding,
    total_lines: usize,
    lines: Vec<CapturedLine>,
}

fn read_window(path: &std::path::Path, start: usize, limit: usize, named: Option<Encoding>) -> std::io::Result<Window> {
    let file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    let mut reader = std::io::BufReader::with_capacity(STREAM_BUF_BYTES, file);
    if named.map_or_else(|| reader.fill_buf().map(|start| !is_wide(start)), |named| Ok(named.is_utf8()))? {
        match scan_read_window(path, reader, start, limit) {
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {}
            window => return window,
        }
    }
    // The text has to be decoded as a whole.
    if size > MAX_DECODED_BYTES {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "it is not UTF-8 and larger than 64 MB"));
    }
    let file = TextFile::read(path, named)?;
    let window = scan_read_window(path, file.text.as_bytes(), start, limit)?;
    Ok(Window { fingerprint: FileFingerprint::from_bytes(path, &file.bytes), encoding: file.encoding, ..window })
}

/// Stream UTF-8 text once: compute the exact content fingerprint and total line
/// count while retaining only `[start, start + limit)` line prefixes.
fn scan_read_window(path: &std::path::Path, mut reader: impl BufRead, start: usize, limit: usize) -> std::io::Result<Window> {
    let mut hasher = Sha256::new();
    let mut size = 0u64;
    let mut total = 0usize;
    let capture_end = start.saturating_add(limit);
    let mut captured: Vec<CapturedLine> = Vec::new();
    let mut current = Vec::new();
    let mut line_raw_len = 0u64;
    let mut line_last_byte = 0u8;
    let mut pending_utf8: Vec<u8> = Vec::new();
    let mut utf8_scratch: Vec<u8> = Vec::new();

    let finish_line =
        |had_newline: bool, current: &mut Vec<u8>, line_raw_len: &mut u64, line_last_byte: &mut u8, total: &mut usize, captured: &mut Vec<CapturedLine>| {
            let strip_cr = had_newline && *line_last_byte == b'\r';
            let logical_len = line_raw_len.saturating_sub(u64::from(strip_cr));
            if *total >= start && *total < capture_end {
                if strip_cr && *line_raw_len <= current.len() as u64 {
                    current.pop();
                }
                captured.push(CapturedLine { bytes: std::mem::take(current), raw_len: logical_len });
            }
            current.clear();
            *line_raw_len = 0;
            *line_last_byte = 0;
            *total += 1;
        };

    loop {
        let consumed_len = {
            let buf = reader.fill_buf()?;
            if buf.is_empty() {
                break;
            }
            if !push_utf8_chunk(&mut pending_utf8, &mut utf8_scratch, buf, false) {
                return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "stream did not contain valid UTF-8"));
            }
            hasher.update(buf);
            size += buf.len() as u64;
            let mut offset = 0usize;
            while offset < buf.len() {
                let rest = &buf[offset..];
                match rest.iter().position(|&b| b == b'\n') {
                    Some(nl) => {
                        let seg = &rest[..nl];
                        line_raw_len += seg.len() as u64;
                        if let Some(&last) = seg.last() {
                            line_last_byte = last;
                        }
                        if total >= start && total < capture_end && current.len() < LINE_PREFIX_CAP {
                            let room = LINE_PREFIX_CAP - current.len();
                            current.extend_from_slice(&seg[..seg.len().min(room)]);
                        }
                        finish_line(true, &mut current, &mut line_raw_len, &mut line_last_byte, &mut total, &mut captured);
                        offset += nl + 1;
                    }
                    None => {
                        line_raw_len += rest.len() as u64;
                        if let Some(&last) = rest.last() {
                            line_last_byte = last;
                        }
                        if total >= start && total < capture_end && current.len() < LINE_PREFIX_CAP {
                            let room = LINE_PREFIX_CAP - current.len();
                            current.extend_from_slice(&rest[..rest.len().min(room)]);
                        }
                        offset = buf.len();
                    }
                }
            }
            buf.len()
        };
        reader.consume(consumed_len);
    }
    if !pending_utf8.is_empty() {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "stream did not contain valid UTF-8"));
    }
    if line_raw_len > 0 {
        finish_line(false, &mut current, &mut line_raw_len, &mut line_last_byte, &mut total, &mut captured);
    }

    let meta = std::fs::metadata(path)?;
    let mtime_ns = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_nanos()).unwrap_or(0);
    let digest = hasher.finalize();
    let sha256 = digest.iter().map(|b| format!("{b:02x}")).collect::<String>();
    if let Some(first) = captured.first_mut().filter(|line| start == 0 && line.bytes.starts_with(BYTE_ORDER_MARK)) {
        first.bytes.drain(..BYTE_ORDER_MARK.len());
        first.raw_len -= BYTE_ORDER_MARK.len() as u64;
    }
    Ok(Window { fingerprint: FileFingerprint { exists: true, size, mtime_ns, sha256 }, encoding: Encoding::default(), total_lines: total, lines: captured })
}

#[async_trait]
impl Tool for ReadTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "read".into(),
            description: "Read a text file. Returns numbered lines (max 2000 lines / 50KB). Use offset/limit for large files. Always read before editing."
                .into(),
            schema: schema_object(
                json!({
                    "path": {"type": "string", "description": "File path (relative to cwd or absolute)"},
                    "offset": {"type": "integer", "description": "1-based first line (default 1)"},
                    "limit": {"type": "integer", "description": "Max lines to return (default 2000)"},
                    "encoding": {"type": "string", "description": "Only if the user names the file's encoding or the text comes out garbled, e.g. gbk, big5, shift_jis, utf-16le, ibm037, cp437"}
                }),
                &["path"],
            ),
            read_only: true,
            parallel_safe: true,
            irreversible: false,
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let call = call.clone();
        let ctx = ctx.clone();
        let call_id = call.id.clone();
        match tokio::task::spawn_blocking(move || ReadTool.run(&call, &ctx)).await {
            Ok(result) => result,
            Err(error) => ToolResult::error(&call_id, format!("read task failed: {error}")),
        }
    }
}

impl ReadTool {
    fn run(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let Some(path_str) = arg_str(&call.arguments, "path") else {
            return missing_arg_error(&call.id, "read", "path");
        };
        let path = ctx.resolve(&path_str);
        let offset = call.arguments.get("offset").and_then(|v| v.as_u64()).unwrap_or(1).max(1) as usize;
        let limit = call.arguments.get("limit").and_then(|v| v.as_u64()).unwrap_or(2000).clamp(1, 2000) as usize;
        let start_index = offset - 1;
        let requested = match arg_str(&call.arguments, "encoding").map(|name| Encoding::named(&name)).transpose() {
            Ok(requested) => requested,
            Err(e) => return ToolResult::error(&call.id, format!("read failed: {path_str}: {e}")),
        };
        let known = ctx.named_encoding(&path);
        let Window { fingerprint: fp, encoding, total_lines: total, lines: captured } = match read_window(&path, start_index, limit, requested.or(known)) {
            Ok(window) => window,
            Err(e) => {
                let hint = if e.kind() == std::io::ErrorKind::InvalidData { ". If it is text, find out its encoding and pass it as `encoding`" } else { "" };
                return ToolResult::error(&call.id, format!("read failed: {path_str}: {e}{hint}"));
            }
        };
        // Display convention: lines are shown LF-normalized (`lines()` strips
        // `\r\n` and any trailing `\r`), so text copied from read output is LF.
        // `edit` and `apply_patch` normalize the other way and preserve each
        // file's on-disk newline style, so LF old_strings work on CRLF files.
        let start = (offset - 1).min(total);
        let end = (start + limit).min(total);
        let full_requested = start == 0 && end == total;

        // D16: avoid re-injecting an unchanged file that was already fully read.
        // The ledger stays locked until this read is recorded, so of several
        // parallel reads of one file exactly one returns the text.
        let mut ledger = ctx.ledger.lock().ok();
        let renamed = requested.filter(|requested| known != Some(*requested));
        if full_requested && renamed.is_none() && ledger.as_ref().is_some_and(|ledger| ledger.is_full_read_unchanged(&path, &fp)) {
            return ToolResult::ok(
                &call.id,
                format!(
                    "[unchanged] {path_str} has not changed since your last full read ({} bytes, sha256 {}…). Reuse the earlier content or request specific offset/limit.",
                    fp.size,
                    fp.short_hash()
                ),
            );
        }

        let mut out = String::new();
        let mut byte_limited = false;
        let mut any_line_truncated = false;
        let mut last_line = start;
        for (i, line) in captured.iter().take(end.saturating_sub(start)).enumerate() {
            let n = start + i + 1;
            let text = match std::str::from_utf8(&line.bytes) {
                Ok(s) => s,
                Err(e) => std::str::from_utf8(&line.bytes[..e.valid_up_to()]).unwrap_or(""),
            };
            let mut l = text.chars().take(2000).collect::<String>();
            if line.raw_len > line.bytes.len() as u64 || text.chars().count() > 2000 {
                l.push_str(" ...[line truncated]");
                any_line_truncated = true;
            }
            let row = format!("{n:>5}| {l}\n");
            if out.len() + row.len() > MAX_READ_BYTES {
                byte_limited = true;
                break;
            }
            out.push_str(&row);
            last_line = n;
        }
        // A line cut at 2000 chars was NOT shown in full: the model must not
        // get `full_read` credit for it (nor the "[unchanged]" shortcut).
        let full_read = full_requested && !byte_limited && !any_line_truncated && last_line == end;
        let range = if full_read { None } else { Some((start + 1, last_line.max(start + 1))) };
        if let Some(ledger) = ledger.as_mut() {
            if start < end || full_read {
                ledger.record_read(&path, fp, full_read, range);
            }
            if let Some(fitting) = renamed.filter(|renamed| renamed.name() == encoding.name()) {
                ledger.name_encoding(&path, fitting);
            }
        }
        drop(ledger);
        let mut result = ToolResult::ok(&call.id, out.trim_end_matches('\n').to_string());
        let more_lines = last_line < end;
        if more_lines || end < total || byte_limited || any_line_truncated {
            result.truncated = true;
            if more_lines || end < total || byte_limited {
                let next = if last_line == 0 { offset } else { last_line + 1 };
                result.preview.push_str(&format!("\n[truncated: showing lines {}..{} of {}; next offset={next}]", offset.min(total.max(1)), last_line, total));
            }
            if any_line_truncated {
                result.preview.push_str("\n[note: at least one line exceeded 2000 chars and was display-truncated; the file was NOT recorded as fully read]");
            }
        }
        if let Some(unfit) = requested.filter(|requested| requested.name() != encoding.name()) {
            result.preview.push_str(&format!("\n[note: this file does not fit {}; it was read as {}]", unfit.name(), encoding.name()));
        } else if !encoding.is_utf8() {
            result.preview.push_str(&format!("\n[note: this file is in {}; edit, write and apply_patch keep that encoding]", encoding.name()));
            if encoding.is_ebcdic() && requested.or(known).is_none() {
                result.preview.push_str("\n[note: which EBCDIC code page it is was guessed. They differ in signs such as [ ] ^ ! | $ \\; if some look wrong, ask the user and pass the right one as `encoding`, e.g. ibm037, ibm500 or ibm273]");
            }
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup(name: &str, content: &str) -> (ToolCtx, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("tea_read_test_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("file.txt");
        std::fs::write(&path, content).unwrap();
        let ctx = ToolCtx::new(&dir, dir.join("artifacts"));
        (ctx, path)
    }

    fn read_call(args: serde_json::Value) -> ToolCall {
        ToolCall { id: "r1".into(), name: "read".into(), arguments: args }
    }

    /// INV-B-16: a line cut at 2000 chars for display must NOT mark the file as
    /// fully read (and must set `truncated` and say so).
    #[tokio::test]
    async fn regression_inv_b16_display_truncated_line_is_not_a_full_read() {
        let long = "x".repeat(2500);
        let (ctx, path) = setup("inv_b16", &format!("{long}\n"));
        let r = ReadTool.execute(&read_call(json!({"path": "file.txt"})), &ctx).await;
        assert!(r.preview.contains("[line truncated]"), "{}", r.preview);
        assert!(r.truncated, "display-truncated line must set truncated: {}", r.preview);
        {
            let ledger = ctx.ledger.lock().unwrap();
            let fp = FileFingerprint::read(&path);
            assert!(!ledger.is_full_read_unchanged(&path, &fp), "display-truncated content must not be recorded as a full read");
            // The recorded range covers the shown line so partial-read edits of
            // line 1 remain possible.
            assert_eq!(ledger.decide_edit(&path, &fp, 2, 2, "w"), LedgerDecision::Partial);
            assert_eq!(ledger.decide_edit(&path, &fp, 1, 1, "w"), LedgerDecision::Ok);
        }
        // A second read does not answer with the "[unchanged]" shortcut.
        let r2 = ReadTool.execute(&read_call(json!({"path": "file.txt"})), &ctx).await;
        assert!(!r2.preview.starts_with("[unchanged]"), "{}", r2.preview);

        // A short file still records a full read.
        let (ctx2, path2) = setup("inv_b16_short", "a\nb\n");
        let r = ReadTool.execute(&read_call(json!({"path": "file.txt"})), &ctx2).await;
        assert!(!r.truncated, "{}", r.preview);
        let fp2 = FileFingerprint::read(&path2);
        assert!(ctx2.ledger.lock().unwrap().is_full_read_unchanged(&path2, &fp2));
    }

    /// The short answer refers to text in the conversation, so it is only given
    /// when a full read put the text there and nothing has removed it since.
    #[tokio::test]
    async fn unchanged_is_only_answered_while_the_text_is_in_the_conversation() {
        let (ctx, path) = setup("shown", "one\ntwo\nthree\n");
        let full = || async { ReadTool.execute(&read_call(json!({"path": "file.txt"})), &ctx).await };
        assert!(full().await.preview.contains("three"));
        assert!(full().await.preview.starts_with("[unchanged]"));

        ctx.ledger.lock().unwrap().forget_shown();
        assert!(full().await.preview.contains("three"), "the earlier result is gone, so the text comes again");
        assert!(full().await.preview.starts_with("[unchanged]"));

        // Tea knows what it wrote, which allows further edits, but the model has
        // only seen the part it changed.
        std::fs::write(&path, "one\ntwo\nfour\n").unwrap();
        let fp = FileFingerprint::read(&path);
        ctx.ledger.lock().unwrap().record_written(&path, fp.clone());
        assert_eq!(ctx.ledger.lock().unwrap().decide_edit(&path, &fp, 1, 1, "w"), LedgerDecision::Ok);
        assert!(full().await.preview.contains("four"));
        assert!(full().await.preview.starts_with("[unchanged]"));
    }

    /// Parallel reads of one file: one result carries the text, the others refer to it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn parallel_reads_of_one_file_return_its_text_once() {
        let (ctx, _path) = setup("parallel", &"some line of text\n".repeat(1500));
        for round in 0..20 {
            ctx.ledger.lock().unwrap().forget_shown();
            let reads: Vec<_> = (0..4)
                .map(|_| {
                    let ctx = ctx.clone();
                    tokio::spawn(async move { ReadTool.execute(&read_call(json!({"path": "file.txt"})), &ctx).await })
                })
                .collect();
            let mut texts = 0;
            for read in reads {
                texts += usize::from(!read.await.unwrap().preview.starts_with("[unchanged]"));
            }
            assert_eq!(texts, 1, "round {round}");
        }
    }

    /// A read whose offset is past EOF shows nothing and must not record a
    /// bogus `(total+1, total+1)` range.
    #[tokio::test]
    async fn regression_inv_b16_read_past_eof_records_no_range() {
        let (ctx, path) = setup("inv_b16_eof", "a\nb\n");
        let r = ReadTool.execute(&read_call(json!({"path": "file.txt", "offset": 99})), &ctx).await;
        assert!(!r.status.is_error(), "{}", r.preview);
        let fp = FileFingerprint::read(&path);
        let ledger = ctx.ledger.lock().unwrap();
        assert_eq!(ledger.decide_edit(&path, &fp, 1, 1, "w"), LedgerDecision::Unseen);
    }

    #[tokio::test]
    async fn streaming_read_matches_std_lines_fingerprint_and_line_rules() {
        let long_unicode = "🦀".repeat(2600);
        let chunk_crossing = format!("{}needle_tail", "x".repeat(65_530));
        let content = format!("first\r\nempty_next\n\n{long_unicode}\n{chunk_crossing}\r\ntrailing_cr\r");
        let (ctx, path) = setup("stream_equiv", &content);
        let expected_fp = FileFingerprint::from_bytes(&path, content.as_bytes());
        let expected_lines: Vec<&str> = content.lines().collect();
        for (offset, limit) in [(1, 2000), (3, 1), (4, 1), (5, 1), (6, 1), (7, 2)] {
            let r = ReadTool.execute(&read_call(json!({"path": "file.txt", "offset": offset, "limit": limit})), &ctx).await;
            assert_eq!(r.status, tea_protocol::ToolStatus::Ok, "{}", r.preview);
            let start = (offset as usize - 1).min(expected_lines.len());
            let end = (start + limit as usize).min(expected_lines.len());
            for (i, line) in expected_lines[start..end].iter().enumerate() {
                let mut shown: String = line.chars().take(2000).collect();
                if line.chars().count() > 2000 {
                    shown.push_str(" ...[line truncated]");
                }
                let row = format!("{:>5}| {shown}", start + i + 1);
                assert!(r.preview.contains(&row), "offset={offset} limit={limit} missing row prefix: {}", &row[..row.len().min(80)]);
            }
            let fp = FileFingerprint::read(&path);
            assert_eq!(fp.sha256, expected_fp.sha256);
            assert_eq!(fp.size, expected_fp.size);
            assert_eq!(fp.mtime_ns, expected_fp.mtime_ns);
        }

        // A clean short full read records its fingerprint once and dedupes.
        std::fs::write(&path, "short1\r\nshort2\n").unwrap();
        let full1 = ReadTool.execute(&read_call(json!({"path": "file.txt"})), &ctx).await;
        assert!(!full1.preview.starts_with("[unchanged]"));
        let full2 = ReadTool.execute(&read_call(json!({"path": "file.txt"})), &ctx).await;
        assert!(full2.preview.starts_with("[unchanged]"), "{}", full2.preview);

        let _ = std::fs::write(&path, [b'a', b'\n', 0xff, 0, b'\n']);
        let bad = ReadTool.execute(&read_call(json!({"path": "file.txt"})), &ctx).await;
        assert!(bad.status.is_error(), "invalid UTF-8 must fail like read_to_string: {}", bad.preview);
        let _ = std::fs::remove_dir_all(ctx.cwd.as_path());
    }
}
