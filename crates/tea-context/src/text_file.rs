//! Text files in UTF-8 and in older encodings.
//!
//! What Tea creates is UTF-8. A project may also hold files in GBK, UTF-16,
//! EBCDIC and the like. Tea recognises and reads them, and a change to such a file keeps
//! its encoding, because compilers and other programs may rely on it. No file
//! says which encoding it has, so a name for it takes precedence.

use crate::code_page::{self, CodePage};
use crate::seven_bit::SevenBit;
use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};
use encoding_rs::{DecoderResult, BIG5, EUC_KR, GB18030, GBK, SHIFT_JIS, UTF_16BE, UTF_16LE, UTF_8, X_USER_DEFINED};
use std::borrow::Cow;
use std::io::{Error, ErrorKind, Result};
use std::path::Path;

const MARK: char = '\u{feff}';
/// Enough of a file to tell whether it holds text.
const START_BYTES: usize = 8192;

/// A text file as it is on the disk.
#[derive(Debug)]
pub struct TextFile {
    pub text: String,
    pub encoding: Encoding,
    pub bytes: Vec<u8>,
}

impl TextFile {
    /// Fails with `InvalidData` if the file does not hold text. See [`decode`].
    pub fn read(path: &Path, named: Option<Encoding>) -> Result<Self> {
        let bytes = std::fs::read(path)?;
        let (text, encoding) = decode(&bytes, named)?;
        Ok(Self { text: text.into_owned(), encoding, bytes })
    }

    /// What the file holds after its text has become `text`. Fails if that
    /// would alter more than the difference between the two.
    pub fn with_text(&self, text: &str) -> Result<Vec<u8>> {
        if !self.encoding.is_exact(&self.text, &self.bytes) {
            let message = format!("some characters of this file can be written in two ways in {}, and saving it would alter them", self.encoding.name());
            return Err(Error::new(ErrorKind::InvalidInput, message));
        }
        self.encoding.encode(text)
    }
}

/// What people have written for the model in a file, such as rules and skills.
/// A part that fits no encoding is replaced, because the rest still counts.
pub fn read_text(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path)?;
    match decode(&bytes, None) {
        Ok((text, _)) => Ok(text.into_owned()),
        Err(_) if !bytes.contains(&0) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(e) => Err(e),
    }
}

/// The text of a `git diff`. Each file may be in its own encoding, and so may
/// the two versions of a file that has been converted.
pub fn diff_text(diff: &[u8]) -> String {
    let mut text = String::with_capacity(diff.len());
    let mut lines = diff.split_inclusive(|b| *b == b'\n').peekable();
    while let Some(first) = lines.next() {
        let mut file = vec![first];
        while let Some(line) = lines.next_if(|line| !line.starts_with(b"diff --git ")) {
            file.push(line);
        }
        let foreign: Vec<&[u8]> = file.iter().copied().filter(|line| std::str::from_utf8(line).is_err()).collect();
        let charset = match ebcdic_in_diff(&foreign) {
            Some(page) => page,
            None => decode(&foreign.concat(), None).map_or(Charset::Web(UTF_8), |(_, encoding)| encoding.charset),
        };
        for line in file {
            match (std::str::from_utf8(line), charset) {
                (Ok(line), _) => text.push_str(line),
                (Err(_), Charset::Web(charset)) => text.push_str(&charset.decode_without_bom_handling(line).0),
                (Err(_), _) => match split_diff_line(line).and_then(|(sign, line)| Some((sign, charset.decode(line)?.0))) {
                    Some((sign, lines)) => lines.lines().for_each(|line| text.extend([sign, line, "\n"])),
                    None => text.push_str(&String::from_utf8_lossy(line)),
                },
            }
        }
    }
    text
}

/// EBCDIC has other line ends than git looks for, so what git shows as a line
/// is the whole file, between a sign and a line end in ASCII.
fn ebcdic_in_diff(lines: &[&[u8]]) -> Option<Charset> {
    let versions = lines.iter().filter_map(|line| split_diff_line(line));
    let bytes: Vec<u8> = versions.flat_map(|(_, line)| line.iter().copied()).collect();
    code_page::detect_ebcdic(&bytes).map(Charset::page)
}

