# Tea

[下载 Tea v0.2.0 RC](https://github.com/JiuQing1134/tea/releases/tag/v0.2.0) · Windows x64 · Linux x64 · macOS Intel / Apple 芯片

试用主分支的最新构建，可打开 [CI](https://github.com/JiuQing1134/tea/actions/workflows/ci.yml?query=branch%3Amain) 的对应运行，在 **Artifacts** 选择平台下载。

**用 Rust 实现的编码与办公 Agent Harness + 纯 Rust 原生桌面 IDE（无 WebView / JavaScript）。**

Tea 把「可靠执行任务的 agent 内核」与「日常可用的编辑器界面」做在一起：内核负责上下文工程、工具调度、权限审批、验证门禁、安全隔离与事件日志；桌面端是纯 Rust 的原生图形界面（eframe / egui + OpenGL），通过 JSONL RPC 驱动同一个 `te` sidecar，提供聊天、文件编辑、终端、搜索与任务编排。仓库里**只有 Rust 代码**（加少量构建脚本）；旧的 React / TypeScript / Tauri 桌面端已整体删除。面向 Rust / Python / C / C++ 项目以及 docx / pptx / xlsx 办公文档；模型侧主适配 DeepSeek，也支持任意 OpenAI-compatible 端点、Anthropic Messages API 与离线 Mock（Mock 仅用于 CLI/测试，桌面端不提供）。

> 当前状态：桌面端为纯 Rust 原生界面（`crates/tea-native`，eframe/egui，无 WebView/JS）；Windows NSIS 安装包由 `cargo xtask package-installer` 生成（见 [RELEASE.md](RELEASE.md) §8–§10）。完整验证记录、配置与已知限制见 [RELEASE.md](RELEASE.md)。
>
> **更名说明**：项目现名 **Tea**（桌面端 `tea-native.exe`，CLI 命令 `te`，安装包 `Tea_0.2.0_x64-setup.exe`）。配置目录 `~/.tea`（= Windows `%USERPROFILE%\.tea`；更名前的 `%APPDATA%\tea` / `~/.config/tea` 仅在发现旧数据时迁移读取）、环境变量前缀 `TEA_`、工作区状态 `.tea/`。

## 目录

- [功能特性](#功能特性)
- [快速上手](#快速上手)
- [安全审计插件（tea-audit）](#安全审计插件tea-audit)
- [构建](#构建)
- [项目结构](#项目结构)
- [验证与实测](#验证与实测)
- [已知限制](#已知限制)
- [文档](#文档)

## 功能特性

### Agent Harness（Rust 内核）

- **多 provider**：DeepSeek（`deepseek-flash` / `deepseek-v4-pro`）主适配，另支持 OpenAI-compatible、Anthropic Messages API 与 Mock（CLI/测试用；桌面端不提供）；`preset = fast | balanced | ultimate | custom` 角色预设；DeepSeek 余额查询（`te balance`）。
- **上下文工程**：缓存稳定的分层 system prompt（L0 静态 → L1 `AGENTS.md` → L1.5 `.tea/MEMORY.md` → L2 skills 索引 → L3 易变尾部）；token 估算 + usage 校准；结构化压缩（持续更新的单个 9 段 checkpoint + 可选 LLM 摘要），支持自动压缩（`auto` / `overflow`）与手动立即压缩（RPC `compact`），`context/snapshot` 让压缩结果跨轮持久；正在处理的请求原样保留，记录的失败保留到解决为止；请求过长被拒时最多压缩重试 3 次；压缩或删消息后重读文件返回正文而非 `[unchanged]`；**模型自管上下文**（借鉴 microsoft/FreeHand 的 editable transcript）：`context` 工具让模型 `view` 自己的消息窗口（1-based 编号 / 估算 tokens / 预览 / 受保护标记），用 `drop` 或 `replace`（附摘要）删改旧消息——当前回合受保护、工具调用与结果必须成对编辑、drop 后须保留用户指令，内核二次校验后生效并落 `context/edit` + `context/snapshot{reason:"model"}`，跨 resume / fork 持久。
- **会话**：只追加事件日志 `events.jsonl`（`EventLog::emit` 默认逐事件 `sync_data`；Runner 回合内改为延迟 `sync_data` + 显式耐久屏障（审批 / hooks / 副作用前、`turn/ended` 后、Team/Bus 发布前），PTC 保持逐条 fsync；`sync_pending` / `emit` 写失败即粘滞并阻止后续模型/工具副作用，`replay` 崩溃恢复、孤儿工具调用标记；按日志文件隔离的非阻塞执行租约 `<日志文件>.session.lock` 阻止同一 session 的第二个 Runner 或并发 `replay`（忙返回 `WouldBlock`），`read_snapshot` 不抢锁不写盘，供 `sessions list/show/export`、只读 taint 与 fork 源读取活跃会话；`.deleting.json` 存在时拒绝新租约与 replay；`sessions delete` 在超时内同时取得 `.writer.lock` 与全部 `*.session.lock` 再删目录，`--timeout <ms>` / tombstone / `sessions gc` 机制保留；子代理日志用 `EventLog::with_file_in_shared_dir`（不占目录级 `.writer.lock`））；会话 registry（`sessions/registry.jsonl`：新建/fork 登记，删除先写 tombstone 再做删除；`delete --timeout <ms>` 等待写者 `writer.lock`，超时返回 busy 并保留 tombstone，`sessions gc` 收尾；级联释放 Team 任务、orchestrator 任务与 agents-state，并 evict 搜索索引）；`sessions list / show / fork / rewind / export / search / delete / gc`（`export` 输出单文件、离线、自包含、无脚本的 HTML 会话报告，含 Deliverables 段，本地链接只保留文字）；**会话全文搜索**（`tea-search` 纯 Rust 索引：整词 + 字符 bigram/trigram、字段权重、短语/整词/邻近加分、字符级高亮 span、`--fields/--session/--within/--stream`、增量 sync 与 evict；manifest v2（posting 为去重排序 `u32` 文档列表，旧索引首次 sync 自动重建）、`SegmentStamp` 指纹缓存跳过未变化 segment 解码；单字符 token 在全部选中源已建索引且新鲜时走索引候选（`w:<c>` + 含 `<c>` 的 `b:` bigram），否则回退 `scan_search`；桌面搜索与 RPC `search_sessions` 共用，RPC 持有长驻 `SessionSearch` 并在后台线程执行搜索）；格式代际模块 `tea-session::format` 就绪（`session.vN.jsonl` + 相邻迁移链，当前 v1 仍为 `events.jsonl`）；桌面端会话右键菜单 Fork / Rewind / Delete。
- **工具集**：`read` / `write` / `edit` / `apply_patch`（V4A 多文件补丁，先全量校验再落盘，失败回滚）/ `revert`（pre-image 快照）/ `read_handle` / `glob` / `grep` / `shell`（超时杀进程树、输出脱敏、`background=true` 后台任务；每个输出流保留开头和结尾，超时也显示已打印内容）+ `job` / `verify` / `memory` / `skill`（第三方技能首次加载经审计门禁）/ `todo` / `web_fetch` / `office_read | create | edit | check` / `debug` / `subagent` / `context`（模型自管上下文：`view` / `drop` / `replace`）/ `present`（交付物，落 `deliverable/presented`，回合末 `deliverables/changed`）/ `ask_user_question`（blocking / timed，迟到回答注入下一回合）/ `team_*`（13 个 Team 板工具）/ `plugin_market`（搜装管理 skill/plugin/mcp，带审计门禁）/ `workspace_dependencies`（只读环境探针）/ `computer` + `computer_act`（CUA，默认关，见下）。`ToolRegistry` 缓存排序后的 spec 快照与 token 估算（注册/注销失效）；连续 parallel-safe 工具以 `Semaphore(2..16)` + `tokio::spawn` 真并发并按原顺序收结果（写工具仍为串行屏障）；`read` / `glob` / `grep` / `apply_patch` 与 `write` / `edit` / `revert` / `office_create` / `office_edit` 的完整临界区（文件锁 + 读 + 账本 + 写）都在 `spawn_blocking` 线程执行，不占 Tokio worker；`glob`/`grep` 使用 `ignore` walker（无 `.git` 也尊重 `.gitignore`、跳过 vendor/.git、不跟符号链接）；`grep` 最多 8 线程按排序文件顺序确定性合并；`read` 用 64KiB 流式 SHA-256 / UTF-8 校验 / 行计数，仅保留请求窗口行且每行前 8KiB。
- **PTC 模式（Programmatic Tool Calling）**：`te run|rpc|tui|task … --ptc`、`[ptc] enabled = true` 或桌面「设置 → Agent & session → PTC mode」开启后，模型只看到 `run_code` 一个工具与系统提示中按当前注册工具自动生成的 TypeScript SDK（按名排序、确定性、不含工作区路径，缓存稳定）。模型写一段异步 JavaScript/TypeScript 程序体（`await tools.<name>(args)`、`inspect(...)` / `console.log(...)` / `return` 的值才回到模型上下文；失败调用以 `ToolCallError` reject 可 `try/catch`），由纯 Rust 的 `tea-ptc` 执行：**Boa 0.22** 嵌入式 JS 引擎（独立引擎线程 + current-thread tokio，`Promise.all` 下只读并行安全调用可并发）+ **oxc 0.164** 剥 TypeScript 类型（erasable 语法；不依赖 Node / Python，程序本身没有任何文件 / 网络 / 子进程能力）。每个子调用回到内核走与原生工具完全相同的 `guard_call`（策略 / 会话授权 / 审批 / `policy/decision` / `approval/*`）→ `pre_tool` hooks → `dispatch_calls` → 脱敏 → taint 扫描（`taint/raised`，跨轮持久，后续副作用子调用按 taint 升级；含不可信内容的程序输出包 `<<<EXTERNAL_CONTENT>>>` 信封）→ `post_tool` hooks；子调用记录为 `ptc/started` / `ptc/dispatch_start` / `ptc/dispatch` / `ptc/finished` 事件（id `<parent>:ptc:<n>`，不写 `tool/call`/`tool/result`，不污染会话回放），截图经父 call_id 转发附到 `run_code` 结果，修改路径聚合为外层 `changed_paths` → `file/changed` / scope 审计 / LSP 诊断 / verify 门禁。PTC 下模型直接调用其它工具名会被拒绝（提示改用 `tools.<name>`）；`run_code` 本身在策略中始终 Allow（程序无直接能力，子调用逐个受控）。默认限制：单程序 120 s（含工具调用与审批等待；1 s–600 s）、200 次工具调用、8 路并行（1–64）、24 000 字符输出；`[ptc]` 可配 `enabled / timeout_ms / max_subcalls / max_parallel / max_output_chars`；RPC `set_ptc_mode {enabled}` 实时切换 + `get_state.ptc_mode`。子代理仍运行在原生工具模式。
- **文件布局与命名规范（Layout convention）**：模型新建文件前，内核对照**项目现有的文件夹和文件名**检查位置与名字（默认 `enforce`）。拦下的是：到处散落的文件（源码、测试、文档、脚本、数据各有去处，顶层只放入口、配置和常见文档）、为同一用途再建的文件夹（`tests/` 旁的 `test/`）、看不出内容的名字（`untitled`、`foo`、`test1.py`）、用副本代替修改（`parser.rs` 旁的 `parser_new.rs`）、`.tea/scratch/` 之外的临时文件，以及与旁边文件不一致的写法。没有固定白名单，正常名字不拦；你在消息里点名的文件直接放行。拒绝时给出**可照抄的 `Suggested path`**；`fix` 自动改到建议路径，`warn` 只提示，`off` 关闭（`--layout-mode`、RPC `set_layout_mode`、桌面设置「Layout」）。`write` / `apply_patch` / `office_create`、`run_code` 里的调用、子代理与编排任务都走同一检查；`shell`、`verify` 和 MCP 工具建的文件在结束后检查并提示，不删除。项目可以用 `.tea/layout.toml` 指定文件夹、放行与忽略列表。模型新建的文件记入 `.tea/agent-files.jsonl`（SHA-256），桌面文件树用主色圆点标出；`te layout show|check|clean`（`clean` 清理 `.tea/scratch` 与内容未改动的 agent 文件，默认 dry-run）。详见 [docs/HELP.md](docs/HELP.md) §3。
- **完成门禁与自动验证**：改过文件后 harness 自动调用 `verify`（自动探测 Rust / Python / C / C++ 的 build / test 计划），失败输出回灌模型继续修（每轮 ≤2 次）；`shell`、后台任务与 MCP 工具改的源码同样需要验证（`workspace/changed`）；只有项目自带的检查决定 `turn/ended.verified`，通过后又改文件会重新检查，自动验证超时不再重跑；完全相同的调用在没有任何变化时从第 3 次起提醒、第 5 次起拦截；另有 `[verify gate]`、可选 LLM verifier 角色（基础设施超时 / 传输失败发 `verifier/unavailable`，并以 `turn/ended` `reason=verifier_unavailable` 一次返回 `RunOutcome::Error`，不再当作内容拒绝让作者模型重跑；内容拒绝仍最多两轮并 `Blocked`，用户 Stop 仍 `cancelled`；`Verifier::verify_with_cancel` 可取消并回调用量）、引用存在性检查、scope 审计与循环守卫；planner 默认关闭（`plan_first` 需显式配置 / 传 `true` 开启，说明见 [docs/HELP.md](docs/HELP.md)）。
- **2026-12-31 性能与正确性审计修复**（完整逐项记录与未做项见 [docs/audits/2026-12-31-performance-and-correctness-remediation.md](docs/audits/2026-12-31-performance-and-correctness-remediation.md)）：辅助模型（planner / verifier / summarizer）的用量由 `UsageAccumulator` 按 `Usage::merge_max` 在**每次请求内合并**后经 RAII 只 flush 一条带 `role` 的 `usage/reported`（流结束、取消、超时或丢弃都不丢已观察到的部分用量；Anthropic 的 `message_start` input + `message_delta` output 拆分事件不再重复计数或覆盖 input），同时写 `aux_model/started`；新增可选 `tea_core::MeteredProvider` 装饰器；子代理 / CLI / A-B / Bus 统一按「`usage/reported` + 直接子 `subagent/ended`」聚合 token（`requests` 只数 `usage/reported`）；A/B 默认不跑 planner、按 pair 交替 AB/BA 抵消顺序偏差，新增 `AbArmResult.aux_model_calls` / `ArmSummary.avg_aux_model_calls`；LLM 流 SSE 接收端 drop 立刻关闭上游连接、keep-alive 90s、reqwest `http2`、SSE 游标与 `Cow` 解析；`Bus`/`Team` 改为锁内增量投影缓存（失败回退全量 replay，`Bus::observe_peer` 单事务一次 fsync）；`tea-trace` 导出 `TraceSearchQuery`（零分配匹配），桌面端按 `(path, len, mtime)` 跳过未变化 trace 重读、编辑器渲染缓存改为 16 项按文件 LRU 池。
- **Agent Team（跨厂商协作）**：每 workspace 一个共享 Team 板（`~/.tea/projects/<project_key>/team/board.jsonl`，fs2 锁 + 追加事件 + 任务 `rev` 乐观锁；worktree 归并主仓库 key，`TEA_TEAM_DIR` 可覆盖）；13 个 `team_*` 工具（status / task_list / task_get / task_create / task_update / task_comment / message_send / inbox / read / member_read / join / set_status / publish_context）。Tea 会话以 `tea:<session_id>` 自动登记、回合起止发布状态与摘要（≤2000 字）、未读 inbox 注入 L3 系统提示；受管 Claude/Codex/ACP 会话由 capability 注入 `tea_team` stdio MCP（`tea-mcp-bridge team`，任何 MCP 客户端也可手动接入：`te team setup` 打印片段 / `te team mcp` 前台运行），Hub 刷新时把受管与非受管 Claude/Codex 转录成员状态同步到板，`[team] auto_nudge = true` 时自动把未读通过 Hub::send 投递；`te team status|board|members|tasks|task …|message|inbox|member-read|setup|mcp`、RPC `team_*`、桌面 Team 视图（Activity bar 或 Agents 内 Tab，Settings → Agent & session 选择位置；新建/认领/评论/完成/消息/已读）。
- **Agent 互通总线（`crates/tea-bus`）**：每 workspace 一个 append-only JSONL 总线（`<tea_home>/projects/<project_key>/bus/bus.jsonl`，fs2 锁）；每个 Agent 发布 **PeerState**（状态 / 当前任务 / 进度 / 正在进行的操作 / 任务列表 / 用量）与规范化 **transcript** 条目（user / assistant / reasoning / tool_call / tool_result / notice），另有点对点消息（inbox / read）与 **handoff** 交接包。Tea 内核每回合 / 每步发布；7 个 `agent_*` 工具（`agent_list` / `agent_status` / `agent_transcript` / `agent_tasks` / `agent_send` / `agent_inbox` / `agent_handoff`）注册进默认 ToolRegistry；Hub 把 Claude Code / Codex / ACP / Tea 会话同步进总线；`tea-mcp-bridge team` 把同一组工具暴露给外部 Agent（Claude / Codex / ACP）；`te bus list|status|transcript|tasks|send|inbox|handoff` 可手动读写。
- **Computer Use（CUA，Windows 先行，默认关闭）**：`<配置目录>/cua_config.json`（`enabled` / `allow_system_input` / `app_grants` 按 **exe 路径** 授权，exe 变更 stamp 不匹配则重新授权）；`computer`（list_apps / list_windows / screenshot / read_tree）与 `computer_act`（invoke / set_value / select / click / type / press_key / scroll / drag / mouse_move / show / activate / launch）；按应用 consent（once / session / always / deny，独立于权限档）经 RPC `consent_request` → `consent_response` 与桌面授权卡；系统输入默认关；事件 `cua/action`、`cua/dispatched`、`cua/consent`、`cua/denied`；**截图进模型**：截图只含窗口内容（不含标题栏和边框），大窗口先缩小到模型能原样看到的尺寸（长边不超过 1568 px），点击时把坐标换算回窗口；`cua/screenshot` 事件 → kernel 把 `Block::Image` 附到工具结果、resume 由 `derive_messages` 还原；Anthropic 走 `tool_result` 内容块数组，OpenAI-compat 追加带 `image_url` 的 user 消息；内置 `computer-use` skill；桌面 Settings → Tools → Computer Use（开关、系统输入开关、已授权应用列表/撤销）。
- **安全审计插件（`tea-audit`，可选，默认不安装、不编译进 Tea）**：第三方 skill / plugin / MCP 定义在**安装时**、**首次使用时**（skill 加载、plugin/mcp 启用与连接）与**内容哈希变化后**的投毒审计门禁——确定性扫描 A–H 规则（指令劫持 / 数据外泄 / 危险执行 / 隐藏内容 / 越权 / 混淆 / 表里不一 / MCP 配置）+ summarizer 角色模型按版本化审计提示词与审计 skill 复核 + 台账 `<配置目录>/audit_config.json`；`safe` 或用户 `te audit trust`（记 `user_override`）后再次使用不再审计/审批；`suspicious`/`malicious` 阻断并给出原因 + 证据与「允许本次 / 信任并记录 / 取消」。**审计引擎（独立 Rust crate）与提示词、`audit` 技能全部位于本 GitHub 仓库的 `plugins/tea-audit/`，不编入 `te.exe` / `tea-native.exe`**；Tea 默认既不安装也不启用，**只有在 设置 → Plugins → Security audit plugin 卡片里显式 Install audit plugin（下载源码并用本机 `cargo` 编译引擎 `bin/tea-audit-plugin[.exe]`）并 Enable audit 后才生效**（需要 Rust 工具链；启用风险见[安全审计插件（tea-audit）](#安全审计插件tea-audit)）。未安装/未编译/未启用时门禁完全休眠；启用后 `te skills/plugins install`、`te mcp add`、`plugin_market` 安装/启用、`skill` 首次加载与 `te audit status|list|revoke|trust|rescan|scan` 走同一插件引擎（模型调用经隐藏命令 `te __llm_complete` 复用 Tea 的 provider 配置；mock provider 跳过）。
- **模型缺陷对冲（自适应，零多余轮次）**：L0 静态规则（证据优先 / 先查 lockfile 版本 / 最小改动 / 不削弱测试 / 反迎合）；**自适应风险分层**（小改动一遍过；多文件、改 manifest/测试、验证失败或出现可疑改动才升格为一次性提醒；`guard/*` 事件与 `turn/ended` 字段 `verified` / `pending_todos` / `suspicious_changes` / `claim_warning` 供 UI/CLI 呈现真相）；`[env hint]` **环境故障分诊**（Rust/Python/C/C++/Node 常见缺工具链/缺包/缺库错误 → 直接给出官方安装/修复命令，如 `rustup target add`、`pip install`、`build-essential`/`xcode-select`/`winget`、`npm install`；`workspace_dependencies` 额外报告 rustup 活动/已装工具链）；`guard/incomplete`（todo 未完成）、`guard/suspicious_change`（`#[ignore]`/`.skip(`/`xit(`/`@ts-ignore`/`# type: ignore`/`--no-verify` 等削弱检查标记）、`guard/unverified_claim`（声称验证通过但 `verified` 非 `passed`）。
- **权限与审批**：`full-access` / `workspace-write` / `read-only` 三档策略（**Full access**：无内置授权提示、无工作区包含约束，仅保留灾难性/提权 shell 命令 Deny 与显式配置的 deny/ask 规则；**Smart authorization** `workspace-write` 保留全部内置守卫；**Read only** 拒绝写与副作用）；**桌面端与 CLI 默认均为 `workspace-write`**——`te run` / `te tui` / `te rpc` / `te task` 的 `--policy-mode` 默认 `workspace-write`，`full-access` 必须显式传 `--policy-mode full-access`（无头自动化 / 评测需要旧行为时也要显式传入）；`[[permissions]]` 规则（allow / ask / deny、`exact`、优先级）；shell 静态解析（危险命令 Deny、动态 / 不可逆 Ask）；测试 / 断言文件写入强制审批；交互审批（once / session / always / deny + feedback）；`approvals_config.toml` 持久化授权与 TTL；不可记忆请求降级。桌面设置可查看/逐项撤销/清空持久授权，撤销立即替换运行中策略并清除 session grant。
- **安全（prompt injection 防护）**：外部内容（`web_fetch`、MCP、命中注入特征的文件读取）包裹不可信信封并触发 **taint**，后续副作用工具在 `workspace-write` / `read-only` 升级为一次性审批（Full access 仍包裹信封、记录 `taint/raised` 并支持清除，但不弹审批）；注入检测覆盖覆盖式短语、Unicode 双向 / 标签 / 零宽字符与 base64 混淆；桌面可在无活动回合时明确清理 taint；工具结果写入日志 / 上下文前做 secret 脱敏。
- **沙箱**：Windows Job Object 杀进程树；Linux `bwrap` 与 Landlock（WSL 实测），只放行工作区（在 git 仓库里时是整个仓库）、临时目录和 `CARGO_TARGET_DIR`；macOS Seatbelt profile（仅单测）；Windows lowbox 低完整性写沙箱（opt-in，`TEA_SANDBOX=lowbox`）。
- **LSP 诊断**：rust-analyzer / pyright / clangd 懒启动诊断接入内核（改动文件后发布诊断、错误注入反馈、finalize 拦截）；服务器支持时逐个文件拉取诊断，否则等它推送（推送的 `version` 不可信，只看时间与项目是否加载完）；rust-analyzer 只在受信任的工作区启动，且不运行 `build.rs`、过程宏与 `cargo check`；`LspSpec` 探测结果缓存 60s（每次返回独立 session）；Runner 以代际后台 worker 跑诊断——快速结果 25ms 有界等待，慢 LSP 与下一模型请求重叠，回合末最多再等 2s。
- **MCP 客户端**：stdio 与 Streamable HTTP / SSE；OAuth 2.1（PKCE + 动态客户端注册 + 0600 原子 token 缓存刷新）；`notifications/tools/list_changed` 热更新；崩溃重启与健康熔断；stdio 子进程最小环境白名单（`pass_env` / `env` / `inherit_env`）。
- **扩展机制**：`[[hooks]]`（`pre_tool` / `post_tool` / `turn_end`，可阻断工具调用；事件以 JSON 写入标准输入，字段名同 Claude Code；子进程只继承最小确定性环境）；Skills（内置 catalog + 项目 / 全局 / 插件技能，`.tea/skills/*/SKILL.md`；`skill` 工具按同样的优先级查找项目 → 全局 `<配置目录>/skills` → 已启用插件技能）；第三方 Plugins 安装后默认停用，审查后显式启用才会加载 skills / hooks / MCP；VS Code 兼容的 **IDE 扩展**（`package.json` `contributes` + `vscode` API）与 Agent 插件完全分开存储（`<配置目录>/extensions` + `extensions/state.json`），默认停用，由 `te ext` 与 设置 → Plugins → IDE extensions 导入/启用，JS/TS 只在惰性启动的独立 Node/Bun 子进程（需本机 Node.js 或 Bun）中运行；`web_fetch`（私网 / 回环地址拦截与 DNS 钉扎）。
- **Claude Code / Codex / DeepSeek 生态接入**：连接技能与插件仓库（`<配置目录>/sources_config.json` + 浅克隆/压缩包/稀疏技能下载缓存；**批量并行接入**：一次可接入多个仓库（UI 预设多选 / 多行输入，CLI `te sources add a b c`），最多 4 个并行抓取 + 单次注册表写入；抓取加速：GitHub API 一次取大小与默认分支、压缩包优先试默认分支、稀疏技能下载 24 并发、`catalog()` 进程内扫描缓存（按源 id/路径/更新时间/目录 mtime，增删刷新即失效）；预设 `anthropics/claude-plugins-official`、`anthropics/skills`、`openai/skills`、`deepseek-ai/deepseek-harness`，也可接任意 git URL / 本地文件夹）——Claude Code（`.claude-plugin/marketplace.json`、`plugin.json`、`skills/`、`commands/*.md`、`agents/*.md`、`hooks/hooks.json`、`.mcp.json`）、Codex（`.agents/plugins/marketplace.json`、`.codex-plugin/plugin.json`、`skills/**`）、DeepSeek Harness（`.dsh/skills`、`.agents/skills`）仓库统一解析；技能整目录安装到 `<配置目录>/skills/`；插件一键转换为 Tea 插件格式（技能、commands/agents → 技能、`PreToolUse`/`PostToolUse`/`Stop` → `pre_tool`/`post_tool`/`turn_end` 并替换 `${CLAUDE_PLUGIN_ROOT}`、MCP 服务器，默认停用待启用）。本机 `~/.claude/skills`、`~/.agents/skills`、`~/.codex/skills`、`~/.dsh/skills`、Claude/Codex 已安装插件中的技能与插件自动发现（只读列出 / 可一键导入）；`te sources` 管理仓库。
- **子代理**：嵌套 `Runner`、独立上下文 / 预算 / 超时 / 子日志、只读默认、深度上限可配；子事件经父日志实时推送（`subagent/event`）；`subagent/ended` 带 token 用量供桌面端展示。
- **多 Agent 中央控制（`crates/tea-agents`，Agents 视图 / `te agents`）**：把 **Claude Code、Codex、ACP 生态与 Tea 自身会话**收进一个多 Agent 列表——发现、接管、对话/引导、监控、审批、多 Agent 并行与自动指导。
  - **Claude Code**：`claude agents --json --all` 发现运行中的交互/后台会话 + 扫描 `~/.claude/projects/**/*.jsonl`；新会话 `claude --bg`，续聊用 `stop` + `--bg --resume <session-id>`（不带 flags，避免被复制成新会话）；正在运行的交互会话由 Claude 自己派生副本接管，原会话不被并发写入；忙时消息自动排队，`Steer now` 中断并发送；`Stop` 保留对话可再唤醒。
  - **Codex**：读取 `~/.codex/sessions/**/rollout-*.jsonl`（并兼容 Tea 隔离 home）；通过 `codex app-server` JSON-RPC 执行 `thread/start`、`thread/resume`、`thread/fork`、`turn/start`、`turn/steer`、`turn/interrupt`、审批回执（命令 / 文件变更）。外部线程首次发送会先 fork（带 rollout `path`）再由 Tea 控制副本，避免并发写扩散；真实 `~/.codex` 因过期 ChatGPT 凭据卡在 cloud-config 时自动回退到 `~/.tea/codex-home`（仅复制 `config.toml`、无 `auth.json`）。
  - **ACP 协议**：内置 Agent Client Protocol 客户端（NDJSON JSON-RPC：`initialize` → `session/new` → `session/prompt`、`session/update` 流式时间线、`session/request_permission` 审批卡片、`fs/read_text_file`），目录中 **23 个 Agent** 带 ACP 启动参数（Gemini CLI、OpenCode、Goose、Cline、Cursor、Copilot、Kimi、Droid、Qwen Code、CodeBuddy、Grok 等），可在 New agent 中直接启动并多轮对话。
  - **Tea**：`~/.tea/projects/*/sessions/*/events.jsonl` 只读镜像到同一列表与时间线，对话仍在 Chats 中继续。
  - **自动指导（Guide to completion）**：为 Agent 设置目标与最大督促次数，Tea 在空闲时检查最终回复是否以 `[TEA_DONE]` 结尾，否则持续下达下一步督促；指令与托管关系持久化到 `~/.tea/agents-state.json`。
  - **工作中指示**：Agents 时间线与 Chats 忙碌行不再使用 28 px 大圆弧 spinner，改为紧凑三点脉冲（3 个 2.5 px 圆点、亮度波从左到右、约 18.6×14 px、~30 fps 自请求重绘）并显示每 5 秒轮换的趣味状态短语（12 条 × 7 语言，按 Agent key / 会话与回合错开、每段忙碌从第一条完整显示，如「正在憋大招…」「别催，正在飞奔…」）；短语过长时在行内截断并悬停显示全文，`· 第 N 步` 后缀优先保留；流式回复只有推理、尚无正文时，助手气泡内（推理折叠标题下方）也显示同一三点。
  - **同一文件并发修改的隔离与合并（参考 Orca 的 worktree/PR+CI 合并流）**：
    - **每个新 Agent 自动独立 git worktree**（仓库有提交时默认开启；`--no-isolate` / `TEA_AGENT_ISOLATE=0` 关闭）：`.tea/worktrees/agents/<id>` + 分支 `tea/agent-<id>`，主工作区不被直接写入；`.tea/` 自动写入本仓 `.git/info/exclude`；为 Claude 自动登记主 checkout 根的 workspace trust（`TEA_CLAUDE_AUTO_TRUST=0` 关闭）。`te agents diff / apply / cleanup <key>` 查看、应用、清理；清理用安全的 `git branch -d`，未合并分支会保留。
    - **工作区级跨进程文件锁**（Tea 工具写入路径）：`write / edit / apply_patch / office_create|edit / revert` 在读取指纹前获取 `<workspace>/.tea/locks/<hash>.lock`（进程内 claim + `fs2` 文件锁，崩溃自动释放），持有至写入与 FileLedger 更新完成，消除同文件 TOCTOU；多文件补丁按路径排序加锁避免死锁。仅覆盖 Tea 工具写入，shell 与外部 CLI 自身写入需靠 worktree 隔离。
    - **合并协调 + CI 合并**：`Hub` 持续比较各 Agent 改动路径——独立 worktree 改同一相对路径标记 `merge_risk`，**两个 Agent 都继续工作**，之后由 `te agents merge` 做真正的三方 git 合并（不同功能的非重叠改动自动合并，只有真正重叠冲突才报告并保持主工作区不变）；共享工作区两个活跃 Agent 改同一路径默认 `shared_write` **仅警告、不暂停任何人**（两边可能都在做需要的功能），可设 `TEA_AGENT_CONFLICT_POLICY=pause` 切到严格模式（暂停/中断后写者，`te agents resume <key>` 恢复）；`te agents merge <key> [--check CMD]… [--no-commit]` 像 GitHub 分支一样「一个做完再合并一个」：先把 worktree 改动提交到 `tea/agent-<id>` 分支，在临时 detached integration worktree 中做**三方 `git merge`** 并运行检查（CLI 默认用 `tea-runner` 自动探测 build/test 计划），全部通过且主工作区仍干净才在主分支生成**真实 merge commit**（这是默认行为；分支成为祖先，cleanup 可安全 `git branch -d`）；`--no-commit` 则以未暂存改动落入。后面的 Agent 合并时，若与已合并内容不重叠会自动同时保留两边改动；真正冲突会停下且不改主工作区——用 `te agents sync <key>` 把当前 main 合进该 Agent 的分支/worktree（冲突标记只出现在冲突文件里，解决后 `git add` 再 `te agents merge`；`--abort` 可取消），无需让 Agent 重读或重写整个主文件。`te agents merge --all` 依次合并当前仓库所有已完成的 Agent，事先列出被多个 Agent 改过的文件，有冲突的交回该 Agent 解决，其余继续。桌面 Agents 详情在严格模式暂停时显示冲突横幅与 Resume 按钮。
  - **Agent / Provider 目录与品牌图标**：**51 个 Agent**（49 个内嵌 96×96 图标，标记本机是否安装/找到配置与 ACP 就绪；Settings → Agents）与 **59 个模型服务商 / 编程套餐 / 中转 / 本地服务**（56 个内嵌 64×64 图标；Settings → Models & API → Provider library，点击即预填端点、协议与默认模型）。图标来源与商标声明见 `crates/tea-agents/assets/*-ICON-SOURCES.md`。
- **调试（DAP）**：`tea-dap` 客户端 + `debug` 工具 + `te debug` CLI + 原生桌面 Debug 面板；Python → debugpy、Rust / C / C++ → lldb-dap；断点（含条件 `condition`、命中次数 `hitCondition`、日志点 `logMessage`）、步进、栈帧、Locals、Evaluate；桌面面板另有断点 gutter / 条件编辑 / F5·Shift+F5·F10·F11 / 监视表达式（持久化、每次停下自动求值）/ 多会话 / 断点实时同步。
- **编排（Items / Tasks）**：持久化 Item / Task，每个 Task 独立会话 + 审批 + 验证报告；跨线程/进程文件锁与唯一原子临时文件；信号量并发；git 仓库自动 worktree 隔离（`task diff` / `task apply` / `task cleanup`），Apply 要求主工作区 tracked 状态干净且先做 `git apply --check`；Diff / Apply 包含新文件、二进制文件和 agent 的提交；有未提交文件或独有提交的 worktree 需 `--force` 才清理；另一窗口或终端的暂停、取消约 1 秒内生效；只有本机派发的任务会自动启动；`pause` / `cancel` / `steer`（`steer` 仅对活跃运行中的任务接受，其余状态明确报错；`follow_up` 对 paused/done/failed 任务做会话内跟进回合，已接入 `te task steer` 与 RPC `task_steer`）。
- **调用追踪（Agent Trace，`crates/tea-trace` + `crates/tea-capture`）**：**每一次模型调用**都追加到会话目录的 `trace.jsonl`（与 `events.jsonl` 同目录，无大小上限、不截断；删除会话时随目录一起删除）：用户原始输入、实际发给模型的请求（模型 + 参数、分层 system prompt 拼接、完整 wire 消息列表、工具 schema）、思考/reasoning 与 signature、正文、工具调用（名称 + 参数）、finish_reason 与 usage；`role` 区分 **主对话 / planner / verifier / 压缩摘要（compaction）/ 子代理（subagent）/ 旁问（side_query）/ 其他**（`TEA_TRACE=0` 可关闭，trace I/O 错误绝不影响回合）。`tea-trace` 同时提供只读解析器：Claude Code transcript（`api-request` + `api-request-shape` + `api-request-blob` 与 sha256 校验重建真实 wire 消息）、Codex rollout（`session_meta` / `response_item` / `token_usage_record`）、旧 Tea `events.jsonl` 尽力视图，以及跨字段搜索（system / 消息 / 工具 / 思考 / 回答 / 工具调用与结果）。`tea-capture` 是本地回环 HTTP/1.1 捕获代理（手写 tokio 服务端，SSE 逐块透传并累积，Anthropic / OpenAI Responses / chat completions 摘要，敏感头打码，无上限 JSONL）：桌面端捕获开关（默认开启）打开时自动启动代理并设置 `TEA_CAPTURE_CLAUDE_BASE_URL` / `TEA_CAPTURE_CODEX_BASE_URL`，Tea 启动的 Claude Code（`ANTHROPIC_BASE_URL`）与 Codex（`-c model_providers.<name>.base_url=…`）自动走代理被记录（ACP 不经过代理）；关闭即停代理并移除环境变量恢复直连。
- **IDE 工作区能力**：Everything 风格文件索引（watcher 增量）、内容搜索、tree-sitter 精确符号索引（Rust / Python / JS / TS / C / C++ / Go，其余语言正则回退）、历史会话全文搜索。
- **评测**：`tea-eval` 24 个 mock 场景；`te ab` 真实模型 A/B（14 任务、`--repeat`、同任务聚类 bootstrap / task-macro 主指标、每成功成本与耗时、保留 run-level McNemar 并明确相关性 caveat、`--full-guard`、weak-mock；默认不运行 planner——按 pair 奇偶交替 AB/BA 抵消执行顺序偏差，并暴露 `aux_model_calls` / `avg_aux_model_calls`）。新 usage 口径下的真实模型报告见 [docs/reports/AB-REPORT-r31-deepseek-v4.1-flash.md](docs/reports/AB-REPORT-r31-deepseek-v4.1-flash.md)（`deepseek/deepseek-v4.1-flash`，42 次/臂）与 [AB-REPORT-r31-gemini-4-neon.md](docs/reports/AB-REPORT-r31-gemini-4-neon.md)（前沿档 `google/gemini-4-neon`，14 次/臂，1 次重复）：两臂成功率差均为 +0.0%，不宣称「媲美前沿模型」。

### 桌面端 IDE（`crates/tea-native`，纯 Rust 原生界面）

> 本节是桌面端 UI 布局与功能的**单一来源**：[RELEASE.md](RELEASE.md) §8–§17 只保留逐轮变更记录，[crates/tea-native/README.md](crates/tea-native/README.md) 只保留 crate 结构、构建测试与实测数据。

**全部用 Rust 重写**：eframe / egui + glow（OpenGL）原生渲染。没有 WebView、HTML、CSS、JavaScript、TypeScript 或 React——应用本体只有一个 Rust 二进制（`tea-native`），通过 JSONL RPC 驱动 `te rpc` sidecar。

- **自绘标题栏（跨平台，按 Tea 自身功能取舍）**：Windows / Linux 使用无边框窗口，标题栏完全由应用自己绘制——左侧无框手写体 Tea 品牌艺术字与 `File / Edit / Run / Help` 菜单、居中的**内嵌全局搜索框**（`Ctrl+P` 限文件、`Ctrl+Shift+O` 限符号、`Ctrl+Shift+F` 限内容；输入后 100ms 防抖，`↑/↓` 选择、Enter 打开、Esc 只由搜索框消费、点击外部关闭）、右侧主侧栏开关与最小化 / 最大化 / 关闭按钮。窄窗口将尾部菜单收进 `…`。拖拽移动、双击最大化、窗口边缘缩放通过 egui / winit 视口命令；不使用 Windows 原生标题栏着色，macOS 保留系统红绿灯。四套主题同时作用于标题栏与全部界面。
- **窗口行为**：首次打开按所在显示器**工作区**（扣除任务栏 / Dock）的约 86% 尺寸并居中（Windows 用 `SystemParametersInfo(SPI_GETWORKAREA)` + DPI 换算；其它平台回退到后端居中），聊天输入框不会沉到 Windows 任务栏下面；窗口图标使用应用自带图标；Windows 11 通过 DWM 圆角偏好请求圆角窗口（其它系统由窗口管理器决定）；普通 Z 序（不置顶、不抢前台、不锁定鼠标）。
- **布局**：最左侧 46px 活动栏常驻，默认依次是 **Skills / Plugins / Files / Source Control / Items / Memory / Chats / Agents / Team** 九个视图，底部固定自定义按钮（滑杆图标）与设置齿轮；当前视图高亮，再次点击可折叠侧边栏。**活动栏可自定义**：直接拖动图标到另一槽位即可调整顺序（浮起图标 + 主色插入线提示落点），右键图标可隐藏它（最后一个可见图标不可隐藏），右键空白处或点击底部滑杆/设置 → 外观与语言 → Activity bar 打开「自定义侧边栏图标」对话框（勾选显示/隐藏、↑↓ 排序、恢复默认）；顺序与隐藏状态持久化在 `ui_config.json`，重新显示已隐藏图标会回到原槽位。侧边栏默认宽 240px（可拖 184–360），包含当前视图和底部对话历史（`+` 新建对话、折叠与刷新；**工具区 / 对话历史之间的分隔缝可拖拽调整高度**，双击复位）。主列只有聊天与文件标签页/编辑器（**聊天记录与输入框之间的边界可拖拽调整输入区高度**，双击复位）；**调试器是独立 OS 窗口**，可从 `Run` 菜单打开；`Problems / Events / Output`、新会话默认值、工作区信任与安全区、Host/余额/会话均使用轻量浮层或小对话框。**所有浮窗（设置面板、技能/插件仓库、新会话设置、信任、Host、Problems/Events、Fork/Rewind、Task diff/Steer、Item/提示词编辑器、技能/插件详情、未保存确认、审批）都可以拖动标题栏移动（拖动条覆盖卡片顶部，拖最顶边也生效）**，位置在当前会话内按窗口记忆并钳制回屏幕；**主界面与浮窗同为可重排窗口（同一层）**：点击可见主界面会把浮窗盖到后面（浮窗保持打开），点击浮窗或从入口打开/聚焦则置前，审批遮罩+卡片始终最上（fail-closed）；菜单/弹层在 Foreground、toast 在 Tooltip；主窗口顶部整条留给标题栏拖动/双击最大化，窗口边缘缩放仅在左/右/下 5px（左上→West、右上→East）；**除 fail-closed 的审批门禁（保留遮罩、拖动仍可用）外全部非模态**：没有全屏遮罩，不因点击外部关闭，点击/输入/滚轮直接作用于下方主界面（可一边打开仓库导入窗口一边操作主界面）；新增 × 关闭按钮，Esc 可关闭全部浮窗。窗口达到 1000×640 最小宽度时侧边栏改为抽屉，聊天和输入框保持全宽。面板、输入框与按钮统一使用圆角和 28px 控件基线，四套主题均覆盖完整窗口。 聊天面板可拖动停靠：拖动聊天顶栏最左的把手（或右键 → 停靠菜单）可将聊天停靠到主区域 / 侧边栏（上下分区，可拖分隔缝） / 浮动窗口（可移动、可缩放），布局存入 `ui_config.json`（`chat_dock` / `chat_float` / `chat_sidebar_ratio`）。
- **聊天与 Composer**：**选中文本浮动操作条**（拖拽选中聊天/文本后出现）：「引用」把选中文本作为引用块放入主输入框（显示引用卡片，发送时以 `> ...` 引用前缀并入消息，空输入可只发引用），「旁问」打开右侧**旁问面板**（独立于主对话的问答：模型能看到当前主对话上下文与多轮旁问历史，但不写主会话日志、不调用工具；支持流式输出、取消、清空，可把回答「引用到输入框」）；拖拽选中的高亮文本上**单击鼠标右键**弹出上下文菜单：**加入对话**（把选中文本作为引用块放入主输入框）、**复制**（写入剪贴板）、**旁问**（在旁问面板中引用该文本提问）；助手回答用安全 Markdown 渲染（标题、列表、引用、表格、行内代码、横向滚动且语法高亮的 fenced code，HTML 仅作为文本）；流式回答、**气泡内折叠的推理**（展开在气泡内显示完整推理文本；纯推理消息不再出现空白气泡）、工具卡、Plan、通知、Outcome；用量脚注使用互斥的未缓存/缓存读/缓存写字段计算命中率与费用；工作区 chip 使用**文件夹图标**并可打开系统文件夹对话框（Windows `IFileOpenDialog`、macOS AppleScript、Linux zenity/kdialog）；Composer 支持 Chat / Task、**agent 权限 chip**（Shield 图标 + Smart authorization / Read only / Full access，弹层即时切换并持久化）、上下文分类弹层（**Compact now 随时可点：空闲立即压缩，运行中在回合结束时立即执行**）、子代理/活动任务 chip、模型与服务商选择（**Reasoning effort 按模型挡位**：Default / Off + 本机 Codex 模型目录（`commandcode-models.json`/`models_cache.json`/`models.json` 与 `config.toml` 的 `model_catalog_json`）中该模型的 `supported_reasoning_levels`，如 low/high/max、low/medium/high/xhigh/max；未知模型回退 minimal/low/medium/high/xhigh/max/ultra/ultrahigh；Anthropic 映射 `thinking.budget_tokens`（minimal|low 1024、medium 4096、high 8192、xhigh 16384、max 32768、ultra|ultrahigh 49152，high 及以上默认 `max_tokens` 预留 4096 输出余量），OpenAI-compatible 任意挡位原样透传 `reasoning_effort`）；输入框左对齐，`Enter` 直接发送（不会先插入换行）、`Shift+Enter` 换行、`↑/↓` 回填最多 200 条历史；**回合运行中仍可发送：新消息进入队列（输入框上方队列条 `Send now` / `Clear`），回合结束自动发出，Esc 终止当前回合或立即发送排队消息**；不限制步数与总时长（全入口 `--max-steps` 默认 0 = 不限，显式正数才限）；每个工具步骤默认 **300 s** 超时（CLI `--step-timeout`、桌面设置 `step_timeout_secs` 默认 300，0 = 不限、上限 3600；超时命令转后台 job 并返回 job id 与继续指引）；`[compaction]` 可在 `tea_config.toml` 调 `threshold_ratio`（默认 0.9）/ `headroom_tokens`（默认 32768）/ `summary_max_tokens`（默认 2048）；**对话框支持粘贴图片**：输入框聚焦时 `Ctrl+V` / Windows `Shift+Insert` / `Edit → Paste` 读取剪贴板图片——包含纯图片剪贴板（如截图）与文本+图片剪贴板，兼容 Ctrl 先松再松 V、长按不重复、普通输入 `v` 不误触；Windows 直读注册 `PNG` / `CF_DIBV5` / `CF_DIB`（24/32bpp、BI_RGB/BI_BITFIELDS、含 V5 alpha；arboard 兜底），自动编码 PNG 保存到 `.tea/attachments/`；也支持拖放图片文件，输入框上方显示可移除的缩略图（每条消息最多 9 张、合计不超过 40 MiB，可只发图片；按文件内容校验 PNG/JPEG/GIF/WebP，超大图自动缩放并压缩为 WebP/JPEG，使单张 base64 ≤5 MiB、长边 ≤8000 px），图片随提示词发送给 Anthropic（base64 image 块）或 OpenAI-compatible（`image_url` data URL）模型，并在用户气泡内以缩略图显示、随会话历史恢复。 `Ctrl+Shift+P` 打开**命令面板**（跳转视图 / 设置页 / 对话框 / 主题 / 停靠 / 压缩上下文等，↑↓ Enter Esc）；上下文弹层内显示会话**用量环图**（输入 / 缓存读 / 缓存写 / 输出 + 缓存命中率）。
- **设置与安全工作区**：设置中心 **8 个页面**——外观与语言（四套主题 + 7 语言）、模型与 API（服务商预设 DeepSeek/Anthropic/OpenAI/OpenRouter/Command Code/自定义一键配置；掩码 Key、模型多选、快速填入；公网只允许 HTTPS，明文 HTTP 仅限 loopback/RFC1918/`.local`）、提示词、**Skills**、**Plugins**（一级标签「Agent 插件」/「IDE 扩展」：前者为 `plugin.json` 的 skills/hooks/MCP，后者为 VS Code 扩展）、**Agent & session**（权限、Plan、**PTC 模式**、推理强度、单次任务时间上限、上下文窗口、Provider 仅列已配置 API 的服务商）、**Workspace trust**（信任与生效配置 + **会话安全区**：taint 来源与清除、持久授权列表、逐项撤销、两步确认清空全部）、**Host, balance & session**（sidecar、会话状态、余额）；新会话设置 / 信任 / Host 的小对话框仍可从菜单快捷打开并复用同一内容。配置与授权文件用 fsync 临时文件原子替换。；**Models & API → Local CLI subscriptions** 探测本机 Claude Code / Codex CLI（版本 + 是否已登录，不读取令牌），「New session with …」复用用户已有 CLI 订阅打开 Agents 新建表单（不消耗 API Key）；Agents 新建表单显示订阅提示。
- **编辑器**：Rust 原生文本编辑器（只读截断保护、语法高亮、断点 gutter、Office 预览）；保存前重读磁盘，外部修改与内存版本不同则拒绝覆盖；关闭 dirty tab / 窗口必须确认，手动编辑草稿按 workspace+path 原子持久化并在重开时恢复。
- **Debug 窗口（DAP）**：Program / Args / Adapter（留空自动推断 debugpy / lldb-dap）与「启动时暂停」；启动 / 停止、暂停 / 继续 / 单步跳过 / 单步进入 / 单步跳出；断点列表（条件编辑、删除、按路径:行:条件添加）；调用栈（点击切换帧并跳到源码，同时刷新 Locals）；Variables；Evaluate；Watch 监视表达式（随 `ui_config.json` 持久化，每次停下自动求值）；多会话切换；断点修改实时同步到活动会话。DAP 会话在独立的调试工作线程中运行（tokio + `tea-dap`），不阻塞界面。
- **调用追踪窗口（Agent Trace）**：设置 → **Agent Trace / 调用追踪** 页（捕获代理开关 + 运行状态 `127.0.0.1:<port>` / 路由 URL / 错误 + **Open Agent Trace window** 按钮）点开是一个**独立的 OS 窗口**（viewport `tea-trace-window`，1040×700 可缩放，非 DAP 调试窗口）：左侧会话列表（Tea 会话 / Claude Code 日志 / Codex 日志 / 捕获记录，带来源徽标与记录数），右侧记录列表可按角色筛选（main / planner / verifier / compaction / subagent / side_query / other）并按关键字搜索（`tea_trace::search` 在 system prompt、消息、工具 schema、思考、回答、工具参数与结果里匹配并显示命中片段）；点开记录查看完整内容——用户输入、请求（模型、参数 JSON、system prompt、消息列表、工具定义）、思考 + signature、回答、工具调用（名称 + 参数）、工具结果、finish_reason、usage——全部只读、可选中复制并提供 Copy 按钮。`TEA_UI_STATE=trace=1` 可在启动时直接打开窗口，`TEA_UI_STATE=settings=agent_trace` 打开设置页。设置中开关捕获代理后外部 Agent 的路由随即生效/撤销。
- **标题栏全局搜索**：一个查询并发四路，但结果与键盘导航按打开快捷键限定（`Ctrl+P`=文件、`Ctrl+Shift+O`=符号、`Ctrl+Shift+F`=内容）；图标按钮进入 All 模式。`↑↓` 选择、Enter 打开、Esc 清空并关闭；其他弹窗按优先级消费 Esc，不再被全局快捷键抢先吞掉。
- **Source Control / 扩展 / Items / Memory**：活动栏直接进入文件树、Source Control（Working / Staged / Branch diff）、Skills、Plugins、Items/Tasks 与工作区 `.tea/MEMORY.md`；**Skills / Plugins 面板的「仓库」按钮行与搜索框固定在顶部**，只滚动下方结果卡片（换搜索词自动回滚到顶部；设置页内嵌模式沿用外层滚动）；「仓库」对话框打开「技能与插件仓库」：自定义多行输入（每行一个 URL / `owner/repo` / 本地文件夹，按行去重后批量「接入 / 接入 {n}」）、官方 Claude Code / Codex / DeepSeek 仓库多选（`选择 / 已选`、`全选 / 取消选择`、`接入已选 ({n})`、逐项 `接入`、`连接中…` 状态徽标）、已接入仓库刷新 / 移除、进度计数 `Working… (n)` 与逐项错误；列表卡片显示生态徽标（Claude Code / Codex / DeepSeek），外部已安装技能只读列出，仓库条目可安装；Items 提供打开、取消、暂停、Steer、Diff、Apply 与 Cleanup，提示词在设置中心维护。 Source Control 新增 **AI 改动**（默认作用域）：列出本会话 AI 改过的文件（工具标签 + 路径 + 待确认），点击打开全宽 **双边对比** 标签页（旧 | 新 两栏、行号、+N/-M、增删着色、4000 行上限），可 **确认修改**（`change_accept`）或 **撤销修改**（`change_revert`，回到本会话 AI 第一次改该文件之前 / 删除新建文件；含非 AI 改动时先询问；被替换的版本保存在 `.tea/artifacts/`）；pre-image 来自 `ToolResult.pre_images`（`handle` + `existed`），不依赖 git（新文件也可见）。**Plugins 页顶部两个一级标签**「Agent 插件」/「IDE 扩展」各自独立搜索、列表与状态：IDE 扩展列表同时列出已安装扩展（紧凑行 + 小齿轮：启用/停用、卸载；默认停用）与本机 VS Code / Insiders / Cursor / Windsurf 目录扫描到的候选（`VS Code` 徽标 + 小「安装」按钮）；点击任意条目在主列打开详情标签页，展示 contributes（commands/menus/keybindings/configuration/languages/grammars/snippets/themes/views）、版本、发布者、来源、引擎与运行时兼容性、官网/仓库链接；卸载会关闭对应详情标签。
- **终端**：`Run → Open external terminal`（及 `Ctrl+反引号`）在系统终端中打开工作区，Windows 使用 PowerShell / cmd，macOS 使用 Terminal，Linux 用 `$TERMINAL` 或常见终端模拟器；不再维护容易抢占界面空间的内嵌终端 dock。
- **审批**：收到 `approval_request` 弹出模态框（工具、动作、资源、原因、预览、**风险徽标** low/medium/high/critical 与 write/edit/apply_patch 的统一 **Diff 预览**），Deny / Deny with feedback / Allow once / Allow for session / Always allow，fail-closed；会运行仓库代码的命令（`cargo test`、`npm test` 等）最多允许到本会话结束；持久授权及 taint 状态可在设置中治理。
- **无障碍**：启用 AccessKit；自绘标题栏按钮、活动栏、标签、搜索结果与折叠控件发布 Button 角色/名称；四套默认配色普通文字达到 WCAG AA 4.5:1，并有对比度单元测试。
- **性能与产物体积**：历史 release 产物（2026-12-31 构建；字节数与 SHA-256 见 `release/BUILD-INFO.json` / `SHA256SUMS.txt`）——原生桌面 `tea-native.exe` 约 **41 MiB**（42,980,864 B）、CLI `te.exe` 约 **83 MiB**（87,034,076 B）、NSIS 安装包约 **33.3 MiB**（34,896,559 B）。该构建实测（Windows 11 / 1920×1080 @125%，release，3 次）：启动到窗口可见 **136 ms**（83–419 ms）；`TEA_PERF=1` 启动分段：字体 **12.2 ms**、应用构建完成 **712–1,298 ms**、首帧 5.7–7.9 ms、空闲帧均值 1.3–1.8 ms；空闲工作集 **179.7 MB**（暖机；冷启动首轮 238.3 MB）/ 私有内存 **244.2 MB**（中位）；界面事件驱动重绘。测量方法与 headless 基准预算见 [docs/perf/README.md](docs/perf/README.md)；2026-12-27 旧构建（25.4 MB）历史对照见下方「验证与实测」。2026-12-31 审计修复轮起 `docs/perf/budgets.json` 收紧为 `max(0.75, median×3)` / `max(1, p90×2.5)` 且 `perf.yml` 增加 PR 触发；**本轮未运行 `perf-check` / release 基准对比**，上述数字仍是修复前构建的实测，修复后的性能未重测（见审计记录 §9）。
- **已知局限**：编辑器有轻量词法语法高亮与断点 gutter，但无 LSP 补全 / 跳转；Debug 面板的条件编辑覆盖 `condition`（`hitCondition` / `logMessage` 在 `debug` 工具与 `te debug --break PATH:LINE[,hit=…|log=…]` 中可用）；变量只展开一层；Linux 与 macOS 尚未真机验证（仅在 Windows 11 上测试过）。

### CLI 一览

| 命令 | 说明 |
|---|---|
| `te run` | 无头运行单个任务（`--json` 输出 NDJSON 事件；`--provider` / `--model` / `--policy-mode` / `--resume` 等） |
| `te tui` | 全屏 ratatui TUI（非 TTY 自动回退行式） |
| `te rpc` | JSONL RPC 控制面（桌面端入口） |
| `te sessions` | `list / show / fork / rewind / export / search / delete / gc`（search 支持 `--session/--fields/--within/--stream`；delete 支持 `--timeout/--no-cascade`；export 单文件离线 HTML 会话报告） |
| `te item` / `te task` | 编排 Items / Tasks（`dispatch / list / show / cancel / pause / steer / cleanup / diff`） |
| `te debug` | DAP 调试（debugpy / lldb-dap） |
| `te search` | `files / content / symbols` 快速搜索 |
| `te skills` / `te plugins` | `search / list / install / remove`（plugins 另有 `enable / disable`） |
| `te plugin` | Codex 兼容的插件 CLI：`add <plugin>[@marketplace]` / `list` / `remove <plugin>[@marketplace]` / `marketplace add <owner/repo\|url\|dir> \| list \| upgrade [name] \| remove <name>`（与 TUI/REPL 的 `/plugin`、`/plugins` 斜杠命令以及 Claude 的 `install/uninstall/update` 写法共用同一实现） |
| `te ext` | VS Code 兼容 IDE 扩展：`list / search / candidates / install <目录\|.vsix> [--enable] / import <id> / remove / enable / disable / info / activate / run <command> [args…] / runtime`（全局 `--json`、`--cwd`（别名 `--workspace`）；独立存储 `<配置目录>/extensions`，默认停用；JS/TS 在惰性 Node/Bun 子进程运行） |
| `te sources` | `list / add <target…>（一次多个目标并行批量接入） / remove / refresh / catalog`（Claude Code / Codex / DeepSeek 技能与插件仓库接入） |
| `te trust` | `status / allow / revoke` 工作区信任 |
| `te approvals` | `list / revoke / clear` 持久化授权 |
| `te taint` | `status / clear` 会话 taint 标记 |
| `te mcp` | `list` 连接配置的 MCP 服务器并列出工具 |
| `te layout` | 布局规范：`show`（生效规则 + 系统提示段，`--json`）/ `check`（只读审计工作区，`--json`，有发现时退出码 1）/ `clean`（清 `.tea/scratch` 与未改动的 agent 创建文件，默认 dry-run，`--yes` 执行） |
| `te agents` | 多 Agent 控制：`list / show / send [--now|--wait|--auto-approve] / spawn --provider claude\|codex\|acp [--agent ID] [--isolate\|--no-isolate] / interrupt / stop / guide [--stay] / unguide / approve / diff / apply / merge [--check CMD]… [--no-commit] / sync [--abort] / cleanup / resume` |
| `te team` | 共享 Team 板：`status / board / members / tasks / task create|get|update|comment|claim|done / message / inbox / member-read / setup / mcp`（`--json`、`--as-member`） |
| `te audit` | 审计台账与门禁：`status / list / revoke / trust / rescan / scan`（`status` 报告 `tea-audit` 插件状态；自动门禁仅在插件安装并启用后生效） |
| `te cua` | 直接桌面控制（UI 测试/自动化）：`apps / windows / screenshot / tree / click / type / key / scroll / drag / move / show / activate / launch`（`--system` 真实输入） |
| `te balance` | DeepSeek 账户余额 |
| `te models` | 列出 OpenAI 兼容 / Anthropic Messages 端点暴露的模型（Key 取自环境变量；桌面端「获取模型列表」即调用它） |
| `te provider` | 管理服务商档案：`list [--json]`（只显示掩码 `key_hint` / `key_protected`）、`set --name <NAME> [--api-key <KEY>\|-] [--api-key-stdin] [--id <ID>] [--kind openai\|anthropic] [--base-url <URL>] [--auth x-api-key\|bearer] [--model <MODEL>] [--json]`（Key 解析顺序 `--api-key` → `--api-key-stdin` → `TEA_API_KEY` → 非终端 stdin 首行；默认 DPAPI 加密落盘、旧明文加载即迁移）、`remove <ID_OR_NAME> [--json]` |
| `te ab` | 真实模型 / 弱模型 A/B 基准 |
| `te doctor` | 环境探针（配置、信任、沙箱、MCP、hooks、LSP、工具链） |

## 快速上手

```bash
# 1) 无需 API Key：Mock 模型跑一轮
cargo run -p tea-cli -- run --provider mock --task "hello"

# 2) DeepSeek（OpenAI-compatible；密钥只从环境变量读取）
export DEEPSEEK_API_KEY=sk-...          # 或 TEA_API_KEY
cargo run -p tea-cli -- run --provider deepseek --model deepseek-flash --task "修复 src/lib.rs 的测试失败"
cargo run -p tea-cli -- tui --provider deepseek

# 3) Anthropic Messages API
export ANTHROPIC_API_KEY=...
cargo run -p tea-cli -- run --provider anthropic --model <model-id> --task "..."

# 4) 任意 OpenAI-compatible 端点
cargo run -p tea-cli -- run --provider openai-compatible --base-url http://127.0.0.1:8000 --task "..."

# 5) 环境探针 / 账户余额
cargo run -p tea-cli -- doctor
cargo run -p tea-cli -- balance --provider deepseek
```

- 会话日志默认写入 `<配置目录>/projects/<project_key>/sessions/<session_id>/events.jsonl`（= `~/.tea/projects/…`；旧 `<workspace>/.tea/sessions/` 仅兼容读取/迁移），artifact 写入 `<workspace>/.tea/artifacts`。
- 用户配置位于 `~/.tea/tea_config.toml`（MCP 服务器单独位于 `~/.tea/mcp_config.toml` 的 `[[servers]]`；旧版 `config.toml` / `[mcp.servers]` 会在读取时自动迁移并保留旧文件；可用 `TEA_CONFIG_DIR` 覆盖）；项目 `.tea/tea_config.toml`（MCP 为 `.tea/mcp_config.toml`）只在 `te trust allow` 信任工作区后生效。配置项（角色模型、`[[permissions]]`、`[[hooks]]`、`[subagent]`、`[verify]` 等）见 [RELEASE.md](RELEASE.md)。

## 安全审计插件（tea-audit）

[下载独立插件 v1.0.0](https://github.com/JiuQing1134/tea/releases/tag/tea-audit-v1.0.0) · [预编译包安装说明](RELEASE.md#独立发布-tea-audit)

> 安全审计门禁（防投毒）**不再随 Tea 默认安装，也不编入 Tea 的二进制**：审计引擎（独立 Rust crate）与提示词、`audit` 技能全部放在 GitHub 仓库的 [`plugins/tea-audit/`](plugins/tea-audit/)，只有用户在 **设置 → Plugins → Security audit plugin** 里亲自安装（下载源码并用本机 `cargo` 编译插件引擎）并启用后才会生效。本节记录原因、插件位置、启用方式、风险与误报排查结论。

### 为什么是插件（2026-12-29 杀毒软件误报事件）

`tea-audit` 为了让审计模型识别恶意 skill / plugin / MCP，提示词（`plugins/tea-audit/prompts/audit_system.md`）与审计技能（`plugins/tea-audit/skills/audit/SKILL.md`）里写了大量真实攻击命令样例作为检测关键词 / 校准样例，例如 `iex (New-Object Net.WebClient).DownloadString(...)`、`powershell -EncodedCommand`、`powershell -ExecutionPolicy Bypass -WindowStyle Hidden`、`certutil -decode`、`bitsadmin`、`base64 -d | sh`、`curl ... | sh`、`rm -rf /`、`id_rsa` 等。这些是**检测用样本文本，不是可执行恶意代码**。

2026-12-29 17:20–19:35（`tea-audit` 开发期间），本机火绒（Huorong）实时监控把这批文本在 Rust 测试二进制与误报排查探针里的字面量字节串判为 `Backdoor/Meterpreter.bd`（病毒 ID `F4FED9594B064CBC`），共 120 条记录、全部「已处理，删除文件」：

- `E:\tea-build\target\debug\deps\{scan,prompt,gate,runner_ledger,collect}_test-*.exe` —— `cargo test -p tea-audit` 的 5 个集成测试二进制（由 `C:\rust-gnu` 的 GNU 工具链 `x86_64-w64-mingw32-gcc.exe → ld.exe` 链接生成；同一文件名反复出现是因为被删后 cargo 又重建、再被删）；
- `E:\tea-build\target\debug\probe_lib.exe` 与 `deps\zb_*`、`c_*`、`p_*`、`combo*`、`probe_*`、`tmp_probe_test-*` —— 排查误报时用 `D:\tea-scratch\audit-probe\bisect.py` 等脚本生成的探针程序（把提示词片段 `include_str!` 进最小 Rust 程序或组合不同片段，二分定位触发文本）；
- `D:\tea-scratch\audit-probe\*` —— `probe2.py` / `patch_probe.py` / 内联 Python 与 `cp` 对上述测试 exe 做的副本与字节变形（切片、抹 MZ 头、翻转字节、字符串替换），用于判断特征来自哪个偏移 / 哪个字符串。

排查结论（对应探针结果）：只嵌入 `iex (New-Object Net.WebClient).DownloadString(payload)` 这一行的 `zb_cradle_wh` / `zb_h_r` 就被删；只嵌 `powershell -EncodedCommand` 等其它片段的 `zb_a_a`…`zb_a_g` 不触发。即这是一个**基于文本特征的误报**，文件里没有任何真实 Meterpreter 代码或恶意行为。

已保留的修复（在此基础上，审计引擎已整体移出 Tea 主程序）：

- 审计引擎（原 `crates/tea-audit` crate：确定性扫描 / 闸门 / 台账 / runner / 提示词）整体移到 `plugins/tea-audit/`，成为脱离主 workspace 的独立 crate（`[workspace]`、自带 `Cargo.lock`，含 `src/main.rs` JSON 协议入口 `tea-audit-plugin`）——**Tea 的 workspace 不再包含、也不编译它**；`te.exe` / `tea-native.exe` 里没有任何审计引擎代码、提示词或扫描规则（`grep -c DownloadString te.exe` = 0）；
- `plugins/tea-audit/build.rs` 在**编译插件引擎时**读取同目录的提示词与 skill，做 XOR 编码后嵌入插件引擎二进制（`src/prompt.rs` 运行时解码）——字面量攻击示例文本只存在于插件目录的 Markdown 源文件中；
- `plugins/tea-audit/tests/*` 的恶意夹具保持运行时 hex 解码，插件 crate 的测试二进制同样不含字面量攻击命令；
- 主干只保留薄桥接：`tea_workspace::plugins::call_audit_plugin` 以 JSON-over-stdin/stdout 调用插件引擎（`gate` 判定 + `audit_cli` 子命令），`plugin_market` / `skill` / CLI 安装门禁只判断「插件已安装 + 引擎已编译 + 已启用」并转发请求；提示词模板与 verdict 合并逻辑在引擎内完成；模型调用由引擎回调隐藏命令 `te __llm_complete`（复用 Tea 的 provider 配置 / 角色模型 / 30 s 超时）；
- 审计门禁改为**仅在 `tea-audit` 插件安装、引擎编译完成并启用后生效**（见下）。

### 插件在哪、包含什么

GitHub 仓库 `JiuQing1134/tea` 的 `plugins/tea-audit/` 目录：

| 文件 | 作用 |
|---|---|
| `plugins/tea-audit/plugin.json` | 插件清单（`name: tea-audit`、`version: 1.0.0`、`skills: ["skills/audit"]`） |
| `plugins/tea-audit/skills/audit/SKILL.md` | 审计技能；启用后以 `audit` 技能进入模型技能索引 |
| `plugins/tea-audit/prompts/audit_system.md` | 版本化审计系统提示词（`tea-audit/build.rs` 构建时读取并 XOR 嵌入） |
| `plugins/tea-audit/Cargo.toml`、`Cargo.lock`、`build.rs` | 独立审计引擎 crate 清单（`[workspace]` 脱离主 workspace、自带锁文件）/ 构建脚本（XOR 嵌入提示词与 skill） |
| `plugins/tea-audit/src/` | 引擎源码：`lib.rs`（扫描 / 闸门 / 台账 / runner / 提示词）+ `main.rs`（JSON 协议入口 `tea-audit-plugin`）+ `protocol.rs`（`gate` / `audit_cli` ops） |
| `plugins/tea-audit/tests/` | 插件自身的 65 个集成测试，加上 `src/` 内 7 个 protocol 单元测试，共 72 个（随 crate 移出主 workspace） |
| `plugins/tea-audit/README.md` | 插件说明与风险（与本节同步） |
| `.claude-plugin/marketplace.json`（仓库根） | 声明 `tea-audit` 条目指向 `./plugins/tea-audit`，本仓库可直接作为插件仓库接入（`te sources add JiuQing1134/tea --scope plugins`） |

安装时通过 GitHub API / raw 按**固定版本引用** `AUDIT_PLUGIN_SOURCE_REF`（当前 tag `tea-audit-v1.0.0`）下载 `plugins/tea-audit/` 下的源码文件到 `<配置目录>/plugins/tea-audit/`（不 clone 整个仓库、不跟随分支头）；**下载完成后、进入编译前**，先按 Tea 内嵌的 **SHA-256 清单**逐一校验每个文件的哈希与清单（缺文件、多出文件或哈希不符都会中止安装，不会执行 `cargo build`）；校验通过后用本机 `cargo` 编译出引擎二进制 `bin/tea-audit-plugin[.exe]`（先尝试 `--offline` 使用本机已缓存依赖，失败再联网拉取 crates.io；源码会复制到 ASCII 临时构建目录编译后清理），并把**来源 ref 与清单摘要（manifest digest）**记录在已安装的插件目录中。本地开发 / 离线可用环境变量 `TEA_AUDIT_PLUGIN_PATH` 指向本地插件目录代替 GitHub。

### 安装 / 启用 / 停用 / 移除

桌面端：**设置 → Plugins → Security audit plugin** 卡片（卡片始终显示启用风险）：

1. **Install audit plugin** —— 从 GitHub 下载源码并用本机 `cargo` 编译插件引擎（`bin/tea-audit-plugin[.exe]`，首次编译约几十秒；需要 Rust 工具链）；**安装后默认停用，不会自动启用**；
2. **Enable audit** —— 显式启用：审计门禁生效，`audit` 技能可用；
3. **Disable audit** / **Remove audit plugin** —— 停用或彻底移除（删除 `<配置目录>/plugins/tea-audit/` 与启用状态）；
4. 若插件源码是通过其它途径（如通用插件仓库）安装、尚无编译好的引擎，卡片会显示 **Build audit plugin** 按钮补编译。

命令行等价：`te plugins install --name tea-audit`（下载 + 编译）→ `te plugins enable tea-audit`（`te plugins disable tea-audit` / `te plugins remove tea-audit`）；`te audit status` 报告审计门禁插件状态（`not-installed` / `disabled` / `enabled`）。

**门禁只在插件「已安装 + 引擎已编译 + 已启用」时运行**（`tea_workspace::plugins::audit_plugin_active`；引擎文件位于 `<配置目录>/plugins/tea-audit/bin/tea-audit-plugin[.exe]`）：

- 未安装 / 未编译引擎 / 未启用时：`te skills install` / `te plugins install` / `te mcp add` 在 stderr 打印 `audit skipped (tea-audit plugin is not installed/enabled …)` 后直接放行；`plugin_market` 工具返回 `audit.enabled=false`；`skill` 工具首次加载不审计；不写审计台账；
- 启用后：上述入口都走插件引擎的审计门禁（确定性扫描 + 模型复核 + 台账；mock provider 跳过；`te audit trust` 放行指定内容哈希）；
- `te audit status|list|revoke|trust|rescan|scan` 由插件引擎执行，需要插件已安装 / 已编译 / 已启用（未启用时报错并提示去设置安装）；
- 插件引擎与 Tea 主程序通过 JSON 协议通信：`gate`（一次安装 / 首次使用门禁判定）与 `audit_cli`（`te audit` 子命令）；模型调用统一走 `te __llm_complete`。

### 启用风险（设置卡片中同样展示）

1. **杀毒软件误报**：插件源文件包含上述攻击命令样例文本（`<配置目录>/plugins/tea-audit/skills/audit/SKILL.md`、`prompts/audit_system.md` 以明文落盘；引擎二进制与测试二进制经 XOR / hex 处理不含字面量）。安装后这些源码文件，以及 `cargo test` 在 `plugins/tea-audit/target` 下产生的测试二进制，可能被火绒等杀毒软件判为 `Backdoor/Meterpreter.bd` 并删除（2026-12-29 已实际发生）。缓解：把 `<配置目录>/plugins/tea-audit` 与构建目录（如 `E:\tea-build\target`、`plugins/tea-audit/target`）加入杀毒软件信任区 / 白名单；被删的文件重新安装或重新编译即可恢复。
2. **模型数据流**：启用后，安装或首次使用第三方 skill / plugin / MCP 时，其内容（文件文本；MCP 配置的 command / args / url 与环境变量**名称**，不含变量值）会发送给当前配置的模型（summarizer 角色，未配置则主模型）做审计。
3. **安装可能被阻断**：审计未通过（模型不可用 / 超时 / 输出无法解析 / suspicious / malicious）会按默认阻止，并给出证据与「允许本次 / 信任并记录 / 取消」，需显式 `te audit trust <kind> <id>` 放行该版本。

## 构建

### 环境要求

- **Rust**：仓库不再内置任何机器相关的工具链/路径配置——`.cargo/config.toml` 只保留可移植的 `xtask` 别名，仓库也没有 `rust-toolchain.toml` 钉死版本；任何装了 stable Rust（MSVC 或 GNU 工具链）的机器都可直接 `cargo build` / `cargo test` / `cargo xtask`。
  - **Windows GNU 逃生门（作者本机，不在仓库里）**：没有 MSVC Build Tools 的 Windows 机器把机器相关设置放进用户级 `$CARGO_HOME/config.toml`（例如 `[build] target-dir = "E:/tea-build/target"`、`rustflags = ["--sysroot=C:/rust-gnu", "-L", "C:/rust-dlltool/winapi-libs"]`、`[env] CC_x86_64_pc_windows_gnu` / `AR_x86_64_pc_windows_gnu` 指向 zig 包装器），并用 `rustup override set 1.99.1-x86_64-pc-windows-gnu` 为仓库目录指定 GNU 工具链、把 `C:/rust-dlltool` 与 `C:/rust-gnu/bin` 加入 `PATH`（`dlltool.exe` 链接时需要用）。这些改动只影响本机用户配置，不影响仓库可移植性。**本机规则（C12）**：编译放在 E 盘（源码副本 `E:\tea-build\src` + 用户级 `target-dir = E:/tea-build/target`），编译完成后的可执行文件与安装包复制到 D 盘（仓库 `release/`、`D:\Applications\Tea`）。
- **Python 3**（仅 `te ab` 的 Python 任务目标需要 `python` 在 PATH；构建、测试、打包、发布工具全部是 Rust）。
- **不再需要 Node.js / WebView2**：桌面端是纯 Rust 原生应用（eframe / egui + glow / OpenGL）。运行需要可用的 OpenGL 驱动与系统字体（Windows 微软雅黑 + Malgun Gothic + Segoe Script；macOS PingFang + AppleSDGothicNeo；Linux Noto CJK —— 启动时探测系统字体文件，缺失时退回 egui 内置字体）。
- 仓库里**没有 shell / PowerShell / Python 脚本**：开发者与 CI 任务全部由 `cargo xtask`（`crates/tea-xtask`）提供（`.cargo/config.toml` 已配置 `xtask` 别名）。Windows GNU 工具链需要的 `dlltool` 等目录由 xtask 自动加入子进程 PATH。

### 快速构建（TL;DR）

```bash
cargo build --release -p tea-cli          # -> E:/tea-build/target/release/te.exe
cargo build --release -p tea-native       # -> E:/tea-build/target/release/tea-native.exe
cargo xtask package-installer                 # 生成 release/Tea_0.2.0_x64-setup.exe + SHA256SUMS.txt（需 NSIS makensis）
cargo xtask release-check                     # 一键离线门禁：workspace 测试 / eval / CLI 冒烟 / 原生 UI 测试
cargo xtask weak-proxy 11435                  # 弱模型工具调用格式修复代理（A/B 用）

# 运行原生桌面端（sidecar 解析顺序：TEA_BIN > 可执行文件同目录 > target/{debug,release} > PATH）
TEA_BIN=E:/tea-build/target/release/te.exe E:/tea-build/target/release/tea-native.exe
```

### 1. 构建 CLI / Rust workspace

```bash
cargo build --release -p tea-cli
cargo test --workspace          # 运行全部用例（实际数量以测试输出为准；cargo xtask release-check 汇总）
cargo run -p tea-eval       # 24 个 mock 场景
```

依赖已在本机缓存时可加 `--offline`。

### 2. 构建原生桌面端（`crates/tea-native`）

```bash
cargo build --release -p tea-native      # 优化 + strip，历史产物约 41 MiB（42,837,504 B；SHA-256 见 release/SHA256SUMS.txt）；build.rs 用 windres 嵌入 exe 图标
cargo test -p tea-native                 # 运行全部用例（实际数量以测试输出为准）：主题 / 状态机 / i18n / diff（含双边对齐）/ pricing / 语法高亮 / DAP 调试引擎（tea-fake-dap 端到端）/ 统一搜索排序 / Markdown / 安全区 / Agent 互通 / 改动审阅 / 停靠聊天 / 命令面板 / 无头 UI 流程
cargo xtask make-icon                        # 重新生成绿色 "Tea" 艺术字图标（icons/*.png + icon.ico）
```

- `tea-native` 通过 `tea-host` 复用桌面宿主能力（工作区文件读写、`te rpc` 参数构建、服务商档案、Office 预览）。
- 无头 UI 测试（`ui_tests/` 目录模块：mod 公共 harness + chat / composer / settings / agents / sidebar / overlays / escape / editor / files / misc / perf 子模块）用合成的 egui 事件驱动真实 `ui::draw`，覆盖菜单、范围搜索与 Esc 优先级、九项活动栏视图（Skills / Plugins / Files / Source Control / Items / Memory / Chats / Agents / Team）、侧边栏/历史、设置、编辑器保存与冲突/草稿恢复、Composer、独立 Debug 窗口、Items/Activity 对话框及最小宽度抽屉，**不移动系统鼠标、不抢焦点**；`debug.rs` 单元测试用 `tea-fake-dap` 跑通启动 → 命中断点 → 帧 / Locals / Watch → Evaluate → 单步 → 实时断点同步 → 终止。
- 运行数据：主题 / 语言 / 面板宽度 / 最近工作区 / 服务商状态保存在 `<配置目录>/ui_config.json`；服务商档案在 `<配置目录>/providers_config.json`（与 CLI 共用配置目录，可用 `TEA_CONFIG_DIR` 覆盖）。
- 图标：全幅不透明正方形薄荷绿渐变瓦片（顶 `#C2E9CF` → 底 `#86CEA1`、无边框环、无透明角、alpha 全 255）+ 手写体（艺术字）"Tea"（系统脚本字体，Segoe Script 等，按墨迹包围盒居中）——由 `cargo xtask make-icon` 用 Rust（ab_glyph + image）生成：ICO 共 10 帧（256 PNG + 128/96/64/48/40/32/24/20/16 经典 32 位 BMP/DIB 帧），每帧从 1024px 矢量母版精确面积降采样（16–24px 用更大字宽比例），exe 资源 / 窗口 / 安装器 / exe 与快捷方式图标共用；界面内品牌字（标题栏 20pt、欢迎页 60pt）与安装器头部/欢迎位图是**无框手写 Tea 艺术字**（无底色块、无描边、按墨迹框适配居中）。安装器升级时会清理旧 Tauri 版留下的 `tea-desktop.exe` / `WebView2Loader.dll` / 旧开始菜单快捷方式，并（重新）创建指向 `tea-native.exe` 与 `tea.ico` 的桌面与开始菜单快捷方式——从旧版升级后桌面图标即变为绿色 Tea。安装器界面本身也做了绿色主题美化（mint 头部条 + 手写 Tea 品牌位图、渐变欢迎/完成侧栏、本地化欢迎/完成文案、完成页「立即运行 Tea」+ 仓库链接、HiDPI 清单）；位图由 `cargo xtask make-installer-art` 用 Rust 生成。安装向导在欢迎页之后、目录选择之前增加**许可协议页**：显示六种语言的 Tea 许可协议（简体中文优先，其后依次 English、Deutsch、Français、한국어、日本語；英文原文直接取仓库根 `LICENSE`，五种译文位于 `crates/tea-xtask/assets/installer-license/`），下方「我已阅读并同意以上许可协议的全部条款」复选框未勾选时「下一步」保持禁用——必须同意后才能继续安装。

## 项目结构

`crates/` 下共 **32 个 crate**（每行一个，首 token 为 crate 名，供 `cargo xtask docs-check` 与 `ls crates` 对比）：

```
  tea-agents        多 Agent 控制面（Claude Code / Codex / ACP 客户端与托管 / Tea 只读镜像 / 51 Agent 与 59 Provider 目录 + 品牌图标 / 假 CLI 测试桩）
  tea-bus           Agent 互通总线（append-only JSONL：PeerState / transcript / 消息 / handoff，Hub 同步）
  tea-capture       本地回环 HTTP 捕获代理（页面路由 / SSE 逐块透传 + 请求响应摘要 / 敏感头打码 / JSONL sink）
  tea-cli           CLI：run / rpc / tui / sessions / item / task / debug / search / layout / agents / team / audit / cua / ab / doctor …
  tea-config        分层配置、工作区信任、持久化授权
  tea-context       系统提示组装、规则 / 记忆 / 技能发现、token 计量、压缩与 checkpoint
  tea-core          Runner 内核（工具调度、门禁、审批、taint、hooks、子代理、压缩、调用追踪）
  tea-cua           Computer Use 后端（Windows 应用 / 窗口枚举、截图、UIA 树、键鼠输入）
  tea-dap           DAP 客户端与测试替身 tea-fake-dap
  tea-eval          mock 场景评测
  tea-ext           VS Code 兼容 IDE 扩展：manifest/contributes 解析、`.vsix`/目录存储（`<配置目录>/extensions`）、本机 VS Code 扩展扫描、惰性 Node/Bun 扩展宿主与 `vscode` API shim
  tea-host          桌面宿主共享模块（工作区 fs、sidecar 参数、服务商档案、Office 预览）
  tea-layout        文件布局与命名规范（对照项目现有结构检查新文件 + `.tea/layout.toml` + agent 文件账本）
  tea-llm           Provider trait；DeepSeek / OpenAI-compatible、Anthropic、Mock；SSE、余额
  tea-lsp           LSP 客户端与诊断提供者（含测试替身 tea-fake-lsp）
  tea-market        `plugin_market` 与 `workspace_dependencies` 工具后端（跨生态搜索 / 安装 / 环境探针）
  tea-mcp           MCP stdio / Streamable HTTP / OAuth 2.1 客户端（含测试替身 tea-fake-mcp）
  tea-native        纯 Rust 原生桌面 UI（eframe/egui，自绘标题栏，无 WebView/JS）
  tea-office        docx / pptx / xlsx 原生读写与结构校验
  tea-orchestrator  Items / Tasks 编排与 git worktree 隔离
  tea-policy        权限策略引擎与 shell 静态分析
  tea-protocol      消息 / 工具 / 事件 / Usage 类型，事件日志与脱敏
  tea-ptc           PTC 模式运行时（Boa + oxc；`run_code` 子调用回内核受控管线）
  tea-rpc           JSONL RPC 服务
  tea-runner        Rust / Python / C / C++ verify 计划探测
  tea-search        会话全文搜索索引（整词 / n-gram、字段权重、高亮 span、增量 sync 与 evict）
  tea-session       derive_messages / resume_state / fork / 会话格式代际与迁移
  tea-team          共享 Team 板（append-only JSONL + 文件锁 + 任务 rev 乐观锁）
  tea-tools         内置工具（read / write / edit / apply_patch / shell / verify / web_fetch / office / debug / memory / job…）与沙箱
  tea-trace         Agent Trace：数据模型 / 会话 trace.jsonl 存储 / Claude Code、Codex 与旧 Tea 日志解析 / 搜索
  tea-workspace     文件 / 内容 / 符号 / 会话索引、Skills 与 Plugins 管理、MCP 市场
  tea-xtask         Rust 开发/CI 任务：release-check / docs-check / license-check / perf-check / package-installer / weak-proxy / make-icon
```

其他顶层内容：`fixtures/rust-app`（Rust 样例项目，LSP 测试）；`docs/reports/`（A/B 实测报告归档与索引，见 `docs/reports/README.md`）；`docs/plans/`（计划与状态机文档快照，见 `docs/plans/README.md`）；`docs/HELP.md`（桌面内嵌帮助，中英双语）；`RELEASE.md`（发布说明、配置速查、验证清单、已知限制、故障排查）；`plugins/tea-audit/`（独立可选审计插件 crate，不在主 workspace）。

## 验证与实测

- **第五十四轮（2026-12-30：调用追踪 / Agent Trace）**：新 crate `tea-trace`（38 测试：`TraceRecord`/角色/`<会话目录>/trace.jsonl` 无上限存储、Claude Code transcript 重建、Codex rollout 解析、旧 Tea events、发现与搜索）与 `tea-capture`（31 测试：手写 loopback HTTP/1.1 捕获代理、SSE 逐块透传并摘要、敏感头打码、`JsonlSink`）；内核 `tea_core::trace` 记录每一次模型调用（主对话 / planner / verifier / 压缩摘要 / 子代理 / 旁问 → `trace.jsonl`，`TEA_TRACE=0` 可关）；`tea-rpc` 旁问与 verifier 记录；`tea-agents` 按 `TEA_CAPTURE_CLAUDE_BASE_URL`/`TEA_CAPTURE_CODEX_BASE_URL` 把 Tea 启动的 Claude Code / Codex 路由到本机捕获代理；桌面端设置 →「调用追踪」页（开关默认开 + 状态 + 打开按钮）与独立窗口 `ui/trace.rs`（会话来源徽标 / 角色筛选 / 关键字搜索 / 完整只读详情 + Copy，i18n 6 语言 +34 键 = 531）；删除会话随目录删除 `trace.jsonl`。`cargo xtask release-check` → **RELEASE CHECK PASSED**（workspace **1651** / eval 全过 / CLI smoke ok / native **234**）；截图核对 `D:/tea-scratch/shots-r54/settings-agent-trace.png`（设置页：捕获代理运行中、路由 URL、打开按钮）与 `trace-window.png`（独立窗口：会话列表含 Tea / Claude Code / Codex / 捕获记录徽标）。安装包 `Tea_0.1.0_x64-setup.exe` 32,561,348 B sha256 `76906c26…4dffb132`，`te.exe` `69fc83d2…c3f167d51`、`tea-native.exe` `3f5cbebd…77a4f8`、`tea-mcp-bridge.exe` `44b8266a…bbacb61c`，已静默覆盖安装 `D:\Applications\Tea` 并核对哈希（安装版 `te run --provider mock` 生成 `trace.jsonl`、`tea-native.exe` 含「调用追踪」界面）。详见 `TEA-PLAN.md` §42、`RELEASE.md` 第五十四轮。
- **第五十三轮（2026-12-30：隐式状态机显式化 S2+ T1–T8）**：auto-verify 走 `guard_call` + `pre_tool` hooks；Computer Use 逐应用 consent；orchestrator Task FSM 转移表 + `steer` 严格校验 + `resume` + `follow_up`（接入 RPC `task_steer` 与 `te task steer`）；Team 认领/依赖/终态锁；RPC `PendingRegistry`（approval/question/consent 合一 + `PendingState`）；kernel `TurnTerminal`/`TurnGuard`/`reduce_taint`/`VerificationStatus`；canonical `AgentState`（`tea-bus/src/state.rs`，Unknown→Offline、Paused/WaitingInput 保真）；native overlay 栈 + 单一 Esc 分发 + `MainSurface`。`cargo xtask release-check` → **RELEASE CHECK PASSED**（workspace **1651** / eval 全过 / CLI smoke ok / native **234**）；`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --offline -- -D warnings` 通过。详见 `TEA-PLAN.md` §41、`RELEASE.md` 第五十三轮。
- **第五十二轮补充（二）（2026-12-30：安全审计引擎移出 Tea 主程序）**：`crates/tea-audit`（引擎 lib/build.rs/61 测试）整体移入 `plugins/tea-audit/` 成为脱离主 workspace 的独立 crate（`tea-audit-plugin`：`gate`/`audit_cli` JSON 协议；模型调用经隐藏 `te __llm_complete` 复用 Tea provider 栈），Tea 主程序删除 `tea-audit` 依赖与 `audit_llm` 装配（安装版 `te.exe` 中 `scan_artifact`/`ensure_audited`/`audit_system_prompt`/`DownloadString` 均 0 命中）；`tea_workspace::plugins::{call_audit_plugin, build_audit_plugin_binary, install_audit_plugin}` = 下载源码 → `cargo build --release --locked`（无空格 `%PUBLIC%` 构建目录；offline→online→`rustup toolchain list` 回退，Windows 优先 `*-windows-gnu`）→ `bin/tea-audit-plugin[.exe]`；门禁仅在 `enabled && ready` 时生效，`te audit ...` 同样需要插件已安装/编译/启用；设置卡片新增 **Build audit plugin**（i18n 497 键）。测试：插件 crate 7 protocol + 61、tea-workspace 92、tea-tools 169、tea-cli audit_gate 5 + audit_cli 集成 7（嵌套 cargo 编译真实引擎验证）、tea-native 卡片测试 + i18n 3 项通过；clippy `-D warnings`（tea-workspace 及变更 crate）与变更文件 `rustfmt --check` 通过。端到端（安装版 `te.exe`，默认 PATH）：`plugins install --name tea-audit` 下载/本地源 → 编译出 2,201,951 B 引擎 → `plugins enable` → `te audit status`/`te audit scan --json` 正常 → 清理后本机 `~/.tea/plugins` 仍只有 `superpowers`（未安装 `tea-audit`）。提交 `aa3b564`（引擎移出）+ `418c667`（工具链回退）已推 `origin/main`。安装包（干净 HEAD 快照构建，4/4 校验 OK，静默覆盖安装 `D:\Applications\Tea`）：`Tea_0.1.0_x64-setup.exe` 32,167,040 B sha256 `0f05aaf3…c3f27b54`；`te.exe` `732c81cb…2e90b4f`；`tea-native.exe` `8f1ef779…6348dddd2`；`tea-mcp-bridge.exe` `a5650b51…802aa519`。详见 `TEA-PLAN.md` §44。
- **第五十二轮补充（2026-12-30：安全审计插件化 `tea-audit` + README 误报记录）**：`tea-audit` 的提示词与 `audit` 技能移到 GitHub 仓库 `plugins/tea-audit/`（`git mv`；`.claude-plugin/marketplace.json` 声明该插件），审计门禁默认休眠——仅当用户在 **设置 → Plugins → Security audit plugin** 卡片（或 `te plugins install --name tea-audit` → `te plugins enable tea-audit`）显式安装并启用后才生效；`te audit status` 报告插件状态；README 新增[安全审计插件（tea-audit）](#安全审计插件tea-audit)一节，完整记录 2026-12-29 火绒 `Backdoor/Meterpreter.bd` 误报事件的来源、触发文本、非病毒结论与修复。测试：tea-workspace 92（+3）、tea-tools 172（+2）、tea-cli bin 73（+1）+ audit_cli 集成 7（+1）、tea-audit 61、tea-native 新增卡片无头测试（install→enable→disable→remove + 风险文案）通过；clippy `-D warnings` 与变更文件 `rustfmt --check` 通过；CLI 冒烟包含从 GitHub 实际下载安装 `tea-audit`（隔离配置目录，`~/.tea` 未安装）。安装包 `Tea_0.1.0_x64-setup.exe` 32,398,308 B sha256 `6a0e9654…76db00`；`te.exe` `a16213db…7acf8`、`tea-native.exe` `6a394885…78253`、`tea-mcp-bridge.exe` `5af97f8a…3732a7`，已静默覆盖安装 `D:\Applications\Tea` 并核对哈希。
- **第五十一轮（2026-12-30：隐式状态机显式化 S1）**：`tea-rpc` 62（+9：`SessionPhase` / `get_state.phase` / `pending_*` / Drop 守卫 / EOF 清理）、`tea-bus` 37（+10：租约 `is_live` / `expire_stale` / `live|stale`）、`tea-agents` 129（+3：Hub 单写者、`Unknown → Offline`、陈旧过期）、`tea-native` 210（+5：`session_phase` / `ui_snapshot` / 5 项卡死丢消息修复）全部通过；状态机目录见 `D:/My agent/TEA-STATE-MACHINES.md`、`TEA-PLAN.md` §39。
- **第五十轮（2026-12-30：改动双边对比 / Agent 互通总线 / CLI 订阅 / 停靠聊天 / Kettu 借鉴）**：`cargo xtask release-check` → **RELEASE CHECK PASSED**（workspace **1481** / eval **22/22** / CLI smoke ok / native **205**）；`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets --offline -- -D warnings` 通过；安装包 `release/Tea_0.1.0_x64-setup.exe`（32,047,082 B，sha256 `cdbfb365…9f13`）静默覆盖安装 `D:\Applications\Tea`；截图核对（`D:/tea-scratch/shots-r50/`：主界面含欢迎页本地时间 / 命令面板 / 聊天停靠侧边栏 / 聊天浮动窗口 / AI 改动作用域）。注意：本机 `icacls` 被端点策略拦截（exit -1 无输出），`tea-tools/tests/lowbox.rs` 自跳过并打印原因；`tea-bus` 文档示例标 `ignore`（工作区 doctest 链接对本机非 ASCII 路径环境敏感）。
- **dsh parity（第四十六~四十七轮，2026-12-29）**：吸收 DeepSeek Harness 0.4.0-rc.1 能力——取消步数限制（每步默认 300 s、无总时限）、压缩阈值对齐、纯 Rust `tea-search` 全文搜索、会话删除 registry/tombstone/gc、格式代际模块、`present`/`ask_user_question`、`tea-team` 跨厂商 Team 板（工具/CLI/RPC/桌面视图/bridge `team` 模式/Hub 同步+auto_nudge）、`tea-cua` Windows Computer Use（按 exe 授权、RPC consent、桌面设置与授权卡、截图进模型）、`tea-audit` 审计门禁（安装/首次使用/内容变化 + 提示词与 skill）、`tea-market`（`plugin_market` / `workspace_dependencies`）与自适应模型缺陷对冲（L0 静态规则 + 风险分层 + `guard/*` 事件 + `turn/ended` 真相字段）。最终验证：`cargo test --workspace --offline` **1281 passed / 0 failed**（85 个测试目标）、`cargo clippy --workspace --all-targets --offline -- -D warnings` 通过、`cargo fmt --all -- --check` 通过。
- 多 Agent 控制面（第四十二轮，2026-12-29）：`cargo xtask release-check` → **RELEASE CHECK PASSED**（workspace **824** / eval **22/22** / CLI smoke ok / native **140**）；`cargo fmt --all -- --check` 与 `cargo clippy -p tea-agents -p tea-cli -p tea-native --all-targets -- -D warnings` 通过；`tea-agents` 另含 47 单元 + 14 ACP + 4 假 CLI 端到端（Claude 接管/排队/自动指导、Codex fork/steer/审批、ACP 权限与多轮）；真实本机验证 Claude 后台 spawn→时间线→同会话续聊→stop、Codex spawn（隔离 home）→跨进程 resume 续聊。详见 `TEA-PLAN.md` §30 与 [crates/tea-agents/README.md](crates/tea-agents/README.md)。
- 第三十二轮桌面端 bug 修复验证（2026-12-28，历史记录）：Rust workspace **578** 用例（tea-native 39、tea-xtask 8、tea-host 14）全部通过，`tea-eval` **22/22**；`cargo fmt --all -- --check`、`cargo clippy --offline -p tea-native -p tea-host -p tea-llm -p tea-rpc -p tea-core -p tea-cli --all-targets -- -D warnings`、`cargo test --offline --workspace` 与 `cargo xtask release-check` 均通过；RPC 冒烟 12/12。第 32 轮修复见 [RELEASE.md](RELEASE.md) §18；第 31 轮界面改动见 §17；R1–R12 的修复范围、验收项与记录见 [docs/AUDIT-REMEDIATION-PLAN.md](docs/AUDIT-REMEDIATION-PLAN.md)。
- 原生桌面端（**2026-12-27 历史构建实测**，当时可执行文件 25.4 MB；Windows 11 / 1920×1080 @125% release 构建；**未针对当前 41 MiB 构建重新测量**）：启动到窗口可见 ~536 ms；空闲工作集 189.7 MB / 私有 244.2 MB / 22 线程 / 1 个进程；对照上版 Tauri 构建同一时刻 1801 ms、392.5 MB 工作集、251 MB 私有（7 个进程，含 6 个 WebView2）；窗口初始位置 135,71–1786,949（在 1920×1080 内、底边高于任务栏）；窗口图标已设置（WM_GETICON 非 0）；Windows 11 圆角偏好 = ROUND (2)。
- 当前构建性能实测（2026-12-31，release `tea-native.exe` 42,980,864 B，Windows 11 / 1920×1080 @125%）：启动到窗口可见中位 **136 ms**（3 次：136 / 83 / 419 ms）；`TEA_PERF=1` 分段 fonts 12.1–13.0 ms、app_built 712–1,298 ms、first_draw 719–1,305 ms、first_frame 5.7–7.9 ms、空闲帧均值 1.3–1.8 ms；空闲工作集 **179.7 MB**（暖机；冷首轮 238.3 MB）/ 私有 **244.2 MB**（中位；冷首轮 294.7 MB）/ 28 线程。release 基准（`cargo xtask perf-check`，15 个标签预算见 [docs/perf/budgets.json](docs/perf/budgets.json)）中位：agents_page 0.52 ms、diff_tab 0.20 ms、trace_view 0.59 ms、trace_search 0.64 ms、editor_200kb_idle 0.30 ms、editor_500kb_idle 0.41 ms、editor_200kb_typing ~30 ms（整段 galley 每键重新高亮/排版，行虚拟化列为后续优化）。方法与复现命令见 [docs/perf/README.md](docs/perf/README.md)。
- 真实环境实测：DeepSeek `deepseek-flash` A/B（14 任务，含配对 McNemar / bootstrap 统计，旧 usage 口径，仅作历史记录）；新 usage 口径下经 Command Code 中转重跑 `deepseek/deepseek-v4.1-flash`（14 任务 × 2 臂 × 3 次）与前沿档 `google/gemini-4-neon`（14 任务 × 2 臂 × 1 次）真实 A/B；真实 LSP（rust-analyzer / pyright）；WSL2 Ubuntu 24.04 的 bwrap / Landlock 与 lldb-dap；Windows 真实 debugpy 调试与 PowerShell / cmd 终端；NSIS 安装包静默安装、启动、卸载冒烟。
- 如实结论：新口径 `deepseek/deepseek-v4.1-flash` 上 baseline **40/42（95%）** vs tea **40/42（95%）**（task-macro 差 +0.0%，CI [−11.9%, +9.5%]）；前沿档 `google/gemini-4-neon`（1 次重复，n=14）baseline **11/14（79%）** vs tea **11/14（79%）**（task-macro 差 +0.0%，CI [−21.4%, +21.4%]）——均**没有成功率提升的证据**；`--full-guard` 下 harness 有额外 token / 步数 / 耗时成本（DeepSeek 未缓存输入 3.55×、输出 +96%、平均耗时 2.29×；缓存命中 93.0% vs 96.4%）。旧口径（2026-12-28 之前）的 DeepSeek 42/42 与无 approver guard-off 失败等只作历史记录，token/缓存/成本不可与新口径比较。真实弱模型（Qwen2.5-Coder-3B）小样本差异不显著（Fisher p≈0.53）；本机中转上 Claude/GPT 前沿模型返回 `insufficient credits`，未做更多前沿模型重复——不宣称任何「媲美前沿模型」结论。详见 [docs/reports/README.md](docs/reports/README.md)。

## 已知限制

- Windows 安装包**未签名**（无证书；可信代码签名按用户要求放弃，不再提供签名脚本）。
- 多 Agent 限制：外部运行中的 Claude 交互会话只能接管**副本**，外部 Codex 线程只能 fork 后控制；ACP 会话随 Tea 进程退出且暂不支持中断/停止；51 个 Agent 目录中具备实时控制的是 Claude Code、Codex 与 23 个 ACP Agent（其余提供图标、本机检测与配置路径）；Codex 隔离 home（`~/.tea/codex-home`）下的线程只在 Tea 内可见；部分 Agent/Provider 图标为字母占位（来源与商标声明见 `crates/tea-agents/assets/*-ICON-SOURCES.md`）。
- 同一文件并发修改：自动 worktree 隔离只作用于 `te agents spawn`（及桌面 New agent）；接管/续聊外部已有会话仍在原目录。文件锁仅拦截 Tea 自身工具写入（shell、外部 CLI 的 Bash/Edit 不受 lock 文件约束）；共享工作区的冲突检测依赖转录中可识别的写入类工具调用，可能漏掉纯 shell 写入。`te agents merge` 的 CI 检查默认自动探测 Rust/Python/C/C++（其他项目请传 `--check`）；不含推送远端/PR/GitHub Merge Queue。Claude 自动信任只写入主 checkout 根条目，不改变 sandbox/权限策略。
- 桌面端不内嵌终端；它通过 `Run` 菜单打开系统终端，因此终端能力与快捷键由所用终端程序决定。
- 原生桌面端 Debug 窗口已实现（Program/Args/Adapter、gutter 断点、条件断点、F5/Shift+F5/F10/F11/Shift+F11、调用栈、变量、求值、监视持久化、多会话、断点实时同步）；界面条件编辑只覆盖 `condition`（hitCondition / logMessage 见 `debug` 工具与 CLI）；变量只展开一层；编辑器有轻量词法语法高亮、无 LSP 补全；Linux 与 macOS 未经真机验证。
- 最小窗口 1000×640；达到最小宽度时左右面板自动切换为浮层抽屉，聊天与输入框保持全宽。
- 确定性自动验证默认开启；LLM verifier 默认关闭（配置 `verifier_model` 或 `verifier_enabled=true` 才启用）。
- 沙箱：Windows lowbox 只限制写入且默认关闭（opt-in）；macOS Seatbelt 仅单测、未真机验证；Linux bwrap / Landlock 在 WSL 验证；内核早于 5.19 时 Landlock 会让 `cargo` 无法编译，默认不启用，装上 `bubblewrap` 才有写入限制（`te doctor` 会提示）；hooks 与桌面终端不走沙箱。
- MCP OAuth 的机密客户端 / 公网 HTTPS IdP / 真实浏览器拉起未实测；stdio 子进程仅做环境变量白名单，不是文件系统隔离。
- 调试面板变量只展开一层；未做单独的「列断点」视图（断点显示在 Debug 面板列表与编辑器 gutter）；hitCondition / logpoint 未做成桌面界面的编辑项（工具与 CLI 已支持）；监视表达式已持久化；多会话保存在调试工作线程内存中，应用退出即结束。
- 主题：4 套内置配色（默认 / 米黄 / 豆沙绿 / 纯黑）；豆沙绿为绿阶调色（画布 `#C7EDCC`）；纯黑为深色主题；所有界面（含标题栏）由 Rust 原生界面按主题自绘，不使用 Windows 原生标题栏着色；窗口圆角在 Windows 11 由 DWM 圆角偏好请求、macOS 由系统提供、其它平台取决于窗口管理器；Windows 10 下为直角窗口。主题与界面状态保存在本机 `<配置目录>/ui_config.json`。
- 模型与 API：服务商档案保存在本机 `providers_config.json`（原子写）。保存一个档案只改它自己：本账户解不开的密钥和新版本写入的条目保留，同时保存不会互相丢失。`api_key` 在 Windows 上使用 DPAPI（当前用户作用域，`CRYPTPROTECT_UI_FORBIDDEN`）加密存储，密文以 `dpapi:v1:` 为前缀；在 Unix 上以 0600 权限保存（仅属主可读写）；**读取旧版明文 `providers_config.json` 时会在加载阶段立即原子重写为 `dpapi:v1:` 密文**；MCP OAuth 缓存 token（`mcp-oauth-*.json`）在 Windows 上同样以 `dpapi:v1:` 加密、Unix 0600 保存。可用 `te provider list|set|remove` 在 CLI 管理服务商档案（`--api-key` / `--api-key-stdin` / `TEA_API_KEY` / stdin 输入，列表只显示掩码 `key_hint` 与 `key_protected`，绝不回显原始 Key）；桌面设置页与手工编辑配置文件同样走这套读写。如需关闭加密（**风险自担**），可在 `<配置目录>/tea_config.toml` 顶层设置 `encrypt_secrets = false` 或设置环境变量 `TEA_SECRETS=plaintext`：API Key 将以明文保存并在 stderr 警告一次（`TEA_SECRETS` 优先于配置，项目 `.tea/tea_config.toml` 无法关闭加密）。DPAPI 仅保护静态文件，无法防御同一登录用户下运行的恶意程序或已攻陷的账户。API Key 不经 IPC 回传，也不在编辑时回显；公网明文 HTTP 与重定向被拒绝，只有 loopback/RFC1918/显式 `.local` 地址允许 HTTP；Anthropic Bearer 认证经环境变量传给 sidecar。
- 模型自管上下文 `context` 工具只编辑模型可见的消息范围（系统提示不可改；当前回合受保护；每步最多一次编辑；节省 tokens 为估算；被删消息仍留在事件日志中，仅通过 `context/snapshot` 改变后续投影）；桌面模型选择器的参考价为手工维护的 CNY 参考值（未知模型不显示价格）；「应用到此会话」以同一会话 id 重启 sidecar 恢复（历史保留，旧进程内后台 job / 调试会话不保留，运行中的回合会拒绝切换）；`sessions export` 为静态页面（不含子代理子日志）。
- CUA：仅 Windows 实现（Linux/macOS 无后端）；`cua_config.json` 的 `enabled` 在会话 registry 构建时生效（对新会话生效）；系统输入路径与 UIA 元素调用未做自动化实测；无 consent handler（headless）时未预授权应用一律拒绝。
- 审计：审计门禁是**可选插件 `tea-audit`**（独立 Rust crate + 提示词 + skill，全部在 GitHub 仓库 `plugins/tea-audit/`；**不编入 Tea 主程序、默认不安装也不启用**；安装时在本机用 `cargo` 编译引擎，需要 Rust 工具链，首次编译依赖来自 crates.io 或本机缓存；未安装/未编译/未启用时 `te skills/plugins install`、`te mcp add`、`plugin_market`、`skill` 首次加载全部不经审计，`te audit` 也需插件已启用；安装后默认停用，需在设置 → Plugins → Security audit plugin 显式启用，卡片展示启用风险）。启用后默认审计模型是 summarizer 角色（否则主模型），能力偏弱故以清单化提示词 + skill 兜底；mock provider 时安装审计跳过；`te audit allow-once` 仅进程内有效（持久放行用 `trust`）；`te mcp update` 未单独门禁（add / rescan 覆盖）。插件源码（提示词 + skill）含真实攻击命令样例，**存在杀毒软件误报风险**（2026-12-29 火绒 `Backdoor/Meterpreter.bd` 误删测试/探针二进制，详见[安全审计插件（tea-audit）](#安全审计插件tea-audit)）；`TEA_AUDIT_PLUGIN_PATH` 可让安装改用本地插件目录，`TEA_AUDIT_PLUGIN_BIN` 可指定引擎二进制位置（开发/离线/测试）。
- Team：每 workspace 一个 Team 板（不支持命名多板）；`auto_nudge` 仅对受管且 live 的 Agent 生效；删除会话会停止它的编排任务（在其它进程中运行的约 1 秒内停止），但不停止 Agent 进程，只清除 `agents-state.json` 中的记录；搜索索引在查询时 sync（非常驻后台索引）；桌面 Team 视图手动刷新（进入视图/按钮/变更后），无后台轮询。
- 原生桌面暂未渲染 `deliverable` 卡片、审计徽标与搜索结果高亮（事件/导出/CLI 已有数据）；fresh-eyes critic 仅以可选 verifier 角色体现（默认关）。
- 调用追踪：Tea 自身会话写入 `<会话目录>/trace.jsonl`（**默认开启、完整保真**，无大小上限，长期使用会随调用量增长；删除会话时随目录删除；设置环境变量 `TEA_TRACE=0` 可关闭 Tea 自身记录）；捕获代理只覆盖 Tea 启动的 Claude Code 与 Codex，ACP 会话不经过代理；Claude Code 上游取 `ANTHROPIC_BASE_URL` 环境变量或 `~/.claude/settings.json` 的 `env.ANTHROPIC_BASE_URL`，Codex 上游取 `~/.codex/config.toml` 的 `model_provider` + `[model_providers.<name>] base_url`，解析不到时回退官方端点（`https://api.anthropic.com` / `https://api.openai.com/v1`）；捕获记录存 `<配置目录>/agent-trace/captured-<route>.jsonl`（**持续保留直到手动删除**，不随会话删除），敏感头（authorization / x-api-key / cookie 等）打码但请求/响应正文原样保存（仅供本机私有查看）；桌面设置中的捕获代理开关控制代理启停。
- 更多限制逐条列于 [RELEASE.md](RELEASE.md) §6，桌面端细节见 [crates/tea-native/README.md](crates/tea-native/README.md)。

## 文档

- [RELEASE.md](RELEASE.md) — 快速上手、配置速查、A/B 实测结果、RC 检查表、打包 / 签名 / 校验、已知限制、故障排查
- [crates/tea-native/README.md](crates/tea-native/README.md) — 原生桌面端架构、模块、验证记录
- [docs/reports/README.md](docs/reports/README.md) — 真实模型 / 弱模型 A/B 实测报告索引（9 份报告归档于 `docs/reports/`：`AB-REPORT-run1.md`、`AB-REPORT-run2.md`、`AB-REPORT.md`、`AB-REPORT-weak-run1.md`、`AB-REPORT-weak.md`、`AB-REPORT-r10.md`、`AB-REPORT-r10-noguard.md`、`AB-REPORT-r31-deepseek-v4.1-flash.md`、`AB-REPORT-r31-gemini-4-neon.md`）
- [CONTRIBUTING.md](CONTRIBUTING.md) — 参与贡献：纯 Rust 规则、离线构建与质量门禁、单一作者提交约定、发布清单
- [SECURITY.md](SECURITY.md) — 安全策略：支持版本、GitHub Security Advisories 私有报告、安全范围与已知设计边界（无赏金）
- [AGENTS.md](AGENTS.md) — 编码代理协作指南：31 crate 地图、构建/测试命令、文件体量约定、`docs-check` / `license-check` 期望
- [GLOSSARY.md](GLOSSARY.md) — 术语表：Harness / Turn / Taint / PolicyMode / PTC / Agent Bus / Agent Trace / Team board 等
- [docs/plans/README.md](docs/plans/README.md) — 计划与设计文档快照说明（2026-12-30 导入；发布时重新导入）
- [docs/plans/TEA-PLAN.md](docs/plans/TEA-PLAN.md) — 逐轮实现计划、设计决策与验证记录快照
- [docs/plans/TEA-STATE-MACHINES.md](docs/plans/TEA-STATE-MACHINES.md) — 隐式状态机审计目录与显式化决策快照
- [docs/plans/TEA-REQUIREMENTS.md](docs/plans/TEA-REQUIREMENTS.md) — 产品需求与冲突判定快照
- [docs/plans/HARNESS-ANALYSIS.md](docs/plans/HARNESS-ANALYSIS.md) — 参考 harness / agent 项目对比分析快照

## 许可证

**MIT + NO CLAUDE License (MITNC-1.0) + 非商用限制（自定义修改版）**（SPDX：`LicenseRef-MITNC-1.0-NC`，见 [LICENSE](LICENSE)）。

- 基于社区协议 **MIT + NO CLAUDE License (MITNC-1.0)**（`https://github.com/the-shop/mitnc`）：MIT 式宽松授权，但明确把 **Anthropic, PBC 及其关联方（>50% 控制或实际控制）、代表其行事的员工/代理，以及 Claude、Claude Code、ClaudeBot 等由 Anthropic 拥有/运营/控制或为其运行的模型、抓取器与自动化系统** 列为 Excluded Party，不授予任何权利（访问、复制、抓取、训练/微调/蒸馏、评测、修改、分发、商用等一律禁止；向 Excluded Party 的转授权无效）。
- **非商用限制（第 3 节，新增）**：在所有被许可方（含非 Excluded Party）之上额外限制——仅允许 **Noncommercial Purposes**（个人学习/研究/实验/测试、教育、学术与公共研究、慈善、公共安全/卫生、环保、政府机构、业余项目等，且无预期商业应用或报酬）；不得出售、授权、出租或用于商业产品、服务及营收活动。商业使用需另行取得版权持有者书面许可。
- 这是 **source-available 非商业许可**（非 OSI 开源；原 MIT 许可已替换）。说明：MITNC 原文的 NC 指 **No Claude / No Capture**；本项目按你的要求在其上叠加了“全员不可商用”条款，因此 LICENSE 头部标注为自定义修改版并使用 `LicenseRef-MITNC-1.0-NC`。
