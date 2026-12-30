# Tea 术语表（GLOSSARY）

本表解释 Tea 文档、事件日志、RPC 与桌面界面中反复出现的术语。条目按主题大致排列，不是规范来源；字段与行为以源码、`docs/HELP.md` 与 `README.md` 为准。

## 内核与回合

- **Harness**：Tea 的 agent 内核与防护层总称——上下文工程（分层系统提示、压缩、模型自管上下文）、工具调度、权限策略 / 审批 / taint、verify 门禁、沙箱、事件日志与调用追踪；CLI、TUI、RPC 与桌面端共用同一内核。
- **Turn / TurnTerminal / TurnGuard**：Turn 是一次用户请求驱动的完整回合（`turn/started` → `turn/ended`）。`TurnTerminal` 是回合终态枚举 `Finished / MaxSteps / Cancelled / Error / Blocked / Interrupted`（与 `outcome` 词表一致）。`TurnGuard` 是 RAII 守卫，保证每个 `turn/started` 恰好有一个 `turn/ended`（提前返回 / panic 时以 `interrupted` 收尾）。
- **Taint / TaintSource**：Taint 表示会话上下文已被不可信外部内容污染；后续副作用工具在 `workspace-write` / `read-only` 下升级为一次性审批（`full-access` 只记录 `taint/raised` 不弹审批）。`TaintSource` 记录来源：`external_tool_result` / `injected_file_content` / `conversation_history` / `event_log` / `unknown`。
- **Approval / Consent**：**Approval（审批）** 是工具/命令需要确认时的阻塞式审批（once / session / always / deny + feedback，fail-closed，持久授权存 `approvals_config.toml`，可按 TTL 过期、可撤销）。**Consent（应用授权）** 是 Computer Use 按应用（exe 路径 + stamp）的独立授权（once / session / always / deny），经 RPC `consent_request` / `consent_response` 与桌面授权卡。
- **PolicyMode**：权限策略档：`read-only`（只读）、`workspace-write`（默认，Smart authorization，保留全部内置守卫）、`full-access`（无内置 Ask/无工作区包含约束，仍需灾难性命令 Deny）。桌面端与 CLI（`te run` / `tui` / `rpc` / `task` 的 `--policy-mode`）默认都是 `workspace-write`；完全访问必须显式传 `--policy-mode full-access`。
- **PTC（Programmatic Tool Calling）**：模型只看到 `run_code` 一个工具，写 TypeScript/JS 程序体通过 `tools.<name>(…)` 调用工具；由 `tea-ptc`（Boa 0.22 引擎 + oxc 类型剥离）执行，每个子调用回到内核走与原生工具相同的策略 / 审批 / hooks / taint 管线，事件为 `ptc/*`。
- **Subagent**：子代理：嵌套 `Runner`、独立上下文 / 预算 / 超时 / 子日志、默认只读；子事件经父日志 `subagent/event` 实时推送，`subagent/ended` 带 token 用量；子代理仍运行原生工具模式（非 PTC）。
- **Verifier**：完成度校验：确定性 verify 门禁（自动探测 Rust/Python/C/C++ 的 build/test 计划，失败输出回灌模型，每轮 ≤2 次）+ 可选 LLM verifier 角色（默认关闭，配置 `verifier_model` / `verifier_enabled` 启用）。LLM verifier 返回 `VerifyVerdict{pass, failures, evidence}`。
- **Verifier evidence**：传给 verifier 的验证证据（harness 记录的 `verify/result` 摘要等）以及裁决中的 `evidence` 列表；模型声称已通过但 `verified` 非 `passed` 时触发 `guard/unverified_claim`。
- **Planner**：可选的任务规划角色（plan_first）：动手前生成并维护 Done 清单；planner 的模型调用也写入 `trace.jsonl`（`role=planner`）。
- **Compaction**：上下文压缩：结构化 9 段 checkpoint + 证据账本 + 可选 LLM 摘要；自动（`auto` / `overflow`）或手动立即压缩（RPC `compact`、桌面 Compact now）；结果经 `context/snapshot` 跨轮持久，另有模型自管 `context` 工具。

