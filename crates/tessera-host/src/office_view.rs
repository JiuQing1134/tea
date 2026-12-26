//! Structural office previews for the desktop UI.
//!
//! Uses the native `tessera-office` reader (no LibreOffice / Office runtime).
//! This is a *structural* preview (paragraphs, tables, slides, sheets) plus the
//! same checks `office_check` runs — not a pixel-faithful render.

use crate::fsops;
use serde_json::{json, Value};
use std::path::Path;
use tessera_office::{check_office_bytes, read_docx_bytes, read_pptx_bytes, read_xlsx_bytes, OfficeFormat};

/// Refuse to load absurdly large office files into the previewer.
const MAX_OFFICE_BYTES: u64 = 64 * 1024 * 1024;

fn parse_cell_ref(cell: &str) -> Option<(usize, usize)> {
    let letters: String = cell.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
    let digits: String = cell.chars().skip_while(|c| c.is_ascii_alphabetic()).collect();
    if letters.is_empty() || digits.is_empty() {
        return None;
    }
    let mut col = 0usize;
    for ch in letters.to_ascii_uppercase().chars() {
        col = col * 26 + (ch as usize - 'A' as usize + 1);
    }
    let row: usize = digits.parse().ok()?;
    Some((row, col))
}

/// Build a preview JSON document for `.docx`, `.pptx` or `.xlsx` under `root`.
pub fn preview(root: &Path, rel: &str) -> Result<Value, String> {
    let rel_norm = fsops::normalize_rel(Some(rel));
    if rel_norm.is_empty() {
        return Err("empty path".into());
    }
    let path = fsops::resolve_under(root, &rel_norm)?;
    let format = OfficeFormat::from_path(&path).map_err(|e| e.to_string())?;
    let meta = std::fs::metadata(&path).map_err(|e| format!("{rel_norm}: {e}"))?;
    if meta.len() > MAX_OFFICE_BYTES {
        return Err(format!("office file too large for preview ({} bytes)", meta.len()));
    }
    let bytes = std::fs::read(&path).map_err(|e| format!("read {rel_norm}: {e}"))?;
    let report = check_office_bytes(&bytes, format);
    let check = json!({
        "ok": report.ok(),
        "format": report.format,
        "xml_parts": report.xml_parts,
        "problems": report.problems,
        "unresolved_placeholders": report.unresolved_placeholders,
    });
    let view = match format {
        OfficeFormat::Docx => {
            let doc = read_docx_bytes(&bytes).map_err(|e| e.to_string())?;
            json!({
                "kind": "docx",
                "path": rel_norm,
                "check": check,
                "paragraphs": doc.paragraphs,
                "tables": doc.tables,
            })
        }
        OfficeFormat::Pptx => {
            let deck = read_pptx_bytes(&bytes).map_err(|e| e.to_string())?;
            json!({
                "kind": "pptx",
                "path": rel_norm,
                "check": check,
                "slides": deck.slides,
            })
        }
        OfficeFormat::Xlsx => {
            let book = read_xlsx_bytes(&bytes).map_err(|e| e.to_string())?;
            let mut sheets = Vec::new();
            for (name, cells) in &book.sheets {
                let mut max_row = 0usize;
                let mut max_col = 0usize;
                let mut parsed: Vec<(usize, usize, &String)> = Vec::new();
                for (cell_ref, value) in cells {
                    if let Some((r, c)) = parse_cell_ref(cell_ref) {
                        max_row = max_row.max(r);
                        max_col = max_col.max(c);
                        parsed.push((r, c, value));
                    }
                }
                // Cap the preview grid so a stray far-away cell cannot blow up the UI.
                max_row = max_row.min(200);
                max_col = max_col.min(50);
                let mut grid = vec![vec![String::new(); max_col]; max_row];
                for (r, c, v) in parsed {
                    if r >= 1 && r <= max_row && c >= 1 && c <= max_col {
                        grid[r - 1][c - 1] = v.clone();
                    }
                }
                sheets.push(json!({
                    "name": name,
                    "rows": max_row,
                    "cols": max_col,
                    "cells": grid,
                }));
            }
            json!({
                "kind": "xlsx",
                "path": rel_norm,
                "check": check,
                "sheets": sheets,
            })
        }
    };
    Ok(view)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::path::PathBuf;

    fn temp_root(tag: &str) -> PathBuf {
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "tessera_desktop_office_{tag}_{}_{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn previews_docx_pptx_xlsx_and_rejects_macro_files() {
        let root = temp_root("preview");
        let doc = root.join("a.docx");
        tessera_office::create_docx_markdown(&doc, "# Title\n\nHello [name].\n\n- one\n- two\n").unwrap();
        let v = preview(&root, "a.docx").unwrap();
        assert_eq!(v["kind"], "docx");
        assert!(v["paragraphs"].as_array().unwrap().iter().any(|p| p.as_str().unwrap().contains("Hello")));
        assert_eq!(v["check"]["ok"], true);

        let ppt = root.join("b.pptx");
        tessera_office::create_pptx_outline(&ppt, "# Deck\n- point a\n- point b\n").unwrap();
        let v = preview(&root, "b.pptx").unwrap();
        assert_eq!(v["kind"], "pptx");
        assert_eq!(v["slides"].as_array().unwrap().len(), 1);

        let xls = root.join("c.xlsx");
        tessera_office::create_xlsx_table(&xls, "Sheet1", "| Name | Qty |\n|---|---|\n| Apple | 3 |\n| Pear | 5 |\n").unwrap();
        let v = preview(&root, "c.xlsx").unwrap();
        assert_eq!(v["kind"], "xlsx");
        let cells = &v["sheets"][0]["cells"];
        assert_eq!(cells[0][0], "Name");
        assert_eq!(cells[2][1], "5");

        // Macro-enabled files are refused by the format check.
        std::fs::write(root.join("evil.docm"), b"not really a docm").unwrap();
        let err = preview(&root, "evil.docm").unwrap_err();
        assert!(err.contains("macro"), "{err}");
        let _ = std::fs::remove_dir_all(&root);
    }
}
