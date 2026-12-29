# Agent catalog icon sources

The PNGs in `assets/agents/` are the brand icons embedded by
`tea_agents::catalog::agent_icon_png`. Every file is a **96×96, 8-bit RGBA PNG
with a transparent background**, trimmed and centred so the artwork fills an
88×88 content box inside the 96×96 canvas.

## Provenance

| Source | License | Used for |
| --- | --- | --- |
| [Magpie](https://github.com/yetone/magpie) `internal/gui/assets/icons/` | MIT (© 2026 yetone) | 40 of the 49 icons (SVG artwork and `crush.png`, `zcode.png`) |
| [Orca](https://github.com/stablyai/orca) `resources/openclaude-logo.png` | MIT (© 2026 Lovecast Inc.) | `openclaude.png` |
| Generated in-house (rounded-tile monogram) | — | `aider.png`, `continue.png`, `auggie.png`, `rovo.png`, `codebuff.png`, `freebuff.png`, `autohand.png`, `ante.png` (no source asset available) |

## Conversion

The conversion script lives outside this repository at
`D:/tea-scratch/icon-convert/convert_icons.py` (not shipped with Tea).

* **Coloured SVGs** are rendered with headless Chromium (Playwright) at 384×384
  with a transparent page background, trimmed to the alpha bounding box, scaled
  with Lanczos and centred on the 96×96 canvas.
* **Raster sources** (`crush.png`, `zcode.png`, `openclaude-logo.png`) are opened
  with Pillow, trimmed to their alpha bounding box, scaled and centred the same
  way.
* **Monochrome `currentColor` glyphs** (single-colour marks whose colour is
  supplied by the host UI in the source project) are rendered as a white glyph
  on a rounded-square tile in a brand-approximating colour, so they stay legible
  on both light and dark Tea themes.
* **Missing source assets** become a rounded-square tile with a two-letter
  monogram drawn with Pillow (`arialbd.ttf`).

### Icon key → source mapping

| Icon key | Source |
| --- | --- |
| `claude` | Magpie `claudecode-color.svg` (as authored) |
| `codex` | Magpie `codex-color.svg` (as authored) |
| `gemini` | Magpie `geminicli-color.svg` (as authored) |
| `opencode` | Magpie `opencode.svg` (mono glyph → dark tile) |
| `cursor` | Magpie `cursor.svg` (mono glyph → dark tile) |
| `copilot` | Magpie `copilot-color.svg` (as authored) |
| `cline` | Magpie `cline.svg` (mono glyph → `#5B6EF5` tile) |
| `goose` | Magpie `goose.svg` (mono glyph → `#1F2937` tile) |
| `aider` | generated monogram `A` on `#15803D` |
| `amp` | Magpie `amp-color.svg` (as authored) |
| `kilo` | Magpie `kilo.svg` (mono glyph → `#16A34A` tile) |
| `kiro` | Magpie `kiro-color.svg` (as authored) |
| `crush` | Magpie `crush.png` |
| `continue` | generated monogram `C` on `#1E293B` |
| `droid` | Magpie `factory.svg` (mono glyph → dark tile) |
| `kimi` | Magpie `kimi.svg` (mono glyph → `#2563EB` tile) |
| `qwen-code` | Magpie `qwen-color.svg` (as authored) |
| `rovo` | generated monogram `R` on `#0052CC` |
| `hermes` | Magpie `hermes.svg` (mono glyph → `#B45309` tile) |
| `openclaw` | Magpie `openclaw.svg` (as authored) |
| `grok` | Magpie `grok.svg` (mono glyph → dark tile) |
| `jcode` | Magpie `jcode.svg` (as authored) |
| `devin` | Magpie `devin.svg` (mono glyph → `#1E3A8A` tile) |
| `auggie` | generated monogram `Au` on `#0E7490` |
| `codebuddy` | Magpie `codebuddy-color.svg` (as authored) |
| `trae` | Magpie `trae.svg` (mono glyph → dark tile) |
| `qoder` | Magpie `qoder.svg` (mono glyph → `#6D28D9` tile); shared by `qoder` and `qoder-cn` |
| `antigravity` | Magpie `antigravity-color.svg` (as authored) |
| `dsh` | Magpie `deepseek-color.svg` (as authored) |
| `command-code` | Magpie `commandcode.svg` (mono glyph → dark tile) |
| `mistral-vibe` | Magpie `mistral-color.svg` (as authored) |
| `pi` | Magpie `pi.svg` (mono glyph → `#334155` tile) |
| `omp` | Magpie `omp.svg` (mono glyph → `#EA580C` tile) |
| `zcode` | Magpie `zcode.png` |
| `muse` | Magpie `meta-color.svg` (as authored) |
| `reasonix` | Magpie `reasonix-color.svg` (as authored) |
| `minimax-code` | Magpie `minimax-color.svg` (as authored) |
| `mimo-code` | Magpie `mimocode.svg` (mono glyph → `#F97316` tile) |
| `codebuff` | generated monogram `Cb` on `#7C3AED` |
| `freebuff` | generated monogram `Fb` on `#0EA5E9` |
| `autohand` | generated monogram `Ah` on `#DC2626` |
| `openclaude` | Orca `resources/openclaude-logo.png` |
| `prime-agent` | Magpie `prime-agent.svg` (mono glyph → `#4F46E5` tile) |
| `ante` | generated monogram `An` on `#111827` |
| `windsurf` | Magpie `windsurf.svg` (mono glyph → `#0D9488` tile) |
| `zed` | Magpie `zed.svg` (mono glyph → dark tile) |
| `vscode` | Magpie `vscode.svg` (mono glyph → `#007ACC` tile) |
| `openchamber` | Magpie `openchamber.svg` (as authored) |
| `dim` | Magpie `dim-color.svg` (as authored) |

## Trademarks

All product names, logos and brand marks are the property of their respective
owners. They are used here only to identify the corresponding third-party
coding agents in Tea's catalog; inclusion does not imply any affiliation with or
endorsement by those vendors. Monogram tiles and brand-approximating tile
colours for monochrome glyphs are Tea's own rendering and are not official
vendor artwork. If a vendor requests removal of its mark, drop the PNG and the
catalog row or replace it with a monogram tile.
