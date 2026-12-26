use crate::ziputil::{self, edit_parts_replace, xml_escape};
use crate::{OfficeError, Result};
use quick_xml::events::Event;
use quick_xml::Reader;
use std::path::Path;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocxContent {
    pub paragraphs: Vec<String>,
    pub tables: Vec<Vec<Vec<String>>>,
}

fn content_types() -> String {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
<Default Extension="xml" ContentType="application/xml"/>
<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
<Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>
<Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/>
<Override PartName="/docProps/app.xml" ContentType="application/vnd.openxmlformats-officedocument.extended-properties+xml"/>
</Types>"#.to_string()
}

fn root_rels() -> String {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/>
<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/extended-properties" Target="docProps/app.xml"/>
</Relationships>"#.to_string()
}

fn document_rels() -> String {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
</Relationships>"#.to_string()
}

fn styles_xml() -> String {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>
<w:style w:type="paragraph" w:styleId="Title"><w:name w:val="Title"/><w:basedOn w:val="Normal"/><w:rPr><w:b/><w:sz w:val="48"/></w:rPr></w:style>
<w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:basedOn w:val="Normal"/><w:rPr><w:b/><w:sz w:val="36"/></w:rPr></w:style>
<w:style w:type="paragraph" w:styleId="Heading2"><w:name w:val="heading 2"/><w:basedOn w:val="Normal"/><w:rPr><w:b/><w:sz w:val="30"/></w:rPr></w:style>
<w:style w:type="paragraph" w:styleId="Heading3"><w:name w:val="heading 3"/><w:basedOn w:val="Normal"/><w:rPr><w:b/><w:sz w:val="26"/></w:rPr></w:style>
<w:style w:type="paragraph" w:styleId="ListParagraph"><w:name w:val="List Paragraph"/><w:basedOn w:val="Normal"/></w:style>
<w:style w:type="paragraph" w:styleId="Code"><w:name w:val="Code"/><w:basedOn w:val="Normal"/><w:rPr><w:rFonts w:ascii="Consolas" w:hAnsi="Consolas"/><w:sz w:val="20"/></w:rPr></w:style>
<w:style w:type="table" w:styleId="TableGrid"><w:name w:val="Table Grid"/><w:tblPr><w:tblBorders><w:top w:val="single" w:sz="4" w:space="0" w:color="auto"/><w:left w:val="single" w:sz="4" w:space="0" w:color="auto"/><w:bottom w:val="single" w:sz="4" w:space="0" w:color="auto"/><w:right w:val="single" w:sz="4" w:space="0" w:color="auto"/><w:insideH w:val="single" w:sz="4" w:space="0" w:color="auto"/><w:insideV w:val="single" w:sz="4" w:space="0" w:color="auto"/></w:tblBorders></w:tblPr></w:style>
</w:styles>"#.to_string()
}

fn core_xml(title: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/">
<dc:title>{}</dc:title><dc:creator>Tessera</dc:creator>
</cp:coreProperties>"#,
        xml_escape(title)
    )
}

fn app_xml() -> String {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties">
<Application>Tessera</Application>
</Properties>"#.to_string()
}

