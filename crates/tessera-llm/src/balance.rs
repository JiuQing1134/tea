//! Provider account balance / remaining-quota queries.
//!
//! Design borrowed from cc-switch's balance service (`services/balance.rs`):
//!   - per-provider adapters keyed by the base-URL host, with strict host
//!     matching so an API key is never sent to a look-alike domain;
//!   - transport failures (timeout / connection / broken body) are flagged
//!     `transient`, deterministic failures (auth, HTTP error, bad JSON) are not;
//!   - HTTP 401/403 is reported as an authentication failure;
//!   - zero-balance wallets are hidden when another wallet has a positive
//!     balance (cc-switch #8170).
//!
//! Scope for Tessera: DeepSeek (`GET https://api.deepseek.com/user/balance`).
//! Other providers have no public balance endpoint we can verify, so they
//! report `supported: false` instead of guessing. Single-sign-on / OAuth
//! "official login" (cc-switch's PKCE + loopback flow) is deliberately not
//! implemented here — Tessera authenticates with API keys from the
//! environment; see `HARNESS-ANALYSIS.md` §23 for the audited design.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BalanceEntry {
    pub currency: String,
    pub total: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub granted: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topped_up: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BalanceReport {
    pub provider: String,
    pub base_url: String,
    /// Whether a balance endpoint exists for this provider/host.
    pub supported: bool,
    /// `Some(true)` when DeepSeek says the account can make requests.
    pub available: Option<bool>,
    pub balances: Vec<BalanceEntry>,
    pub error: Option<String>,
    /// True when the failure is a transient transport error.
    pub transient: bool,
}

impl BalanceReport {
    fn unsupported(provider: &str, base_url: &str, error: impl Into<String>) -> Self {
        Self {
            provider: provider.to_string(),
            base_url: base_url.to_string(),
            supported: false,
            available: None,
            balances: Vec::new(),
            error: Some(error.into()),
            transient: false,
        }
    }
    fn failed(provider: &str, base_url: &str, error: impl Into<String>, transient: bool) -> Self {
        Self {
            provider: provider.to_string(),
            base_url: base_url.to_string(),
            supported: true,
            available: None,
            balances: Vec::new(),
            error: Some(error.into()),
            transient,
        }
    }
}

/// Parse `(scheme, host)` from a URL without pulling in a URL crate.
/// Rejects userinfo (`https://api.deepseek.com@evil.com`) and fragments.
fn scheme_host(base_url: &str) -> Option<(String, String)> {
    let trimmed = base_url.trim();
    let (scheme, rest) = trimmed.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return None;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let host = authority.split(':').next().unwrap_or("").trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    Some((scheme, host))
}

/// `Some("https://api.deepseek.com")` only when the base URL is exactly the
/// DeepSeek API host over HTTPS. Anything else returns `None` so the key is
/// never sent to an unknown or look-alike host.
pub fn deepseek_origin(base_url: &str) -> Option<String> {
    match scheme_host(base_url) {
        Some((scheme, host)) if scheme == "https" && host == "api.deepseek.com" => {
            Some("https://api.deepseek.com".to_string())
        }
        _ => None,
    }
}

