//! Property & regression tests for verified office-layer invariants:
//! - INV-B-39: office ZIP safety caps (entry count, declared uncompressed total,
//!   ratio, traversal names)
//! - INV-B-48: office XML generation: escaping, placeholder check, and
//!   read/edit roundtrip
//!
//! Failure persistence is disabled so no `proptest-regressions/` files are written.

use proptest::prelude::*;
use std::io::{Cursor, Write};
use tea_office::ziputil::{open_zip, xml_escape, xml_unescape, MAX_ENTRIES};
use tea_office::{check_office_bytes, docx_bytes_from_markdown_with_title, read_docx_bytes, OfficeFormat};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

fn zip_with(entries: &[(&str, &[u8])], method: CompressionMethod) -> Vec<u8> {
    let mut w = ZipWriter::new(Cursor::new(Vec::new()));
    let opts = SimpleFileOptions::default().compression_method(method);
    for (name, data) in entries {
        w.start_file(*name, opts).unwrap();
        w.write_all(data).unwrap();
    }
    w.finish().unwrap().into_inner()
}

// ---- INV-B-39: ZIP safety caps --------------------------------------------

#[test]
fn inv_b39_zip_rejects_too_many_entries_and_traversal_names() {
    // > MAX_ENTRIES entries.
    let mut many: Vec<(String, &[u8])> = Vec::new();
    for i in 0..(MAX_ENTRIES + 1) {
        many.push((format!("f{i}.txt"), b"x"));
    }
    let mut w = ZipWriter::new(Cursor::new(Vec::new()));
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for (name, data) in &many {
        w.start_file(name.as_str(), opts).unwrap();
        w.write_all(data).unwrap();
    }
    let bytes = w.finish().unwrap().into_inner();
    let err = open_zip(&bytes).unwrap_err().to_string();
    assert!(err.contains("entries"), "{err}");

    // Traversal / absolute / backslash names are rejected.
    for bad in ["../evil.txt", "a/../../evil.txt", "/abs.txt", "\\abs.txt", "a\\b.txt", "dir/../out.xml"] {
        let bytes = zip_with(&[(bad, b"x")], CompressionMethod::Stored);
        let err = open_zip(&bytes).unwrap_err().to_string();
        assert!(err.contains("path rejected"), "{bad}: {err}");
    }
    // Normal names open fine.
    let bytes = zip_with(&[("word/document.xml", b"<x/>")], CompressionMethod::Stored);
    assert!(open_zip(&bytes).is_ok());
}

#[test]
fn inv_b39_zip_rejects_excessive_ratio_and_declared_total() {
    // 1 MiB of zeros deflates to a few KiB: ratio far above 200.
    let zeros = vec![0u8; 1024 * 1024];
    let bytes = zip_with(&[("word/document.xml", &zeros)], CompressionMethod::Deflated);
    assert!(bytes.len() < 16 * 1024, "deflated zeros are tiny: {}", bytes.len());
    let err = open_zip(&bytes).unwrap_err().to_string();
    assert!(err.contains("ratio") || err.contains("size"), "{err}");

    // Hand-crafted ZIP whose central directory declares a 101 MiB
    // uncompressed member with only 10 compressed bytes (no big allocation).
    let fake = fake_zip_entry("big.bin", 10, 101 * 1024 * 1024);
    let err = open_zip(&fake).unwrap_err().to_string();
    assert!(err.contains("uncompressed size exceeds"), "{err}");
}

/// Minimal single-entry stored ZIP with explicit (possibly lying) sizes.
fn fake_zip_entry(name: &str, comp_size: u32, uncomp_size: u32) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let name_b = name.as_bytes();
    let data = vec![0u8; comp_size as usize];
    // Local file header.
    out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes()); // version needed
    out.extend_from_slice(&0u16.to_le_bytes()); // flags
    out.extend_from_slice(&0u16.to_le_bytes()); // method: stored
    out.extend_from_slice(&0u16.to_le_bytes()); // time
    out.extend_from_slice(&0u16.to_le_bytes()); // date
    out.extend_from_slice(&0u32.to_le_bytes()); // crc32 (not validated by central-dir scan)
    out.extend_from_slice(&comp_size.to_le_bytes());
    out.extend_from_slice(&uncomp_size.to_le_bytes());
    out.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // extra len
    out.extend_from_slice(name_b);
    out.extend_from_slice(&data);
    let cd_offset = out.len() as u32;
    // Central directory header.
    out.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
    out.extend_from_slice(&20u16.to_le_bytes()); // version made by
    out.extend_from_slice(&20u16.to_le_bytes()); // version needed
    out.extend_from_slice(&0u16.to_le_bytes()); // flags
    out.extend_from_slice(&0u16.to_le_bytes()); // method
    out.extend_from_slice(&0u16.to_le_bytes()); // time
    out.extend_from_slice(&0u16.to_le_bytes()); // date
    out.extend_from_slice(&0u32.to_le_bytes()); // crc
    out.extend_from_slice(&comp_size.to_le_bytes());
    out.extend_from_slice(&uncomp_size.to_le_bytes());
    out.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // extra
    out.extend_from_slice(&0u16.to_le_bytes()); // comment
    out.extend_from_slice(&0u16.to_le_bytes()); // disk number
    out.extend_from_slice(&0u16.to_le_bytes()); // internal attr
    out.extend_from_slice(&0u32.to_le_bytes()); // external attr
    out.extend_from_slice(&0u32.to_le_bytes()); // local header offset
    out.extend_from_slice(name_b);
    let cd_size = out.len() as u32 - cd_offset;
    // End of central directory.
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk
    out.extend_from_slice(&0u16.to_le_bytes()); // cd start disk
    out.extend_from_slice(&1u16.to_le_bytes()); // entries on disk
    out.extend_from_slice(&1u16.to_le_bytes()); // total entries
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    out
}

