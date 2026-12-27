//! Incremental UTF-8 decoding for streaming byte chunks.
//!
//! Network and pipe reads can split a multi-byte UTF-8 sequence (a Chinese
//! character, an emoji, ...) across two chunks. Decoding each chunk
//! independently with `String::from_utf8_lossy` turns the split character into
//! U+FFFD; [`Utf8Stream`] carries the incomplete trailing bytes (at most 3)
//! over to the next chunk so the character is emitted intact.

/// Incremental UTF-8 decoder for a byte stream.
///
/// Feed raw chunks with [`Utf8Stream::push`]; it returns the text that is
/// complete so far. Invalid bytes are replaced with U+FFFD immediately
/// (matching `String::from_utf8_lossy`); a valid but incomplete trailing
/// sequence is buffered for the next `push`. Call [`Utf8Stream::finish`] at
/// end-of-stream to flush any truncated tail lossily.
#[derive(Debug, Default)]
pub struct Utf8Stream {
    /// Trailing bytes of an incomplete multi-byte sequence (0..=3 bytes).
    pending: Vec<u8>,
}

impl Utf8Stream {
    pub fn new() -> Self {
        Self::default()
    }

    /// Decode `chunk` together with any bytes carried over from the previous
    /// call, returning all newly completed text. Complete valid chunks take a
    /// zero-copy-parse fast path (`from_utf8` then copy).
    pub fn push(&mut self, chunk: &[u8]) -> String {
        if chunk.is_empty() {
            return String::new();
        }
        if self.pending.is_empty() {
            if let Ok(s) = std::str::from_utf8(chunk) {
                return s.to_string();
            }
        }
        let mut buf = std::mem::take(&mut self.pending);
        buf.extend_from_slice(chunk);
        self.decode(&buf)
    }

    /// Decode a combined buffer, keeping an incomplete trailing sequence in
    /// `self.pending`.
    fn decode(&mut self, bytes: &[u8]) -> String {
        let mut out = String::with_capacity(bytes.len());
        let mut rest = bytes;
        while !rest.is_empty() {
            match std::str::from_utf8(rest) {
                Ok(s) => {
                    out.push_str(s);
                    break;
                }
                Err(e) => {
                    let valid = e.valid_up_to();
                    // `valid_up_to` bytes are guaranteed valid UTF-8.
                    if let Ok(s) = std::str::from_utf8(&rest[..valid]) {
                        out.push_str(s);
                    }
                    let tail = &rest[valid..];
                    match e.error_len() {
                        Some(bad) => {
                            // Invalid byte sequence inside the chunk: replace
                            // its maximal subpart, then keep going.
                            out.push(char::REPLACEMENT_CHARACTER);
                            rest = &tail[bad..];
                        }
                        None => {
                            // Incomplete multi-byte sequence at the end of the
                            // chunk: hold it (at most 3 bytes) for the next push.
                            self.pending.extend_from_slice(tail);
                            break;
                        }
                    }
                }
            }
        }
        out
    }