fn para_xml(style: &str, text: &str, preserve_space: bool) -> String {
    let ppr = if style == "Normal" || style.is_empty() {
        String::new()
    } else {
        format!(r#"<w:pPr><w:pStyle w:val="{}"/></w:pPr>"#, xml_escape(style))
    };
    let space = if preserve_space { r#" xml:space="preserve""# } else { "" };
    format!(
        r#"<w:p>{}<w:r><w:t{}>{}</w:t></w:r></w:p>"#,
        ppr,
        space,
        xml_escape(text)
    )
}

fn cell_xml(text: &str) -> String {
    format!(
        r#"<w:tc><w:tcPr><w:tcW w:w="0" w:type="auto"/></w:tcPr>{}</w:tc>"#,
        para_xml("Normal", text, true)
    )
}

fn table_xml(rows: &[Vec<String>]) -> String {
    let cols = rows.iter().map(|r| r.len()).max().unwrap_or(1).max(1);
    let mut out = String::from(
        r#"<w:tbl><w:tblPr><w:tblStyle w:val="TableGrid"/><w:tblW w:w="0" w:type="auto"/></w:tblPr><w:tblGrid>"#,
    );
    for _ in 0..cols {
        out.push_str(r#"<w:gridCol w:w="2400"/>"#);
    }
    out.push_str("</w:tblGrid>");
    for row in rows {
        out.push_str("<w:tr>");
        for i in 0..cols {
            out.push_str(&cell_xml(row.get(i).map(String::as_str).unwrap_or("")));
        }
        out.push_str("</w:tr>");
    }
    out.push_str("</w:tbl>");
    out
}

fn is_table_separator(cells: &[String]) -> bool {
    !cells.is_empty()
        && cells.iter().all(|c| {
            let t = c.trim();
            !t.is_empty() && t.chars().all(|ch| ch == '-' || ch == ':' || ch == ' ') && t.contains('-')
        })
}

fn split_table_row(line: &str) -> Vec<String> {
    let t = line.trim().trim_matches('|');
    t.split('|').map(|c| c.trim().to_string()).collect()
}

/// Parse Markdown-ish text into DOCX body XML and approximate paragraph count.
fn markdown_to_body(markdown: &str) -> (String, usize) {
    let lines: Vec<&str> = markdown.lines().collect();
    let mut body = String::new();
    let mut blocks = 0usize;
    let mut i = 0usize;
    let mut in_code = false;
    let mut code_buf: Vec<&str> = Vec::new();
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") {
            if in_code {
                for c in &code_buf {
                    body.push_str(&para_xml("Code", c, true));
                    blocks += 1;
                }
                code_buf.clear();
                in_code = false;
            } else {
                in_code = true;
            }
            i += 1;
            continue;
        }
        if in_code {
            code_buf.push(line);
            i += 1;
            continue;
        }
        let t = line.trim();
        if t.is_empty() {
            i += 1;
            continue;
        }
        // Markdown table: consecutive pipe rows.
        if t.starts_with('|') && t.ends_with('|') && t.matches('|').count() >= 2 {
            let mut rows: Vec<Vec<String>> = Vec::new();
            while i < lines.len() {
                let row_line = lines[i].trim();
                if !(row_line.starts_with('|') && row_line.ends_with('|') && row_line.matches('|').count() >= 2) {
                    break;
                }
                let cells = split_table_row(row_line);
                if !is_table_separator(&cells) {
                    rows.push(cells);
                }
                i += 1;
            }
            if !rows.is_empty() {
                body.push_str(&table_xml(&rows));
                blocks += 1;
            }
            continue;
        }
        let (style, text): (&str, String) = if let Some(rest) = t.strip_prefix("#### ") {
            ("Heading3", rest.to_string())
        } else if let Some(rest) = t.strip_prefix("### ") {
            ("Heading2", rest.to_string())
        } else if let Some(rest) = t.strip_prefix("## ") {
            ("Heading1", rest.to_string())
        } else if let Some(rest) = t.strip_prefix("# ") {
            ("Title", rest.to_string())
        } else if let Some(rest) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) {
            ("ListParagraph", format!("• {}", rest))
        } else {
            ("Normal", t.to_string())
        };
        body.push_str(&para_xml(style, &text, true));
        blocks += 1;
        i += 1;
    }
    if in_code && !code_buf.is_empty() {
        for c in &code_buf {
            body.push_str(&para_xml("Code", c, true));
            blocks += 1;
        }
    }
    (body, blocks)
}

