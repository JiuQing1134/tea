use crate::{OfficeError, Result};
use std::io::{Cursor, Read, Write};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

pub const MAX_ENTRIES: usize = 5_000;
pub const MAX_TOTAL_UNCOMPRESSED: u64 = 100 * 1024 * 1024;

/// Open a ZIP with OOXML safety limits (entry count, total size, path traversal,
/// compression ratio). Rejects suspicious archives before XML parsing.
pub fn open_zip(bytes: &[u8]) -> Result<ZipArchive<Cursor<&[u8]>>> {
    let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(|e| OfficeError::Zip(e.to_string()))?;
    if archive.len() > MAX_ENTRIES {
        return Err(OfficeError::Security(format!("zip has {} entries (limit {MAX_ENTRIES})", archive.len())));
    }
    let mut total: u64 = 0;
    for i in 0..archive.len() {
        let file = archive.by_index(i).map_err(|e| OfficeError::Zip(e.to_string()))?;
        let name = file.name().map_err(|e| OfficeError::Zip(e.to_string()))?.into_owned();
        if name.contains("..") || name.starts_with('/') || name.starts_with('\\') || name.contains('\\') {
            return Err(OfficeError::Security(format!("zip entry path rejected: {name}")));
        }
        let size = file.size();
        total = total.saturating_add(size);
        if total > MAX_TOTAL_UNCOMPRESSED {
            return Err(OfficeError::Security(format!("zip uncompressed size exceeds {} bytes", MAX_TOTAL_UNCOMPRESSED)));
        }
        if size > 0 && file.compressed_size() > 0 {
            let ratio = size / file.compressed_size().max(1);
            if ratio > 200 {
                return Err(OfficeError::Security(format!("zip entry `{name}` compression ratio {ratio} exceeds limit")));
            }
        }
    }
    Ok(archive)
}

pub fn archive_names(archive: &ZipArchive<Cursor<&[u8]>>) -> Result<Vec<String>> {
    archive.file_names().map(|name| name.map(|name| name.into_owned()).map_err(|e| OfficeError::Zip(e.to_string()))).collect()
}

pub fn read_part(archive: &mut ZipArchive<Cursor<&[u8]>>, name: &str) -> Result<Option<String>> {
    match archive.by_name(name) {
        Ok(mut f) => {
            let mut s = String::new();
            f.read_to_string(&mut s)?;
            Ok(Some(s))
        }
        Err(zip::result::ZipError::FileNotFound) => Ok(None),
        Err(e) => Err(OfficeError::Zip(e.to_string())),
    }
}

pub fn read_required(archive: &mut ZipArchive<Cursor<&[u8]>>, name: &str) -> Result<String> {
    read_part(archive, name)?.ok_or_else(|| OfficeError::Format(format!("missing required part {name}")))
}

/// Read every entry (name + raw bytes), preserving unknown parts for edits.
pub fn read_all_parts(bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>> {
    let mut archive = open_zip(bytes)?;
    let names = archive_names(&archive)?;
    let mut out = Vec::with_capacity(names.len());
    for name in names {
        let mut f = archive.by_name(&name).map_err(|e| OfficeError::Zip(e.to_string()))?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf)?;
        out.push((name, buf));
    }
    Ok(out)
}

pub fn write_parts(parts: &[(String, Vec<u8>)]) -> Result<Vec<u8>> {
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut zip = ZipWriter::new(&mut cursor);
        for (name, data) in parts {
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            zip.start_file(name.as_str(), opts).map_err(|e| OfficeError::Zip(e.to_string()))?;
            zip.write_all(data)?;
        }
        zip.finish().map_err(|e| OfficeError::Zip(e.to_string()))?;
    }
    Ok(cursor.into_inner())
}

pub fn write_new_zip(parts: Vec<(&str, String)>) -> Result<Vec<u8>> {
    let owned: Vec<(String, Vec<u8>)> = parts.into_iter().map(|(n, s)| (n.to_string(), s.into_bytes())).collect();
    write_parts(&owned)
}

/// Validate XML well-formedness with quick-xml (all events consumed).
pub fn validate_xml(xml: &str) -> Result<()> {
    use quick_xml::events::Event;
    use quick_xml::Reader;
    let mut reader = Reader::from_str(xml);
    loop {
        match reader.read_event() {
            Ok(Event::Eof) => break,
            Ok(_) => {}
            Err(e) => return Err(OfficeError::Xml(e.to_string())),
        }
    }
    Ok(())
}

/// True for characters allowed in XML 1.0 documents (including in character
/// references): `#x9 | #xA | #xD | [#x20-#xD7FF] | [#xE000-#xFFFD] | [#x10000-#x10FFFF]`.
/// Other C0 controls (e.g. `\u{1}`, `\u{8}`, `\u{1F}`) cannot be represented
/// even as numeric entities and make Word/Excel reject the package.
fn is_xml_1_0_char(c: char) -> bool {
    matches!(c, '\u{9}' | '\u{A}' | '\u{D}' | '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'..='\u{10FFFF}')
}

pub fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // Drop characters that XML 1.0 cannot carry at all so generated
            // OOXML stays well-formed for strict consumers.
            c if !is_xml_1_0_char(c) => {}
            _ => out.push(ch),
        }
    }
    out
}

pub fn xml_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        if let Some(end) = after.find(';') {
            let entity = &after[1..end];
            let decoded: Option<String> = match entity {
                "amp" => Some("&".into()),
                "lt" => Some("<".into()),
                "gt" => Some(">".into()),
                "quot" => Some("\"".into()),
                "apos" => Some("'".into()),
                _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                    u32::from_str_radix(&entity[2..], 16).ok().and_then(char::from_u32).map(|c| c.to_string())
                }
                _ if entity.starts_with('#') => entity[1..].parse::<u32>().ok().and_then(char::from_u32).map(|c| c.to_string()),
                _ => None,
            };
            match decoded {
                Some(d) => {
                    out.push_str(&d);
                    rest = &after[end + 1..];
                    continue;
                }
                None => {
                    out.push('&');
                    rest = &rest[pos + 1..];
                    continue;
                }
            }
        } else {
            out.push('&');
            rest = &rest[pos + 1..];
        }
    }
    out.push_str(rest);
    out
}

/// Resolve a quick-xml `GeneralRef` (entity without `&`/`;`) to text.
pub fn resolve_entity(ref_name: &str) -> String {
    let encoded = format!("&{ref_name};");
    xml_unescape(&encoded)
}

/// Apply literal replacements across XML text nodes of the given parts
/// (simple, predictable find/replace on escaped strings; works on generated
/// documents and placeholder templates).
pub fn edit_parts_replace(bytes: &[u8], targets: &[&str], replacements: &[(String, String)], part_filter: impl Fn(&str) -> bool) -> Result<(Vec<u8>, usize)> {
    let mut parts = read_all_parts(bytes)?;
    let mut total_changes = 0usize;
    for (name, data) in &mut parts {
        if !targets.contains(&name.as_str()) && !part_filter(name) {
            continue;
        }
        let Ok(mut text) = std::str::from_utf8(data).map(str::to_string) else {
            continue;
        };
        let mut changed = false;
        for (old, new) in replacements {
            let old_esc = xml_escape(old);
            let new_esc = xml_escape(new);
            let n = text.matches(&old_esc).count();
            if n > 0 {
                text = text.replace(&old_esc, &new_esc);
                total_changes += n;
                changed = true;
            }
        }
        if changed {
            *data = text.into_bytes();
        }
    }
    Ok((write_parts(&parts)?, total_changes))
}
