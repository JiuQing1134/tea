# Tea

Tea 是一个用 Rust 实现的编码与办公 Agent Harness，同时提供一个纯 Rust 原生桌面 IDE（eframe / egui + OpenGL，无 WebView、无 JavaScript）。仓库只包含 Rust 代码，由两部分组成：

- **`te`（`crates/tea-cli`）**：Agent 内核与命令行。负责上下文工程、多模型接入、工具调度、权限审批、完成验证、安全隔离与会话事件日志。
- **`tea-native`（`crates/tea-native`）**：桌面端。通过 JSONL RPC 驱动同一个 `te` sidecar，提供聊天、文件编辑、搜索、Git、多 Agent 编排、办公文档预览等界面。

## 简介

Tea 把「可靠执行任务的 agent 内核」与「日常可用的编辑器界面」做在一起：

- **多模型**：主适配 DeepSeek，也支持任意 OpenAI-compatible 端点、Anthropic Messages API 与离线 Mock（Mock 仅用于 CLI/测试，桌面端不提供）。服务商档案与密钥在 `<配置目录>/providers_config.json` 管理，也可用 `te provider list|set|remove` 维护。
- **工具与编辑**：读写/编辑/多文件补丁/撤销、glob/grep、shell（超时杀进程树、后台任务）、Office 文档（docx / pptx / xlsx）读写检查、网页抓取、子代理、todo、技能、插件市场等；写入类工具带文件锁与变更账本，支持统一撤销。
- **权限与安全**：三档策略模式（`read-only` / `workspace-write` / `full-access`，桌面端与 CLI 默认 `workspace-write`）、交互审批与持久授权规则、shell 静态分析与灾难性命令拦截、外部内容 taint 注入防护、密钥脱敏、跨平台沙箱（Windows Job Object / lowbox，Linux bwrap + Landlock，macOS Seatbelt）。
- **完成门禁与自动验证**：改过文件后自动探测并运行项目检查（Rust / Python / C / C++），失败结果回灌模型继续修复；可选 LLM verifier、引用存在性检查与范围审计。
- **会话与上下文**：只追加事件日志（`events.jsonl`）支持崩溃恢复、fork / rewind / 搜索 / 导出；上下文自动压缩与结构化 checkpoint；模型可通过 `context` 工具管理自身上下文；PTC（Programmatic Tool Calling）模式允许模型用 TypeScript 程序编排工具调用。
- **多 Agent 与协作**：把 Claude Code、Codex、ACP 生态与 Tea 会话统一管理，支持每个 Agent 自动独立 git worktree、diff / apply / merge、共享 Team 板与 Agent 互通总线。
- **扩展与生态**：MCP 客户端（stdio 与 Streamable HTTP / SSE，OAuth 2.1）、`[[hooks]]`、Skills（`SKILL.md`）、第三方 Plugins（安装后默认停用）、VS Code 兼容 IDE 扩展，以及 Claude Code / Codex / DeepSeek 技能与插件仓库接入。
- **LSP 与调试**：rust-analyzer / pyright / clangd 诊断懒启动并接入内核；桌面端内置 DAP 调试窗口（断点、调用栈、变量、求值、监视）。
- **桌面端**：纯 Rust 原生界面（无 WebView / JS），提供聊天、文件树、编辑器、统一搜索、Git、调试器（DAP）、技能/插件/MCP 管理、主题与多语言；仅通过 sidecar 调用内核能力。
- **可选安全审计插件 `tea-audit`**：在第三方 skill / plugin / MCP 安装、首次使用与内容变化时做投毒审计。插件源码独立放在 `plugins/tea-audit/`，默认不安装、不编入主程序；需要在设置中显式安装并启用，安装时调用本机 `cargo` 编译引擎。
- **命令行入口**：`te run`（一次性任务）、`te tui`（终端界面）、`te rpc`（桌面 sidecar 协议）、`te task`、`te agents`、`te sessions`、`te audit`、`te team`、`te bus` 等；`te doctor` 可检查本机环境与沙箱状态。
- **纯 Rust 仓库**：不含 shell / PowerShell / Python 脚本；开发与 CI 任务由 `cargo xtask`（`crates/tea-xtask`）提供。面向 Rust / Python / C / C++ 项目以及办公文档。
- **平台与发行**：支持 Windows x64、Linux x64、macOS Intel / Apple Silicon；可在 GitHub Releases 下载安装包，或在 Actions 的 CI 运行 Artifacts 中获取主分支最新构建。
- **代码结构**：`crates/` 下共 32 个 crate，按职责拆分（`tea-core` 内核、`tea-tools` 工具、`tea-policy` 权限策略、`tea-context` 上下文、`tea-session` 会话日志、`tea-llm` 模型接入、`tea-search` 搜索、`tea-agents` / `tea-team` / `tea-bus` 多 Agent 协作、`tea-native` 桌面 UI、`tea-xtask` 开发任务等）；可选插件在 `plugins/tea-audit/`，LSP 样例工程在 `fixtures/rust-app/`。

