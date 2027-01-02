//! What a program really receives on Windows.
#![cfg(windows)]

use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use tea_runner::launch;

/// A folder with a space in its name and a batch file that prints what it got.
fn folder_with_tool(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tea launch {tag} {}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("tool.cmd"), "@echo off\r\necho 1=%1\r\necho 2=%2\r\n").unwrap();
    dir
}

fn lines(mut command: Command) -> Vec<String> {
    let out = command.output().unwrap();
    String::from_utf8_lossy(&out.stdout).lines().map(|l| l.trim_end().to_string()).collect()
}

#[test]
fn a_command_line_keeps_its_quotes() {
    let dir = folder_with_tool("line");
    let mut cmd = Command::new("cmd");
    cmd.raw_arg(launch::cmd_line(&format!("\"{}\" \"x y\" \"a&b\"", dir.join("tool.cmd").display())));
    assert_eq!(lines(cmd), [r#"1="x y""#, r#"2="a&b""#]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Node.js installs `npx` as `npx.cmd` next to a POSIX script without extension.
#[test]
fn a_tool_installed_as_a_batch_file_starts_by_its_bare_name() {
    let dir = folder_with_tool("path");
    std::fs::write(dir.join("tool"), "#!/bin/sh\n").unwrap();
    let old = std::env::var_os("PATH").unwrap_or_default();
    std::env::set_var("PATH", std::env::join_paths(std::iter::once(dir.clone()).chain(std::env::split_paths(&old))).unwrap());
    let mut cmd = Command::new(launch::program("tool"));
    cmd.args(["-y", "x & y"]);
    assert_eq!(lines(cmd), ["1=-y", r#"2="x & y""#]);
    let _ = std::fs::remove_dir_all(&dir);
}
