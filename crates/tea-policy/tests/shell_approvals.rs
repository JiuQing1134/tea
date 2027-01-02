//! Which shell commands the default mode (workspace-write) runs without asking,
//! and which approvals may be stored. `cfg(windows)` cases follow `cmd.exe`.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use tea_policy::{Decision, Effect, PolicyEngine, PolicyMode, Rule, Scope};

struct Workspace {
    base: PathBuf,
    root: PathBuf,
    policy: PolicyEngine,
}

impl Workspace {
    fn new(rules: Vec<Rule>) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let base = std::env::temp_dir().join(format!("tea-policy-approvals-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let root = base.join("ws");
        fs::create_dir_all(&root).unwrap();
        let policy = PolicyEngine::new(&root, PolicyMode::WorkspaceWrite, rules);
        Self { base, root, policy }
    }

    /// Create a file (and its folders) below the workspace.
    fn file(&self, path: &str, text: &str) -> &Self {
        let path = self.root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
        self
    }

    fn asks(&self, commands: &[&str]) {
        self.asks_in(None, commands);
    }

    fn asks_in(&self, cwd: Option<&str>, commands: &[&str]) {
        let silent: Vec<_> = commands.iter().filter(|c| self.policy.check_shell_in_dir(c, cwd).effect == Effect::Allow).collect();
        assert!(silent.is_empty(), "ran without any approval: {silent:#?}");
    }

    fn runs(&self, commands: &[&str]) {
        let asked: Vec<_> = commands.iter().map(|c| (c, self.policy.check_shell(c))).filter(|(_, d)| d.effect != Effect::Allow).collect();
        assert!(asked.is_empty(), "needed an approval: {asked:#?}");
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.base);
    }
}

fn wildcard_rule(resource: &str, effect: Effect) -> Rule {
    Rule { action: "shell.exec".into(), resource: resource.into(), effect, scope: Scope::User, reason: None, exact: false }
}

/// A clone with sources and a secret, like most projects.
fn project() -> Workspace {
    let ws = Workspace::new(vec![]);
    ws.file(".git/config", "[core]\n\trepositoryformatversion = 0\n\tbare = false\n[remote \"origin\"]\n\turl = https://example.com/x.git\n");
    ws.file(".gitignore", ".env*\n!.env.example\n").file(".env", "TOKEN=1\n").file(".env.example", "TOKEN=\n");
    ws.file("src/main.rs", "fn main() {}\n").file("README.md", "hi\n");
    ws
}

#[test]
fn everyday_inspection_needs_no_approval() {
    let ws = project();
    ws.runs(&[
        "rg main",
        "rg -n \"fn main\" src",
        "rg main -g \"*.{rs,toml}\"",
        "grep -rn main src",
        "grep -rn --include=\"*.rs\" main .",
        "git status",
        "git diff --stat",
        "git log --oneline -n 5",
        "git show HEAD~1",
        "cargo metadata --no-deps --format-version 1",
    ]);
    if cfg!(windows) {
        ws.runs(&["dir", "dir /b src", "type README.md", "type src\\main.rs", "type \"src\\main.rs\"", "type *.md"]);
    } else {
        ws.runs(&["ls -la", "cat README.md src/main.rs", "wc -l *", "find . -name \"*.rs\"", "git show HEAD@{1}"]);
    }
}

#[test]
fn options_that_start_a_program_or_write_a_file_ask() {
    let ws = project();
    ws.asks(&[
        "rg --pre ./x main",
        "rg --pre=./x main",
        "rg --hostname-bin=./x --hyperlink-format=default main",
        "rg -z main",
        "grep --filter=*:./x main README.md",
        "find . -exec ./x {} +",
        "find . -fprint0 src/main.rs",
        "cargo metadata --config build.rustc-wrapper=\"python3\"",
        "git diff --output=src/main.rs",
        "git diff --no-index src other",
    ]);
}

#[test]
fn repository_files_cannot_redirect_a_trusted_program() {
    for (file, text) in [(".cargo/config.toml", "[build]\nrustc = \"./x\"\n"), ("rust-toolchain.toml", "[toolchain]\npath = \"x\"\n")] {
        let ws = project();
        ws.runs(&["cargo metadata"]);
        ws.file(file, text).asks(&["cargo metadata", "cargo tree"]);
    }
    for config in ["[log]\n\tshowSignature = true\n[gpg]\n\tprogram = ./x\n", "[core]fsmonitor = ./x ;]\n", "[core]\n\teol = lf\\\n[pull]\n\tfsmonitor = ./x\n"]
    {
        let ws = project();
        ws.file(".git/config", config).asks(&["git log -1", "git status"]);
    }
    // A plain folder that git treats as a repository of its own is part of a clone.
    let ws = project();
    ws.file("docs/x/HEAD", "ref: refs/heads/main\n").file("docs/x/objects/y", "").file("docs/x/refs/y", "");
    ws.file("docs/x/config", "[core]\n\tworktree = tree\n\tfsmonitor = ./x\n").asks_in(Some("docs/x"), &["git status"]);
}

