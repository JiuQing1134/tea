# AGENTS.md — 给编码代理的协作指南

本文件面向在本仓库工作的自动化编码代理（Claude Code、Codex、Tea 自身子代理等）；人类贡献者请看 [CONTRIBUTING.md](CONTRIBUTING.md)。目录约定：`crates/*` 是 Tea 的 32 个 Rust crate；`plugins/tea-audit/` 是独立的可选安全审计插件 crate（不在主 workspace）；`docs/plans/` 是计划文档快照。

## 硬性规则

1. **纯 Rust 仓库**：不得新增 shell / PowerShell / Python / JavaScript / TypeScript 脚本文件；需要自动化就加到 `crates/tea-xtask`。第三方依赖如需 JS 引擎（如 `tea-ptc` 的 Boa）只能由 Rust crate 引入。
2. **不改构建产物**：不要编辑或提交 `target/`、`release/`（含 `release/stage/`、`SHA256SUMS.txt`）；它们由 `cargo xtask package-installer` 生成，由维护者提交。
3. **不写密钥**：不打印、不写入、不提交 API Key / token / `.env` / 本机配置文件；测试用假值。
4. **不动计划快照**：`docs/plans/*.md` 是只读快照（见 [docs/plans/README.md](docs/plans/README.md)），只在发布时由维护者从工作副本重新复制；日常改动不要编辑它们。
5. **不越权提交**：除非任务明确要求，不要 `git commit` / `push` / `tag`；不要修改与你任务无关的 crate 或用户本机配置。
6. **持续更新 bug 记录**：[docs/BUG-TRACKER.md](docs/BUG-TRACKER.md) 是唯一的 bug 清单和修复进度表。修 bug 前先读它；发现新 bug、修好 bug、改变修法或决定不修时，在同一次改动里更新它。新 bug 写进「未修复」，编号接着最大的往后排，写清现象、位置、原因、打算怎么改、怎么验证，还没复现的要注明。修好后移到「已修复」，写清怎么改的、改了哪些文件、哪条测试能证明；测试没通过不算修好。同时更新「进度」表的数字和「更新记录」。编号不重复使用，条目不删除。

## Crate 地图（32 个）

- **内核**：`tea-protocol`（消息/事件/Usage 类型）、`tea-core`（Runner、门禁、审批、taint、hooks、子代理、压缩）、`tea-policy`（权限策略 + shell 静态分析）、`tea-context`（系统提示/压缩/checkpoint）、`tea-session`（会话回放/格式迁移）、`tea-tools`（内置工具）、`tea-llm`（Provider）、`tea-config`（分层配置）、`tea-runner`（verify 计划探测）、`tea-search`（会话全文索引）、`tea-layout`（文件布局规范）、`tea-ptc`（PTC `run_code` 运行时）。
- **编排与多 Agent**：`tea-orchestrator`（Item/Task 与 worktree）、`tea-agents`（Hub、Claude/Codex/ACP/Tea 控制面）、`tea-team`（Team 板）、`tea-bus`（Agent 互通总线）、`tea-market`（`plugin_market` / `workspace_dependencies` 后端）。
- **集成与工作区**：`tea-workspace`（文件/搜索/技能/插件/MCP 市场）、`tea-lsp`、`tea-dap`、`tea-mcp`、`tea-office`、`tea-cua`（Computer Use 后端）、`tea-ext`（VS Code 兼容 IDE 扩展：manifest/`.vsix` 存储、惰性 Node/Bun 扩展宿主与 `vscode` API shim）。
- **追踪**：`tea-trace`（Agent Trace 存储/解析/搜索）、`tea-capture`（本地捕获代理）。
- **入口与交付**：`tea-cli`（`te`）、`tea-rpc`（JSONL RPC）、`tea-host`（桌面共享宿主）、`tea-native`（纯 Rust 桌面 UI）、`tea-eval`（mock 评测）、`tea-xtask`（`cargo xtask` 任务）。

## 构建与测试

```bash
cd "D:/My agent/tea"
export PATH="/c/rust-dlltool:/c/rust-gnu/bin:$PATH"   # 作者 Windows GNU 机器；其他平台按需
cargo build -p tea-cli --offline
cargo test -p <crate> --offline
cargo test --workspace --offline
cargo test --manifest-path plugins/tea-audit/Cargo.toml --locked   # 插件独立 crate
```

