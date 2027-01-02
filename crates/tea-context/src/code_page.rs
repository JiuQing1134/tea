//! Encodings that web browsers do not know: EBCDIC, which IBM mainframes use,
//! and the code pages of DOS, old Macs and single countries.
//!
//! The tables in `code_pages/` come from the converter of the GNU C library. In
//! `single.txt`, every line has the name of a code page and the character of
//! each byte as four hexadecimal digits. `double.txt` has the characters that
//! two bytes stand for in Chinese, Japanese and Korean: every line has a code
//! and the characters from there on. U+FFFD is a code that is not in use.

use std::collections::HashMap;
use std::sync::{LazyLock, OnceLock};

const UNUSED: char = '\u{fffd}';
/// What stands between these two bytes is in pairs.
const SHIFT_OUT: u8 = 0x0e;
const SHIFT_IN: u8 = 0x0f;
/// EBCDIC has two bytes for the end of a line. Mainframes write the first one,
/// converters of other systems often the second one.
const NEW_LINE: u8 = 0x15;
const LINE_FEED: u8 = 0x25;
/// With fewer characters, EBCDIC is not recognised.
const SHORTEST: usize = 12;

static ALL: LazyLock<Vec<CodePage>> = LazyLock::new(|| {
    let lines = include_str!("code_pages/single.txt").lines();
    lines.filter_map(|line| line.split_once(' ')).map(|(name, single)| CodePage { name, single, maps: OnceLock::new() }).collect()
});

#[derive(Debug)]
pub(crate) struct CodePage {
    pub(crate) name: &'static str,
    single: &'static str,
    maps: OnceLock<Maps>,
}

#[derive(Debug)]
struct Maps {
    single: Vec<char>,
    /// By the two bytes. Empty if the code page has no pairs.
    double: Vec<char>,
    codes: HashMap<char, u16>,
}

impl CodePage {
    /// `wanted` is a name as [`key`] gives it.
    pub(crate) fn named(wanted: &str) -> Option<&'static Self> {
        let wanted = match wanted {
            "ebcdic" => "1047",
            "1361" => "johab",
            other => other,
        };
        ALL.iter().find(|page| key(page.name) == wanted)
    }

    fn maps(&self) -> &Maps {
        self.maps.get_or_init(|| {
            let digits = self.single.as_bytes().chunks(4).filter_map(|digits| std::str::from_utf8(digits).ok());
            let single: Vec<char> = digits.map(|digits| u32::from_str_radix(digits, 16).ok().and_then(char::from_u32).unwrap_or(UNUSED)).collect();
            let double = double_table(self.name);
            let pairs = double.iter().enumerate().map(|(at, c)| (*c, at as u16));
            // Of several codes for a character, these are the ones that other programs write.
            let bytes = single.iter().enumerate().map(|(at, c)| (*c, at as u16)).rev();
            let mut codes: HashMap<char, u16> = pairs.chain(bytes).collect();
            codes.remove(&UNUSED);
            Maps { single, double, codes }
        })
    }

    pub(crate) fn is_ebcdic(&self) -> bool {
        self.maps().single[usize::from(LINE_FEED)] == '\n'
    }

    /// `None` if the bytes do not fit. The flag tells whether lines end as on a mainframe.
    pub(crate) fn decode(&self, bytes: &[u8]) -> Option<(String, bool)> {
        let maps = self.maps();
        let count = |end: u8| bytes.iter().filter(|b| **b == end).count();
        let shifts = self.is_ebcdic() && !maps.double.is_empty();
        let mainframe = self.is_ebcdic() && count(NEW_LINE) >= count(LINE_FEED);
        let mut text = String::with_capacity(bytes.len());
        let mut rest = bytes.iter().copied();
        let mut in_pairs = false;
        while let Some(byte) = rest.next() {
            let c = match byte {
                SHIFT_OUT | SHIFT_IN if shifts => {
                    if in_pairs == (byte == SHIFT_OUT) {
                        return None;
                    }
                    in_pairs = !in_pairs;
                    continue;
                }
                _ if in_pairs || (!shifts && !maps.double.is_empty() && maps.single[usize::from(byte)] == UNUSED) => {
                    maps.double[usize::from(u16::from_be_bytes([byte, rest.next()?]))]
                }
                NEW_LINE if mainframe => '\n',
                LINE_FEED if mainframe => '\u{85}',
                _ => maps.single[usize::from(byte)],
            };
            if c == UNUSED {
                return None;
            }
            text.push(c);
        }
        (!in_pairs).then_some((text, mainframe))
    }

    /// Fails with the first character that the code page lacks.
    pub(crate) fn encode(&self, text: &str, mainframe: bool) -> Result<Vec<u8>, char> {
        let maps = self.maps();
        let shifts = self.is_ebcdic();
        let mut bytes = Vec::with_capacity(text.len());
        let mut in_pairs = false;
        for c in text.chars() {
            let code = match c {
                '\n' if mainframe => u16::from(NEW_LINE),
                '\u{85}' if mainframe => u16::from(LINE_FEED),
                _ => *maps.codes.get(&c).ok_or(c)?,
            };
            let is_pair = code > 0xff;
            if shifts && is_pair != in_pairs {
                bytes.push(if is_pair { SHIFT_OUT } else { SHIFT_IN });
                in_pairs = is_pair;
            }
            if is_pair {
                bytes.push((code >> 8) as u8);
            }
            bytes.push(code as u8);
        }
        if in_pairs {
            bytes.push(SHIFT_IN);
        }
        Ok(bytes)
    }
}

