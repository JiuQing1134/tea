use crate::ziputil::{self, edit_parts_replace, xml_escape};
use crate::{OfficeError, Result};
use quick_xml::events::Event;
use quick_xml::Reader;
use std::collections::BTreeMap;
use std::path::Path;

/// Basic sheet content: cell ref (e.g. `A1`) -> value string.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct XlsxContent {
    pub sheets: Vec<(String, BTreeMap<String, String>)>,
}

pub fn col_to_letters(mut col: u32) -> String {
    // 1-based column number -> A, B, ..., Z, AA, ...
    let mut out = String::new();
    while col > 0 {
        let rem = (col - 1) % 26;
        out.insert(0, (b'A' + rem as u8) as char);
        col = (col - 1) / 26;
    }
    out
}

pub fn cell_ref(row: u32, col: u32) -> String {
    format!("{}{}", col_to_letters(col), row)
}

#[allow(dead_code)]
fn parse_cell_ref(cell: &str) -> Option<(u32, u32)> {
    let letters: String = cell.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
    let digits: String = cell.chars().skip_while(|c| c.is_ascii_alphabetic()).collect();
    if letters.is_empty() || digits.is_empty() {
        return None;
    }
    let mut col: u32 = 0;
    for ch in letters.to_ascii_uppercase().chars() {
        col = col * 26 + (ch as u32 - 'A' as u32 + 1);
    }
    let row: u32 = digits.parse().ok()?;
    Some((row, col))
}

fn content_types(sheet_count: usize) -> String {
    let mut out = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
<Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
<Default Extension="xml" ContentType="application/xml"/>
<Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>
<Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/>
<Override PartName="/docProps/app.xml" ContentType="application/vnd.openxmlformats-officedocument.extended-properties+xml"/>
"#,
    );
    for i in 1..=sheet_count {
        out.push_str(&format!(
            r#"<Override PartName="/xl/worksheets/sheet{i}.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>"#
        ));
    }
    out.push_str("</Types>");
    out
}

fn root_rels() -> String {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/>
<Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/>
<Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/extended-properties" Target="docProps/app.xml"/>
</Relationships>"#.to_string()
}

fn workbook_xml(names: &[String]) -> String {
    let mut sheets = String::new();
    for (i, name) in names.iter().enumerate() {
        sheets.push_str(&format!(
            r#"<sheet name="{}" sheetId="{}" r:id="rId{}"/>"#,
            xml_escape(name),
            i + 1,
            i + 1
        ));
    }
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets>{sheets}</sheets></workbook>"#
    )
}

fn workbook_rels(count: usize) -> String {
    let mut out = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
"#,
    );
    for i in 1..=count {
        out.push_str(&format!(
            r#"<Relationship Id="rId{i}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet{i}.xml"/>
"#
        ));
    }
    out.push_str("</Relationships>");
    out
}

fn is_number(s: &str) -> bool {
    let t = s.trim();
    !t.is_empty() && t.parse::<f64>().is_ok()
}

fn sheet_xml(rows: &[Vec<String>]) -> String {
    let mut sheet_data = String::new();
    for (ri, row) in rows.iter().enumerate() {
        let row_num = (ri + 1) as u32;
        sheet_data.push_str(&format!(r#"<row r="{row_num}">"#));
        for (ci, value) in row.iter().enumerate() {
            let r = cell_ref(row_num, (ci + 1) as u32);
            if is_number(value) {
                sheet_data.push_str(&format!(r#"<c r="{r}"><v>{}</v></c>"#, value.trim()));
            } else {
                sheet_data.push_str(&format!(
                    r#"<c r="{r}" t="inlineStr"><is><t xml:space="preserve">{}</t></is></c>"#,
                    xml_escape(value)
                ));
            }
        }
        sheet_data.push_str("</row>");
    }
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>{sheet_data}</sheetData></worksheet>"#
    )
}

fn core_xml(title: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>{}</dc:title><dc:creator>Tessera</dc:creator></cp:coreProperties>"#,
        xml_escape(title)
    )
}

fn app_xml() -> String {
    r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties"><Application>Tessera</Application></Properties>"#.to_string()
}

/// Parse Markdown table / CSV-like rows into a matrix of strings.
pub fn parse_table_content(content: &str) -> Vec<Vec<String>> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('|') && line.ends_with('|') && line.matches('|').count() >= 2 {
            let cells: Vec<String> = line
                .trim_matches('|')
                .split('|')
                .map(|c| c.trim().to_string())
                .collect();
            if cells.iter().all(|c| {
                let t = c.trim();
                !t.is_empty() && t.chars().all(|ch| ch == '-' || ch == ':' || ch == ' ') && t.contains('-')
            }) {
                continue;
            }
            rows.push(cells);
        } else {
            rows.push(line.split(',').map(|c| c.trim().to_string()).collect());
        }
    }
    rows
}

