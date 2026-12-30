//! Append-only per-session segment files (`seg-<safe_session_id>.bin`).
//!
//! A segment is a sequence of frames:
//!
//! ```text
//! [ len: u32 LE ][ crc32: u32 LE ][ payload: len bytes of JSON Chunk ]
//! ```
//!
//! Each chunk is a batch of docs plus their postings:
//! `{ cursor_after, docs: [{seq, field, kind, char_len, truncated}], postings: { term: [Posting] } }`
//! where `Posting = { doc, pos, off }`: `doc` is the session-global doc id
//! (index into the concatenation of all chunks' docs in file order), `pos` is
//! the lexeme ordinal and `off` is the char offset of the occurrence in the
//! doc text.
//!
//! Readers stop at the first short, CRC-mismatched or unparsable frame and
//! return everything before it, so a torn trailing chunk (crash mid-append) is
//! ignored. Writers are single-writer per index (see `SessionSearch`).

use crate::crc32::crc32;
use crate::hash::fnv1a64;
use crate::types::Field;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// Bytes of the per-frame header: payload length (`u32`) + CRC-32 (`u32`).
pub(crate) const FRAME_HEADER_BYTES: usize = 8;

/// One posting: a term occurrence inside a doc.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Posting {
    /// Session-global doc id (index into the concatenated docs of all chunks).
    pub doc: u32,
    /// 0-based lexeme index inside the doc.
    pub pos: u32,
    /// Char offset of the occurrence start inside the doc text.
    pub off: u32,
}

/// Metadata of one indexed doc (the text itself is never stored).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ChunkDoc {
    pub seq: u64,
    pub field: Field,
    pub kind: String,
    /// Char length of the indexed (capped) doc text.
    pub char_len: u32,
    /// True when the source text was longer than the doc cap.
    pub truncated: bool,
}

/// One serialized batch of docs and postings.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub(crate) struct Chunk {
    /// Session cursor (byte offset in the event log) after this batch.
    pub cursor_after: u64,
    pub docs: Vec<ChunkDoc>,
    pub postings: BTreeMap<String, Vec<Posting>>,
}

/// Result of reading a segment file from start up to the first invalid frame.
#[derive(Debug, Default)]
pub(crate) struct SegmentRead {
    pub chunks: Vec<Chunk>,
    /// Byte offset just past each chunk's frame (`ends.len() == chunks.len()`).
    pub ends: Vec<u64>,
    /// Byte offset just past the last valid frame (0 for an empty/corrupt file).
    pub valid_end: u64,
    /// Sum of `docs.len()` across `chunks`.
    pub total_docs: usize,
    /// True when trailing bytes were ignored (torn or corrupt tail).
    pub torn: bool,
}

/// Encode one chunk payload as a complete frame (header + JSON payload).
pub(crate) fn encode_frame(chunk: &Chunk) -> Result<Vec<u8>, serde_json::Error> {
    let payload = serde_json::to_vec(chunk)?;
    let mut out = Vec::with_capacity(FRAME_HEADER_BYTES + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&crc32(&payload).to_le_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

/// Decode as many valid frames as possible from `bytes`; ignore a torn or
/// corrupt trailing frame.
pub(crate) fn decode_segment(bytes: &[u8]) -> SegmentRead {
    let mut seg = SegmentRead::default();
    let mut off = 0usize;
    while off + FRAME_HEADER_BYTES <= bytes.len() {
        let len = u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]) as usize;
        let crc = u32::from_le_bytes([bytes[off + 4], bytes[off + 5], bytes[off + 6], bytes[off + 7]]);
        let payload_start = off + FRAME_HEADER_BYTES;
        if len == 0 || len > bytes.len() - payload_start {
            seg.torn = true;
            break;
        }
        let payload = &bytes[payload_start..payload_start + len];
        if crc32(payload) != crc {
            seg.torn = true;
            break;
        }
        let Ok(chunk) = serde_json::from_slice::<Chunk>(payload) else {
            seg.torn = true;
            break;
        };
        seg.total_docs += chunk.docs.len();
        seg.chunks.push(chunk);
        off = payload_start + len;
        seg.ends.push(off as u64);
        seg.valid_end = off as u64;
    }
    if off < bytes.len() {
        seg.torn = true;
    }
    seg
}

/// Read and decode a segment file. Returns an error only when the file cannot
/// be read at all; a torn tail is reported via [`SegmentRead::torn`].
pub(crate) fn read_segment(path: &Path) -> std::io::Result<SegmentRead> {
    let bytes = std::fs::read(path)?;
    Ok(decode_segment(&bytes))
}