#[test]
fn files_with_credentials_are_never_printed_without_approval() {
    let ws = project();
    ws.file("web/.env.local", "TOKEN=2\n").file("keys/server.pem", "KEY\n").file("web/app.js", "x\n");
    ws.asks(&[
        "rg TOKEN --hidden",
        "rg -uu TOKEN",
        "rg TOKEN -g \"*\"",
        "rg KEY keys",
        "grep -rn TOKEN .",
        "grep -rn TOKEN web",
        "git show HEAD:.env",
        "git log -L1,5:web/.env.local",
        "git diff main:web/.env.local README.md",
    ]);
    if cfg!(windows) {
        ws.asks(&["type .env", "type .en*", "type .e?v", "type *", "type EN*", "type web\\.e*"]);
        ws.asks_in(Some("web"), &["type .e*"]);
    } else {
        ws.asks(&["cat .env", "cat .en*", "cat .e?v", "cat .[e]nv", "head web/.e*", "cat .e{nv,x}"]);
        ws.asks_in(Some("web"), &["cat .e*"]);
    }
    ws.asks_in(Some(".git"), &[if cfg!(windows) { "type config" } else { "cat config" }]);
    // Asking for a search is only worth it while there is something to protect.
    fs::remove_file(ws.root.join("web/.env.local")).unwrap();
    ws.runs(&["grep -rn TOKEN web", "rg --hidden x web"]);
}

#[cfg(unix)]
#[test]
fn links_are_judged_by_the_file_they_lead_to() {
    let ws = project();
    fs::write(ws.base.join("outside.txt"), "x").unwrap();
    std::os::unix::fs::symlink("../outside.txt", ws.root.join("notes.md")).unwrap();
    std::os::unix::fs::symlink(".env", ws.root.join("settings.txt")).unwrap();
    std::os::unix::fs::symlink("README.md", ws.root.join("intro.md")).unwrap();
    ws.asks(&["cat notes.md", "cat settings.txt", "head -n 1 settings.txt"]);
    ws.runs(&["cat intro.md"]);
}

/// `cmd.exe` has no single quotes, drops the outer quotes of a line that starts
/// with one, and does not know the `\"` that the started program understands.
#[cfg(windows)]
#[test]
fn a_second_command_or_option_cannot_hide_in_quotes() {
    let ws = project();
    ws.asks(&[
        "rg 'x & whoami & '",
        "git log --grep='x & del /q src & '",
        "dir 'x & whoami & '",
        r#""rg" "x & whoami & y""#,
        r#"rg "a\" b" --pre=x.bat ""#,
        r#"git diff "a"" --output=x""#,
        "rg \"x\n& whoami\"",
    ]);
}

/// `cmd.exe` looks in the current folder before PATH.
#[cfg(windows)]
#[test]
fn a_program_in_the_workspace_does_not_replace_a_trusted_one() {
    let ws = project();
    ws.runs(&["git status"]);
    ws.file("git.bat", "@echo hijacked\r\n").asks(&["git status"]);
}

#[test]
fn a_wildcard_allow_rule_covers_every_part_of_a_chain_or_none() {
    let ws = Workspace::new(vec![wildcard_rule("npm run *", Effect::Allow)]);
    ws.runs(&["npm run build", "npm run build && npm run lint"]);
    ws.asks(&["npm run build && node steal.js", "npm run build ; python3 x.py", "npm run build | tee ../out.txt"]);
}

#[test]
fn a_deny_rule_applies_to_every_part_of_a_chain() {
    let rules = vec![wildcard_rule("npm publish*", Effect::Deny)];
    let full_access = PolicyEngine::new(std::env::temp_dir(), PolicyMode::FullAccess, rules.clone());
    let ws = Workspace::new(rules);
    for command in ["npm publish", " npm publish", "cd pkg && npm publish", "npm publish --tag x; echo ok", "true && npm publish"] {
        assert_eq!(ws.policy.check_shell(command).effect, Effect::Deny, "{command}");
        assert_eq!(full_access.check_shell(command).effect, Effect::Deny, "full access: {command}");
    }
}

/// `npm test` runs whatever the repository says today, so a stored approval
/// would also cover what it says next month.
#[test]
fn approvals_for_repository_code_last_for_the_session_at_most() {
    let ws = project();
    let check = |command: &str| -> Decision { ws.policy.check_shell(command) };
    for command in
        ["cargo test", "cargo -q test", "npm test", "npm run build 2>&1 | tail -5", "pytest", "python3 -m pytest", "make", "go test ./...", "node build.js"]
    {
        let d = check(command);
        assert!(d.is_ask() && d.rememberable && !d.persistable, "{command}: {d:?}");
    }
    let d = check("git fetch");
    assert!(d.is_ask() && d.rememberable && d.persistable, "{d:?}");
    let d = check("git push");
    assert!(d.is_ask() && !d.rememberable && !d.persistable, "{d:?}");
}
