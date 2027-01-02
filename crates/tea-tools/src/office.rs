use crate::tool::*;
use async_trait::async_trait;
use serde_json::json;
use tea_office as oo;
use tea_protocol::{PreImage, ToolCall, ToolResult, ToolSpec, ToolStatus};

fn render_docx(path: &str, c: &oo::DocxContent) -> String {
    let mut out = format!("[docx] {path}\nparagraphs={} tables={}\n", c.paragraphs.len(), c.tables.len());
    out.push_str("--- paragraphs ---\n");
    for (i, p) in c.paragraphs.iter().enumerate() {
        out.push_str(&format!("{}. {p}\n", i + 1));
    }
    for (ti, table) in c.tables.iter().enumerate() {
        out.push_str(&format!("--- table {} ---\n", ti + 1));
        for row in table {
            out.push_str(&format!("| {} |\n", row.join(" | ")));
        }
    }
    out
}

fn render_pptx(path: &str, c: &oo::PptxContent) -> String {
    let mut out = format!("[pptx] {path}\nslides={}\n", c.slides.len());
    for (i, slide) in c.slides.iter().enumerate() {
        out.push_str(&format!("--- slide {} ---\n", i + 1));
        for p in slide {
            out.push_str(&format!("{p}\n"));
        }
    }
    out
}

fn render_xlsx(path: &str, c: &oo::XlsxContent) -> String {
    let mut out = format!("[xlsx] {path}\nsheets={}\n", c.sheets.len());
    for (name, cells) in &c.sheets {
        out.push_str(&format!("--- sheet {name} ({}) ---\n", cells.len()));
        for (r, v) in cells {
            out.push_str(&format!("{r}={v}\n"));
        }
    }
    out
}

fn render_check(path: &str, r: &oo::CheckReport) -> String {
    let mut out = format!(
        "[office_check] {path} format={} {}\nxml_parts={} rounds={} unresolved_placeholders={}\n",
        r.format,
        if r.ok() { "OK" } else { "FAILED" },
        r.xml_parts,
        r.rounds,
        r.unresolved_placeholders.len()
    );
    if !r.unresolved_placeholders.is_empty() {
        out.push_str(&format!("placeholders: {}\n", r.unresolved_placeholders.join(", ")));
    }
    for p in &r.problems {
        out.push_str(&format!("problem: {p}\n"));
    }
    out
}

fn truncate_preview(mut s: String, max: usize) -> String {
    if s.chars().count() > max {
        s = s.chars().take(max).collect::<String>();
        s.push_str("\n...[truncated]");
    }
    s
}

pub struct OfficeReadTool;

#[async_trait]
impl Tool for OfficeReadTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "office_read".into(),
            description: "Read an Office document (.docx, .pptx, .xlsx) and return its structure: docx paragraphs/tables, pptx slides, xlsx sheets/cells. Call this before editing an existing office file.".into(),
            schema: schema_object(
                json!({"path": {"type": "string", "description": "path to .docx/.pptx/.xlsx"}}),
                &["path"],
            ),
            read_only: true,
            parallel_safe: true,
            irreversible: false,
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let Some(path_str) = arg_str(&call.arguments, "path") else {
            return missing_arg_error(&call.id, "office_read", "path");
        };
        let path = ctx.resolve(&path_str);
        let format = match oo::OfficeFormat::from_path(&path) {
            Ok(f) => f,
            Err(e) => return ToolResult::error(&call.id, e.to_string()),
        };
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => return ToolResult::error(&call.id, format!("read failed: {path_str}: {e}")),
        };
        let preview = match format {
            oo::OfficeFormat::Docx => match oo::read_docx_bytes(&bytes) {
                Ok(c) => render_docx(&path_str, &c),
                Err(e) => return ToolResult::error(&call.id, e.to_string()),
            },
            oo::OfficeFormat::Pptx => match oo::read_pptx_bytes(&bytes) {
                Ok(c) => render_pptx(&path_str, &c),
                Err(e) => return ToolResult::error(&call.id, e.to_string()),
            },
            oo::OfficeFormat::Xlsx => match oo::read_xlsx_bytes(&bytes) {
                Ok(c) => render_xlsx(&path_str, &c),
                Err(e) => return ToolResult::error(&call.id, e.to_string()),
            },
        };
        let fp = FileFingerprint::from_bytes(&path, &bytes);
        if let Ok(mut ledger) = ctx.ledger.lock() {
            ledger.record_read(&path, fp, true, None);
        }
        ToolResult::ok(&call.id, truncate_preview(preview, 120_000))
    }
}

