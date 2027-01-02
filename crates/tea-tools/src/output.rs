//! What a command printed.
//!
//! Output can be too long to keep, or too long to show. Its end matters most,
//! because that is where a failure is summed up, so what has to go goes from
//! the middle.

use crate::shell::{collapse_carriage_returns_cow, truncate_middle_fast};
use std::collections::VecDeque;
use tea_protocol::redact_secrets_cow;

/// How many bytes of each output stream are kept.
pub const MAX_CAPTURE_PER_STREAM: usize = 2 * 1024 * 1024;
/// How many characters of the output a tool result shows.
pub const MAX_INLINE_CHARS: usize = 12_000;
/// How far to look for a place to cut: a longer line is cut anywhere.
const MAX_LINE: usize = 4 * 1024;

/// The beginning and the end of a stream that may be too long to keep.
#[derive(Debug, Clone)]
pub struct HeadTail {
    limit: usize,
    head: Vec<u8>,
    tail: VecDeque<u8>,
    total: u64,
}

impl HeadTail {
    /// Keeps up to `limit` bytes: a quarter of them from the beginning, the
    /// rest from the end.
    pub fn new(limit: usize) -> Self {
        Self { limit, head: Vec::new(), tail: VecDeque::new(), total: 0 }
    }

    pub fn push(&mut self, bytes: &[u8]) {
        self.total = self.total.saturating_add(bytes.len() as u64);
        let head_limit = self.limit / 4;
        let tail_limit = self.limit - head_limit;
        let (first, rest) = bytes.split_at(bytes.len().min(head_limit - self.head.len()));
        self.head.extend_from_slice(first);
        let rest = &rest[rest.len().saturating_sub(tail_limit)..];
        let excess = (self.tail.len() + rest.len()).saturating_sub(tail_limit);
        self.tail.drain(..excess);
        self.tail.extend(rest);
    }

    /// How many bytes came in.
    pub fn total(&self) -> u64 {
        self.total
    }

    /// Whether some of them are gone.
    pub fn is_shortened(&self) -> bool {
        self.total > (self.head.len() + self.tail.len()) as u64
    }

    /// What was kept as text, with a note where something is missing. The two
    /// parts are cut at line breaks, so that the note does not split a word, a
    /// character or a password that `decode` or a filter should recognize.
    pub fn text(&self, decode: impl Fn(&[u8]) -> String) -> String {
        let (a, b) = self.tail.as_slices();
        if !self.is_shortened() {
            return decode(&[&self.head, a, b].concat());
        }
        let tail = [a, b].concat();
        let head = &self.head[..cut_end(&self.head)];
        let tail = &tail[cut_start(&tail)..];
        let missing = self.total - (head.len() + tail.len()) as u64;
        let mut text = decode(head);
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&format!("[... {missing} bytes of output are missing here ...]\n"));
        text.push_str(&decode(tail));
        text
    }
}

fn is_line_end(byte: &u8) -> bool {
    *byte == b'\n'
}

/// No console encoding uses this byte as a part of another character.
fn is_space(byte: &u8) -> bool {
    *byte == b' '
}

/// Where to end the first part.
fn cut_end(head: &[u8]) -> usize {
    let from = head.len().saturating_sub(MAX_LINE);
    let near = &head[from..];
    if let Some(at) = near.iter().rposition(is_line_end).or_else(|| near.iter().rposition(is_space)) {
        return from + at + 1;
    }
    // Give up the last character, because it may be incomplete.
    let lead = near.iter().rev().take(4).position(|b| b & 0xC0 != 0x80);
    head.len() - lead.map_or(0, |at| at + 1)
}

/// Where to begin the second part.
fn cut_start(tail: &[u8]) -> usize {
    let near = &tail[..tail.len().min(MAX_LINE)];
    if let Some(at) = near.iter().position(is_line_end).or_else(|| near.iter().position(is_space)) {
        return at + 1;
    }
    near.iter().take(3).take_while(|b| *b & 0xC0 == 0x80).count()
}

/// Both streams as text, without progress-bar frames and secrets.
#[derive(Debug, Default)]
pub struct Printed {
    pub stdout: String,
    pub stderr: String,
    /// How many bytes there were, if not all of them were kept.
    pub shortened_from: Option<u64>,
}

/// The output as it goes into a tool result.
#[derive(Debug)]
pub struct Shown {
    pub text: String,
    /// `text` leaves something out.
    pub cut: bool,
    /// Where the output is saved if `text` leaves something out.
    pub handle: Option<String>,
}

