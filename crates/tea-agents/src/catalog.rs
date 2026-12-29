//! Catalog of external coding agents for the multi-agent hub.
//!
//! Every row is plain `&'static` data so the CLI (`te agents`), the native UI and
//! tests share one source of truth. Facts (ids, binary aliases, config paths,
//! ACP launch arguments) were extracted from the Orca, Magpie and cc-switch
//! reference catalogs:
//!
//! * Orca — `src/shared/agent-launch/catalog/tui-agent-config.ts`,
//!   `tui-agent-display-names.ts`, `src/main/acp/launch/acp-launch-registry.ts` and
//!   the `src/main/*/*-acp-launch-spec.ts` launch specs.
//! * Magpie — `internal/agent/agents.go`, the per-agent `*.go` files (config
//!   folders/files) and `internal/agent/about.go` (official websites).
//! * cc-switch — `src/config/appSpecs.ts` (supported apps list).
//!
//! Brand icons are bundled as 96x96 RGBA PNGs under `assets/agents/`; see
//! `assets/AGENT-ICON-SOURCES.md` for provenance and the trademark note.

/// One external coding agent in the hub catalog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AgentCatalogEntry {
    /// Stable kebab-case id, e.g. `"claude"`, `"codex"`, `"gemini"`, `"opencode"`.
    pub id: &'static str,
    /// Display name, e.g. `"Claude Code"`.
    pub name: &'static str,
    /// Vendor / publisher, e.g. `"Anthropic"`, `"OpenAI"`, `"Google"`.
    pub vendor: &'static str,
    /// `"coding-cli"` | `"coding-ide"` | `"coding-desktop"`.
    pub category: &'static str,
    /// CLI executable names / aliases to detect on PATH (first = primary).
    pub binaries: &'static [&'static str],
    /// Config files, relative to the user home, e.g. `".codex/config.toml"`.
    pub config_paths: &'static [&'static str],
    /// Config directories, relative to the user home, e.g. `".claude"`.
    pub dirs: &'static [&'static str],
    /// Icon key passed to [`agent_icon_png`].
    pub icon: &'static str,
    /// Official product or documentation URL.
    pub website: &'static str,
    /// Whether the CLI can serve Agent Client Protocol (ACP) over stdio.
    pub supports_acp: bool,
    /// Static argv appended to the binary to start ACP mode (empty when unsupported).
    pub acp_args: &'static [&'static str],
    /// One short line describing the transport / protocol, e.g. `"Native app-server protocol"`.
    pub notes: &'static str,
}

/// Category for terminal coding agents.
const CLI: &str = "coding-cli";
/// Category for full IDE applications.
const IDE: &str = "coding-ide";
/// Category for desktop apps / GUI-fronted agents.
const DESKTOP: &str = "coding-desktop";