fn parse_amount(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

/// Parse DeepSeek's `GET /user/balance` response:
/// `{ "is_available": bool, "balance_infos": [{ "currency", "total_balance",
///    "granted_balance", "topped_up_balance" }] }`
pub fn parse_deepseek_balance(body: &Value) -> (Vec<BalanceEntry>, Option<bool>) {
    let available = body.get("is_available").and_then(|v| v.as_bool());
    let mut balances: Vec<BalanceEntry> = Vec::new();
    if let Some(infos) = body.get("balance_infos").and_then(|v| v.as_array()) {
        for info in infos {
            let currency = info
                .get("currency")
                .and_then(|v| v.as_str())
                .unwrap_or("CNY")
                .to_string();
            balances.push(BalanceEntry {
                currency,
                total: parse_amount(info.get("total_balance")),
                granted: parse_amount(info.get("granted_balance")),
                topped_up: parse_amount(info.get("topped_up_balance")),
            });
        }
    }
    // Same account often lists both CNY and USD wallets; hide empty wallets
    // when at least one currency still has a positive balance.
    if balances.iter().any(|b| b.total.is_some_and(|v| v > 0.0)) {
        balances.retain(|b| b.total.is_none_or(|v| v > 0.0));
    }
    (balances, available)
}

/// Query the provider account balance. Never panics, never logs the key, and
/// refuses to contact any host other than `api.deepseek.com` over HTTPS.
pub async fn query_balance(provider: &str, base_url: &str, api_key: &str) -> BalanceReport {
    let provider_norm = provider.trim().to_ascii_lowercase();
    if provider_norm == "mock" {
        return BalanceReport::unsupported(
            provider,
            base_url,
            "the mock provider has no account balance",
        );
    }
    let effective_base = if base_url.trim().is_empty() && matches!(provider_norm.as_str(), "deepseek" | "") {
        "https://api.deepseek.com".to_string()
    } else {
        base_url.trim().to_string()
    };
    let Some(origin) = deepseek_origin(&effective_base) else {
        return BalanceReport::unsupported(
            provider,
            &effective_base,
            format!(
                "balance query is only implemented for DeepSeek (https://api.deepseek.com); `{provider}` has no verified balance endpoint — check the provider console"
            ),
        );
    };
    if api_key.trim().is_empty() {
        return BalanceReport::failed(
            provider,
            &effective_base,
            "missing API key: set TESSERA_API_KEY, DEEPSEEK_API_KEY or OPENAI_API_KEY",
            false,
        );
    }
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        // Never follow redirects: the bearer token must only go to the
        // whitelisted DeepSeek origin.
        .redirect(reqwest::redirect::Policy::none())
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return BalanceReport::failed(provider, &effective_base, format!("http client error: {e}"), false);
        }
    };
    let request = client
        .get(format!("{origin}/user/balance"))
        .header("Authorization", format!("Bearer {}", api_key.trim()))
        .header("Accept", "application/json");
    let resp = match request.send().await {
        Ok(r) => r,
        Err(e) => {
            let transient = e.is_timeout() || e.is_connect() || e.is_request();
            return BalanceReport::failed(provider, &effective_base, format!("transport error: {e}"), transient);
        }
    };
    let status = resp.status();
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return BalanceReport::failed(
            provider,
            &effective_base,
            format!("authentication failed (HTTP {status})"),
            false,
        );
    }
    if !status.is_success() {
        return BalanceReport::failed(
            provider,
            &effective_base,
            format!("balance endpoint returned HTTP {status}"),
            false,
        );
    }
    let body: Value = match resp.json().await {
        Ok(v) => v,
        Err(e) => {
            return BalanceReport::failed(
                provider,
                &effective_base,
                format!("invalid JSON from balance endpoint: {e}"),
                false,
            );
        }
    };
    let (balances, available) = parse_deepseek_balance(&body);
    BalanceReport {
        provider: provider.to_string(),
        base_url: effective_base,
        supported: true,
        available,
        balances,
        error: None,
        transient: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn deepseek_origin_is_strict() {
        assert_eq!(deepseek_origin("https://api.deepseek.com").as_deref(), Some("https://api.deepseek.com"));
        assert_eq!(deepseek_origin("https://api.deepseek.com/v1").as_deref(), Some("https://api.deepseek.com"));
        assert_eq!(deepseek_origin("https://API.DEEPSEEK.COM./v1").as_deref(), Some("https://api.deepseek.com"));
        // Look-alike, userinfo trick, plain HTTP, other hosts: all rejected.
        assert!(deepseek_origin("https://api.deepseek.com.evil.example").is_none());
        assert!(deepseek_origin("https://api.deepseek.com@evil.example").is_none());
        assert!(deepseek_origin("http://api.deepseek.com").is_none());
        assert!(deepseek_origin("https://evil.example/api.deepseek.com").is_none());
        assert!(deepseek_origin("").is_none());
    }

    #[test]
    fn parses_deepseek_balance_and_hides_empty_wallets() {
        let body = json!({
            "is_available": true,
            "balance_infos": [
                {"currency": "CNY", "total_balance": "12.50", "granted_balance": "2.50", "topped_up_balance": "10.00"},
                {"currency": "USD", "total_balance": "0.00", "granted_balance": "0.00", "topped_up_balance": "0.00"}
            ]
        });
        let (balances, available) = parse_deepseek_balance(&body);
        assert_eq!(available, Some(true));
        assert_eq!(balances.len(), 1, "zero USD wallet hidden: {balances:?}");
        assert_eq!(balances[0].currency, "CNY");
        assert_eq!(balances[0].total, Some(12.5));
        assert_eq!(balances[0].granted, Some(2.5));
        assert_eq!(balances[0].topped_up, Some(10.0));

        // When every wallet is zero, keep them (so the UI can show 0.00).
        let zero = json!({
            "is_available": false,
            "balance_infos": [
                {"currency": "CNY", "total_balance": "0.00", "granted_balance": "0", "topped_up_balance": "0"},
                {"currency": "USD", "total_balance": 0, "granted_balance": 0, "topped_up_balance": 0}
            ]
        });
        let (b2, avail2) = parse_deepseek_balance(&zero);
        assert_eq!(avail2, Some(false));
        assert_eq!(b2.len(), 2);
        assert_eq!(b2[0].total, Some(0.0));
        // Numeric and string amounts are both accepted; missing array is safe.
        let (b3, a3) = parse_deepseek_balance(&json!({}));
        assert!(b3.is_empty());
        assert_eq!(a3, None);
    }

    #[tokio::test]
    async fn unsupported_providers_do_not_attempt_network_calls() {
        let r = query_balance("mock", "", "").await;
        assert!(!r.supported);
        assert!(r.error.unwrap_or_default().contains("mock"));

        // Anthropic / arbitrary OpenAI-compatible hosts: unsupported (no verified endpoint).
        let r = query_balance("anthropic", "https://api.anthropic.com", "sk-ant-test").await;
        assert!(!r.supported);
        assert!(r.error.unwrap_or_default().contains("only implemented for DeepSeek"));

        // A look-alike host must be rejected, not queried.
        let r = query_balance("openai-compatible", "https://api.deepseek.com.evil.example", "sk-test").await;
        assert!(!r.supported);
        assert!(r.balances.is_empty());
    }

    #[tokio::test]
    async fn missing_key_is_a_deterministic_failure() {
        let r = query_balance("deepseek", "https://api.deepseek.com", "  ").await;
        assert!(r.supported);
        assert!(!r.transient);
        assert!(r.error.unwrap_or_default().contains("missing API key"));
    }
}