fn double_table(name: &str) -> Vec<char> {
    let mut lines = include_str!("code_pages/double.txt").lines();
    if !lines.any(|line| line.strip_prefix("# ").is_some_and(|names| names.split(' ').any(|n| n == name))) {
        return Vec::new();
    }
    let mut table = vec![UNUSED; 0x10000];
    for (code, row) in lines.map_while(|line| line.split_once(' ').filter(|(code, _)| *code != "#")) {
        let Ok(code) = usize::from_str_radix(code, 16) else { continue };
        for (place, c) in table.iter_mut().skip(code).zip(row.chars()) {
            *place = c;
        }
    }
    table
}

/// The same for all the usual ways to write a name: `cp037`, `IBM-37` and `ccsid 37` are `37`.
pub(crate) fn key(name: &str) -> String {
    let name: String = name.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).collect();
    let number = ["ibm", "cp", "ccsid", "ms", "windows"].iter().find_map(|prefix| name.strip_prefix(prefix)).unwrap_or(&name);
    if number.bytes().all(|b| b.is_ascii_digit()) {
        number.trim_start_matches('0').to_string()
    } else {
        name
    }
}

/// The likeliest code page of `bytes`, if they are EBCDIC. It takes the whole
/// file, because a single comment far down may tell the code pages apart.
pub(crate) fn detect_ebcdic(bytes: &[u8]) -> Option<&'static CodePage> {
    // Any other text has ASCII spaces and line feeds, which mean nothing in EBCDIC.
    if bytes.iter().any(|b| matches!(b, 0 | b'\n' | b' ')) {
        return None;
    }
    let (single, pairs) = split_pairs(bytes)?;
    if !single.contains(&0x40) && pairs.is_empty() {
        return None;
    }
    let candidates: &[&str] = if pairs.is_empty() { &["IBM1047", "IBM037", "IBM500"] } else { &["IBM1388", "IBM1371", "IBM1399", "IBM1390", "IBM1364"] };
    let score = |page: &CodePage| {
        let maps = page.maps();
        let ascii = single.iter().filter(|b| matches!(maps.single[usize::from(**b)], ' '..='~')).count();
        let chars = || pairs.iter().map(|pair| maps.double[usize::from(u16::from_be_bytes(*pair))]);
        ascii + chars().filter(|c| is_everyday(*c, page.name)).count()
    };
    let (page, best) =
        candidates.iter().filter_map(|name| CodePage::named(&key(name))).map(|page| (page, score(page))).rev().max_by_key(|(_, score)| *score)?;
    let maps = page.maps();
    let blank = |b: u8| matches!(b, NEW_LINE | LINE_FEED | 0x05 | 0x0c | 0x0d);
    let printed = single.iter().filter(|b| !blank(**b)).count() + pairs.len();
    let words = single.iter().filter(|b| matches!(maps.single[usize::from(**b)], ' ' | '0'..='9' | 'A'..='Z' | 'a'..='z')).count() + pairs.len();
    // A few characters of another encoding may look like this by chance.
    let plain = best * 20 >= printed * if pairs.is_empty() { 19 } else { 12 };
    (plain && printed >= SHORTEST && words * 2 >= printed).then_some(page)
}