fn split_diff_line(line: &[u8]) -> Option<(&'static str, &[u8])> {
    let sign = ["+", "-", " "].into_iter().find(|sign| line.starts_with(sign.as_bytes()))?;
    let line = &line[1..];
    Some((sign, line.strip_suffix(b"\n").unwrap_or(line)))
}

#[derive(Debug, Clone, Copy)]
enum Charset {
    /// One that web browsers know.
    Web(&'static encoding_rs::Encoding),
    Utf32Le,
    Utf32Be,
    SevenBit(SevenBit),
    /// The flag tells whether lines end as on a mainframe.
    Page(&'static CodePage, bool),
}

impl PartialEq for Charset {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Page(_, ends), Self::Page(_, other_ends)) if ends != other_ends => false,
            _ => self.name() == other.name(),
        }
    }
}

impl Eq for Charset {}

impl Charset {
    fn page(page: &'static CodePage) -> Self {
        Self::Page(page, page.is_ebcdic())
    }

    fn named(name: &str) -> Option<Self> {
        let web = |name: &str| encoding_rs::Encoding::for_label_no_replacement(name.as_bytes()).filter(|charset| *charset != X_USER_DEFINED);
        let key = code_page::key(name);
        // The numbers that Windows has for encodings, where browsers use another name.
        let windows = match key.as_str() {
            "936" => Some(GBK),
            "54936" => Some(GB18030),
            "932" => Some(SHIFT_JIS),
            "949" => Some(EUC_KR),
            "950" => Some(BIG5),
            "65001" => Some(UTF_8),
            "1200" => Some(UTF_16LE),
            "1201" => Some(UTF_16BE),
            number if number.starts_with("125") => web(&format!("windows-{number}")),
            _ => None,
        };
        match key.as_str() {
            "utf32" | "utf32le" | "ucs4" | "ucs4le" | "12000" => Some(Self::Utf32Le),
            "utf32be" | "ucs4be" | "12001" => Some(Self::Utf32Be),
            _ => web(name).or(windows).map(Self::Web).or_else(|| SevenBit::named(&key).map(Self::SevenBit)).or_else(|| CodePage::named(&key).map(Self::page)),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Web(charset) => charset.name(),
            Self::Utf32Le => "UTF-32LE",
            Self::Utf32Be => "UTF-32BE",
            Self::SevenBit(charset) => charset.name(),
            Self::Page(page, _) => page.name,
        }
    }

    /// `None` if the bytes do not fit. The charset is this one, with the line ends of the bytes.
    fn decode(self, bytes: &[u8]) -> Option<(Cow<'_, str>, Self)> {
        let text = match self {
            Self::Web(charset) => charset.decode_without_bom_handling_and_without_replacement(bytes)?,
            Self::Utf32Le => decode_utf32(bytes, u32::from_le_bytes)?.into(),
            Self::Utf32Be => decode_utf32(bytes, u32::from_be_bytes)?.into(),
            Self::SevenBit(charset) => charset.decode(bytes)?.into(),
            Self::Page(page, _) => {
                let (text, mainframe) = page.decode(bytes)?;
                return Some((text.into(), Self::Page(page, mainframe)));
            }
        };
        Some((text, self))
    }

    /// Fails with the first character that does not exist in this charset.
    fn encode(self, text: &str) -> std::result::Result<Vec<u8>, char> {
        match self {
            Self::Web(charset) if charset == UTF_8 => Ok(text.as_bytes().to_vec()),
            Self::Web(charset) if charset == UTF_16LE => Ok(text.encode_utf16().flat_map(u16::to_le_bytes).collect()),
            Self::Web(charset) if charset == UTF_16BE => Ok(text.encode_utf16().flat_map(u16::to_be_bytes).collect()),
            Self::Web(charset) => match charset.encode(text) {
                (_, _, true) => Err(text.chars().find(|c| charset.encode(c.encode_utf8(&mut [0; 4])).2).unwrap_or_default()),
                (bytes, ..) => Ok(bytes.into_owned()),
            },
            Self::Utf32Le => Ok(text.chars().flat_map(|c| u32::from(c).to_le_bytes()).collect()),
            Self::Utf32Be => Ok(text.chars().flat_map(|c| u32::from(c).to_be_bytes()).collect()),
            Self::SevenBit(charset) => charset.encode(text),
            Self::Page(page, mainframe) => page.encode(text, mainframe),
        }
    }
}

