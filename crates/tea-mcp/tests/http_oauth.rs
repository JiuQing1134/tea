//! End-to-end tests for the MCP Streamable HTTP transport (JSON + SSE
//! responses, session id reuse, session-expired re-init, circuit breaker),
//! `notifications/tools/list_changed` hot updates (stdio + HTTP GET SSE), and
//! OAuth 2.1 (discovery → dynamic registration → PKCE authorize → token cache
//! → refresh) against `tea-fake-mcp --http [--oauth]`.

use serde_json::json;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tea_mcp::{McpOAuthConfig, McpServerConfig, McpSession, Opener};
use tea_protocol::{ToolCall, ToolStatus};
use tea_tools::tool::{ToolCtx, ToolRegistry};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

struct FakeHttp {
    child: Child,
    url: String,
}

impl FakeHttp {
    async fn start(oauth: bool) -> FakeHttp {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_tea-fake-mcp"));
        cmd.args(["--http", "127.0.0.1:0"]);
        if oauth {
            cmd.arg("--oauth");
        }
        cmd.stdout(Stdio::piped()).stderr(Stdio::inherit()).kill_on_drop(true);
        let mut child = cmd.spawn().expect("spawn tea-fake-mcp --http");
        let stdout = child.stdout.take().expect("stdout piped");
        let mut lines = BufReader::new(stdout).lines();
        let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
            .await
            .expect("fake server startup timeout")
            .expect("read startup line")
            .expect("startup line present");
        let addr = line.strip_prefix("LISTENING ").unwrap_or_else(|| panic!("unexpected startup line: {line:?}")).trim().to_string();
        FakeHttp { child, url: format!("http://{addr}/mcp") }
    }

    fn cfg(&self, name: &str, timeout_ms: u64, oauth: Option<McpOAuthConfig>) -> McpServerConfig {
        McpServerConfig {
            name: name.into(),
            command: String::new(),
            args: vec![],
            url: Some(self.url.clone()),
            headers: Default::default(),
            oauth,
            timeout_ms: Some(timeout_ms),
            allow_tools: None,
            env: Default::default(),
            inherit_env: false,
            pass_env: vec![],
            cwd: None,
        }
    }

