//! Property tests for the private background-job stream decoders:
//! - BUG-004 `IncrementalUtf8` / `read_loop` UTF-8 chunk-boundary decoding
//! - BUG-010 `IncrementalDbcs` / `IncrementalConsoleDecoder` GBK chunk decoding
//!
//! Declared from `jobs.rs` as `#[cfg(test)] #[path = "jobs_props.rs"] mod props;`.

use super::tests::text_of;
use super::*;
use proptest::prelude::*;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::io::ReadBuf;

#[cfg(windows)]
const REPLACEMENT: char = '\u{FFFD}';
#[cfg(windows)]
const PUA_LO: char = '\u{E000}';
#[cfg(windows)]
const PUA_HI: char = '\u{F8FF}';

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

fn prop_cfg_io() -> ProptestConfig {
    ProptestConfig { cases: 24, max_shrink_iters: 2_048, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

struct ChunkReader {
    chunks: Vec<Vec<u8>>,
    idx: usize,
    off: usize,
}

impl ChunkReader {
    fn new(chunks: Vec<Vec<u8>>) -> Self {
        Self { chunks, idx: 0, off: 0 }
    }
}

impl AsyncRead for ChunkReader {
    fn poll_read(self: Pin<&mut Self>, _cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        if this.idx >= this.chunks.len() {
            return Poll::Ready(Ok(()));
        }
        let chunk = &this.chunks[this.idx];
        let remaining = &chunk[this.off..];
        let n = remaining.len().min(buf.remaining());
        buf.put_slice(&remaining[..n]);
        this.off += n;
        if this.off >= this.chunks[this.idx].len() {
            this.idx += 1;
            this.off = 0;
        }
        Poll::Ready(Ok(()))
    }
}

/// Split `bytes` into chunks according to cyclic `sizes` (at least one size is
/// forced non-zero so every byte is eventually consumed).
fn split_by_sizes(bytes: &[u8], sizes: &[usize]) -> Vec<Vec<u8>> {
    if bytes.is_empty() {
        return vec![Vec::new()];
    }
    let sizes: Vec<usize> = if sizes.is_empty() || sizes.iter().all(|s| *s == 0) { vec![1] } else { sizes.to_vec() };
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut si = 0usize;
    while i < bytes.len() {
        let take = sizes[si % sizes.len()].min(bytes.len() - i);
        if take == 0 {
            si += 1;
            continue;
        }
        out.push(bytes[i..i + take].to_vec());
        i += take;
        si += 1;
    }
    out
}

fn chunk_sizes(max: usize) -> impl Strategy<Value = Vec<usize>> {
    prop::collection::vec(0usize..=max, 1..=10)
}

fn unicode_text() -> impl Strategy<Value = String> {
    prop::collection::vec(prop::sample::select(vec!["a", "Z", "7", " ", "\n", "中", "文", "😀", "é", "ß", "→", "𝄞"]), 0..=24).prop_map(|v| v.concat())
}

/// Text whose first non-ASCII byte always starts a 3- or 4-byte UTF-8 sequence,
/// so the Windows console code-page probe classifies the stream as UTF-8 even
/// on a legacy (CP936/CP437) console.
fn console_utf8_text() -> impl Strategy<Value = String> {
    prop::collection::vec(prop::sample::select(vec!["a", "Z", "7", " ", "\n", "中", "文", "😀", "𝄞", "→"]), 0..=20).prop_map(|v| v.concat())
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread().enable_all().build().expect("tokio runtime")
}

proptest! {
    #![proptest_config(prop_cfg())]

    #[test]
    fn prop_bug_004_incremental_utf8_matches_text_independent_of_chunking(text in unicode_text(), sizes in chunk_sizes(5)) {
        let chunks = split_by_sizes(text.as_bytes(), &sizes);
        let mut decoder = IncrementalUtf8::default();
        let mut out = String::new();
        for (i, chunk) in chunks.iter().enumerate() {
            if i.is_multiple_of(3) {
                out.push_str(&decoder.push(&[]));
            }
            out.push_str(&decoder.push(chunk));
        }
        out.push_str(&decoder.finish());
        prop_assert_eq!(out, text, "chunk sizes={:?}", sizes);
    }

    #[test]
    fn prop_bug_004_incremental_utf8_invalid_bytes_match_lossy(bytes in prop::collection::vec(any::<u8>(), 0..=48), sizes in chunk_sizes(6)) {
        let chunks = split_by_sizes(&bytes, &sizes);
        let mut decoder = IncrementalUtf8::default();
        let mut out = String::new();
        for chunk in &chunks {
            out.push_str(&decoder.push(chunk));
        }
        out.push_str(&decoder.finish());
        let expected = String::from_utf8_lossy(&bytes).into_owned();
        prop_assert_eq!(out, expected, "bytes={:02X?} chunk sizes={:?}", bytes, sizes);
    }
}

proptest! {
    #![proptest_config(prop_cfg_io())]

    #[test]
    fn prop_bug_004_read_loop_preserves_streams_independent_of_chunking(
        stdout_text in console_utf8_text(),
        stderr_text in console_utf8_text(),
        o_sizes in chunk_sizes(6),
        e_sizes in chunk_sizes(6),
    ) {
        let o_chunks = split_by_sizes(stdout_text.as_bytes(), &o_sizes);
        let e_chunks = split_by_sizes(stderr_text.as_bytes(), &e_sizes);
        let output = Arc::new(Mutex::new(JobOutput::default()));
        let rt = runtime();
        {
            let output = output.clone();
            rt.block_on(async move {
                read_loop(Some(ChunkReader::new(o_chunks)), output.clone(), true).await;
                read_loop(Some(ChunkReader::new(e_chunks)), output.clone(), false).await;
            });
        }
        let o = output.lock().unwrap();
        prop_assert_eq!(&text_of(&o.stdout), &stdout_text);
        prop_assert_eq!(&text_of(&o.stderr), &stderr_text);
        prop_assert_eq!(o.stdout_bytes, stdout_text.len());
        prop_assert_eq!(o.stderr_bytes, stderr_text.len());
        prop_assert!(!o.stdout.is_shortened() && !o.stderr.is_shortened());
    }
}

// ---------------------------------------------------------------------------
// BUG-010: Windows legacy DBCS (GBK/CP936) incremental decoding
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod gbk {
    use super::*;
    use crate::shell::{decode_with_codepage, looks_misdecoded};

    /// Valid CP936 double-byte characters (verified against MultiByteToWideChar
    /// in `gbk_table`).
    const PAIRS: &[([u8; 2], &str)] = &[
        ([0xD6, 0xD0], "中"),
        ([0xCE, 0xC4], "文"),
        ([0xB2, 0xE2], "测"),
        ([0xCA, 0xD4], "试"),
        ([0xCA, 0xFD], "数"),
        ([0xBE, 0xDD], "据"),
        ([0xC4, 0xE3], "你"),
        ([0xBA, 0xC3], "好"),
        ([0xCA, 0xC0], "世"),
        ([0xBD, 0xE7], "界"),
        ([0xBC, 0xFE], "件"),
        ([0xC4, 0xBF], "目"),
        ([0xC2, 0xBC], "录"),
        ([0xB4, 0xED], "错"),
        ([0xCE, 0xF3], "误"),
        ([0xCA, 0xE4], "输"),
        ([0xB3, 0xF6], "出"),
        ([0xB4, 0xF3], "大"),
        ([0xD0, 0xA1], "小"),
        ([0xD2, 0xBB], "一"),
        ([0xB6, 0xFE], "二"),
        ([0xC8, 0xFD], "三"),
        ([0xB6, 0xC1], "读"),
        ([0xC8, 0xA1], "取"),
        ([0xD0, 0xB4], "写"),
        ([0xC8, 0xEB], "入"),
        ([0xB3, 0xC9], "成"),
        ([0xB9, 0xA6], "功"),
        ([0xCA, 0xA7], "失"),
        ([0xB0, 0xDC], "败"),
    ];

    fn verified_table() -> &'static Vec<([u8; 2], &'static str)> {
        static TABLE: std::sync::OnceLock<Vec<([u8; 2], &'static str)>> = std::sync::OnceLock::new();
        TABLE.get_or_init(|| {
            let mut v = Vec::new();
            for (pair, ch) in PAIRS {
                if decode_with_codepage(pair, 936).as_deref() == Some(*ch) {
                    v.push((*pair, *ch));
                }
            }
            assert!(v.len() >= 20, "CP936 table verification failed: only {} chars decoded", v.len());
            v
        })
    }

    #[derive(Clone, Debug)]
    pub(super) struct GbkDoc {
        pub bytes: Vec<u8>,
        pub text: String,
    }

    pub(super) fn gbk_doc() -> impl Strategy<Value = GbkDoc> {
        (
            prop::collection::vec(any::<usize>(), 1..=14),
            prop::sample::select(vec!["", "echo: ", "out\n"]),
            prop::sample::select(vec!["", " ok", "\r\n", " done"]),
        )
            .prop_map(|(idxs, prefix, suffix)| {
                let table = verified_table();
                let mut bytes = prefix.as_bytes().to_vec();
                let mut text = prefix.to_string();
                for i in idxs {
                    let (pair, ch) = &table[i % table.len()];
                    bytes.extend_from_slice(pair);
                    text.push_str(ch);
                }
                bytes.extend_from_slice(suffix.as_bytes());
                text.push_str(suffix);
                GbkDoc { bytes, text }
            })
    }

    proptest! {
        #![proptest_config(prop_cfg())]

        #[test]
        fn prop_bug_010_incremental_dbcs_matches_reference_for_any_chunking(doc in gbk_doc(), sizes in chunk_sizes(5)) {
            let reference = decode_with_codepage(&doc.bytes, 936).expect("CP936 decodes valid GBK");
            prop_assert!(!looks_misdecoded(&reference), "reference decode looks misdecoded: {:?}", reference);
            prop_assert_eq!(&reference, &doc.text);
            for chunking in [split_by_sizes(&doc.bytes, &sizes), vec![doc.bytes.clone()], doc.bytes.iter().map(|b| vec![*b]).collect()] {
                let mut d = IncrementalDbcs::new(936);
                let mut out = String::new();
                for c in &chunking {
                    out.push_str(&d.push(c));
                }
                out.push_str(&d.finish());
                prop_assert_eq!(&out, &reference, "chunking {:?} diverged from the reference decode", chunking);
                prop_assert!(!out.contains(REPLACEMENT), "valid GBK produced replacement chars: {:?}", out);
                prop_assert!(!looks_misdecoded(&out), "valid GBK produced PUA/FFFD: {:?}", out);
            }
        }
    }

    proptest! {
        #![proptest_config(prop_cfg())]

        #[test]
        fn prop_bug_010_incremental_dbcs_arbitrary_bytes_never_pua_and_chunking_invariant(
            bytes in prop::collection::vec(any::<u8>(), 0..=40),
            sizes in chunk_sizes(6),
        ) {
            let mut one_shot = IncrementalDbcs::new(936);
            let mut a = one_shot.push(&bytes);
            a.push_str(&one_shot.finish());

            let mut split = IncrementalDbcs::new(936);
            let mut b = String::new();
            for c in split_by_sizes(&bytes, &sizes) {
                b.push_str(&split.push(&c));
            }
            b.push_str(&split.finish());

            prop_assert_eq!(&a, &b, "chunking must not change the decoded text (bytes={:02X?})", bytes);
            for out in [&a, &b] {
                prop_assert!(!out.chars().any(|c| (PUA_LO..=PUA_HI).contains(&c)), "PUA codepoint leaked: {:?}", out);
            }
            if trailing_lead_index(&bytes).is_none() {
                if let Some(reference) = decode_with_codepage(&bytes, 936) {
                    if !looks_misdecoded(&reference) {
                        prop_assert_eq!(&a, &reference, "clean reference decode must be matched (bytes={:02X?})", bytes);
                    }
                }
            }
        }
    }

    #[derive(Clone, Debug)]
    pub(super) enum ProbeCase {
        Utf8(Vec<u8>),
        Incomplete(Vec<u8>),
        Legacy(Vec<u8>),
    }

    pub(super) fn probe_case() -> impl Strategy<Value = ProbeCase> {
        let tail = prop::collection::vec(any::<u8>(), 0..=4);
        prop_oneof![
            // Complete 3/4-byte UTF-8 characters are classified Utf8.
            (prop::sample::select(vec!["中", "文", "😀", "𝄞", "→"]), tail.clone()).prop_map(|(c, t)| {
                let mut v = c.as_bytes().to_vec();
                v.extend(t);
                ProbeCase::Utf8(v)
            }),
            // A strict prefix of a 3/4-byte UTF-8 character is Incomplete.
            (prop::sample::select(vec!["中", "文", "😀", "𝄞", "→"]), 1usize..4).prop_map(|(c, cut)| {
                let b = c.as_bytes();
                let cut = cut.min(b.len() - 1);
                ProbeCase::Incomplete(b[..cut].to_vec())
            }),
            // Valid 2-byte UTF-8 is ambiguous with GBK and must pick Legacy.
            (prop::sample::select(vec!["é", "ß", "Ā", "ñ"]), tail.clone()).prop_map(|(c, t)| {
                let mut v = c.as_bytes().to_vec();
                v.extend(t);
                ProbeCase::Legacy(v)
            }),
            // Invalid lead bytes select Legacy.
            (prop::sample::select(vec![0x80u8, 0x90, 0xBF, 0xC0, 0xC1, 0xF5, 0xFE, 0xFF]), tail.clone()).prop_map(|(b, t)| {
                let mut v = vec![b];
                v.extend(t);
                ProbeCase::Legacy(v)
            }),
            // A 3/4-byte lead followed by a byte outside its valid continuation range.
            (
                prop::sample::select(vec![
                    (0xE0u8, 0x80u8),
                    (0xE0, 0x9F),
                    (0xED, 0xA0),
                    (0xED, 0xBF),
                    (0xE4, 0x7F),
                    (0xE4, 0xC0),
                    (0xF0, 0x80),
                    (0xF0, 0x8F),
                    (0xF4, 0x90),
                    (0xF4, 0xBF)
                ]),
                tail
            )
                .prop_map(|((lead, bad), t)| {
                    let mut v = vec![lead, bad, 0x80, 0x80];
                    v.extend(t);
                    ProbeCase::Legacy(v)
                }),
        ]
    }

    proptest! {
        #![proptest_config(prop_cfg())]

        #[test]
        fn prop_bug_010_probe_utf8_classification_table(case in probe_case()) {
            let (bytes, expected) = match &case {
                ProbeCase::Utf8(b) => (b, 0u8),
                ProbeCase::Incomplete(b) => (b, 1u8),
                ProbeCase::Legacy(b) => (b, 2u8),
            };
            let got = match probe_utf8(bytes) {
                Probe::Utf8 => 0u8,
                Probe::Incomplete => 1,
                Probe::Legacy => 2,
            };
            prop_assert_eq!(got, expected, "bytes={:02X?} case={:?}", bytes, case);
        }
    }

    proptest! {
        #![proptest_config(prop_cfg_io())]

        #[test]
        fn prop_bug_010_read_loop_decodes_gbk_console_text_independent_of_chunking(doc in gbk_doc(), sizes in chunk_sizes(5)) {
            if active_console_codepage() != 936 {
                // The console code page on this host is not GBK; the DBCS-level
                // properties above still cover the decoder unconditionally.
                return Ok(());
            }
            let chunks = split_by_sizes(&doc.bytes, &sizes);
            let output = Arc::new(Mutex::new(JobOutput::default()));
            let rt = runtime();
            {
                let output = output.clone();
                rt.block_on(async move {
                    read_loop(Some(ChunkReader::new(chunks)), output.clone(), true).await;
                });
            }
            let o = output.lock().unwrap();
            let text = text_of(&o.stdout);
            prop_assert_eq!(&text, &doc.text);
            prop_assert_eq!(o.stdout_bytes, doc.bytes.len());
            prop_assert!(!text.contains(REPLACEMENT));
            prop_assert!(!text.chars().any(|c| (PUA_LO..=PUA_HI).contains(&c)));
        }
    }
}
