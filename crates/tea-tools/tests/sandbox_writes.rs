//! Where commands may write under the Linux sandboxes, and where not.
//!
//! The folders are made below `target`: `/tmp` is open to every command, and a
//! test there would not notice a folder that is missing from the list.
#![cfg(target_os = "linux")]

use serde_json::{json, Value};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard};
use tea_protocol::{ToolCall, ToolResult};
use tea_tools::sandbox::{find_bwrap, landlock_supported};
use tea_tools::tool::ToolCtx;

/// The sandbox is chosen by environment variables, which all tests share.
static ENVIRONMENT: Mutex<()> = Mutex::new(());

struct Folder {
    path: PathBuf,
    before: Vec<(&'static str, Option<OsString>)>,
    _environment: MutexGuard<'static, ()>,
}

impl Folder {
    fn new(name: &str) -> Self {
        let environment = ENVIRONMENT.lock().unwrap_or_else(|broken| broken.into_inner());
        let before = ["TEA_SANDBOX", "TMPDIR", "CARGO_TARGET_DIR", "PATH"].map(|name| (name, std::env::var_os(name))).into();
        for name in ["TEA_SANDBOX", "TMPDIR", "CARGO_TARGET_DIR"] {
            std::env::remove_var(name);
        }
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("sandbox_{name}"));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self { path: std::fs::canonicalize(path).unwrap(), before, _environment: environment }
    }

    fn dir(&self, name: &str) -> PathBuf {
        let dir = self.path.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A repository of its own. Otherwise it would belong to the one around `target`,
    /// and commands may write to all of the repository that they run in.
    fn workspace(&self) -> PathBuf {
        let workspace = self.dir("workspace");
        std::fs::create_dir_all(workspace.join(".git")).unwrap();
        workspace
    }

    /// A repository with one commit that holds `packages/app/main.txt` and `a.txt`.
    fn repository(&self) -> PathBuf {
        let repo = self.dir("repo");
        std::fs::create_dir_all(repo.join("packages/app")).unwrap();
        std::fs::write(repo.join("packages/app/main.txt"), "app\n").unwrap();
        std::fs::write(repo.join("a.txt"), "a\n").unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["config", "user.name", "test"]);
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "start"]);
        repo
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        for (name, value) in self.before.drain(..) {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git").args(args).current_dir(dir).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Every sandbox that this host can enforce.
fn sandboxes() -> Vec<&'static str> {
    let mut all = Vec::new();
    if landlock_supported() {
        all.push("landlock");
    }
    if find_bwrap().is_some() {
        all.push("bwrap");
    }
    all
}

async fn run(workspace: &Path, tool: &str, args: Value) -> ToolResult {
    let mut ctx = ToolCtx::new(workspace, workspace.join(".tea/artifacts"));
    ctx.step_timeout_ms = 0;
    let registry = tea_tools::default_registry(ctx.artifact_dir.clone());
    registry.get(tool).unwrap().execute(&ToolCall { id: "t".into(), name: tool.into(), arguments: args }, &ctx).await
}

/// Run `command` in both tools that start commands.
async fn works(workspace: &Path, sandbox: &str, command: &str) {
    for (tool, args) in [("shell", json!({"command": command})), ("verify", json!({"commands": [command]}))] {
        let result = run(workspace, tool, args).await;
        assert!(!result.status.is_error(), "{sandbox}, {tool}: `{command}` in {}:\n{}", workspace.display(), result.preview);
    }
}

async fn is_refused(workspace: &Path, sandbox: &str, command: &str, file: &Path) {
    for (tool, args) in [("shell", json!({"command": command})), ("verify", json!({"commands": [command]}))] {
        let result = run(workspace, tool, args).await;
        assert!(result.status.is_error() && !file.exists(), "{sandbox}, {tool}: `{command}` in {} wrote {}", workspace.display(), file.display());
    }
}