    /// Flush any incomplete trailing bytes at end-of-stream (lossily, so a
    /// truncated final character becomes U+FFFD instead of being dropped).
    pub fn finish(self) -> String {
        if self.pending.is_empty() {
            return String::new();
        }
        String::from_utf8_lossy(&self.pending).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_chunks(chunks: &[&[u8]]) -> String {
        let mut d = Utf8Stream::new();
        let mut out = String::new();
        for c in chunks {
            out.push_str(&d.push(c));
        }
        out.push_str(&d.finish());
        out
    }

    #[test]
    fn one_byte_chunks_preserve_multibyte_characters() {
        let samples = [
            "你好，世界！",                 // 3-byte CJK
            "café naïve résumé ü",          // 2-byte Latin-1 supplement
            "a中b文c😀d𝄞e",                // mixed 1/2/3/4-byte sequences
            "日本語のテキストと絵文字🚀✨",
        ];
        for s in samples {
            let bytes = s.as_bytes();
            let chunks: Vec<&[u8]> = bytes.chunks(1).collect();
            let out = decode_chunks(&chunks);
            assert_eq!(out, s);
            assert!(!out.contains('\u{FFFD}'), "replacement char in {out:?}");
        }
    }

    #[test]
    fn split_at_every_byte_boundary() {
        let s = "中文é😀𝄞混合";
        let bytes = s.as_bytes();
        for i in 0..=bytes.len() {
            let out = decode_chunks(&[&bytes[..i], &bytes[i..]]);
            assert_eq!(out, s, "split at byte {i}");
            assert!(!out.contains('\u{FFFD}'), "replacement char at split {i}");
        }
    }

    #[test]
    fn arbitrary_chunk_sizes_preserve_text() {
        let s = "多字节字符流式解码测试：😀🚀𝄞éü";
        let bytes = s.as_bytes();
        for size in 1..=7 {
            let chunks: Vec<&[u8]> = bytes.chunks(size).collect();
            let out = decode_chunks(&chunks);
            assert_eq!(out, s, "chunk size {size}");
            assert!(!out.contains('\u{FFFD}'), "replacement char at size {size}");
        }
    }

    #[test]
    fn splits_inside_2_3_4_byte_sequences() {
        // 2-byte "é" = C3 A9
        let mut d = Utf8Stream::new();
        assert_eq!(d.push(&[0xC3]), "");
        assert_eq!(d.push(&[0xA9]), "é");
        assert_eq!(d.finish(), "");

        // 3-byte "中" = E4 B8 AD, split after every byte
        let mut d = Utf8Stream::new();
        assert_eq!(d.push(&[0xE4]), "");
        assert_eq!(d.push(&[0xB8]), "");
        assert_eq!(d.push(&[0xAD]), "中");
        assert_eq!(d.finish(), "");

        // 4-byte "😀" = F0 9F 98 80, split 2+1+1
        let mut d = Utf8Stream::new();
        assert_eq!(d.push(&[0xF0, 0x9F]), "");
        assert_eq!(d.push(&[0x98]), "");
        assert_eq!(d.push(&[0x80]), "😀");
        assert_eq!(d.finish(), "");
    }

    #[test]
    fn finish_flushes_truncated_tail_lossily() {
        let mut d = Utf8Stream::new();
        assert_eq!(d.push("ab中".as_bytes()), "ab中");
        assert_eq!(d.push(&[0xE4, 0xB8]), "");
        let tail = d.finish();
        assert_eq!(tail, "\u{FFFD}");
        assert_eq!(tail, String::from_utf8_lossy(&[0xE4, 0xB8]));

        // Truncated 4-byte sequence at end-of-stream.
        let mut d = Utf8Stream::new();
        assert_eq!(d.push(b"hi\xF0\x9F\x98"), "hi");
        assert_eq!(d.finish(), "\u{FFFD}");

        // Nothing pending: finish is empty.
        let mut d = Utf8Stream::new();
        assert_eq!(d.push("ok".as_bytes()), "ok");
        assert_eq!(d.finish(), "");
    }

    #[test]
    fn invalid_bytes_match_from_utf8_lossy_semantics() {
        let cases: &[&[u8]] = &[
            b"a\xFFb",
            b"\xE4\xB8A",
            b"ok\xC3",
            b"\xF0\x9F\x98",
            b"\x80\x80",
            b"good\xE4\xB8\xADbad\xFF",
        ];
        for c in cases {
            // Single chunk.
            let out = decode_chunks(&[c]);
            assert_eq!(out, String::from_utf8_lossy(c), "single chunk {c:?}");
            // Byte-at-a-time chunking produces the same text.
            let chunks: Vec<&[u8]> = c.chunks(1).collect();
            let out = decode_chunks(&chunks);
            assert_eq!(out, String::from_utf8_lossy(c), "chunked {c:?}");
        }
    }

    #[test]
    fn empty_pushes_are_noops() {
        let mut d = Utf8Stream::new();
        assert_eq!(d.push(&[]), "");
        assert_eq!(d.push(&[0xE4]), "");
        assert_eq!(d.push(&[]), "");
        assert_eq!(d.push(&[0xB8, 0xAD]), "中");
        assert_eq!(d.finish(), "");
    }
}