fn decode_utf32(bytes: &[u8], unit: fn([u8; 4]) -> u32) -> Option<String> {
    let (units, rest) = bytes.as_chunks::<4>();
    units.iter().map(|bytes| char::from_u32(unit(*bytes))).collect::<Option<String>>().filter(|_| rest.is_empty())
}

/// UTF-8 by default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Encoding {
    charset: Charset,
    /// The file starts with a byte order mark, which is no part of its text.
    marked: bool,
}

impl Default for Encoding {
    fn default() -> Self {
        Self { charset: Charset::Web(UTF_8), marked: false }
    }
}

impl Encoding {
    /// The encoding that browsers, editors or the makers of an operating system call `name`.
    pub fn named(name: &str) -> Result<Self> {
        if name.trim().eq_ignore_ascii_case("utf-8-bom") {
            return Ok(Self { charset: Charset::Web(UTF_8), marked: true });
        }
        match Charset::named(name) {
            Some(charset) => Ok(Self { charset, marked: charset.name().starts_with("UTF-16") || charset.name().starts_with("UTF-32") }),
            None => {
                let message = format!("unknown encoding `{name}`; use a name such as utf-8, utf-8-bom, utf-16le, utf-32le, gbk, big5, shift_jis, euc-kr, windows-1251, ibm1047 or cp437");
                Err(Error::new(ErrorKind::InvalidInput, message))
            }
        }
    }

    pub fn name(self) -> &'static str {
        self.charset.name()
    }

    pub fn is_utf8(self) -> bool {
        self.charset == Charset::Web(UTF_8)
    }

    /// Whether this is EBCDIC in one of its many code pages, which differ in a few signs.
    pub fn is_ebcdic(self) -> bool {
        matches!(self.charset, Charset::Page(page, _) if page.is_ebcdic())
    }

    /// Fails if a character of `text` does not exist in this encoding.
    pub fn encode(self, text: &str) -> Result<Vec<u8>> {
        let marked = (self.marked && !text.starts_with(MARK)).then(|| format!("{MARK}{text}"));
        self.charset.encode(marked.as_deref().unwrap_or(text)).map_err(|absent| {
            Error::new(ErrorKind::InvalidInput, format!("`{}` does not exist in {}, the encoding of this file", absent.escape_debug(), self.name()))
        })
    }

    /// Whether this encoding turns `text` into `bytes`.
    fn is_exact(self, text: &str, bytes: &[u8]) -> bool {
        self.is_utf8() || self.encode(text).is_ok_and(|again| again == bytes)
    }
}

/// The text in `bytes`, and its encoding: the `named` one, unless the bytes do
/// not fit it, or the one that they seem to have.
pub fn decode(bytes: &[u8], named: Option<Encoding>) -> Result<(Cow<'_, str>, Encoding)> {
    if let Some(found) = named.and_then(|named| decode_as(bytes, named.charset)) {
        return Ok(found);
    }
    let start = &bytes[..bytes.len().min(START_BYTES)];
    let candidates = match wide_charset(start) {
        Some(charset) => vec![charset],
        None if std::str::from_utf8(bytes).is_ok() => vec![Charset::Web(UTF_8)],
        None => code_page::detect_ebcdic(bytes).map(Charset::page).into_iter().chain(older_charsets(bytes).into_iter().map(Charset::Web)).collect(),
    };
    let mut readable = candidates.iter().filter_map(|charset| decode_as(bytes, *charset)).filter(|(text, encoding)| encoding.is_utf8() || is_plain(text));
    let first = readable.next().ok_or_else(|| {
        let message = named.map_or_else(
            || "it holds no text, or text in an encoding that Tea does not recognise".to_string(),
            |named| format!("it does not fit {}, and no other encoding was recognised", named.name()),
        );
        Error::new(ErrorKind::InvalidData, message)
    })?;
    if first.1.is_exact(&first.0, bytes) {
        return Ok(first);
    }
    Ok(readable.find(|(text, encoding)| encoding.is_exact(text, bytes)).unwrap_or(first))
}

