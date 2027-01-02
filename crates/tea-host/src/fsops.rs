//! Workspace-contained filesystem operations for the desktop host.
//!
//! Every path coming from the UI is workspace-relative. Resolution rejects
//! absolute paths, `..` components and symlink escapes (the nearest existing
//! ancestor or the target itself is canonicalized and must stay under the
//! canonical workspace root).

use serde::Serialize;
use std::fs;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use tea_workspace::text_file::TextFile;

/// Files larger than this are not loaded into the editor.
pub const MAX_READ_BYTES: usize = 512 * 1024;
/// Largest editor save accepted.
pub const MAX_WRITE_BYTES: usize = 2 * 1024 * 1024;
/// Upper bound on directory entries returned by one `fs_list`.
pub const MAX_LIST_ENTRIES: usize = 500;

const SKIP_DIRS: &[&str] = &[".git", "target", "node_modules", ".tea", "__pycache__", ".venv"];

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DirEntryInfo {
    pub name: String,
    /// Workspace-relative path using forward slashes.
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReadOut {
    pub path: String,
    pub content: String,
    pub size: u64,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct WriteOut {
    pub path: String,
    pub bytes: usize,
}

/// Normalize a UI-supplied relative path to forward slashes without a leading `./`.
pub fn normalize_rel(rel: Option<&str>) -> String {
    let raw = rel.unwrap_or("").replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        match seg {
            "" | "." => {}
            other => parts.push(other),
        }
    }
    parts.join("/")
}

/// True when `rel` is absolute on *any* supported platform: POSIX `/…`, Windows drive
/// (`C:\…` / `C:/…`) or UNC (`\\server\share`). The path check is host-independent so a
/// Windows-style absolute path is rejected even when Tea runs on Linux/macOS.
fn is_abs_path_any_platform(rel: &str) -> bool {
    let b = rel.as_bytes();
    if rel.starts_with('/') || rel.starts_with('\\') {
        return true;
    }
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'/' || b[2] == b'\\')
}

/// Resolve `rel` inside `root`. Rejects absolute paths, `..`, and symlink escapes.
pub fn resolve_under(root: &Path, rel: &str) -> Result<PathBuf, String> {
    let root_canon = root.canonicalize().map_err(|e| format!("workspace root {}: {e}", root.display()))?;
    if is_abs_path_any_platform(rel) {
        return Err("absolute paths are not allowed".into());
    }
    // Treat both separators as path separators on every host so a Windows-style
    // traversal (`..\outside`) is rejected on Linux/macOS too and `src\main.rs`
    // resolves like `src/main.rs`.
    let normalized = rel.replace('\\', "/");
    let rel_path = Path::new(&normalized);
    if rel_path.is_absolute() {
        return Err("absolute paths are not allowed".into());
    }
    let mut joined = root_canon.clone();
    for comp in rel_path.components() {
        match comp {
            Component::Normal(p) => {
                joined.push(p);
                match fs::symlink_metadata(&joined) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        return Err(format!("path escapes the workspace (symlink component {})", joined.display()));
                    }
                    Ok(_) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(format!("inspect {}: {e}", joined.display())),
                }
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err("path escapes the workspace".into());
            }
        }
    }
    Ok(joined)
}

/// List a directory under `root`. Heavy/hidden build directories are skipped.
pub fn list_dir(root: &Path, rel: Option<&str>) -> Result<Vec<DirEntryInfo>, String> {
    let rel_norm = normalize_rel(rel);
    let dir = resolve_under(root, &rel_norm)?;
    if !dir.is_dir() {
        return Err(format!("not a directory: {rel_norm}"));
    }
    let mut out: Vec<DirEntryInfo> = Vec::new();
    let rd = fs::read_dir(&dir).map_err(|e| format!("read_dir {rel_norm}: {e}"))?;
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        if is_dir && SKIP_DIRS.contains(&name.as_str()) {
            continue;
        }
        let size = if is_dir { 0 } else { entry.metadata().map(|m| m.len()).unwrap_or(0) };
        let child_rel = if rel_norm.is_empty() { name.clone() } else { format!("{rel_norm}/{name}") };
        out.push(DirEntryInfo { name, path: child_rel, is_dir, size });
    }
    out.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    out.truncate(MAX_LIST_ENTRIES);
    Ok(out)
}

