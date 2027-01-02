//! Provider / model service catalog + brand icons for Settings → Models & API.
//!
//! A plain `'static` list of model providers, coding-plan relays and aggregators a
//! Tea user can pick when creating a provider profile (see
//! `tea_host::providers` / `tea_native::ui::settings::PROVIDER_PRESETS` for the
//! profile fields these map onto). Each entry carries the display metadata, the
//! primary OpenAI-compatible base URL, an optional Anthropic Messages base URL,
//! the auth header style and a 64×64 RGBA PNG brand icon (embedded at compile
//! time from `crates/tea-agents/assets/providers/`).
//!
//! Endpoints, model ids and websites were verified against Magpie's provider
//! presets (`internal/provider/presets.go`), Magpie's bundled catalog
//! (`internal/catalog/bundled/api.json.gz`), cc-switch's provider presets and,
//! for the major endpoints, live unauthenticated probes (HTTP 400/401/403 from
//! the real route). Per-entry provenance is in
//! `crates/tea-agents/assets/PROVIDER-ICON-SOURCES.md`.
//!
//! Field semantics match `tea-host/src/providers.rs`:
//! - `kind`: `"openai"` → OpenAI-compatible `/chat/completions`; `"anthropic"` →
//!   Anthropic Messages `/v1/messages`; `"both"` → the same vendor serves both
//!   wire formats at `base_url` (OpenAI) and `anthropic_base_url` (Messages).
//! - `auth`: `"bearer"` (`Authorization: Bearer <key>`) or `"x-api-key"`
//!   (`x-api-key: <key>`, Anthropic style). `"both"` entries use the
//!   OpenAI-compatible default (`"bearer"`).

/// One provider / relay in [`PROVIDER_CATALOG`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProviderCatalogEntry {
    /// Stable identifier, kebab-case (e.g. `"deepseek"`, `"kimi"`, `"packycode"`).
    pub id: &'static str,
    /// Display name shown in the provider list (e.g. `"DeepSeek"`, `"Kimi For Coding"`).
    pub name: &'static str,
    /// Company / brand behind the service (e.g. `"DeepSeek"`, `"Moonshot AI"`).
    pub vendor: &'static str,
    /// Wire format: `"openai"`, `"anthropic"` or `"both"`.
    pub kind: &'static str,
    /// Primary API base URL. For `openai` / `both`: the OpenAI-compatible base
    /// (usually ends in `/v1` or `/v3`). For `anthropic` only: the Messages base.
    /// Never has a trailing slash.
    pub base_url: &'static str,
    /// Alternative Anthropic-compatible Messages base URL, or `""` when the
    /// provider has none or it is identical to `base_url`.
    pub anthropic_base_url: &'static str,
    /// Auth header style: `"bearer"` or `"x-api-key"`. For `kind == "both"` this
    /// is the OpenAI-compatible default (`"bearer"`).
    pub auth: &'static str,
    /// Example / default model id; `""` when it depends on the user's setup
    /// (local servers, Azure deployment names, …).
    pub default_model: &'static str,
    /// Console / signup / key-management URL.
    pub website: &'static str,
    /// Icon key in [`provider_icon_png`].
    pub icon: &'static str,
    /// One short line describing the service.
    pub note: &'static str,
    /// Section in the picker: `"official"` | `"coding-plan"` | `"relay"` |
    /// `"aggregator"` | `"local"`.
    pub group: &'static str,
}