pub struct OfficeCreateTool;

#[async_trait]
impl Tool for OfficeCreateTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "office_create".into(),
            description: "Create an Office file from structured content. .docx: Markdown-like text (#/##/### headings, - bullets, | tables |, ``` code blocks). .pptx: outline where '# Slide title' starts a slide and '- bullet' lines are bullets. .xlsx: Markdown table or comma-separated rows (optional sheet_name).".into(),
            schema: schema_object(
                json!({
                    "path": {"type": "string", "description": "output path ending in .docx/.pptx/.xlsx"},
                    "content": {"type": "string", "description": "markdown / outline / table text"},
                    "title": {"type": "string", "description": "optional document title"},
                    "sheet_name": {"type": "string", "description": "optional xlsx sheet name (default Sheet1)"}
                }),
                &["path", "content"],
            ),
            read_only: false,
            parallel_safe: false,
            irreversible: true,
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let call = call.clone();
        let ctx = ctx.clone();
        let call_id = call.id.clone();
        match tokio::task::spawn_blocking(move || OfficeCreateTool.run_blocking(&call, &ctx)).await {
            Ok(result) => result,
            Err(error) => ToolResult::error(&call_id, format!("office_create task failed: {error}")),
        }
    }
}

impl OfficeCreateTool {
    /// Synchronous critical section (workspace file lock, read, ledger check,
    /// write and ledger update) run on a blocking thread so lock waits and
    /// file IO never stall a Tokio worker.
    fn run_blocking(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let Some(path_str) = arg_str(&call.arguments, "path") else {
            return missing_arg_error(&call.id, "office_create", "path");
        };
        let Some(content) = arg_str(&call.arguments, "content") else {
            return missing_arg_error(&call.id, "office_create", "content");
        };
        let path = ctx.resolve(&path_str);
        if let Err(e) = ctx.reject_unsafe_write_path(&path) {
            return ToolResult::error(&call.id, e);
        }
        let format = match oo::OfficeFormat::from_path(&path) {
            Ok(f) => f,
            Err(e) => return ToolResult::error(&call.id, e.to_string()),
        };
        // Cross-process workspace lock: held from before reading the existing
        // file until after the write and ledger update.
        let _lock = match ctx.lock_for_change(std::slice::from_ref(&path), "office_create", &call.id) {
            Ok(lock) => lock,
            Err(e) => return ToolResult::error(&call.id, e),
        };
        let existing = match std::fs::read(&path) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return ToolResult::error(&call.id, format!("cannot read {path_str}: {e}")),
        };
        let current_fp = FileFingerprint::from_bytes(&path, existing.as_deref().unwrap_or_default());
        let pre_image = match existing.as_deref().map(|b| ctx.save_pre_image(b, &path)).transpose() {
            Ok(handle) => handle,
            Err(e) => return ToolResult::error(&call.id, format!("cannot save original {path_str}: {e}")),
        };
        {
            let mut ledger = match ctx.ledger.lock() {
                Ok(l) => l,
                Err(_) => return ToolResult::error(&call.id, "internal ledger error"),
            };
            let decision = ledger.decide_write(&path, &current_fp, &call.id);
            if !decision.is_ok() {
                return ToolResult::error(&call.id, decision.message(&path_str, "office_create"));
            }
            if let Err(d) = ledger.claim(&path, &call.id) {
                return ToolResult::error(&call.id, d.message(&path_str, "office_create"));
            }
        }
        let generated: Result<(Vec<u8>, String), String> = match format {
            oo::OfficeFormat::Docx => {
                let title = arg_str(&call.arguments, "title").unwrap_or_else(|| "Document".to_string());
                oo::docx_bytes_from_markdown_with_title(&content, &title).map_err(|e| e.to_string()).map(|b| {
                    let summary = format!("created docx {path_str} ({} bytes)", b.len());
                    (b, summary)
                })
            }
            oo::OfficeFormat::Pptx => oo::pptx_bytes_from_outline(&content).map_err(|e| e.to_string()).map(|b| {
                let n = oo::parse_outline(&content).len();
                let summary = format!("created pptx {path_str} ({n} slides, {} bytes)", b.len());
                (b, summary)
            }),
            oo::OfficeFormat::Xlsx => {
                let sheet = arg_str(&call.arguments, "sheet_name").unwrap_or_else(|| "Sheet1".into());
                let rows = oo::xlsx::parse_table_content(&content);
                oo::xlsx::xlsx_bytes_from_rows(&sheet, &rows).map_err(|e| e.to_string()).map(|b| {
                    let summary = format!("created xlsx {path_str} ({} rows, {} bytes)", rows.len(), b.len());
                    (b, summary)
                })
            }
        };
        let (bytes, mut summary) = match generated {
            Ok(v) => v,
            Err(e) => {
                if let Ok(mut ledger) = ctx.ledger.lock() {
                    ledger.release(&path, &call.id);
                }
                return ToolResult::error(&call.id, e);
            }
        };
        if let Some(parent) = path.parent() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                if let Ok(mut ledger) = ctx.ledger.lock() {
                    ledger.release(&path, &call.id);
                }
                return ToolResult::error(&call.id, format!("create dir failed: {e}"));
            }
        }
        if let Err(e) = std::fs::write(&path, &bytes) {
            if let Ok(mut ledger) = ctx.ledger.lock() {
                ledger.release(&path, &call.id);
            }
            return ToolResult::error(&call.id, format!("write failed: {path_str}: {e}"));
        }
        let new_fp = FileFingerprint::from_bytes(&path, &bytes);
        if let Ok(mut ledger) = ctx.ledger.lock() {
            ledger.release(&path, &call.id);
            ledger.record_written(&path, new_fp);
        }
        let mut result = ToolResult::ok(&call.id, String::new());
        if let Some(h) = pre_image {
            summary.push_str(&format!("\n[pre-image: {h}; use revert(path=\"{path_str}\", handle=\"{h}\") to undo]"));
            result.pre_images.push(PreImage { path: path_str.clone(), handle: Some(h.clone()), existed: true });
            result.artifact = Some(h);
        } else {
            result.pre_images.push(PreImage { path: path_str.clone(), handle: None, existed: false });
        }
        result.preview = summary;
        result
    }
}