pub fn xlsx_bytes_from_rows(sheet_name: &str, rows: &[Vec<String>]) -> Result<Vec<u8>> {
    let name = if sheet_name.trim().is_empty() { "Sheet1" } else { sheet_name.trim() };
    let parts: Vec<(&str, String)> = vec![
        ("[Content_Types].xml", content_types(1)),
        ("_rels/.rels", root_rels()),
        ("docProps/core.xml", core_xml(name)),
        ("docProps/app.xml", app_xml()),
        ("xl/workbook.xml", workbook_xml(&[name.to_string()])),
        ("xl/_rels/workbook.xml.rels", workbook_rels(1)),
        ("xl/worksheets/sheet1.xml", sheet_xml(rows)),
    ];
    ziputil::write_new_zip(parts)
}

/// Create an XLSX from a Markdown table or comma-separated rows.
pub fn create_xlsx_table(path: &Path, sheet_name: &str, content: &str) -> Result<usize> {
    let rows = parse_table_content(content);
    let bytes = xlsx_bytes_from_rows(sheet_name, &rows)?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, bytes)?;
    Ok(rows.len())
}

fn parse_sheet_xml(xml: &str) -> Result<BTreeMap<String, String>> {
    let mut reader = Reader::from_str(xml);
    let mut cells: BTreeMap<String, String> = BTreeMap::new();
    let mut cur_ref = String::new();
    let mut cell_type = String::new();
    let mut in_value = false;
    let mut in_text = false;
    let mut buf = String::new();
    loop {
        let ev = reader.read_event().map_err(|e| OfficeError::Xml(e.to_string()))?;
        match ev {
            Event::Eof => break,
            Event::Start(e) => match e.name().as_ref() {
                b"c" => {
                    cur_ref.clear();
                    cell_type.clear();
                    buf.clear();
                    for attr in e.attributes().flatten() {
                        let key = attr.key.as_ref();
                        let val = attr
                            .normalized_value(quick_xml::XmlVersion::Implicit1_0)
                            .map(|v| v.to_string())
                            .unwrap_or_default();
                        if key == b"r" {
                            cur_ref = val;
                        } else if key == b"t" {
                            cell_type = val;
                        }
                    }
                }
                b"v" => in_value = true,
                b"t" => in_text = true,
                _ => {}
            },
            Event::Empty(e) => {
                if e.name().as_ref() == b"c" {
                    // empty cell: ignore
                }
            }
            Event::End(e) => match e.name().as_ref() {
                b"v" => in_value = false,
                b"t" => in_text = false,
                b"c" => {
                    if !cur_ref.is_empty() {
                        let value = buf.trim().to_string();
                        if !value.is_empty() {
                            cells.insert(cur_ref.clone(), value);
                        }
                    }
                    cur_ref.clear();
                    buf.clear();
                }
                _ => {}
            },
            Event::Text(e) if in_value || in_text => {
                let s = e.decode().map_err(|e| OfficeError::Xml(e.to_string()))?;
                buf.push_str(&ziputil::xml_unescape(&s));
            }
            Event::GeneralRef(e) if in_value || in_text => {
                let s = e.decode().map_err(|e| OfficeError::Xml(e.to_string()))?;
                buf.push_str(&ziputil::resolve_entity(&s));
            }
            _ => {
                let _ = &cell_type;
            }
        }
    }
    Ok(cells)
}