/// Built-in provider / relay catalog, in picker order (official vendors first,
/// then coding plans, relays, aggregators and local servers).
pub const PROVIDER_CATALOG: &[ProviderCatalogEntry] = &[
    // ───────────────────────────── Official vendors ─────────────────────────────
    ProviderCatalogEntry {
        id: "deepseek",
        name: "DeepSeek",
        vendor: "DeepSeek",
        kind: "both",
        base_url: "https://api.deepseek.com/v1",
        anthropic_base_url: "https://api.deepseek.com/anthropic",
        auth: "bearer",
        default_model: "deepseek-flash",
        website: "https://platform.deepseek.com",
        icon: "deepseek",
        note: "Official API · OpenAI & Anthropic compatible",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "anthropic",
        name: "Anthropic (Claude)",
        vendor: "Anthropic",
        kind: "anthropic",
        base_url: "https://api.anthropic.com",
        anthropic_base_url: "",
        auth: "x-api-key",
        default_model: "claude-sonnet-5-6",
        website: "https://console.anthropic.com",
        icon: "anthropic",
        note: "Official Messages API",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "openai",
        name: "OpenAI",
        vendor: "OpenAI",
        kind: "openai",
        base_url: "https://api.openai.com/v1",
        anthropic_base_url: "",
        auth: "bearer",
        default_model: "gpt-6.3-astra",
        website: "https://platform.openai.com",
        icon: "openai",
        note: "Official API",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "gemini",
        name: "Google Gemini",
        vendor: "Google",
        kind: "openai",
        base_url: "https://generativelanguage.googleapis.com/v1beta/openai",
        anthropic_base_url: "",
        auth: "bearer",
        default_model: "gemini-4-neon",
        website: "https://aistudio.google.com",
        icon: "gemini",
        note: "Gemini Developer API (OpenAI-compatible endpoint)",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "xai",
        name: "xAI (Grok)",
        vendor: "xAI",
        kind: "both",
        base_url: "https://api.x.ai/v1",
        anthropic_base_url: "https://api.x.ai",
        auth: "bearer",
        default_model: "grok-4.6",
        website: "https://console.x.ai",
        icon: "xai",
        note: "Official API · Grok",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "moonshot",
        name: "Moonshot AI (Kimi API)",
        vendor: "Moonshot AI",
        kind: "both",
        base_url: "https://api.moonshot.ai/v1",
        anthropic_base_url: "https://api.moonshot.ai/anthropic",
        auth: "bearer",
        default_model: "kimi-k3",
        website: "https://platform.kimi.ai",
        icon: "moonshot",
        note: "Official pay-as-you-go API (Global; api.moonshot.cn for China)",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "zhipu",
        name: "Zhipu GLM (智谱)",
        vendor: "Zhipu AI",
        kind: "both",
        base_url: "https://open.bigmodel.cn/api/paas/v4",
        anthropic_base_url: "https://open.bigmodel.cn/api/anthropic",
        auth: "bearer",
        default_model: "glm-5.3",
        website: "https://open.bigmodel.cn",
        icon: "zhipu",
        note: "Official API · China",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "zai",
        name: "Z.AI (GLM)",
        vendor: "Z.ai",
        kind: "both",
        base_url: "https://api.z.ai/api/paas/v4",
        anthropic_base_url: "https://api.z.ai/api/anthropic",
        auth: "bearer",
        default_model: "glm-5.3",
        website: "https://z.ai",
        icon: "zai",
        note: "Official API · Global",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "minimax",
        name: "MiniMax",
        vendor: "MiniMax",
        kind: "both",
        base_url: "https://api.minimax.io/v1",
        anthropic_base_url: "https://api.minimax.io/anthropic",
        auth: "bearer",
        default_model: "MiniMax-M3",
        website: "https://platform.minimax.io",
        icon: "minimax",
        note: "Official API · Global (api.minimaxi.com for China)",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "qwen",
        name: "Qwen (DashScope)",
        vendor: "Alibaba",
        kind: "both",
        base_url: "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
        anthropic_base_url: "https://dashscope-intl.aliyuncs.com/apps/anthropic",
        auth: "bearer",
        default_model: "qwen3.8-max",
        website: "https://modelstudio.console.alibabacloud.com",
        icon: "qwen",
        note: "Official API · International (DashScope)",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "bailian",
        name: "Alibaba Cloud Bailian (百炼)",
        vendor: "Alibaba Cloud",
        kind: "both",
        base_url: "https://dashscope.aliyuncs.com/compatible-mode/v1",
        anthropic_base_url: "https://dashscope.aliyuncs.com/apps/anthropic",
        auth: "bearer",
        default_model: "qwen3.8-max",
        website: "https://bailian.console.aliyun.com",
        icon: "bailian",
        note: "Official API · China (Beijing)",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "volcengine",
        name: "Volcengine Ark (火山方舟)",
        vendor: "ByteDance",
        kind: "openai",
        base_url: "https://ark.cn-beijing.volces.com/api/v3",
        anthropic_base_url: "",
        auth: "bearer",
        default_model: "doubao-seed-2-1-pro-260628",
        website: "https://console.volcengine.com/ark",
        icon: "volcengine",
        note: "Pay-as-you-go Ark API · see Ark Coding Plan for Anthropic access",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "tencent",
        name: "Tencent Cloud (TokenHub)",
        vendor: "Tencent Cloud",
        kind: "both",
        base_url: "https://tokenhub.tencentmaas.com/v1",
        anthropic_base_url: "https://tokenhub.tencentmaas.com",
        auth: "bearer",
        default_model: "hy3",
        website: "https://console.cloud.tencent.com/tokenhub",
        icon: "tencent",
        note: "TokenHub pay-as-you-go API",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "baidu",
        name: "Baidu Qianfan (千帆)",
        vendor: "Baidu",
        kind: "both",
        base_url: "https://qianfan.baidubce.com/v2",
        anthropic_base_url: "https://qianfan.baidubce.com/anthropic",
        auth: "bearer",
        default_model: "qianfan-code-latest",
        website: "https://console.bce.baidu.com/qianfan",
        icon: "baidu",
        note: "Qianfan v2 API · pay-as-you-go",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "huawei",
        name: "Huawei Cloud MaaS",
        vendor: "Huawei Cloud",
        kind: "both",
        base_url: "https://api.modelarts-maas.com/openai/v1",
        anthropic_base_url: "https://api.modelarts-maas.com/anthropic",
        auth: "bearer",
        default_model: "openpangu-2.0-pro",
        website: "https://console.huaweicloud.com/modelarts",
        icon: "huawei",
        note: "ModelArts Studio MaaS · pay-as-you-go",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "mistral",
        name: "Mistral AI",
        vendor: "Mistral AI",
        kind: "openai",
        base_url: "https://api.mistral.ai/v1",
        anthropic_base_url: "",
        auth: "bearer",
        default_model: "mistral-large-latest",
        website: "https://console.mistral.ai",
        icon: "mistral",
        note: "Official API",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "cerebras",
        name: "Cerebras",
        vendor: "Cerebras",
        kind: "openai",
        base_url: "https://api.cerebras.ai/v1",
        anthropic_base_url: "",
        auth: "bearer",
        default_model: "gpt-oss-120b",
        website: "https://cloud.cerebras.ai",
        icon: "cerebras",
        note: "Fast inference cloud (open models)",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "groq",
        name: "Groq",
        vendor: "Groq",
        kind: "openai",
        base_url: "https://api.groq.com/openai/v1",
        anthropic_base_url: "",
        auth: "bearer",
        default_model: "llama-3.3-70b-versatile",
        website: "https://console.groq.com",
        icon: "groq",
        note: "Official API · fast inference",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "together",
        name: "Together AI",
        vendor: "Together AI",
        kind: "openai",
        base_url: "https://api.together.xyz/v1",
        anthropic_base_url: "",
        auth: "bearer",
        default_model: "deepseek-ai/DeepSeek-V4.1-Flash",
        website: "https://api.together.ai",
        icon: "together",
        note: "Open-model inference platform",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "fireworks",
        name: "Fireworks AI",
        vendor: "Fireworks AI",
        kind: "openai",
        base_url: "https://api.fireworks.ai/inference/v1",
        anthropic_base_url: "",
        auth: "bearer",
        default_model: "accounts/fireworks/models/deepseek-v4p1-flash-1017",
        website: "https://fireworks.ai",
        icon: "fireworks",
        note: "Open-model inference platform",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "deepinfra",
        name: "DeepInfra",
        vendor: "DeepInfra",
        kind: "openai",
        base_url: "https://api.deepinfra.com/v1/openai",
        anthropic_base_url: "",
        auth: "bearer",
        default_model: "meta-llama/Llama-3.3-70B-Instruct-Turbo",
        website: "https://deepinfra.com",
        icon: "deepinfra",
        note: "Open-model inference platform",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "novita",
        name: "Novita AI",
        vendor: "Novita AI",
        kind: "openai",
        base_url: "https://api.novita.ai/openai",
        anthropic_base_url: "",
        auth: "bearer",
        default_model: "deepseek/deepseek-v4.1-flash",
        website: "https://novita.ai",
        icon: "novita",
        note: "Open-model inference platform",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "chutes",
        name: "Chutes",
        vendor: "Chutes AI",
        kind: "openai",
        base_url: "https://llm.chutes.ai/v1",
        anthropic_base_url: "",
        auth: "bearer",
        default_model: "moonshotai/Kimi-K2.7-Code",
        website: "https://chutes.ai",
        icon: "chutes",
        note: "Decentralized open-model inference",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "nebius",
        name: "Nebius Token Factory",
        vendor: "Nebius",
        kind: "openai",
        base_url: "https://api.tokenfactory.nebius.com/v1",
        anthropic_base_url: "",
        auth: "bearer",
        default_model: "deepseek-ai/DeepSeek-V4.1-Flash-1017",
        website: "https://tokenfactory.nebius.com",
        icon: "nebius",
        note: "Open-model inference platform",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "perplexity",
        name: "Perplexity",
        vendor: "Perplexity AI",
        kind: "both",
        base_url: "https://api.perplexity.ai/orchestrator/v1",
        anthropic_base_url: "https://api.perplexity.ai/orchestrator",
        auth: "bearer",
        default_model: "sonar-pro",
        website: "https://console.perplexity.ai",
        icon: "perplexity",
        note: "Orchestrator API · Perplexity and other models",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "modelscope",
        name: "ModelScope (魔搭)",
        vendor: "ModelScope",
        kind: "openai",
        base_url: "https://api-inference.modelscope.cn/v1",
        anthropic_base_url: "",
        auth: "bearer",
        default_model: "Qwen/Qwen3-235B-A22B-Instruct-2507",
        website: "https://modelscope.cn",
        icon: "modelscope",
        note: "API-Inference · China (modelscope.ai for Global)",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "siliconflow",
        name: "SiliconFlow (硅基流动)",
        vendor: "SiliconFlow",
        kind: "both",
        base_url: "https://api.siliconflow.cn/v1",
        anthropic_base_url: "https://api.siliconflow.cn",
        auth: "bearer",
        default_model: "deepseek-ai/DeepSeek-V3",
        website: "https://cloud.siliconflow.cn",
        icon: "siliconflow",
        note: "China account · api.siliconflow.com for Global",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "nvidia",
        name: "NVIDIA NIM",
        vendor: "NVIDIA",
        kind: "openai",
        base_url: "https://integrate.api.nvidia.com/v1",
        anthropic_base_url: "",
        auth: "bearer",
        default_model: "moonshotai/kimi-k3.1-pro",
        website: "https://build.nvidia.com",
        icon: "nvidia",
        note: "Hosted NIM endpoints",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "github-copilot",
        name: "GitHub Copilot",
        vendor: "GitHub",
        kind: "openai",
        base_url: "https://api.githubcopilot.com",
        anthropic_base_url: "",
        auth: "bearer",
        default_model: "gpt-6-sol",
        website: "https://github.com/features/copilot",
        icon: "github-copilot",
        note: "Copilot subscription endpoint (GitHub token / OAuth)",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "xiaomi",
        name: "Xiaomi MiMo",
        vendor: "Xiaomi",
        kind: "both",
        base_url: "https://api.xiaomimimo.com/v1",
        anthropic_base_url: "https://api.xiaomimimo.com/anthropic",
        auth: "bearer",
        default_model: "mimo-v2.6-pro",
        website: "https://platform.xiaomimimo.com",
        icon: "xiaomi",
        note: "Pay-as-you-go API · Token Plan uses token-plan-*.xiaomimimo.com",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "stepfun",
        name: "StepFun",
        vendor: "StepFun",
        kind: "both",
        base_url: "https://api.stepfun.ai/v1",
        anthropic_base_url: "https://api.stepfun.ai",
        auth: "bearer",
        default_model: "step-3.7-flash",
        website: "https://platform.stepfun.ai",
        icon: "stepfun",
        note: "Official API · Global (api.stepfun.com for China)",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "longcat",
        name: "LongCat",
        vendor: "Meituan",
        kind: "both",
        base_url: "https://api.longcat.chat/openai/v1",
        anthropic_base_url: "https://api.longcat.chat/anthropic",
        auth: "bearer",
        default_model: "LongCat-2.5",
        website: "https://longcat.chat/platform/docs/zh/api-docs",
        icon: "longcat",
        note: "Official API · Meituan LongCat",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "synthetic",
        name: "Synthetic",
        vendor: "Synthetic",
        kind: "both",
        base_url: "https://api.synthetic.new/openai/v1",
        anthropic_base_url: "https://api.synthetic.new/anthropic",
        auth: "bearer",
        default_model: "hf:zai-org/GLM-5.3",
        website: "https://synthetic.new",
        icon: "synthetic",
        note: "Open-weights hosting (subscription or usage)",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "sambanova",
        name: "SambaNova Cloud",
        vendor: "SambaNova",
        kind: "openai",
        base_url: "https://api.sambanova.ai/v1",
        anthropic_base_url: "",
        auth: "bearer",
        default_model: "gpt-oss-120b",
        website: "https://cloud.sambanova.ai",
        icon: "sambanova",
        note: "Official API · fast inference",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "azure-openai",
        name: "Azure OpenAI",
        vendor: "Microsoft Azure",
        kind: "openai",
        base_url: "https://<resource>.openai.azure.com/openai/v1",
        anthropic_base_url: "",
        auth: "bearer",
        default_model: "",
        website: "https://ai.azure.com",
        icon: "azure",
        note: "Replace <resource> with your Azure resource · deployment name as model",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "aws-bedrock",
        name: "Amazon Bedrock",
        vendor: "AWS",
        kind: "both",
        base_url: "https://bedrock-runtime.us-east-1.amazonaws.com/openai/v1",
        anthropic_base_url: "https://bedrock-runtime.us-east-1.amazonaws.com/anthropic",
        auth: "bearer",
        default_model: "global.anthropic.claude-sonnet-5-5",
        website: "https://aws.amazon.com/bedrock",
        icon: "aws",
        note: "Bedrock API key · change region in host · inference-profile model ids",
        group: "official",
    },
    ProviderCatalogEntry {
        id: "google-vertex",
        name: "Google Vertex AI",
        vendor: "Google Cloud",
        kind: "both",
        base_url: "https://aiplatform.googleapis.com/v1/projects/{project}/locations/global/endpoints/openapi",
        anthropic_base_url: "https://aiplatform.googleapis.com/v1/projects/{project}/locations/global",
        auth: "bearer",
        default_model: "gemini-4-neon",
        website: "https://cloud.google.com/vertex-ai",
        icon: "google-vertex",
        note: "Replace {project} with your GCP project id · needs Vertex credentials",
        group: "official",
    },
    // ───────────────────────────── Coding plans ────────────────────────────────
    ProviderCatalogEntry {
        id: "kimi",
        name: "Kimi For Coding",
        vendor: "Moonshot AI",
        kind: "both",
        base_url: "https://api.kimi.com/coding/v1",
        anthropic_base_url: "https://api.kimi.com/coding",
        auth: "bearer",
        default_model: "kimi-for-coding",
        website: "https://www.kimi.com/code",
        icon: "kimi",
        note: "Coding plan subscription (China; api.kimi.ai for Global)",
        group: "coding-plan",
    },
    ProviderCatalogEntry {
        id: "command-code",
        name: "Command Code",
        vendor: "Command Code",
        kind: "both",
        base_url: "https://api.commandcode.ai/provider/v1",
        anthropic_base_url: "https://api.commandcode.ai/provider",
        auth: "bearer",
        default_model: "deepseek/deepseek-v4.1-flash",
        website: "https://commandcode.ai",
        icon: "command-code",
        note: "Coding plan subscription (Go / Pro / Max / Ultra)",
        group: "coding-plan",
    },
    ProviderCatalogEntry {
        id: "opencode-go",
        name: "OpenCode Go",
        vendor: "OpenCode",
        kind: "both",
        base_url: "https://opencode.ai/inference/go/openai/v1",
        anthropic_base_url: "https://opencode.ai/inference/go/anthropic",
        auth: "bearer",
        default_model: "glm-5.3-flash",
        website: "https://opencode.ai/go",
        icon: "opencode",
        note: "Open coding models · $10/month subscription",
        group: "coding-plan",
    },
    ProviderCatalogEntry {
        id: "iflow",
        name: "iFlow (心流)",
        vendor: "iFlow",
        kind: "both",
        base_url: "https://apis.iflow.cn/v1",
        anthropic_base_url: "https://apis.iflow.cn",
        auth: "bearer",
        default_model: "qwen3-coder-plus",
        website: "https://platform.iflow.cn",
        icon: "iflow",
        note: "iFlow CLI / 心流 coding gateway · OpenAI & Anthropic compatible",
        group: "coding-plan",
    },
    ProviderCatalogEntry {
        id: "volcengine-coding-plan",
        name: "Volcengine Ark Coding Plan",
        vendor: "ByteDance",
        kind: "both",
        base_url: "https://ark.cn-beijing.volces.com/api/coding/v3",
        anthropic_base_url: "https://ark.cn-beijing.volces.com/api/coding",
        auth: "bearer",
        default_model: "ark-code-latest",
        website: "https://www.volcengine.com/activity/codingplan",
        icon: "volcengine",
        note: "Coding Plan subscription (CN) · Agent Plan at /api/plan/v3",
        group: "coding-plan",
    },
    ProviderCatalogEntry {
        id: "tencent-coding-plan",
        name: "Tencent Cloud Token Plan",
        vendor: "Tencent Cloud",
        kind: "both",
        base_url: "https://tokenhub.tencentmaas.com/plan/v3",
        anthropic_base_url: "https://tokenhub.tencentmaas.com/plan/anthropic",
        auth: "bearer",
        default_model: "tc-code-latest",
        website: "https://console.cloud.tencent.com/tokenhub/tokenplan",
        icon: "tencent",
        note: "Token Plan subscription (个人版 / 企业版)",
        group: "coding-plan",
    },
    ProviderCatalogEntry {
        id: "alibaba-coding-plan",
        name: "Alibaba Cloud Coding Plan",
        vendor: "Alibaba Cloud",
        kind: "both",
        base_url: "https://coding.dashscope.aliyuncs.com/v1",
        anthropic_base_url: "https://coding.dashscope.aliyuncs.com/apps/anthropic",
        auth: "bearer",
        default_model: "qwen3.7-plus",
        website: "https://bailian.console.aliyun.com",
        icon: "alibaba",
        note: "Qwen Coding Plan subscription (CN; coding-intl for Global)",
        group: "coding-plan",
    },
    // ───────────────────────────── Relays ──────────────────────────────────────
    ProviderCatalogEntry {
        id: "packycode",
        name: "PackyCode",
        vendor: "PackyCode",
        kind: "both",
        base_url: "https://www.packyapi.net/v1",
        anthropic_base_url: "https://www.packyapi.net",
        auth: "bearer",
        default_model: "gpt-6.2-sol",
        website: "https://www.packyapi.net",
        icon: "packycode",
        note: "Coding plan relay (new-api) · Global endpoint cf.api.fan",
        group: "relay",
    },
    ProviderCatalogEntry {
        id: "yylx",
        name: "鱼鱼连线 (YYLX)",
        vendor: "YYLX",
        kind: "both",
        base_url: "https://app.yylx.io/v1",
        anthropic_base_url: "https://app.yylx.io",
        auth: "bearer",
        default_model: "",
        website: "https://yylx.io",
        icon: "yylx",
        note: "Relay · Auto / Global / China endpoints",
        group: "relay",
    },
    ProviderCatalogEntry {
        id: "aiand",
        name: "ai&",
        vendor: "ai&",
        kind: "both",
        base_url: "https://api.aiand.com/v1",
        anthropic_base_url: "https://api.aiand.com",
        auth: "bearer",
        default_model: "moonshotai/kimi-k3",
        website: "https://docs.aiand.com",
        icon: "aiand",
        note: "Relay · open models as vendor/model ids",
        group: "relay",
    },
    ProviderCatalogEntry {
        id: "cherryin",
        name: "CherryIN",
        vendor: "CherryIN",
        kind: "both",
        base_url: "https://open.cherryin.ai/v1",
        anthropic_base_url: "https://open.cherryin.ai",
        auth: "bearer",
        default_model: "",
        website: "https://open.cherryin.ai",
        icon: "cherryin",
        note: "Relay · OpenAI, Responses & Anthropic compatible",
        group: "relay",
    },
    // ───────────────────────────── Aggregators ─────────────────────────────────
    ProviderCatalogEntry {
        id: "openrouter",
        name: "OpenRouter",
        vendor: "OpenRouter",
        kind: "both",
        base_url: "https://openrouter.ai/api/v1",
        anthropic_base_url: "https://openrouter.ai/api",
        auth: "bearer",
        default_model: "deepseek/deepseek-v4.1-flash",
        website: "https://openrouter.ai",
        icon: "openrouter",
        note: "Aggregator · one key for hundreds of models",
        group: "aggregator",
    },
    ProviderCatalogEntry {
        id: "opencode-zen",
        name: "OpenCode Zen",
        vendor: "OpenCode",
        kind: "both",
        base_url: "https://opencode.ai/zen/v1",
        anthropic_base_url: "https://opencode.ai/zen",
        auth: "bearer",
        default_model: "gpt-6-sol",
        website: "https://opencode.ai/zen",
        icon: "opencode",
        note: "Pay-as-you-go model gateway · some free models",
        group: "aggregator",
    },
    ProviderCatalogEntry {
        id: "vercel",
        name: "Vercel AI Gateway",
        vendor: "Vercel",
        kind: "both",
        base_url: "https://ai-gateway.vercel.sh/v1",
        anthropic_base_url: "https://ai-gateway.vercel.sh",
        auth: "bearer",
        default_model: "openai/gpt-6-sol",
        website: "https://vercel.com/ai-gateway",
        icon: "vercel",
        note: "Aggregator · one key for every vendor",
        group: "aggregator",
    },
    ProviderCatalogEntry {
        id: "cloudflare",
        name: "Cloudflare Workers AI",
        vendor: "Cloudflare",
        kind: "openai",
        base_url: "https://api.cloudflare.com/client/v4/accounts/{account_id}/ai/v1",
        anthropic_base_url: "",
        auth: "bearer",
        default_model: "@cf/qwen/qwen3.8-27b",
        website: "https://developers.cloudflare.com/workers-ai",
        icon: "cloudflare",
        note: "Replace {account_id} with your Cloudflare account id",
        group: "aggregator",
    },
    ProviderCatalogEntry {
        id: "aihubmix",
        name: "AIHubMix",
        vendor: "AIHubMix",
        kind: "both",
        base_url: "https://aihubmix.com/v1",
        anthropic_base_url: "https://aihubmix.com",
        auth: "bearer",
        default_model: "gpt-6-sol",
        website: "https://aihubmix.com",
        icon: "aihubmix",
        note: "Aggregator · one key for many vendors",
        group: "aggregator",
    },
    ProviderCatalogEntry {
        id: "302ai",
        name: "302.AI",
        vendor: "302.AI",
        kind: "both",
        base_url: "https://api.302.ai/v1",
        anthropic_base_url: "https://api.302.ai",
        auth: "bearer",
        default_model: "gpt-6-sol",
        website: "https://302.ai",
        icon: "302ai",
        note: "Pay-as-you-go aggregator",
        group: "aggregator",
    },
    ProviderCatalogEntry {
        id: "zenmux",
        name: "ZenMux",
        vendor: "ZenMux",
        kind: "openai",
        base_url: "https://zenmux.ai/api/v1",
        anthropic_base_url: "",
        auth: "bearer",
        default_model: "anthropic/claude-sonnet-4.6",
        website: "https://zenmux.ai",
        icon: "zenmux",
        note: "Aggregator · one key for many vendors",
        group: "aggregator",
    },
    ProviderCatalogEntry {
        id: "huggingface",
        name: "Hugging Face Router",
        vendor: "Hugging Face",
        kind: "openai",
        base_url: "https://router.huggingface.co/v1",
        anthropic_base_url: "",
        auth: "bearer",
        default_model: "meta-llama/Llama-3.3-70B-Instruct",
        website: "https://huggingface.co",
        icon: "huggingface",
        note: "Inference Providers router",
        group: "aggregator",
    },
    // ───────────────────────────── Local servers ───────────────────────────────
    ProviderCatalogEntry {
        id: "ollama",
        name: "Ollama",
        vendor: "Ollama",
        kind: "both",
        base_url: "http://localhost:11434/v1",
        anthropic_base_url: "http://localhost:11434",
        auth: "bearer",
        default_model: "",
        website: "https://ollama.com",
        icon: "ollama",
        note: "Local server · default port 11434 (no key needed)",
        group: "local",
    },
    ProviderCatalogEntry {
        id: "lmstudio",
        name: "LM Studio",
        vendor: "LM Studio",
        kind: "openai",
        base_url: "http://localhost:1234/v1",
        anthropic_base_url: "",
        auth: "bearer",
        default_model: "",
        website: "https://lmstudio.ai",
        icon: "lmstudio",
        note: "Local server · default port 1234",
        group: "local",
    },
    ProviderCatalogEntry {
        id: "vllm",
        name: "vLLM",
        vendor: "vLLM",
        kind: "openai",
        base_url: "http://localhost:8000/v1",
        anthropic_base_url: "",
        auth: "bearer",
        default_model: "",
        website: "https://docs.vllm.ai",
        icon: "vllm",
        note: "Self-hosted OpenAI-compatible server · default port 8000",
        group: "local",
    },
];