pub struct OfficeEditTool;

#[async_trait]
impl Tool for OfficeEditTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "office_edit".into(),
            description: "Replace text or {{placeholders}} inside an existing .docx/.pptx/.xlsx. Requires the file to have been read first (office_read). Pass old_string/new_string or replacements:[{old,new}]. All other parts are preserved.".into(),
            schema: schema_object(
                json!({
                    "path": {"type": "string"},
                    "old_string": {"type": "string", "description": "text/placeholder to replace (single replacement)"},
                    "new_string": {"type": "string", "description": "replacement text"},
                    "replacements": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {"old": {"type": "string"}, "new": {"type": "string"}},
                            "required": ["old", "new"]
                        }
                    }
                }),
                &["path"],
            ),
            read_only: false,
            parallel_safe: false,
            irreversible: true,
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let call = call.clone();
        let ctx = ctx.clone();
        let call_id = call.id.clone();
        match tokio::task::spawn_blocking(move || OfficeEditTool.run_blocking(&call, &ctx)).await {
            Ok(result) => result,
            Err(error) => ToolResult::error(&call_id, format!("office_edit task failed: {error}")),
        }
    }
}

impl OfficeEditTool {
    /// Synchronous critical section (workspace file lock, read, ledger check,
    /// write and ledger update) run on a blocking thread so lock waits and
    /// file IO never stall a Tokio worker.
    fn run_blocking(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let Some(path_str) = arg_str(&call.arguments, "path") else {
            return missing_arg_error(&call.id, "office_edit", "path");
        };
        let path = ctx.resolve(&path_str);
        if let Err(e) = ctx.reject_unsafe_write_path(&path) {
            return ToolResult::error(&call.id, e);
        }
        let format = match oo::OfficeFormat::from_path(&path) {
            Ok(f) => f,
            Err(e) => return ToolResult::error(&call.id, e.to_string()),
        };
        let mut replacements: Vec<(String, String)> = Vec::new();
        if let Some(old) = arg_str(&call.arguments, "old_string") {
            let Some(new) = arg_str(&call.arguments, "new_string") else {
                return missing_arg_error(&call.id, "office_edit", "new_string");
            };
            if old.is_empty() {
                return ToolResult::error(&call.id, "old_string must not be empty");
            }
            replacements.push((old, new));
        }
        if let Some(arr) = call.arguments.get("replacements").and_then(|v| v.as_array()) {
            for (i, item) in arr.iter().enumerate() {
                let old = item.get("old").and_then(|v| v.as_str()).unwrap_or("");
                let new = item.get("new").and_then(|v| v.as_str()).unwrap_or("");
                if old.is_empty() {
                    return ToolResult::error(&call.id, format!("replacements[{i}].old must be non-empty"));
                }
                replacements.push((old.to_string(), new.to_string()));
            }
        }
        if replacements.is_empty() {
            return ToolResult::error(&call.id, "office_edit requires old_string/new_string or replacements[]");
        }
        // Cross-process workspace lock: held from before reading the file until
        // after the write and ledger update.
        let _lock = match ctx.lock_for_change(std::slice::from_ref(&path), "office_edit", &call.id) {
            Ok(lock) => lock,
            Err(e) => return ToolResult::error(&call.id, e),
        };
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => return ToolResult::error(&call.id, format!("read failed: {path_str}: {e}")),
        };
        let fp = FileFingerprint::from_bytes(&path, &bytes);
        {
            let mut ledger = match ctx.ledger.lock() {
                Ok(l) => l,
                Err(_) => return ToolResult::error(&call.id, "internal ledger error"),
            };
            let decision = ledger.decide_write(&path, &fp, &call.id);
            if !decision.is_ok() {
                return ToolResult::error(&call.id, decision.message(&path_str, "office_edit"));
            }
            if let Err(d) = ledger.claim(&path, &call.id) {
                return ToolResult::error(&call.id, d.message(&path_str, "office_edit"));
            }
        }
        let edited = match format {
            oo::OfficeFormat::Docx => oo::docx::edit_docx_bytes(&bytes, &replacements),
            oo::OfficeFormat::Pptx => oo::pptx::edit_pptx_bytes(&bytes, &replacements),
            oo::OfficeFormat::Xlsx => oo::xlsx::edit_xlsx_bytes(&bytes, &replacements),
        };
        let (new_bytes, changes) = match edited {
            Ok(v) => v,
            Err(e) => {
                if let Ok(mut ledger) = ctx.ledger.lock() {
                    ledger.release(&path, &call.id);
                }
                return ToolResult::error(&call.id, e.to_string());
            }
        };
        if changes == 0 {
            if let Ok(mut ledger) = ctx.ledger.lock() {
                ledger.release(&path, &call.id);
            }
            return ToolResult::error(
                &call.id,
                format!("no occurrences found in {path_str}; run office_read to inspect exact text (placeholders may be split across runs)"),
            );
        }
        let handle = match ctx.save_pre_image(&bytes, &path) {
            Ok(handle) => handle,
            Err(e) => {
                if let Ok(mut ledger) = ctx.ledger.lock() {
                    ledger.release(&path, &call.id);
                }
                return ToolResult::error(&call.id, format!("cannot save original {path_str}: {e}"));
            }
        };
        if let Err(e) = std::fs::write(&path, &new_bytes) {
            if let Ok(mut ledger) = ctx.ledger.lock() {
                ledger.release(&path, &call.id);
            }
            return ToolResult::error(&call.id, format!("write failed: {path_str}: {e}"));
        }
        let new_fp = FileFingerprint::from_bytes(&path, &new_bytes);
        if let Ok(mut ledger) = ctx.ledger.lock() {
            ledger.release(&path, &call.id);
            ledger.record_written(&path, new_fp);
        }
        let mut result = ToolResult::ok(
            &call.id,
            format!("office_edit: replaced {changes} occurrence(s) in {path_str} ({} -> {} bytes)\n[pre-image: {handle}]", bytes.len(), new_bytes.len()),
        );
        result.pre_images.push(PreImage { path: path_str, handle: Some(handle.clone()), existed: true });
        result.artifact = Some(handle);
        result
    }
}

