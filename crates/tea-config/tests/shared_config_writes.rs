//! Every desktop conversation is its own `te` process, and all of them change
//! the files in one config directory. Threads stand in for processes here: the
//! lock belongs to the open file, so they exclude each other the same way.

use std::path::{Path, PathBuf};
use std::sync::Barrier;
use tea_config::cua::{grant_app, load_cua_config_in, update_cua_config_in};
use tea_config::mcp_config::{load_user_mcp_config, upsert_mcp_server};
use tea_config::{add_grant, grants_for_workspace, revoke_grants_for_workspace, GrantRecord, McpServerEntry};

const ROUNDS: usize = 30;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str, round: usize) -> Self {
        let dir = std::env::temp_dir().join(format!("tea_shared_config_{tag}_{}_{round}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("project")).unwrap();
        std::fs::create_dir_all(dir.join("other project")).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn grant(workspace: &Path, resource: &str) -> GrantRecord {
    GrantRecord {
        workspace: workspace.display().to_string(),
        action: "shell.exec".into(),
        resource: resource.into(),
        tool: "shell".into(),
        created_at: String::new(),
        expires_at: None,
    }
}

/// Runs `job(0)`, `job(1)`, … at the same moment.
fn at_once(count: usize, job: impl Fn(usize) + Sync) {
    let start = Barrier::new(count);
    std::thread::scope(|scope| {
        for i in 0..count {
            let (start, job) = (&start, &job);
            scope.spawn(move || {
                start.wait();
                job(i);
            });
        }
    });
}

#[test]
fn grants_added_at_the_same_time_are_all_kept() {
    for round in 0..ROUNDS {
        let dir = TempDir::new("add", round);
        let project = dir.0.join("project");
        at_once(4, |i| assert!(add_grant(&dir.0, &grant(&project, &format!("command {i}"))).unwrap()));
        assert_eq!(grants_for_workspace(&dir.0, &project).len(), 4, "round {round}");
    }
}

#[test]
fn a_revoked_grant_does_not_come_back() {
    for round in 0..ROUNDS {
        let dir = TempDir::new("revoke", round);
        let (project, other) = (dir.0.join("project"), dir.0.join("other project"));
        add_grant(&dir.0, &grant(&project, "rm -rf build")).unwrap();
        at_once(2, |i| match i {
            0 => assert!(add_grant(&dir.0, &grant(&other, "git push")).unwrap()),
            _ => assert_eq!(revoke_grants_for_workspace(&dir.0, &project).unwrap(), 1),
        });
        assert!(grants_for_workspace(&dir.0, &project).is_empty(), "round {round}");
    }
}

#[test]
fn mcp_servers_and_app_grants_saved_at_the_same_time_are_all_kept() {
    for round in 0..ROUNDS {
        let dir = TempDir::new("mcp", round);
        at_once(4, |i| {
            upsert_mcp_server(&dir.0, &McpServerEntry { name: format!("server-{i}"), command: "npx".into(), ..Default::default() }).unwrap();
            update_cua_config_in(&dir.0, |cfg| grant_app(cfg, &format!("app-{i}"), "app", "1:1", "allow")).unwrap();
        });
        assert_eq!(load_user_mcp_config(&dir.0).unwrap().servers.len(), 4, "round {round}");
        assert_eq!(load_cua_config_in(&dir.0).app_grants.len(), 4, "round {round}");
    }
}