/// The index and the commits of a linked worktree are in the repository that it
/// was made from, those of a folder in the repository are above the folder.
#[tokio::test(flavor = "current_thread")]
async fn git_can_record_changes_wherever_the_repository_is() {
    let t = Folder::new("git");
    let repo = t.repository();
    git(&repo, &["worktree", "add", "-q", "-b", "other", "../linked"]);
    for sandbox in sandboxes() {
        std::env::set_var("TEA_SANDBOX", sandbox);
        for workspace in [t.path.join("linked"), t.path.join("linked/packages/app"), repo.join("packages/app")] {
            works(&workspace, sandbox, "date +%N >> main.txt && git add main.txt && git commit -qm change").await;
            is_refused(&workspace, sandbox, &format!("echo x > '{}'", t.path.join("outside.txt").display()), &t.path.join("outside.txt")).await;
        }
        // The files of the repository that the linked worktree belongs to.
        is_refused(&t.path.join("linked/packages/app"), sandbox, &format!("echo x > '{}'", repo.join("b.txt").display()), &repo.join("b.txt")).await;
    }
}

/// When git may not replace a file above the folder that was opened, it keeps
/// the old one and reports success. The next commit would undo the change.
#[tokio::test(flavor = "current_thread")]
async fn a_subfolder_of_a_repository_can_switch_branches_and_build() {
    let t = Folder::new("branch");
    let repo = t.repository();
    git(&repo, &["checkout", "-qb", "other"]);
    std::fs::write(repo.join("a.txt"), "changed\n").unwrap();
    git(&repo, &["commit", "-qam", "other"]);
    for sandbox in sandboxes() {
        std::env::set_var("TEA_SANDBOX", sandbox);
        git(&repo, &["checkout", "-q", "main"]);
        let workspace = repo.join("packages/app");
        let switched = run(&workspace, "shell", json!({"command": "git checkout -q other && git status --porcelain"})).await;
        assert!(!switched.status.is_error(), "{sandbox}: {}", switched.preview);
        assert_eq!(std::fs::read_to_string(repo.join("a.txt")).unwrap(), "changed\n", "{sandbox}: {}", switched.preview);
        // `cargo` in a package of a workspace writes here.
        works(&workspace, sandbox, "mkdir -p ../../target/debug && echo x > ../../Cargo.lock && rm ../../Cargo.lock").await;
    }
}

/// Tea makes these copies for a task, and nobody else works in them.
#[tokio::test(flavor = "current_thread")]
async fn the_copy_of_a_task_is_writable_as_a_whole() {
    let t = Folder::new("task");
    let repo = t.repository();
    for sandbox in sandboxes() {
        std::env::set_var("TEA_SANDBOX", sandbox);
        let copy = repo.join("packages/app/.tea/worktrees").join(sandbox);
        git(&repo, &["worktree", "add", "-q", "-b", sandbox, copy.to_str().unwrap()]);
        let result = run(&copy.join("packages/app"), "shell", json!({"command": "git mv ../../a.txt ../../b.txt"})).await;
        assert!(!result.status.is_error() && copy.join("b.txt").is_file(), "{sandbox}: {}", result.preview);
        is_refused(&copy.join("packages/app"), sandbox, &format!("echo x > '{}'", repo.join("b.txt").display()), &repo.join("b.txt")).await;
    }
}

