//! Minimal OAuth 2.1 client for MCP Streamable HTTP servers.
//!
//! Flow (MCP authorization spec, 2025-06-18):
//! 1. On HTTP 401 read `WWW-Authenticate: Bearer resource_metadata="..."` (or
//!    fall back to `{origin}/.well-known/oauth-protected-resource`).
//! 2. Fetch protected-resource metadata → `authorization_servers[0]`.
//! 3. Fetch authorization-server metadata (`oauth-authorization-server` /
//!    `openid-configuration`).
//! 4. Use the configured `client_id` or perform dynamic client registration.
//! 5. Authorization code + PKCE S256 with a localhost redirect listener.
//! 6. Exchange the code at `token_endpoint`, cache the token (with refresh
//!    token) in `token_file` (0600 on unix; DPAPI-protected `dpapi:v1:` on
//!    Windows), refresh when expired / on 401.
//!
//! Tokens are never printed in logs or error messages.

use crate::{McpOAuthConfig, McpServerConfig};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const TOKEN_EXPIRY_MARGIN_SECS: u64 = 5;
const CALLBACK_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Token {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    /// Unix seconds when the access token expires (None = no expiry info).
    #[serde(default)]
    pub expires_at: Option<u64>,
    #[serde(default)]
    pub token_type: Option<String>,
    /// Dynamic-registration / configured client id used to obtain this token.
    #[serde(default)]
    pub client_id: Option<String>,
    #[serde(default)]
    pub issuer: Option<String>,
    #[serde(default)]
    pub token_endpoint: Option<String>,
}

impl Token {
    pub fn is_valid(&self, now: u64) -> bool {
        match self.expires_at {
            Some(exp) => now.saturating_add(TOKEN_EXPIRY_MARGIN_SECS) < exp,
            None => true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenMode {
    /// Use a cached token if still valid; if expired try a refresh; on any
    /// failure return `None` (caller will send unauthenticated and handle 401).
    Passive,
    /// Try refreshing the cached token; fall back to the interactive browser
    /// flow (e.g. after a 401).
    RefreshOrInteractive,
    /// Always run the interactive browser authorization-code flow.
    Interactive,
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn clamp_text(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

/// URL-safe base64 without padding (RFC 4648 §5).
pub fn base64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[((n >> 18) & 63) as usize] as char);
        out.push(ALPHABET[((n >> 12) & 63) as usize] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[((n >> 6) & 63) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[(n & 63) as usize] as char);
        }
    }
    out
}

/// PKCE S256 challenge for a verifier.
pub fn pkce_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    base64url(&digest)
}

/// Generate a PKCE verifier (43 chars, unreserved alphabet) and its S256 challenge.
pub fn pkce_pair() -> (String, String) {
    // Two v4 UUIDs = 32 random bytes (122 bits entropy each) → 43-char base64url.
    let mut bytes = Vec::with_capacity(32);
    bytes.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
    bytes.extend_from_slice(uuid::Uuid::new_v4().as_bytes());
    let verifier = base64url(&bytes);
    let challenge = pkce_challenge(&verifier);
    (verifier, challenge)
}

/// Parse `resource_metadata="..."` from a `WWW-Authenticate: Bearer ...` header.
pub fn parse_www_auth_resource_metadata(header: &str) -> Option<String> {
    let lower = header.to_ascii_lowercase();
    let idx = lower.find("resource_metadata")?;
    let rest = &header[idx + "resource_metadata".len()..];
    let rest = rest.trim_start();
    let rest = rest.strip_prefix('=')?.trim_start();
    if let Some(stripped) = rest.strip_prefix('"') {
        let end = stripped.find('"')?;
        Some(stripped[..end].to_string())
    } else {
        let end = rest.find(|c: char| c == ',' || c.is_whitespace()).unwrap_or(rest.len());
        Some(rest[..end].to_string())
    }
}

/// Protected-resource metadata URL: from the 401 header when present, else the
/// well-known path at the server origin.
pub fn resource_metadata_url(www_auth: Option<&str>, server_url: &str) -> Option<String> {
    if let Some(u) = www_auth.and_then(parse_www_auth_resource_metadata) {
        return Some(u);
    }
    let parsed = reqwest::Url::parse(server_url).ok()?;
    let host = parsed.host_str()?;
    let port = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
    Some(format!("{}://{}{}/.well-known/oauth-protected-resource", parsed.scheme(), host, port))
}

/// Resolve the token cache path: explicit `oauth.token_file`, else
/// `<config dir>/mcp-oauth-<server>.json`.
pub fn token_file_path(server_name: &str, token_file: &Option<String>) -> PathBuf {
    if let Some(p) = token_file.as_deref().map(str::trim).filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    let dir = config_dir();
    let safe: String = server_name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect();
    dir.join(format!("mcp-oauth-{safe}.json"))
}

fn config_dir() -> PathBuf {
    tea_config::default_config_dir()
}

/// Read and decrypt a cached OAuth token file.
///
/// Returns `Ok(None)` when the file is missing or empty. On Windows the saved
/// body is `dpapi:v1:<hex>` ciphertext and is decrypted before parsing; legacy
/// plaintext JSON (from older builds) still parses. Read, decryption, and
/// parse failures return an error instead of being silently treated as a cache
/// miss.
pub fn load_token_checked(path: &Path) -> Result<Option<Token>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("oauth: read token file {}: {e}", path.display())),
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let plain = if tea_config::secret::is_protected(trimmed) {
        tea_config::secret::unprotect_secret(trimmed).map_err(|e| format!("oauth: cannot decrypt token file {}: {e}", path.display()))?
    } else {
        // Legacy plaintext JSON.
        trimmed.to_string()
    };
    let token = serde_json::from_str::<Token>(&plain).map_err(|e| format!("oauth: invalid token file {}: {e}", path.display()))?;
    Ok(Some(token))
}