fn decode_as(bytes: &[u8], charset: Charset) -> Option<(Cow<'_, str>, Encoding)> {
    let (text, charset) = charset.decode(bytes)?;
    let marked = text.starts_with(MARK);
    let text = match text {
        Cow::Borrowed(text) => Cow::Borrowed(text.strip_prefix(MARK).unwrap_or(text)),
        Cow::Owned(text) => Cow::Owned(text.strip_prefix(MARK).map(str::to_string).unwrap_or(text)),
    };
    Some((text, Encoding { charset, marked }))
}

/// Whether a file that starts like this is certainly no text.
pub fn is_binary(start: &[u8]) -> bool {
    start.contains(&0) && wide_charset(start).is_none()
}

/// Whether a file that starts like this is in UTF-16 or UTF-32.
pub fn is_wide(start: &[u8]) -> bool {
    wide_charset(start).is_some_and(|charset| !matches!(charset, Charset::Web(web) if web == encoding_rs::UTF_8))
}

fn wide_charset(start: &[u8]) -> Option<Charset> {
    // The mark of UTF-16LE is the first half of the one of UTF-32LE.
    let marked = || encoding_rs::Encoding::for_bom(start).map(|(charset, _)| charset);
    utf32(start).or_else(|| marked().or_else(|| unmarked_utf16(start)).map(Charset::Web))
}

/// The kind of UTF-32 that a file is in, if it starts like this. Numbers of
/// four bytes may be characters by chance, so without a byte order mark there
/// must be spaces or line ends, and letters among the characters.
fn utf32(start: &[u8]) -> Option<Charset> {
    let units = &start[..start.len() / 4 * 4];
    [(Charset::Utf32Le, decode_utf32(units, u32::from_le_bytes)), (Charset::Utf32Be, decode_utf32(units, u32::from_be_bytes))].into_iter().find_map(
        |(charset, text)| {
            let text = text.filter(|text| is_plain(text))?;
            let letters = text.chars().filter(|c| c.is_alphabetic()).count();
            let is_text = text.starts_with(MARK) || (text.contains([' ', '\n']) && letters * 4 >= text.chars().count());
            is_text.then_some(charset)
        },
    )
}

/// The kind of UTF-16 that a file without a byte order mark is in, if it starts
/// like this. Many bytes that are no text give rare characters, but only text
/// has spaces or line ends among them, and those tell the two kinds apart.
fn unmarked_utf16(start: &[u8]) -> Option<&'static encoding_rs::Encoding> {
    // Text that is mostly ASCII is valid UTF-8 too, but every other byte is zero.
    let zeros = start.iter().filter(|b| **b == 0).count();
    if zeros <= start.len() / 3 && std::str::from_utf8(start).map_or_else(|e| e.error_len().is_none(), |_| true) {
        return None;
    }
    let (units, _) = start.as_chunks::<2>();
    let spaces = |half: usize| units.iter().filter(|unit| unit[1 - half] == 0 && unit[half].is_ascii_whitespace()).count();
    let (little, big) = (spaces(0), spaces(1));
    let charset = if little > big { UTF_16LE } else { UTF_16BE };
    (little != big && is_start_in(start, charset)).then_some(charset)
}

/// Whether `start` holds plain text in `charset`, maybe with a part of a
/// character at the end.
fn is_start_in(start: &[u8], charset: &'static encoding_rs::Encoding) -> bool {
    let mut decoder = charset.new_decoder_without_bom_handling();
    let mut text = String::with_capacity(decoder.max_utf8_buffer_length_without_replacement(start.len()).unwrap_or_default());
    decoder.decode_to_string_without_replacement(start, &mut text, false).0 == DecoderResult::InputEmpty && is_plain(&text)
}