/// Deterministic, filesystem-safe (and Windows case-insensitive-safe) segment
/// file name for a session id: `seg-<sanitized>-<16 hex FNV-1a>.bin`.
///
/// Non-ASCII / punctuation in the session id is collapsed to `-`, the readable
/// part is capped at 48 chars, and the FNV-1a hash of the raw id keeps
/// distinct ids (including ids differing only in case) on distinct files.
pub(crate) fn segment_file_name(session_id: &str) -> String {
    let mut safe = String::new();
    let mut last_dash = false;
    for ch in session_id.chars() {
        if ch.is_ascii_alphanumeric() {
            safe.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if !last_dash && !safe.is_empty() {
            safe.push('-');
            last_dash = true;
        }
    }
    let mut safe: String = safe.trim_matches('-').chars().take(48).collect();
    while safe.ends_with('-') {
        safe.pop();
    }
    if safe.is_empty() {
        safe.push_str("session");
    }
    format!("seg-{safe}-{:016x}.bin", fnv1a64(session_id.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_chunk() -> Chunk {
        let mut postings = BTreeMap::new();
        postings.insert("w:cache".to_string(), vec![Posting { doc: 0, pos: 0, off: 0 }, Posting { doc: 1, pos: 2, off: 5 }]);
        postings.insert("t:cac".to_string(), vec![Posting { doc: 0, pos: 0, off: 0 }]);
        Chunk {
            cursor_after: 123,
            docs: vec![
                ChunkDoc { seq: 1, field: Field::User, kind: "user".into(), char_len: 10, truncated: false },
                ChunkDoc { seq: 2, field: Field::ToolArgs, kind: "tool".into(), char_len: 5, truncated: true },
            ],
            postings,
        }
    }

    #[test]
    fn chunk_json_shape_matches_contract() {
        let json = serde_json::to_string(&sample_chunk()).unwrap();
        for key in [
            "\"cursor_after\"",
            "\"docs\"",
            "\"seq\"",
            "\"field\"",
            "\"kind\"",
            "\"char_len\"",
            "\"truncated\"",
            "\"postings\"",
            "\"doc\"",
            "\"pos\"",
            "\"off\"",
        ] {
            assert!(json.contains(key), "missing {key} in {json}");
        }
        assert!(json.contains("\"field\":\"user\""), "{json}");
        assert!(json.contains("\"truncated\":true"), "{json}");
        let back: Chunk = serde_json::from_str(&json).unwrap();
        assert_eq!(back.docs, sample_chunk().docs);
        assert_eq!(back.postings, sample_chunk().postings);
    }

    #[test]
    fn frames_roundtrip_and_torn_tails_are_ignored() {
        let c1 = sample_chunk();
        let c2 = Chunk {
            cursor_after: 456,
            docs: vec![ChunkDoc { seq: 3, field: Field::Assistant, kind: "assistant".into(), char_len: 3, truncated: false }],
            postings: BTreeMap::new(),
        };
        let mut bytes = encode_frame(&c1).unwrap();
        let frame2 = encode_frame(&c2).unwrap();
        bytes.extend_from_slice(&frame2);

        let full = decode_segment(&bytes);
        assert!(!full.torn);
        assert_eq!(full.chunks.len(), 2);
        assert_eq!(full.total_docs, 3);
        assert_eq!(full.valid_end as usize, bytes.len());
        assert_eq!(full.chunks[1].docs[0].seq, 3);

        // Torn at every possible truncation point inside the second frame:
        // only the first chunk survives.
        let boundary = bytes.len() - frame2.len();
        for cut in (boundary + 1)..bytes.len() {
            let seg = decode_segment(&bytes[..cut]);
            assert!(seg.torn, "cut at {cut} should be torn");
            assert_eq!(seg.chunks.len(), 1, "cut at {cut}");
            assert_eq!(seg.total_docs, 2);
            assert_eq!(seg.valid_end as usize, boundary);
            assert_eq!(seg.chunks[0].cursor_after, 123);
        }
        // Truncating inside the first frame leaves nothing usable.
        let empty = decode_segment(&bytes[..boundary - 1]);
        assert!(empty.torn);
        assert!(empty.chunks.is_empty());
        assert_eq!(empty.valid_end, 0);
        assert!(!decode_segment(b"").torn);
    }

    #[test]
    fn crc_mismatch_or_garbage_stops_reading() {
        let c1 = sample_chunk();
        let mut bytes = encode_frame(&c1).unwrap();
        // Flip one payload byte: CRC mismatch.
        let last = bytes.len() - 1;
        bytes[last] ^= 0x01;
        let seg = decode_segment(&bytes);
        assert!(seg.torn);
        assert!(seg.chunks.is_empty());

        // Valid first frame followed by a frame whose CRC is wrong.
        let f1 = encode_frame(&c1).unwrap();
        let mut bad = f1.clone();
        let mut f2 = encode_frame(&c1).unwrap();
        let mid = f2.len() - 1;
        f2[mid] ^= 0xFF;
        bad.extend_from_slice(&f2);
        let seg = decode_segment(&bad);
        assert!(seg.torn);
        assert_eq!(seg.chunks.len(), 1);
        assert_eq!(seg.valid_end as usize, f1.len());

        // Valid frame followed by random garbage (partial header / huge len).
        let mut garbage = f1.clone();
        garbage.extend_from_slice(&[1, 2, 3]);
        let seg = decode_segment(&garbage);
        assert!(seg.torn);
        assert_eq!(seg.chunks.len(), 1);
        assert_eq!(seg.valid_end as usize, f1.len());
    }

    #[test]
    fn segment_names_are_safe_distinct_and_bounded() {
        let a = segment_file_name("ses_alpha");
        assert!(a.starts_with("seg-ses-alpha-") && a.ends_with(".bin"), "{a}");
        assert_eq!(a, segment_file_name("ses_alpha"));
        let b = segment_file_name("../../evil/../x");
        assert!(!b.contains('/') && !b.contains('\\') && !b.contains(".."), "{b}");
        assert!(b.starts_with("seg-evil-x-"), "{b}");
        let upper = segment_file_name("SES_ALPHA");
        assert_ne!(upper, a, "case-insensitive filesystems need distinct names for distinct ids");
        let dots = segment_file_name("...");
        assert!(dots.starts_with("seg-session-"), "{dots}");
        assert!(dots.len() < 40);
        let long = segment_file_name(&"a".repeat(300));
        assert!(long.len() <= 4 + 48 + 1 + 16 + 4, "{}", long.len());
    }

    mod inv_b36_props {
        use super::*;
        use proptest::prelude::*;

        fn prop_cfg() -> ProptestConfig {
            ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
        }

        proptest! {
            #![proptest_config(prop_cfg())]

            /// INV-B-36: decoding arbitrary/truncated/corrupt segment bytes never
            /// panics; the reported valid prefix is bounded, frame ends are
            /// strictly increasing and agree with `valid_end`; a non-torn decode
            /// consumed the whole input.
            #[test]
            fn prop_inv_b36_decode_segment_bounds_and_ordering(
                payload in prop::collection::vec(any::<u8>(), 0..96),
                prefix_len in 0usize..96,
                flip in prop::option::of((0usize..96, 1u8..=255)),
            ) {
                let seg = decode_segment(&payload);
                prop_assert!(seg.valid_end as usize <= payload.len());
                prop_assert_eq!(seg.ends.len(), seg.chunks.len());
                prop_assert!(seg.ends.windows(2).all(|w| w[0] < w[1]));
                prop_assert_eq!(seg.ends.last().copied().unwrap_or(0), seg.valid_end);
                if !seg.torn {
                    prop_assert_eq!(seg.valid_end as usize, payload.len());
                }
                let mut corrupted = payload.clone();
                if let Some((p, mask)) = flip {
                    if !corrupted.is_empty() {
                        let pos = p % corrupted.len();
                        corrupted[pos] ^= mask;
                    }
                }
                let c = decode_segment(&corrupted);
                prop_assert!(c.valid_end as usize <= corrupted.len());
                prop_assert_eq!(c.ends.len(), c.chunks.len());

                // Truncating a valid two-frame stream yields a prefix of its chunks.
                let mut bytes = encode_frame(&sample_chunk()).unwrap();
                bytes.extend_from_slice(&encode_frame(&Chunk { cursor_after: 456, docs: vec![], postings: BTreeMap::new() }).unwrap());
                let full = decode_segment(&bytes);
                prop_assert_eq!(full.total_docs, 2);
                prop_assert!(!full.torn);
                let cut = prefix_len.min(bytes.len());
                let partial = decode_segment(&bytes[..cut]);
                prop_assert!(partial.chunks.len() <= full.chunks.len());
                prop_assert!(partial.valid_end as usize <= cut);
                if cut == bytes.len() {
                    prop_assert_eq!(partial.total_docs, 2);
                    prop_assert!(!partial.torn);
                }
            }

            /// INV-B-36: flipping one byte of a valid frame never decodes into a
            /// chunk with MORE docs than the original frame (CRC rejects it).
            #[test]
            fn prop_inv_b36_bit_flip_never_creates_docs(pos in 0usize..512, mask in 1u8..=255) {
                let mut bytes = encode_frame(&sample_chunk()).unwrap();
                let idx = pos % bytes.len();
                bytes[idx] ^= mask;
                let seg = decode_segment(&bytes);
                prop_assert!(seg.total_docs <= 2);
                prop_assert!(seg.valid_end as usize <= bytes.len());
            }
        }
    }
}