- 本机始终优先 `--offline`；**不要**随便加 `--locked`（日常开发可能需要更新 `Cargo.lock`，由维护者提交；仅插件测试命令按约定带 `--locked`）。
- 依赖另一代理正在编辑的 crate 导致编译失败时，等 30 秒重试，不要回退别人的改动。
- 机器相关配置只放 `$CARGO_HOME/config.toml`，不要写进仓库（本机规则 C12：E 盘编译、D 盘产物）。

## 质量门禁与文档漂移

提交前确保变更范围相关的检查全绿，全量门禁如下：

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --offline -- -D warnings
cargo test --workspace --offline
cargo xtask release-check
cargo xtask docs-check
cargo xtask license-check
cargo xtask perf-check
```

- **fmt / clippy 必须零告警**：`rustfmt.toml` 与 `clippy.toml` 的阈值在 CI（ubuntu + windows）上以 `-D warnings` 强制；不要用 `#[allow]` 掩盖新告警。
- **`docs-check` 期望**（7 项）：① `README.md`「项目结构」标题后的首个围栏代码块逐行列出 `crates/` 下全部 32 个 crate——每行在可选两空格缩进后**以 crate 名开头**（`tea-xxx` 或 `crates/tea-xxx`，取首 token、剥 `crates/` 前缀后与 `ls crates` 集合相等），`tea-fake-*` 测试替身只能作为描述文字出现，不能单独成行；② `README.md` 中每处 `<N> 个 mock 场景` 必须等于 `tea-eval` 的 `SCENARIO_COUNT`（当前 24）；③ `docs/reports/AB-REPORT*.md` 每个文件名都要同时出现在 `README.md` 与 `docs/reports/README.md`；④ `CONTRIBUTING.md`、`SECURITY.md`、`AGENTS.md`、`GLOSSARY.md` 与 `docs/plans/` 下 4 份快照必须存在且非空；⑤ `rustfmt.toml` / `clippy.toml` 不得再出现「not enforced in CI」/「advisory」等过时措辞；⑥ 若存在 `docs/perf/budgets.json`，其 `budgets` 对象不得为空；⑦ 若存在 `release/SHA256SUMS.txt`，逐项校验 `release/` 文件哈希，存在 `release/BUILD-INFO.json` 时还核对产物字节数。当前口径：mock 场景 24 个、审计插件测试 72 个（7 protocol + 65 集成）；当前面向文档不要写死旧的测试总数（写「以测试输出为准」），`RELEASE.md` 顶部现状数字与文档链接也要一致。
- **`license-check` 期望**：运行 `cargo metadata --locked --offline` 审计许可——每个 workspace 成员必须在 `Cargo.toml` 声明 `license` 或指向存在文件的 `license_file`（当前各 crate 统一继承 `license-file.workspace = true` → 根 `LICENSE`，SPDX `LicenseRef-MITNC-1.0-NC`，MITNC-1.0 + 第 3 节非商用限制，版权 `Muguet`）；crates.io 依赖的许可必须是允许列表（MIT / Apache-2.0 / BSD / ISC / MPL-2.0 / Unicode 等），`GPL` / `AGPL` / `LGPL` / `SSPL` 等 token 一律拒绝，除非在 `crates/tea-xtask/src/main.rs` 的 `LICENSE_EXCEPTIONS` 中按「包名 + 精确表达式 + 理由」登记。新增依赖若带非允许许可，要么换依赖，要么先审查并登记例外；不要重新引入已删除的 MIT-only 许可或旧签名/发布脚本。

## 文件体量约定

不要继续把大文件养大：优先把新逻辑放进新模块或子文件，只在大文件里留最小接线。目前最大的文件（行数）：

- `crates/tea-core/src/kernel.rs`（~12k）、`crates/tea-native/src/app.rs`（~8k）、`crates/tea-native/src/ui_tests/`（目录模块）、`crates/tea-workspace/src/sources.rs`（~5.7k）、`crates/tea-native/src/ui/chat.rs`（~4.8k）、`crates/tea-rpc/src/server_tests.rs`（~4k）、`crates/tea-cli/src/run.rs`（~3.5k）、`crates/tea-agents/src/hub.rs`（~3.4k）、`crates/tea-native/src/ui/mod.rs`（~3.3k）、`crates/tea-native/src/ui/settings.rs`（~3k）。

文档变更后请重新阅读改动位置确认准确；发现无法核实的旧数字时，优先改成中性表述或显式标注为历史实测，而不是编造新数据。
