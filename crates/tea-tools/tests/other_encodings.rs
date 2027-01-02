//! Files that are not plain UTF-8, as in older Chinese projects on Windows:
//! Tea reads and changes them like any other, and keeps their encoding.

use serde_json::{json, Value};
use std::path::PathBuf;
use tea_protocol::{ToolCall, ToolResult, ToolStatus};
use tea_tools::text_file::Encoding;
use tea_tools::tool::ToolCtx;

/// `// 中文` in GBK, then plain code.
const GBK: &[u8] = b"// \xD6\xD0\xCE\xC4\r\nint legacy_total(int a) { return a; }\r\n";

struct Workspace {
    root: PathBuf,
    ctx: ToolCtx,
}

impl Workspace {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("tea_encodings_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let ctx = ToolCtx::new(&root, root.join(".tea/artifacts"));
        Self { root, ctx }
    }

    fn put(&self, name: &str, content: impl AsRef<[u8]>) {
        std::fs::write(self.root.join(name), content).unwrap();
    }

    fn bytes(&self, name: &str) -> Vec<u8> {
        std::fs::read(self.root.join(name)).unwrap()
    }

    async fn try_run(&self, tool: &str, arguments: Value) -> ToolResult {
        let call = ToolCall { id: "t".into(), name: tool.into(), arguments };
        tea_tools::default_registry(&self.ctx.artifact_dir).get(tool).unwrap().execute(&call, &self.ctx).await
    }

    async fn run(&self, tool: &str, arguments: Value) -> ToolResult {
        let result = self.try_run(tool, arguments).await;
        assert_eq!(result.status, ToolStatus::Ok, "{tool}: {}", result.preview);
        result
    }