/// Only control characters that occur in text files: those that the `file`
/// command accepts, and Ctrl-Z, which old DOS editors put at the end.
fn is_plain(text: &str) -> bool {
    text.chars().all(|c| !(c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}')) || matches!(c, '\x07'..='\r' | '\x1a' | '\x1b'))
}

/// What `bytes` may be in, apart from UTF-8 and UTF-16, the likeliest first.
fn older_charsets(bytes: &[u8]) -> Vec<&'static encoding_rs::Encoding> {
    if bytes.contains(&0) || is_damaged_utf8(bytes) {
        return Vec::new();
    }
    let mut detector = EncodingDetector::new(Iso2022JpDetection::Deny);
    detector.feed(bytes, true);
    let guess = detector.guess(None, Utf8Detection::Deny);
    if guess == GBK || is_short_chinese(bytes) {
        vec![GBK, GB18030, guess]
    } else {
        vec![guess]
    }
}

/// Most characters are intact UTF-8, such as in a file that was cut off. Read
/// as another encoding, all of them would be wrong.
fn is_damaged_utf8(bytes: &[u8]) -> bool {
    let (mut intact, mut broken) = (0, 0);
    for chunk in bytes.utf8_chunks() {
        intact += chunk.valid().chars().filter(|c| !c.is_ascii()).count();
        broken += usize::from(!chunk.invalid().is_empty());
    }
    intact > broken
}

/// A few characters, as in one short comment, are too little for the detector:
/// it takes one in four such comments in GBK for another language. So they
/// count as GBK if that gives everyday Chinese characters or punctuation.
fn is_short_chinese(bytes: &[u8]) -> bool {
    let (mut everyday, mut all) = (0, 0);
    let mut rest = bytes.iter().skip_while(|b| b.is_ascii());
    while let Some(lead) = rest.next() {
        if lead.is_ascii() {
            continue;
        }
        let trail = rest.next().copied().unwrap_or_default();
        all += 1;
        everyday += usize::from(trail >= 0xa1 && matches!(lead, 0xa1 | 0xa3 | 0xb0..=0xd7));
        if all == 12 {
            return false;
        }
    }
    everyday * 5 >= all * 4
}

#[cfg(test)]
mod tests {
    use super::*;
    use encoding_rs::{ISO_2022_JP, WINDOWS_1251, WINDOWS_1252};
    use proptest::prelude::*;

    fn file(bytes: &[u8], named: Option<Encoding>) -> TextFile {
        let (text, encoding) = decode(bytes, named).unwrap_or_else(|e| panic!("{bytes:x?}: {e}"));
        TextFile { text: text.into_owned(), encoding, bytes: bytes.to_vec() }
    }

    fn utf16(text: &str, unit: fn(u16) -> [u8; 2]) -> Vec<u8> {
        text.encode_utf16().flat_map(unit).collect()
    }

    #[test]
    fn encodings_are_recognised_and_kept() {
        for (charset, text) in [
            (GBK, "// 这个函数用来计算两个数的和，返回结果。\n"),
            (GBK, "// 中\n"),
            (GBK, "int n; // 计数器\r\n"),
            (GBK, "// 作者 李四\n\x1a"),
            (GBK, "// —— ……\n"),
            (GB18030, "// 中文 😀\n"),
            (BIG5, "// 這個函數用來計算兩個數字的總和，並傳回結果。\n"),
            (SHIFT_JIS, "// この関数は二つの数の合計を返します。\n"),
            (EUC_KR, "// 이 함수는 두 수의 합을 반환합니다.\n"),
            (WINDOWS_1252, "// Author: Jörg Müller\n"),
            (WINDOWS_1251, "// Функция возвращает сумму двух чисел\n"),
        ] {
            let bytes = charset.encode(text).0;
            let file = file(&bytes, None);
            assert_eq!((&*file.text, file.encoding.name()), (text, charset.name()));
            assert_eq!(file.with_text(text).unwrap(), *bytes);
        }
    }