// ---- INV-B-48: XML escaping / placeholders / roundtrip ---------------------

proptest! {
    #![proptest_config(prop_cfg())]

    /// INV-B-48: `xml_unescape(xml_escape(s)) == s` for every string, and the
    /// escaped form contains no raw `<`, `>` or `"` (only entities/quotes).
    #[test]
    fn prop_inv_b48_xml_escape_roundtrip(
        s in prop::collection::vec(prop_oneof![
            Just('&'), Just('<'), Just('>'), Just('"'), Just('\''), Just('a'), Just(' '), Just('\n'),
            Just('中'), Just('😀'), Just('{'), Just('}'),
            any::<char>().prop_filter("valid XML 1.0 char", |c| {
                matches!(*c, '\t' | '\n' | '\r') || (*c >= '\u{20}' && *c != '\u{FFFE}' && *c != '\u{FFFF}')
            }),
        ], 0..40).prop_map(|v| v.into_iter().collect::<String>()),
    ) {
        let esc = xml_escape(&s);
        prop_assert_eq!(xml_unescape(&esc), s.clone());
        prop_assert!(!esc.contains('<') && !esc.contains('>') && !esc.contains('"'));
    }
}

#[test]
fn inv_b48_docx_roundtrip_escapes_xml_and_preserves_text() {
    let lines = [
        "Tom & Jerry <3 \"quotes\" 'apos'",
        "中文 😀 café",
        "a > b and 5 < 6",
    ];
    let markdown = format!("{}\n{}\n{}", lines[0], lines[1], lines[2]);
    let bytes = docx_bytes_from_markdown_with_title(&markdown, "Title & <Co>").unwrap();
    let report = check_office_bytes(&bytes, OfficeFormat::Docx);
    assert!(report.ok(), "generated docx must pass structural check: {:?}", report.problems);
    assert!(report.rounds >= 3);
    let doc = read_docx_bytes(&bytes).unwrap();
    assert_eq!(doc.paragraphs, lines);
    // `{{placeholder}}` tokens are detected after XML unescaping.
    let with_ph = docx_bytes_from_markdown_with_title("Hello {{name}} and {{ other }}", "t").unwrap();
    let report = check_office_bytes(&with_ph, OfficeFormat::Docx);
    assert!(!report.ok());
    assert_eq!(report.unresolved_placeholders, vec!["{{name}}".to_string(), "{{other}}".to_string()]);
    let doc = read_docx_bytes(&with_ph).unwrap();
    assert_eq!(doc.paragraphs, vec!["Hello {{name}} and {{ other }}"]);
}

#[test]
fn inv_b48_generated_ooxml_has_no_illegal_xml_control_chars() {
    // XML 1.0 forbids most C0 controls even though quick-xml's reader accepts
    // them; a strict consumer (Word/Excel) rejects a document that contains
    // them. The generator must not emit them into any XML part.
    let dirty = "before\u{1}after\u{8}\u{b}\u{c}\u{1f}end";
    let bytes = docx_bytes_from_markdown_with_title(dirty, "t\u{2}itle").unwrap();
    let parts = tea_office::ziputil::read_all_parts(&bytes).unwrap();
    for (name, data) in &parts {
        if name.ends_with(".xml") || name.ends_with(".rels") {
            let text = String::from_utf8_lossy(data);
            let illegal: Vec<char> = text.chars().filter(|c| *c < '\u{20}' && *c != '\t' && *c != '\n' && *c != '\r').collect();
            assert!(illegal.is_empty(), "illegal XML 1.0 control chars in {name}: {:?}", illegal);
        }
    }
    let report = check_office_bytes(&bytes, OfficeFormat::Docx);
    assert!(report.ok(), "{:?}", report.problems);
    // Legal characters survive; the XML-illegal controls are dropped.
    let doc = read_docx_bytes(&bytes).unwrap();
    assert_eq!(doc.paragraphs, vec!["beforeafterend".to_string()]);
}