impl Printed {
    /// `printed` is how many bytes the command wrote.
    pub fn new(stdout: &HeadTail, stderr: &HeadTail, printed: u64, decode: impl Fn(&[u8]) -> String) -> Self {
        let clean = |stream: &HeadTail| redact_secrets_cow(&collapse_carriage_returns_cow(&stream.text(&decode))).into_owned();
        Self { stdout: clean(stdout), stderr: clean(stderr), shortened_from: (stdout.is_shortened() || stderr.is_shortened()).then_some(printed) }
    }

    pub fn is_blank(&self) -> bool {
        self.stdout.trim().is_empty() && self.stderr.trim().is_empty()
    }

    /// Everything that was kept.
    pub fn full(&self) -> String {
        join(&self.stdout, &self.stderr)
    }

    /// Up to `max_chars` characters, and whether that leaves something out.
    /// Each stream keeps its own beginning and end: a test run sums up its
    /// failures on one of them and fills the other with progress.
    pub fn preview(&self, max_chars: usize) -> (String, bool) {
        let (out, err) = (self.stdout.chars().count(), self.stderr.chars().count());
        // A stream that needs less than half leaves the rest to the other one.
        let half = max_chars / 2;
        let out_max = if err <= half { max_chars - err } else { out.min(half) };
        let stdout = truncate_middle_fast(&self.stdout, out_max);
        let stderr = truncate_middle_fast(&self.stderr, max_chars - out.min(out_max));
        (join(&stdout.text, &stderr.text), stdout.truncated || stderr.truncated)
    }

    /// The first line on stderr that is not blank.
    pub fn stderr_head(&self) -> Option<String> {
        self.stderr.lines().find(|line| !line.trim().is_empty()).map(|line| line.trim_end().chars().take(300).collect())
    }

    /// Prepares the output for a tool result. If that cannot show everything,
    /// `save` gets the whole text and returns its artifact handle.
    pub fn show(&self, save: impl FnOnce(&str) -> Result<String, String>) -> Shown {
        let (mut text, cut) = self.preview(MAX_INLINE_CHARS);
        let cut = cut || self.shortened_from.is_some();
        let handle = if cut { save(&self.full()).ok() } else { None };
        if let Some(handle) = &handle {
            text.push_str(&format!("\n[captured output saved: handle={handle}. Use read_handle to inspect ranges.{}]", self.shortened_note()));
        }
        Shown { text, cut, handle }
    }

    /// Says that even the saved text is not everything.
    pub fn shortened_note(&self) -> String {
        match self.shortened_from {
            Some(bytes) => format!(" Only the beginning and the end of {bytes} bytes were kept; to get the rest, send the output to a file."),
            None => String::new(),
        }
    }
}