/// Look up a catalog entry by its stable [`ProviderCatalogEntry::id`].
pub fn find_provider(id: &str) -> Option<&'static ProviderCatalogEntry> {
    PROVIDER_CATALOG.iter().find(|entry| entry.id == id)
}

macro_rules! provider_icons {
    ($($key:literal => $file:literal),* $(,)?) => {
        /// Embedded 64×64 RGBA PNG brand icon for an [`ProviderCatalogEntry::icon`]
        /// key, or `None` for an unknown key. Icons have a transparent background.
        pub fn provider_icon_png(icon: &str) -> Option<&'static [u8]> {
            match icon {
                $($key => Some(include_bytes!(concat!("../assets/providers/", $file))),)*
                _ => None,
            }
        }
    };
}

provider_icons! {
    "deepseek" => "deepseek.png",
    "anthropic" => "anthropic.png",
    "openai" => "openai.png",
    "gemini" => "gemini.png",
    "xai" => "xai.png",
    "moonshot" => "moonshot.png",
    "zhipu" => "zhipu.png",
    "zai" => "zai.png",
    "minimax" => "minimax.png",
    "qwen" => "qwen.png",
    "bailian" => "bailian.png",
    "volcengine" => "volcengine.png",
    "tencent" => "tencent.png",
    "baidu" => "baidu.png",
    "huawei" => "huawei.png",
    "mistral" => "mistral.png",
    "cerebras" => "cerebras.png",
    "groq" => "groq.png",
    "together" => "together.png",
    "fireworks" => "fireworks.png",
    "deepinfra" => "deepinfra.png",
    "novita" => "novita.png",
    "chutes" => "chutes.png",
    "nebius" => "nebius.png",
    "perplexity" => "perplexity.png",
    "modelscope" => "modelscope.png",
    "siliconflow" => "siliconflow.png",
    "nvidia" => "nvidia.png",
    "github-copilot" => "github-copilot.png",
    "xiaomi" => "xiaomi.png",
    "stepfun" => "stepfun.png",
    "longcat" => "longcat.png",
    "synthetic" => "synthetic.png",
    "sambanova" => "sambanova.png",
    "azure" => "azure.png",
    "aws" => "aws.png",
    "google-vertex" => "google-vertex.png",
    "kimi" => "kimi.png",
    "command-code" => "command-code.png",
    "opencode" => "opencode.png",
    "iflow" => "iflow.png",
    "alibaba" => "alibaba.png",
    "packycode" => "packycode.png",
    "yylx" => "yylx.png",
    "aiand" => "aiand.png",
    "cherryin" => "cherryin.png",
    "openrouter" => "openrouter.png",
    "vercel" => "vercel.png",
    "cloudflare" => "cloudflare.png",
    "aihubmix" => "aihubmix.png",
    "302ai" => "302ai.png",
    "zenmux" => "zenmux.png",
    "huggingface" => "huggingface.png",
    "ollama" => "ollama.png",
    "lmstudio" => "lmstudio.png",
    "vllm" => "vllm.png",
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

    /// Every id the Settings picker relies on by name.
    const REQUIRED_IDS: &[&str] = &[
        "packycode",
        "deepseek",
        "kimi",
        "xai",
        "anthropic",
        "openai",
        "gemini",
        "openrouter",
        "siliconflow",
        "zhipu",
        "minimax",
        "qwen",
        "bailian",
        "volcengine",
        "tencent",
        "baidu",
        "huawei",
        "mistral",
        "groq",
        "together",
        "fireworks",
        "cerebras",
        "chutes",
        "deepinfra",
        "nebius",
        "novita",
        "perplexity",
        "opencode-go",
        "command-code",
        "iflow",
        "modelscope",
        "nvidia",
        "ollama",
        "lmstudio",
        "vllm",
        "azure-openai",
        "aws-bedrock",
        "google-vertex",
    ];

    #[test]
    fn catalog_has_at_least_40_entries() {
        assert!(PROVIDER_CATALOG.len() >= 40, "expected >= 40 providers, found {}", PROVIDER_CATALOG.len());
    }

    #[test]
    fn ids_are_unique_kebab_case() {
        let mut seen = HashSet::new();
        for entry in PROVIDER_CATALOG {
            assert!(seen.insert(entry.id), "duplicate provider id `{}`", entry.id);
            assert!(!entry.id.is_empty(), "empty provider id");
            assert!(entry.id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'), "provider id `{}` is not kebab-case", entry.id);
        }
    }

    #[test]
    fn required_ids_are_present() {
        for id in REQUIRED_IDS {
            let entry = find_provider(id).unwrap_or_else(|| panic!("required provider `{id}` missing"));
            assert!(!entry.name.is_empty(), "`{id}` has no name");
        }
        // Spot-check the headline services by name as well.
        assert_eq!(find_provider("packycode").unwrap().name, "PackyCode");
        assert_eq!(find_provider("deepseek").unwrap().name, "DeepSeek");
        assert_eq!(find_provider("kimi").unwrap().name, "Kimi For Coding");
        assert_eq!(find_provider("xai").unwrap().name, "xAI (Grok)");
    }

    #[test]
    fn text_fields_are_non_empty() {
        for entry in PROVIDER_CATALOG {
            let id = entry.id;
            for (field, value) in [
                ("name", entry.name),
                ("vendor", entry.vendor),
                ("base_url", entry.base_url),
                ("website", entry.website),
                ("icon", entry.icon),
                ("note", entry.note),
                ("group", entry.group),
            ] {
                assert!(!value.trim().is_empty(), "`{id}` has empty {field}");
            }
            // base_url never carries a trailing slash (profile URLs are joined with paths).
            assert!(!entry.base_url.ends_with('/'), "`{id}` base_url has a trailing slash");
            if !entry.anthropic_base_url.is_empty() {
                assert!(!entry.anthropic_base_url.ends_with('/'), "`{id}` anthropic_base_url has a trailing slash");
                assert_ne!(entry.anthropic_base_url, entry.base_url, "`{id}` anthropic_base_url should be empty when identical to base_url");
            }
            // `both` entries must carry the alternate Messages base; `anthropic`
            // entries already have it in `base_url`, so theirs is empty.
            if entry.kind == "both" {
                assert!(!entry.anthropic_base_url.is_empty(), "`{id}` is kind=both but has no anthropic_base_url");
            } else {
                assert!(entry.anthropic_base_url.is_empty(), "`{id}` is kind={} so anthropic_base_url should be empty", entry.kind);
            }
        }
    }

    #[test]
    fn kind_auth_and_group_are_valid() {
        for entry in PROVIDER_CATALOG {
            assert!(matches!(entry.kind, "openai" | "anthropic" | "both"), "`{}` has invalid kind `{}`", entry.id, entry.kind);
            assert!(matches!(entry.auth, "bearer" | "x-api-key"), "`{}` has invalid auth `{}`", entry.id, entry.auth);
            assert!(matches!(entry.group, "official" | "coding-plan" | "relay" | "aggregator" | "local"), "`{}` has invalid group `{}`", entry.id, entry.group);
            // `both` uses the OpenAI-compatible default; only anthropic-kind entries
            // use x-api-key.
            if entry.kind != "anthropic" {
                assert_eq!(entry.auth, "bearer", "`{}` should use bearer auth", entry.id);
            }
        }
    }

    #[test]
    fn urls_are_well_formed() {
        for entry in PROVIDER_CATALOG {
            let is_local = matches!(entry.id, "ollama" | "lmstudio" | "vllm");
            let urls = [Some(entry.base_url), if entry.anthropic_base_url.is_empty() { None } else { Some(entry.anthropic_base_url) }, Some(entry.website)];
            for url in urls.into_iter().flatten() {
                assert!(!url.chars().any(|c| c.is_whitespace()), "`{}` URL has whitespace: `{url}`", entry.id);
                let https_ok = url.starts_with("https://") && url.len() > "https://".len();
                let local_ok = is_local && url.starts_with("http://localhost");
                assert!(https_ok || local_ok, "`{}` URL must start with https:// (local servers may use http://localhost): `{url}`", entry.id);
            }
            if is_local {
                assert_eq!(entry.group, "local", "`{}` should be in the local group", entry.id);
            }
        }
    }

    #[test]
    fn every_icon_resolves_to_a_64x64_rgba_png() {
        for entry in PROVIDER_CATALOG {
            let bytes = provider_icon_png(entry.icon).unwrap_or_else(|| panic!("`{}` icon `{}` has no embedded PNG", entry.id, entry.icon));
            assert!(bytes.len() > 33, "`{}` icon `{}` is too short to be a PNG", entry.id, entry.icon);
            assert!(bytes.starts_with(PNG_MAGIC), "`{}` icon `{}` does not start with the PNG magic", entry.id, entry.icon);
            // The first chunk of a PNG is IHDR: length(4) type(4) width(4) height(4)
            // bit-depth(1) color-type(1) …
            assert_eq!(&bytes[12..16], b"IHDR", "`{}` icon `{}` lacks IHDR", entry.id, entry.icon);
            let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
            let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
            assert_eq!(width, 64, "`{}` icon `{}` width", entry.id, entry.icon);
            assert_eq!(height, 64, "`{}` icon `{}` height", entry.id, entry.icon);
            assert_eq!(bytes[24], 8, "`{}` icon `{}` bit depth", entry.id, entry.icon);
            assert_eq!(bytes[25], 6, "`{}` icon `{}` is not RGBA (color type 6)", entry.id, entry.icon);
            // IEND must close the file.
            assert_eq!(&bytes[bytes.len() - 8..bytes.len() - 4], b"IEND", "`{}` icon `{}` lacks IEND", entry.id, entry.icon);
        }
    }

    #[test]
    fn icon_keys_map_to_their_own_png() {
        // Every embedded icon is reachable through its key, and distinct keys give
        // distinct images (no accidental copy/paste between entries).
        let mut by_icon: Vec<(&str, &[u8])> = Vec::new();
        for entry in PROVIDER_CATALOG {
            if by_icon.iter().any(|(key, _)| *key == entry.icon) {
                continue;
            }
            let bytes = provider_icon_png(entry.icon).expect("icon resolves");
            if let Some((other_key, _)) = by_icon.iter().find(|(_, b)| *b == bytes) {
                panic!("icons `{}` and `{}` embed identical bytes", other_key, entry.icon);
            }
            by_icon.push((entry.icon, bytes));
        }
        assert!(by_icon.len() >= 40, "expected at least 40 distinct icons");
    }

    #[test]
    fn unknown_lookups_return_none() {
        assert!(find_provider("no-such-provider").is_none());
        assert!(find_provider("").is_none());
        assert!(find_provider("DEEPSEEK").is_none());
        assert!(provider_icon_png("no-such-icon").is_none());
        assert!(provider_icon_png("").is_none());
        assert!(provider_icon_png("deepseek-color").is_none());
    }
}