    #[test]
    fn utf16_is_recognised_with_and_without_a_byte_order_mark() {
        let long = "一个函数，返回 1。\r\n".repeat(1000);
        for text in ["中文 a\r\n", "x\n", "// 一\n", "一一一\n中\n", &long] {
            for (unit, name) in [(u16::to_le_bytes as fn(u16) -> [u8; 2], "UTF-16LE"), (u16::to_be_bytes, "UTF-16BE")] {
                for mark in ["", "\u{feff}"] {
                    let bytes = utf16(&format!("{mark}{text}"), unit);
                    assert!(!is_binary(&bytes[..bytes.len().min(START_BYTES - 1)]), "{name}: {text:.20}");
                    let file = file(&bytes, None);
                    assert_eq!((&*file.text, file.encoding.name()), (text, name));
                    assert_eq!(file.with_text("新").unwrap(), utf16(&format!("{mark}新"), unit));
                }
            }
        }
    }

    #[test]
    fn a_byte_order_mark_is_kept_but_is_no_part_of_the_text() {
        let file = file("\u{feff}中文 a\r\n".as_bytes(), None);
        assert_eq!((&*file.text, file.encoding.name()), ("中文 a\r\n", "UTF-8"));
        assert_eq!(file.with_text("new").unwrap(), "\u{feff}new".as_bytes());
    }

    #[test]
    fn other_content_is_not_taken_for_text() {
        let cut_off = &"// 这个函数用来计算".as_bytes()[..26];
        for bytes in [
            cut_off,
            b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\xff",
            b"\xff\xfea\x00\x00\x00",
            b"\xff\xfea",
            b"\x1f\x8b\x08\x08\xd6\xd0\x01",
            b"\x00\x9f\x92\x96",
            b"a\xff\x00b",
        ] {
            assert_eq!(decode(bytes, None).unwrap_err().kind(), ErrorKind::InvalidData, "{bytes:x?}");
        }
        assert!(!is_wide(b"\xef\xbb\xbfa") && is_wide(b"\xff\xfea\0") && is_wide(b"a\0b\0c\0\n\0"));
        assert!(is_binary(b"\x7fELF\x02\x01\x01\x00\x00\x00") && !is_binary(b"\xff\xfea\x00") && !is_binary(b"\xd6\xd0"));
        // Names as `find -print0` lists them.
        let listed = b"a.txt\x00b.txt\x00";
        assert!(is_binary(listed) && file(listed, None).encoding.is_utf8());
    }

    /// These read as something else, or as plain ASCII, without a name.
    #[test]
    fn a_named_encoding_is_used_if_the_content_fits_it() {
        for (name, charset, text) in [("big5", BIG5, "// 測試\n"), (" Shift_JIS", SHIFT_JIS, "ｱｲｳ\n"), ("iso-2022-jp", ISO_2022_JP, "// 日本\n")] {
            let bytes = charset.encode(text).0;
            assert_ne!(file(&bytes, None).text, text, "{name}");
            let file = file(&bytes, Some(Encoding::named(name).unwrap()));
            assert_eq!((&*file.text, file.encoding.name()), (text, charset.name()));
            assert_eq!(file.with_text(text).unwrap(), *bytes);
        }
        let big5 = Some(Encoding::named("big5").unwrap());
        assert_eq!(file("中文，已经转换。".as_bytes(), big5).encoding, Encoding::default());
        assert!(decode(b"\xff\xff\x00\x01", big5).unwrap_err().to_string().contains("Big5"));

        for (name, new) in [("utf-8-bom", "\u{feff}a".as_bytes()), ("utf-16le", b"\xff\xfea\x00"), ("UTF-8", b"a")] {
            assert_eq!(Encoding::named(name).unwrap().encode("a").unwrap(), new, "{name}");
        }
        for unknown in ["", "ansi", "x-user-defined", "ibm", "utf-9"] {
            assert!(Encoding::named(unknown).unwrap_err().to_string().contains("such as utf-8"), "{unknown}");
        }
    }

