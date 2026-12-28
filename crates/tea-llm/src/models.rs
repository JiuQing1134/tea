//! Model-list lookup for OpenAI-compatible and Anthropic Messages endpoints
//! (used by the desktop "Providers & API keys" settings page: 获取模型列表).
//!
//! `kind` selects the wire format: `anthropic` → `GET {base}/v1/models` (or
//! `{base}/models` when the base already ends with `/v1`); anything else →
//! `GET {base}/models` (OpenAI-compatible). The caller passes the API key from
//! the CLI process environment; it is never printed or logged here.

use serde::{Deserialize, Serialize};
use std::net::IpAddr;
use std::time::Duration;

/// One model entry returned by an endpoint's model-list API.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

/// URL of the model-list endpoint for `kind` + `base_url`.
pub fn models_url(kind: &str, base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    match kind.trim().to_ascii_lowercase().as_str() {
        "anthropic" | "claude" => {
            if base.ends_with("/v1") {
                format!("{base}/models")
            } else {
                format!("{base}/v1/models")
            }
        }
        _ => format!("{base}/models"),
    }
}

/// Validate a provider base URL (also used before passing it to child processes).
pub fn validate_base_url(base_url: &str) -> Result<String, String> {
    let base = base_url.trim().trim_end_matches('/').to_string();
    if base.is_empty() {
        return Err("missing base URL".to_string());
    }
    if base.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("base URL must not contain whitespace or control characters".to_string());
    }
    let (scheme, rest) = base.split_once("://").ok_or_else(|| "base URL must start with https:// or http://".to_string())?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return Err("base URL must start with https:// or http://".to_string());
    }
    if rest.contains(['?', '#']) {
        return Err("base URL must not contain a query string or fragment".to_string());
    }
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() {
        return Err("base URL is missing a host".to_string());
    }
    if authority.contains('@') {
        return Err("base URL must not embed credentials".to_string());
    }
    let host = if let Some(ipv6) = authority.strip_prefix('[') {
        let end = ipv6.find(']').ok_or_else(|| "base URL has an invalid IPv6 host".to_string())?;
        let tail = &ipv6[end + 1..];
        if !tail.is_empty() {
            validate_port(tail.strip_prefix(':').unwrap_or(""))?;
        }
        &ipv6[..end]
    } else if let Some((host, port)) = authority.rsplit_once(':') {
        validate_port(port)?;
        host
    } else {
        authority
    };
    if host.is_empty() {
        return Err("base URL is missing a host".to_string());
    }
    if scheme == "http" && !is_local_http_host(host) {
        return Err("plaintext http:// is only allowed for loopback, RFC1918, or explicit local hosts; use https:// for remote providers".to_string());
    }
    Ok(base)
}

fn validate_port(port: &str) -> Result<(), String> {
    if port.parse::<u16>().ok().filter(|p| *p > 0).is_none() {
        return Err("base URL has an invalid port".to_string());
    }
    Ok(())
}

fn is_local_http_host(host: &str) -> bool {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if let Ok(ip) = host.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(ip) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
            IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
        };
    }
    host == "localhost" || host.ends_with(".localhost") || host.ends_with(".local") || host == "host.docker.internal" || host == "gateway.docker.internal"
}