    async fn stop(mut self) {
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
    }
}

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("tea_mcp_http_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

const PRE_TRIGGER_TOOLS: [&str; 8] = ["echo", "fail", "slow", "was_ping_answered", "die", "trigger_list_changed", "drop_session", "big"];

async fn wait_until<F: FnMut() -> bool>(mut cond: F, timeout: Duration, label: &str) {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if cond() {
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("timed out waiting for {label}");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn http_connect_json_sse_calls_and_shutdown() {
    let server = FakeHttp::start(false).await;
    let session = McpSession::connect(&server.cfg("web", 5000, None)).await.expect("http connect");
    assert_eq!(session.name, "web");
    let tools = session.tools();
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, PRE_TRIGGER_TOOLS, "paginated tools/list over HTTP");
    assert_eq!(session.server_info.as_ref().and_then(|v| v.get("name")).and_then(|v| v.as_str()), Some("fake-mcp"));
    assert!(session.client.restart_count() == 0, "no re-init should be needed for a healthy HTTP session");

    // `echo` is answered as application/json; the other calls as SSE streams.
    assert_eq!(session.client.call_tool("echo", json!({"text": "hi"})).await.unwrap(), "echo: hi");
    assert_eq!(session.client.call_tool("big", json!({"n": 12})).await.unwrap(), "xxxxxxxxxxxx");
    assert_eq!(
        session.client.call_tool("was_ping_answered", json!({})).await.unwrap(),
        "yes",
        "client must answer the server→client ping received inside the initialize SSE stream"
    );
    let err = session.client.call_tool("fail", json!({})).await.unwrap_err();
    assert!(err.contains("boom"), "{err}");
    let err = session.client.call_tool("nope", json!({})).await.unwrap_err();
    assert!(err.contains("unknown tool") && err.contains("-32602"), "{err}");

    let reg_dir = temp_dir("http_reg");
    let mut reg = tea_tools::default_registry(reg_dir.join("artifacts"));
    let registered = session.register_tools(&mut reg);
    assert_eq!(
        registered,
        vec![
            "mcp__web__echo",
            "mcp__web__fail",
            "mcp__web__slow",
            "mcp__web__was_ping_answered",
            "mcp__web__die",
            "mcp__web__trigger_list_changed",
            "mcp__web__drop_session",
            "mcp__web__big"
        ]
    );
    let spec = reg.get("mcp__web__echo").expect("registered").spec();
    assert!(spec.description.contains("[MCP web/echo]") && spec.description.contains("untrusted"), "{}", spec.description);

    session.shutdown().await;
    let err = session.client.call_tool("echo", json!({"text": "x"})).await.unwrap_err();
    assert!(err.contains("not running"), "{err}");
    assert!(session.client.is_closed().await);
    let _ = std::fs::remove_dir_all(&reg_dir);
    server.stop().await;
}

#[tokio::test]
async fn http_without_oauth_config_reports_401_clearly() {
    let server = FakeHttp::start(true).await;
    let err = McpSession::connect(&server.cfg("locked", 1500, None)).await.err().expect("401 without oauth config must fail");
    assert!(err.contains("requires authorization") && err.contains("HTTP 401"), "{err}");
    assert!(err.contains("WWW-Authenticate") && err.contains("resource_metadata"), "{err}");
    server.stop().await;
}

#[tokio::test]
async fn http_session_expiry_reinitializes_and_circuit_breaker_opens() {
    let server = FakeHttp::start(false).await;
    let session = McpSession::connect(&server.cfg("exp", 5000, None)).await.expect("connect");
    assert_eq!(session.client.call_tool("drop_session", json!({})).await.unwrap(), "dropped");
    // The next request gets HTTP 404 → one automatic re-initialize + retry.
    let ok = session.client.call_tool("echo", json!({"text": "after 404"})).await;
    assert_eq!(ok.unwrap(), "echo: after 404", "session-expired request must succeed after re-init");
    assert!(session.client.restart_count() >= 1, "HTTP re-initialize must be recorded");
    session.shutdown().await;

    // Circuit breaker over HTTP: every `slow` call exceeds the 250 ms request
    // timeout (each request: timeout → re-init, no replay because tools/call
    // is non-idempotent). After 3 consecutive failures the next request fails
    // fast with "circuit open".
    let session2 = McpSession::connect(&server.cfg("breaker", 250, None)).await.expect("connect breaker");
    let mut last_err = String::new();
    for i in 0..tea_mcp::BREAKER_THRESHOLD {
        let err = session2.client.call_tool("slow", json!({"ms": 1200})).await.unwrap_err();
        assert!(err.contains("timed out"), "failure #{i}: {err}");
        last_err = err;
    }
    assert!(last_err.contains("timed out"), "{last_err}");
    let t0 = std::time::Instant::now();
    let err = session2.client.call_tool("echo", json!({"text": "fast-fail"})).await.unwrap_err();
    assert!(err.contains("circuit open"), "{err}");
    assert!(t0.elapsed().as_millis() < 200, "circuit-open failure must be immediate: {:?}", t0.elapsed());
    session2.shutdown().await;
    server.stop().await;
}

#[tokio::test]
async fn http_tools_list_changed_hot_updates_shared_registry() {
    let server = FakeHttp::start(false).await;
    let session = Arc::new(McpSession::connect(&server.cfg("web", 5000, None)).await.expect("connect"));
    let dir = temp_dir("http_watch");
    let reg: ToolRegistry = {
        let mut r = tea_tools::default_registry(dir.join("artifacts"));
        let registered = session.register_tools(&mut r);
        assert_eq!(registered.len(), PRE_TRIGGER_TOOLS.len());
        r
    };
    assert!(reg.get("mcp__web__late_tool").is_none());
    session.start_tool_watch(reg.clone());

    // The tool waits briefly for the GET SSE stream to be subscribed before notifying.
    let msg = session.client.call_tool("trigger_list_changed", json!({})).await.unwrap();
    assert!(msg.contains("list_changed triggered"), "{msg}");

    let reg_probe = reg.clone();
    wait_until(move || reg_probe.get("mcp__web__late_tool").is_some(), Duration::from_secs(3), "late_tool to be hot-registered").await;
    let names = session.tools();
    assert!(names.iter().any(|t| t.name == "late_tool"), "{names:?}");
    assert!(names.iter().any(|t| t.name == "echo"), "existing tools remain");
    assert!(reg.get("mcp__web__echo").is_some(), "existing registration retained");
    assert!(session.client.restart_count() == 0, "list_changed must not restart the session");

    // The hot-registered tool is callable through the shared registry.
    let ctx = ToolCtx::new(&dir, dir.join("artifacts"));
    let call = ToolCall { id: "c1".into(), name: "mcp__web__late_tool".into(), arguments: json!({}) };
    let r = reg.get("mcp__web__late_tool").unwrap().execute(&call, &ctx).await;
    assert_eq!(r.status, ToolStatus::Ok, "{}", r.preview);
    assert_eq!(r.preview, "late");

    session.shutdown().await;
    drop(session);
    let _ = std::fs::remove_dir_all(&dir);
    server.stop().await;
}

#[tokio::test]
async fn stdio_tools_list_changed_hot_updates_shared_registry() {
    let cfg = McpServerConfig {
        name: "sfa".into(),
        command: env!("CARGO_BIN_EXE_tea-fake-mcp").into(),
        args: vec![],
        url: None,
        headers: Default::default(),
        oauth: None,
        timeout_ms: Some(5000),
        allow_tools: None,
        env: Default::default(),
        inherit_env: false,
        pass_env: vec![],
        cwd: None,
    };
    let session = Arc::new(McpSession::connect(&cfg).await.expect("stdio connect"));
    let dir = temp_dir("stdio_watch");
    let reg = {
        let mut r = tea_tools::default_registry(dir.join("artifacts"));
        let registered = session.register_tools(&mut r);
        assert_eq!(registered.len(), PRE_TRIGGER_TOOLS.len());
        r
    };
    assert!(reg.get("mcp__sfa__late_tool").is_none());
    session.start_tool_watch(reg.clone());
    let msg = session.client.call_tool("trigger_list_changed", json!({})).await.unwrap();
    assert_eq!(msg, "list_changed sent");
    let reg_probe = reg.clone();
    wait_until(move || reg_probe.get("mcp__sfa__late_tool").is_some(), Duration::from_secs(3), "late_tool to be hot-registered (stdio)").await;
    assert!(session.tools().iter().any(|t| t.name == "late_tool"));
    session.shutdown().await;
    drop(session);
    let _ = std::fs::remove_dir_all(&dir);
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn simulated_browser(counter: Arc<AtomicUsize>) -> Opener {
    Arc::new(move |url: &str| {
        counter.fetch_add(1, Ordering::SeqCst);
        let url = url.to_string();
        // Simulated browser: follow the 302 from /authorize to the localhost callback.
        tokio::spawn(async move {
            let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::limited(5)).build().expect("browser http client");
            let _ = client.get(&url).send().await;
        });
    })
}

#[tokio::test]
async fn oauth_http_connect_caches_token_and_refreshes_without_browser() {
    let server = FakeHttp::start(true).await;
    let dir = temp_dir("oauth");
    let token_file = dir.join("tok.json");
    let oauth = McpOAuthConfig {
        authorization_server: None,
        client_id: None,
        client_secret: None,
        client_secret_env: None,
        scopes: Some(vec!["mcp".into()]),
        redirect_port: None,
        token_file: Some(token_file.to_string_lossy().into_owned()),
    };
    let cfg = server.cfg("remote", 5000, Some(oauth.clone()));
    let opens = Arc::new(AtomicUsize::new(0));
    let opener = simulated_browser(opens.clone());

    // 1) First connect: 401 → metadata discovery → dynamic registration →
    //    PKCE authorize (simulated browser) → token exchange → cached.
    let session = McpSession::connect_with_opener(&cfg, opener.clone()).await.expect("oauth connect must succeed");
    assert_eq!(opens.load(Ordering::SeqCst), 1, "interactive authorization must run exactly once");
    let tools = session.tools();
    assert_eq!(tools.len(), PRE_TRIGGER_TOOLS.len());
    assert_eq!(session.client.call_tool("echo", json!({"text": "oauth"})).await.unwrap(), "echo: oauth");
    let raw_token = std::fs::read_to_string(&token_file).expect("token file written");
    #[cfg(windows)]
    assert!(raw_token.starts_with(tea_config::secret::PROTECTED_PREFIX), "token file must be DPAPI-protected on Windows: {raw_token}");
    #[cfg(not(windows))]
    assert!(serde_json::from_str::<serde_json::Value>(&raw_token).is_ok(), "non-Windows keeps JSON on disk: {raw_token}");
    let token_json = serde_json::to_value(tea_mcp::oauth::load_token(&token_file).expect("token file loads")).unwrap();
    let first_access = token_json["access_token"].as_str().expect("access_token").to_string();
    #[cfg(windows)]
    assert!(!raw_token.contains(&first_access), "raw token file must not contain the access token plaintext: {raw_token}");
    assert!(token_json["refresh_token"].as_str().is_some(), "refresh_token cached: {token_json}");
    assert!(token_json["expires_at"].as_u64().unwrap_or(0) > unix_now() + 60, "{token_json}");
    assert!(token_json["client_id"].as_str().is_some(), "dynamic client_id cached: {token_json}");
    session.shutdown().await;

    // 2) Second connect: cached valid token reused — the browser is NOT opened.
    let session2 = McpSession::connect_with_opener(&cfg, opener.clone()).await.expect("second oauth connect (cached token)");
    assert_eq!(opens.load(Ordering::SeqCst), 1, "cached token must not trigger the browser flow");
    assert_eq!(session2.client.call_tool("echo", json!({"text": "cached"})).await.unwrap(), "echo: cached");
    session2.shutdown().await;

    // 3) Expired token: refreshed with the cached refresh_token — still no browser.
    let mut expired = serde_json::to_value(tea_mcp::oauth::load_token(&token_file).expect("cached token loads")).unwrap();
    expired["expires_at"] = json!(1);
    // Writing legacy plaintext JSON is accepted on every platform (and the
    // refresh below re-saves it in the protected form on Windows).
    std::fs::write(&token_file, serde_json::to_string_pretty(&expired).unwrap()).unwrap();
    let session3 = McpSession::connect_with_opener(&cfg, opener.clone()).await.expect("oauth connect after token expiry (refresh)");
    assert_eq!(opens.load(Ordering::SeqCst), 1, "refresh must not open the browser");
    assert_eq!(session3.client.call_tool("echo", json!({"text": "refreshed"})).await.unwrap(), "echo: refreshed");
    let after = serde_json::to_value(tea_mcp::oauth::load_token(&token_file).expect("refreshed token loads")).unwrap();
    let new_access = after["access_token"].as_str().expect("new access_token").to_string();
    assert_ne!(new_access, first_access, "refresh must rotate the access token");
    #[cfg(windows)]
    {
        let raw_after = std::fs::read_to_string(&token_file).unwrap();
        assert!(raw_after.starts_with(tea_config::secret::PROTECTED_PREFIX), "refreshed token must be re-protected: {raw_after}");
        assert!(!raw_after.contains(&new_access), "raw token file must not contain the new access token plaintext: {raw_after}");
    }
    assert!(after["refresh_token"].is_string(), "refresh token rotated/persisted");
    session3.shutdown().await;

    // 4) An unauthenticated in-memory request after the server rejects the token
    //    is out of scope here; the token file is removed on cleanup.
    let _ = std::fs::remove_dir_all(&dir);
    server.stop().await;
}