    /// The last file was converted from GBK to UTF-8.
    #[test]
    fn a_diff_shows_every_file_in_its_encoding() {
        let (sum, difference) = ("// 返回两个数的和", "// 返回两个数的差");
        let files = [
            ("求和.c", (sum, GBK), (difference, GBK)),
            ("sum.rb", ("# 二つの数の合計を返します", SHIFT_JIS), ("# 二つの数の差を返します", SHIFT_JIS)),
            ("sum.c", (sum, GBK), (sum, UTF_8)),
        ];
        let (mut diff, mut expected) = (Vec::new(), String::new());
        for (name, old, new) in files {
            let head = format!("diff --git a/{name} b/{name}\n--- a/{name}\n+++ b/{name}\n@@ -1,2 +1,2 @@\n ok\n");
            diff.extend_from_slice(head.as_bytes());
            expected.push_str(&head);
            for (sign, (line, charset)) in [('-', old), ('+', new)] {
                let line = format!("{sign}{line}\r\n");
                diff.extend_from_slice(&charset.encode(&line).0);
                expected.push_str(&line);
            }
        }
        assert_eq!(diff_text(&diff), expected);
        assert_eq!(diff_text(b"+\xff\xff\x01\n ok"), "+\u{fffd}\u{fffd}\x01\n ok");
    }

    /// Big5 has two codes for 十. Only one of them is ever written.
    #[test]
    fn a_file_that_cannot_be_written_back_as_it_was_is_not_changed() {
        let big5 = Encoding::named("big5").unwrap();
        let file = file(b"\xa2\xcc \xa7\x40", Some(big5));
        assert_eq!(file.text, "十 作");
        assert!(file.with_text("十 作者").unwrap_err().to_string().contains("Big5"));
    }

    #[test]
    fn a_character_that_an_encoding_lacks_is_named() {
        let error = Encoding::named("gbk").unwrap().encode("好的 😀").unwrap_err().to_string();
        assert!(error.contains("`😀`") && error.contains("GBK"), "{error}");
    }

    #[test]
    fn utf32_is_recognised_with_and_without_a_byte_order_mark() {
        let long = "一个函数，返回 1。\r\n".repeat(1000);
        for text in ["fn main() {}\n", "x\n", "中文 😀\r\n", &long] {
            for (name, unit) in [("UTF-32LE", u32::to_le_bytes as fn(u32) -> [u8; 4]), ("UTF-32BE", u32::to_be_bytes)] {
                for mark in ["", "\u{feff}"] {
                    let utf32 = |text: &str| -> Vec<u8> { format!("{mark}{text}").chars().flat_map(|c| unit(c.into())).collect() };
                    let bytes = utf32(text);
                    assert!(!is_binary(&bytes[..bytes.len().min(START_BYTES - 1)]), "{name}: {text:.20}");
                    let file = file(&bytes, None);
                    assert_eq!((&*file.text, file.encoding.name()), (text, name));
                    assert_eq!(file.with_text("新").unwrap(), utf32("新"));
                }
            }
        }
        // Small numbers of four bytes are no text.
        let numbers: Vec<u8> = (9..14u32).chain(32..60).flat_map(u32::to_le_bytes).collect();
        assert!(is_binary(&numbers) && decode(&numbers, None).is_ok_and(|(_, encoding)| encoding.is_utf8()));
    }