/// The full catalog of external coding agents, ordered by prominence.
pub const AGENT_CATALOG: &[AgentCatalogEntry] = &[
    AgentCatalogEntry {
        id: "claude",
        name: "Claude Code",
        vendor: "Anthropic",
        category: CLI,
        binaries: &["claude"],
        config_paths: &[".claude/settings.json", ".claude.json"],
        dirs: &[".claude"],
        icon: "claude",
        website: "https://code.claude.com/docs",
        supports_acp: false,
        acp_args: &[],
        notes: "Native stream-json + hooks; no ACP",
    },
    AgentCatalogEntry {
        id: "codex",
        name: "Codex",
        vendor: "OpenAI",
        category: CLI,
        binaries: &["codex"],
        config_paths: &[".codex/config.toml", ".codex/auth.json", ".codex/hooks.json"],
        dirs: &[".codex"],
        icon: "codex",
        website: "https://github.com/openai/codex",
        supports_acp: false,
        acp_args: &[],
        notes: "Native app-server protocol; no ACP",
    },
    AgentCatalogEntry {
        id: "gemini",
        name: "Gemini CLI",
        vendor: "Google",
        category: CLI,
        binaries: &["gemini"],
        config_paths: &[".gemini/settings.json", ".gemini/.env"],
        dirs: &[".gemini"],
        icon: "gemini",
        website: "https://github.com/google-gemini/gemini-cli",
        supports_acp: true,
        acp_args: &["--acp", "--approval-mode", "default"],
        notes: "ACP over stdio (gemini --acp)",
    },
    AgentCatalogEntry {
        id: "opencode",
        name: "OpenCode",
        vendor: "SST",
        category: CLI,
        binaries: &["opencode"],
        config_paths: &[".config/opencode/opencode.json", ".config/opencode/opencode.jsonc"],
        dirs: &[".config/opencode"],
        icon: "opencode",
        website: "https://opencode.ai/docs/cli/",
        supports_acp: true,
        acp_args: &["acp"],
        notes: "ACP over stdio (opencode acp)",
    },
    AgentCatalogEntry {
        id: "opencode2",
        name: "OpenCode 2",
        vendor: "SST",
        category: CLI,
        binaries: &["opencode2"],
        config_paths: &[".config/opencode/opencode.json", ".config/opencode/opencode.jsonc"],
        dirs: &[".config/opencode"],
        icon: "opencode",
        website: "https://opencode.ai/v2/docs/",
        supports_acp: true,
        acp_args: &["acp"],
        notes: "ACP over stdio; 2.x alias shares OpenCode config",
    },
    AgentCatalogEntry {
        id: "cursor",
        name: "Cursor CLI",
        vendor: "Cursor (Anysphere)",
        category: CLI,
        binaries: &["cursor-agent"],
        config_paths: &[".cursor/cli-config.json", ".cursor/hooks.json"],
        dirs: &[".cursor"],
        icon: "cursor",
        website: "https://cursor.com/cli",
        supports_acp: true,
        acp_args: &["--disable-auto-update", "acp"],
        notes: "ACP over stdio (cursor-agent acp)",
    },
    AgentCatalogEntry {
        id: "copilot",
        name: "GitHub Copilot CLI",
        vendor: "GitHub",
        category: CLI,
        binaries: &["copilot", "gh-copilot"],
        config_paths: &[".copilot/settings.json", ".copilot/providers.json", ".copilot/mcp-config.json"],
        dirs: &[".copilot"],
        icon: "copilot",
        website: "https://docs.github.com/en/copilot/how-tos/set-up/install-copilot-cli",
        supports_acp: true,
        acp_args: &["--acp"],
        notes: "ACP over stdio (copilot --acp)",
    },
    AgentCatalogEntry {
        id: "cline",
        name: "Cline",
        vendor: "Cline",
        category: CLI,
        binaries: &["cline", "cline-cli"],
        config_paths: &[".cline/data/settings/providers.json", ".cline/data/settings/models.json"],
        dirs: &[".cline"],
        icon: "cline",
        website: "https://docs.cline.bot/cline-cli/overview",
        supports_acp: true,
        acp_args: &["--acp"],
        notes: "ACP over stdio (cline --acp)",
    },
    AgentCatalogEntry {
        id: "goose",
        name: "Goose",
        vendor: "Block",
        category: CLI,
        binaries: &["goose"],
        config_paths: &[".config/goose/config.yaml"],
        dirs: &[".config/goose"],
        icon: "goose",
        website: "https://block.github.io/goose",
        supports_acp: true,
        acp_args: &["acp"],
        notes: "ACP over stdio (goose acp)",
    },
    AgentCatalogEntry {
        id: "aider",
        name: "Aider",
        vendor: "Aider",
        category: CLI,
        binaries: &["aider"],
        config_paths: &[".aider.conf.yml", ".aider.model.settings.yml"],
        dirs: &[".aider"],
        icon: "aider",
        website: "https://aider.chat/docs/",
        supports_acp: false,
        acp_args: &[],
        notes: "Terminal pair-programmer; no ACP",
    },
    AgentCatalogEntry {
        id: "amp",
        name: "Amp",
        vendor: "Sourcegraph",
        category: CLI,
        binaries: &["amp"],
        config_paths: &[".config/amp/settings.json"],
        dirs: &[".config/amp"],
        icon: "amp",
        website: "https://ampcode.com/manual#install",
        supports_acp: false,
        acp_args: &[],
        notes: "Amp CLI + plugins; no ACP",
    },
    AgentCatalogEntry {
        id: "kilo",
        name: "Kilo Code",
        vendor: "Kilo Code",
        category: CLI,
        binaries: &["kilo", "kilocode"],
        config_paths: &[".kilocode/kilo.jsonc", ".kilo/kilo.jsonc", ".kilocode/opencode.json", ".kilo/opencode.json"],
        dirs: &[".kilocode", ".kilo"],
        icon: "kilo",
        website: "https://kilo.ai/docs/cli",
        supports_acp: true,
        acp_args: &["acp"],
        notes: "ACP over stdio (kilo acp)",
    },
    AgentCatalogEntry {
        id: "kiro",
        name: "Kiro",
        vendor: "AWS",
        category: CLI,
        binaries: &["kiro-cli"],
        config_paths: &[],
        dirs: &[".kiro"],
        icon: "kiro",
        website: "https://kiro.dev/docs/cli/",
        supports_acp: true,
        acp_args: &["acp", "--agent-engine", "v3", "--auth-method", "cli"],
        notes: "ACP over stdio (kiro-cli acp)",
    },
    AgentCatalogEntry {
        id: "crush",
        name: "Crush",
        vendor: "Charm",
        category: CLI,
        binaries: &["crush"],
        config_paths: &[".config/crush/crush.json", ".local/share/crush/crush.json"],
        dirs: &[".config/crush"],
        icon: "crush",
        website: "https://github.com/charmbracelet/crush",
        supports_acp: false,
        acp_args: &[],
        notes: "Charm Crush TUI; no ACP",
    },
    AgentCatalogEntry {
        id: "continue",
        name: "Continue",
        vendor: "Continue",
        category: CLI,
        binaries: &["cn", "continue"],
        config_paths: &[".continue/config.yaml", ".continue/config.json"],
        dirs: &[".continue"],
        icon: "continue",
        website: "https://docs.continue.dev/cli/quickstart",
        supports_acp: false,
        acp_args: &[],
        notes: "Continue CLI installs as cn; no ACP",
    },
    AgentCatalogEntry {
        id: "droid",
        name: "Droid",
        vendor: "Factory",
        category: CLI,
        binaries: &["droid", "factory-droid"],
        config_paths: &[".factory/settings.json", ".factory/config.json"],
        dirs: &[".factory"],
        icon: "droid",
        website: "https://docs.factory.ai/cli/getting-started/quickstart",
        supports_acp: true,
        acp_args: &["exec", "--output-format", "acp"],
        notes: "ACP over stdio (droid exec --output-format acp)",
    },
    AgentCatalogEntry {
        id: "kimi",
        name: "Kimi Code",
        vendor: "Moonshot AI",
        category: CLI,
        binaries: &["kimi", "kimi-code"],
        config_paths: &[".kimi-code/config.toml", ".kimi/config.toml"],
        dirs: &[".kimi-code", ".kimi"],
        icon: "kimi",
        website: "https://www.kimi.com/code/docs/en/kimi-code-cli/getting-started.html",
        supports_acp: true,
        acp_args: &["acp"],
        notes: "ACP over stdio (kimi acp)",
    },
    AgentCatalogEntry {
        id: "qwen-code",
        name: "Qwen Code",
        vendor: "Alibaba",
        category: CLI,
        binaries: &["qwen"],
        config_paths: &[".qwen/settings.json", ".qwen/.env"],
        dirs: &[".qwen"],
        icon: "qwen-code",
        website: "https://github.com/QwenLM/qwen-code",
        supports_acp: true,
        acp_args: &["--acp"],
        notes: "ACP over stdio (qwen --acp)",
    },
    AgentCatalogEntry {
        id: "rovo",
        name: "Rovo Dev",
        vendor: "Atlassian",
        category: CLI,
        binaries: &["acli"],
        config_paths: &[".rovodev/config.yml"],
        dirs: &[".rovodev"],
        icon: "rovo",
        website: "https://support.atlassian.com/rovo/docs/install-and-run-rovo-dev-cli-on-your-device/",
        supports_acp: false,
        acp_args: &[],
        notes: "Subcommand of acli (`acli rovodev run`); no ACP",
    },
    AgentCatalogEntry {
        id: "hermes",
        name: "Hermes Agent",
        vendor: "Nous Research",
        category: CLI,
        binaries: &["hermes", "hermes-agent"],
        config_paths: &[".hermes/config.yaml"],
        dirs: &[".hermes"],
        icon: "hermes",
        website: "https://hermes-agent.nousresearch.com/docs/",
        supports_acp: true,
        acp_args: &["acp"],
        notes: "ACP over stdio (hermes acp); `hermes --tui` for the TUI",
    },
    AgentCatalogEntry {
        id: "openclaw",
        name: "OpenClaw",
        vendor: "OpenClaw",
        category: CLI,
        binaries: &["openclaw"],
        config_paths: &[".openclaw/openclaw.json"],
        dirs: &[".openclaw"],
        icon: "openclaw",
        website: "https://openclaw.ai",
        supports_acp: false,
        acp_args: &[],
        notes: "Gateway-style agent; no ACP",
    },
    AgentCatalogEntry {
        id: "grok",
        name: "Grok Build CLI",
        vendor: "xAI",
        category: CLI,
        binaries: &["grok"],
        config_paths: &[".grok/config.toml", ".grok/auth.json"],
        dirs: &[".grok"],
        icon: "grok",
        website: "https://x.ai/cli",
        supports_acp: true,
        acp_args: &["agent", "stdio"],
        notes: "ACP over stdio (grok agent stdio)",
    },
    AgentCatalogEntry {
        id: "jcode",
        name: "Jcode",
        vendor: "Jcode",
        category: CLI,
        binaries: &["jcode"],
        config_paths: &[".jcode/config.toml"],
        dirs: &[".jcode"],
        icon: "jcode",
        website: "https://github.com/1jehuang/jcode",
        supports_acp: false,
        acp_args: &[],
        notes: "TUI agent; no ACP",
    },
    AgentCatalogEntry {
        id: "devin",
        name: "Devin CLI",
        vendor: "Cognition",
        category: CLI,
        binaries: &["devin"],
        config_paths: &[".config/devin/config.json"],
        dirs: &[".config/devin"],
        icon: "devin",
        website: "https://devin.ai/cli",
        supports_acp: true,
        acp_args: &["acp", "--process-model", "in-process"],
        notes: "ACP over stdio (devin acp)",
    },
    AgentCatalogEntry {
        id: "auggie",
        name: "Auggie",
        vendor: "Augment Code",
        category: CLI,
        binaries: &["auggie"],
        config_paths: &[],
        dirs: &[".augment"],
        icon: "auggie",
        website: "https://docs.augmentcode.com/cli/overview",
        supports_acp: true,
        acp_args: &["--acp"],
        notes: "ACP over stdio (auggie --acp)",
    },
    AgentCatalogEntry {
        id: "codebuddy",
        name: "CodeBuddy",
        vendor: "Tencent",
        category: CLI,
        binaries: &["codebuddy", "cbc"],
        config_paths: &[".codebuddy/settings.json", ".codebuddy/models.json"],
        dirs: &[".codebuddy"],
        icon: "codebuddy",
        website: "https://www.codebuddy.ai/cli",
        supports_acp: true,
        acp_args: &["--acp"],
        notes: "ACP over stdio (codebuddy --acp)",
    },
    AgentCatalogEntry {
        id: "trae",
        name: "Trae",
        vendor: "ByteDance",
        category: CLI,
        binaries: &["traecli"],
        config_paths: &[],
        dirs: &[".trae-cn", ".trae"],
        icon: "trae",
        website: "https://docs.trae.cn/cli_get-started-with-trae-cli",
        supports_acp: false,
        acp_args: &[],
        notes: "TRAE CN CLI (traecli); no ACP",
    },
    AgentCatalogEntry {
        id: "qoder",
        name: "Qoder CLI",
        vendor: "Qoder",
        category: CLI,
        binaries: &["qodercli", "qoder"],
        config_paths: &[".qoder/settings.json"],
        dirs: &[".qoder"],
        icon: "qoder",
        website: "https://docs.qoder.com/cli/overview",
        supports_acp: false,
        acp_args: &[],
        notes: "Qoder CLI; ACP only in the China build",
    },
    AgentCatalogEntry {
        id: "qoder-cn",
        name: "Qoder CLI China",
        vendor: "Qoder",
        category: CLI,
        binaries: &["qoderclicn", "qodercn"],
        config_paths: &[".qoder-cn/settings.json"],
        dirs: &[".qoder-cn"],
        icon: "qoder",
        website: "https://docs.qoder.cn/cli/overview",
        supports_acp: true,
        acp_args: &["--acp"],
        notes: "ACP over stdio (qoderclicn --acp)",
    },
    AgentCatalogEntry {
        id: "antigravity",
        name: "Antigravity",
        vendor: "Google",
        category: CLI,
        binaries: &["agy"],
        config_paths: &[".gemini/antigravity-cli/settings.json", ".gemini/config/config.json", ".antigravity/settings.json"],
        dirs: &[".gemini/antigravity-cli", ".antigravity"],
        icon: "antigravity",
        website: "https://antigravity.google/docs/getting-started?tab=cli",
        supports_acp: true,
        acp_args: &["acp"],
        notes: "ACP over stdio (agy acp)",
    },
    AgentCatalogEntry {
        id: "dsh",
        name: "DeepSeek Harness",
        vendor: "DeepSeek",
        category: CLI,
        binaries: &["dsh", "dsh-tui", "dst"],
        config_paths: &[".dsh/config.yaml", ".dsh/cordis.patch.yml", ".dsh/.env"],
        dirs: &[".dsh"],
        icon: "dsh",
        website: "https://github.com/deepseek-ai/deepseek-harness",
        supports_acp: true,
        acp_args: &["--profile", "acp"],
        notes: "ACP over stdio (dsh --profile acp); `dsh-tui` is the TUI",
    },
    AgentCatalogEntry {
        id: "command-code",
        name: "Command Code",
        vendor: "Command Code",
        category: CLI,
        binaries: &["command-code"],
        config_paths: &[".commandcode/settings.json", ".commandcode/providers.json"],
        dirs: &[".commandcode"],
        icon: "command-code",
        website: "https://commandcode.ai/docs/quickstart",
        supports_acp: false,
        acp_args: &[],
        notes: "TUI agent; no ACP",
    },
    AgentCatalogEntry {
        id: "mistral-vibe",
        name: "Mistral Vibe",
        vendor: "Mistral AI",
        category: CLI,
        binaries: &["vibe", "mistral-vibe"],
        config_paths: &[".vibe/config.toml", ".vibe/.env"],
        dirs: &[".vibe"],
        icon: "mistral-vibe",
        website: "https://github.com/mistralai/mistral-vibe",
        supports_acp: false,
        acp_args: &[],
        notes: "Mistral's Vibe CLI; no ACP",
    },
    AgentCatalogEntry {
        id: "pi",
        name: "Pi",
        vendor: "Earendil Works",
        category: CLI,
        binaries: &["pi"],
        config_paths: &[".pi/agent/settings.json", ".pi/agent/auth.json", ".pi/agent/models.json"],
        dirs: &[".pi/agent"],
        icon: "pi",
        website: "https://pi.dev",
        supports_acp: false,
        acp_args: &[],
        notes: "Pi coding agent; no ACP",
    },
    AgentCatalogEntry {
        id: "omp",
        name: "OMP",
        vendor: "Oh My Pi",
        category: CLI,
        binaries: &["omp", "oh-my-pi"],
        config_paths: &[".omp/agent/config.yml", ".omp/agent/models.yml"],
        dirs: &[".omp/agent"],
        icon: "omp",
        website: "https://omp.sh",
        supports_acp: true,
        acp_args: &["acp"],
        notes: "ACP over stdio (omp acp)",
    },
    AgentCatalogEntry {
        id: "zcode",
        name: "ZCode",
        vendor: "Z.ai",
        category: CLI,
        binaries: &["zcode", "z-code"],
        config_paths: &[".zcode/v2/config.json", ".zcode/v2/provider_config.json"],
        dirs: &[".zcode"],
        icon: "zcode",
        website: "https://zcode.z.ai",
        supports_acp: false,
        acp_args: &[],
        notes: "Z.ai's ZCode CLI; no ACP",
    },
    AgentCatalogEntry {
        id: "muse",
        name: "Muse Code",
        vendor: "Meta",
        category: CLI,
        binaries: &["muse", "muse-code"],
        config_paths: &[".config/muse/settings.json"],
        dirs: &[".config/muse"],
        icon: "muse",
        website: "https://dev.meta.ai/docs/muse-code",
        supports_acp: true,
        acp_args: &["acp"],
        notes: "ACP over stdio (muse acp)",
    },
    AgentCatalogEntry {
        id: "reasonix",
        name: "Reasonix",
        vendor: "Reasonix",
        category: CLI,
        binaries: &["reasonix"],
        config_paths: &[".reasonix/config.toml", ".reasonix/.env"],
        dirs: &[".reasonix"],
        icon: "reasonix",
        website: "https://reasonix.io",
        supports_acp: false,
        acp_args: &[],
        notes: "DeepSeek-native TUI agent; no ACP",
    },
    AgentCatalogEntry {
        id: "minimax-code",
        name: "MiniMax Code",
        vendor: "MiniMax",
        category: CLI,
        binaries: &["mcode"],
        config_paths: &[".minimax/config.yaml"],
        dirs: &[".minimax"],
        icon: "minimax-code",
        website: "https://code.minimax.io",
        supports_acp: false,
        acp_args: &[],
        notes: "MiniMax Code CLI (mcode); no ACP",
    },
    AgentCatalogEntry {
        id: "mimo-code",
        name: "MiMo Code",
        vendor: "Xiaomi",
        category: CLI,
        binaries: &["mimo"],
        config_paths: &[".config/mimocode/mimocode.json", ".config/mimocode/mimocode.jsonc"],
        dirs: &[".config/mimocode"],
        icon: "mimo-code",
        website: "https://github.com/XiaomiMiMo/MiMo-Code",
        supports_acp: true,
        acp_args: &["acp"],
        notes: "ACP over stdio (mimo acp)",
    },
    AgentCatalogEntry {
        id: "codebuff",
        name: "Codebuff",
        vendor: "Codebuff",
        category: CLI,
        binaries: &["codebuff"],
        config_paths: &[],
        dirs: &[],
        icon: "codebuff",
        website: "https://www.codebuff.com/docs/help/quick-start",
        supports_acp: false,
        acp_args: &[],
        notes: "Codebuff CLI; no ACP; config location not verified",
    },
    AgentCatalogEntry {
        id: "freebuff",
        name: "Freebuff",
        vendor: "Codebuff",
        category: CLI,
        binaries: &["freebuff"],
        config_paths: &[],
        dirs: &[],
        icon: "freebuff",
        website: "https://freebuff.com/cli",
        supports_acp: false,
        acp_args: &[],
        notes: "Free tier of Codebuff; no ACP; config location not verified",
    },
    AgentCatalogEntry {
        id: "autohand",
        name: "Autohand Code",
        vendor: "Autohand",
        category: CLI,
        binaries: &["autohand"],
        config_paths: &[],
        dirs: &[],
        icon: "autohand",
        website: "https://github.com/autohandai/code-cli",
        supports_acp: false,
        acp_args: &[],
        notes: "Autohand Code CLI; no ACP; config location not verified",
    },
    AgentCatalogEntry {
        id: "openclaude",
        name: "OpenClaude",
        vendor: "OpenClaude",
        category: CLI,
        binaries: &["openclaude"],
        config_paths: &[".openclaude/settings.json"],
        dirs: &[".openclaude"],
        icon: "openclaude",
        website: "https://openclaude.gitlawb.com/",
        supports_acp: false,
        acp_args: &[],
        notes: "Claude Code-compatible CLI; no ACP",
    },
    AgentCatalogEntry {
        id: "prime-agent",
        name: "Prime Agent",
        vendor: "Prime Intellect",
        category: CLI,
        binaries: &["prime-agent"],
        config_paths: &[".prime/agent/settings.json", ".prime/agent/models.json"],
        dirs: &[".prime/agent"],
        icon: "prime-agent",
        website: "https://github.com/PrimeIntellect-ai/prime-agent",
        supports_acp: false,
        acp_args: &[],
        notes: "Pi-family agent; no ACP",
    },
    AgentCatalogEntry {
        id: "ante",
        name: "Ante",
        vendor: "Antigma Labs",
        category: CLI,
        binaries: &["ante"],
        config_paths: &[".ante/settings.json", ".ante/catalog.json"],
        dirs: &[".ante"],
        icon: "ante",
        website: "https://antigma.ai",
        supports_acp: false,
        acp_args: &[],
        notes: "Ante preview CLI; no ACP",
    },
    AgentCatalogEntry {
        id: "windsurf",
        name: "Windsurf",
        vendor: "Cognition (Windsurf)",
        category: IDE,
        binaries: &["windsurf"],
        config_paths: &[],
        dirs: &[".windsurf", ".codeium/windsurf"],
        icon: "windsurf",
        website: "https://windsurf.com",
        supports_acp: false,
        acp_args: &[],
        notes: "AI IDE; no ACP CLI",
    },
    AgentCatalogEntry {
        id: "zed",
        name: "Zed",
        vendor: "Zed Industries",
        category: IDE,
        binaries: &["zed"],
        config_paths: &[".config/zed/settings.json"],
        dirs: &[".config/zed"],
        icon: "zed",
        website: "https://zed.dev",
        supports_acp: false,
        acp_args: &[],
        notes: "Editor with a native agent panel (ACP client)",
    },
    AgentCatalogEntry {
        id: "vscode",
        name: "Visual Studio Code",
        vendor: "Microsoft",
        category: IDE,
        binaries: &["code"],
        config_paths: &[".config/Code/User/settings.json"],
        dirs: &[".vscode"],
        icon: "vscode",
        website: "https://code.visualstudio.com",
        supports_acp: false,
        acp_args: &[],
        notes: "Agent extensions (Copilot, Cline, ...); no ACP CLI",
    },
    AgentCatalogEntry {
        id: "openchamber",
        name: "OpenChamber",
        vendor: "OpenChamber",
        category: DESKTOP,
        binaries: &["openchamber"],
        config_paths: &[".config/openchamber/preferences.json", ".config/openchamber/settings.json"],
        dirs: &[".config/openchamber"],
        icon: "openchamber",
        website: "https://openchamber.dev",
        supports_acp: false,
        acp_args: &[],
        notes: "Desktop/web UI over OpenCode; no ACP",
    },
    AgentCatalogEntry {
        id: "dim",
        name: "DimCode",
        vendor: "DimCode",
        category: CLI,
        binaries: &["dima"],
        config_paths: &[],
        dirs: &[".dimcode-alpha"],
        icon: "dim",
        website: "https://github.com/arcships/dim",
        supports_acp: false,
        acp_args: &[],
        notes: "Dim CLI (dima); no ACP",
    },
];