    /// Undo a change with the handle that it came with.
    async fn undo(&self, path: &str, change: &ToolResult) {
        let handle = change.pre_images.iter().find(|image| image.path == path).unwrap().handle.as_deref().expect("a copy of the old content");
        self.run("revert", json!({"path": path, "handle": handle})).await;
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn utf16(text: &str) -> Vec<u8> {
    format!("\u{feff}{text}").encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// "No matches" must not mean "could not look".
#[tokio::test]
async fn a_search_looks_into_all_text_files_or_names_them() {
    let ws = Workspace::new("search");
    ws.put("a.c", "// 中文\nint call(void) { return legacy_total(1); }\n");
    ws.put("old.c", GBK);
    ws.put("z.txt", utf16("legacy_total 中文\n"));
    ws.put("cut.log", b"\xe4\xb8\xad\xe6\x96\x87 legacy_total \xe4\xb8");
    ws.put("dump.sql", "-- legacy_total\n".repeat(300_000));
    ws.put("logo.png", b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\xff legacy_total");
    ws.put("movie.mp4", vec![0; 5 * 1024 * 1024]);

    let found = ws.run("grep", json!({"query": "legacy_total"})).await.preview;
    for line in [
        "a.c:2: int call",
        "old.c:2: int legacy_total",
        "z.txt:1: legacy_total 中文",
        "encoding not recognised: 1 file(s) such as cut.log",
        "larger than 4 MB: 1 file(s) such as dump.sql",
    ] {
        assert!(found.contains(line), "{line} is not in {found}");
    }
    assert!(!found.contains("logo.png") && !found.contains("movie.mp4"), "binary files need no mention: {found}");

    let found = ws.run("grep", json!({"query": "中文"})).await.preview;
    assert!(found.contains("old.c:1: // 中文") && found.contains("z.txt:1:"), "{found}");
}

#[tokio::test]
async fn a_changed_file_keeps_its_encoding_and_every_other_byte() {
    let ws = Workspace::new("edit");
    for (name, original, changed) in [
        ("gbk.c", GBK.to_vec(), b"// \xD6\xD0\xCE\xC4\r\nint legacy_total(int a) { return a; } // \xBA\xC3\r\n".to_vec()),
        ("wide.c", utf16("// 中文\r\nint legacy_total(int a) { return a; }\r\n"), utf16("// 中文\r\nint legacy_total(int a) { return a; } // 好\r\n")),
    ] {
        ws.put(name, &original);
        let shown = ws.run("read", json!({"path": name})).await.preview;
        assert!(shown.contains("1| // 中文\n") && shown.contains("note: this file is in "), "{shown}");
        assert!(ws.run("read", json!({"path": name})).await.preview.starts_with("[unchanged]"));

        let edit = ws.run("edit", json!({"path": name, "old_string": "return a; }", "new_string": "return a; } // 好"})).await;
        assert_eq!(ws.bytes(name), changed, "{name}");
        let kept = ws.run("read_handle", json!({"handle": edit.pre_images[0].handle})).await.preview;
        assert!(kept.contains("// 中文") && !kept.contains("// 好"), "{kept}");
        ws.undo(name, &edit).await;
        assert_eq!(ws.bytes(name), original, "{name}");

        let patch = format!("*** Begin Patch\n*** Update File: {name}\n*** Move to: moved-{name}\n@@\n // 中文\n-int legacy_total(int a) {{ return a; }}\n+int legacy_total(int a) {{ return a; }} // 好\n*** End Patch");
        let moved = ws.run("apply_patch", json!({"patch": patch})).await;
        assert_eq!(ws.bytes(&format!("moved-{name}")), changed, "{name}");
        ws.undo(name, &moved).await;
        assert_eq!(ws.bytes(name), original, "{name}");

        let deleted = ws.run("apply_patch", json!({"patch": format!("*** Begin Patch\n*** Delete File: {name}\n*** End Patch")})).await;
        assert!(!ws.root.join(name).exists());
        ws.undo(name, &deleted).await;
        assert_eq!(ws.bytes(name), original, "{name}");
    }
}

#[tokio::test]
async fn new_files_are_utf8_and_rewritten_files_stay_as_they_are() {
    let ws = Workspace::new("write");
    ws.run("write", json!({"path": "new.c", "content": "// 新的\n"})).await;
    assert_eq!(ws.bytes("new.c"), "// 新的\n".as_bytes());

    ws.put("old.c", GBK);
    ws.run("read", json!({"path": "old.c"})).await;
    let rewritten = ws.run("write", json!({"path": "old.c", "content": "// 好\n"})).await;
    assert_eq!(ws.bytes("old.c"), b"// \xBA\xC3\n");
    assert!(rewritten.preview.contains("in GBK"), "{}", rewritten.preview);
    ws.undo("old.c", &rewritten).await;
    assert_eq!(ws.bytes("old.c"), GBK);
}

/// No file says which encoding it has, and two characters are too little to tell.
#[tokio::test]
async fn an_encoding_that_the_user_names_is_used_from_then_on() {
    const BIG5: &[u8] = b"// \xB4\xFA\xB8\xD5\nint a;\n"; // 測試
    let ws = Workspace::new("named");
    ws.put("old.c", BIG5);
    assert!(!ws.run("read", json!({"path": "old.c"})).await.preview.contains("測試"), "recognised without a name");
    let shown = ws.run("read", json!({"path": "old.c", "encoding": "big5"})).await.preview;
    assert!(shown.contains("1| // 測試\n") && shown.contains("this file is in Big5"), "{shown}");
    assert!(ws.run("read", json!({"path": "old.c", "encoding": "big5"})).await.preview.starts_with("[unchanged]"));
    assert!(ws.run("grep", json!({"query": "測試"})).await.preview.contains("old.c:1: // 測試"));

    let edit = ws.run("edit", json!({"path": "old.c", "old_string": "測試", "new_string": "測試者"})).await;
    assert_eq!(ws.bytes("old.c"), b"// \xB4\xFA\xB8\xD5\xAA\xCC\nint a;\n");
    ws.undo("old.c", &edit).await;
    ws.run("apply_patch", json!({"patch": "*** Begin Patch\n*** Update File: old.c\n@@\n // 測試\n-int a;\n+int b; // 者\n*** End Patch"})).await;
    assert_eq!(ws.bytes("old.c"), b"// \xB4\xFA\xB8\xD5\nint b; // \xAA\xCC\n");
    ws.run("write", json!({"path": "old.c", "content": "// 測試\n"})).await;
    assert_eq!(ws.bytes("old.c"), b"// \xB4\xFA\xB8\xD5\n");

    let converted = ws.run("write", json!({"path": "old.c", "content": "// 測試\n", "encoding": "utf-8"})).await;
    assert_eq!(ws.bytes("old.c"), "// 測試\n".as_bytes());
    assert!(ws.run("read", json!({"path": "old.c"})).await.preview.ends_with("// 測試"));
    ws.undo("old.c", &converted).await;
    assert_eq!(ws.bytes("old.c"), b"// \xB4\xFA\xB8\xD5\n");
}

#[tokio::test]
async fn a_name_that_does_not_help_is_reported() {
    let ws = Workspace::new("unfit");
    ws.put("old.c", GBK);
    ws.put("logo.png", b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR\xff");
    for (path, encoding, message) in [("old.c", "klingon", "unknown encoding `klingon`"), ("logo.png", "gbk", "does not fit GBK")] {
        let result = ws.try_run("read", json!({"path": path, "encoding": encoding})).await;
        assert!(result.status == ToolStatus::Error && result.preview.contains(message), "{}", result.preview);
    }
    let shown = ws.run("read", json!({"path": "old.c", "encoding": "utf-8"})).await.preview;
    assert!(shown.contains("// 中文") && shown.contains("does not fit UTF-8; it was read as GBK"), "{shown}");

    let result = ws.try_run("write", json!({"path": "new.c", "content": "a", "encoding": "klingon"})).await;
    assert!(result.status == ToolStatus::Error && !ws.root.join("new.c").exists(), "{}", result.preview);
    ws.run("write", json!({"path": "new.bat", "content": "echo 中文\r\n", "encoding": "gbk"})).await;
    assert_eq!(ws.bytes("new.bat"), b"echo \xD6\xD0\xCE\xC4\r\n");
}

/// PowerShell 5 and older editors also write it without a mark at the start.
#[tokio::test]
async fn utf16_without_a_mark_is_read_searched_and_kept() {
    let ws = Workspace::new("unmarked");
    let original = utf16("plain ASCII\r\n")[2..].to_vec();
    ws.put("out.txt", &original);
    let shown = ws.run("read", json!({"path": "out.txt"})).await.preview;
    assert!(shown.starts_with("    1| plain ASCII\n") && shown.contains("UTF-16LE"), "{shown}");
    assert!(ws.run("grep", json!({"query": "plain ASCII"})).await.preview.contains("out.txt:1: plain ASCII"));
    ws.run("edit", json!({"path": "out.txt", "old_string": "ASCII", "new_string": "中文"})).await;
    assert_eq!(ws.bytes("out.txt"), utf16("plain 中文\r\n")[2..]);
}

/// UTF-32, and EBCDIC as IBM mainframes write it, are changed like any other file.
#[tokio::test]
async fn utf32_and_ebcdic_are_read_searched_changed_and_restored() {
    let ws = Workspace::new("wide");
    for (name, encoding) in [("wide.txt", "utf-32le"), ("big.txt", "utf-32be"), ("pay.cbl", "ibm1047"), ("sum.cbl", "ibm1388")] {
        let encode = |text: &str| Encoding::named(encoding).unwrap().encode(text).unwrap();
        let comment = if encoding == "ibm1047" { "* ADD THE TOTALS" } else { "* 计算两个数的和" };
        let text = |target: &str| format!("       {comment}\n       MOVE TOTAL-A TO {target}.\n       STOP RUN.\n");
        ws.put(name, encode(&text("TOTAL-B")));
        let shown = ws.run("read", json!({"path": name})).await.preview;
        assert!(shown.contains("   2|        MOVE TOTAL-A TO TOTAL-B.\n") && shown.contains(comment), "{name}: {shown}");
        assert_eq!(shown.contains("code page it is was guessed"), name.ends_with("cbl"), "{shown}");
        let found = ws.run("grep", json!({"query": "TOTAL-B"})).await.preview;
        assert!(found.contains(&format!("{name}:2:")), "{found}");

        let change = ws.run("edit", json!({"path": name, "old_string": "TO TOTAL-B.", "new_string": "TO TOTAL-C."})).await;
        assert!(ws.bytes(name) == encode(&text("TOTAL-C")), "{name}");
        ws.undo(name, &change).await;
        assert!(ws.bytes(name) == encode(&text("TOTAL-B")), "{name}");
    }
    // A DOS code page looks like others, so it has to be named.
    ws.put("menu.bat", b"echo \xc9\xcd\xbb\r\n");
    let shown = ws.run("read", json!({"path": "menu.bat", "encoding": "cp437"})).await.preview;
    assert!(shown.contains("echo ╔═╗") && shown.contains("IBM437"), "{shown}");
}

/// Writing another character in its place, or the whole file in another
/// encoding, would go unnoticed.
#[tokio::test]
async fn a_character_that_the_encoding_lacks_is_refused() {
    let ws = Workspace::new("lacks");
    ws.put("old.c", GBK);
    ws.run("read", json!({"path": "old.c"})).await;
    for (tool, arguments) in [
        ("edit", json!({"path": "old.c", "old_string": "return a;", "new_string": "return a; /* 😀 */"})),
        ("write", json!({"path": "old.c", "content": "// 😀\n"})),
        ("apply_patch", json!({"patch": "*** Begin Patch\n*** Update File: old.c\n@@\n-// 中文\n+// 😀\n*** End Patch"})),
    ] {
        let result = ws.try_run(tool, arguments).await;
        assert_eq!(result.status, ToolStatus::Error, "{tool}: {}", result.preview);
        assert!(result.preview.contains("`😀` does not exist in GBK"), "{tool}: {}", result.preview);
        assert_eq!(ws.bytes("old.c"), GBK, "{tool}");
    }
}

/// The mark at the start, which Visual Studio writes, is no part of the first line.
#[tokio::test]
async fn a_byte_order_mark_is_not_in_the_way_and_does_not_get_lost() {
    let ws = Workspace::new("mark");
    ws.put("a.cs", "\u{feff}using A;\r\nusing B;\r\n");
    let shown = ws.run("read", json!({"path": "a.cs"})).await.preview;
    assert_eq!(shown, "    1| using A;\n    2| using B;");
    let found = ws.run("grep", json!({"query": "^using A", "regex": true})).await.preview;
    assert_eq!(found, "a.cs:1: using A;");

    ws.run("apply_patch", json!({"patch": "*** Begin Patch\n*** Update File: a.cs\n@@\n-using A;\n+using C;\n*** End Patch"})).await;
    assert_eq!(ws.bytes("a.cs"), "\u{feff}using C;\r\nusing B;\r\n".as_bytes());
    ws.run("write", json!({"path": "a.cs", "content": "using D;\n"})).await;
    assert_eq!(ws.bytes("a.cs"), "\u{feff}using D;\n".as_bytes());
}

#[tokio::test]
async fn an_office_file_that_was_replaced_can_be_brought_back() {
    let ws = Workspace::new("office");
    ws.run("office_create", json!({"path": "report.docx", "content": "# First"})).await;
    let first = ws.bytes("report.docx");
    let second = ws.run("office_create", json!({"path": "report.docx", "content": "# Second"})).await;
    assert_ne!(ws.bytes("report.docx"), first);
    ws.undo("report.docx", &second).await;
    assert_eq!(ws.bytes("report.docx"), first);
}
