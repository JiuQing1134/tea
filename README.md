# Tea

Tea 是一个用 Rust 实现的编码与办公 Agent Harness，同时提供一个纯 Rust 原生桌面 IDE。仓库由两部分组成：

- **`Tea-CLI`**：Agent 内核与命令行。
- **`Tea`**：桌面端。

# 功能

- **多模型**：主适配 DeepSeek，也支持任意 OpenAI、Anthropic API。
- **工具与编辑**：代码和办公文档都支持。
- 自动检查：改过文件后自动探测并运行项目检查（只支持Rust 、Python 、C 、C++），失败结果返回模型继续修复。
- **会话与上下文**：模型自己管理自身上下文（省钱）。
- **多 Agent 与协作**：把 Claude Code、Codex、ACP 生态与 Tea 会话统一管理，支持每个 Agent 自动独立 git worktree、共享 Team 板与 Agent 互通总线。
- **扩展与生态**：MCP 客户端、第三方 Plugins、VS Code 兼容 IDE 扩展，同时接入 Claude Code / Codex / DeepSeek Skills与插件市场，可以直接安装使用。目前也能识别已经安装在Claude等agent下面的skills和插件。
- **桌面端**：纯 Rust 原生界面，提供聊天、文件树、编辑器、统一搜索、Git、调试器（DAP）、技能/插件/MCP 管理、主题与多语言。
- **可选安全审计插件 `tea-audit`**：在安装第三方 skill / plugin / MCP时做病毒检查（没办法，最近skills投毒太严重了，怕了怕了。只不过这个插件不会自动安装，需要你自己去设置里面打开，它涉及到一些语句检测，所以火绒会报毒，然后我怕有人说我自己投毒就给移除了，插件代码在仓库里面有，当然你也可以自己写这个插件，还是挺有必要的）。
- **命令行入口**：te **。
- **平台与发行**：支持 Windows、Linux、macOS。

## 构建

### 环境要求

- **Rust**：stable 工具链。仓库不包含 `rust-toolchain.toml` 或机器相关的工具链/路径配置，`.cargo/config.toml` 只保留 `xtask` 别名，可直接执行 `cargo build` / `cargo test` / `cargo xtask`。

  - Windows 使用 GNU 工具链且没有 MSVC Build Tools 时，把机器相关设置（`target-dir`、`--sysroot`、`CC` / `AR` 指向 zig 包装器等）放进用户级 `$CARGO_HOME/config.toml`；链接时需要 `dlltool.exe` 在 `PATH` 中。这些配置只影响本机，不要写进仓库。
- **Python 3**（可选）：仅 `te ab` 的 Python 任务目标需要 `python` 在 `PATH` 中；构建、测试、打包工具全部是 Rust。
- **NSIS**（可选）：仅生成 Windows 安装包时需要。

### 构建 CLI 与 workspace

```bash
cargo build --release -p tea-cli     # 产物：target/release/te（Windows 为 te.exe）
cargo build --workspace              # 构建全部 crate
cargo test --workspace               # 运行全部测试
cargo run -p tea-eval                # 运行 24 个 mock 评测场景
```

依赖已在本机缓存时可加 `--offline`：

```bash
cargo build --workspace --locked
cargo test --workspace --all-targets --locked --no-fail-fast
cargo test --workspace --doc --locked
cargo fmt --all -- --check                                         # 格式检查（rustfmt.toml）
cargo clippy --workspace --all-targets --locked -- -D warnings     # 警告即错误（clippy.toml）
```

### 构建原生桌面端

```bash
cargo build --release -p tea-native  # 产物：target/release/tea-native（Windows 为 tea-native.exe）
cargo test -p tea-native             # 桌面端单元测试与无头 UI 测试
```

- 桌面端数据：主题 / 语言 / 面板宽度 / 最近工作区保存在 `<配置目录>/ui_config.json`，服务商档案在 `<配置目录>/providers_config.json`。
- 运行桌面端时，sidecar `te` 的解析顺序为：`TEA_BIN` 环境变量 > 与 `tea-native` 同目录 > `target/{debug,release}` > `PATH`：

```bash
# Unix
TEA_BIN=target/release/te target/release/tea-native
# Windows cmd
set TEA_BIN=target\release\te.exe && target\release\tea-native.exe
```

### 常用 xtask 命令

```bash
cargo xtask release-check          # 离线门禁：格式 / clippy / 测试 / doctest / eval / CLI 冒烟 / 原生 UI / 插件 / docs-check / license-check（--online 允许联网）
cargo xtask package-installer      # 构建 release 产物与当前平台安装包到 release/（Windows：NSIS + SHA256SUMS.txt / BUILD-INFO.json；Linux：.tar.gz / .deb；macOS：.dmg / .tar.gz）
cargo xtask release-verify         # 校验 release/SHA256SUMS.txt 与 BUILD-INFO.json（哈希、大小、git 来源）
cargo xtask cli-smoke              # 独立 CLI 冒烟（mock provider，隔离的临时工作区/配置）
cargo xtask perf-check             # 运行 release 性能基准并对照 docs/perf/budgets.json
cargo xtask make-icon              # 重新生成应用图标（icons/*.png + icon.ico）
cargo xtask weak-proxy [port]      # 弱模型工具调用修复代理（默认端口 11435）
cargo xtask help                   # 查看全部命令
```

### 快速试跑（无需 API Key）

```bash
cargo run -p tea-cli -- run --provider mock --task "hello"
```

接入真实模型时，通过环境变量提供密钥（如 `DEEPSEEK_API_KEY`、`ANTHROPIC_API_KEY` 或 `TEA_API_KEY`），或使用 `te doctor` / `te provider list` 查看当前配置与可用能力。

### 注意事项

- 安装包未签名（无代码签名证书，这东西要钱，哥们穷）。
- 桌面端不内嵌终端，`Run` 菜单调用系统终端；VS Code扩展的 JS/TS 需要独立的 Node.js / Bun 子进程中运行（对的，你需要安装）。