/// A `.git` file can name any folder, and it may come with a download.
#[tokio::test(flavor = "current_thread")]
async fn a_planted_git_file_opens_no_other_folder() {
    let t = Folder::new("planted");
    let other = t.repository().join(".git");
    std::fs::create_dir_all(other.join("worktrees/real")).unwrap();
    std::fs::write(other.join("worktrees/real/gitdir"), t.path.join("elsewhere/.git").to_str().unwrap()).unwrap();
    for (name, pointer) in [("direct", other.clone()), ("worktree", other.join("worktrees/real")), ("link", PathBuf::from("link"))] {
        let workspace = t.dir(name);
        std::fs::write(workspace.join(".git"), format!("gitdir: {}\n", pointer.display())).unwrap();
        std::os::unix::fs::symlink(&other, workspace.join("link")).unwrap();
    }
    // Its own data, with a pointer from there to the other repository.
    let workspace = t.dir("common");
    let data = workspace.join("data/worktrees/x");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(workspace.join(".git"), "gitdir: data/worktrees/x\n").unwrap();
    std::fs::write(data.join("gitdir"), workspace.join(".git").to_str().unwrap()).unwrap();
    std::fs::write(data.join("commondir"), other.to_str().unwrap()).unwrap();
    // The whole `.git` is a link.
    std::os::unix::fs::symlink(&other, t.dir("linked").join(".git")).unwrap();

    for sandbox in sandboxes() {
        std::env::set_var("TEA_SANDBOX", sandbox);
        for name in ["direct", "worktree", "link", "common", "linked"] {
            for workspace in [t.path.join(name), t.dir(&format!("{name}/src"))] {
                is_refused(&workspace, sandbox, &format!("echo x > '{}'", other.join("planted").display()), &other.join("planted")).await;
            }
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn a_command_in_a_subfolder_can_write_to_the_whole_workspace() {
    let t = Folder::new("subfolder");
    let workspace = t.workspace();
    std::fs::create_dir_all(workspace.join("web/src")).unwrap();
    for sandbox in sandboxes() {
        std::env::set_var("TEA_SANDBOX", sandbox);
        let built = run(&workspace, "shell", json!({"command": "pwd && mkdir -p ../../dist && echo x > ../../dist/app.js", "cwd": "web/src"})).await;
        assert!(!built.status.is_error() && built.preview.contains("web/src"), "{sandbox}: {}", built.preview);
        let outside = run(&workspace, "shell", json!({"command": "echo x > ../../../outside.txt", "cwd": "web/src"})).await;
        assert!(outside.status.is_error() && !t.path.join("outside.txt").exists(), "{sandbox}");
        std::fs::remove_dir_all(workspace.join("dist")).unwrap();
    }
}

/// Commands are told to use these folders by their environment.
#[tokio::test(flavor = "current_thread")]
async fn folders_for_temporary_files_and_build_output_are_writable() {
    let t = Folder::new("environment");
    let workspace = t.workspace();
    std::env::set_var("TMPDIR", t.dir("tmp"));
    std::env::set_var("CARGO_TARGET_DIR", t.path.join("build/output"));
    for sandbox in sandboxes() {
        std::env::set_var("TEA_SANDBOX", sandbox);
        works(&workspace, sandbox, "f=$(mktemp) && echo x > \"$f\" && mkdir -p \"$CARGO_TARGET_DIR/debug\"").await;
        works(&workspace, sandbox, "echo x > /dev/shm/tea_sandbox_test && rm /dev/shm/tea_sandbox_test").await;
        is_refused(&workspace, sandbox, "echo x > ../build/outside.txt", &t.path.join("build/outside.txt")).await;
    }
}

/// `cargo` and `rustc` move and link files from one folder to another all the
/// time. The first version of Landlock forbids it, and no rule can allow it.
#[tokio::test(flavor = "current_thread")]
async fn files_can_be_linked_into_another_folder_by_default() {
    let t = Folder::new("link");
    works(&t.path, "default", "mkdir -p a b && echo x > a/f && ln -f a/f b/f").await;
}

/// On some systems `bwrap` is installed but not allowed to create the
/// namespaces that it needs: in many containers, and on Ubuntu 24.04.
#[tokio::test(flavor = "current_thread")]
async fn commands_run_where_bubblewrap_is_not_allowed_to() {
    use std::os::unix::fs::PermissionsExt;
    let t = Folder::new("bwrap");
    let bin = t.dir("bin");
    std::fs::write(bin.join("bwrap"), "#!/bin/sh\necho 'bwrap: setting up uid map: Permission denied' >&2\nexit 1\n").unwrap();
    std::fs::set_permissions(bin.join("bwrap"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = std::env::var_os("PATH").unwrap();
    std::env::set_var("PATH", std::env::join_paths(std::iter::once(bin).chain(std::env::split_paths(&path))).unwrap());
    let by_default = run(&t.dir("workspace"), "shell", json!({"command": "echo it runs"})).await;
    std::env::set_var("TEA_SANDBOX", "bwrap");
    let on_request = run(&t.dir("workspace"), "shell", json!({"command": "echo it runs"})).await;
    assert!(by_default.preview.contains("it runs"), "{}", by_default.preview);
    assert!(on_request.status.is_error(), "a sandbox that was asked for is not left out: {}", on_request.preview);
}
