//! Property tests for MCP tool-name sanitization (INV-R-34) and OAuth/PKCE
//! helpers. No proptest-regressions files persisted.

use proptest::prelude::*;
use tea_mcp::oauth::{base64url, pkce_challenge};
use tea_mcp::{full_tool_name, unique_tool_name_with};

fn prop_cfg() -> ProptestConfig {
    ProptestConfig { cases: 64, max_shrink_iters: 4_096, max_shrink_time: 2_000, failure_persistence: None, ..ProptestConfig::default() }
}

fn is_tool_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

proptest! {
    #![proptest_config(prop_cfg())]

    // INV-R-34: the model-facing name is always of the shape
    // `mcp__<safe>__<safe>` with only provider-safe characters.
    #[test]
    fn prop_full_tool_name_is_always_well_formed(server in any::<String>(), tool in any::<String>()) {
        let name = full_tool_name(&server, &tool);
        prop_assert!(name.starts_with("mcp__"), "{name:?}");
        prop_assert!(name.chars().all(is_tool_name_char), "only [A-Za-z0-9_-] allowed: {name:?}");
        let rest = &name["mcp__".len()..];
        let sep = rest.find("__");
        prop_assert!(sep.is_some(), "server/tool separator present: {name:?}");
        // Both components are non-empty (empty input sanitizes to `x`).
        prop_assert!(!rest.is_empty());
        prop_assert!(name.len() <= 4 + server.chars().count() + 2 + tool.chars().count() * 4 + 8);
    }

    #[test]
    fn prop_base64url_is_unpadded_url_safe(bytes in prop::collection::vec(any::<u8>(), 0..64)) {
        let enc = base64url(&bytes);
        prop_assert!(!enc.contains('=') && !enc.contains('+') && !enc.contains('/'), "url-safe, unpadded: {enc}");
        prop_assert!(enc.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'));
        prop_assert_eq!(enc.len(), (bytes.len() * 4).div_ceil(3), "unpadded base64 length");
        if bytes.is_empty() {
            prop_assert!(enc.is_empty());
        }
    }
}

/// Documented INV-R-34 counterexample (non-injective sanitization): different
/// (server, tool) pairs collide to one model-facing name. `sync_tools` skips a
/// duplicate name, so the second tool becomes unreachable and is dropped
/// without a warning.
#[test]
fn inv_r_34_sanitization_collides_for_dotted_vs_underscored_names() {
    assert_eq!(full_tool_name("a.b", "search"), full_tool_name("a_b", "search"));
    assert_eq!(full_tool_name("github", "issues.list"), full_tool_name("github", "issues_list"));
    assert_eq!(full_tool_name("my server", "x"), full_tool_name("my/server", "x"));
}

/// INV-R-34: the registry-aware naming used by `sync_tools` gives colliding
/// (server, tool) pairs distinct model-facing names instead of dropping one.
#[test]
fn inv_r_34_unique_tool_name_is_injective_with_taken() {
    let mut taken = std::collections::HashSet::new();
    for &(server, tool) in &[("a.b", "search"), ("a_b", "search"), ("a.b", "issues.list"), ("a.b", "issues_list"), ("a__b", "c"), ("a", "b__c")] {
        let name = unique_tool_name_with(server, tool, |candidate| taken.contains(candidate));
        assert!(taken.insert(name.clone()), "distinct pairs must get distinct names: {server}/{tool} -> {name}");
        assert!(name.starts_with("mcp__") && name.chars().all(is_tool_name_char), "{name}");
    }
    assert!(taken.iter().any(|n| n.starts_with("mcp__a_b__search-")), "suffix-based disambiguation: {taken:?}");
}

#[test]
fn pkce_challenge_is_deterministic_and_sha256_sized() {
    let v = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"; // RFC 7636 Appendix B verifier
    let c = pkce_challenge(v);
    assert_eq!(c.len(), 43, "base64url(SHA-256) without padding is 43 chars");
    assert_eq!(c, "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM", "RFC 7636 test vector");
    assert_eq!(pkce_challenge(v), c);
    assert!(!c.contains('=') && !c.contains('+') && !c.contains('/'));
    assert_ne!(pkce_challenge("another-verifier"), c);
}

/// INV-R-07 counterexample (requires the opt-in `--counter-file` mode of the
/// fake MCP server): a `tools/call` that times out after the server already
/// performed its side effect is retried after an automatic restart, so the
/// side effect happens twice. The assertion states the TRUE invariant.
#[tokio::test]
async fn inv_r_07_tools_call_executes_at_most_once_on_timeout() {
    use tea_mcp::{McpServerConfig, McpSession};
    let dir = std::env::temp_dir().join(format!(
        "tea_mcp_inv_r_07_{}_{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let counter = dir.join("counter.log");
    let cfg = McpServerConfig {
        name: "counter".into(),
        command: env!("CARGO_BIN_EXE_tea-fake-mcp").into(),
        args: vec!["--counter-file".into(), counter.to_string_lossy().into_owned()],
        url: None,
        headers: Default::default(),
        oauth: None,
        timeout_ms: Some(250),
        allow_tools: None,
        env: Default::default(),
        inherit_env: false,
        pass_env: vec![],
        cwd: None,
    };
    let session = McpSession::connect(&cfg).await.expect("connect");
    let res = session.client.call_tool("bump_and_sleep", serde_json::json!({"ms": 700})).await;
    let count = std::fs::read_to_string(&counter).map(|s| s.lines().count()).unwrap_or(0);
    // TRUE invariant: the requested tool call must have executed at most once.
    assert_eq!(count, 1, "tools/call executed {count} times; client result: {res:?}");
    session.shutdown().await;
    let _ = std::fs::remove_dir_all(&dir);
}
