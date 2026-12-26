use std::sync::Arc;
use tessera_llm::provider::Provider;
use tessera_llm::{AnthropicProvider, MockProvider, OpenAiCompatProvider};

#[derive(Debug, Clone)]
pub struct AppConfig {
    pub provider: String,
    pub model: String,
    pub base_url: Option<String>,
    pub temperature: Option<f32>,
    pub max_output_tokens: Option<u32>,
}

impl AppConfig {
    pub fn resolve(
        provider: String,
        model: Option<String>,
        base_url: Option<String>,
        temperature: Option<f32>,
        max_output_tokens: Option<u32>,
    ) -> Self {
        let model = model
            .or_else(|| std::env::var("TESSERA_MODEL").ok())
            .unwrap_or_else(|| match provider.as_str() {
                "anthropic" | "claude" => "claude-sonnet-4-5".to_string(),
                "mock" => "mock".to_string(),
                // Current DeepSeek API model ids (GET /models): deepseek-flash
                // (fast default) and deepseek-v4-pro (stronger/reasoning role).
                _ => "deepseek-flash".to_string(),
            });
        Self { provider, model, base_url, temperature: Some(temperature.unwrap_or(0.0)), max_output_tokens }
    }

    pub fn build_provider(&self) -> anyhow::Result<Arc<dyn Provider>> {
        match self.provider.as_str() {
            "mock" => Ok(Arc::new(MockProvider::new(vec![]))),
            "deepseek" | "openai-compatible" | "openai" => {
                let base = self
                    .base_url
                    .clone()
                    .or_else(|| std::env::var("TESSERA_BASE_URL").ok())
                    .unwrap_or_else(|| "https://api.deepseek.com".to_string());
                let key = std::env::var("TESSERA_API_KEY")
                    .or_else(|_| std::env::var("DEEPSEEK_API_KEY"))
                    .or_else(|_| std::env::var("OPENAI_API_KEY"))
                    .unwrap_or_default();
                if key.is_empty() {
                    anyhow::bail!(
                        "missing API key: set TESSERA_API_KEY, DEEPSEEK_API_KEY or OPENAI_API_KEY"
                    );
                }
                Ok(Arc::new(OpenAiCompatProvider::new(base, key)))
            }
            "anthropic" | "claude" => {
                let base = self
                    .base_url
                    .clone()
                    .or_else(|| std::env::var("TESSERA_ANTHROPIC_BASE_URL").ok())
                    .unwrap_or_else(|| "https://api.anthropic.com".to_string());
                let key = std::env::var("TESSERA_API_KEY")
                    .or_else(|_| std::env::var("ANTHROPIC_API_KEY"))
                    .unwrap_or_default();
                if key.is_empty() {
                    anyhow::bail!("missing API key: set TESSERA_API_KEY or ANTHROPIC_API_KEY");
                }
                // TESSERA_ANTHROPIC_AUTH=bearer → `Authorization: Bearer` instead of
                // `x-api-key` (relays / ANTHROPIC_AUTH_TOKEN-style gateways; set by the
                // desktop host for provider profiles configured with Bearer auth).
                let bearer = std::env::var("TESSERA_ANTHROPIC_AUTH")
                    .map(|v| v.trim().eq_ignore_ascii_case("bearer"))
                    .unwrap_or(false);
                Ok(Arc::new(AnthropicProvider::new(base, key).with_bearer(bearer)))
            }
            other => anyhow::bail!(
                "unknown provider `{other}` (use mock | deepseek | openai-compatible | anthropic)"
            ),
        }
    }
}