/// Parse a model-list JSON body (`{"data":[{"id": "...", "display_name": "..."}]}`).
/// Tolerates a bare array and an `id`/`name` fallback for display names; dedupes and sorts.
pub fn parse_models(body: &str) -> Result<Vec<ModelInfo>, String> {
    let v: serde_json::Value = serde_json::from_str(body).map_err(|e| format!("invalid JSON from model list: {e}"))?;
    let arr = v.get("data").and_then(|d| d.as_array()).or_else(|| v.as_array()).cloned().unwrap_or_default();
    let mut out: Vec<ModelInfo> = Vec::new();
    for item in arr {
        let id = item.get("id").or_else(|| item.get("name")).and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
        if id.is_empty() || out.iter().any(|m| m.id == id) {
            continue;
        }
        let display_name = item.get("display_name").and_then(|x| x.as_str()).map(str::trim).filter(|s| !s.is_empty() && *s != id).map(str::to_string);
        out.push(ModelInfo { id, display_name });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

/// Fetch the model list from an OpenAI-compatible or Anthropic Messages endpoint.
/// `bearer` selects `Authorization: Bearer` instead of `x-api-key` for Anthropic-style
/// endpoints (many relays, e.g. ANTHROPIC_AUTH_TOKEN-style gateways, expect Bearer).
pub async fn list_models(kind: &str, base_url: &str, api_key: &str, bearer: bool) -> Result<Vec<ModelInfo>, String> {
    let base = validate_base_url(base_url)?;
    let key = api_key.trim();
    if key.is_empty() {
        return Err("missing API key".to_string());
    }
    let anthropic = matches!(kind.trim().to_ascii_lowercase().as_str(), "anthropic" | "claude");
    let url = models_url(kind, &base);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| format!("http client: {e}"))?;
    let mut req = client.get(&url);
    req = if anthropic {
        let mut r = req.header("anthropic-version", "2023-06-01");
        r = if bearer { r.header("Authorization", format!("Bearer {key}")) } else { r.header("x-api-key", key) };
        r
    } else {
        req.bearer_auth(key)
    };
    let resp = req.send().await.map_err(|e| if e.is_timeout() { "request timed out".to_string() } else { format!("request failed: {e}") })?;
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if !status.is_success() {
        let snippet: String = text.chars().take(300).collect();
        return Err(format!("HTTP {}: {}", status.as_u16(), snippet.trim()));
    }
    parse_models(&text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn models_url_handles_v1_suffix_and_kinds() {
        assert_eq!(models_url("openai", "https://api.openai.com/v1/"), "https://api.openai.com/v1/models");
        assert_eq!(models_url("openai", "https://api.deepseek.com"), "https://api.deepseek.com/models");
        assert_eq!(models_url("anthropic", "https://api.anthropic.com"), "https://api.anthropic.com/v1/models");
        assert_eq!(models_url("anthropic", "https://relay.example/provider/v1/"), "https://relay.example/provider/v1/models");
        assert_eq!(models_url("claude", "https://api.anthropic.com"), "https://api.anthropic.com/v1/models");
    }

    #[test]
    fn validate_base_url_rejects_bad_values() {
        assert_eq!(validate_base_url(" https://api.openai.com/v1/ ").unwrap(), "https://api.openai.com/v1");
        assert!(validate_base_url("").is_err());
        assert!(validate_base_url("api.openai.com").is_err());
        assert!(validate_base_url("ftp://x").is_err());
        assert!(validate_base_url("https://x y").is_err());
        assert!(validate_base_url("https://x/\n--flag").is_err());
        assert!(validate_base_url("http://api.example.com/v1").unwrap_err().contains("plaintext http://"));
        assert!(validate_base_url("https://user:key@api.example.com").is_err());
        assert!(validate_base_url("https://api.example.com/v1?key=secret").is_err());
        for local in [
            "http://127.0.0.1:11434/v1",
            "http://localhost:8000",
            "http://10.2.3.4:8080",
            "http://172.16.0.2",
            "http://192.168.1.9",
            "http://[::1]:8000",
            "http://ollama.local:11434",
        ] {
            assert_eq!(validate_base_url(local).unwrap(), local, "{local}");
        }
    }

    #[test]
    fn parse_models_reads_data_and_dedupes() {
        let body = r#"{"data":[{"id":"b"},{"id":"a","display_name":"Model A"},{"id":"a"},{"name":"c"},{"id":""}],"has_more":false}"#;
        let m = parse_models(body).unwrap();
        assert_eq!(m.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), vec!["a", "b", "c"]);
        assert_eq!(m[0].display_name.as_deref(), Some("Model A"));
        assert_eq!(m[1].display_name, None);
        assert!(parse_models("not json").is_err());
        assert!(parse_models("{}").unwrap().is_empty());
    }

    /// One-shot local HTTP server: captures the request head, answers with `status` + `body`.
    async fn one_shot(status: &'static str, body: &'static str) -> (String, tokio::task::JoinHandle<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 8192];
            let mut head = String::new();
            loop {
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                head.push_str(&String::from_utf8_lossy(&buf[..n]));
                if head.contains("\r\n\r\n") {
                    break;
                }
            }
            let resp = format!("HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len());
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.flush().await;
            head
        });
        (format!("http://{addr}"), handle)
    }

    #[tokio::test]
    async fn openai_list_uses_bearer_and_parses_models() {
        let (base, handle) = one_shot("200 OK", r#"{"data":[{"id":"deepseek-flash"},{"id":"deepseek-v4-pro"}]}"#).await;
        let models = list_models("openai", &base, "sk-test-openai", false).await.unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].id, "deepseek-flash");
        let head = handle.await.unwrap();
        assert!(head.starts_with("GET /models "), "{head}");
        assert!(head.to_ascii_lowercase().contains("authorization: bearer sk-test-openai"), "{head}");
    }

    #[tokio::test]
    async fn anthropic_list_uses_x_api_key_or_bearer() {
        let (base, handle) = one_shot("200 OK", r#"{"data":[{"id":"claude-sonnet-4-5","display_name":"Claude Sonnet 4.5"}]}"#).await;
        let models = list_models("anthropic", &base, "sk-ant-test", false).await.unwrap();
        assert_eq!(models[0].id, "claude-sonnet-4-5");
        let head = handle.await.unwrap();
        assert!(head.starts_with("GET /v1/models "), "{head}");
        assert!(head.to_ascii_lowercase().contains("x-api-key: sk-ant-test"), "{head}");
        assert!(head.to_ascii_lowercase().contains("anthropic-version: 2023-06-01"), "{head}");
        assert!(!head.to_ascii_lowercase().contains("authorization:"), "{head}");

        let (base, handle) = one_shot("200 OK", r#"{"data":[{"id":"claude-sonnet-4-5"}]}"#).await;
        let _ = list_models("anthropic", &base, "tok-relay", true).await.unwrap();
        let head = handle.await.unwrap();
        assert!(head.to_ascii_lowercase().contains("authorization: bearer tok-relay"), "{head}");
        assert!(!head.to_ascii_lowercase().contains("x-api-key:"), "{head}");
    }

    #[tokio::test]
    async fn http_errors_and_missing_key_are_reported() {
        let (base, _h) = one_shot("401 Unauthorized", r#"{"error":"bad key"}"#).await;
        let err = list_models("openai", &base, "sk-x", false).await.unwrap_err();
        assert!(err.contains("HTTP 401") && err.contains("bad key"), "{err}");
        let err = list_models("openai", "https://api.example.com", "   ", false).await.unwrap_err();
        assert!(err.contains("missing API key"), "{err}");
        let err = list_models("openai", "not-a-url", "sk", false).await.unwrap_err();
        assert!(err.contains("http://"), "{err}");
    }
}