配置目录默认为 `~/.tea`（Windows 为 `%USERPROFILE%\.tea`，可用 `TEA_CONFIG_DIR` 覆盖）；工作区状态保存在项目目录的 `.tea/` 下。

## 构建

### 环境要求

- **Rust**：stable 工具链即可（MSVC 或 GNU 均可）；CI 固定使用 Rust 1.101.0（见 `.github/workflows/ci.yml`）。仓库不包含 `rust-toolchain.toml` 或机器相关的工具链/路径配置，`.cargo/config.toml` 只保留 `xtask` 别名，可直接执行 `cargo build` / `cargo test` / `cargo xtask`。
  - Windows 使用 GNU 工具链且没有 MSVC Build Tools 时，把机器相关设置（`target-dir`、`--sysroot`、`CC` / `AR` 指向 zig 包装器等）放进用户级 `$CARGO_HOME/config.toml`；链接时需要 `dlltool.exe` 在 `PATH` 中。这些配置只影响本机，不要写进仓库。
- **Python 3**（可选）：仅 `te ab` 的 Python 任务目标需要 `python` 在 `PATH` 中；构建、测试、打包工具全部是 Rust。
- **不需要 Node.js / WebView2**：桌面端是纯 Rust 原生应用；运行需要可用的 OpenGL 驱动与系统字体（Windows 微软雅黑、macOS PingFang、Linux Noto CJK 等，缺失时回退到 egui 内置字体）。
- **NSIS `makensis`**（可选）：仅生成 Windows 安装包时需要。

### 构建 CLI 与 workspace

```bash
cargo build --release -p tea-cli     # 产物：target/release/te（Windows 为 te.exe）
cargo build --workspace              # 构建全部 crate
cargo test --workspace               # 运行全部测试
cargo run -p tea-eval                # 运行 24 个 mock 评测场景
```

依赖已在本机缓存时可加 `--offline`。与 CI 一致的检查命令（CI 在 `windows-latest`、`ubuntu-latest`、`macos-latest` 上运行）：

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

- Windows 下 `tea-native` 的 `build.rs` 使用 `windres` 嵌入 exe 图标；`cargo xtask make-icon` 可重新生成 `icons/*.png` 与 `icon.ico`。
- `cargo test -p tea-native` 包含 `ui_tests/` 无头 UI 流程测试：用合成的 egui 事件驱动真实 `ui::draw`，不移动系统鼠标、不抢焦点。
- 桌面端数据：主题 / 语言 / 面板宽度 / 最近工作区保存在 `<配置目录>/ui_config.json`，服务商档案在 `<配置目录>/providers_config.json`（与 CLI 共用配置目录）。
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

- Windows 安装包未签名（无代码签名证书）。
- 桌面端不内嵌终端，`Run` 菜单调用系统终端；IDE 扩展（VS Code 兼容）的 JS/TS 只在独立的 Node.js / Bun 子进程中运行（需要本机安装）。
- Linux 沙箱需要 `bwrap` / Landlock（内核 ≥ 5.19），缺失时写入限制降级，`te doctor` 会提示。