/// Look up a catalog entry by id or by any of its binary aliases (case-insensitive).
pub fn find_agent(id: &str) -> Option<&'static AgentCatalogEntry> {
    let needle = id.trim();
    if needle.is_empty() {
        return None;
    }
    AGENT_CATALOG.iter().find(|entry| entry.id.eq_ignore_ascii_case(needle) || entry.binaries.iter().any(|bin| bin.eq_ignore_ascii_case(needle)))
}

/// Embedded 96x96 RGBA brand icon bytes (PNG) for an icon key from [`AGENT_CATALOG`].
pub fn agent_icon_png(icon: &str) -> Option<&'static [u8]> {
    let bytes: &'static [u8] = match icon {
        "aider" => include_bytes!("../assets/agents/aider.png"),
        "amp" => include_bytes!("../assets/agents/amp.png"),
        "ante" => include_bytes!("../assets/agents/ante.png"),
        "antigravity" => include_bytes!("../assets/agents/antigravity.png"),
        "auggie" => include_bytes!("../assets/agents/auggie.png"),
        "autohand" => include_bytes!("../assets/agents/autohand.png"),
        "claude" => include_bytes!("../assets/agents/claude.png"),
        "cline" => include_bytes!("../assets/agents/cline.png"),
        "codebuddy" => include_bytes!("../assets/agents/codebuddy.png"),
        "codebuff" => include_bytes!("../assets/agents/codebuff.png"),
        "codex" => include_bytes!("../assets/agents/codex.png"),
        "command-code" => include_bytes!("../assets/agents/command-code.png"),
        "continue" => include_bytes!("../assets/agents/continue.png"),
        "copilot" => include_bytes!("../assets/agents/copilot.png"),
        "crush" => include_bytes!("../assets/agents/crush.png"),
        "cursor" => include_bytes!("../assets/agents/cursor.png"),
        "devin" => include_bytes!("../assets/agents/devin.png"),
        "dim" => include_bytes!("../assets/agents/dim.png"),
        "droid" => include_bytes!("../assets/agents/droid.png"),
        "dsh" => include_bytes!("../assets/agents/dsh.png"),
        "freebuff" => include_bytes!("../assets/agents/freebuff.png"),
        "gemini" => include_bytes!("../assets/agents/gemini.png"),
        "goose" => include_bytes!("../assets/agents/goose.png"),
        "grok" => include_bytes!("../assets/agents/grok.png"),
        "hermes" => include_bytes!("../assets/agents/hermes.png"),
        "jcode" => include_bytes!("../assets/agents/jcode.png"),
        "kilo" => include_bytes!("../assets/agents/kilo.png"),
        "kimi" => include_bytes!("../assets/agents/kimi.png"),
        "kiro" => include_bytes!("../assets/agents/kiro.png"),
        "mimo-code" => include_bytes!("../assets/agents/mimo-code.png"),
        "minimax-code" => include_bytes!("../assets/agents/minimax-code.png"),
        "mistral-vibe" => include_bytes!("../assets/agents/mistral-vibe.png"),
        "muse" => include_bytes!("../assets/agents/muse.png"),
        "omp" => include_bytes!("../assets/agents/omp.png"),
        "openchamber" => include_bytes!("../assets/agents/openchamber.png"),
        "openclaude" => include_bytes!("../assets/agents/openclaude.png"),
        "openclaw" => include_bytes!("../assets/agents/openclaw.png"),
        "opencode" => include_bytes!("../assets/agents/opencode.png"),
        "pi" => include_bytes!("../assets/agents/pi.png"),
        "prime-agent" => include_bytes!("../assets/agents/prime-agent.png"),
        "qoder" => include_bytes!("../assets/agents/qoder.png"),
        "qwen-code" => include_bytes!("../assets/agents/qwen-code.png"),
        "reasonix" => include_bytes!("../assets/agents/reasonix.png"),
        "rovo" => include_bytes!("../assets/agents/rovo.png"),
        "trae" => include_bytes!("../assets/agents/trae.png"),
        "vscode" => include_bytes!("../assets/agents/vscode.png"),
        "windsurf" => include_bytes!("../assets/agents/windsurf.png"),
        "zcode" => include_bytes!("../assets/agents/zcode.png"),
        "zed" => include_bytes!("../assets/agents/zed.png"),
        _ => return None,
    };
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    const PNG_MAGIC: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

    fn is_valid_png_96_rgba(bytes: &[u8]) -> bool {
        if bytes.len() < 33 || !bytes.starts_with(PNG_MAGIC) {
            return false;
        }
        // IHDR chunk: width/height are big-endian u32 at offsets 16 and 20,
        // followed by bit depth (8) and color type (6 = RGBA).
        let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
        let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
        width == 96 && height == 96 && bytes[24] == 8 && bytes[25] == 6
    }

    #[test]
    fn catalog_has_at_least_45_entries() {
        // Hard floor is 35 per the multi-agent hub plan; the catalog ships 50+.
        assert!(AGENT_CATALOG.len() >= 35, "catalog has only {} entries (hard floor 35)", AGENT_CATALOG.len());
        assert!(AGENT_CATALOG.len() >= 45, "catalog has only {} entries, expected at least 45", AGENT_CATALOG.len());
    }

    #[test]
    fn ids_are_unique_and_fields_are_non_empty() {
        let mut ids = HashSet::new();
        let mut names = HashSet::new();
        for entry in AGENT_CATALOG {
            assert!(ids.insert(entry.id), "duplicate catalog id: {}", entry.id);
            assert!(!entry.name.trim().is_empty(), "{}: empty name", entry.id);
            assert!(!entry.vendor.trim().is_empty(), "{}: empty vendor", entry.id);
            assert!(!entry.binaries.is_empty(), "{}: needs at least one binary name", entry.id);
            assert!(entry.binaries.iter().all(|bin| !bin.trim().is_empty()), "{}: empty binary alias", entry.id);
            assert!(matches!(entry.category, "coding-cli" | "coding-ide" | "coding-desktop"), "{}: unknown category {:?}", entry.id, entry.category);
            assert!(entry.website.starts_with("https://"), "{}: website should be https, got {:?}", entry.id, entry.website);
            assert!(!entry.notes.trim().is_empty(), "{}: empty notes", entry.id);
            assert!(!entry.icon.trim().is_empty(), "{}: empty icon key", entry.id);
            assert!(
                entry.config_paths.iter().all(|path| !path.starts_with('/') && !path.contains('\\')),
                "{}: config_paths must be home-relative with forward slashes",
                entry.id
            );
            assert!(entry.dirs.iter().all(|dir| !dir.starts_with('/') && !dir.contains('\\')), "{}: dirs must be home-relative with forward slashes", entry.id);
            assert!(names.insert(entry.name.to_ascii_lowercase()));
            let id = entry.id;
            assert!(id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'), "{id}: id must be kebab-case ascii");
        }
    }

    #[test]
    fn binary_aliases_are_unique_across_entries() {
        let mut seen = HashSet::new();
        for entry in AGENT_CATALOG {
            for bin in entry.binaries {
                let lowered = bin.to_ascii_lowercase();
                assert!(seen.insert(lowered.clone()), "binary alias {:?} declared by more than one catalog entry (also {})", bin, entry.id);
            }
            // An entry id must not collide with another entry's binary alias.
            assert!(
                AGENT_CATALOG.iter().all(|other| other.id == entry.id || !other.binaries.iter().any(|bin| bin.eq_ignore_ascii_case(entry.id))),
                "{}: id collides with another entry's binary alias",
                entry.id
            );
        }
    }

    #[test]
    fn every_entry_has_a_valid_embedded_png_icon() {
        for entry in AGENT_CATALOG {
            let bytes = agent_icon_png(entry.icon).unwrap_or_else(|| panic!("{}: icon {:?} is not embedded", entry.id, entry.icon));
            assert!(bytes.starts_with(PNG_MAGIC), "{}: icon {:?} does not start with the PNG signature", entry.id, entry.icon);
            assert!(is_valid_png_96_rgba(bytes), "{}: icon {:?} is not a 96x96 8-bit RGBA PNG ({} bytes)", entry.id, entry.icon, bytes.len());
        }
    }

    #[test]
    fn all_embedded_icons_are_reachable_from_the_catalog() {
        let catalog_icons: HashSet<&str> = AGENT_CATALOG.iter().map(|entry| entry.icon).collect();
        for icon in [
            "aider",
            "amp",
            "ante",
            "antigravity",
            "auggie",
            "autohand",
            "claude",
            "cline",
            "codebuddy",
            "codebuff",
            "codex",
            "command-code",
            "continue",
            "copilot",
            "crush",
            "cursor",
            "devin",
            "dim",
            "droid",
            "dsh",
            "freebuff",
            "gemini",
            "goose",
            "grok",
            "hermes",
            "jcode",
            "kilo",
            "kimi",
            "kiro",
            "mimo-code",
            "minimax-code",
            "mistral-vibe",
            "muse",
            "omp",
            "openchamber",
            "openclaude",
            "openclaw",
            "opencode",
            "pi",
            "prime-agent",
            "qoder",
            "qwen-code",
            "reasonix",
            "rovo",
            "trae",
            "vscode",
            "windsurf",
            "zcode",
            "zed",
        ] {
            assert!(catalog_icons.contains(icon), "embedded icon {icon:?} is not referenced by any catalog entry");
            let bytes = agent_icon_png(icon).unwrap_or_else(|| panic!("icon {icon:?} missing"));
            assert!(is_valid_png_96_rgba(bytes), "icon {icon:?} is not 96x96 RGBA");
        }
        assert!(agent_icon_png("definitely-not-an-icon").is_none());
    }

    #[test]
    fn find_agent_matches_core_agents_by_id() {
        for (query, expected_id) in
            [("claude", "claude"), ("codex", "codex"), ("gemini", "gemini"), ("opencode", "opencode"), ("cursor", "cursor"), ("copilot", "copilot")]
        {
            let entry = find_agent(query).unwrap_or_else(|| panic!("{query} not found"));
            assert_eq!(entry.id, expected_id);
            assert!(!entry.binaries.is_empty());
        }
    }

    #[test]
    fn find_agent_is_case_insensitive_and_matches_binary_aliases() {
        assert_eq!(find_agent("Claude").map(|e| e.id), Some("claude"));
        assert_eq!(find_agent("CODEX").map(|e| e.id), Some("codex"));
        assert_eq!(find_agent("Gemini").map(|e| e.id), Some("gemini"));
        // Binary aliases resolve to their owning entry.
        assert_eq!(find_agent("cursor-agent").map(|e| e.id), Some("cursor"));
        assert_eq!(find_agent("agy").map(|e| e.id), Some("antigravity"));
        assert_eq!(find_agent("kiro-cli").map(|e| e.id), Some("kiro"));
        assert_eq!(find_agent("qwen").map(|e| e.id), Some("qwen-code"));
        assert_eq!(find_agent("mcode").map(|e| e.id), Some("minimax-code"));
        assert_eq!(find_agent("dsh-tui").map(|e| e.id), Some("dsh"));
        assert_eq!(find_agent("oh-my-pi").map(|e| e.id), Some("omp"));
        assert_eq!(find_agent("acli").map(|e| e.id), Some("rovo"));
        assert_eq!(find_agent("dima").map(|e| e.id), Some("dim"));
        assert_eq!(find_agent("  Claude  ").map(|e| e.id), Some("claude"));
        assert!(find_agent("").is_none());
        assert!(find_agent("no-such-agent").is_none());
    }

    #[test]
    fn at_least_15_agents_support_acp_with_static_args() {
        let acp: Vec<&AgentCatalogEntry> = AGENT_CATALOG.iter().filter(|entry| entry.supports_acp).collect();
        assert!(acp.len() >= 15, "only {} ACP-capable agents, expected at least 15", acp.len());
        for entry in &acp {
            assert!(!entry.acp_args.is_empty(), "{}: supports_acp is true but acp_args is empty", entry.id);
            assert!(
                entry.acp_args.iter().all(|arg| !arg.trim().is_empty() && !arg.contains(' ')),
                "{}: acp_args must be static argv tokens, got {:?}",
                entry.id,
                entry.acp_args
            );
            assert!(entry.notes.to_ascii_lowercase().contains("acp"), "{}: ACP entry should mention ACP in notes", entry.id);
        }
        for entry in AGENT_CATALOG.iter().filter(|entry| !entry.supports_acp) {
            assert!(entry.acp_args.is_empty(), "{}: acp_args must be empty when supports_acp is false", entry.id);
        }
    }

    #[test]
    fn claude_and_codex_carry_their_expected_homes() {
        let claude = find_agent("claude").expect("claude");
        assert_eq!(claude.name, "Claude Code");
        assert_eq!(claude.vendor, "Anthropic");
        assert_eq!(claude.binaries, &["claude"]);
        assert!(claude.dirs.contains(&".claude"));
        assert!(claude.config_paths.contains(&".claude/settings.json"));
        assert!(!claude.supports_acp);

        let codex = find_agent("codex").expect("codex");
        assert_eq!(codex.name, "Codex");
        assert_eq!(codex.vendor, "OpenAI");
        assert_eq!(codex.binaries, &["codex"]);
        assert!(codex.dirs.contains(&".codex"));
        assert!(codex.config_paths.contains(&".codex/config.toml"));
        assert!(!codex.supports_acp);
    }

    #[test]
    fn acp_args_match_reference_launch_specs() {
        let cases: &[(&str, &[&str])] = &[
            ("grok", &["agent", "stdio"]),
            ("opencode", &["acp"]),
            ("omp", &["acp"]),
            ("antigravity", &["acp"]),
            ("copilot", &["--acp"]),
            ("kimi", &["acp"]),
            ("cursor", &["--disable-auto-update", "acp"]),
            ("hermes", &["acp"]),
            ("kiro", &["acp", "--agent-engine", "v3", "--auth-method", "cli"]),
            ("goose", &["acp"]),
            ("auggie", &["--acp"]),
            ("kilo", &["acp"]),
            ("mimo-code", &["acp"]),
            ("gemini", &["--acp", "--approval-mode", "default"]),
            ("droid", &["exec", "--output-format", "acp"]),
            ("qwen-code", &["--acp"]),
            ("cline", &["--acp"]),
            ("devin", &["acp", "--process-model", "in-process"]),
            ("codebuddy", &["--acp"]),
            ("muse", &["acp"]),
            ("dsh", &["--profile", "acp"]),
            ("qoder-cn", &["--acp"]),
            ("opencode2", &["acp"]),
        ];
        for (id, expected) in cases {
            let entry = find_agent(id).unwrap_or_else(|| panic!("{id} missing"));
            assert!(entry.supports_acp, "{id} should support ACP");
            assert_eq!(entry.acp_args, *expected, "{id}: ACP argv drifted from launch spec");
        }
    }
}
