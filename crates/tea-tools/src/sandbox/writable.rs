//! Where a confined command may write.

use std::path::{Path, PathBuf};

/// The folders that a command started in `cwd` may write to, in addition to
/// those for temporary files that the sandbox opens to every command.
pub fn folders(workspace: &Path, cwd: &Path) -> Vec<PathBuf> {
    let home = tea_workspace::home_dir().map(|home| real(&home));
    let mut all = working_folders(workspace, cwd, home.as_deref());
    // The environment tells commands to use these.
    let named = |variable: &str| std::env::var_os(variable).map(PathBuf::from).filter(|dir| dir.is_absolute());
    if let Some(output) = named("CARGO_TARGET_DIR") {
        // Cargo would create it, but it may not be allowed to.
        let _ = std::fs::create_dir_all(&output);
        all.push(real(&output));
    }
    // `/tmp` itself is always open, and private to the command under bubblewrap.
    all.extend(named("TMPDIR").map(|dir| real(&dir)).filter(|dir| dir != Path::new("/tmp")));
    outermost(all)
}

/// The workspace, the folder that the command runs in, and the repositories
/// that they are in. Git replaces files in all of a repository; it reports
/// success and keeps the old ones where it may not. Build tools write next to
/// the topmost project file.
fn working_folders(workspace: &Path, cwd: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    let mut all = Vec::new();
    for folder in [real(workspace), real(cwd)] {
        if let Some(Repository { top, data }) = Repository::around(&folder) {
            all.push(data);
            // For some the home folder is a repository, with their settings.
            if !home.is_some_and(|home| home.starts_with(&top)) {
                all.push(top);
            }
        }
        all.push(folder);
    }
    all
}

/// The folders that exist, without those that are inside another one.
fn outermost(mut all: Vec<PathBuf>) -> Vec<PathBuf> {
    all.retain(|dir| dir.is_dir());
    all.sort();
    all.dedup_by(|inner, outer| inner.starts_with(outer));
    all
}

fn real(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// A git repository as seen from one of its working folders.
struct Repository {
    /// The folder with its files.
    top: PathBuf,
    /// The folder with its index, commits and branches.
    data: PathBuf,
}

impl Repository {
    /// The repository that git uses in `folder`. A `.git` file can name any
    /// folder as the place of the data, and it may come with a download. So it
    /// only counts if the repository that it names agrees.
    fn around(folder: &Path) -> Option<Self> {
        let top = folder.ancestors().find(|dir| dir.join(".git").symlink_metadata().is_ok())?.to_path_buf();
        let git = top.join(".git");
        // Not `is_dir`, which follows links.
        if git.symlink_metadata().ok()?.is_dir() {
            return Some(Self { top, data: git });
        }
        let named = real(&top.join(read_short(&git)?.strip_prefix("gitdir:")?.trim()));
        // `git worktree add` notes in the repository where the new folder is.
        if let Some(data) = named.parent().filter(|dir| dir.ends_with("worktrees")).and_then(Path::parent) {
            if read_short(&named.join("gitdir")).is_some_and(|back| real(&named.join(back.trim())) == git) {
                return Some(Self { top, data: data.to_path_buf() });
            }
        }
        // A submodule has its data inside that of the repository around it.
        let outer = Self::around(top.parent()?)?;
        named.starts_with(&outer.data).then_some(Self { top, data: named })
    }
}

/// The text of a file that should hold no more than a path.
fn read_short(file: &Path) -> Option<String> {
    std::fs::metadata(file).ok().filter(|meta| meta.is_file() && meta.len() < 10_000)?;
    std::fs::read_to_string(file).ok()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn the_data_of_a_repository_is_found_from_each_of_its_working_folders() {
        let root = real(&std::env::temp_dir()).join(format!("tea_writable_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["plain", "repo/src", "repo/.git/worktrees/linked/modules/lib", "repo/.git/modules/lib", "repo/.tea/worktrees/t1/src"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let file = |path: &str, text: &str| {
            std::fs::create_dir_all(root.join(path).parent().unwrap()).unwrap();
            std::fs::write(root.join(path), text.replace("ROOT", root.to_str().unwrap())).unwrap();
        };
        file("linked/.git", "gitdir: ROOT/repo/.git/worktrees/linked\n");
        file("repo/.git/worktrees/linked/gitdir", "ROOT/linked/.git\n");
        // New versions of git can write relative paths here.
        file("repo/.tea/worktrees/t1/.git", "gitdir: ../../../.git/worktrees/t1\n");
        file("repo/.git/worktrees/t1/gitdir", "../../../.tea/worktrees/t1/.git\n");
        file("repo/lib/.git", "gitdir: ../.git/modules/lib\n");
        file("linked/lib/.git", "gitdir: ../../repo/.git/worktrees/linked/modules/lib\n");

        let writable = |workspace: &str, home: &str| -> Vec<String> {
            let folder = root.join(workspace);
            let folders = outermost(working_folders(&folder, &folder, Some(&root.join(home))));
            folders.iter().map(|dir| dir.strip_prefix(&root).unwrap().display().to_string()).collect()
        };
        assert_eq!(writable("plain", "home"), ["plain"]);
        assert_eq!(writable("repo", "home"), ["repo"]);
        assert_eq!(writable("repo/src", "home"), ["repo"]);
        assert_eq!(writable("linked", "home"), ["linked", "repo/.git"]);
        assert_eq!(writable("repo/lib", "home"), ["repo/.git/modules/lib", "repo/lib"]);
        assert_eq!(writable("linked/lib", "home"), ["linked/lib", "repo/.git/worktrees/linked/modules/lib"]);
        assert_eq!(writable("repo/.tea/worktrees/t1/src", "home"), ["repo/.git", "repo/.tea/worktrees/t1"]);
        // The home folder is the repository, or in it.
        assert_eq!(writable("repo/src", "repo"), ["repo/.git", "repo/src"]);
        assert_eq!(writable("repo/src", "repo/home"), ["repo/.git", "repo/src"]);
        assert_eq!(writable("repo", "repo"), ["repo"]);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