/// Load a cached token; unreadable, undecryptable, or malformed files yield
/// `None` with a warning on stderr (use [`load_token_checked`] for the error).
pub fn load_token(path: &Path) -> Option<Token> {
    match load_token_checked(path) {
        Ok(token) => token,
        Err(e) => {
            eprintln!("warning: {e}; ignoring cached OAuth token");
            None
        }
    }
}

/// Persist `token` owner-private (0600 on Unix). On Windows the JSON body is
/// DPAPI-protected (`dpapi:v1:` prefix) before writing; on other platforms
/// `protect_secret` is a passthrough so the file stays plaintext JSON.
pub fn save_token(path: &Path, token: &Token) -> Result<(), String> {
    let json = serde_json::to_string_pretty(token).map_err(|e| format!("oauth: serialize token: {e}"))?;
    let stored = tea_config::secret::protect_secret(&json).map_err(|e| format!("oauth: cannot protect token for {}: {e}", path.display()))?;
    tea_config::write_private_atomic(path, stored.as_bytes()).map_err(|e| format!("oauth: write token file {}: {e}", path.display()))?;
    Ok(())
}

fn http_client() -> Result<reqwest::Client, String> {
    reqwest::Client::builder().connect_timeout(Duration::from_secs(5)).timeout(Duration::from_secs(15)).build().map_err(|e| format!("oauth: http client: {e}"))
}

fn resolve_client_secret(oauth: &McpOAuthConfig) -> Option<String> {
    if let Some(env_name) = oauth.client_secret_env.as_deref() {
        if let Ok(v) = std::env::var(env_name) {
            if !v.is_empty() {
                return Some(v);
            }
        }
    }
    oauth.client_secret.clone().filter(|s| !s.is_empty())
}

fn form_encode(pairs: &[(&str, &str)]) -> String {
    fn enc(s: &str) -> String {
        let mut out = String::new();
        for b in s.bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
                b' ' => out.push('+'),
                _ => out.push_str(&format!("%{:02X}", b)),
            }
        }
        out
    }
    pairs.iter().map(|(k, v)| format!("{}={}", enc(k), enc(v))).collect::<Vec<_>>().join("&")
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hi = (bytes[i + 1] as char).to_digit(16);
                let lo = (bytes[i + 2] as char).to_digit(16);
                if let (Some(h), Some(l)) = (hi, lo) {
                    out.push((h * 16 + l) as u8);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_pairs_of(query: &str) -> Vec<(String, String)> {
    query
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (percent_decode(k), percent_decode(v)),
            None => (percent_decode(p), String::new()),
        })
        .collect()
}

