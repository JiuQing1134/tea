# Provider catalog icons — sources, license and trademark note

`crates/tea-agents/src/provider_catalog.rs` embeds one 64×64 RGBA PNG per
`ProviderCatalogEntry::icon` key from `crates/tea-agents/assets/providers/<key>.png`.
Icons have a transparent background with the artwork centered (58 px inside a
64 px canvas, rendered at 1× from the vendor's vector logo).

## How the PNGs were made

Conversion scripts live outside the repo in `D:/tea-scratch/provider-icon-convert/`
(`manifest.json`, `convert.mjs`, `monogram_and_check.py`).

- **55 brand icons**: the source SVG was loaded in headless Chromium (Playwright)
  on a 64×64 transparent page and screenshotted with `omitBackground` to RGBA PNG.
  Source SVGs sized with `width="1em" height="1em"` were given explicit 58 px
  sizing; `viewBox` preserved the aspect ratio.
- **`currentColor` glyphs**: the source SVGs are monochrome and inherit the host
  page's color. A fixed brand / legible color was substituted before rendering
  (listed below) so the PNG reads on both Tea's light default theme and the dark
  "Pure black" theme. Multi-color `*-color.svg` / logo SVGs were used unchanged.
- **`iflow`**: no brand SVG exists in the reference repos, so `iflow.png` is a
  generated monogram tile (indigo→cyan rounded square with white "iF") drawn with
  Pillow, not a vendor logo. Replace it if an official mark is supplied.

Every PNG was verified as: PNG magic, 64×64, 8-bit RGBA (color type 6), all four
corner pixels fully transparent, non-empty artwork.

## Icon sources (everything from Magpie `internal/gui/assets/icons/`)

Magpie repository: `D:/tea-scratch/magpie` (https://github.com/yetone/magpie).
Paths below are relative to `internal/gui/assets/icons/`.

| Icon key | Source file | Color substitution (source uses `currentColor` or black) |
| --- | --- | --- |
| `deepseek` | `deepseek-color.svg` | — (multi-color) |
| `anthropic` | `claude-color.svg` | — (`#D97757`) |
| `openai` | `openai.svg` | `#10A37F` |
| `gemini` | `gemini-color.svg` | — |
| `xai` | `xai.svg` | `#4B5563` |
| `kimi` | `kimi.svg` | `#6366F1` (cc-switch's Kimi icon color) |
| `moonshot` | `moonshot.svg` | `#6366F1` |
| `zhipu` | `zhipu-color.svg` | — |
| `zai` | `zai.svg` | `#3859FF` |
| `minimax` | `minimax-color.svg` | — |
| `qwen` | `qwen-color.svg` | — |
| `bailian` | `bailian-color.svg` | — |
| `volcengine` | `volcengine-color.svg` | — |
| `tencent` | `tencentcloud-color.svg` | — |
| `baidu` | `baiducloud-color.svg` | — |
| `huawei` | `huaweicloud-color.svg` | — |
| `mistral` | `mistral-color.svg` | — |
| `cerebras` | `cerebras.svg` | `#F26522` |
| `groq` | `groq.svg` | `#F55036` |
| `together` | `together-color.svg` | — |
| `fireworks` | `fireworks-color.svg` | — |
| `deepinfra` | `deepinfra-color.svg` | — |
| `novita` | `novita-color.svg` | — |
| `chutes` | `chutes.svg` | `#EA580C` |
| `nebius` | `nebius.svg` | `#2563EB` |
| `perplexity` | `perplexity-color.svg` | — |
| `modelscope` | `modelscope-color.svg` | — |
| `siliconflow` | `siliconcloud-color.svg` | — |
| `nvidia` | `nvidia-color.svg` | — |
| `github-copilot` | `githubcopilot.svg` | `#4B5563` |
| `xiaomi` | `xiaomimimo.svg` | `#FF6900` |
| `stepfun` | `stepfun-color.svg` | `#000` → `#4B5563` |
| `longcat` | `longcat.svg` | `#F97316` |
| `synthetic` | `synthetic.svg` | `#6366F1` |
| `sambanova` | `sambanova-color.svg` | — |
| `azure` | `azure-color.svg` | — |
| `aws` | `bedrock-color.svg` | — |
| `google-vertex` | `vertexai-color.svg` | — |
| `command-code` | `commandcode.svg` | `#4B5563` |
| `opencode` | `opencode.svg` | `#4B5563` |
| `alibaba` | `alibaba-color.svg` | — |
| `packycode` | `packyapi.svg` | `#2563EB` |
| `yylx` | `yylx.svg` | `#000000` → `#4B5563` |
| `aiand` | `aiand.svg` | `#4B5563` |
| `cherryin` | `cherryin-color.svg` | — (`#FF5F5F` tile) |
| `openrouter` | `openrouter.svg` | `#6366F1` |
| `vercel` | `vercel.svg` | `#4B5563` |
| `cloudflare` | `cloudflare-color.svg` | — |
| `aihubmix` | `aihubmix-color.svg` | — |
| `302ai` | `ai302-color.svg` | — |
| `zenmux` | `zenmux.svg` | `#4B5563` |
| `huggingface` | `huggingface-color.svg` | — |
| `ollama` | `ollama.svg` | `#4B5563` |
| `lmstudio` | `lmstudio.svg` | `#4B5563` |
| `vllm` | `vllm-color.svg` | — |
| `iflow` | generated monogram (no vendor source) | indigo `#4F46E5` → cyan `#06B6D4` tile, white "iF" |

## Endpoint / model-id provenance

Base URLs, Anthropic-compatible bases, auth style and example model ids in
`PROVIDER_CATALOG` were cross-checked against:

- Magpie's provider presets: `D:/tea-scratch/magpie/internal/provider/presets.go`
  (`Chat` / `Anthropic` / `Website` / `KeysURL` fields and helper functions for
  Bedrock, Vertex AI, OpenCode, Qwen Cloud, Azure, Ollama, LM Studio, …).
- Magpie's bundled model catalog: `internal/catalog/bundled/api.json.gz`
  (provider `api` bases and model ids, snapshot dated 2026-12-13).
- cc-switch presets: `D:/My agent/cc-switch/src/config/*ProviderPresets.ts`
  (PackyCode, Kimi For Coding, Command Code, OpenCode Go/Zen, Alibaba Coding Plan,
  Tencent Token Plan, SiliconFlow, Volcengine Coding Plan).
- Tea's existing presets: `crates/tea-native/src/ui/settings.rs`
  (`PROVIDER_PRESETS` — DeepSeek, Anthropic, OpenAI, OpenRouter, Command Code).
- Live unauthenticated HTTPS probes of each `base_url` / `anthropic_base_url`
  (expecting 400/401/403 from the real route rather than 404), run 2026-12-29.
  iFlow (`apis.iflow.cn`) has no Magpie/cc-switch preset; it was probed the same
  way (`/v1/chat/completions` → 200, `/v1/messages` → 400) and corroborated by
  the `iflowcn` provider entries in `D:/My agent/kilocode/packages/opencode/test/tool/fixtures/models-api.json`
  and `D:/My agent/openinterpreter/codex-rs/provider-catalog/provider_catalog.json`
  (`api` / `base_url` = `https://apis.iflow.cn/v1`, docs `https://platform.iflow.cn/en/docs`,
  first model `qwen3-coder-plus`). Its Anthropic base (`https://apis.iflow.cn`
  root, Messages at `/v1/messages`) rests on the probe alone, and its icon is a
  generated monogram — those two parts remain the least verified entry.

## License and trademark note

- Magpie is MIT-licensed (`D:/tea-scratch/magpie/LICENSE`, Copyright (c) 2026
  yetone). Its README / `docs/reference.md` credits brand icons to
  [lobehub/icons](https://github.com/lobehub/lobe-icons) (MIT, Copyright (c)
  LobeHub) alongside vendor-supplied SVGs. The converted PNGs are derived from
  those MIT-licensed icon files.
- cc-switch (`D:/My agent/cc-switch`, MIT, Copyright (c) 2025 Jason Young) was
  used only as a textual reference for provider presets and icon color hints;
  no cc-switch image files are bundled here.
- **Trademarks.** All provider names, logos and brand icons are the property of
  their respective owners (Anthropic, OpenAI, Google, DeepSeek, Moonshot AI,
  xAI, Alibaba, ByteDance, Tencent, Baidu, Huawei, and so on). They are used
  here solely to identify the services a user may connect to, in the same way a
  browser lists favicons. Inclusion does not imply sponsorship, partnership or
  endorsement by any vendor. The `iflow` icon is a Tea-generated placeholder
  monogram, not an iFlow logo.
- If a rights holder asks for an icon to be removed or replaced, delete the
  matching `assets/providers/<key>.png`, drop its arm from `provider_icons!`,
  and point the catalog entry at a neutral monogram or another entry's icon.
