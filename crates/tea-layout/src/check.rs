//! The check of one new path, and what hosts need around it: file kinds and
//! patches.

use crate::project::{extension, join, language_of, listed, Package, Project};
use crate::rules::{normalize_rel, LayoutRules};
use crate::{name, place};
use std::borrow::Cow;
use std::fmt;
use std::path::Path;

/// What a file is, derived from its extension and name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Code,
    Test,
    Doc,
    Script,
    Config,
    Data,
    Asset,
    Scratch,
    Other,
}

impl FileKind {
    pub fn label(self) -> &'static str {
        match self {
            FileKind::Code => "source",
            FileKind::Test => "test",
            FileKind::Doc => "documentation",
            FileKind::Script => "script",
            FileKind::Config => "config",
            FileKind::Data => "data",
            FileKind::Asset => "asset",
            FileKind::Scratch => "scratch",
            FileKind::Other => "other",
        }
    }
}

pub(crate) const TEMP_EXTS: &[&str] = &["tmp", "temp", "bak", "orig", "swp", "swo", "old", "log", "cache", "part", "crdownload"];
pub(crate) const DOC_EXTS: &[&str] = &["md", "markdown", "rst", "txt", "adoc", "tex", "typ", "docx", "pptx", "xlsx", "odt", "ods", "odp", "pdf"];
const SCRIPT_EXTS: &[&str] = &["sh", "bash", "zsh", "ps1", "bat", "cmd", "fish"];
const CONFIG_EXTS: &[&str] = &["json", "jsonc", "toml", "yaml", "yml", "ini", "cfg", "conf", "xml", "properties", "env"];
const DATA_EXTS: &[&str] = &["csv", "tsv", "jsonl", "ndjson", "parquet", "sqlite", "sqlite3", "db", "dat"];
const ASSET_EXTS: &[&str] =
    &["png", "jpg", "jpeg", "gif", "svg", "webp", "ico", "bmp", "tiff", "mp3", "wav", "ogg", "flac", "mp4", "mov", "webm", "ttf", "otf", "woff", "woff2"];

/// Folders whose content is generated or belongs to someone else.
pub(crate) const FOREIGN_DIRS: &str = "target node_modules vendor third_party dist build out obj venv __pycache__ site-packages coverage Pods bower_components";

fn is_test_stem(stem: &str) -> bool {
    let lower = stem.to_ascii_lowercase();
    lower.starts_with("test_") || ["_test", "_tests", "-test", "_spec", "-spec", ".test", ".spec"].iter().any(|s| lower.ends_with(s))
}

/// Classify a file name into a [`FileKind`].
pub fn classify(fname: &str) -> FileKind {
    let ext = extension(fname);
    let ext = ext.as_str();
    if ext.is_empty() {
        return if fname.starts_with('.') { FileKind::Config } else { FileKind::Other };
    }
    if TEMP_EXTS.contains(&ext) {
        return FileKind::Scratch;
    }
    if language_of(ext).is_some() {
        let stem = fname.rsplit_once('.').map_or(fname, |(stem, _)| stem);
        return if is_test_stem(stem) { FileKind::Test } else { FileKind::Code };
    }
    let table: [(&[&str], FileKind); 5] = [
        (DOC_EXTS, FileKind::Doc),
        (SCRIPT_EXTS, FileKind::Script),
        (CONFIG_EXTS, FileKind::Config),
        (DATA_EXTS, FileKind::Data),
        (ASSET_EXTS, FileKind::Asset),
    ];
    table.iter().find(|(exts, _)| exts.contains(&ext)).map_or(FileKind::Other, |(_, kind)| *kind)
}

/// A layout-convention violation for one path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    /// `path`, `naming`, `scratch`, `junk`, `copy`, `duplicate-dir`, `root-file`, `root-dir` or `location`.
    pub rule: String,
    /// The file, or `folder/` if the folder as a whole is at fault.
    pub path: String,
    pub message: String,
    /// Convention-compliant replacement path (relative, forward slashes), when one is derivable.
    pub suggestion: Option<String>,
}

impl Violation {
    /// Whether the name of the file is wrong, and not its folder.
    pub fn is_about_name(&self) -> bool {
        matches!(self.rule.as_str(), "naming" | "scratch" | "junk" | "copy")
    }
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)?;
        self.suggestion.iter().try_for_each(|path| write!(f, " Suggested path: `{path}`."))
    }
}