## 多 Agent 与编排

- **Team board**：每 workspace 一个共享 Team 板（`<tea home>/projects/<project_key>/team/board.jsonl`，fs2 锁 + append-only + 任务 `rev` 乐观锁；`TEA_TEAM_DIR` 可覆盖），13 个 `team_*` 工具与 `te team` CLI / RPC / 桌面 Team 视图共用。
- **Agent Bus / PeerState / transcript**：`tea-bus` 的每 workspace append-only JSONL 总线（`bus/bus.jsonl`）。**PeerState** 是每个 Agent 发布的状态（状态 / 当前任务 / 进度 / 当前操作 / 任务列表 / 用量）；**transcript** 是规范化对话条目（user / assistant / reasoning / tool_call / tool_result / notice）；另有 inbox 消息与 handoff 交接包。7 个 `agent_*` 工具与 `te bus` 读写。
- **AgentState**：跨 Agent 的规范状态枚举（`tea-bus::state`）：`Starting / Working / WaitingApproval / WaitingInput / Paused / Blocked / Idle / Done / Failed / Stopped / Offline / Unknown`，与 `AgentStatus` / `PeerStatus` / `MemberStatus` 穷举映射。
- **Hub**：`tea-agents` 的控制面：发现、接管、监控与引导 Claude Code、Codex、ACP 与 Tea 会话，维护快照、worktree 隔离、合并协调，并把成员状态同步到 Agent Bus 与 Team 板。
- **ACP**：Agent Client Protocol（NDJSON JSON-RPC）：`initialize` → `session/new` → `session/prompt`、`session/update` 流式时间线、`session/request_permission` 审批；Tea 内置客户端，Agent 目录中 23 个 Agent 带 ACP 启动参数。
- **Task / Item**：`tea-orchestrator` 的持久化编排单元：**Item** 是工作主题（标题 / 目标 / 简报），**Task** 是独立会话 + 审批 + 验证报告的执行单元（dispatch / steer / pause / cancel / diff / apply / cleanup）；状态迁移受 Task FSM 约束。
- **worktree isolation**：git 仓库中的隔离执行：orchestrator 任务使用 `.tea/worktrees/<task_id>`；`te agents spawn` 的每个新 Agent 使用 `.tea/worktrees/agents/<agent_key>` 与分支 `tea/agent-<id>`；由 `te task diff|apply|cleanup`、`te agents diff|apply|merge|cleanup` 查看、应用、合并与清理。

## 扩展

- **Agent 插件（Plugin）**：Tea 原生扩展清单 `plugin.json`（`<配置目录>/plugins/<name>/`），可打包 skills / hooks / MCP servers / prompts；安装后默认停用，需显式启用。由 `te plugins` 与桌面 Plugins 页「Agent 插件」标签管理。
- **IDE 扩展（IDE extension）**：VS Code 兼容扩展（`package.json` 的 `contributes` + `vscode` API；目录或 `.vsix`），由 `tea-ext` 管理，独立存储于 `<配置目录>/extensions/` + `state.json`（与 Agent 插件完全分开），默认停用；仅当 `te ext run` / `activate` 或宿主触发时懒启动独立 Node/Bun 子进程（`TEA_EXT_RUNTIME` 可覆盖运行时）运行 JS/TS，内置 `vscode` API shim（不含 Webview 完整渲染 / LSP）。

## 追踪与数据位置