fn parse_sheet_names(workbook_xml: &str) -> Vec<String> {
    let mut reader = Reader::from_str(workbook_xml);
    let mut names = Vec::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) | Ok(Event::Empty(e)) => {
                if e.name().as_ref() == b"sheet" {
                    for attr in e.attributes().flatten() {
                        if attr.key.as_ref() == b"name" {
                            if let Ok(v) = attr.normalized_value(quick_xml::XmlVersion::Implicit1_0) {
                                names.push(v.to_string());
                            }
                        }
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    names
}

fn sheet_index(name: &str) -> Option<usize> {
    let base = name.strip_prefix("xl/worksheets/sheet")?.strip_suffix(".xml")?;
    base.parse::<usize>().ok()
}

pub fn read_xlsx_bytes(bytes: &[u8]) -> Result<XlsxContent> {
    let mut archive = ziputil::open_zip(bytes)?;
    let names: Vec<String> = archive.file_names().map(str::to_string).collect();
    let sheet_names = ziputil::read_part(&mut archive, "xl/workbook.xml")?
        .map(|x| parse_sheet_names(&x))
        .unwrap_or_default();
    let mut sheets: Vec<(usize, String)> = names
        .iter()
        .filter_map(|n| sheet_index(n).map(|idx| (idx, n.clone())))
        .collect();
    sheets.sort_by_key(|(idx, _)| *idx);
    let mut out = Vec::new();
    for (pos, (_, name)) in sheets.into_iter().enumerate() {
        let xml = ziputil::read_required(&mut archive, &name)?;
        let cells = parse_sheet_xml(&xml)?;
        let title = sheet_names
            .get(pos)
            .cloned()
            .unwrap_or_else(|| format!("Sheet{}", pos + 1));
        out.push((title, cells));
    }
    Ok(XlsxContent { sheets: out })
}

pub fn read_xlsx(path: &Path) -> Result<XlsxContent> {
    let bytes = std::fs::read(path)?;
    read_xlsx_bytes(&bytes)
}

/// Replace text across worksheet and shared-string parts.
pub fn edit_xlsx_bytes(bytes: &[u8], replacements: &[(String, String)]) -> Result<(Vec<u8>, usize)> {
    edit_parts_replace(bytes, &[], replacements, |name| {
        (name.starts_with("xl/worksheets/") && name.ends_with(".xml"))
            || name == "xl/sharedStrings.xml"
            || name == "docProps/core.xml"
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_roundtrip_and_edit() {
        let content = "| Item | Qty | Price |\n|---|---|---|\n| Apple | 3 | 1.5 |\n| Pear | 2 | 2 |\n";
        let rows = parse_table_content(content);
        assert_eq!(rows.len(), 3);
        let bytes = xlsx_bytes_from_rows("Sales", &rows).unwrap();
        let book = read_xlsx_bytes(&bytes).unwrap();
        assert_eq!(book.sheets.len(), 1);
        assert_eq!(book.sheets[0].0, "Sales");
        let cells = &book.sheets[0].1;
        assert_eq!(cells.get("A1").map(String::as_str), Some("Item"));
        assert_eq!(cells.get("B2").map(String::as_str), Some("3"));
        assert_eq!(cells.get("C3").map(String::as_str), Some("2"));
        assert_eq!(cell_ref(2, 3), "C2");
        assert_eq!(parse_cell_ref("AA10"), Some((10, 27)));

        let (edited, changes) = edit_xlsx_bytes(&bytes, &[("Apple".into(), "Orange".into())]).unwrap();
        assert_eq!(changes, 1);
        let after = read_xlsx_bytes(&edited).unwrap();
        assert_eq!(after.sheets[0].1.get("A2").map(String::as_str), Some("Orange"));
        assert_eq!(after.sheets[0].1.get("A3").map(String::as_str), Some("Pear"));
    }

    #[test]
    fn csv_rows_parse() {
        let rows = parse_table_content("a,b\n1,2\n");
        assert_eq!(rows, vec![vec!["a", "b"], vec!["1", "2"]]);
    }
}