fn join(stdout: &str, stderr: &str) -> String {
    let mut text = stdout.to_string();
    if !stderr.trim().is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str("[stderr]\n");
        text.push_str(stderr);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::decode_console_output;
    use proptest::prelude::*;

    fn keep(limit: usize, chunks: &[&[u8]]) -> HeadTail {
        let mut kept = HeadTail::new(limit);
        for chunk in chunks {
            kept.push(chunk);
        }
        kept
    }

    fn printed(stdout: &str, stderr: &str) -> Printed {
        Printed { stdout: stdout.into(), stderr: stderr.into(), shortened_from: None }
    }

    #[test]
    fn long_output_keeps_its_beginning_and_its_end() {
        let lines: String = (1..=5_000).map(|n| format!("line {n}\n")).collect();
        let kept = keep(4_000, &lines.as_bytes().chunks(700).collect::<Vec<_>>());
        assert!(kept.is_shortened());
        assert_eq!(kept.total(), lines.len() as u64);

        let text = kept.text(decode_console_output);
        assert!(text.starts_with("line 1\nline 2\n"), "{text}");
        assert!(text.ends_with("line 4999\nline 5000\n"), "{text}");
        let (head, tail) = text.split_once("[... ").unwrap();
        let (missing, tail) = tail.split_once(" bytes of output are missing here ...]\n").unwrap();
        assert_eq!(head.len() + tail.len() + missing.parse::<usize>().unwrap(), lines.len());
        assert!(lines.starts_with(head) && head.ends_with('\n'), "cut inside a line: {head}");
        assert!(lines.contains(&format!("\n{tail}")), "cut inside a line: {tail}");
    }

    #[test]
    fn a_secret_at_the_cut_is_not_shown_in_part() {
        let secret = "sk-abcdef0123456789ABCDEF";
        // One of these lengths puts either cut inside the secret.
        for filler in 0..secret.len() {
            let text = format!("{}\ntoken={secret}\n{}\ntoken={secret}\n{}", "a".repeat(60 + filler), "b".repeat(900), "c".repeat(270 - filler));
            let kept = keep(400, &[text.as_bytes()]);
            let shown = Printed::new(&kept, &keep(400, &[]), kept.total(), decode_console_output);
            assert!(!shown.full().contains("456789"), "{}", shown.full());
        }
    }

    #[test]
    fn a_line_without_spaces_is_cut_between_characters() {
        let text = "输出".repeat(5_000);
        for limit in 20_000..20_012 {
            let shown = keep(limit, &[text.as_bytes()]).text(decode_console_output);
            assert!(shown.contains("bytes of output are missing here"));
            assert!(!shown.contains(char::REPLACEMENT_CHARACTER), "limit {limit}");
        }
    }

    #[test]
    fn each_stream_shows_its_end() {
        // `cargo test` prints what failed to stdout and its progress to stderr.
        let stdout = format!("running 900 tests\n{}test result: FAILED. 899 passed; 1 failed\n", "test ok ... ok\n".repeat(900));
        let stderr = format!("{}error: test failed, to rerun pass `--lib`\n", "   Compiling some-crate v0.1.0\n".repeat(900));
        let (text, cut) = printed(&stdout, &stderr).preview(12_000);
        assert!(cut);
        assert!(text.chars().count() < 12_200, "{}", text.chars().count());
        for wanted in ["running 900 tests", "test result: FAILED. 899 passed; 1 failed", "error: test failed, to rerun pass `--lib`"] {
            assert!(text.contains(wanted), "`{wanted}` is missing:\n{text}");
        }
    }

    #[test]
    fn a_short_stream_leaves_its_share_to_the_other() {
        let long: String = (0..4_000).map(|n| format!("{n}\n")).collect();
        for (stdout, stderr) in [(long.as_str(), "warning\n"), ("note\n", long.as_str()), (long.as_str(), "")] {
            let (text, cut) = printed(stdout, stderr).preview(10_000);
            assert!(cut);
            assert!((9_500..10_100).contains(&text.chars().count()), "{}", text.chars().count());
        }
        assert_eq!(printed("out", "err\n").preview(7), ("out\n[stderr]\nerr\n".into(), false));
    }

    #[test]
    fn only_what_is_not_shown_is_saved() {
        let shown = printed("short\n", "").show(|_| panic!("nothing to save"));
        assert_eq!((shown.text.as_str(), shown.cut, shown.handle), ("short\n", false, None));

        let long = "a line of output\n".repeat(2_000);
        let mut saved = String::new();
        let shown = printed(&long, "").show(|text| {
            saved = text.to_string();
            Ok("art_1".into())
        });
        assert_eq!(saved, long);
        assert!(shown.cut && shown.handle.as_deref() == Some("art_1"));
        assert!(shown.text.ends_with("\n[captured output saved: handle=art_1. Use read_handle to inspect ranges.]"), "{}", shown.text);
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 128, failure_persistence: None, ..ProptestConfig::default() })]

        /// However the stream is split, the same bytes are kept: all of them
        /// up to the limit, and after that the first and the last.
        #[test]
        fn prop_head_and_tail_do_not_depend_on_chunking(
            data in proptest::collection::vec(any::<u8>(), 0..600),
            sizes in proptest::collection::vec(1usize..90, 1..8),
            limit in 4usize..300,
        ) {
            let mut kept = HeadTail::new(limit);
            let (mut rest, mut size) = (data.as_slice(), sizes.iter().cycle());
            while !rest.is_empty() {
                let (chunk, later) = rest.split_at(rest.len().min(*size.next().unwrap()));
                kept.push(chunk);
                rest = later;
            }
            let bytes: Vec<u8> = kept.head.iter().chain(&kept.tail).copied().collect();
            prop_assert_eq!(kept.total(), data.len() as u64);
            prop_assert_eq!(kept.is_shortened(), data.len() > limit);
            if data.len() <= limit {
                prop_assert_eq!(bytes, data);
            } else {
                let head = limit / 4;
                prop_assert_eq!(&bytes[..head], &data[..head]);
                prop_assert_eq!(&bytes[head..], &data[data.len() - (limit - head)..]);
            }
        }
    }
}