- **Agent Trace**：调用追踪子系统（`tea-trace` + `tea-core::trace` + 桌面 Trace 窗口）：记录每次模型调用的完整请求与响应（system prompt、消息、工具 schema、思考、工具调用与结果、finish_reason、usage），可按角色筛选与跨字段搜索。默认开启；`TEA_TRACE=0` 关闭 Tea 自身记录。
- **trace.jsonl**：每个会话目录下的追加式调用追踪文件（与 `events.jsonl` 同目录，无大小上限、不截断，随会话删除）；每行一条 `TraceRecord`（seq / ts / session_id / source / role / request / response）。
- **session directory events.jsonl**：会话事件日志 `<tea home>/projects/<project_key>/sessions/<session_id>/events.jsonl`（逐事件 `sync_data`、append-only；首次写失败即粘滞并阻止后续副作用）；同一会话目录还含 `trace.jsonl` 等，删除会话时整个目录移除。
- **Capture proxy**：`tea-capture` 本地回环 HTTP/1.1 捕获代理（绑定 `127.0.0.1` 随机端口）；桌面设置默认开启，把 Tea 启动的 Claude Code / Codex 路由到 `/a/claude`、`/a/codex`，SSE 逐块透传、敏感头打码，写入 `<配置目录>/agent-trace/captured-<route>.jsonl`（**保留直到手动删除**，不随会话删除）；设置开关控制代理启停。
- **audit plugin**：可选插件 `tea-audit`（`plugins/tea-audit/`，独立 Rust crate，不编入主程序、默认不安装也不启用）：在安装 / 首次使用 / 内容哈希变化时对第三方 skill / plugin / MCP 做确定性扫描（A–H 规则）+ 模型复核门禁；安装按固定 ref `AUDIT_PLUGIN_SOURCE_REF`（当前 tag `tea-audit-v1.0.0`）下载并校验内嵌 SHA-256 清单后才本机 `cargo` 编译，安装目录记录来源 ref 与清单摘要。
- **provider profile**：服务商档案（`<配置目录>/providers_config.json`）：name / kind / base_url / auth / model / models / api_key 等；`api_key` 在 Windows 用 DPAPI 加密（`dpapi:v1:` 前缀），Unix 文件权限 0600；桌面「模型与 API」与 CLI 共用配置目录。
- **skill / plugin**：**Skill** 是 `SKILL.md` 按需加载的说明与流程（查找顺序：项目 `.tea/skills` → 全局 `<配置目录>/skills` → 已启用插件技能）；**Plugin** 打包 skills、hooks（以及 MCP 条目），安装后默认停用、显式启用才加载生效。
- **MCP**：Model Context Protocol 客户端：stdio 与 Streamable HTTP / SSE，OAuth 2.1（PKCE + 动态客户端注册 + token 缓存刷新），配置在 `mcp_config.toml` 的 `[[servers]]`；`te mcp`、`plugin_market` 与 `te mcp add` 受审计门禁约束。
- **LSP / DAP**：**LSP** 为 rust-analyzer / pyright / clangd 懒启动诊断（改动文件后发布诊断、错误注入模型反馈、finalize 拦截）；**DAP** 为调试适配器协议客户端（`tea-dap`；Python → debugpy、Rust / C / C++ → lldb-dap；`debug` 工具、`te debug`、桌面独立 Debug 窗口）。
- **Layout convention**：文件布局与命名规范（`tea-layout`）：`.tea/layout.toml` + 内置语言档（Rust / Python / JS·TS / Go / C / C++ / generic）；对 `write` / `apply_patch` Add / `office_create` 新路径做写前门禁（`enforce` / `fix` / `warn` / `off`），新建文件记入 `.tea/agent-files.jsonl`；`te layout show|check|clean`。
- **ui_config.json**：桌面端设置文件 `<配置目录>/ui_config.json`（主题、语言、活动栏顺序与隐藏、聊天停靠、断点与监视表达式、`agent_trace_capture` 开关等；旧 `native-ui.json` 自动迁移）；服务商档案单独保存在 `providers_config.json`。
- **TEA_CONFIG_DIR**：覆盖 Tea 主目录（配置 + 会话记录，默认 `~/.tea`）的环境变量；设置后不再读写 `~/.tea`。相关变量：`TEA_HOME`、`TEA_BIN`、`TEA_TRACE`、`TEA_TEAM_DIR`、`TEA_BUS_DIR`、`TEA_AUDIT_PLUGIN_PATH` / `TEA_AUDIT_PLUGIN_BIN`。
- **TEA_UI_STATE**：启动时应用桌面 UI 状态（逗号分隔）的环境变量，例如 `TEA_UI_STATE=trace=1` 直接打开调用追踪窗口、`TEA_UI_STATE=settings=agent_trace` 打开设置页；也用于无头 / 截图测试。