#[derive(Debug, Deserialize)]
struct PrMetadata {
    #[serde(default)]
    authorization_servers: Vec<String>,
    #[serde(default)]
    resource: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct AsMetadata {
    #[serde(default)]
    authorization_endpoint: String,
    #[serde(default)]
    token_endpoint: String,
    #[serde(default)]
    registration_endpoint: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TokenResponse {
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    token_type: Option<String>,
}

async fn fetch_json<T: for<'de> Deserialize<'de>>(client: &reqwest::Client, url: &str) -> Result<T, String> {
    let resp = client.get(url).header("Accept", "application/json").send().await.map_err(|e| format!("GET {url}: {e}"))?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("GET {url}: HTTP {} {}", status.as_u16(), clamp_text(text.trim(), 200)));
    }
    serde_json::from_str::<T>(&text).map_err(|e| format!("GET {url}: invalid JSON: {e}"))
}

async fn fetch_as_metadata(client: &reqwest::Client, issuer: &str) -> Result<AsMetadata, String> {
    let issuer = issuer.trim_end_matches('/');
    let mut candidates: Vec<String> = Vec::new();
    if issuer.contains("/.well-known/") {
        candidates.push(issuer.to_string());
    } else {
        candidates.push(format!("{issuer}/.well-known/oauth-authorization-server"));
        candidates.push(format!("{issuer}/.well-known/openid-configuration"));
    }
    let mut last_err = String::new();
    for url in candidates {
        match fetch_json::<AsMetadata>(client, &url).await {
            Ok(meta) if !meta.authorization_endpoint.is_empty() && !meta.token_endpoint.is_empty() => return Ok(meta),
            Ok(_) => last_err = format!("{url}: metadata missing authorization_endpoint/token_endpoint"),
            Err(e) => last_err = e,
        }
    }
    Err(format!("oauth: authorization-server metadata discovery failed: {last_err}"))
}

async fn register_client(
    client: &reqwest::Client,
    registration_endpoint: &str,
    redirect_uri: &str,
    scopes: Option<&str>,
) -> Result<(String, Option<String>), String> {
    let mut body = serde_json::json!({
        "client_name": "tea",
        "redirect_uris": [redirect_uri],
        "grant_types": ["authorization_code", "refresh_token"],
        "response_types": ["code"],
        "token_endpoint_auth_method": "none",
    });
    if let Some(s) = scopes {
        if !s.is_empty() {
            body["scope"] = serde_json::json!(s);
        }
    }
    let resp = client
        .post(registration_endpoint)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("oauth: dynamic client registration failed: {e}"))?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("oauth: dynamic client registration HTTP {}: {}", status.as_u16(), clamp_text(text.trim(), 200)));
    }
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("oauth: registration response invalid JSON: {e}"))?;
    let client_id =
        v.get("client_id").and_then(|c| c.as_str()).filter(|s| !s.is_empty()).ok_or_else(|| "oauth: registration response has no client_id".to_string())?;
    let client_secret = v.get("client_secret").and_then(|c| c.as_str()).map(|s| s.to_string());
    Ok((client_id.to_string(), client_secret))
}

fn token_from_response(resp: TokenResponse, refresh_fallback: Option<String>, client_id: &str, issuer: &str, token_endpoint: &str) -> Result<Token, String> {
    let access_token = resp.access_token.filter(|s| !s.is_empty()).ok_or_else(|| "oauth: token response has no access_token".to_string())?;
    let refresh_token = resp.refresh_token.filter(|s| !s.is_empty()).or(refresh_fallback);
    let expires_at = resp.expires_in.map(|s| unix_now().saturating_add(s));
    Ok(Token {
        access_token,
        refresh_token,
        expires_at,
        token_type: resp.token_type,
        client_id: Some(client_id.to_string()),
        issuer: Some(issuer.to_string()),
        token_endpoint: Some(token_endpoint.to_string()),
    })
}