pub struct OfficeCheckTool;

#[async_trait]
impl Tool for OfficeCheckTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "office_check".into(),
            description: "Validate an Office file: zip safety limits, XML well-formedness, required parts, unresolved {{placeholders}}. Run after creating/editing before claiming Office work is done.".into(),
            schema: schema_object(
                json!({"path": {"type": "string", "description": "path to .docx/.pptx/.xlsx"}}),
                &["path"],
            ),
            read_only: true,
            parallel_safe: true,
            irreversible: false,
        }
    }

    async fn execute(&self, call: &ToolCall, ctx: &ToolCtx) -> ToolResult {
        let Some(path_str) = arg_str(&call.arguments, "path") else {
            return missing_arg_error(&call.id, "office_check", "path");
        };
        let path = ctx.resolve(&path_str);
        let format = match oo::OfficeFormat::from_path(&path) {
            Ok(f) => f,
            Err(e) => return ToolResult::error(&call.id, e.to_string()),
        };
        let bytes = match std::fs::read(&path) {
            Ok(b) => b,
            Err(e) => return ToolResult::error(&call.id, format!("read failed: {path_str}: {e}")),
        };
        let report = oo::check_office_bytes(&bytes, format);
        let preview = render_check(&path_str, &report);
        if report.ok() {
            ToolResult::ok(&call.id, preview)
        } else {
            let mut r = ToolResult::error(&call.id, preview);
            r.status = ToolStatus::Error;
            r
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> (ToolCtx, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("tea_office_tool_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (ToolCtx::new(&dir, dir.join("artifacts")), dir)
    }

    #[tokio::test]
    async fn create_read_check_edit_roundtrip_docx_pptx_xlsx() {
        let (ctx, dir) = tmp("roundtrip");
        // DOCX
        let create = ToolCall {
            id: "c1".into(),
            name: "office_create".into(),
            arguments: json!({"path":"report.docx","title":"Report","content":"# Report {{client}}\n\n- point one\n\n| A | B |\n|---|---|\n| 1 | 2 |\n"}),
        };
        let r = OfficeCreateTool.execute(&create, &ctx).await;
        assert!(!r.status.is_error(), "{}", r.preview);
        let read = ToolCall { id: "r1".into(), name: "office_read".into(), arguments: json!({"path":"report.docx"}) };
        let rr = OfficeReadTool.execute(&read, &ctx).await;
        assert!(rr.preview.contains("Report {{client}}"));
        assert!(rr.preview.contains("| A | B |"));
        // check fails due to unresolved placeholder
        let check = ToolCall { id: "k1".into(), name: "office_check".into(), arguments: json!({"path":"report.docx"}) };
        let cr = OfficeCheckTool.execute(&check, &ctx).await;
        assert_eq!(cr.status, ToolStatus::Error);
        assert!(cr.preview.contains("{{client}}"));
        // edit placeholder
        let edit =
            ToolCall { id: "e1".into(), name: "office_edit".into(), arguments: json!({"path":"report.docx","old_string":"{{client}}","new_string":"Acme"}) };
        let er = OfficeEditTool.execute(&edit, &ctx).await;
        assert!(!er.status.is_error(), "{}", er.preview);
        let cr2 = OfficeCheckTool.execute(&check, &ctx).await;
        assert!(!cr2.status.is_error(), "{}", cr2.preview);

        // PPTX
        let create = ToolCall {
            id: "c2".into(),
            name: "office_create".into(),
            arguments: json!({"path":"deck.pptx","content":"# Deck\n- Slide A\n- Slide B\n# Second\n- More\n"}),
        };
        let r = OfficeCreateTool.execute(&create, &ctx).await;
        assert!(!r.status.is_error(), "{}", r.preview);
        let read = ToolCall { id: "r2".into(), name: "office_read".into(), arguments: json!({"path":"deck.pptx"}) };
        let rr = OfficeReadTool.execute(&read, &ctx).await;
        assert!(rr.preview.contains("slides=2"));
        assert!(rr.preview.contains("• Slide A"));

        // XLSX
        let create = ToolCall {
            id: "c3".into(),
            name: "office_create".into(),
            arguments: json!({"path":"table.xlsx","sheet_name":"Data","content":"| Name | Qty |\n|---|---|\n| Apple | 3 |\n"}),
        };
        let r = OfficeCreateTool.execute(&create, &ctx).await;
        assert!(!r.status.is_error(), "{}", r.preview);
        let read = ToolCall { id: "r3".into(), name: "office_read".into(), arguments: json!({"path":"table.xlsx"}) };
        let rr = OfficeReadTool.execute(&read, &ctx).await;
        assert!(rr.preview.contains("sheet Data"));
        assert!(rr.preview.contains("A2=Apple"));
        let check = ToolCall { id: "k3".into(), name: "office_check".into(), arguments: json!({"path":"table.xlsx"}) };
        let cr = OfficeCheckTool.execute(&check, &ctx).await;
        assert!(!cr.status.is_error(), "{}", cr.preview);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn office_create_reports_pre_images_for_new_and_overwritten_files() {
        let (ctx, dir) = tmp("preimages");
        let create = ToolCall { id: "c1".into(), name: "office_create".into(), arguments: json!({"path":"report.docx","content":"# Title\nhello\n"}) };
        let r = OfficeCreateTool.execute(&create, &ctx).await;
        assert!(!r.status.is_error(), "{}", r.preview);
        assert_eq!(r.pre_images, vec![PreImage { path: "report.docx".into(), handle: None, existed: false }]);

        let original = std::fs::read(dir.join("report.docx")).unwrap();
        let overwrite = ToolCall { id: "c2".into(), name: "office_create".into(), arguments: json!({"path":"report.docx","content":"# Title\nbye\n"}) };
        let r2 = OfficeCreateTool.execute(&overwrite, &ctx).await;
        assert!(!r2.status.is_error(), "{}", r2.preview);
        assert_ne!(std::fs::read(dir.join("report.docx")).unwrap(), original);
        let handle = r2.artifact.expect("overwritten docx has a raw pre-image");
        assert_eq!(r2.pre_images, vec![PreImage { path: "report.docx".into(), handle: Some(handle.clone()), existed: true }]);
        let revert = ToolCall { id: "r".into(), name: "revert".into(), arguments: json!({"path":"report.docx", "handle":handle}) };
        let result = crate::RevertTool.execute(&revert, &ctx).await;
        assert!(!result.status.is_error(), "{}", result.preview);
        assert_eq!(std::fs::read(dir.join("report.docx")).unwrap(), original);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn office_edit_requires_prior_read_and_rejects_macros() {
        let (ctx, dir) = tmp("guards");
        let create = ToolCall { id: "c1".into(), name: "office_create".into(), arguments: json!({"path":"a.docx","content":"# Title\nhello\n"}) };
        OfficeCreateTool.execute(&create, &ctx).await;
        // Editing a file that was not read via office_read/written by office_create?
        // office_create records the written state, so a fresh path read elsewhere is needed:
        let other = dir.join("other.docx");
        std::fs::write(&other, std::fs::read(dir.join("a.docx")).unwrap()).unwrap();
        let edit = ToolCall { id: "e1".into(), name: "office_edit".into(), arguments: json!({"path":"other.docx","old_string":"hello","new_string":"hi"}) };
        let r = OfficeEditTool.execute(&edit, &ctx).await;
        assert!(r.status.is_error());
        assert!(r.preview.contains("read-before-edit"), "{}", r.preview);

        let macro_call = ToolCall { id: "m1".into(), name: "office_create".into(), arguments: json!({"path":"bad.docm","content":"# x\n"}) };
        let r = OfficeCreateTool.execute(&macro_call, &ctx).await;
        assert!(r.status.is_error());
        assert!(r.preview.contains("macro-enabled"), "{}", r.preview);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
