//! Encodings that write everything in ASCII, mostly for old e-mail: UTF-7, HZ
//! for Chinese and ISO-2022-KR for Korean. Such a file looks like plain ASCII,
//! so they are only used if they are named.

use encoding_rs::{EUC_KR, GBK};

const KOREAN_HEADER: &[u8] = b"\x1b$)C";
const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SevenBit {
    Utf7,
    Hz,
    Korean,
}

impl SevenBit {
    /// `key` is a name as `code_page::key` gives it.
    pub(crate) fn named(key: &str) -> Option<Self> {
        match key {
            "utf7" | "65000" => Some(Self::Utf7),
            "hz" | "hzgb2312" | "52936" => Some(Self::Hz),
            "iso2022kr" | "50225" => Some(Self::Korean),
            _ => None,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Utf7 => "UTF-7",
            Self::Hz => "HZ-GB-2312",
            Self::Korean => "ISO-2022-KR",
        }
    }

    pub(crate) fn decode(self, bytes: &[u8]) -> Option<String> {
        if !bytes.is_ascii() {
            return None;
        }
        match self {
            Self::Utf7 => decode_utf7(bytes),
            Self::Hz => decode_hz(bytes),
            Self::Korean => decode_korean(bytes),
        }
    }

    /// Fails with the first character that the encoding lacks.
    pub(crate) fn encode(self, text: &str) -> Result<Vec<u8>, char> {
        match self {
            Self::Utf7 => Ok(encode_utf7(text)),
            Self::Hz => encode_pairs(text, GBK, Vec::new(), [b"~{", b"~}"]),
            Self::Korean => encode_pairs(text, EUC_KR, [KOREAN_HEADER, b"\n"].concat(), [b"\x0e", b"\x0f"]),
        }
    }
}

/// The character of two ASCII bytes, which are an 8-bit code less its high bits.
fn pair(charset: &'static encoding_rs::Encoding, lead: u8, trail: u8) -> Option<char> {
    let valid = (0x21..=0x7e).contains(&lead) && (0x21..=0x7e).contains(&trail);
    let code = [lead | 0x80, trail | 0x80];
    let text = charset.decode_without_bom_handling_and_without_replacement(&code)?;
    text.chars().next().filter(|_| valid)
}

fn decode_hz(bytes: &[u8]) -> Option<String> {
    let mut text = String::new();
    let mut rest = bytes.iter().copied();
    let mut in_pairs = false;
    while let Some(byte) = rest.next() {
        match (byte, in_pairs) {
            (b'~', _) => match (rest.next()?, in_pairs) {
                (b'{', false) => in_pairs = true,
                (b'}', true) => in_pairs = false,
                (b'~', false) => text.push('~'),
                // The line goes on.
                (b'\n', false) => {}
                _ => return None,
            },
            (_, true) => text.push(pair(GBK, byte, rest.next()?)?),
            (_, false) => text.push(char::from(byte)),
        }
    }
    (!in_pairs).then_some(text)
}

fn decode_korean(bytes: &[u8]) -> Option<String> {
    let header = [KOREAN_HEADER, b"\n"].concat();
    let mut text = String::new();
    let mut rest = bytes.strip_prefix(&*header)?.iter().copied();
    let mut in_pairs = false;
    while let Some(byte) = rest.next() {
        match byte {
            0x0e | 0x0f if in_pairs == (byte == 0x0e) => return None,
            0x0e | 0x0f => in_pairs = !in_pairs,
            _ if in_pairs => text.push(pair(EUC_KR, byte, rest.next()?)?),
            _ => text.push(char::from(byte)),
        }
    }
    (!in_pairs).then_some(text)
}