pub fn docx_bytes_from_markdown_with_title(markdown: &str, title: &str) -> Result<Vec<u8>> {
    let (body, _) = markdown_to_body(markdown);
    let document = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{}<w:sectPr><w:pgSz w:w="11906" w:h="16838"/></w:sectPr></w:body></w:document>"#,
        body
    );
    let bytes = ziputil::write_new_zip(vec![
        ("[Content_Types].xml", content_types()),
        ("_rels/.rels", root_rels()),
        ("word/_rels/document.xml.rels", document_rels()),
        ("word/document.xml", document),
        ("word/styles.xml", styles_xml()),
        ("docProps/core.xml", core_xml(title)),
        ("docProps/app.xml", app_xml()),
    ])?;
    Ok(bytes)
}

pub fn docx_bytes_from_markdown(markdown: &str) -> Result<Vec<u8>> {
    let title = markdown
        .lines()
        .find_map(|l| l.trim().strip_prefix("# ").map(str::to_string))
        .unwrap_or_else(|| "Document".to_string());
    docx_bytes_from_markdown_with_title(markdown, &title)
}

/// Create a DOCX from Markdown-ish text. Returns number of blocks written.
pub fn create_docx_markdown(path: &Path, markdown: &str) -> Result<usize> {
    let (_, blocks) = markdown_to_body(markdown);
    let bytes = docx_bytes_from_markdown(markdown)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, bytes)?;
    Ok(blocks)
}

/// Parse `word/document.xml` into paragraphs and tables.
fn parse_document_xml(xml: &str) -> Result<DocxContent> {
    let mut reader = Reader::from_str(xml);
    let mut paragraphs: Vec<String> = Vec::new();
    let mut tables: Vec<Vec<Vec<String>>> = Vec::new();
    let mut in_para = false;
    let mut para_buf = String::new();
    let mut in_text = false;
    let mut in_tbl = false;
    let mut in_cell = false;
    let mut cell_buf = String::new();
    let mut cur_row: Vec<String> = Vec::new();
    let mut pending_rows: Vec<Vec<String>> = Vec::new();

    loop {
        let ev = reader.read_event().map_err(|e| OfficeError::Xml(e.to_string()))?;
        match ev {
            Event::Eof => break,
            Event::Start(e) => {
                let name = e.name();
                let q = name.as_ref();
                match q {
                    b"w:p" => {
                        in_para = true;
                        para_buf.clear();
                    }
                    b"w:t" => in_text = true,
                    b"w:tbl" => {
                        in_tbl = true;
                        pending_rows.clear();
                    }
                    b"w:tr" => cur_row.clear(),
                    b"w:tc" => {
                        in_cell = true;
                        cell_buf.clear();
                    }
                    _ => {}
                }
            }
            Event::Empty(e) => {
                let name = e.name();
                match name.as_ref() {
                    b"w:tab" if in_para => {
                        if in_cell {
                            cell_buf.push('\t');
                        } else {
                            para_buf.push('\t');
                        }
                    }
                    b"w:br" if in_para => {
                        if in_cell {
                            cell_buf.push('\n');
                        } else {
                            para_buf.push('\n');
                        }
                    }
                    _ => {}
                }
            }
            Event::End(e) => {
                let name = e.name();
                let q = name.as_ref();
                match q {
                    b"w:t" => in_text = false,
                    b"w:p" => {
                        in_para = false;
                        let text = para_buf.trim().to_string();
                        if in_cell {
                            if !text.is_empty() {
                                if !cell_buf.trim().is_empty() {
                                    cell_buf.push(' ');
                                }
                                cell_buf.push_str(&text);
                            }
                        } else if !text.is_empty() {
                            paragraphs.push(text);
                        }
                        para_buf.clear();
                    }
                    b"w:tc" => {
                        cur_row.push(cell_buf.trim().to_string());
                        cell_buf.clear();
                        in_cell = false;
                    }
                    b"w:tr" => {
                        if !cur_row.is_empty() {
                            pending_rows.push(std::mem::take(&mut cur_row));
                        }
                    }
                    b"w:tbl" => {
                        if !pending_rows.is_empty() {
                            tables.push(std::mem::take(&mut pending_rows));
                        }
                        in_tbl = false;
                    }
                    _ => {}
                }
            }
            Event::Text(e) if in_text && in_para => {
                let s = e
                    .decode()
                    .map_err(|e| OfficeError::Xml(e.to_string()))?;
                let text = ziputil::xml_unescape(&s);
                if in_cell {
                    cell_buf.push_str(&text);
                } else {
                    para_buf.push_str(&text);
                }
            }
            Event::GeneralRef(e) if in_text && in_para => {
                let s = e.decode().map_err(|e| OfficeError::Xml(e.to_string()))?;
                let text = ziputil::resolve_entity(&s);
                if in_cell {
                    cell_buf.push_str(&text);
                } else {
                    para_buf.push_str(&text);
                }
            }
            Event::CData(e) if in_text && in_para => {
                let s = e.decode().map_err(|e| OfficeError::Xml(e.to_string()))?;
                if in_cell {
                    cell_buf.push_str(&s);
                } else {
                    para_buf.push_str(&s);
                }
            }
            _ => {
                let _ = in_tbl;
            }
        }
    }
    Ok(DocxContent { paragraphs, tables })
}