async fn refresh_with(client: &reqwest::Client, oauth: &McpOAuthConfig, old: &Token) -> Result<Token, String> {
    let refresh = old.refresh_token.as_deref().filter(|s| !s.is_empty()).ok_or("no refresh_token")?;
    let endpoint = old.token_endpoint.as_deref().filter(|s| !s.is_empty()).ok_or("no cached token_endpoint")?;
    let client_id = old.client_id.clone().or_else(|| oauth.client_id.clone()).unwrap_or_default();
    if client_id.is_empty() {
        return Err("no client_id for refresh".into());
    }
    let mut pairs: Vec<(&str, &str)> = vec![("grant_type", "refresh_token"), ("refresh_token", refresh), ("client_id", &client_id)];
    let secret = resolve_client_secret(oauth);
    if let Some(s) = secret.as_deref() {
        pairs.push(("client_secret", s));
    }
    let resp = client
        .post(endpoint)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .body(form_encode(&pairs))
        .send()
        .await
        .map_err(|e| format!("oauth: token refresh request failed: {e}"))?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("oauth: token refresh HTTP {}: {}", status.as_u16(), clamp_text(text.trim(), 200)));
    }
    let parsed: TokenResponse = serde_json::from_str(&text).map_err(|e| format!("oauth: refresh response invalid JSON: {e}"))?;
    token_from_response(parsed, old.refresh_token.clone(), &client_id, old.issuer.as_deref().unwrap_or(""), endpoint)
}

/// Serve one localhost callback request and extract `code` once `state` matches.
async fn wait_for_code(listener: TcpListener, expected_state: &str, timeout: Duration) -> Result<String, String> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err("oauth: timed out waiting for the browser authorization callback".into());
        }
        let (mut stream, _) = match tokio::time::timeout(remaining, listener.accept()).await {
            Ok(Ok(pair)) => pair,
            Ok(Err(e)) => return Err(format!("oauth: callback accept failed: {e}")),
            Err(_) => return Err("oauth: timed out waiting for the browser authorization callback".into()),
        };
        let mut buf = vec![0u8; 8192];
        let mut filled = 0usize;
        loop {
            let n = match tokio::time::timeout(Duration::from_secs(5), stream.read(&mut buf[filled..])).await {
                Ok(Ok(n)) => n,
                _ => 0,
            };
            if n == 0 {
                break;
            }
            filled += n;
            if buf[..filled].windows(4).any(|w| w == b"\r\n\r\n") || filled >= buf.len() {
                break;
            }
        }
        let head = String::from_utf8_lossy(&buf[..filled]);
        let first = head.lines().next().unwrap_or("");
        let mut parts = first.split_whitespace();
        let method = parts.next().unwrap_or("");
        let target = parts.next().unwrap_or("");
        let (path, query) = match target.split_once('?') {
            Some((p, q)) => (p, q),
            None => (target, ""),
        };
        let (status, body) = if method != "GET" || path != "/callback" {
            ("404 Not Found", "Not found")
        } else {
            let params = query_pairs_of(query);
            let get = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
            if get("error").is_some() {
                ("400 Bad Request", "Authorization failed; you can close this window.")
            } else if get("state").as_deref() != Some(expected_state) {
                ("400 Bad Request", "State mismatch; you can close this window.")
            } else if let Some(code) = get("code").filter(|c| !c.is_empty()) {
                let html = "<!doctype html><html><body><h3>Tea: authorization complete.</h3><p>You can close this window.</p></body></html>";
                let resp =
                    format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", html.len(), html);
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.flush().await;
                return Ok(code);
            } else {
                ("400 Bad Request", "Missing authorization code; you can close this window.")
            }
        };
        let resp = format!("HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
        let _ = stream.write_all(resp.as_bytes()).await;
        let _ = stream.flush().await;
    }
}

