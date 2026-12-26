//! Native OOXML office document support (Phase 3 / plan §6.2).
//!
//! Formats: DOCX (Word), PPTX (PowerPoint), XLSX (Excel). Pure Rust over
//! ZIP + XML; macro-enabled files are rejected; ZIP size/entry/traversal
//! limits are enforced before reading. Unknown parts are preserved on edit.

pub mod docx;
pub mod pptx;
pub mod xlsx;
pub mod ziputil;

use std::fmt;
use std::path::Path;

pub use docx::{
    create_docx_markdown, docx_bytes_from_markdown, docx_bytes_from_markdown_with_title,
    read_docx, read_docx_bytes, DocxContent,
};
pub use pptx::{
    create_pptx_outline, parse_outline, pptx_bytes_from_outline, read_pptx, read_pptx_bytes,
    PptxContent,
};
pub use xlsx::{create_xlsx_table, parse_table_content, read_xlsx, read_xlsx_bytes, XlsxContent};

#[derive(Debug)]
pub enum OfficeError {
    Io(std::io::Error),
    Zip(String),
    Xml(String),
    Format(String),
    Security(String),
    NotFound(String),
}

impl fmt::Display for OfficeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OfficeError::Io(e) => write!(f, "io error: {e}"),
            OfficeError::Zip(e) => write!(f, "zip error: {e}"),
            OfficeError::Xml(e) => write!(f, "xml error: {e}"),
            OfficeError::Format(e) => write!(f, "format error: {e}"),
            OfficeError::Security(e) => write!(f, "security error: {e}"),
            OfficeError::NotFound(e) => write!(f, "not found: {e}"),
        }
    }
}

impl std::error::Error for OfficeError {}

impl From<std::io::Error> for OfficeError {
    fn from(e: std::io::Error) -> Self {
        OfficeError::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, OfficeError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfficeFormat {
    Docx,
    Pptx,
    Xlsx,
}

impl OfficeFormat {
    pub fn from_path(path: &Path) -> Result<Self> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match ext.as_str() {
            "docx" => Ok(OfficeFormat::Docx),
            "pptx" => Ok(OfficeFormat::Pptx),
            "xlsx" => Ok(OfficeFormat::Xlsx),
            "docm" | "pptm" | "xlsm" => Err(OfficeError::Security(format!(
                "macro-enabled file `.{}` is rejected; use the macro-free OOXML format",
                ext
            ))),
            other => Err(OfficeError::Format(format!(
                "unsupported office extension `{other}` (supported: docx, pptx, xlsx)"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            OfficeFormat::Docx => "docx",
            OfficeFormat::Pptx => "pptx",
            OfficeFormat::Xlsx => "xlsx",
        }
    }
}

/// Structural check summary returned by `check_office`.
#[derive(Debug, Clone)]
pub struct CheckReport {
    pub format: String,
    pub rounds: usize,
    pub xml_parts: usize,
    pub unresolved_placeholders: Vec<String>,
    pub problems: Vec<String>,
}

impl CheckReport {
    pub fn ok(&self) -> bool {
        self.problems.is_empty()
    }
}

fn collect_placeholders(text: &str, out: &mut Vec<String>) {
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        let after = &rest[start + 2..];
        if let Some(end) = after.find("}}") {
            let name = after[..end].trim();
            if !name.is_empty() && name.len() <= 80 && !name.contains('\n') {
                let token = format!("{{{{{name}}}}}");
                if !out.contains(&token) {
                    out.push(token);
                }
            }
            rest = &after[end + 2..];
        } else {
            break;
        }
    }
}

/// Full structural validation: zip safety, XML well-formedness, required parts,
/// unresolved `{{placeholder}}` tokens.
pub fn check_office_bytes(bytes: &[u8], format: OfficeFormat) -> CheckReport {
    let mut report = CheckReport {
        format: format.as_str().to_string(),
        rounds: 0,
        xml_parts: 0,
        unresolved_placeholders: Vec::new(),
        problems: Vec::new(),
    };
    let mut archive = match ziputil::open_zip(bytes) {
        Ok(a) => a,
        Err(e) => {
            report.problems.push(e.to_string());
            return report;
        }
    };
    let names: Vec<String> = archive.file_names().map(str::to_string).collect();
    for name in &names {
        if name.ends_with(".xml") || name.ends_with(".rels") {
            match ziputil::read_part(&mut archive, name) {
                Ok(Some(text)) => {
                    report.xml_parts += 1;
                    if let Err(e) = ziputil::validate_xml(&text) {
                        report.problems.push(format!("{name}: {e}"));
                    }
                    // Scan text content for unresolved placeholders (cheap
                    // XML-entity decode of the raw part is sufficient for our tokens).
                    let decoded = ziputil::xml_unescape(&text);
                    collect_placeholders(&decoded, &mut report.unresolved_placeholders);
                }
                Ok(None) => {}
                Err(e) => report.problems.push(format!("{name}: {e}")),
            }
        }
    }
    let required: &[&str] = match format {
        OfficeFormat::Docx => &["word/document.xml"],
        OfficeFormat::Pptx => &["ppt/presentation.xml"],
        OfficeFormat::Xlsx => &["xl/workbook.xml"],
    };
    for r in required {
        if !names.iter().any(|n| n == r) {
            report.problems.push(format!("missing required part {r}"));
        }
    }
    match format {
        OfficeFormat::Docx => {
            if let Ok(Some(doc)) = ziputil::read_part(&mut archive, "word/document.xml") {
                report.rounds = doc.matches("<w:p>").count() + doc.matches("<w:p ").count();
            }
        }
        OfficeFormat::Pptx => {
            report.rounds = names
                .iter()
                .filter(|n| n.starts_with("ppt/slides/slide") && n.ends_with(".xml") && !n.contains("_rels"))
                .count();
        }
        OfficeFormat::Xlsx => {
            report.rounds = names
                .iter()
                .filter(|n| n.starts_with("xl/worksheets/sheet") && n.ends_with(".xml"))
                .count();
        }
    }
    if !report.unresolved_placeholders.is_empty() {
        report.problems.push(format!(
            "unresolved placeholders: {}",
            report.unresolved_placeholders.join(", ")
        ));
    }
    report
}

pub fn check_office(path: &Path) -> Result<CheckReport> {
    let format = OfficeFormat::from_path(path)?;
    let bytes = std::fs::read(path)?;
    Ok(check_office_bytes(&bytes, format))
}