fn encode_pairs(text: &str, charset: &'static encoding_rs::Encoding, mut bytes: Vec<u8>, shift: [&[u8]; 2]) -> Result<Vec<u8>, char> {
    let mut in_pairs = false;
    for c in text.chars() {
        if c.is_ascii() == in_pairs {
            bytes.extend_from_slice(shift[usize::from(in_pairs)]);
            in_pairs = !in_pairs;
        }
        if c.is_ascii() {
            if matches!(c, '\x0e' | '\x0f' | '\x1b') {
                return Err(c);
            }
            bytes.extend(std::iter::repeat_n(c as u8, if c == '~' && charset == GBK { 2 } else { 1 }));
            continue;
        }
        let mut buffer = [0; 4];
        match charset.encode(c.encode_utf8(&mut buffer)).0[..] {
            [lead, trail] if pair(charset, lead & 0x7f, trail & 0x7f) == Some(c) => bytes.extend([lead & 0x7f, trail & 0x7f]),
            _ => return Err(c),
        }
    }
    if in_pairs {
        bytes.extend_from_slice(shift[1]);
    }
    Ok(bytes)
}

fn decode_utf7(bytes: &[u8]) -> Option<String> {
    let mut text = String::new();
    let mut rest = bytes.iter().copied().peekable();
    while let Some(byte) = rest.next() {
        if byte != b'+' {
            text.push(char::from(byte));
            continue;
        }
        if rest.next_if_eq(&b'-').is_some() {
            text.push('+');
            continue;
        }
        let (mut units, mut bits, mut held) = (Vec::new(), 0u32, 0);
        while let Some(digit) = rest.peek().and_then(|b| BASE64.iter().position(|d| d == b)) {
            rest.next();
            bits = (bits << 6) | digit as u32;
            held += 6;
            if held >= 16 {
                held -= 16;
                units.push((bits >> held) as u16);
                bits &= (1 << held) - 1;
            }
        }
        if units.is_empty() || held >= 6 || bits != 0 {
            return None;
        }
        text.push_str(&String::from_utf16(&units).ok()?);
        rest.next_if_eq(&b'-');
    }
    Some(text)
}

fn encode_utf7(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.chars().peekable();
    while let Some(c) = rest.next() {
        if c == '+' {
            bytes.extend(b"+-");
        } else if is_direct(c) {
            bytes.push(c as u8);
        } else {
            let mut units: Vec<u16> = c.encode_utf16(&mut [0; 2]).to_vec();
            while let Some(c) = rest.next_if(|c| !is_direct(*c) && *c != '+') {
                units.extend_from_slice(c.encode_utf16(&mut [0; 2]));
            }
            bytes.push(b'+');
            let (mut bits, mut held) = (0u32, 0);
            for unit in units {
                bits = (bits << 16) | u32::from(unit);
                held += 16;
                while held >= 6 {
                    held -= 6;
                    bytes.push(BASE64[(bits >> held) as usize & 63]);
                }
                bits &= (1 << held) - 1;
            }
            if held > 0 {
                bytes.push(BASE64[(bits << (6 - held)) as usize & 63]);
            }
            bytes.push(b'-');
        }
    }
    bytes
}

/// UTF-7 writes `\` and `~` in base64, because old mail systems altered them.
fn is_direct(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\r' | ' '..='}') && c != '\\' && c != '+'
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_is_written_as_the_standards_say() {
        for (encoding, text, bytes) in [
            (SevenBit::Utf7, "Hi 中文+1\n", &b"Hi +Ti1lhw-+-1\n"[..]),
            (SevenBit::Utf7, "😀", b"+2D3eAA-"),
            (SevenBit::Hz, "a~中文\n", b"a~~~{VPND~}\n"),
            (SevenBit::Korean, "a가\n", b"\x1b$)C\na\x0e0!\x0f\n"),
        ] {
            assert_eq!(encoding.encode(text).unwrap(), bytes, "{text}");
            assert_eq!(encoding.decode(bytes).unwrap(), text);
        }
        assert_eq!(SevenBit::Hz.encode("a😀"), Err('😀'));
        assert_eq!(SevenBit::Hz.encode("镕"), Err('镕'));
        for (encoding, broken) in [
            (SevenBit::Utf7, &b"+A"[..]),
            (SevenBit::Utf7, b"+!"),
            (SevenBit::Hz, b"~{VP"),
            (SevenBit::Hz, b"~x"),
            (SevenBit::Korean, b"a"),
            (SevenBit::Hz, b"\xd6\xd0"),
        ] {
            assert_eq!(encoding.decode(broken), None, "{broken:x?}");
        }
    }
}