/// What one rule found.
pub(crate) struct Found {
    pub rule: &'static str,
    pub message: String,
    pub suggestion: Option<String>,
    /// The folder at fault, if it is not the file itself.
    pub folder: Option<String>,
}

impl Found {
    pub fn new(rule: &'static str, message: String) -> Self {
        Self { rule, message, suggestion: None, folder: None }
    }

    pub fn suggest(mut self, path: impl Into<Option<String>>) -> Self {
        self.suggestion = path.into();
        self
    }

    pub fn on_folder(mut self, folder: String) -> Self {
        self.folder = Some(folder);
        self
    }

    /// What is wrong with the folder, whichever file showed it.
    pub fn with_folder(self) -> Option<Violation> {
        let path = format!("{}/", self.folder?);
        Some(Violation { rule: self.rule.to_string(), path, message: self.message, suggestion: None })
    }
}

/// Which folders of a path count as new.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum New {
    /// Those that do not exist.
    Missing,
    /// Those from this one on, because a command has just made them.
    From(usize),
    /// Each of them; an audit asks for every folder whether it should be there.
    All,
}

/// The path under check, taken apart.
pub(crate) struct Target<'p> {
    pub project: &'p Project<'p>,
    pub package: Package<'p>,
    pub rel: &'p str,
    pub folders: Vec<&'p str>,
    pub name: &'p str,
    /// The name without its last extension.
    pub stem: &'p str,
    pub ext: String,
    pub kind: FileKind,
    new: New,
    /// Folders from this index on count as new.
    pub new_from: usize,
}

impl<'p> Target<'p> {
    fn new(project: &'p Project<'p>, rel: &'p str, new: New) -> Self {
        let mut folders: Vec<&str> = rel.split('/').collect();
        let name = folders.pop().unwrap_or(rel);
        let ext = extension(name);
        let stem = if ext.is_empty() { name } else { &name[..name.len() - ext.len() - 1] };
        let new_from = match new {
            New::Missing => (0..folders.len()).take_while(|&i| project.has_folder(&folders[..=i].join("/"))).count(),
            New::From(index) => index,
            New::All => 0,
        };
        Self { project, package: project.package(&folders), rel, folders, name, stem, ext, kind: classify(name), new, new_from }
    }

    /// Whether the folder at `index` may have been there before its twin.
    pub fn may_be_older(&self, index: usize) -> bool {
        self.new == New::All || index < self.new_from
    }

    /// The folder that holds the folder (or file) at `index`.
    pub fn parent(&self, index: usize) -> String {
        self.folders[..index].join("/")
    }

    pub fn dir(&self) -> String {
        self.parent(self.folders.len())
    }

    /// Whether no folder is between the file and its package.
    pub fn at_top(&self) -> bool {
        self.folders.len() == self.package.depth()
    }

    /// The other files of the folder.
    pub fn neighbours(&self) -> Vec<String> {
        let listing = self.project.listing(&self.dir());
        listing.files.iter().filter(|f| *f != self.name).cloned().collect()
    }

    /// The other files of the folder that the user made: these show a habit.
    pub fn own_neighbours(&self) -> Vec<String> {
        self.neighbours().into_iter().filter(|f| self.project.is_own(&self.renamed(f))).collect()
    }

    /// The same path with another file name.
    pub fn renamed(&self, name: &str) -> String {
        join(&self.dir(), name)
    }

    pub fn is_code(&self) -> bool {
        matches!(self.kind, FileKind::Code | FileKind::Test)
    }
}

/// A path that could leave the workspace or mean another file than it says.
fn is_unsafe(rel: &str) -> bool {
    let drive = rel.split('/').next().is_some_and(|s| s.len() == 2 && s.ends_with(':'));
    drive || rel.split('/').any(|s| s.is_empty() || s == "." || s == ".." || s.contains('\0'))
}