pub fn read_docx_bytes(bytes: &[u8]) -> Result<DocxContent> {
    let mut archive = ziputil::open_zip(bytes)?;
    let xml = ziputil::read_required(&mut archive, "word/document.xml")?;
    parse_document_xml(&xml)
}

pub fn read_docx(path: &Path) -> Result<DocxContent> {
    let bytes = std::fs::read(path)?;
    read_docx_bytes(&bytes)
}

/// Replace text/placeholders across document.xml and header/footer/footnote parts.
pub fn edit_docx_bytes(bytes: &[u8], replacements: &[(String, String)]) -> Result<(Vec<u8>, usize)> {
    edit_parts_replace(
        bytes,
        &["word/document.xml"],
        replacements,
        |name| {
            name == "docProps/core.xml"
                || (name.starts_with("word/")
                    && name.ends_with(".xml")
                    && (name.contains("header")
                        || name.contains("footer")
                        || name.contains("footnotes")
                        || name.contains("endnotes")))
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_roundtrip_paragraphs_tables_and_placeholders() {
        let md = "# Project Report\n\nIntro paragraph with {{client}} & <tag>.\n\n## Details\n\n- first item\n- second item\n\n| Name | Value |\n|---|---|\n| Alpha | 10 |\n| Beta | 20 |\n\n```rust\nfn main() {}\n```\n";
        let bytes = docx_bytes_from_markdown(md).unwrap();
        let content = read_docx_bytes(&bytes).unwrap();
        assert!(content.paragraphs.iter().any(|p| p == "Project Report"));
        assert!(content
            .paragraphs
            .iter()
            .any(|p| p.contains("{{client}}") && p.contains("& <tag>")));
        assert!(content.paragraphs.iter().any(|p| p == "• first item"));
        assert!(content.paragraphs.iter().any(|p| p == "fn main() {}"));
        assert_eq!(content.tables.len(), 1);
        assert_eq!(content.tables[0].len(), 3);
        assert_eq!(content.tables[0][0], vec!["Name", "Value"]);
        assert_eq!(content.tables[0][2], vec!["Beta", "20"]);

        // Placeholder replacement preserves unknown XML parts and updates text.
        let (edited, changes) = edit_docx_bytes(
            &bytes,
            &[("{{client}}".into(), "Acme".into()), ("<tag>".into(), "tag".into())],
        )
        .unwrap();
        assert_eq!(changes, 2);
        let after = read_docx_bytes(&edited).unwrap();
        assert!(after.paragraphs.iter().any(|p| p.contains("Acme") && p.contains("& tag")));
        assert!(!after.paragraphs.iter().any(|p| p.contains("{{client}}")));
    }

    #[test]
    fn xml_escape_roundtrip() {
        let s = r#"a < b & "c" 'd'"#;
        let esc = xml_escape(s);
        assert_eq!(ziputil::xml_unescape(&esc), s);
    }
}
