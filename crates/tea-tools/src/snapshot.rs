//! What the files of a folder looked like at one moment. Programs do not say
//! which files they change, so the kernel compares the folder before and after.

use ignore::WalkState;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

/// Build output and caches. Projects without a `.gitignore` have them too.
const OUTPUT_DIRS: &[&str] = &[
    "build",
    "cmake-build-debug",
    "cmake-build-release",
    "coverage",
    "dist",
    "obj",
    "out",
    "venv",
    ".cache",
    ".gradle",
    ".mypy_cache",
    ".next",
    ".nuxt",
    ".pytest_cache",
    ".ruff_cache",
    ".vs",
];

/// Longer than this is too long to wait around every command.
const TIME_LIMIT: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Created,
    Modified,
    Deleted,
}

impl ChangeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Modified => "modified",
            Self::Deleted => "deleted",
        }
    }
}

/// Size and time of every file that `wanted` picks by name. Files that git
/// ignores and the insides of build folders are left out.
#[derive(Debug, Default)]
pub struct Snapshot {
    root: PathBuf,
    files: HashMap<PathBuf, State>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct State {
    size: u64,
    modified: Option<SystemTime>,
}

impl State {
    fn of(meta: &std::fs::Metadata) -> Self {
        Self { size: meta.len(), modified: meta.modified().ok() }
    }
}

impl Snapshot {
    /// `None` when the folder is too large. This blocks.
    pub fn take(root: &Path, wanted: impl Fn(&str) -> bool + Sync) -> Option<Self> {
        let deadline = Instant::now() + TIME_LIMIT;
        let mut walk = crate::glob::walk_builder(root);
        walk.filter_entry(|entry| {
            let skipped = |name: &str| crate::glob::WALK_SKIP_DIRS.contains(&name) || OUTPUT_DIRS.contains(&name);
            let is_dir = entry.file_type().is_some_and(|t| t.is_dir());
            entry.depth() == 0 || !is_dir || !entry.file_name().to_str().is_some_and(skipped)
        });
        let (sender, found) = std::sync::mpsc::channel();
        let too_slow = AtomicBool::new(false);
        walk.build_parallel().run(|| {
            let (sender, too_slow, wanted) = (sender.clone(), &too_slow, &wanted);
            Box::new(move |entry| {
                if Instant::now() > deadline {
                    too_slow.store(true, Ordering::Relaxed);
                    return WalkState::Quit;
                }
                let Ok(entry) = entry else { return WalkState::Continue };
                if entry.file_type().is_some_and(|t| t.is_file()) && entry.file_name().to_str().is_some_and(wanted) {
                    if let Ok(meta) = entry.metadata() {
                        let _ = sender.send((entry.into_path(), State::of(&meta)));
                    }
                }
                WalkState::Continue
            })
        });
        drop(sender);
        let files = found.into_iter().collect();
        (!too_slow.into_inner()).then(|| Self { root: root.to_path_buf(), files })
    }

    /// What is different in `later`, sorted by path. Paths are relative to the
    /// folder, with forward slashes.
    pub fn changes(&self, later: &Self) -> Vec<(String, ChangeKind)> {
        let mut out = Vec::new();
        for (path, state) in &later.files {
            match self.files.get(path) {
                None => out.push((path, ChangeKind::Created)),
                Some(before) if before != state => out.push((path, ChangeKind::Modified)),
                Some(_) => {}
            }
        }
        out.extend(self.files.keys().filter(|path| !later.files.contains_key(*path)).map(|path| (path, ChangeKind::Deleted)));
        let mut out: Vec<(String, ChangeKind)> = out.into_iter().map(|(path, kind)| (crate::glob::relative_display(&self.root, path), kind)).collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Take over the present state of one file, so that a change which is
    /// already known does not show up in [`changes`](Self::changes).
    pub fn refresh(&mut self, path: &Path) {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() => self.files.insert(path.to_path_buf(), State::of(&meta)),
            _ => self.files.remove(path),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("tea_snapshot_{name}_{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn write(&self, path: &str, text: &str) {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }

        fn look(&self) -> Snapshot {
            Snapshot::take(&self.0, |name| name.ends_with(".rs")).unwrap()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn reports_what_changed_and_nothing_else() {
        let dir = Folder::new("changes");
        dir.write(".gitignore", "generated/\n");
        for path in ["same.rs", "src/edited.rs", "src/gone.rs"] {
            dir.write(path, "old");
        }
        let before = dir.look();
        assert!(before.changes(&dir.look()).is_empty());

        dir.write("src/edited.rs", "changed");
        fs::remove_file(dir.0.join("src/gone.rs")).unwrap();
        for path in ["src/deep/new.rs", "notes.txt", "generated/a.rs", "target/b.rs", "build/c.rs", ".git/d.rs"] {
            dir.write(path, "new");
        }
        let changes = before.changes(&dir.look());
        let expected = [("src/deep/new.rs", ChangeKind::Created), ("src/edited.rs", ChangeKind::Modified), ("src/gone.rs", ChangeKind::Deleted)];
        assert_eq!(changes, expected.map(|(path, kind)| (path.to_string(), kind)));
    }

    #[test]
    fn a_refreshed_file_is_not_reported() {
        let dir = Folder::new("refresh");
        dir.write("a.rs", "1");
        dir.write("gone.rs", "1");
        let mut before = dir.look();
        dir.write("a.rs", "22");
        dir.write("b.rs", "1");
        fs::remove_file(dir.0.join("gone.rs")).unwrap();
        for path in ["a.rs", "b.rs", "gone.rs"] {
            before.refresh(&dir.0.join(path));
        }
        assert!(before.changes(&dir.look()).is_empty());
    }
}