/// Read a text file under `root` (up to `MAX_READ_BYTES`, flagged if truncated).
pub fn read_text(root: &Path, rel: &str) -> Result<ReadOut, String> {
    let rel_norm = normalize_rel(Some(rel));
    if rel_norm.is_empty() {
        return Err("empty path".into());
    }
    let path = resolve_under(root, &rel_norm)?;
    let meta = fs::metadata(&path).map_err(|e| format!("{rel_norm}: {e}"))?;
    if meta.is_dir() {
        return Err(format!("{rel_norm} is a directory"));
    }
    let size = meta.len();
    let file = fs::File::open(&path).map_err(|e| format!("open {rel_norm}: {e}"))?;
    let mut buf = Vec::new();
    file.take(MAX_READ_BYTES as u64 + 1).read_to_end(&mut buf).map_err(|e| format!("read {rel_norm}: {e}"))?;
    let mut truncated = buf.len() > MAX_READ_BYTES;
    if truncated {
        buf.truncate(MAX_READ_BYTES);
        // The limit may have cut a UTF-8 sequence in half.
        if let Some(cut) = std::str::from_utf8(&buf).err().filter(|e| e.error_len().is_none()) {
            buf.truncate(cut.valid_up_to());
        }
    }
    let content = match String::from_utf8(buf) {
        Ok(text) if !text.contains('\0') => text.strip_prefix('\u{feff}').map(str::to_string).unwrap_or(text),
        // Another encoding can only be told from the whole file. English in
        // UTF-16 is valid UTF-8 too, with zeros in between.
        _ => {
            let mut text = TextFile::read(&path, None).map_err(|e| format!("{rel_norm}: {e}"))?.text;
            truncated &= text.len() > MAX_READ_BYTES;
            if truncated {
                text.truncate(text.floor_char_boundary(MAX_READ_BYTES));
            }
            text
        }
    };
    Ok(ReadOut { path: rel_norm, content, size, truncated })
}

/// Write a text file under `root` (creating missing parent directories inside
/// the workspace). A new file is UTF-8, an existing one keeps its encoding.
pub fn write_text(root: &Path, rel: &str, content: &str) -> Result<WriteOut, String> {
    let rel_norm = normalize_rel(Some(rel));
    if rel_norm.is_empty() {
        return Err("empty path".into());
    }
    if content.len() > MAX_WRITE_BYTES {
        return Err(format!("file too large to save ({} bytes > {MAX_WRITE_BYTES})", content.len()));
    }
    let path = resolve_under(root, &rel_norm)?;
    if let Some(parent) = path.parent() {
        // Containment of `parent` was already proven by `resolve_under`.
        fs::create_dir_all(parent).map_err(|e| format!("create_dir_all: {e}"))?;
    }
    let bytes = match TextFile::read(&path, None) {
        Ok(old) => old.with_text(content).map_err(|e| format!("write {rel_norm}: {e}"))?,
        Err(_) => content.as_bytes().to_vec(),
    };
    fs::write(&path, &bytes).map_err(|e| format!("write {rel_norm}: {e}"))?;
    Ok(WriteOut { path: rel_norm, bytes: bytes.len() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_root(tag: &str) -> PathBuf {
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("tea_desktop_fs_{tag}_{}_{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn rejects_traversal_and_absolute_paths() {
        let root = temp_root("traversal");
        let outside = root.parent().unwrap().join("tea_desktop_outside.txt");
        assert!(resolve_under(&root, "../tea_desktop_outside.txt").is_err());
        assert!(resolve_under(&root, "a/../../x").is_err());
        assert!(resolve_under(&root, &outside.display().to_string()).is_err());
        assert!(resolve_under(&root, "C:/Windows/win.ini").is_err());
        assert!(resolve_under(&root, "C:\\Windows\\win.ini").is_err());
        assert!(resolve_under(&root, "\\\\server\\share\\secret.txt").is_err());
        assert!(resolve_under(&root, "src/main.rs").is_ok());
        assert!(resolve_under(&root, "src\\main.rs").is_ok());
        assert!(resolve_under(&root, "..\\outside.txt").is_err());
        assert!(resolve_under(&root, "a\\..\\..\\b").is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn read_write_roundtrip_and_listing() {
        let root = temp_root("roundtrip");
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("target")).unwrap();
        fs::write(root.join("target/skip.txt"), "x").unwrap();
        let w = write_text(&root, "src/lib.rs", "pub fn hi() {}\n").unwrap();
        assert_eq!(w.path, "src/lib.rs");
        assert_eq!(w.bytes, 15);

        let r = read_text(&root, "src\\lib.rs").unwrap();
        assert_eq!(r.content, "pub fn hi() {}\n");
        assert!(!r.truncated);

        let entries = list_dir(&root, None).unwrap();
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert!(names.contains(&"src"));
        assert!(!names.contains(&"target"), "build dirs must be hidden: {names:?}");
        assert!(entries[0].is_dir, "directories sort first");

        let inner = list_dir(&root, Some("src")).unwrap();
        assert_eq!(inner[0].path, "src/lib.rs");

        // Binary content is rejected as text.
        fs::write(root.join("bin.dat"), [0u8, 159, 146, 150]).unwrap();
        assert!(read_text(&root, "bin.dat").is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn truncated_read_is_flagged() {
        let root = temp_root("truncate");
        let big = "a".repeat(MAX_READ_BYTES + 10);
        fs::write(root.join("big.txt"), &big).unwrap();
        let r = read_text(&root, "big.txt").unwrap();
        assert!(r.truncated);
        assert_eq!(r.content.len(), MAX_READ_BYTES);
        assert_eq!(r.size, big.len() as u64);
        let _ = fs::remove_dir_all(&root);
    }
}