    #[test]
    fn ebcdic_is_recognised_and_kept() {
        let cobol = "       IDENTIFICATION DIVISION.\n       PROGRAM-ID. HELLO.\n           DISPLAY 'HELLO, WORLD'.\n";
        let c = "int main(void) {\n    int a[3] = {1, 2, 3}; /* three */\n    return a[0] ^ 1;\n}\n";
        for (named, found, text) in [
            ("ibm1047", "IBM1047", cobol),
            ("ibm1047", "IBM1047", c),
            ("ibm037", "IBM037", c),
            ("ibm1388", "IBM1388", "* 这个程序计算两个数的和，返回结果。\nMOVE A TO B.\n"),
            ("ibm937", "IBM1371", "* 這個程式計算兩個數字的總和，並傳回結果。\nMOVE A TO B.\n"),
            ("ibm939", "IBM1399", "* このプログラムは合計を計算します。\nMOVE A TO B.\n"),
            ("ibm933", "IBM1364", "* 이 프로그램은 두 수의 합을 반환합니다.\nMOVE A TO B.\n"),
        ] {
            let mainframe = Encoding::named(named).unwrap().encode(text).unwrap();
            let converted: Vec<u8> = mainframe.iter().map(|b| if *b == 0x15 { 0x25 } else { *b }).collect();
            for bytes in [mainframe, converted] {
                assert!(!is_binary(&bytes));
                let file = file(&bytes, None);
                assert_eq!((&*file.text, file.encoding.name()), (text, found), "{named}");
                assert_eq!(file.with_text(text).unwrap(), bytes, "{named}");
            }
        }
    }

    #[test]
    fn short_text_in_other_encodings_is_not_taken_for_ebcdic() {
        for (charset, text) in
            [(GBK, "中@"), (GBK, "作者@李四"), (GBK, "字符@中文@计算"), (WINDOWS_1252, "é@b.c"), (WINDOWS_1251, "ФУНКЦИЯ@ВОЗВРАЩАЕТ"), (SHIFT_JIS, "計算@返")]
        {
            let bytes = charset.encode(text).0;
            assert!(code_page::detect_ebcdic(&bytes).is_none(), "{text}");
        }
    }

    #[test]
    fn encodings_have_all_their_usual_names() {
        for (name, found) in [
            ("cp936", "GBK"),
            ("CP932", "Shift_JIS"),
            ("ms949", "EUC-KR"),
            ("cp1252", "windows-1252"),
            ("1251", "windows-1251"),
            ("65001", "UTF-8"),
            ("utf32", "UTF-32LE"),
            ("UTF-32BE", "UTF-32BE"),
            ("utf-7", "UTF-7"),
            ("hz-gb-2312", "HZ-GB-2312"),
            ("iso-2022-kr", "ISO-2022-KR"),
            ("EBCDIC", "IBM1047"),
            ("IBM-37", "IBM037"),
            ("cp437", "IBM437"),
            ("johab", "JOHAB"),
        ] {
            assert_eq!(Encoding::named(name).unwrap().name(), found, "{name}");
        }
    }

    #[test]
    fn a_diff_of_an_ebcdic_file_shows_its_lines() {
        let ebcdic = |text: &str| Encoding::named("ibm1047").unwrap().encode(text).unwrap();
        let (old, new) = ("MOVE A TO B.\nSTOP RUN.\n", "MOVE A TO C.\nSTOP RUN.\n");
        let head = "diff --git a/a.cbl b/a.cbl\n--- a/a.cbl\n+++ b/a.cbl\n@@ -1 +1 @@\n";
        let end = "\n\\ No newline at end of file\n";
        let diff = [head.as_bytes(), b"-", &ebcdic(old), end.as_bytes(), b"+", &ebcdic(new), end.as_bytes()].concat();
        let end = &end[1..];
        assert_eq!(diff_text(&diff), format!("{head}-MOVE A TO B.\n-STOP RUN.\n{end}+MOVE A TO C.\n+STOP RUN.\n{end}"));
    }

    proptest! {
        /// Saving a file without a change must not alter a byte.
        #[test]
        fn prop_text_is_written_back_as_it_was(bytes in prop::collection::vec(prop_oneof![b' '..0x7f, 0x80u8.., Just(b'\n'), Just(0)], 0..40)) {
            if let Ok((text, encoding)) = decode(&bytes, None) {
                let file = TextFile { text: text.into_owned(), encoding, bytes: bytes.clone() };
                if let Ok(saved) = file.with_text(&file.text) {
                    prop_assert_eq!(saved, bytes, "{}", encoding.name());
                }
            }
        }
    }
}
