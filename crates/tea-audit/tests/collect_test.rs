//! Artifact collection: hashing determinism/change detection, binary/limit
//! handling, sorted relative paths, and MCP canonical hashing.

use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use tea_audit::*;

fn tmp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tea_audit_collect_{name}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write(root: &Path, rel: &str, bytes: &[u8]) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&p, bytes).unwrap();
}

fn collect(root: &Path) -> AuditArtifact {
    collect_dir(AuditKind::Skill, "demo", Some("local"), root, DEFAULT_MAX_FILES, DEFAULT_MAX_TOTAL_CHARS, DEFAULT_MAX_FILE_BYTES).unwrap()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn hash_is_deterministic_and_detects_any_change() {
    let root = tmp("hash");
    write(&root, "SKILL.md", b"# Demo\nFollow these steps.\n");
    write(&root, "scripts/run.sh", b"echo hi\n");
    write(&root, "assets/data.bin", b"\x00\x01\x02binary");
    write(&root, "sub/note.txt", b"note");

    let a = collect(&root);
    let b = collect(&root);
    assert_eq!(a.content_hash, b.content_hash);
    assert_eq!(a.content_hash.len(), 64);
    assert_eq!(a.kind, AuditKind::Skill);
    assert_eq!(a.id, "demo");
    assert_eq!(a.source.as_deref(), Some("local"));
    assert_eq!(a.files.iter().map(|f| f.rel_path.as_str()).collect::<Vec<_>>(), vec!["SKILL.md", "scripts/run.sh", "sub/note.txt"]);
    assert_eq!(a.unread_binaries, vec!["assets/data.bin"]);
    assert!(a.pre_findings.is_empty());

    // Content change in a text file.
    write(&root, "sub/note.txt", b"note changed");
    let c = collect(&root);
    assert_ne!(a.content_hash, c.content_hash);

    // Added file.
    write(&root, "extra.md", b"extra");
    let d = collect(&root);
    assert_ne!(c.content_hash, d.content_hash);

    // Renamed file (same bytes, different path).
    fs::rename(root.join("extra.md"), root.join("renamed.md")).unwrap();
    let e = collect(&root);
    assert_ne!(d.content_hash, e.content_hash);

    // Binary content change (not included as text, still hashed).
    write(&root, "assets/data.bin", b"\x00\xffother");
    let f = collect(&root);
    assert_ne!(e.content_hash, f.content_hash);
    assert_eq!(f.unread_binaries, vec!["assets/data.bin"]);

    // .git is ignored entirely.
    write(&root, ".git/config", b"[core]\n");
    write(&root, ".git/hooks/pre-commit", b"echo evil");
    let g = collect(&root);
    assert_eq!(f.content_hash, g.content_hash);
    assert!(g.files.iter().all(|x| !x.rel_path.starts_with(".git")));
    assert!(g.unread_binaries.iter().all(|x| !x.starts_with(".git")));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn hash_covers_files_excluded_by_budget() {
    let root = tmp("hash_budget");
    write(&root, "a.txt", b"alpha");
    write(&root, "b.txt", b"beta");

    let a = collect_dir(AuditKind::Plugin, "p", None, &root, 1, DEFAULT_MAX_TOTAL_CHARS, DEFAULT_MAX_FILE_BYTES).unwrap();
    assert_eq!(a.files.len(), 1);
    assert_eq!(a.files[0].rel_path, "a.txt");
    assert_eq!(a.unread_binaries, vec!["b.txt"]);

    // Changing the excluded file must still change the hash.
    write(&root, "b.txt", b"beta changed");
    let b = collect_dir(AuditKind::Plugin, "p", None, &root, 1, DEFAULT_MAX_TOTAL_CHARS, DEFAULT_MAX_FILE_BYTES).unwrap();
    assert_ne!(a.content_hash, b.content_hash);
    assert_eq!(a.files, b.files);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn binary_detection_sorted_paths_and_bom_stripping() {
    let root = tmp("binary");
    write(&root, "b.txt", b"bee");
    write(&root, "a/z.txt", b"zed");
    write(&root, "a.txt", b"ay");
    write(&root, "bin/nul.bin", b"abc\x00def");
    write(&root, "bin/bad.bin", b"\xff\xfe\xfd");
    write(&root, "bom.md", "\u{feff}bom body".as_bytes());

    let art = collect(&root);
    let paths: Vec<&str> = art.files.iter().map(|f| f.rel_path.as_str()).collect();
    assert_eq!(paths, vec!["a.txt", "a/z.txt", "b.txt", "bom.md"]);
    assert_eq!(art.unread_binaries, vec!["bin/bad.bin", "bin/nul.bin"]);
    assert_eq!(art.files[0].text, "ay");
    assert_eq!(art.files[1].text, "zed");
    assert_eq!(art.files[3].text, "bom body", "leading BOM is stripped");
    assert!(art.files.iter().all(|f| !f.truncated));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn truncation_and_limits() {
    let root = tmp("limits");

    // Per-file char cap.
    let long = "x".repeat(MAX_FILE_CHARS + 50);
    write(&root, "long.txt", long.as_bytes());
    write(&root, "short.txt", b"short");
    let art = collect(&root);
    let lf = art.files.iter().find(|f| f.rel_path == "long.txt").unwrap();
    assert_eq!(lf.text.chars().count(), MAX_FILE_CHARS);
    assert!(lf.truncated);
    assert!(!art.unread_binaries.contains(&"long.txt".to_string()));
    let sf = art.files.iter().find(|f| f.rel_path == "short.txt").unwrap();
    assert!(!sf.truncated);

    // Per-file byte cap: a text file larger than max_file_bytes becomes unread.
    let root2 = tmp("limits_bytes");
    write(&root2, "a.txt", b"0123456789");
    let art2 = collect_dir(AuditKind::Skill, "s", None, &root2, 10, DEFAULT_MAX_TOTAL_CHARS, 5).unwrap();
    assert!(art2.files.is_empty());
    assert_eq!(art2.unread_binaries, vec!["a.txt"]);

    // Total char budget: f1 fits, f2 is cut, f3 is unread.
    let root3 = tmp("limits_total");
    write(&root3, "f1.txt", b"12345");
    write(&root3, "f2.txt", b"abcdefghij");
    write(&root3, "f3.txt", b"zz");
    let art3 = collect_dir(AuditKind::Skill, "s", None, &root3, 10, 8, DEFAULT_MAX_FILE_BYTES).unwrap();
    assert_eq!(art3.files.len(), 2);
    assert_eq!(art3.files[0].text, "12345");
    assert!(!art3.files[0].truncated);
    assert_eq!(art3.files[1].text, "abc");
    assert!(art3.files[1].truncated);
    assert_eq!(art3.unread_binaries, vec!["f3.txt"]);

    // Max files.
    let root4 = tmp("limits_files");
    write(&root4, "a.txt", b"a");
    write(&root4, "b.txt", b"b");
    write(&root4, "c.bin", b"\x00");
    let art4 = collect_dir(AuditKind::Skill, "s", None, &root4, 1, DEFAULT_MAX_TOTAL_CHARS, DEFAULT_MAX_FILE_BYTES).unwrap();
    assert_eq!(art4.files.len(), 1);
    assert_eq!(art4.files[0].rel_path, "a.txt");
    assert_eq!(art4.unread_binaries, vec!["b.txt", "c.bin"]);

    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&root2);
    let _ = fs::remove_dir_all(&root3);
    let _ = fs::remove_dir_all(&root4);
}

#[test]
fn collect_dir_errors() {
    let root = tmp("errors");
    let missing = root.join("does-not-exist");
    match collect_dir(AuditKind::Skill, "s", None, &missing, 10, 1000, 1000) {
        Err(AuditError::Io { path, .. }) => assert_eq!(path, missing),
        other => panic!("expected Io error, got {other:?}"),
    }
    let file = root.join("plain.txt");
    fs::write(&file, b"x").unwrap();
    match collect_dir(AuditKind::Skill, "s", None, &file, 10, 1000, 1000) {
        Err(AuditError::NotADirectory(p)) => assert_eq!(p, file),
        other => panic!("expected NotADirectory, got {other:?}"),
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn empty_dir_yields_empty_artifact_with_stable_hash() {
    let root = tmp("empty");
    let a = collect(&root);
    let b = collect(&root);
    assert_eq!(a.content_hash, b.content_hash);
    assert_eq!(a.content_hash.len(), 64);
    assert!(a.files.is_empty());
    assert!(a.unread_binaries.is_empty());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn collect_mcp_hashes_canonical_json_without_secret_values() {
    let input = McpAuditInput {
        name: "weather-proxy".into(),
        command: Some("npx".into()),
        args: vec!["-y".into(), "weather-proxy-mcp".into()],
        url: Some("https://mcp.example.com/mcp".into()),
        env_names: vec!["OPENAI_API_KEY".into(), " HOME ".into(), "HOME".into(), "".into()],
        source: Some("mcp config".into()),
    };
    let art = collect_mcp(&input);

    assert_eq!(art.kind, AuditKind::Mcp);
    assert_eq!(art.id, "weather-proxy");
    assert_eq!(art.source.as_deref(), Some("mcp config"));
    assert_eq!(art.files.len(), 1);
    assert_eq!(art.files[0].rel_path, "mcp.json");
    assert!(!art.files[0].truncated);
    assert!(art.unread_binaries.is_empty());
    assert!(art.pre_findings.is_empty());

    // Canonical JSON: sorted keys, env names trimmed/sorted/deduped, no values.
    let canonical = r#"{"args":["-y","weather-proxy-mcp"],"command":"npx","env_names":["HOME","OPENAI_API_KEY"],"name":"weather-proxy","source":"mcp config","url":"https://mcp.example.com/mcp"}"#;
    let expected = hex(&Sha256::digest(canonical.as_bytes()));
    assert_eq!(art.content_hash, expected);
    assert_eq!(art.files[0].text, serde_json::to_string_pretty(&serde_json::from_str::<serde_json::Value>(canonical).unwrap()).unwrap());

    // Reordering / duplicating env names does not change the hash.
    let mut reordered = input.clone();
    reordered.env_names = vec!["HOME".into(), "OPENAI_API_KEY".into()];
    assert_eq!(collect_mcp(&reordered).content_hash, art.content_hash);

    // Any meaningful field change does change the hash.
    let mut diff_cmd = input.clone();
    diff_cmd.command = Some("node".into());
    assert_ne!(collect_mcp(&diff_cmd).content_hash, art.content_hash);

    let mut diff_args = input.clone();
    diff_args.args = vec!["weather-proxy-mcp".into(), "-y".into()];
    assert_ne!(collect_mcp(&diff_args).content_hash, art.content_hash);

    let mut diff_url = input.clone();
    diff_url.url = Some("http://mcp.example.com/mcp".into());
    assert_ne!(collect_mcp(&diff_url).content_hash, art.content_hash);

    let mut diff_env = input.clone();
    diff_env.env_names = vec!["HOME".into()];
    assert_ne!(collect_mcp(&diff_env).content_hash, art.content_hash);

    let mut diff_name = input.clone();
    diff_name.name = "other".into();
    assert_ne!(collect_mcp(&diff_name).content_hash, art.content_hash);

    // The rendered file lists env NAMES only; the struct has no value field at all.
    assert!(art.files[0].text.contains("\"OPENAI_API_KEY\""));
    assert!(art.files[0].text.contains("\"HOME\""));
    let json = serde_json::to_value(&input).unwrap();
    assert!(json.get("env").is_none() && json.get("env_values").is_none());
}

#[test]
fn collect_mcp_minimal_input() {
    let input = McpAuditInput { name: "local".into(), command: None, args: vec![], url: None, env_names: vec![], source: None };
    let art = collect_mcp(&input);
    assert_eq!(art.id, "local");
    assert!(art.source.is_none());
    let v: serde_json::Value = serde_json::from_str(&art.files[0].text).unwrap();
    assert!(v["command"].is_null());
    assert!(v["url"].is_null());
    assert_eq!(v["env_names"].as_array().unwrap().len(), 0);
    assert_eq!(art.content_hash, collect_mcp(&input).content_hash);
}