async fn interactive_flow(
    server_name: &str,
    server_url: &str,
    oauth: &McpOAuthConfig,
    www_auth: Option<&str>,
    cached: Option<&Token>,
    open: &(dyn Fn(&str) + Send + Sync),
) -> Result<Token, String> {
    let client = http_client()?;
    // Bind the redirect listener first: the redirect URI (and ephemeral port)
    // is needed for dynamic client registration and the authorize URL.
    let listener =
        TcpListener::bind(("127.0.0.1", oauth.redirect_port.unwrap_or(0))).await.map_err(|e| format!("oauth: cannot bind localhost callback listener: {e}"))?;
    let port = listener.local_addr().map_err(|e| format!("oauth: local addr: {e}"))?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}/callback");

    let mut resource: Option<String> = None;
    let issuer = if let Some(explicit) = oauth.authorization_server.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        explicit.to_string()
    } else {
        let url = resource_metadata_url(www_auth, server_url)
            .ok_or_else(|| format!("oauth: cannot derive protected-resource metadata URL for server `{server_name}`"))?;
        let pr: PrMetadata = fetch_json(&client, &url).await.map_err(|e| format!("oauth: protected-resource metadata discovery failed: {e}"))?;
        resource = pr.resource.clone();
        pr.authorization_servers
            .into_iter()
            .find(|s| !s.trim().is_empty())
            .ok_or_else(|| format!("oauth: protected-resource metadata at {url} lists no authorization_servers"))?
    };
    let as_meta = fetch_as_metadata(&client, &issuer).await?;

    let scopes = oauth.scopes.as_ref().map(|v| v.join(" ")).filter(|s| !s.trim().is_empty());

    let (client_id, registered_secret) = if let Some(cid) = oauth.client_id.clone().filter(|s| !s.trim().is_empty()) {
        (cid, None)
    } else if let Some(cid) = cached.and_then(|c| if c.issuer.as_deref() == Some(issuer.as_str()) { c.client_id.clone() } else { None }) {
        (cid, None)
    } else {
        let reg_ep = as_meta
            .registration_endpoint
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "oauth: authorization server lacks registration_endpoint and no client_id is configured".to_string())?;
        register_client(&client, reg_ep, &redirect_uri, scopes.as_deref()).await?
    };
    let client_secret = resolve_client_secret(oauth).or(registered_secret);

    let (verifier, challenge) = pkce_pair();
    let state = uuid::Uuid::new_v4().simple().to_string();
    let mut url = reqwest::Url::parse(&as_meta.authorization_endpoint)
        .map_err(|e| format!("oauth: invalid authorization_endpoint `{}`: {e}", as_meta.authorization_endpoint))?;
    {
        let mut q = url.query_pairs_mut();
        q.append_pair("response_type", "code");
        q.append_pair("client_id", &client_id);
        q.append_pair("redirect_uri", &redirect_uri);
        q.append_pair("code_challenge", &challenge);
        q.append_pair("code_challenge_method", "S256");
        q.append_pair("state", &state);
        if let Some(s) = scopes.as_deref() {
            q.append_pair("scope", s);
        }
        if let Some(r) = resource.as_deref().or(Some(server_url)) {
            q.append_pair("resource", r);
        }
    }
    open(url.as_str());
    let code = wait_for_code(listener, &state, CALLBACK_TIMEOUT).await?;

    let mut pairs: Vec<(&str, &str)> =
        vec![("grant_type", "authorization_code"), ("code", &code), ("redirect_uri", &redirect_uri), ("client_id", &client_id), ("code_verifier", &verifier)];
    if let Some(s) = client_secret.as_deref() {
        pairs.push(("client_secret", s));
    }
    let resp = client
        .post(&as_meta.token_endpoint)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Accept", "application/json")
        .body(form_encode(&pairs))
        .send()
        .await
        .map_err(|e| format!("oauth: token exchange request failed: {e}"))?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        return Err(format!("oauth: token exchange HTTP {}: {}", status.as_u16(), clamp_text(text.trim(), 200)));
    }
    let parsed: TokenResponse = serde_json::from_str(&text).map_err(|e| format!("oauth: token response invalid JSON: {e}"))?;
    token_from_response(parsed, None, &client_id, &issuer, &as_meta.token_endpoint)
}

/// Obtain (or reuse/refresh) an OAuth token for `server_url` according to `mode`.
///
/// `open` is called with the authorization URL in the interactive flow
/// (production: [`open_browser`]; tests: a simulated browser).
pub async fn ensure_token(
    server_name: &str,
    server_url: &str,
    oauth: &McpOAuthConfig,
    www_auth: Option<&str>,
    mode: TokenMode,
    open: &(dyn Fn(&str) + Send + Sync),
) -> Result<Option<Token>, String> {
    let path = token_file_path(server_name, &oauth.token_file);
    let cached = load_token(&path);
    let now = unix_now();
    match mode {
        TokenMode::Passive => {
            if let Some(t) = cached.as_ref() {
                if t.is_valid(now) {
                    return Ok(Some(t.clone()));
                }
                if t.refresh_token.as_deref().is_some_and(|r| !r.is_empty()) {
                    if let Ok(client) = http_client() {
                        if let Ok(newt) = refresh_with(&client, oauth, t).await {
                            let _ = save_token(&path, &newt);
                            return Ok(Some(newt));
                        }
                    }
                }
            }
            Ok(None)
        }
        TokenMode::RefreshOrInteractive => {
            if let Some(t) = cached.as_ref() {
                if t.refresh_token.as_deref().is_some_and(|r| !r.is_empty()) {
                    if let Ok(client) = http_client() {
                        if let Ok(newt) = refresh_with(&client, oauth, t).await {
                            save_token(&path, &newt)?;
                            return Ok(Some(newt));
                        }
                    }
                }
            }
            let t = interactive_flow(server_name, server_url, oauth, www_auth, cached.as_ref(), open).await?;
            save_token(&path, &t)?;
            Ok(Some(t))
        }
        TokenMode::Interactive => {
            let t = interactive_flow(server_name, server_url, oauth, www_auth, cached.as_ref(), open).await?;
            save_token(&path, &t)?;
            Ok(Some(t))
        }
    }
}