type Split = (Vec<u8>, Vec<[u8; 2]>);

/// The bytes that stand alone, and the pairs.
fn split_pairs(bytes: &[u8]) -> Option<Split> {
    let (mut single, mut pairs) = (Vec::new(), Vec::new());
    let mut rest = bytes.iter().copied();
    while let Some(byte) = rest.next() {
        match byte {
            SHIFT_IN => return None,
            SHIFT_OUT => {
                while let Some(lead) = rest.next().filter(|b| *b != SHIFT_IN) {
                    if lead < 0x40 {
                        return None;
                    }
                    pairs.extend(rest.next().map(|trail| [lead, trail]));
                }
            }
            _ => single.push(byte),
        }
    }
    Some((single, pairs))
}

/// Whether `c` is common in the language of the code page. Each of them
/// gives characters for most pairs, but rare ones if it is the wrong one.
fn is_everyday(c: char, page: &str) -> bool {
    let (charset, common) = match page {
        "IBM1388" => (encoding_rs::GBK, 0xb0..=0xd7),
        "IBM1371" => (encoding_rs::BIG5, 0xa4..=0xc6),
        "IBM1364" => (encoding_rs::EUC_KR, 0xb0..=0xc8),
        _ if matches!(c, '\u{3041}'..='\u{30fe}') => return true,
        _ => (encoding_rs::SHIFT_JIS, 0x88..=0x97),
    };
    let mut buffer = [0; 4];
    let (bytes, _, absent) = charset.encode(c.encode_utf8(&mut buffer));
    // GBK has its rare characters in the same rows, at lower second bytes.
    !absent && bytes.len() == 2 && common.contains(&bytes[0]) && (bytes[1] >= 0xa1 || page != "IBM1388")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(name: &str) -> &'static CodePage {
        CodePage::named(&key(name)).unwrap_or_else(|| panic!("{name}"))
    }

    #[test]
    fn every_code_page_gives_back_what_it_was_given() {
        assert!(ALL.len() > 150);
        for one in ALL.iter() {
            assert_eq!(page(one.name).name, one.name, "two code pages have this name");
            let maps = one.maps();
            assert_eq!(maps.single.len(), 256, "{}", one.name);
            let text: String = maps.codes.keys().filter(|c| !(one.is_ebcdic() && matches!(c, '\u{e}' | '\u{f}'))).collect();
            for mainframe in [false, true].into_iter().filter(|mainframe| one.is_ebcdic() || !mainframe) {
                // The ends of lines tell the two kinds apart.
                let text = format!("{text}{}", if mainframe { "\n" } else { "\n\n" });
                let bytes = one.encode(&text, mainframe).unwrap_or_else(|c| panic!("{}: {c:?}", one.name));
                assert!(one.decode(&bytes) == Some((text, mainframe)), "{} {mainframe}", one.name);
            }
        }
    }

    #[test]
    fn known_codes() {
        for (name, text, bytes) in [
            ("cp037", "Hi [1]\n", &b"\xc8\x89\x40\xba\xf1\xbb\x15"[..]),
            ("IBM-1047", "[]", b"\xad\xbd"),
            ("ccsid 500", "[]", b"\x4a\x5a"),
            ("ebcdic", "{}", b"\xc0\xd0"),
            ("1388", "a中文b", b"\x81\x0e\x5b\xcf\x57\xc3\x0f\x82"),
            ("cp437", "é│", b"\x82\xb3"),
            ("cp1361", "가 \\", b"\x88\x61 \\"),
            ("euc-tw", "中a", b"\xc4\xe3a"),
        ] {
            assert_eq!(page(name).encode(text, true).unwrap(), bytes, "{name}");
            assert_eq!(page(name).decode(bytes).unwrap().0, text, "{name}");
        }
        assert_eq!(page("ibm037").encode("a中", true), Err('中'));
        for broken in [&b"\x0e\x59"[..], b"\x0e\x59\x5b", b"\x0f", b"\x0e\x0e\x0f"] {
            assert_eq!(page("1388").decode(broken), None, "{broken:x?}");
        }
    }
}