fn is_exempt(rules: &LayoutRules, rel: &str) -> bool {
    let (folders, name) = rel.rsplit_once('/').map_or(("", rel), |(folders, name)| (folders, name));
    rel == ".tea"
        || rel.starts_with(".tea/")
        || rules.ignore_match(rel)
        || rules.in_scratch(rel)
        || folders.split('/').any(|f| f.starts_with('.') || listed(FOREIGN_DIRS, f))
        || folders.is_empty() && rules.allows_root_file(name)
}

/// All rules in order; the first that objects wins.
pub(crate) fn inspect(project: &Project<'_>, rel: &str, new: New) -> Option<Found> {
    if is_unsafe(rel) {
        let message = format!("`{rel}` is not a plain path inside the workspace (`.`, `..`, a drive or an empty part).");
        return Some(Found::new("path", message));
    }
    if is_exempt(project.rules, rel) {
        return None;
    }
    let target = Target::new(project, rel, new);
    let free = name::has_free_names(&target);
    let checked = |rule: fn(&Target<'_>) -> Option<Found>| if free { None } else { rule(&target) };
    name::unstorable(&target)
        .or_else(|| name::throwaway(&target))
        .or_else(|| checked(name::copy))
        .or_else(|| checked(name::junk))
        .or_else(|| place::duplicate_folder(&target))
        .or_else(|| place::top_level_file(&target))
        .or_else(|| place::top_level_folder(&target))
        .or_else(|| checked(place::stray_test))
        .or_else(|| checked(name::style))
}

/// Keeps a suggestion only if writing to it would work, and says when the
/// file is already there.
pub(crate) fn settle(project: &Project<'_>, rel: &str, mut found: Found) -> Violation {
    let mut candidate = found.suggestion.take().filter(|s| s != rel);
    for _ in 0..2 {
        let Some(path) = candidate.take() else { break };
        if project.rules.root.join(&path).exists() {
            found.message.push_str(&format!(" `{path}` already exists: change that file instead."));
            break;
        }
        match inspect(project, &path, New::Missing) {
            None => {
                found.suggestion = Some(path);
                break;
            }
            Some(next) => candidate = next.suggestion.filter(|s| s != rel && *s != path),
        }
    }
    Violation { rule: found.rule.to_string(), path: rel.to_string(), message: found.message, suggestion: found.suggestion }
}

/// The same rules for another folder than the one they were read for.
fn rules_at<'r>(rules: &'r LayoutRules, root: &Path) -> Cow<'r, LayoutRules> {
    if rules.root == root {
        Cow::Borrowed(rules)
    } else {
        Cow::Owned(LayoutRules { root: root.to_path_buf(), ..rules.clone() })
    }
}

/// Check a new file path against the convention. Returns `None` when the path
/// is allowed; existing files always are.
pub fn check_new_path(rules: &LayoutRules, root: &Path, rel_path: &str) -> Option<Violation> {
    let rel = normalize_rel(rel_path);
    if rel.is_empty() || !is_unsafe(&rel) && root.join(&rel).exists() {
        return None;
    }
    let rules = rules_at(rules, root);
    let project = Project::read(&rules);
    Some(settle(&project, &rel, inspect(&project, &rel, New::Missing)?))
}

/// Check a file or a folder that is already there, because a command has just
/// made it. Of a folder, only the folder itself is checked.
pub fn check_created(rules: &LayoutRules, root: &Path, rel_path: &str) -> Option<Violation> {
    let rel = normalize_rel(rel_path);
    let rules = rules_at(rules, root);
    let project = Project::read(&rules);
    if rel.is_empty() {
        return None;
    }
    if is_unsafe(&rel) || !project.has_folder(&rel) {
        return Some(settle(&project, &rel, inspect(&project, &rel, New::Missing)?));
    }
    // What is in the folder tells what it is for.
    let inside = project.find_code(&rel, 2).unwrap_or_else(|| join(&rel, ".keep"));
    let found = inspect(&project, &inside, New::From(rel.matches('/').count()))?;
    found.with_folder().filter(|violation| violation.path.trim_end_matches('/') == rel)
}

// ---------------------------------------------------------------- patch help

/// One operation parsed from a V4A patch, with enough structure for the layout
/// gate and the agent-files ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchOpInfo {
    /// `add` | `update` | `delete` | `move`
    pub kind: &'static str,
    /// Source path (for `move`: the path before the move).
    pub path: String,
    /// Move destination (`Some` only for `move`).
    pub to: Option<String>,
    /// True when the operation creates a new file (Add, or the destination of a Move).
    pub is_new: bool,
}

