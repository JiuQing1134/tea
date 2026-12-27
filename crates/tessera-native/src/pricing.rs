//! Rough per-model cost estimation + token formatting for the per-answer stats footer and
//! the model picker. Token counts come from the provider's exact `usage` fields; only the
//! money conversion is an estimate: prices below are configurable reference prices in CNY
//! per 1,000,000 tokens. Unknown models return `None` → the UI shows no cost.

pub struct ModelPricing {
    /// Uncached input (cache miss) price per 1M tokens.
    pub input: f64,
    /// Cache-hit input price per 1M tokens.
    pub cache_read: f64,
    /// Cache write price per 1M tokens.
    pub cache_write: f64,
    /// Output price per 1M tokens.
    pub output: f64,
    /// Context window in tokens (shown in the model picker).
    pub context_window: Option<u64>,
}

const PRICING: &[(&str, ModelPricing)] = &[
    ("deepseek-flash", ModelPricing { input: 2.0, cache_read: 0.5, cache_write: 2.0, output: 8.0, context_window: Some(128_000) }),
    ("deepseek-v4-pro", ModelPricing { input: 4.0, cache_read: 1.0, cache_write: 4.0, output: 16.0, context_window: Some(128_000) }),
    ("mock-agent", ModelPricing { input: 1.0, cache_read: 0.25, cache_write: 1.0, output: 4.0, context_window: Some(32_000) }),
];

/// Look up the reference price for a model id; tolerates provider prefixes like
/// `deepseek/deepseek-flash`.
pub fn pricing_for(model: &str) -> Option<&'static ModelPricing> {
    let m = model.trim().to_ascii_lowercase();
    if m.is_empty() {
        return None;
    }
    if let Some((_, p)) = PRICING.iter().find(|(k, _)| *k == m) {
        return Some(p);
    }
    PRICING.iter().find(|(k, _)| m.ends_with(&format!("/{k}")) || m.contains(k)).map(|(_, p)| p)
}

/// Estimated cost in CNY for one usage record (fields `input_tokens`, `cache_read_tokens`,
/// `cache_creation_tokens`, `output_tokens`).
pub fn estimate_cost_cny(usage: &serde_json::Value, model: &str) -> Option<f64> {
    let p = pricing_for(model)?;
    let n = |k: &str| usage.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0).max(0.0);
    let inp = n("input_tokens");
    let cr = n("cache_read_tokens");
    let cw = n("cache_creation_tokens");
    let out = n("output_tokens");
    if inp + cr + cw + out <= 0.0 {
        return None;
    }
    Some((inp * p.input + cr * p.cache_read + cw * p.cache_write + out * p.output) / 1_000_000.0)
}

/// Compact CNY formatting: `¥0.0123` / `¥0.12` / `¥1.23`.
pub fn fmt_cny(v: f64) -> String {
    if !v.is_finite() || v <= 0.0 {
        return "¥0".to_string();
    }
    if v >= 1.0 {
        format!("¥{v:.2}")
    } else if v >= 0.01 {
        format!("¥{v:.3}")
    } else {
        format!("¥{v:.4}")
    }
}

/// Tokens/sec from output token count and elapsed milliseconds (`0` when unknown).
pub fn tokens_per_second(output_tokens: f64, elapsed_ms: f64) -> f64 {
    if !output_tokens.is_finite() || !elapsed_ms.is_finite() || output_tokens <= 0.0 || elapsed_ms <= 0.0 {
        0.0
    } else {
        output_tokens / (elapsed_ms / 1000.0)
    }
}

/// Context window (tokens) for a known model.
pub fn context_window_for(model: &str) -> Option<u64> {
    pricing_for(model).and_then(|p| p.context_window).filter(|w| *w > 0)
}

/// Compact token counts: 32000 → 32.0k, 128000 → 128.0k, 1000000 → 1.00M.
pub fn fmt_tokens(n: f64) -> String {
    let v = if n.is_finite() { n.max(0.0) } else { 0.0 };
    if v < 1000.0 {
        format!("{}", v.round() as u64)
    } else if v < 1_000_000.0 {
        format!("{:.1}k", v / 1000.0)
    } else {
        format!("{:.2}M", v / 1_000_000.0)
    }
}

/// Short context-window formatting: 32000 → 32k, 128000 → 128k, 1000000 → 1M.
pub fn fmt_tokens_short(n: u64) -> String {
    if n >= 1_000_000 {
        let v = (n as f64 / 1_000_000.0 * 10.0).round() / 10.0;
        if v.fract() == 0.0 {
            format!("{}M", v as u64)
        } else {
            format!("{v:.1}M")
        }
    } else if n >= 1000 {
        let v = (n as f64 / 1000.0 * 10.0).round() / 10.0;
        if v.fract() == 0.0 {
            format!("{}k", v as u64)
        } else {
            format!("{v:.1}k")
        }
    } else {
        n.to_string()
    }
}

/// Duration formatting: `<1000 ms` → `N ms`, otherwise `N.NN s`.
pub fn fmt_duration(ms: f64) -> String {
    if ms < 1000.0 {
        format!("{} ms", ms.round() as u64)
    } else {
        format!("{:.2} s", ms / 1000.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn pricing_lookup_handles_prefixes_and_unknown_models() {
        assert!(pricing_for("deepseek-flash").is_some());
        assert!(pricing_for("deepseek/deepseek-v4-pro").is_some());
        assert!(pricing_for("mystery-model").is_none());
        assert!(pricing_for("").is_none());
        assert_eq!(context_window_for("deepseek-flash"), Some(128_000));
        assert_eq!(context_window_for("mystery"), None);
    }

    #[test]
    fn cost_and_formatting() {
        let u = json!({"input_tokens": 1000, "cache_read_tokens": 2000, "cache_creation_tokens": 0, "output_tokens": 500});
        let c = estimate_cost_cny(&u, "deepseek-flash").unwrap();
        // 1000*2 + 2000*0.5 + 500*8 = 7000 → /1e6 = 0.007
        assert!((c - 0.007).abs() < 1e-9);
        assert_eq!(fmt_cny(0.007), "¥0.0070");
        assert_eq!(fmt_cny(0.12), "¥0.120");
        assert_eq!(fmt_cny(1.5), "¥1.50");
        assert_eq!(fmt_cny(0.0), "¥0");
        assert!(estimate_cost_cny(&json!({}), "deepseek-flash").is_none());
        assert!(estimate_cost_cny(&u, "unknown").is_none());
        assert!((tokens_per_second(100.0, 2000.0) - 50.0).abs() < 1e-9);
        assert_eq!(tokens_per_second(100.0, 0.0), 0.0);
        assert_eq!(fmt_tokens(950.0), "950");
        assert_eq!(fmt_tokens(32_000.0), "32.0k");
        assert_eq!(fmt_tokens(1_500_000.0), "1.50M");
        assert_eq!(fmt_tokens_short(128_000), "128k");
        assert_eq!(fmt_tokens_short(1_000_000), "1M");
        assert_eq!(fmt_duration(450.0), "450 ms");
        assert_eq!(fmt_duration(1530.0), "1.53 s");
    }
}