/// Convenience for callers/tests that explicitly want the interactive flow
/// (discovers metadata, registers a client if needed, runs PKCE + callback).
pub async fn obtain_token_with_opener(cfg: &McpServerConfig, server_url: &str, open: &(dyn Fn(&str) + Send + Sync)) -> Result<Token, String> {
    let oauth = cfg.oauth.as_ref().ok_or_else(|| format!("MCP server `{}` has no [mcp.servers.oauth] configuration", cfg.name))?;
    ensure_token(&cfg.name, server_url, oauth, None, TokenMode::Interactive, open).await?.ok_or_else(|| "oauth: no token obtained".to_string())
}

/// Production browser opener: prints the URL and best-effort launches the
/// platform browser. Failure to launch is ignored (the user can open the URL).
pub fn open_browser(url: &str) {
    eprintln!("oauth: open this URL in your browser to authorize: {url}");
    #[cfg(target_os = "windows")]
    let _ = std::process::Command::new("cmd").args(["/C", "start", "", url]).spawn();
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(url).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_rfc7636_test_vector() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(pkce_challenge(verifier), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        let (v, c) = pkce_pair();
        assert!(v.len() >= 43 && v.len() <= 128);
        assert!(v.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_'));
        assert_eq!(c, pkce_challenge(&v));
        assert_ne!(pkce_pair().0, v);
    }

    #[test]
    fn base64url_no_padding() {
        assert_eq!(base64url(b""), "");
        assert_eq!(base64url(b"f"), "Zg");
        assert_eq!(base64url(b"fo"), "Zm8");
        assert_eq!(base64url(b"foo"), "Zm9v");
        assert_eq!(base64url(&[0xfb, 0xff]), "-_8");
    }

    #[test]
    fn www_authenticate_resource_metadata_parsing() {
        assert_eq!(
            parse_www_auth_resource_metadata(r#"Bearer realm="mcp", resource_metadata="https://as.example/.well-known/oauth-protected-resource""#),
            Some("https://as.example/.well-known/oauth-protected-resource".to_string())
        );
        assert_eq!(
            parse_www_auth_resource_metadata("Bearer resource_metadata=http://127.0.0.1:9/meta, scope=mcp"),
            Some("http://127.0.0.1:9/meta".to_string())
        );
        assert_eq!(parse_www_auth_resource_metadata("Bearer realm=\"x\""), None);
        assert_eq!(resource_metadata_url(None, "http://127.0.0.1:8080/mcp").as_deref(), Some("http://127.0.0.1:8080/.well-known/oauth-protected-resource"));
        assert_eq!(resource_metadata_url(Some("Bearer resource_metadata=\"http://h/rm\""), "http://h/mcp").as_deref(), Some("http://h/rm"));
    }

    #[test]
    fn token_validity_and_roundtrip_file() {
        let now = 1_000u64;
        assert!(Token {
            access_token: "a".into(),
            refresh_token: None,
            expires_at: None,
            token_type: None,
            client_id: None,
            issuer: None,
            token_endpoint: None
        }
        .is_valid(now));
        assert!(Token {
            access_token: "a".into(),
            refresh_token: None,
            expires_at: Some(now + 6),
            token_type: None,
            client_id: None,
            issuer: None,
            token_endpoint: None
        }
        .is_valid(now));
        assert!(!Token {
            access_token: "a".into(),
            refresh_token: None,
            expires_at: Some(now + 5),
            token_type: None,
            client_id: None,
            issuer: None,
            token_endpoint: None
        }
        .is_valid(now));
        let dir = std::env::temp_dir().join(format!("tea_oauth_unit_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("tok.json");
        let t = Token {
            access_token: "secret-access".into(),
            refresh_token: Some("secret-refresh".into()),
            expires_at: Some(now + 3600),
            token_type: Some("Bearer".into()),
            client_id: Some("cid".into()),
            issuer: Some("http://issuer".into()),
            token_endpoint: Some("http://issuer/token".into()),
        };
        save_token(&path, &t).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        #[cfg(windows)]
        {
            assert!(raw.starts_with(tea_config::secret::PROTECTED_PREFIX), "token file must be DPAPI-protected on Windows: {raw}");
            assert!(!raw.contains("secret-access"), "access token must not be plaintext: {raw}");
            assert!(!raw.contains("secret-refresh"), "refresh token must not be plaintext: {raw}");
        }
        #[cfg(not(windows))]
        {
            // Non-Windows protect_secret is a passthrough: the file stays JSON.
            let doc: serde_json::Value = serde_json::from_str(&raw).expect("token file is JSON off Windows");
            assert_eq!(doc["access_token"], "secret-access");
            assert_eq!(doc["refresh_token"], "secret-refresh");
        }
        assert_eq!(load_token(&path), Some(t.clone()));
        assert_eq!(load_token_checked(&path).unwrap(), Some(t));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "token file must be owner-only");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_plaintext_token_json_still_loads_and_resaves_protected() {
        let dir = std::env::temp_dir().join(format!("tea_oauth_legacy_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tok.json");
        let t = Token {
            access_token: "legacy-access-token".into(),
            refresh_token: Some("legacy-refresh-token".into()),
            expires_at: Some(1_000 + 3600),
            token_type: Some("Bearer".into()),
            client_id: None,
            issuer: None,
            token_endpoint: None,
        };
        // Legacy files are plaintext JSON written by older builds.
        std::fs::write(&path, serde_json::to_string_pretty(&t).unwrap()).unwrap();
        assert_eq!(load_token(&path), Some(t.clone()), "legacy plaintext JSON still parses");

        // Saving migrates the file to the protected form on Windows.
        save_token(&path, &t).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        #[cfg(windows)]
        {
            assert!(raw.starts_with(tea_config::secret::PROTECTED_PREFIX), "{raw}");
            assert!(!raw.contains("legacy-access-token"), "saved token must not be plaintext: {raw}");
        }
        #[cfg(not(windows))]
        assert!(raw.contains("legacy-access-token"), "non-Windows stays json: {raw}");
        assert_eq!(load_token_checked(&path).unwrap(), Some(t));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn undecryptable_or_malformed_token_file_reports_error() {
        let dir = std::env::temp_dir().join(format!("tea_oauth_bad_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("tok.json");

        // Protected-prefix content that is not valid ciphertext must surface an error.
        std::fs::write(&path, "dpapi:v1:not-hex!").unwrap();
        let err = load_token_checked(&path).unwrap_err();
        assert!(err.contains("oauth: cannot decrypt token file"), "{err}");
        assert_eq!(load_token(&path), None, "load_token falls back to None (with a warning)");

        // Malformed legacy plaintext JSON is an error too, not a silent cache miss.
        std::fs::write(&path, "{not json").unwrap();
        let err = load_token_checked(&path).unwrap_err();
        assert!(err.contains("oauth: invalid token file"), "{err}");

        // Missing/empty files are a normal cache miss.
        assert_eq!(load_token_checked(&dir.join("missing.json")).unwrap(), None);
        std::fs::write(&path, "  \n").unwrap();
        assert_eq!(load_token_checked(&path).unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn form_and_query_encoding_helpers() {
        assert_eq!(form_encode(&[("a", "x y"), ("b", "1&2")]), "a=x+y&b=1%262");
        assert_eq!(percent_decode("a+b%2Fc"), "a b/c");
        let pairs = query_pairs_of("code=abc%2D1&state=s1");
        assert_eq!(pairs, vec![("code".to_string(), "abc-1".to_string()), ("state".to_string(), "s1".to_string())]);
        assert_eq!(token_file_path("my server", &Some("/tmp/x.json".into())), PathBuf::from("/tmp/x.json"));
        let p = token_file_path("my server", &None);
        assert!(p.to_string_lossy().ends_with("mcp-oauth-my_server.json"), "{p:?}");
    }
}