/// Scan a V4A patch for file operations (tolerant: malformed patches yield
/// whatever operations were recognised; the tool validates the patch again).
pub fn patch_ops(patch: &str) -> Vec<PatchOpInfo> {
    let mut out: Vec<PatchOpInfo> = Vec::new();
    for raw in patch.split('\n') {
        let line = raw.trim_end_matches('\r');
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("*** Add File:") {
            let p = rest.trim();
            if !p.is_empty() {
                out.push(PatchOpInfo { kind: "add", path: normalize_rel(p), to: None, is_new: true });
            }
        } else if let Some(rest) = t.strip_prefix("*** Update File:") {
            let p = rest.trim();
            if !p.is_empty() {
                out.push(PatchOpInfo { kind: "update", path: normalize_rel(p), to: None, is_new: false });
            }
        } else if let Some(rest) = t.strip_prefix("*** Move to:") {
            let p = rest.trim();
            if !p.is_empty() {
                if let Some(last) = out.last_mut() {
                    if last.kind == "update" {
                        last.kind = "move";
                        last.to = Some(normalize_rel(p));
                        last.is_new = true;
                    }
                }
            }
        } else if let Some(rest) = t.strip_prefix("*** Delete File:") {
            let p = rest.trim();
            if !p.is_empty() {
                out.push(PatchOpInfo { kind: "delete", path: normalize_rel(p), to: None, is_new: false });
            }
        }
    }
    out
}

/// Rewrite `*** Add File:` and `*** Move to:` path lines via `map`. Returns the
/// new patch and the applied `(from, to)` pairs.
pub fn rewrite_patch(patch: &str, map: &dyn Fn(&str) -> Option<String>) -> (String, Vec<(String, String)>) {
    let mut out = String::with_capacity(patch.len() + 64);
    let mut applied: Vec<(String, String)> = Vec::new();
    let mut first = true;
    for raw in patch.split('\n') {
        let (line, cr) = match raw.strip_suffix('\r') {
            Some(l) => (l, "\r"),
            None => (raw, ""),
        };
        if !first {
            out.push('\n');
        }
        first = false;
        let trimmed = line.trim_start();
        let indent_len = line.len() - trimmed.len();
        let (prefix, rest) = if let Some(r) = trimmed.strip_prefix("*** Add File:") {
            (Some("*** Add File:"), r)
        } else if let Some(r) = trimmed.strip_prefix("*** Move to:") {
            (Some("*** Move to:"), r)
        } else {
            (None, "")
        };
        if let (Some(pref), rest) = (prefix, rest) {
            let orig = rest.trim();
            if let Some(newp) = map(&normalize_rel(orig)) {
                if normalize_rel(&newp) != normalize_rel(orig) {
                    applied.push((normalize_rel(orig), normalize_rel(&newp)));
                    out.push_str(&line[..indent_len]);
                    out.push_str(pref);
                    out.push(' ');
                    out.push_str(&newp);
                    out.push_str(cr);
                    continue;
                }
            }
        }
        out.push_str(line);
        out.push_str(cr);
    }
    (out, applied)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_ops_and_rewrite() {
        let patch = "*** Begin Patch\n*** Add File: helper.rs\n+a\n*** Update File: src/a.rs\n@@\n-a\n+b\n*** Move to: src/b.rs\n*** End Patch";
        let ops = patch_ops(patch);
        assert_eq!(ops.len(), 2, "{ops:?}");
        assert_eq!((ops[0].kind, ops[0].is_new), ("add", true));
        assert_eq!((ops[1].kind, ops[1].path.as_str(), ops[1].to.as_deref()), ("move", "src/a.rs", Some("src/b.rs")));
        let (rewritten, applied) = rewrite_patch(patch, &|p: &str| match p {
            "helper.rs" => Some("src/helper.rs".into()),
            "src/b.rs" => Some("src/c.rs".into()),
            _ => None,
        });
        assert!(rewritten.contains("*** Add File: src/helper.rs"));
        assert!(rewritten.contains("*** Move to: src/c.rs"));
        assert_eq!(applied.len(), 2);
    }
}
